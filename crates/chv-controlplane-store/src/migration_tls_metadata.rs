//! Public migration TLS identity metadata (ADR-056 §5/§8).
//!
//! Two JSON documents per node live in the existing generic `system_settings`
//! key/value table under namespaced per-node keys:
//!
//! * `node_migration_tls:<node_id>` — the latest public certificate metadata
//!   reported by the agent inventory;
//! * `node_migration_tls_issued:<node_id>` — the append-only history of public
//!   identities actually issued by the control plane (ADR-056 §4 previous
//!   still-valid generations, §5 preflight verification).
//!
//! Both documents contain only public certificate metadata — never private
//! keys, PEM bodies, or CSR bodies. These documents reuse the existing
//! `system_settings` table; no new schema migration is added. Issued-serial
//! uniqueness is enforced by control-plane issuance checks and transactions,
//! not by a DB-level global unique index.

use chv_controlplane_types::domain::NodeId;
use serde::{Deserialize, Serialize};

use crate::{StoreError, StorePool};

/// Prefix for the namespaced `system_settings` key.
pub const MIGRATION_TLS_METADATA_KEY_PREFIX: &str = "node_migration_tls:";

/// Prefix for the append-only control-plane-issued migration identity history.
pub const MIGRATION_TLS_ISSUED_KEY_PREFIX: &str = "node_migration_tls_issued:";

/// The `system_settings` key for one node.
pub fn migration_tls_metadata_key(node_id: &str) -> String {
    format!("{MIGRATION_TLS_METADATA_KEY_PREFIX}{node_id}")
}

/// The `system_settings` key for one node's issued migration identity history.
pub fn migration_tls_issued_metadata_key(node_id: &str) -> String {
    format!("{MIGRATION_TLS_ISSUED_KEY_PREFIX}{node_id}")
}

/// Public identity metadata for one migration client/server certificate pair
/// issued by the control plane. Persisted at enrollment/rotation in the same
/// transaction as the issued serials; contains no private keys, PEM bodies, or
/// CSR bodies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssuedMigrationTlsMetadata {
    pub node_id: String,
    pub ca_certificate_sha256: String,
    pub ca_not_before_unix_ms: i64,
    pub ca_not_after_unix_ms: i64,
    pub client_certificate_serial: String,
    pub client_certificate_sha256: String,
    pub client_not_before_unix_ms: i64,
    pub client_not_after_unix_ms: i64,
    pub server_certificate_serial: String,
    pub server_certificate_sha256: String,
    pub server_not_before_unix_ms: i64,
    pub server_not_after_unix_ms: i64,
    pub server_ip_sans: Vec<String>,
}

/// Persisted metadata for one live node.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct MigrationTlsMetadataRecord {
    pub node_id: String,
    pub metadata_json: String,
    pub updated_at: String,
}

const UPSERT_METADATA_SQL: &str = r#"
INSERT INTO system_settings (key, value, updated_at)
SELECT $1, $2, strftime('%Y-%m-%dT%H:%M:%SZ','now')
FROM nodes
WHERE node_id = $3 AND removed_at IS NULL
ON CONFLICT (key) DO UPDATE SET
    value = excluded.value,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
WHERE EXISTS (
    SELECT 1 FROM nodes
    WHERE nodes.node_id = $3 AND nodes.removed_at IS NULL
)
"#;

const SELECT_METADATA_SQL: &str = r#"
SELECT key, value, updated_at
FROM system_settings
WHERE key = ?
"#;

const UPSERT_ISSUED_METADATA_SQL: &str = r#"
INSERT INTO system_settings (key, value, updated_at)
VALUES ($1, $2, strftime('%Y-%m-%dT%H:%M:%SZ','now'))
ON CONFLICT (key) DO UPDATE SET
    value = excluded.value,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
"#;

/// Validate a public issued-identity record before it is persisted or used.
pub fn validate_issued_migration_tls_metadata(
    metadata: &IssuedMigrationTlsMetadata,
) -> Result<(), StoreError> {
    let invalid = |reason: &str| StoreError::InvalidConfiguration {
        reason: reason.to_string(),
    };
    if NodeId::new(&metadata.node_id).is_err() {
        return Err(invalid(
            "issued migration TLS metadata has an invalid node id",
        ));
    }
    if metadata.ca_certificate_sha256.trim().is_empty()
        || metadata.client_certificate_sha256.trim().is_empty()
        || metadata.server_certificate_sha256.trim().is_empty()
    {
        return Err(invalid(
            "issued migration TLS metadata is missing a certificate fingerprint",
        ));
    }
    if metadata.client_certificate_serial.trim().is_empty()
        || metadata.server_certificate_serial.trim().is_empty()
    {
        return Err(invalid(
            "issued migration TLS metadata is missing a leaf serial",
        ));
    }
    if metadata.client_certificate_serial.trim() == metadata.server_certificate_serial.trim() {
        return Err(invalid(
            "issued migration TLS client and server serials must be distinct",
        ));
    }
    for (label, not_before, not_after) in [
        (
            "CA",
            metadata.ca_not_before_unix_ms,
            metadata.ca_not_after_unix_ms,
        ),
        (
            "client leaf",
            metadata.client_not_before_unix_ms,
            metadata.client_not_after_unix_ms,
        ),
        (
            "server leaf",
            metadata.server_not_before_unix_ms,
            metadata.server_not_after_unix_ms,
        ),
    ] {
        if not_before <= 0 || not_after <= not_before {
            return Err(StoreError::InvalidConfiguration {
                reason: format!(
                    "issued migration TLS metadata has an invalid {label} validity window"
                ),
            });
        }
    }
    if metadata.server_ip_sans.is_empty()
        || metadata
            .server_ip_sans
            .iter()
            .any(|san| san.trim().is_empty() || san.parse::<std::net::Ipv4Addr>().is_err())
    {
        return Err(invalid(
            "issued migration TLS metadata has a missing or non-IPv4 server IP SAN",
        ));
    }
    Ok(())
}

/// Record the issued migration serials and public identity metadata on an
/// existing transaction. Both writes roll back with the caller's transaction.
pub(crate) async fn record_issued_migration_tls_on(
    conn: &mut sqlx::SqliteConnection,
    metadata: &IssuedMigrationTlsMetadata,
) -> Result<(), StoreError> {
    validate_issued_migration_tls_metadata(metadata)?;
    let live: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM nodes WHERE node_id = ? AND removed_at IS NULL")
            .bind(&metadata.node_id)
            .fetch_optional(&mut *conn)
            .await?;
    if live.is_none() {
        return Err(StoreError::NotFound {
            entity: "node",
            id: metadata.node_id.clone(),
        });
    }
    crate::nodes::record_issued_migration_serials_on_conn(
        conn,
        &metadata.node_id,
        &metadata.client_certificate_serial,
        &metadata.server_certificate_serial,
    )
    .await?;

    let key = migration_tls_issued_metadata_key(&metadata.node_id);
    let existing: Option<String> =
        sqlx::query_scalar("SELECT value FROM system_settings WHERE key = ?")
            .bind(&key)
            .fetch_optional(&mut *conn)
            .await?;
    let mut history =
        match existing {
            None => Vec::new(),
            Some(value) => serde_json::from_str::<Vec<IssuedMigrationTlsMetadata>>(&value)
                .map_err(|error| StoreError::InvalidConfiguration {
                    reason: format!(
                        "corrupt issued migration TLS metadata history for node {}: {error}",
                        metadata.node_id
                    ),
                })?,
        };
    for record in &history {
        validate_issued_migration_tls_metadata(record)?;
        if record.node_id != metadata.node_id {
            return Err(StoreError::InvalidConfiguration {
                reason: format!(
                    "issued migration TLS metadata history for node {} contains a record bound \
                     to node {}",
                    metadata.node_id, record.node_id
                ),
            });
        }
    }
    if !history.iter().any(|record| record == metadata) {
        history.push(metadata.clone());
    }
    let json =
        serde_json::to_string(&history).map_err(|error| StoreError::InvalidConfiguration {
            reason: format!("failed to serialize issued migration TLS metadata: {error}"),
        })?;
    sqlx::query(UPSERT_ISSUED_METADATA_SQL)
        .bind(&key)
        .bind(&json)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

#[derive(Clone)]
pub struct MigrationTlsMetadataRepository {
    pool: StorePool,
}

impl MigrationTlsMetadataRepository {
    pub fn new(pool: StorePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &StorePool {
        &self.pool
    }

    /// Upsert a node's public migration TLS metadata. A tombstones or missing
    /// node is [`StoreError::NotFound`], never a resurrection.
    pub async fn upsert(&self, node_id: &NodeId, metadata_json: &str) -> Result<(), StoreError> {
        let key = migration_tls_metadata_key(node_id.as_str());
        let result = sqlx::query(UPSERT_METADATA_SQL)
            .bind(&key)
            .bind(metadata_json)
            .bind(node_id.as_str())
            .execute(&self.pool)
            .await?;
        if result.rows_affected() == 0 {
            return Err(StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
            });
        }
        Ok(())
    }

    pub async fn get(
        &self,
        node_id: &NodeId,
    ) -> Result<Option<MigrationTlsMetadataRecord>, StoreError> {
        let key = migration_tls_metadata_key(node_id.as_str());
        let row: Option<(String, String, String)> = sqlx::query_as(SELECT_METADATA_SQL)
            .bind(&key)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(
            |(_, metadata_json, updated_at)| MigrationTlsMetadataRecord {
                node_id: node_id.to_string(),
                metadata_json,
                updated_at,
            },
        ))
    }

    /// Withdraw metadata when a node stops reporting it. Idempotent.
    pub async fn delete(&self, node_id: &NodeId) -> Result<(), StoreError> {
        let key = migration_tls_metadata_key(node_id.as_str());
        sqlx::query("DELETE FROM system_settings WHERE key = ?")
            .bind(&key)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Append one control-plane-issued migration identity (serials + public
    /// metadata) atomically for a live node.
    pub async fn record_issued(
        &self,
        metadata: &IssuedMigrationTlsMetadata,
    ) -> Result<(), StoreError> {
        validate_issued_migration_tls_metadata(metadata)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        record_issued_migration_tls_on(&mut tx, metadata).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The public identities the control plane has issued to this node in
    /// issuance order. Missing history is empty; malformed history fails
    /// closed as [`StoreError::InvalidConfiguration`].
    pub async fn list_issued(
        &self,
        node_id: &NodeId,
    ) -> Result<Vec<IssuedMigrationTlsMetadata>, StoreError> {
        let key = migration_tls_issued_metadata_key(node_id.as_str());
        let value: Option<String> =
            sqlx::query_scalar("SELECT value FROM system_settings WHERE key = ?")
                .bind(&key)
                .fetch_optional(&self.pool)
                .await?;
        let Some(value) = value else {
            return Ok(Vec::new());
        };
        let history =
            serde_json::from_str::<Vec<IssuedMigrationTlsMetadata>>(&value).map_err(|error| {
                StoreError::InvalidConfiguration {
                    reason: format!(
                        "corrupt issued migration TLS metadata history for node {node_id}: {error}"
                    ),
                }
            })?;
        for record in &history {
            validate_issued_migration_tls_metadata(record)?;
            if record.node_id != node_id.as_str() {
                return Err(StoreError::InvalidConfiguration {
                    reason: format!(
                        "issued migration TLS metadata history for node {node_id} contains a \
                         record bound to node {}",
                        record.node_id
                    ),
                });
            }
        }
        Ok(history)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TestDb;
    use crate::{NodeRepository, NodeUpsertInput};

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
            .expect("upsert node");
        node_id
    }

    #[tokio::test]
    async fn upsert_get_and_delete_round_trip() {
        let db = TestDb::new().await;
        let node = live_node(&db.pool, "node-a").await;
        let repo = MigrationTlsMetadataRepository::new(db.pool.clone());

        assert_eq!(repo.get(&node).await.expect("get empty"), None);
        repo.upsert(&node, r#"{"state":"READY"}"#)
            .await
            .expect("upsert");
        let record = repo.get(&node).await.expect("get").expect("present");
        assert_eq!(record.metadata_json, r#"{"state":"READY"}"#);
        assert_eq!(record.node_id, "node-a");

        repo.upsert(&node, r#"{"state":"MISSING"}"#)
            .await
            .expect("update");
        assert_eq!(
            repo.get(&node)
                .await
                .expect("get")
                .expect("present")
                .metadata_json,
            r#"{"state":"MISSING"}"#
        );

        repo.delete(&node).await.expect("delete");
        assert_eq!(repo.get(&node).await.expect("get after delete"), None);
    }

    #[tokio::test]
    async fn a_tombstoned_node_cannot_report_or_keep_metadata() {
        let db = TestDb::new().await;
        let node = live_node(&db.pool, "node-a").await;
        let repo = MigrationTlsMetadataRepository::new(db.pool.clone());
        repo.upsert(&node, r#"{"state":"READY"}"#)
            .await
            .expect("upsert");

        sqlx::query("UPDATE nodes SET removed_at = '2026-12-11T00:00:00Z' WHERE node_id = ?")
            .bind(node.as_str())
            .execute(&db.pool)
            .await
            .expect("tombstone");

        let error = repo
            .upsert(&node, r#"{"state":"READY"}"#)
            .await
            .expect_err("tombstoned node must not report metadata");
        assert!(matches!(error, StoreError::NotFound { .. }), "{error:?}");
        let record = repo.get(&node).await.expect("get").expect("present");
        assert_eq!(record.metadata_json, r#"{"state":"READY"}"#);
    }

    fn metadata(node_id: &str, tag: &str) -> IssuedMigrationTlsMetadata {
        IssuedMigrationTlsMetadata {
            node_id: node_id.to_string(),
            ca_certificate_sha256: "a".repeat(64),
            ca_not_before_unix_ms: 1_700_000_000_000,
            ca_not_after_unix_ms: 4_102_444_800_000,
            client_certificate_serial: format!("{tag}-client-serial"),
            client_certificate_sha256: "b".repeat(64),
            client_not_before_unix_ms: 1_700_000_000_000,
            client_not_after_unix_ms: 4_102_444_800_000,
            server_certificate_serial: format!("{tag}-server-serial"),
            server_certificate_sha256: "c".repeat(64),
            server_not_before_unix_ms: 1_700_000_000_000,
            server_not_after_unix_ms: 4_102_444_800_000,
            server_ip_sans: vec!["10.44.0.12".to_string()],
        }
    }

    #[tokio::test]
    async fn issued_history_is_append_only_deduplicated_and_public_only() {
        let db = TestDb::new().await;
        let node = live_node(&db.pool, "node-a").await;
        let repo = MigrationTlsMetadataRepository::new(db.pool.clone());
        let first = metadata("node-a", "one");
        let second = metadata("node-a", "two");

        repo.record_issued(&first).await.expect("record first");
        repo.record_issued(&first)
            .await
            .expect("identical record is idempotent");
        repo.record_issued(&second).await.expect("record second");
        assert_eq!(
            repo.list_issued(&node).await.expect("list"),
            vec![first.clone(), second.clone()],
            "prior issued generations remain available in issuance order"
        );

        let serials: Vec<(String, String)> = sqlx::query_as(
            "SELECT serial, kind FROM node_certificate_issued_serials ORDER BY rowid",
        )
        .fetch_all(&db.pool)
        .await
        .expect("read issued serials");
        assert_eq!(
            serials,
            vec![
                ("one-client-serial".to_string(), "client".to_string()),
                ("one-server-serial".to_string(), "server".to_string()),
                ("two-client-serial".to_string(), "client".to_string()),
                ("two-server-serial".to_string(), "server".to_string()),
            ]
        );

        let raw: String = sqlx::query_scalar("SELECT value FROM system_settings WHERE key = ?")
            .bind(migration_tls_issued_metadata_key("node-a"))
            .fetch_one(&db.pool)
            .await
            .expect("stored issued history");
        for forbidden in [
            "BEGIN CERTIFICATE",
            "BEGIN PRIVATE KEY",
            "BEGIN CERTIFICATE REQUEST",
            "PRIVATE KEY",
            "CERTIFICATE REQUEST",
        ] {
            assert!(
                !raw.contains(forbidden),
                "issued history leaked {forbidden}"
            );
        }
    }

    #[tokio::test]
    async fn invalid_or_malformed_issued_history_fails_closed() {
        let db = TestDb::new().await;
        let node = live_node(&db.pool, "node-a").await;
        let repo = MigrationTlsMetadataRepository::new(db.pool.clone());
        let key = migration_tls_issued_metadata_key("node-a");

        let invalid = IssuedMigrationTlsMetadata {
            client_certificate_serial: "same".into(),
            server_certificate_serial: "same".into(),
            ..metadata("node-a", "invalid")
        };
        let error = repo
            .record_issued(&invalid)
            .await
            .expect_err("invalid metadata is rejected");
        assert!(matches!(error, StoreError::InvalidConfiguration { .. }));
        assert!(repo.list_issued(&node).await.unwrap().is_empty());

        sqlx::query("INSERT INTO system_settings (key, value) VALUES (?, ?)")
            .bind(&key)
            .bind("{not-json")
            .execute(&db.pool)
            .await
            .expect("insert corrupt history");
        let error = repo
            .list_issued(&node)
            .await
            .expect_err("malformed history fails closed on read");
        assert!(matches!(error, StoreError::InvalidConfiguration { .. }));
        let error = repo
            .record_issued(&metadata("node-a", "after-corrupt"))
            .await
            .expect_err("malformed history fails closed on append");
        assert!(matches!(error, StoreError::InvalidConfiguration { .. }));

        let invalid_record = serde_json::to_string(&vec![invalid]).unwrap();
        sqlx::query("UPDATE system_settings SET value = ? WHERE key = ?")
            .bind(invalid_record)
            .bind(&key)
            .execute(&db.pool)
            .await
            .expect("replace with semantically invalid record");
        let error = repo
            .list_issued(&node)
            .await
            .expect_err("invalid stored record fails closed on read");
        assert!(matches!(error, StoreError::InvalidConfiguration { .. }));

        let misbound = metadata("node-b", "misbound");
        sqlx::query("UPDATE system_settings SET value = ? WHERE key = ?")
            .bind(serde_json::to_string(&vec![misbound]).unwrap())
            .bind(&key)
            .execute(&db.pool)
            .await
            .expect("replace with misbound record");
        let error = repo
            .record_issued(&metadata("node-a", "after-misbound"))
            .await
            .expect_err("misbound stored record fails closed on append");
        assert!(matches!(error, StoreError::InvalidConfiguration { .. }));
        let error = repo
            .list_issued(&node)
            .await
            .expect_err("misbound stored record fails closed on read");
        assert!(matches!(error, StoreError::InvalidConfiguration { .. }));
    }

    #[tokio::test]
    async fn record_issued_requires_a_live_node() {
        let db = TestDb::new().await;
        let repo = MigrationTlsMetadataRepository::new(db.pool.clone());
        let error = repo
            .record_issued(&metadata("node-missing", "missing"))
            .await
            .expect_err("unknown node cannot receive issued metadata");
        assert!(matches!(error, StoreError::NotFound { .. }), "{error:?}");
    }
}
