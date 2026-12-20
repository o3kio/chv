//! Portable NFS export registry and per-node mount resolver (E07, #893).
//!
//! An `exports` row is the stable, admin-owned identity of an NFS export:
//! `(server, export_path)`. That canonical identity is immutable for the
//! lifetime of an `export_id`: updates may replace policy/mutable fields, but
//! an identity change requires a new `export_id`. Delete is refused while any
//! live volume (per the shared `live_volumes` view) still references the
//! export; when only terminal `Succeeded` `DeleteVolume` tombstones remain,
//! their `export_ref` is cleared in the same transaction as the registry
//! delete so the export can be retired without deleting historical rows. A
//! volume may opt into portable placement by storing `volumes.export_ref`; the
//! dispatcher then resolves that identity to the target node's fresh
//! `node_nfs_mounts` observation instead of assuming the node mounted the
//! export at the same absolute path as the creator.
//!
//! Resolution has two modes (`ExportResolveMode`): placement (create, attach,
//! VM-spec start) requires an enabled export, while cleanup (detach/delete)
//! permits a disabled export whose canonical identity still matches the
//! node's observation. Cleanup never relaxes unknown/ambiguous identity,
//! freshness, eligibility, UID/GID, or advertised-`nfs` checks.
//!
//! NULL `volumes.export_ref` is deliberately untouched: it keeps the legacy
//! per-node `node_nfs_mounts` dispatch path. The resolver here is only used
//! for an explicit linkage.

use chv_controlplane_types::domain::NodeId;
use thiserror::Error;

use crate::audit_outbox::enqueue_adopted_row;
use crate::nfs_mounts::{
    nfs_uid_mismatch_for_export_identity, NfsMountRecord, NfsMountRepository,
    NFS_MOUNT_STALE_AFTER_MS,
};
use crate::{AuditOutboxInsert, StoreError, StorePool};

/// Canonical `(server, export_path)` identity of an NFS export.
///
/// Host names are case-insensitive and a trailing slash on an export path is
/// not a different export. The kernel's `server:/path` mountinfo spelling is
/// normalized into this same shape before comparison.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ExportIdentity {
    pub server: String,
    pub export_path: String,
}

impl ExportIdentity {
    pub fn new(server: &str, export_path: &str) -> Option<Self> {
        let server = normalize_export_server(server)?;
        let export_path = normalize_export_path(export_path)?;
        Some(Self {
            server,
            export_path,
        })
    }

    /// Parse the kernel/mountinfo `server:/export` spelling.
    ///
    /// The first `:/` is the separator: a server name/address cannot contain
    /// a slash, while an export path may legitimately contain `:/`. This
    /// handles ordinary host names and bracketed or bare IPv6 literals
    /// without trying to resolve the server. The path must be absolute; an
    /// invented path is never substituted.
    pub fn parse_source(source: &str) -> Option<Self> {
        let source = source.trim();
        let separator = source.find(":/")?;
        let (server, export_path) = source.split_at(separator);
        // Keep the slash that belongs to the path.
        let export_path = &export_path[1..];
        if server.is_empty() || !export_path.starts_with('/') {
            return None;
        }
        Self::new(server, export_path)
    }
}

impl std::fmt::Display for ExportIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.server, self.export_path)
    }
}

fn normalize_export_server(server: &str) -> Option<String> {
    let server = server.trim();
    if server.is_empty()
        || server.contains('/')
        || server.chars().any(char::is_whitespace)
        || server.contains('\0')
    {
        return None;
    }
    Some(server.to_ascii_lowercase())
}

fn normalize_export_path(export_path: &str) -> Option<String> {
    let export_path = export_path.trim();
    if !export_path.starts_with('/') || export_path.contains('\0') {
        return None;
    }
    let export_path = export_path.trim_end_matches('/');
    if export_path.is_empty() {
        // Every all-slash spelling ("/", "//", ...) names the export root;
        // it must not canonicalize to an empty, non-absolute path.
        return Some("/".to_string());
    }
    Some(export_path.to_string())
}

/// Admin-create/update input. `server` and `export_path` are normalized by
/// the repository, so direct store callers get the same canonical identity
/// as the HTTP surface.
#[derive(Debug, Clone, PartialEq)]
pub struct StorageExportInput {
    pub export_id: String,
    pub server: String,
    pub export_path: String,
    pub mount_path: Option<String>,
    pub nfs_version: Option<String>,
    pub options: Option<String>,
    pub uid: Option<i64>,
    pub gid: Option<i64>,
    pub overcommit_ratio: f64,
    pub enabled: bool,
}

/// Persisted registry row.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow, serde::Serialize)]
pub struct StorageExportRecord {
    pub export_id: String,
    pub server: String,
    pub export_path: String,
    pub mount_path: Option<String>,
    pub nfs_version: Option<String>,
    pub options: Option<String>,
    pub uid: Option<i64>,
    pub gid: Option<i64>,
    pub overcommit_ratio: f64,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

impl StorageExportRecord {
    pub fn identity(&self) -> Option<ExportIdentity> {
        ExportIdentity::new(&self.server, &self.export_path)
    }
}

/// A linked export resolved to one target-node observation.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedExportMount {
    pub export: StorageExportRecord,
    pub mount: NfsMountRecord,
}

/// Resolution mode for a linked export.
///
/// `Placement` is for new linkage or placement (volume create, VM create,
/// attach, and VM-spec start): the export must be enabled as well as current,
/// eligible, and advertised. `Cleanup` is for releasing existing durable
/// linkage (detach and delete): a disabled export still resolves if its
/// registry identity still matches the node's fresh observation, while all
/// identity/ambiguity/freshness/eligibility/UID/advertised checks remain
/// fail-closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportResolveMode {
    Placement,
    Cleanup,
}

/// Typed reason a linked export is not usable on the target node right now.
///
/// Callers map this directly to their HTTP/gRPC carrier instead of splitting
/// the display message on `:` (the message also contains identities such as
/// `server:/path`, so string parsing was both brittle and wrong on errors
/// whose prose happened to contain a colon).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportUnavailableCode {
    NfsFactsStale,
    NfsExportUnmounted,
    NfsUidMismatch,
}

impl ExportUnavailableCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NfsFactsStale => "NFS_FACTS_STALE",
            Self::NfsExportUnmounted => "NFS_EXPORT_UNMOUNTED",
            Self::NfsUidMismatch => "NFS_UID_MISMATCH",
        }
    }
}

/// Why a linked export could not be resolved for a node.
#[derive(Debug, Error)]
pub enum ExportResolveError {
    #[error("NFS_EXPORT_UNKNOWN: export_ref '{0}' is not registered")]
    UnknownExport(String),
    #[error("NFS_EXPORT_DISABLED: export_ref '{0}' is disabled")]
    DisabledExport(String),
    #[error(
        "NFS_EXPORT_IDENTITY_MISMATCH: export_ref '{export_ref}' has ambiguous canonical identity {identity}"
    )]
    AmbiguousIdentity {
        export_ref: String,
        identity: String,
    },
    #[error("{message}")]
    Unavailable {
        code: ExportUnavailableCode,
        message: String,
    },
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl ExportResolveError {
    /// The greppable refusal code carried on the wire.
    pub fn code(&self) -> &str {
        match self {
            Self::UnknownExport(_) => "NFS_EXPORT_UNKNOWN",
            Self::DisabledExport(_) => "NFS_EXPORT_DISABLED",
            Self::AmbiguousIdentity { .. } => "NFS_EXPORT_IDENTITY_MISMATCH",
            Self::Unavailable { code, .. } => code.as_str(),
            Self::Store(_) => "STORE_ERROR",
        }
    }

    /// Typed refusal code for an unavailable export. `None` for the other
    /// variants, which have their own distinct semantics.
    pub fn unavailable_code(&self) -> Option<ExportUnavailableCode> {
        match self {
            Self::Unavailable { code, .. } => Some(*code),
            _ => None,
        }
    }
}

const GET_EXPORT_SQL: &str = r#"
SELECT export_id, server, export_path, mount_path, nfs_version, options,
       uid, gid, overcommit_ratio, enabled, created_at, updated_at
FROM exports
WHERE export_id = ?
"#;

const LIST_EXPORTS_SQL: &str = r#"
SELECT export_id, server, export_path, mount_path, nfs_version, options,
       uid, gid, overcommit_ratio, enabled, created_at, updated_at
FROM exports
ORDER BY export_id
"#;

#[derive(Clone)]
pub struct StorageExportRepository {
    pool: StorePool,
}

impl StorageExportRepository {
    pub fn new(pool: StorePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &StorePool {
        &self.pool
    }

    pub async fn get(&self, export_id: &str) -> Result<Option<StorageExportRecord>, StoreError> {
        let mut conn = self.pool.acquire().await?;
        Self::get_on(&mut conn, export_id).await
    }

    pub async fn get_on(
        conn: &mut sqlx::SqliteConnection,
        export_id: &str,
    ) -> Result<Option<StorageExportRecord>, StoreError> {
        let row = sqlx::query_as::<_, StorageExportRecord>(GET_EXPORT_SQL)
            .bind(export_id)
            .fetch_optional(&mut *conn)
            .await?;
        Ok(row)
    }

    pub async fn list(&self) -> Result<Vec<StorageExportRecord>, StoreError> {
        let rows = sqlx::query_as::<_, StorageExportRecord>(LIST_EXPORTS_SQL)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    async fn list_on(
        conn: &mut sqlx::SqliteConnection,
    ) -> Result<Vec<StorageExportRecord>, StoreError> {
        let rows = sqlx::query_as::<_, StorageExportRecord>(LIST_EXPORTS_SQL)
            .fetch_all(&mut *conn)
            .await?;
        Ok(rows)
    }

    /// Create an export. The optional audit outbox row is enqueued as the
    /// last fallible statement of the same `BEGIN IMMEDIATE` transaction, so
    /// the registry row and its audit evidence commit together or not at all.
    pub async fn create(&self, input: &StorageExportInput) -> Result<(), StoreError> {
        self.create_with_audit(input, None).await.map(|_| ())
    }

    pub async fn create_with_audit(
        &self,
        input: &StorageExportInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<StorageExportRecord, StoreError> {
        let identity = self.normalized_identity(input)?;
        let export_id = input.export_id.trim();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let result = sqlx::query(
            r#"
            INSERT INTO exports (
                export_id, server, export_path, mount_path, nfs_version,
                options, uid, gid, overcommit_ratio, enabled
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(export_id)
        .bind(&identity.server)
        .bind(&identity.export_path)
        .bind(input.mount_path.as_deref().map(str::trim))
        .bind(input.nfs_version.as_deref().map(str::trim))
        .bind(input.options.as_deref())
        .bind(input.uid)
        .bind(input.gid)
        .bind(input.overcommit_ratio)
        .bind(input.enabled)
        .execute(&mut *tx)
        .await;
        match result {
            Ok(_) => {}
            Err(sqlx::Error::Database(error))
                if error.is_unique_violation() || error.message().contains("UNIQUE") =>
            {
                return Err(StoreError::Conflict {
                    entity: "export",
                    id: input.export_id.clone(),
                    reason: format!(
                        "export_id or canonical identity {} already exists",
                        identity
                    ),
                });
            }
            Err(error) => return Err(error.into()),
        }
        let record = Self::get_on(&mut tx, export_id)
            .await?
            .ok_or(StoreError::Database(sqlx::Error::RowNotFound))?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(record)
    }

    /// Replace every mutable field. The canonical `(server, export_path)`
    /// identity is immutable for an existing `export_id`; an update that
    /// changes it is refused as a conflict (register a new export id instead).
    /// Returns `None` when the row is absent. When `audit` is present, the
    /// update and evidence share one `BEGIN IMMEDIATE` transaction.
    pub async fn replace(&self, input: &StorageExportInput) -> Result<bool, StoreError> {
        Ok(self.replace_with_audit(input, None).await?.is_some())
    }

    pub async fn replace_with_audit(
        &self,
        input: &StorageExportInput,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<Option<StorageExportRecord>, StoreError> {
        let identity = self.normalized_identity(input)?;
        let export_id = input.export_id.trim();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let Some(existing) = Self::get_on(&mut tx, export_id).await? else {
            return Ok(None);
        };
        if existing.identity().as_ref() != Some(&identity) {
            let current = existing
                .identity()
                .map(|identity| identity.to_string())
                .unwrap_or_else(|| format!("{}:{}", existing.server, existing.export_path));
            return Err(StoreError::Conflict {
                entity: "export",
                id: input.export_id.clone(),
                reason: format!(
                    "canonical identity {current} is immutable; requested {identity} requires a new export_id"
                ),
            });
        }
        let result = sqlx::query(
            r#"
            UPDATE exports SET
                server = ?, export_path = ?, mount_path = ?, nfs_version = ?,
                options = ?, uid = ?, gid = ?, overcommit_ratio = ?, enabled = ?,
                updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
            WHERE export_id = ?
            "#,
        )
        .bind(&identity.server)
        .bind(&identity.export_path)
        .bind(input.mount_path.as_deref().map(str::trim))
        .bind(input.nfs_version.as_deref().map(str::trim))
        .bind(input.options.as_deref())
        .bind(input.uid)
        .bind(input.gid)
        .bind(input.overcommit_ratio)
        .bind(input.enabled)
        .bind(export_id)
        .execute(&mut *tx)
        .await;
        match result {
            Ok(_) => {}
            Err(sqlx::Error::Database(error))
                if error.is_unique_violation() || error.message().contains("UNIQUE") =>
            {
                return Err(StoreError::Conflict {
                    entity: "export",
                    id: input.export_id.clone(),
                    reason: format!(
                        "canonical identity {} already belongs to another export_ref",
                        identity
                    ),
                });
            }
            Err(error) => return Err(error.into()),
        }
        let record = Self::get_on(&mut tx, export_id)
            .await?
            .ok_or(StoreError::Database(sqlx::Error::RowNotFound))?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(Some(record))
    }

    /// Delete an unreferenced export. A row still referenced by a live volume
    /// (as defined by the shared `live_volumes` view) is refused rather than
    /// breaking the volume's portable linkage. If only terminal `DeleteVolume`
    /// tombstones remain, their `export_ref` is cleared in the same
    /// transaction as the registry delete so the retired rows no longer pin
    /// the export. The optional audit outbox row commits in the same
    /// `BEGIN IMMEDIATE` transaction as the delete; a no-op/refused request
    /// commits neither.
    pub async fn delete(&self, export_id: &str) -> Result<bool, StoreError> {
        self.delete_with_audit(export_id, None).await
    }

    pub async fn delete_with_audit(
        &self,
        export_id: &str,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<bool, StoreError> {
        // The reference check, tombstone release, and delete must be one
        // serialized write transaction; a deferred read-to-write upgrade could
        // otherwise race a concurrent linked-volume create into SQLITE_BUSY.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM exports WHERE export_id = ?")
            .bind(export_id)
            .fetch_one(&mut *tx)
            .await?;
        if exists == 0 {
            return Ok(false);
        }
        let live_references: i64 = sqlx::query_scalar(
            r#"
            SELECT COUNT(*)
            FROM volumes v
            WHERE v.export_ref = ?
              AND EXISTS (SELECT 1 FROM live_volumes lv WHERE lv.volume_id = v.volume_id)
            "#,
        )
        .bind(export_id)
        .fetch_one(&mut *tx)
        .await?;
        if live_references > 0 {
            return Err(StoreError::Conflict {
                entity: "export",
                id: export_id.to_string(),
                reason: format!(
                    "{live_references} live volume(s) still reference this export; disable it instead"
                ),
            });
        }
        // Only terminal delete tombstones remain. Detach their durable
        // linkage (the retained volume row stays for history) in the same
        // transaction that deletes the registry row.
        sqlx::query(
            r#"
            UPDATE volumes
            SET export_ref = NULL
            WHERE export_ref = ?
              AND NOT EXISTS (
                  SELECT 1 FROM live_volumes lv WHERE lv.volume_id = volumes.volume_id
              )
            "#,
        )
        .bind(export_id)
        .execute(&mut *tx)
        .await?;
        let result = sqlx::query("DELETE FROM exports WHERE export_id = ?")
            .bind(export_id)
            .execute(&mut *tx)
            .await?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(result.rows_affected() > 0)
    }

    fn normalized_identity(
        &self,
        input: &StorageExportInput,
    ) -> Result<ExportIdentity, StoreError> {
        ExportIdentity::new(&input.server, &input.export_path).ok_or_else(|| {
            StoreError::InvalidConfiguration {
                reason: format!(
                    "export '{}' needs a non-empty server and an absolute export_path",
                    input.export_id
                ),
            }
        })
    }

    /// Resolve a linked export to the target node's fresh, eligible mount
    /// observation. The registry's `mount_path` is never consulted: a node
    /// may mount the same canonical export at a different absolute path.
    pub async fn resolve_for_node(
        &self,
        export_ref: &str,
        node_id: &NodeId,
        surface: &str,
    ) -> Result<ResolvedExportMount, ExportResolveError> {
        self.resolve_for_node_in_mode(export_ref, node_id, surface, ExportResolveMode::Placement)
            .await
    }

    pub async fn resolve_for_node_at(
        &self,
        export_ref: &str,
        node_id: &NodeId,
        surface: &str,
        now_ms: i64,
    ) -> Result<ResolvedExportMount, ExportResolveError> {
        self.resolve_for_node_at_in_mode(
            export_ref,
            node_id,
            surface,
            now_ms,
            ExportResolveMode::Placement,
        )
        .await
    }

    pub async fn resolve_for_node_in_mode(
        &self,
        export_ref: &str,
        node_id: &NodeId,
        surface: &str,
        mode: ExportResolveMode,
    ) -> Result<ResolvedExportMount, ExportResolveError> {
        self.resolve_for_node_at_in_mode(
            export_ref,
            node_id,
            surface,
            chv_common::now_unix_ms(),
            mode,
        )
        .await
    }

    pub async fn resolve_for_node_at_in_mode(
        &self,
        export_ref: &str,
        node_id: &NodeId,
        surface: &str,
        now_ms: i64,
        mode: ExportResolveMode,
    ) -> Result<ResolvedExportMount, ExportResolveError> {
        let mut conn = self.pool.acquire().await.map_err(StoreError::from)?;
        Self::resolve_for_node_on_at_in_mode(&mut conn, export_ref, node_id, surface, now_ms, mode)
            .await
    }

    /// [`Self::resolve_for_node`] on an existing connection so callers that
    /// already hold `BEGIN IMMEDIATE` (the BFF create routes) do not
    /// deadlock a single-connection pool.
    pub async fn resolve_for_node_on(
        conn: &mut sqlx::SqliteConnection,
        export_ref: &str,
        node_id: &NodeId,
        surface: &str,
    ) -> Result<ResolvedExportMount, ExportResolveError> {
        Self::resolve_for_node_on_in_mode(
            conn,
            export_ref,
            node_id,
            surface,
            ExportResolveMode::Placement,
        )
        .await
    }

    pub async fn resolve_for_node_on_in_mode(
        conn: &mut sqlx::SqliteConnection,
        export_ref: &str,
        node_id: &NodeId,
        surface: &str,
        mode: ExportResolveMode,
    ) -> Result<ResolvedExportMount, ExportResolveError> {
        Self::resolve_for_node_on_at_in_mode(
            conn,
            export_ref,
            node_id,
            surface,
            chv_common::now_unix_ms(),
            mode,
        )
        .await
    }

    pub async fn resolve_for_node_on_at(
        conn: &mut sqlx::SqliteConnection,
        export_ref: &str,
        node_id: &NodeId,
        surface: &str,
        now_ms: i64,
    ) -> Result<ResolvedExportMount, ExportResolveError> {
        Self::resolve_for_node_on_at_in_mode(
            conn,
            export_ref,
            node_id,
            surface,
            now_ms,
            ExportResolveMode::Placement,
        )
        .await
    }

    pub async fn resolve_for_node_on_at_in_mode(
        conn: &mut sqlx::SqliteConnection,
        export_ref: &str,
        node_id: &NodeId,
        surface: &str,
        now_ms: i64,
        mode: ExportResolveMode,
    ) -> Result<ResolvedExportMount, ExportResolveError> {
        let export = Self::get_on(conn, export_ref)
            .await?
            .ok_or_else(|| ExportResolveError::UnknownExport(export_ref.to_string()))?;
        if mode == ExportResolveMode::Placement && !export.enabled {
            return Err(ExportResolveError::DisabledExport(export_ref.to_string()));
        }
        let identity = export
            .identity()
            .ok_or_else(|| ExportResolveError::AmbiguousIdentity {
                export_ref: export_ref.to_string(),
                identity: format!("{}:{}", export.server, export.export_path),
            })?;

        // The registry has a canonical uniqueness constraint, but direct
        // writes or a future schema relaxation must not make two export refs
        // silently share one identity. Count disabled rows too: a stale or
        // manually-created disabled twin still makes the identity ambiguous.
        // Fail closed on ambiguity.
        let canonical_matches = Self::list_on(conn)
            .await?
            .into_iter()
            .filter(|candidate| candidate.identity().as_ref() == Some(&identity))
            .count();
        if canonical_matches != 1 {
            return Err(ExportResolveError::AmbiguousIdentity {
                export_ref: export_ref.to_string(),
                identity: identity.to_string(),
            });
        }

        // `node_nfs_mounts` has one row per node, so a matching row is unique by
        // construction. A row for a different canonical export is treated as
        // "not mounted here", never as proof that the linked export lives at
        // the registry's informational mount path.
        let node_row = NfsMountRepository::get_on(conn, node_id).await?;
        let Some(mount) = node_row else {
            return Err(ExportResolveError::Unavailable {
                code: ExportUnavailableCode::NfsFactsStale,
                message: format!(
                    "NFS_FACTS_STALE: node {node_id} has no NFS mount report for {surface} \
                     (export_ref '{export_ref}' = {identity})"
                ),
            });
        };
        if ExportIdentity::parse_source(&mount.export_source).as_ref() != Some(&identity) {
            return Err(ExportResolveError::Unavailable {
                code: ExportUnavailableCode::NfsExportUnmounted,
                message: format!(
                    "NFS_EXPORT_UNMOUNTED: node {node_id} does not mount export_ref \
                     '{export_ref}' ({identity}) for {surface}: observed {}",
                    mount.export_source
                ),
            });
        }

        if !mount.is_fresh(now_ms, NFS_MOUNT_STALE_AFTER_MS) {
            let age = if mount.validated_unix_ms > now_ms {
                format!(
                    "timestamp is {} ms in the future",
                    mount.validated_unix_ms - now_ms
                )
            } else {
                format!("last validated {} ms ago", now_ms - mount.validated_unix_ms)
            };
            return Err(ExportResolveError::Unavailable {
                code: ExportUnavailableCode::NfsFactsStale,
                message: format!(
                    "NFS_FACTS_STALE: node {node_id} NFS facts are stale for {surface}: {age} \
                     (bound {NFS_MOUNT_STALE_AFTER_MS} ms; export_ref '{export_ref}' = {identity})"
                ),
            });
        }
        if !mount.is_eligible() {
            return Err(ExportResolveError::Unavailable {
                code: ExportUnavailableCode::NfsExportUnmounted,
                message: format!(
                    "NFS_EXPORT_UNMOUNTED: node {node_id} NFS export is not usable for \
                     {surface}: status={} writable={} sparse_capable={} (export_ref \
                     '{export_ref}' = {identity})",
                    mount.status.as_str(),
                    mount.writable,
                    mount.sparse_capable,
                ),
            });
        }

        // The linked gate deliberately compares UID/GID by canonical export
        // identity, not mount path: the same export may be mounted at
        // different absolute paths on different hosts.
        let all_rows = NfsMountRepository::list_on(conn).await?;
        if let Some(reason) = nfs_uid_mismatch_for_export_identity(
            &mount,
            &all_rows,
            &identity,
            now_ms,
            NFS_MOUNT_STALE_AFTER_MS,
        ) {
            return Err(ExportResolveError::Unavailable {
                code: ExportUnavailableCode::NfsUidMismatch,
                message: reason,
            });
        }

        let advertised = crate::NodeRepository::get_storage_classes_on(conn, node_id).await?;
        if !advertised.iter().any(|class| class == "nfs") {
            return Err(ExportResolveError::Unavailable {
                code: ExportUnavailableCode::NfsFactsStale,
                message: format!(
                    "NFS_FACTS_STALE: node {node_id} does not advertise storage class nfs for \
                     {surface} (advertised: {})",
                    advertised.join(", ")
                ),
            });
        }

        Ok(ResolvedExportMount { export, mount })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TestDb;
    use crate::{AuditLogInsert, NfsMountInput, NfsMountStatus, NodeRepository, NodeUpsertInput};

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
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, storage_classes) \
             VALUES (?, 'x86_64', 1, 1024, '[\"nfs\"]') \
             ON CONFLICT(node_id) DO UPDATE SET storage_classes = excluded.storage_classes",
        )
        .bind(node_id.as_str())
        .execute(pool)
        .await
        .expect("advertise nfs");
        node_id
    }

    fn export_input(export_id: &str) -> StorageExportInput {
        StorageExportInput {
            export_id: export_id.to_string(),
            server: "10.0.0.5".into(),
            export_path: "/export/chv/".into(),
            mount_path: Some("/mnt/ignored-by-resolver".into()),
            nfs_version: Some("4.1".into()),
            options: Some("rw,hard".into()),
            uid: Some(9_001),
            gid: Some(9_002),
            overcommit_ratio: 1.0,
            enabled: true,
        }
    }

    fn audit_insert(outbox_id: &str, export_id: &str) -> AuditOutboxInsert {
        AuditOutboxInsert {
            outbox_id: outbox_id.into(),
            audit_id: format!("audit-{outbox_id}"),
            payload: AuditLogInsert {
                occurred_at_ms: 1_000,
                actor_id: "admin-1".into(),
                actor_username: "admin".into(),
                actor_role: "admin".into(),
                action: "storage_export.mutate".into(),
                method: "POST".into(),
                path: "/admin/storage/exports".into(),
                resource_kind: Some("export".into()),
                resource_id: Some(export_id.into()),
                outcome: "success".into(),
                status_code: 200,
                correlation_id: None,
                operation_id: None,
                source_ip: None,
                metadata: "{}".into(),
            },
            created_at_ms: 1_000,
        }
    }

    async fn outbox_count(pool: &StorePool) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_outbox")
            .fetch_one(pool)
            .await
            .expect("count audit_outbox rows")
    }

    fn mount(node_id: NodeId, mount_path: &str, uid: i64) -> NfsMountInput {
        NfsMountInput {
            node_id,
            mount_path: mount_path.into(),
            export_source: "10.0.0.5:/export/chv".into(),
            fsid: "00000000000000ab".into(),
            fstype: "nfs4".into(),
            version: "4.1".into(),
            options: Some("rw,hard".into()),
            writable: true,
            sparse_capable: true,
            uid: Some(uid),
            gid: Some(uid + 1),
            capacity_bytes: 1 << 30,
            available_bytes: 1 << 29,
            validated_unix_ms: chv_common::now_unix_ms(),
            status: NfsMountStatus::Ok,
            detail: None,
        }
    }

    #[test]
    fn canonical_identity_ignores_case_and_trailing_slashes() {
        assert_eq!(
            ExportIdentity::parse_source("  NFS.Example:/Export/CHV/  "),
            ExportIdentity::new("nfs.example", "/Export/CHV")
        );
        assert_eq!(
            ExportIdentity::parse_source("10.0.0.5:/"),
            ExportIdentity::new("10.0.0.5", "/")
        );
        assert_eq!(
            ExportIdentity::parse_source("10.0.0.5://"),
            ExportIdentity::new("10.0.0.5", "/"),
            "an all-slash export path must stay absolute, never normalize to empty"
        );
        assert_eq!(
            ExportIdentity::parse_source("[2001:DB8::1]:/srv/nfs/"),
            ExportIdentity::new("[2001:db8::1]", "/srv/nfs")
        );
        assert_eq!(
            ExportIdentity::parse_source("nfs.example:/srv/a:/b"),
            ExportIdentity::new("nfs.example", "/srv/a:/b"),
            "only the first :/ separates server from export path"
        );
        assert_eq!(ExportIdentity::parse_source("relative/path"), None);
        assert_eq!(ExportIdentity::new("", "/export"), None);
        assert_eq!(ExportIdentity::new("server", "relative"), None);
    }

    #[tokio::test]
    async fn registry_crud_normalizes_canonical_identity() {
        let db = TestDb::new().await;
        let repo = StorageExportRepository::new(db.pool.clone());

        repo.create(&export_input("exp-a")).await.expect("create");
        let stored = repo.get("exp-a").await.expect("get").expect("row");
        assert_eq!(stored.server, "10.0.0.5");
        assert_eq!(stored.export_path, "/export/chv");
        assert_eq!(
            stored.mount_path.as_deref(),
            Some("/mnt/ignored-by-resolver")
        );

        let mut replacement = export_input("exp-a");
        replacement.server = " 10.0.0.5 ".into();
        replacement.export_path = "/export/chv/".into();
        replacement.mount_path = Some("/mnt/replaced".into());
        replacement.enabled = false;
        assert!(repo.replace(&replacement).await.expect("replace"));
        let stored = repo.get("exp-a").await.expect("get").expect("row");
        assert_eq!(stored.server, "10.0.0.5");
        assert_eq!(stored.export_path, "/export/chv");
        assert_eq!(stored.mount_path.as_deref(), Some("/mnt/replaced"));
        assert!(!stored.enabled);

        // The canonical identity of an existing export_id is immutable.
        let mut moved = export_input("exp-a");
        moved.server = "NFS.Example".into();
        moved.export_path = "/srv/nfs/".into();
        let error = repo
            .replace(&moved)
            .await
            .expect_err("identity move refused");
        assert!(matches!(error, StoreError::Conflict { .. }));
        let stored = repo.get("exp-a").await.expect("get").expect("row");
        assert_eq!(stored.server, "10.0.0.5");
        assert_eq!(stored.export_path, "/export/chv");

        assert!(repo.delete("exp-a").await.expect("delete"));
        assert!(repo.get("exp-a").await.expect("get").is_none());
    }

    #[tokio::test]
    async fn replace_refuses_canonical_identity_change_while_referenced() {
        let db = TestDb::new().await;
        let repo = StorageExportRepository::new(db.pool.clone());
        repo.create(&export_input("exp-a")).await.expect("create");
        let node = live_node(&db.pool, "node-alpha").await;
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, \
             volume_kind, storage_class, export_ref, updated_at) \
             VALUES ('vol-a', ?, 'vol-a', 1, 'data', 'nfs', 'exp-a', \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(node.as_str())
        .execute(&db.pool)
        .await
        .expect("volume");

        let mut moved = export_input("exp-a");
        moved.server = "nas.example".into();
        moved.export_path = "/srv/nfs".into();
        let error = repo
            .replace(&moved)
            .await
            .expect_err("referenced export identity must not move");
        assert!(matches!(error, StoreError::Conflict { .. }));
        assert!(error.to_string().contains("immutable"));
        let stored = repo.get("exp-a").await.expect("get").expect("row");
        assert_eq!(stored.server, "10.0.0.5");
        assert_eq!(stored.export_path, "/export/chv");
        assert_eq!(outbox_count(&db.pool).await, 0);

        // Mutable policy fields still replace on a referenced export, with
        // the audit row coupled to the update.
        let mut disabled = export_input("exp-a");
        disabled.enabled = false;
        let updated = repo
            .replace_with_audit(&disabled, Some(&audit_insert("ob-replace", "exp-a")))
            .await
            .expect("replace mutable fields")
            .expect("row");
        assert!(!updated.enabled);
        assert_eq!(outbox_count(&db.pool).await, 1);
    }

    #[tokio::test]
    async fn registry_audit_rows_are_coupled_to_the_mutation() {
        let db = TestDb::new().await;
        let repo = StorageExportRepository::new(db.pool.clone());

        // An enqueue validation failure rolls the create back with it.
        let mut oversized = audit_insert("ob-oversized", "exp-bad");
        oversized.payload.metadata = "x".repeat(16 * 1024 + 1);
        let error = repo
            .create_with_audit(&export_input("exp-bad"), Some(&oversized))
            .await
            .expect_err("oversized audit payload must fail closed");
        assert!(matches!(error, StoreError::InvalidConfiguration { .. }));
        assert!(repo.get("exp-bad").await.expect("get").is_none());
        assert_eq!(outbox_count(&db.pool).await, 0);

        // Successful create commits the row and the evidence together.
        let created = repo
            .create_with_audit(
                &export_input("exp-a"),
                Some(&audit_insert("ob-create", "exp-a")),
            )
            .await
            .expect("create");
        assert_eq!(created.export_id, "exp-a");
        let (outbox_id, status): (String, String) =
            sqlx::query_as("SELECT outbox_id, status FROM audit_outbox")
                .fetch_one(&db.pool)
                .await
                .expect("outbox row");
        assert_eq!(outbox_id, "ob-create");
        assert_eq!(status, "pending");

        // A duplicate create is refused before any state change/enqueue.
        let error = repo
            .create_with_audit(
                &export_input("exp-a"),
                Some(&audit_insert("ob-dup", "exp-a")),
            )
            .await
            .expect_err("duplicate must conflict");
        assert!(matches!(error, StoreError::Conflict { .. }));
        assert_eq!(outbox_count(&db.pool).await, 1);

        // Missing replace is a no-op with no enqueue.
        assert!(repo
            .replace_with_audit(
                &export_input("missing"),
                Some(&audit_insert("ob-missing", "missing"))
            )
            .await
            .expect("missing replace")
            .is_none());
        assert_eq!(outbox_count(&db.pool).await, 1);

        // Successful replace commits the updated row and evidence together.
        let mut replaced = export_input("exp-a");
        replaced.enabled = false;
        replaced.options = Some("ro".into());
        let updated = repo
            .replace_with_audit(&replaced, Some(&audit_insert("ob-replace", "exp-a")))
            .await
            .expect("replace")
            .expect("row");
        assert!(!updated.enabled);
        assert_eq!(updated.options.as_deref(), Some("ro"));
        assert_eq!(outbox_count(&db.pool).await, 2);

        // Missing delete is a no-op with no enqueue.
        assert!(!repo
            .delete_with_audit("missing", Some(&audit_insert("ob-del-missing", "missing")))
            .await
            .expect("missing delete"));
        assert_eq!(outbox_count(&db.pool).await, 2);

        // Successful delete commits the delete and evidence together.
        assert!(repo
            .delete_with_audit("exp-a", Some(&audit_insert("ob-delete", "exp-a")))
            .await
            .expect("delete"));
        assert!(repo.get("exp-a").await.expect("get").is_none());
        let ids: Vec<String> =
            sqlx::query_scalar("SELECT outbox_id FROM audit_outbox ORDER BY outbox_id")
                .fetch_all(&db.pool)
                .await
                .expect("outbox ids");
        assert_eq!(ids, vec!["ob-create", "ob-delete", "ob-replace"]);
    }

    #[tokio::test]
    async fn registry_audit_commit_failure_rolls_back_the_mutation() {
        let db = TestDb::new().await;
        let pool = db.pool.clone();
        let repo = StorageExportRepository::new(pool.clone());
        repo.create(&export_input("exp-a")).await.expect("create");

        // Force SQLite to accept the outbox INSERT but reject COMMIT via a
        // deferred foreign-key violation.
        sqlx::query("CREATE TABLE guard_parent (id INTEGER PRIMARY KEY)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE guard_child (id INTEGER PRIMARY KEY \
             REFERENCES guard_parent (id) DEFERRABLE INITIALLY DEFERRED)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TRIGGER guard_audit_outbox AFTER INSERT ON audit_outbox \
             BEGIN INSERT INTO guard_child (id) VALUES (1); END",
        )
        .execute(&pool)
        .await
        .unwrap();

        let mut replacement = export_input("exp-a");
        replacement.enabled = false;
        let error = repo
            .replace_with_audit(
                &replacement,
                Some(&audit_insert("ob-replace-fail", "exp-a")),
            )
            .await
            .expect_err("replace commit must fail with audit");
        assert!(
            format!("{error:?}").contains("FOREIGN KEY") || format!("{error:?}").contains("commit")
        );
        let stored = repo.get("exp-a").await.expect("get").expect("row");
        assert!(
            stored.enabled,
            "failed evidence commit must roll back the replace"
        );
        assert_eq!(outbox_count(&pool).await, 0);

        let error = repo
            .delete_with_audit("exp-a", Some(&audit_insert("ob-delete-fail", "exp-a")))
            .await
            .expect_err("delete commit must fail with audit");
        assert!(
            format!("{error:?}").contains("FOREIGN KEY") || format!("{error:?}").contains("commit")
        );
        assert!(repo.get("exp-a").await.expect("get").is_some());
        assert_eq!(outbox_count(&pool).await, 0);

        let mut fresh = export_input("exp-b");
        fresh.server = "10.0.0.6".into();
        fresh.export_path = "/export/fresh".into();
        let error = repo
            .create_with_audit(&fresh, Some(&audit_insert("ob-create-fail", "exp-b")))
            .await
            .expect_err("create commit must fail with audit");
        assert!(
            format!("{error:?}").contains("FOREIGN KEY") || format!("{error:?}").contains("commit"),
            "unexpected create error: {error:?}"
        );
        assert!(repo.get("exp-b").await.expect("get").is_none());
        assert_eq!(outbox_count(&pool).await, 0);
    }

    #[tokio::test]
    async fn resolver_uses_canonical_identity_not_mount_path() {
        let db = TestDb::new().await;
        let repo = StorageExportRepository::new(db.pool.clone());
        repo.create(&export_input("exp-a")).await.expect("create");

        let alpha = live_node(&db.pool, "node-alpha").await;
        let beta = live_node(&db.pool, "node-beta").await;
        let mounts = NfsMountRepository::new(db.pool.clone());
        mounts
            .upsert(&mount(alpha, "/mnt/alpha", 9_001))
            .await
            .expect("alpha facts");
        // Same export, different absolute mount path — the whole point of
        // the portable resolver.
        mounts
            .upsert(&mount(beta.clone(), "/mnt/beta", 9_001))
            .await
            .expect("beta facts");

        let resolved = repo
            .resolve_for_node("exp-a", &beta, "test")
            .await
            .expect("linked resolution must ignore mount path");
        assert_eq!(resolved.mount.mount_path, "/mnt/beta");
        assert_eq!(resolved.export.export_id, "exp-a");
    }

    #[tokio::test]
    async fn resolver_ignores_fsid_and_does_not_claim_dataset_lineage() {
        let db = TestDb::new().await;
        let repo = StorageExportRepository::new(db.pool.clone());
        repo.create(&export_input("exp-a")).await.expect("create");

        let alpha = live_node(&db.pool, "node-alpha").await;
        let beta = live_node(&db.pool, "node-beta").await;
        let mounts = NfsMountRepository::new(db.pool.clone());
        mounts
            .upsert(&NfsMountInput {
                fsid: "00000000000000ab".into(),
                ..mount(alpha, "/mnt/alpha", 9_001)
            })
            .await
            .expect("alpha facts");
        // Same canonical export, different absolute mount path AND a different
        // nonzero fsid. The portable resolver binds `(server, export_path)`
        // only: it cannot prove both mounts expose the same underlying dataset,
        // and must not treat per-node fsid equality/inequality as lineage.
        mounts
            .upsert(&NfsMountInput {
                export_source: "10.0.0.5:/export/chv/".into(),
                fsid: "00000000000000cd".into(),
                ..mount(beta.clone(), "/mnt/beta", 9_001)
            })
            .await
            .expect("beta facts");

        let resolved = repo
            .resolve_for_node("exp-a", &beta, "test")
            .await
            .expect("canonical identity resolves despite a different node fsid");
        assert_eq!(resolved.mount.mount_path, "/mnt/beta");
        assert_eq!(resolved.mount.fsid, "00000000000000cd");
        assert_eq!(resolved.export.export_id, "exp-a");

        // A different canonical export is still refused as not mounted here,
        // regardless of any fsid similarity.
        let mut other = export_input("exp-other");
        other.export_path = "/export/other".into();
        repo.create(&other).await.expect("create other");
        let error = repo
            .resolve_for_node("exp-other", &beta, "test")
            .await
            .expect_err("different canonical identity must not resolve by fsid");
        assert_eq!(error.code(), "NFS_EXPORT_UNMOUNTED");
    }

    #[tokio::test]
    async fn resolver_preserves_uid_mismatch_across_mount_paths() {
        let db = TestDb::new().await;
        let repo = StorageExportRepository::new(db.pool.clone());
        repo.create(&export_input("exp-a")).await.expect("create");

        let alpha = live_node(&db.pool, "node-alpha").await;
        let beta = live_node(&db.pool, "node-beta").await;
        let mounts = NfsMountRepository::new(db.pool.clone());
        mounts
            .upsert(&mount(alpha, "/mnt/alpha", 9_001))
            .await
            .expect("alpha facts");
        mounts
            .upsert(&mount(beta.clone(), "/mnt/beta", 9_101))
            .await
            .expect("beta facts");

        let error = repo
            .resolve_for_node("exp-a", &beta, "test")
            .await
            .expect_err("divergent uid on the same canonical export must refuse");
        assert_eq!(error.code(), "NFS_UID_MISMATCH");
        assert!(error.to_string().contains("node-alpha"));
        assert!(error.to_string().contains("node-beta"));
    }

    #[tokio::test]
    async fn resolver_refuses_unknown_disabled_wrong_and_ambiguous_exports() {
        let db = TestDb::new().await;
        let repo = StorageExportRepository::new(db.pool.clone());
        let node = live_node(&db.pool, "node-alpha").await;
        let mounts = NfsMountRepository::new(db.pool.clone());
        mounts
            .upsert(&mount(node.clone(), "/mnt/alpha", 9_001))
            .await
            .expect("facts");

        assert_eq!(
            repo.resolve_for_node("missing", &node, "test")
                .await
                .expect_err("unknown")
                .code(),
            "NFS_EXPORT_UNKNOWN"
        );

        let mut disabled = export_input("exp-disabled");
        disabled.enabled = false;
        repo.create(&disabled).await.expect("create disabled");
        assert_eq!(
            repo.resolve_for_node("exp-disabled", &node, "test")
                .await
                .expect_err("disabled")
                .code(),
            "NFS_EXPORT_DISABLED"
        );

        let mut wrong = export_input("exp-wrong");
        wrong.export_path = "/export/other".into();
        repo.create(&wrong).await.expect("create wrong");
        assert_eq!(
            repo.resolve_for_node("exp-wrong", &node, "test")
                .await
                .expect_err("wrong export mounted")
                .code(),
            "NFS_EXPORT_UNMOUNTED"
        );
    }

    #[tokio::test]
    async fn resolver_fails_closed_on_ambiguous_canonical_identity() {
        let db = TestDb::new().await;
        let repo = StorageExportRepository::new(db.pool.clone());
        let node = live_node(&db.pool, "node-alpha").await;
        NfsMountRepository::new(db.pool.clone())
            .upsert(&NfsMountInput {
                export_source: "nfs.example:/srv/nfs".into(),
                ..mount(node.clone(), "/mnt/alpha", 9_001)
            })
            .await
            .expect("facts");

        // The table's text uniqueness cannot catch these two spellings, but
        // they canonicalize to the same identity. Simulate a direct/legacy
        // write so the resolver must fail closed instead of picking one.
        for (export_id, server, export_path) in [
            ("exp-a", "nfs.example", "/srv/nfs"),
            ("exp-b", "NFS.EXAMPLE", "/srv/nfs/"),
        ] {
            sqlx::query(
                "INSERT INTO exports (export_id, server, export_path, enabled) \
                 VALUES (?, ?, ?, 1)",
            )
            .bind(export_id)
            .bind(server)
            .bind(export_path)
            .execute(&db.pool)
            .await
            .expect("insert canonical-identity twin");
        }

        let error = repo
            .resolve_for_node("exp-a", &node, "test")
            .await
            .expect_err("two refs with one canonical identity must refuse");
        assert_eq!(error.code(), "NFS_EXPORT_IDENTITY_MISMATCH");
        assert!(error.to_string().contains("ambiguous"));
        assert!(error.to_string().contains("nfs.example:/srv/nfs"));
    }

    #[tokio::test]
    async fn delete_refuses_a_still_referenced_export() {
        let db = TestDb::new().await;
        let repo = StorageExportRepository::new(db.pool.clone());
        repo.create(&export_input("exp-a")).await.expect("create");
        let node = live_node(&db.pool, "node-alpha").await;
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, \
             volume_kind, storage_class, export_ref, updated_at) \
             VALUES ('vol-a', ?, 'vol-a', 1, 'data', 'nfs', 'exp-a', \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(node.as_str())
        .execute(&db.pool)
        .await
        .expect("volume");

        let error = repo.delete("exp-a").await.expect_err("referenced");
        assert!(matches!(error, StoreError::Conflict { .. }));
    }

    #[tokio::test]
    async fn resolver_refuses_missing_mount_report() {
        let db = TestDb::new().await;
        let repo = StorageExportRepository::new(db.pool.clone());
        repo.create(&export_input("exp-a")).await.expect("create");
        let node = live_node(&db.pool, "node-alpha").await;

        let error = repo
            .resolve_for_node("exp-a", &node, "test")
            .await
            .expect_err("missing mount report must fail closed");
        assert_eq!(error.code(), "NFS_FACTS_STALE");
        assert!(error.to_string().contains("has no NFS mount report"));
    }

    #[tokio::test]
    async fn resolver_refuses_stale_facts() {
        let db = TestDb::new().await;
        let repo = StorageExportRepository::new(db.pool.clone());
        repo.create(&export_input("exp-a")).await.expect("create");
        let node = live_node(&db.pool, "node-alpha").await;
        let now_ms = chv_common::now_unix_ms();
        let mut stale = mount(node.clone(), "/mnt/alpha", 9_001);
        stale.validated_unix_ms = now_ms - NFS_MOUNT_STALE_AFTER_MS - 1_000;
        NfsMountRepository::new(db.pool.clone())
            .upsert(&stale)
            .await
            .expect("stale facts");

        let error = repo
            .resolve_for_node_at("exp-a", &node, "test", now_ms)
            .await
            .expect_err("stale NFS facts must fail closed");
        assert_eq!(error.code(), "NFS_FACTS_STALE");
        assert!(error.to_string().contains("stale"));
    }

    #[tokio::test]
    async fn resolver_refuses_ineligible_mount_status() {
        let db = TestDb::new().await;
        let repo = StorageExportRepository::new(db.pool.clone());
        repo.create(&export_input("exp-a")).await.expect("create");
        let node = live_node(&db.pool, "node-alpha").await;
        let mut ineligible = mount(node.clone(), "/mnt/alpha", 9_001);
        ineligible.status = NfsMountStatus::ReadOnly;
        NfsMountRepository::new(db.pool.clone())
            .upsert(&ineligible)
            .await
            .expect("read-only facts");

        let error = repo
            .resolve_for_node("exp-a", &node, "test")
            .await
            .expect_err("ineligible mount status must fail closed");
        assert_eq!(error.code(), "NFS_EXPORT_UNMOUNTED");
        assert!(error.to_string().contains("status=read_only"));
    }

    #[tokio::test]
    async fn resolver_refuses_missing_advertised_nfs_class() {
        let db = TestDb::new().await;
        let repo = StorageExportRepository::new(db.pool.clone());
        repo.create(&export_input("exp-a")).await.expect("create");
        let node = live_node(&db.pool, "node-alpha").await;
        NfsMountRepository::new(db.pool.clone())
            .upsert(&mount(node.clone(), "/mnt/alpha", 9_001))
            .await
            .expect("fresh facts");
        sqlx::query("UPDATE node_inventory SET storage_classes = '[\"local\"]' WHERE node_id = ?")
            .bind(node.as_str())
            .execute(&db.pool)
            .await
            .expect("remove advertised nfs class");

        let error = repo
            .resolve_for_node("exp-a", &node, "test")
            .await
            .expect_err("missing advertised nfs class must fail closed");
        assert_eq!(error.code(), "NFS_FACTS_STALE");
        assert!(error
            .to_string()
            .contains("does not advertise storage class nfs"));
    }

    #[tokio::test]
    async fn resolver_refuses_disabled_and_deleted_export() {
        let db = TestDb::new().await;
        let repo = StorageExportRepository::new(db.pool.clone());
        repo.create(&export_input("exp-a")).await.expect("create");
        let node = live_node(&db.pool, "node-alpha").await;
        NfsMountRepository::new(db.pool.clone())
            .upsert(&mount(node.clone(), "/mnt/alpha", 9_001))
            .await
            .expect("fresh facts");
        repo.resolve_for_node("exp-a", &node, "test")
            .await
            .expect("live export resolves");

        let mut disabled = export_input("exp-a");
        disabled.enabled = false;
        repo.replace(&disabled).await.expect("disable");
        assert_eq!(
            repo.resolve_for_node("exp-a", &node, "test")
                .await
                .expect_err("disabled export must refuse")
                .code(),
            "NFS_EXPORT_DISABLED"
        );

        repo.delete("exp-a").await.expect("delete unreferenced");
        assert_eq!(
            repo.resolve_for_node("exp-a", &node, "test")
                .await
                .expect_err("deleted export must refuse")
                .code(),
            "NFS_EXPORT_UNKNOWN"
        );
    }

    #[tokio::test]
    async fn cleanup_mode_allows_disabled_export_but_preserves_all_safety_gates() {
        let db = TestDb::new().await;
        let repo = StorageExportRepository::new(db.pool.clone());
        repo.create(&export_input("exp-a")).await.expect("create");
        let node = live_node(&db.pool, "node-alpha").await;
        let mounts = NfsMountRepository::new(db.pool.clone());
        mounts
            .upsert(&mount(node.clone(), "/mnt/alpha", 9_001))
            .await
            .expect("fresh facts");

        // Placement requires enabled; cleanup resolves the existing durable
        // linkage after the export is disabled.
        let mut disabled = export_input("exp-a");
        disabled.enabled = false;
        repo.replace(&disabled).await.expect("disable");
        assert_eq!(
            repo.resolve_for_node_in_mode(
                "exp-a",
                &node,
                "placement",
                ExportResolveMode::Placement,
            )
            .await
            .expect_err("placement must refuse a disabled export")
            .code(),
            "NFS_EXPORT_DISABLED"
        );
        let cleaned = repo
            .resolve_for_node_in_mode("exp-a", &node, "cleanup", ExportResolveMode::Cleanup)
            .await
            .expect("cleanup may release a disabled export with unchanged identity");
        assert_eq!(cleaned.mount.mount_path, "/mnt/alpha");

        // Unknown identity still fails closed in cleanup.
        assert_eq!(
            repo.resolve_for_node_in_mode("missing", &node, "cleanup", ExportResolveMode::Cleanup,)
                .await
                .expect_err("unknown export")
                .code(),
            "NFS_EXPORT_UNKNOWN"
        );

        // A different observed export identity is still "unmounted", not a
        // reason to clean up different bytes.
        let wrong = NfsMountInput {
            export_source: "10.0.0.5:/export/other".into(),
            ..mount(node.clone(), "/mnt/alpha", 9_001)
        };
        mounts.upsert(&wrong).await.expect("wrong facts");
        assert_eq!(
            repo.resolve_for_node_in_mode("exp-a", &node, "cleanup", ExportResolveMode::Cleanup,)
                .await
                .expect_err("different observed identity")
                .code(),
            "NFS_EXPORT_UNMOUNTED"
        );

        // Freshness, eligibility, advertised-class, and UID checks are all
        // retained in cleanup mode.
        let now_ms = chv_common::now_unix_ms();
        let mut stale = mount(node.clone(), "/mnt/alpha", 9_001);
        stale.validated_unix_ms = now_ms - NFS_MOUNT_STALE_AFTER_MS - 1_000;
        mounts.upsert(&stale).await.expect("stale facts");
        assert_eq!(
            repo.resolve_for_node_at_in_mode(
                "exp-a",
                &node,
                "cleanup",
                now_ms,
                ExportResolveMode::Cleanup,
            )
            .await
            .expect_err("stale facts")
            .code(),
            "NFS_FACTS_STALE"
        );

        let mut ineligible = mount(node.clone(), "/mnt/alpha", 9_001);
        ineligible.status = NfsMountStatus::ReadOnly;
        mounts.upsert(&ineligible).await.expect("read-only facts");
        assert_eq!(
            repo.resolve_for_node_in_mode("exp-a", &node, "cleanup", ExportResolveMode::Cleanup,)
                .await
                .expect_err("ineligible facts")
                .code(),
            "NFS_EXPORT_UNMOUNTED"
        );

        mounts
            .upsert(&mount(node.clone(), "/mnt/alpha", 9_001))
            .await
            .expect("fresh facts again");
        sqlx::query("UPDATE node_inventory SET storage_classes = '[\"local\"]' WHERE node_id = ?")
            .bind(node.as_str())
            .execute(&db.pool)
            .await
            .expect("remove advertised nfs class");
        assert_eq!(
            repo.resolve_for_node_in_mode("exp-a", &node, "cleanup", ExportResolveMode::Cleanup,)
                .await
                .expect_err("advertised class check")
                .code(),
            "NFS_FACTS_STALE"
        );
        sqlx::query("UPDATE node_inventory SET storage_classes = '[\"nfs\"]' WHERE node_id = ?")
            .bind(node.as_str())
            .execute(&db.pool)
            .await
            .expect("restore advertised nfs class");

        let other = live_node(&db.pool, "node-beta").await;
        mounts
            .upsert(&mount(other, "/mnt/beta", 9_101))
            .await
            .expect("uid mismatch peer facts");
        assert_eq!(
            repo.resolve_for_node_in_mode("exp-a", &node, "cleanup", ExportResolveMode::Cleanup,)
                .await
                .expect_err("uid mismatch")
                .code(),
            "NFS_UID_MISMATCH"
        );

        // Remove the peer's UID divergence so the next assertion isolates
        // canonical-identity ambiguity.
        sqlx::query("DELETE FROM node_nfs_mounts WHERE node_id = 'node-beta'")
            .execute(&db.pool)
            .await
            .expect("remove uid mismatch peer");

        // Ambiguous canonical identity must refuse in both modes.
        sqlx::query(
            "INSERT INTO exports (export_id, server, export_path, enabled) \
             VALUES ('exp-twin', '10.0.0.5', '/export/chv/', 0)",
        )
        .execute(&db.pool)
        .await
        .expect("insert ambiguous twin");
        assert_eq!(
            repo.resolve_for_node_in_mode("exp-a", &node, "cleanup", ExportResolveMode::Cleanup,)
                .await
                .expect_err("ambiguous identity")
                .code(),
            "NFS_EXPORT_IDENTITY_MISMATCH"
        );
    }

    #[tokio::test]
    async fn delete_retires_export_after_terminal_volume_delete_tombstones() {
        let db = TestDb::new().await;
        let repo = StorageExportRepository::new(db.pool.clone());
        repo.create(&export_input("exp-a")).await.expect("create");
        let node = live_node(&db.pool, "node-alpha").await;
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, \
             volume_kind, storage_class, export_ref, updated_at) \
             VALUES ('vol-a', ?, 'vol-a', 1, 'data', 'nfs', 'exp-a', \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(node.as_str())
        .execute(&db.pool)
        .await
        .expect("volume");
        // Without a terminal Succeeded DeleteVolume tombstone the row is live
        // and retirement is refused.
        assert!(matches!(
            repo.delete("exp-a").await.expect_err("live reference"),
            StoreError::Conflict { .. }
        ));

        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, \
              operation_type, status, requested_by, desired_generation, \
              requested_at, created_at, updated_at) \
             VALUES ('op-del-a', 'op-del-a', 'volume', 'vol-a', \
                     'DeleteVolume', 'Succeeded', 'tester', 9, \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .execute(&db.pool)
        .await
        .expect("terminal delete tombstone");

        assert!(repo
            .delete_with_audit("exp-a", Some(&audit_insert("ob-retire", "exp-a")))
            .await
            .expect("retirement"));
        assert!(repo.get("exp-a").await.expect("get").is_none());
        let tombstone_ref: Option<String> =
            sqlx::query_scalar("SELECT export_ref FROM volumes WHERE volume_id = 'vol-a'")
                .fetch_one(&db.pool)
                .await
                .expect("tombstone row remains");
        assert_eq!(
            tombstone_ref, None,
            "terminal tombstone linkage is cleared in the retirement transaction"
        );
        let retained: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-a'")
                .fetch_one(&db.pool)
                .await
                .expect("count retained tombstone");
        assert_eq!(retained, 1, "the historical volume row is retained");
        assert_eq!(
            outbox_count(&db.pool).await,
            1,
            "retirement audit committed"
        );
    }

    #[tokio::test]
    async fn delete_audit_failure_rolls_back_tombstone_release_and_export_delete() {
        let db = TestDb::new().await;
        let repo = StorageExportRepository::new(db.pool.clone());
        repo.create(&export_input("exp-a")).await.expect("create");
        let node = live_node(&db.pool, "node-alpha").await;
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, \
             volume_kind, storage_class, export_ref, updated_at) \
             VALUES ('vol-a', ?, 'vol-a', 1, 'data', 'nfs', 'exp-a', \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(node.as_str())
        .execute(&db.pool)
        .await
        .expect("volume");
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, \
              operation_type, status, requested_by, desired_generation, \
              requested_at, created_at, updated_at) \
             VALUES ('op-del-a', 'op-del-a', 'volume', 'vol-a', \
                     'DeleteVolume', 'Succeeded', 'tester', 9, \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .execute(&db.pool)
        .await
        .expect("terminal delete tombstone");
        sqlx::query(
            "CREATE TRIGGER guard_retire_audit BEFORE INSERT ON audit_outbox \
             BEGIN SELECT RAISE(ABORT, 'audit outbox unavailable'); END",
        )
        .execute(&db.pool)
        .await
        .expect("fail audit insert");

        let error = repo
            .delete_with_audit("exp-a", Some(&audit_insert("ob-retire-fail", "exp-a")))
            .await
            .expect_err("audit failure must fail the retirement");
        assert!(
            format!("{error:?}").contains("audit outbox unavailable")
                || format!("{error:?}").contains("ABORT"),
            "unexpected error: {error:?}"
        );
        assert!(repo.get("exp-a").await.expect("get").is_some());
        let tombstone_ref: Option<String> =
            sqlx::query_scalar("SELECT export_ref FROM volumes WHERE volume_id = 'vol-a'")
                .fetch_one(&db.pool)
                .await
                .expect("tombstone row remains");
        assert_eq!(
            tombstone_ref.as_deref(),
            Some("exp-a"),
            "failed audit insert must roll back the tombstone release"
        );
        assert_eq!(outbox_count(&db.pool).await, 0);
    }
}
