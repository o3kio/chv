//! Migration-network endpoint facts (paper trail: E09,
//! `live-migration-cluster-spec` §5.7).
//!
//! One row per node holding the agent's reported `[migration]
//! advertise_address`. An absent row means the node has not reported one, and
//! every shared-storage migration involving that node is refused
//! (`MIGRATION_NETWORK_UNISOLATED`) — fail closed, no default.
//!
//! Freshness is not baked into the row: the caller passes the age bound (the
//! E05 inventory staleness bound is 45 s), exactly like the NFS mount facts.

use std::net::Ipv4Addr;

use chv_controlplane_types::domain::NodeId;

use crate::{StoreError, StorePool};

/// Tolerated future clock skew for `validated_unix_ms`; a row further in the
/// future is stale rather than fresh forever.
pub const MIGRATION_ENDPOINT_FUTURE_SKEW_MS: i64 = 5 * 60 * 1000;

/// The freshness bound the migration-network proof enforces, in milliseconds.
/// It is the E05 inventory staleness bound expressed in the unit
/// [`MigrationEndpointRecord::is_fresh`] takes.
pub const MIGRATION_ENDPOINT_STALE_AFTER_MS: i64 =
    chv_controlplane_types::cluster::INVENTORY_STALE_AFTER_SECONDS * 1000;

/// One report from the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationEndpointInput {
    pub node_id: NodeId,
    /// The advertised IPv4 address (already parsed by the service; the wire
    /// form is the agent's inventory report).
    pub advertise_address: Ipv4Addr,
    pub validated_unix_ms: i64,
}

/// Persisted migration endpoint facts.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct MigrationEndpointRecord {
    pub node_id: String,
    pub advertise_address: String,
    pub validated_unix_ms: i64,
    pub updated_at: String,
}

impl MigrationEndpointRecord {
    /// Freshness against a caller-supplied bound; equal to the bound is fresh.
    ///
    /// A timestamp in the near future (within
    /// [`MIGRATION_ENDPOINT_FUTURE_SKEW_MS`]) is fresh, a row further in the
    /// future is stale.
    pub fn is_fresh(&self, now_ms: i64, max_age_ms: i64) -> bool {
        if self.validated_unix_ms > now_ms.saturating_add(MIGRATION_ENDPOINT_FUTURE_SKEW_MS) {
            return false;
        }
        now_ms.saturating_sub(self.validated_unix_ms) <= max_age_ms
    }

    /// The parsed advertised address. A stored value that no longer parses is
    /// treated as absent by the caller (fail closed).
    pub fn address(&self) -> Option<Ipv4Addr> {
        self.advertise_address.parse().ok()
    }
}

const UPSERT_ENDPOINT_SQL: &str = r#"
INSERT INTO node_migration_endpoints (node_id, advertise_address, validated_unix_ms)
SELECT $1, $2, $3
FROM nodes
WHERE node_id = $1 AND removed_at IS NULL
ON CONFLICT (node_id) DO UPDATE SET
    advertise_address = excluded.advertise_address,
    validated_unix_ms = excluded.validated_unix_ms,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
WHERE EXISTS (
    SELECT 1 FROM nodes
    WHERE nodes.node_id = excluded.node_id AND nodes.removed_at IS NULL
)
"#;

const SELECT_ENDPOINT_SQL: &str = r#"
SELECT node_id, advertise_address, validated_unix_ms, updated_at
FROM node_migration_endpoints
WHERE node_id = ?
"#;

#[derive(Clone)]
pub struct MigrationEndpointRepository {
    pool: StorePool,
}

impl MigrationEndpointRepository {
    pub fn new(pool: StorePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &StorePool {
        &self.pool
    }

    /// Upsert facts for a live node. A tombstoned or missing node is a
    /// [`StoreError::NotFound`], never a resurrection.
    pub async fn upsert(&self, input: &MigrationEndpointInput) -> Result<(), StoreError> {
        let result = sqlx::query(UPSERT_ENDPOINT_SQL)
            .bind(input.node_id.as_str())
            .bind(input.advertise_address.to_string())
            .bind(input.validated_unix_ms)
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

    pub async fn get(
        &self,
        node_id: &NodeId,
    ) -> Result<Option<MigrationEndpointRecord>, StoreError> {
        let record = sqlx::query_as::<_, MigrationEndpointRecord>(SELECT_ENDPOINT_SQL)
            .bind(node_id.as_str())
            .fetch_optional(&self.pool)
            .await?;
        Ok(record)
    }

    /// Remove facts when a node stops reporting them. Idempotent.
    pub async fn delete(&self, node_id: &NodeId) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM node_migration_endpoints WHERE node_id = ?")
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

    fn input(node_id: &NodeId, address: &str, validated_unix_ms: i64) -> MigrationEndpointInput {
        MigrationEndpointInput {
            node_id: node_id.clone(),
            advertise_address: address.parse().expect("valid address"),
            validated_unix_ms,
        }
    }

    #[tokio::test]
    async fn upsert_get_and_delete_round_trip() {
        let db = TestDb::new().await;
        let node = live_node(&db.pool, "node-a").await;
        let repo = MigrationEndpointRepository::new(db.pool.clone());

        assert_eq!(repo.get(&node).await.expect("get empty"), None);
        repo.upsert(&input(&node, "10.44.0.1", 1_700_000_000_000))
            .await
            .expect("upsert");
        let record = repo.get(&node).await.expect("get").expect("present");
        assert_eq!(record.address(), Some("10.44.0.1".parse().unwrap()));
        assert!(record.is_fresh(1_700_000_010_000, 45_000));

        repo.delete(&node).await.expect("delete");
        assert_eq!(repo.get(&node).await.expect("get after delete"), None);
    }

    #[tokio::test]
    async fn freshness_is_bounded_in_both_directions() {
        let db = TestDb::new().await;
        let node = live_node(&db.pool, "node-a").await;
        let repo = MigrationEndpointRepository::new(db.pool.clone());
        repo.upsert(&input(&node, "10.44.0.1", 1_700_000_000_000))
            .await
            .expect("upsert");
        let record = repo.get(&node).await.expect("get").expect("present");

        assert!(record.is_fresh(1_700_000_045_000, 45_000), "equal is fresh");
        assert!(
            !record.is_fresh(1_700_000_045_001, 45_000),
            "older is stale"
        );
        assert!(
            !record.is_fresh(1_699_000_000_000, 45_000),
            "far-future timestamps are stale, not fresh forever"
        );
    }

    #[tokio::test]
    async fn a_tombstoned_node_cannot_report_or_keep_facts() {
        let db = TestDb::new().await;
        let node = live_node(&db.pool, "node-a").await;
        let repo = MigrationEndpointRepository::new(db.pool.clone());
        repo.upsert(&input(&node, "10.44.0.1", 1_700_000_000_000))
            .await
            .expect("upsert");

        sqlx::query("UPDATE nodes SET removed_at = '2026-12-11T00:00:00Z' WHERE node_id = ?")
            .bind(node.as_str())
            .execute(&db.pool)
            .await
            .expect("tombstone");

        let error = repo
            .upsert(&input(&node, "10.44.0.2", 1_700_000_001_000))
            .await
            .expect_err("tombstoned node must not report facts");
        assert!(matches!(error, StoreError::NotFound { .. }), "{error:?}");
        let record = repo.get(&node).await.expect("get").expect("present");
        assert_eq!(
            record.address(),
            Some("10.44.0.1".parse().unwrap()),
            "a refused report must not overwrite the last live facts"
        );
    }
}
