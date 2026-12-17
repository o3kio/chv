//! NFS mount facts persistence for the interim `nfs` class (ADR-031, E07.1b).
//!
//! One row per node, written from the inventory handler after the inventory
//! row itself has been accepted. Freshness is deliberately *not* baked into
//! the record: the caller passes the age bound (the E05 inventory staleness
//! bound is 45 s; E07.2 will pass it).

use std::fmt;
use std::str::FromStr;

use chv_controlplane_types::domain::NodeId;

use crate::{StoreError, StorePool};

/// Tolerated future clock skew for `validated_unix_ms`, matching the
/// inventory ingest clamp. A row timestamped further than this into the
/// future is stale, never fresh.
pub const NFS_MOUNT_FUTURE_SKEW_MS: i64 = 5 * 60 * 1000;

/// The freshness bound the `nfs`-class placement gate enforces, in
/// milliseconds. It is the E05 inventory staleness bound
/// ([`chv_controlplane_types::cluster::INVENTORY_STALE_AFTER_SECONDS`])
/// expressed in the unit [`NfsMountRecord::is_fresh`] takes, so a
/// placement decision can never trust facts that outlived the inventory
/// report which carried them.
pub const NFS_MOUNT_STALE_AFTER_MS: i64 =
    chv_controlplane_types::cluster::INVENTORY_STALE_AFTER_SECONDS * 1000;

/// Typed `node_nfs_mounts.status` value. Mirrors the proto
/// `NfsMountStatus`; an unknown proto integer is mapped to `Unspecified` by
/// the service (fail open for inventory, fail closed for eligibility).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NfsMountStatus {
    Unspecified,
    Ok,
    Unmounted,
    WrongFstype,
    VersionUnsupported,
    SoftMount,
    ReadOnly,
    SparseUnsupported,
    ProbeHung,
    ProbeIo,
}

impl NfsMountStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unspecified => "unspecified",
            Self::Ok => "ok",
            Self::Unmounted => "unmounted",
            Self::WrongFstype => "wrong_fstype",
            Self::VersionUnsupported => "version_unsupported",
            Self::SoftMount => "soft_mount",
            Self::ReadOnly => "read_only",
            Self::SparseUnsupported => "sparse_unsupported",
            Self::ProbeHung => "probe_hung",
            Self::ProbeIo => "probe_io",
        }
    }
}

/// Stored status text that this build does not recognize.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownNfsMountStatus(pub String);

impl fmt::Display for UnknownNfsMountStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown NFS mount status {:?}", self.0)
    }
}

impl std::error::Error for UnknownNfsMountStatus {}

impl FromStr for NfsMountStatus {
    type Err = UnknownNfsMountStatus;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let status = match raw {
            "unspecified" => Self::Unspecified,
            "ok" => Self::Ok,
            "unmounted" => Self::Unmounted,
            "wrong_fstype" => Self::WrongFstype,
            "version_unsupported" => Self::VersionUnsupported,
            "soft_mount" => Self::SoftMount,
            "read_only" => Self::ReadOnly,
            "sparse_unsupported" => Self::SparseUnsupported,
            "probe_hung" => Self::ProbeHung,
            "probe_io" => Self::ProbeIo,
            other => return Err(UnknownNfsMountStatus(other.to_string())),
        };
        Ok(status)
    }
}

impl TryFrom<String> for NfsMountStatus {
    type Error = UnknownNfsMountStatus;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        raw.parse()
    }
}

/// One inventory-report fact set to persist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NfsMountInput {
    pub node_id: NodeId,
    pub mount_path: String,
    pub export_source: String,
    pub fsid: String,
    pub fstype: String,
    pub version: String,
    pub options: Option<String>,
    pub writable: bool,
    pub sparse_capable: bool,
    pub uid: Option<i64>,
    pub gid: Option<i64>,
    pub capacity_bytes: i64,
    pub available_bytes: i64,
    pub validated_unix_ms: i64,
    pub status: NfsMountStatus,
    pub detail: Option<String>,
}

/// Persisted NFS mount facts.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct NfsMountRecord {
    pub node_id: String,
    pub mount_path: String,
    pub export_source: String,
    pub fsid: String,
    pub fstype: String,
    pub version: String,
    pub options: Option<String>,
    pub writable: bool,
    pub sparse_capable: bool,
    pub uid: Option<i64>,
    pub gid: Option<i64>,
    pub capacity_bytes: i64,
    pub available_bytes: i64,
    pub validated_unix_ms: i64,
    #[sqlx(try_from = "String")]
    pub status: NfsMountStatus,
    pub detail: Option<String>,
    pub updated_at: String,
}

impl NfsMountRecord {
    /// Freshness against a caller-supplied bound. A validated timestamp equal
    /// to the bound is fresh; anything older is stale. A timestamp in the
    /// near future (within [`NFS_MOUNT_FUTURE_SKEW_MS`], the same 5-minute
    /// tolerance the inventory ingest clamp uses) is treated as fresh, but a
    /// row further in the future is stale rather than fresh forever.
    pub fn is_fresh(&self, now_ms: i64, max_age_ms: i64) -> bool {
        if self.validated_unix_ms > now_ms.saturating_add(NFS_MOUNT_FUTURE_SKEW_MS) {
            return false;
        }
        now_ms.saturating_sub(self.validated_unix_ms) <= max_age_ms
    }

    /// Placement/class eligibility: a successful probe must also have proven
    /// write access and hole preservation.
    pub fn is_eligible(&self) -> bool {
        self.status == NfsMountStatus::Ok && self.writable && self.sparse_capable
    }
}

/// E07 `NFS_UID_MISMATCH`: every fresh, eligible node must report the same
/// numeric owner/group for the export's probe file.
///
/// The probe writes a file on the export as the node's `chv` service user;
/// the reported `uid`/`gid` are that user's numeric identity on the host.
/// NFS owners are numeric on the wire, so if two hosts disagree, a volume
/// created by one may be unwritable by the other even though both mounts
/// pass the mount/source/fsid gates. This is a *cluster identity* check, not
/// a per-file ACL check: the control plane refuses placement on a divergent
/// node and keeps the existing node usable.
///
/// Absent reported identities (`None`, pre-E07 agents or an export whose
/// ownership the probe could not read) are not compared: there is no value
/// to disagree with, and treating absence as divergence would strand every
/// mixed-version fleet. A target that reports an identity is compared with
/// every other fresh eligible row that also reports one **for the same
/// export** (m3): two nodes mounting different exports may legitimately run
/// different service identities, and comparing them would refuse valid
/// placement.
pub fn nfs_uid_mismatch(
    target: &NfsMountRecord,
    rows: &[NfsMountRecord],
    now_ms: i64,
    max_age_ms: i64,
) -> Option<String> {
    let (Some(target_uid), Some(target_gid)) = (target.uid, target.gid) else {
        return None;
    };
    // Compare only the same export: the fsid is the wire identity, and the
    // normalized mount path (trailing separators ignored) is the local
    // spelling of it. A node reporting a different share is not evidence
    // about this export's owner.
    let target_mount = target.mount_path.trim_end_matches('/');
    for other in rows {
        if other.node_id == target.node_id
            || other.fsid != target.fsid
            || other.mount_path.trim_end_matches('/') != target_mount
            || !other.is_fresh(now_ms, max_age_ms)
            || !other.is_eligible()
        {
            continue;
        }
        let (Some(other_uid), Some(other_gid)) = (other.uid, other.gid) else {
            continue;
        };
        if other_uid != target_uid || other_gid != target_gid {
            return Some(format!(
                "NFS_UID_MISMATCH: node {} reports export owner {target_uid}:{target_gid} but \
                 node {} reports {other_uid}:{other_gid}; every node must run the same numeric \
                 chv uid/gid on a shared export",
                target.node_id, other.node_id
            ));
        }
    }
    None
}

/// E07 portable-export variant of [`nfs_uid_mismatch`].
///
/// The linked export's canonical `(server, export_path)` identity defines
/// "the same export", so two hosts may mount it at different absolute
/// paths. The unlinked comparison above is deliberately left unchanged for
/// legacy NULL `volumes.export_ref` rows.
pub fn nfs_uid_mismatch_for_export_identity(
    target: &NfsMountRecord,
    rows: &[NfsMountRecord],
    identity: &crate::storage_exports::ExportIdentity,
    now_ms: i64,
    max_age_ms: i64,
) -> Option<String> {
    let (Some(target_uid), Some(target_gid)) = (target.uid, target.gid) else {
        return None;
    };
    for other in rows {
        if other.node_id == target.node_id
            || crate::storage_exports::ExportIdentity::parse_source(&other.export_source).as_ref()
                != Some(identity)
            || !other.is_fresh(now_ms, max_age_ms)
            || !other.is_eligible()
        {
            continue;
        }
        let (Some(other_uid), Some(other_gid)) = (other.uid, other.gid) else {
            continue;
        };
        if other_uid != target_uid || other_gid != target_gid {
            return Some(format!(
                "NFS_UID_MISMATCH: node {} reports export owner {target_uid}:{target_gid} but \
                 node {} reports {other_uid}:{other_gid} for {identity}; every node must run \
                 the same numeric chv uid/gid on a shared export",
                target.node_id, other.node_id
            ));
        }
    }
    None
}

const UPSERT_NFS_MOUNT_SQL: &str = r#"
INSERT INTO node_nfs_mounts (
    node_id,
    mount_path,
    export_source,
    fsid,
    fstype,
    version,
    options,
    writable,
    sparse_capable,
    uid,
    gid,
    capacity_bytes,
    available_bytes,
    validated_unix_ms,
    status,
    detail
)
SELECT
    $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16
FROM nodes
WHERE node_id = $1 AND removed_at IS NULL
ON CONFLICT (node_id) DO UPDATE SET
    mount_path = excluded.mount_path,
    export_source = excluded.export_source,
    fsid = excluded.fsid,
    fstype = excluded.fstype,
    version = excluded.version,
    options = excluded.options,
    writable = excluded.writable,
    sparse_capable = excluded.sparse_capable,
    uid = excluded.uid,
    gid = excluded.gid,
    capacity_bytes = excluded.capacity_bytes,
    available_bytes = excluded.available_bytes,
    validated_unix_ms = excluded.validated_unix_ms,
    status = excluded.status,
    detail = excluded.detail,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
-- Race guard: the SELECT above and the conflict resolution are two steps.
-- If a tombstone commits between them, the DO UPDATE must also refuse to
-- write; zero rows affected is reported as StoreError::NotFound.
WHERE EXISTS (
    SELECT 1 FROM nodes
    WHERE nodes.node_id = excluded.node_id AND nodes.removed_at IS NULL
)
"#;

const SELECT_NFS_MOUNT_SQL: &str = r#"
SELECT
    node_id,
    mount_path,
    export_source,
    fsid,
    fstype,
    version,
    options,
    writable,
    sparse_capable,
    uid,
    gid,
    capacity_bytes,
    available_bytes,
    validated_unix_ms,
    status,
    detail,
    updated_at
FROM node_nfs_mounts
WHERE node_id = ?
"#;

#[derive(Clone)]
pub struct NfsMountRepository {
    pool: StorePool,
}

impl NfsMountRepository {
    pub fn new(pool: StorePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &StorePool {
        &self.pool
    }

    /// Upsert facts for a live node. The `INSERT ... SELECT FROM nodes`
    /// guard makes a tombstoned or missing node a [`StoreError::NotFound`]
    /// rather than resurrecting facts for a node that no longer exists.
    pub async fn upsert(&self, input: &NfsMountInput) -> Result<(), StoreError> {
        let result = sqlx::query(UPSERT_NFS_MOUNT_SQL)
            .bind(input.node_id.as_str())
            .bind(&input.mount_path)
            .bind(&input.export_source)
            .bind(&input.fsid)
            .bind(&input.fstype)
            .bind(&input.version)
            .bind(&input.options)
            .bind(input.writable)
            .bind(input.sparse_capable)
            .bind(input.uid)
            .bind(input.gid)
            .bind(input.capacity_bytes)
            .bind(input.available_bytes)
            .bind(input.validated_unix_ms)
            .bind(input.status.as_str())
            .bind(&input.detail)
            .execute(&self.pool)
            .await?;
        if result.rows_affected() == 0 {
            return Err(StoreError::NotFound {
                entity: "node",
                id: input.node_id.to_string(),
            });
        }
        Ok(())
    }

    pub async fn get(&self, node_id: &NodeId) -> Result<Option<NfsMountRecord>, StoreError> {
        let record = sqlx::query_as::<_, NfsMountRecord>(SELECT_NFS_MOUNT_SQL)
            .bind(node_id.as_str())
            .fetch_optional(&self.pool)
            .await?;
        Ok(record)
    }

    /// Read facts on an existing connection. The placement gate uses this
    /// form so a caller already holding a `BEGIN IMMEDIATE` transaction
    /// (the BFF's create routes) can read the facts on that same
    /// connection instead of deadlocking a single-connection pool.
    pub async fn get_on(
        conn: &mut sqlx::SqliteConnection,
        node_id: &NodeId,
    ) -> Result<Option<NfsMountRecord>, StoreError> {
        let record = sqlx::query_as::<_, NfsMountRecord>(SELECT_NFS_MOUNT_SQL)
            .bind(node_id.as_str())
            .fetch_optional(&mut *conn)
            .await?;
        Ok(record)
    }

    /// All persisted NFS facts, on an existing connection.
    ///
    /// Used by the fleet identity check (`NFS_UID_MISMATCH`): every eligible
    /// node must present the same numeric `chv` owner/group, or a volume
    /// created by one node may be unwritable by another even though both
    /// mounts pass every other gate. Rows are read in `node_id` order so the
    /// refusal evidence names a stable reference.
    pub async fn list_on(
        conn: &mut sqlx::SqliteConnection,
    ) -> Result<Vec<NfsMountRecord>, StoreError> {
        let rows = sqlx::query_as::<_, NfsMountRecord>(
            "SELECT node_id,mount_path,export_source,fsid,fstype,version,options,writable,sparse_capable,uid,gid,capacity_bytes,available_bytes,validated_unix_ms,status,detail,updated_at FROM node_nfs_mounts ORDER BY node_id",
        )
        .fetch_all(&mut *conn)
        .await?;
        Ok(rows)
    }

    /// Remove facts when a node stops reporting NFS. Idempotent.
    pub async fn delete(&self, node_id: &NodeId) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM node_nfs_mounts WHERE node_id = ?")
            .bind(node_id.as_str())
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TestDb;
    use crate::{NodeRemovalInput, NodeRepository, NodeUpsertInput};

    async fn live_node(pool: &StorePool, node_id: &str) -> NodeId {
        let node_id = NodeId::new(node_id).expect("valid node id");
        NodeRepository::new(pool.clone())
            .upsert_node(&NodeUpsertInput {
                node_id: node_id.clone(),
                hostname: format!("host-{node_id}"),
                display_name: format!("node-{node_id}"),
                certificate_serial: None,
                server_certificate_serial: None,
                agent_version: None,
                control_plane_version: None,
                agent_transport: None,
                agent_grpc_address: None,
                agent_grpc_port: None,
                agent_advertise_addr: None,
                enrolled_unix_ms: 1_000,
                last_seen_unix_ms: 2_000,
            })
            .await
            .expect("insert live node");
        node_id
    }

    fn input(node_id: NodeId) -> NfsMountInput {
        NfsMountInput {
            node_id,
            mount_path: "/mnt/chv-shared".into(),
            export_source: "10.0.0.5:/export/chv".into(),
            fsid: "00000000000000ab".into(),
            fstype: "nfs4".into(),
            version: "4.1".into(),
            options: Some("rw,vers=4.1,hard,proto=tcp,timeo=600,retrans=2,addr=10.0.0.5".into()),
            writable: true,
            sparse_capable: true,
            uid: Some(9_001),
            gid: Some(9_002),
            capacity_bytes: 1_099_511_627_776,
            available_bytes: 824_633_720_832,
            validated_unix_ms: 1_700_000_000_000,
            status: NfsMountStatus::Ok,
            detail: None,
        }
    }

    fn record_at(validated_unix_ms: i64) -> NfsMountRecord {
        NfsMountRecord {
            node_id: "node-nfs-record".into(),
            mount_path: "/mnt/chv-shared".into(),
            export_source: "10.0.0.5:/export/chv".into(),
            fsid: "00000000000000ab".into(),
            fstype: "nfs4".into(),
            version: "4.1".into(),
            options: None,
            writable: true,
            sparse_capable: true,
            uid: None,
            gid: None,
            capacity_bytes: 1,
            available_bytes: 1,
            validated_unix_ms,
            status: NfsMountStatus::Ok,
            detail: None,
            updated_at: "2026-12-10T00:00:00Z".into(),
        }
    }

    #[tokio::test]
    async fn round_trips_every_field() {
        let db = TestDb::new().await;
        let node_id = live_node(&db.pool, "node-nfs-rt").await;
        let repo = NfsMountRepository::new(db.pool.clone());
        let expected = input(node_id.clone());

        repo.upsert(&expected).await.expect("upsert");
        let record = repo.get(&node_id).await.expect("get").expect("row");

        assert_eq!(record.node_id, node_id.as_str());
        assert_eq!(record.mount_path, expected.mount_path);
        assert_eq!(record.export_source, expected.export_source);
        assert_eq!(record.fsid, expected.fsid);
        assert_eq!(record.fstype, expected.fstype);
        assert_eq!(record.version, expected.version);
        assert_eq!(record.options, expected.options);
        assert!(record.writable);
        assert!(record.sparse_capable);
        assert_eq!(record.uid, expected.uid);
        assert_eq!(record.gid, expected.gid);
        assert_eq!(record.capacity_bytes, expected.capacity_bytes);
        assert_eq!(record.available_bytes, expected.available_bytes);
        assert_eq!(record.validated_unix_ms, expected.validated_unix_ms);
        assert_eq!(record.status, NfsMountStatus::Ok);
        assert_eq!(record.detail, None);
        assert!(!record.updated_at.is_empty());
        assert!(record.is_eligible());
    }

    #[tokio::test]
    async fn upsert_refuses_missing_node() {
        let db = TestDb::new().await;
        let repo = NfsMountRepository::new(db.pool.clone());
        let missing = NodeId::new("node-does-not-exist").expect("valid id");

        let error = repo
            .upsert(&input(missing.clone()))
            .await
            .expect_err("missing node must be refused");

        assert!(matches!(error, StoreError::NotFound { entity: "node", .. }));
        assert!(repo.get(&missing).await.expect("get").is_none());
    }

    #[tokio::test]
    async fn upsert_refuses_tombstoned_node() {
        let db = TestDb::new().await;
        let node_id = live_node(&db.pool, "node-nfs-tomb").await;
        let repo = NfsMountRepository::new(db.pool.clone());
        repo.upsert(&input(node_id.clone())).await.expect("upsert");

        // Removal tombstones the node row; the write guard must refuse the
        // row even though the facts row still exists at this point.
        sqlx::query(
            "UPDATE nodes SET removed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
             membership_state = 'removed' WHERE node_id = ?",
        )
        .bind(node_id.as_str())
        .execute(&db.pool)
        .await
        .expect("tombstone node");

        let error = repo
            .upsert(&input(node_id.clone()))
            .await
            .expect_err("tombstoned node must be refused");
        assert!(matches!(error, StoreError::NotFound { entity: "node", .. }));
    }

    #[tokio::test]
    async fn tombstoning_node_withdraws_facts() {
        let db = TestDb::new().await;
        let node_id = live_node(&db.pool, "node-nfs-remove").await;
        let repo = NfsMountRepository::new(db.pool.clone());
        let fact = input(node_id.clone());
        repo.upsert(&fact).await.expect("upsert");

        // Production removal path: tombstone_node must delete the facts in
        // the same transaction (the node row is never hard-deleted, so the
        // FK cascade cannot fire).
        NodeRepository::new(db.pool.clone())
            .tombstone_node(
                &NodeRemovalInput {
                    node_id: node_id.clone(),
                    operation_id: "op-nfs-remove".into(),
                    reason: "decommission".into(),
                    removed_by: Some("admin".into()),
                    removed_unix_ms: 3_000,
                },
                None,
            )
            .await
            .expect("tombstone node");

        assert!(
            repo.get(&node_id).await.expect("get").is_none(),
            "removal must withdraw NFS facts"
        );
        let error = repo
            .upsert(&fact)
            .await
            .expect_err("facts must not be re-created for a removed node");
        assert!(matches!(error, StoreError::NotFound { entity: "node", .. }));
    }

    #[tokio::test]
    async fn delete_is_idempotent() {
        let db = TestDb::new().await;
        let node_id = live_node(&db.pool, "node-nfs-del").await;
        let repo = NfsMountRepository::new(db.pool.clone());
        repo.upsert(&input(node_id.clone())).await.expect("upsert");

        repo.delete(&node_id).await.expect("first delete");
        assert!(repo.get(&node_id).await.expect("get").is_none());
        repo.delete(&node_id).await.expect("second delete");
        assert!(repo.get(&node_id).await.expect("get").is_none());
    }

    #[tokio::test]
    async fn freshness_boundary_is_inclusive() {
        let db = TestDb::new().await;
        let node_id = live_node(&db.pool, "node-nfs-fresh").await;
        let repo = NfsMountRepository::new(db.pool.clone());
        repo.upsert(&input(node_id.clone())).await.expect("upsert");
        let record = repo.get(&node_id).await.expect("get").expect("row");
        let now = record.validated_unix_ms;

        assert!(record.is_fresh(now, 0), "age 0 is fresh");
        assert!(
            record.is_fresh(now + 44_999, 45_000),
            "44.999 s is below the 45 s bound"
        );
        assert!(
            record.is_fresh(now + 45_000, 45_000),
            "age equal to the bound is fresh"
        );
        assert!(
            !record.is_fresh(now + 45_001, 45_000),
            "past the bound is stale"
        );
        assert!(
            record.is_fresh(now - 1_000, 45_000),
            "future timestamps are treated as fresh"
        );
    }

    #[test]
    fn freshness_rejects_unbounded_future_rows() {
        let now = 1_700_000_000_000;
        let at_skew_bound = record_at(now + NFS_MOUNT_FUTURE_SKEW_MS);
        assert!(
            at_skew_bound.is_fresh(now, 45_000),
            "exactly at the tolerated skew is fresh"
        );

        let one_ms_beyond = record_at(now + NFS_MOUNT_FUTURE_SKEW_MS + 1);
        assert!(
            !one_ms_beyond.is_fresh(now, 45_000),
            "one ms beyond the tolerated skew is stale"
        );

        let year_ahead = record_at(now + 365 * 24 * 60 * 60 * 1000);
        assert!(
            !year_ahead.is_fresh(now, 45_000),
            "a far-future row must never be fresh"
        );
    }

    #[tokio::test]
    async fn eligibility_requires_ok_writable_and_sparse() {
        let db = TestDb::new().await;
        let node_id = live_node(&db.pool, "node-nfs-elig").await;
        let repo = NfsMountRepository::new(db.pool.clone());
        let mut fact = input(node_id.clone());

        for status in [
            NfsMountStatus::Unspecified,
            NfsMountStatus::Unmounted,
            NfsMountStatus::WrongFstype,
            NfsMountStatus::VersionUnsupported,
            NfsMountStatus::SoftMount,
            NfsMountStatus::ReadOnly,
            NfsMountStatus::SparseUnsupported,
            NfsMountStatus::ProbeHung,
            NfsMountStatus::ProbeIo,
        ] {
            fact.status = status;
            repo.upsert(&fact).await.expect("upsert non-ok status");
            assert!(
                !repo
                    .get(&node_id)
                    .await
                    .expect("get")
                    .expect("row")
                    .is_eligible(),
                "{status:?} must not be eligible"
            );
        }

        fact.status = NfsMountStatus::Ok;
        fact.writable = false;
        repo.upsert(&fact).await.expect("upsert read-only");
        assert!(!repo
            .get(&node_id)
            .await
            .expect("get")
            .expect("row")
            .is_eligible());

        fact.writable = true;
        fact.sparse_capable = false;
        repo.upsert(&fact).await.expect("upsert non-sparse");
        assert!(!repo
            .get(&node_id)
            .await
            .expect("get")
            .expect("row")
            .is_eligible());
    }

    /// E07.2b: seed an inventory row advertising `classes` (`None` = no
    /// inventory row at all — a node that never reported).
    async fn node_with_classes(
        pool: &StorePool,
        node_id: &str,
        classes: Option<&[&str]>,
    ) -> NodeId {
        let node_id = live_node(pool, node_id).await;
        if let Some(classes) = classes {
            sqlx::query(
                "INSERT INTO node_inventory \
                 (node_id, architecture, cpu_count, memory_bytes, storage_classes) \
                 VALUES (?, 'x86_64', 1, 1024, ?)",
            )
            .bind(node_id.as_str())
            .bind(serde_json::to_string(classes).unwrap())
            .execute(pool)
            .await
            .expect("seed inventory");
        }
        node_id
    }

    fn fresh_fact(node_id: NodeId) -> NfsMountInput {
        let mut fact = input(node_id);
        fact.validated_unix_ms = chv_common::now_unix_ms();
        fact
    }

    #[tokio::test]
    async fn placement_gate_refuses_missing_stale_and_future_facts() {
        let db = TestDb::new().await;
        let repo = NodeRepository::new(db.pool.clone());
        let mounts = NfsMountRepository::new(db.pool.clone());

        // No facts row at all.
        let none = node_with_classes(&db.pool, "gate-none", Some(&["nfs"])).await;
        let reason = repo
            .node_nfs_placement_rejection(&none, "test")
            .await
            .expect("gate")
            .expect("no facts must refuse");
        assert!(
            reason.starts_with("NFS_FACTS_STALE:") && reason.contains("no NFS mount report"),
            "{reason}"
        );

        // Older than the shared bound.
        let stale = node_with_classes(&db.pool, "gate-stale", Some(&["nfs"])).await;
        let mut fact = fresh_fact(stale.clone());
        fact.validated_unix_ms = chv_common::now_unix_ms() - NFS_MOUNT_STALE_AFTER_MS - 1_000;
        mounts.upsert(&fact).await.expect("upsert stale facts");
        let reason = repo
            .node_nfs_placement_rejection(&stale, "test")
            .await
            .expect("gate")
            .expect("stale facts must refuse");
        assert!(
            reason.starts_with("NFS_FACTS_STALE:") && reason.contains("stale"),
            "{reason}"
        );

        // Beyond the tolerated future skew.
        let future = node_with_classes(&db.pool, "gate-future", Some(&["nfs"])).await;
        let mut fact = fresh_fact(future.clone());
        fact.validated_unix_ms = chv_common::now_unix_ms() + NFS_MOUNT_FUTURE_SKEW_MS + 1_000;
        mounts.upsert(&fact).await.expect("upsert future facts");
        let reason = repo
            .node_nfs_placement_rejection(&future, "test")
            .await
            .expect("gate")
            .expect("future-skewed facts must refuse");
        assert!(
            reason.starts_with("NFS_FACTS_STALE:") && reason.contains("future"),
            "{reason}"
        );
    }

    #[tokio::test]
    async fn placement_gate_refuses_ineligible_exports() {
        let db = TestDb::new().await;
        let repo = NodeRepository::new(db.pool.clone());
        let mounts = NfsMountRepository::new(db.pool.clone());

        for (node, mutate, expected) in [
            (
                "gate-status",
                (|f: &mut NfsMountInput| f.status = NfsMountStatus::Unmounted)
                    as fn(&mut NfsMountInput),
                "status=unmounted",
            ),
            (
                "gate-writable",
                |f: &mut NfsMountInput| f.writable = false,
                "writable=false",
            ),
            (
                "gate-sparse",
                |f: &mut NfsMountInput| f.sparse_capable = false,
                "sparse_capable=false",
            ),
        ] {
            let node_id = node_with_classes(&db.pool, node, Some(&["nfs"])).await;
            let mut fact = fresh_fact(node_id.clone());
            mutate(&mut fact);
            mounts.upsert(&fact).await.expect("upsert ineligible facts");
            let reason = repo
                .node_nfs_placement_rejection(&node_id, "test")
                .await
                .expect("gate")
                .expect("ineligible export must refuse");
            assert!(
                reason.starts_with("NFS_EXPORT_UNMOUNTED:") && reason.contains(expected),
                "{reason}"
            );
        }
    }

    #[tokio::test]
    async fn placement_gate_refuses_a_divergent_uid_identity_across_nodes() {
        let db = TestDb::new().await;
        let repo = NodeRepository::new(db.pool.clone());
        let mounts = NfsMountRepository::new(db.pool.clone());

        let alpha = node_with_classes(&db.pool, "uid-alpha", Some(&["nfs"])).await;
        let beta = node_with_classes(&db.pool, "uid-beta", Some(&["nfs"])).await;
        let mut alpha_fact = fresh_fact(alpha);
        alpha_fact.uid = Some(9_001);
        alpha_fact.gid = Some(9_002);
        mounts
            .upsert(&alpha_fact)
            .await
            .expect("upsert alpha facts");
        let mut beta_fact = fresh_fact(beta.clone());
        beta_fact.uid = Some(9_101);
        beta_fact.gid = Some(9_102);
        mounts.upsert(&beta_fact).await.expect("upsert beta facts");

        let reason = repo
            .node_nfs_placement_rejection(&beta, "test")
            .await
            .expect("gate")
            .expect("a divergent numeric identity must refuse");
        assert!(
            reason.starts_with("NFS_UID_MISMATCH:")
                && reason.contains("uid-alpha")
                && reason.contains("9001:9002")
                && reason.contains("9101:9102"),
            "{reason}"
        );

        // Repairing the host identity clears the refusal.
        beta_fact.uid = Some(9_001);
        beta_fact.gid = Some(9_002);
        mounts.upsert(&beta_fact).await.expect("repair beta facts");
        assert_eq!(
            repo.node_nfs_placement_rejection(&beta, "test")
                .await
                .expect("gate"),
            None
        );

        // An absent identity is compatible (pre-E07 / unreadable owner):
        // there is no value to compare, and absence must not strand a
        // mixed-version fleet.
        beta_fact.uid = None;
        beta_fact.gid = None;
        mounts
            .upsert(&beta_fact)
            .await
            .expect("upsert absent facts");
        assert_eq!(
            repo.node_nfs_placement_rejection(&beta, "test")
                .await
                .expect("gate"),
            None
        );
    }

    #[tokio::test]
    async fn placement_gate_requires_the_class_to_be_advertised_and_accepts_a_fresh_export() {
        let db = TestDb::new().await;
        let repo = NodeRepository::new(db.pool.clone());
        let mounts = NfsMountRepository::new(db.pool.clone());

        // Fresh and eligible, but the node does not advertise `nfs`.
        let unadvertised = node_with_classes(&db.pool, "gate-unadvertised", Some(&["local"])).await;
        mounts
            .upsert(&fresh_fact(unadvertised.clone()))
            .await
            .expect("upsert facts");
        let reason = repo
            .node_nfs_placement_rejection(&unadvertised, "test")
            .await
            .expect("gate")
            .expect("unadvertised class must refuse");
        assert!(
            reason.starts_with("NFS_FACTS_STALE:") && reason.contains("does not advertise"),
            "{reason}"
        );

        // Never reported classes is also a refusal (fail closed).
        let unreported = node_with_classes(&db.pool, "gate-unreported", None).await;
        mounts
            .upsert(&fresh_fact(unreported.clone()))
            .await
            .expect("upsert facts");
        let reason = repo
            .node_nfs_placement_rejection(&unreported, "test")
            .await
            .expect("gate")
            .expect("never-reported classes must refuse");
        assert!(reason.starts_with("NFS_FACTS_STALE:"), "{reason}");

        // Fresh + eligible + advertised accepts.
        let good = node_with_classes(&db.pool, "gate-good", Some(&["nfs"])).await;
        mounts
            .upsert(&fresh_fact(good.clone()))
            .await
            .expect("upsert facts");
        assert_eq!(
            repo.node_nfs_placement_rejection(&good, "test")
                .await
                .expect("gate"),
            None
        );
    }

    /// m3: the UID/GID identity is a property of an export, not of the
    /// cluster. Two nodes mounting different exports may legitimately run
    /// different service identities, so a divergent numeric owner on a
    /// different fsid/mount path must not refuse placement.
    #[tokio::test]
    async fn placement_gate_ignores_uid_divergence_on_a_different_export() {
        let db = TestDb::new().await;
        let repo = NodeRepository::new(db.pool.clone());
        let mounts = NfsMountRepository::new(db.pool.clone());

        let alpha = node_with_classes(&db.pool, "uid-other-export-alpha", Some(&["nfs"])).await;
        let beta = node_with_classes(&db.pool, "uid-other-export-beta", Some(&["nfs"])).await;

        // Alpha mounts a *different* export with a different owner.
        let mut alpha_fact = fresh_fact(alpha);
        alpha_fact.uid = Some(9_001);
        alpha_fact.gid = Some(9_002);
        alpha_fact.fsid = "00000000000000ff".into();
        alpha_fact.mount_path = "/mnt/other-export".into();
        alpha_fact.export_source = "10.0.0.9:/export/other".into();
        mounts
            .upsert(&alpha_fact)
            .await
            .expect("upsert alpha facts");

        let mut beta_fact = fresh_fact(beta.clone());
        beta_fact.uid = Some(9_101);
        beta_fact.gid = Some(9_102);
        mounts.upsert(&beta_fact).await.expect("upsert beta facts");

        assert_eq!(
            repo.node_nfs_placement_rejection(&beta, "test")
                .await
                .expect("gate"),
            None,
            "a different export's owner is not evidence about this export"
        );
    }
}
