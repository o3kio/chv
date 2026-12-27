//! Node hugepage inventory persistence (#1256 slice 2).
//!
//! Mirrors the ordered `node_nfs_mounts` discipline: one atomic replace of the
//! inventory row plus its pools for accepted `OK` reports; absent or non-`OK`
//! reports withdraw the node's rows so stale facts are never trusted.

use std::fmt;
use std::str::FromStr;

use chv_controlplane_types::domain::NodeId;

use crate::{StoreError, StorePool};

/// Tolerated future clock skew, matching the inventory ingest clamp.
pub const HUGEPAGE_INVENTORY_FUTURE_SKEW_MS: i64 = 5 * 60 * 1000;

/// Freshness bound: the E05 inventory staleness bound (45 s).
pub const HUGEPAGE_INVENTORY_STALE_AFTER_MS: i64 =
    chv_controlplane_types::cluster::INVENTORY_STALE_AFTER_SECONDS * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HugepageProbeStatus {
    Unspecified,
    Ok,
    Partial,
    Unavailable,
}

impl HugepageProbeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unspecified => "unspecified",
            Self::Ok => "ok",
            Self::Partial => "partial",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownHugepageProbeStatus(pub String);

impl fmt::Display for UnknownHugepageProbeStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown hugepage probe status {:?}", self.0)
    }
}

impl std::error::Error for UnknownHugepageProbeStatus {}

impl FromStr for HugepageProbeStatus {
    type Err = UnknownHugepageProbeStatus;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Ok(match raw {
            "unspecified" => Self::Unspecified,
            "ok" => Self::Ok,
            "partial" => Self::Partial,
            "unavailable" => Self::Unavailable,
            other => return Err(UnknownHugepageProbeStatus(other.to_string())),
        })
    }
}

impl TryFrom<String> for HugepageProbeStatus {
    type Error = UnknownHugepageProbeStatus;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        raw.parse()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HugepagePoolInput {
    pub page_size_bytes: i64,
    pub total_pages: i64,
    pub free_pages: i64,
    pub reserved_pages: i64,
    pub surplus_pages: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HugepageInventoryInput {
    pub node_id: NodeId,
    pub default_page_size_bytes: i64,
    pub probed_unix_ms: i64,
    pub status: HugepageProbeStatus,
    pub detail: Option<String>,
    pub pools: Vec<HugepagePoolInput>,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct HugepagePoolRecord {
    pub node_id: String,
    pub page_size_bytes: i64,
    pub total_pages: i64,
    pub free_pages: i64,
    pub reserved_pages: i64,
    pub surplus_pages: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HugepageInventoryRecord {
    pub node_id: String,
    pub default_page_size_bytes: i64,
    pub probed_unix_ms: i64,
    pub status: HugepageProbeStatus,
    pub detail: Option<String>,
    pub updated_at: String,
    pub pools: Vec<HugepagePoolRecord>,
}

impl HugepageInventoryRecord {
    pub fn is_fresh(&self, now_ms: i64, max_age_ms: i64) -> bool {
        if self.probed_unix_ms > now_ms.saturating_add(HUGEPAGE_INVENTORY_FUTURE_SKEW_MS) {
            return false;
        }
        now_ms.saturating_sub(self.probed_unix_ms) <= max_age_ms
    }

    pub fn is_ok(&self) -> bool {
        self.status == HugepageProbeStatus::Ok
    }

    pub fn pool(&self, page_size_bytes: i64) -> Option<&HugepagePoolRecord> {
        self.pools
            .iter()
            .find(|pool| pool.page_size_bytes == page_size_bytes)
    }
}

#[derive(Clone)]
pub struct HugepageInventoryRepository {
    pool: StorePool,
}

impl HugepageInventoryRepository {
    pub fn new(pool: StorePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &StorePool {
        &self.pool
    }

    /// Atomically replace one node's inventory and pool facts for an accepted
    /// `OK` report. Missing or tombstoned nodes fail closed with NotFound.
    pub async fn replace(&self, input: &HugepageInventoryInput) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        let result = sqlx::query(
            r#"INSERT INTO node_hugepage_inventory
               (node_id, default_page_size_bytes, probed_unix_ms, status, detail)
               SELECT $1, $2, $3, $4, $5 FROM nodes
               WHERE node_id = $1 AND removed_at IS NULL
               ON CONFLICT (node_id) DO UPDATE SET
                   default_page_size_bytes = excluded.default_page_size_bytes,
                   probed_unix_ms = excluded.probed_unix_ms,
                   status = excluded.status,
                   detail = excluded.detail,
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
               WHERE EXISTS (
                   SELECT 1 FROM nodes
                   WHERE nodes.node_id = excluded.node_id AND nodes.removed_at IS NULL
               )"#,
        )
        .bind(input.node_id.as_str())
        .bind(input.default_page_size_bytes)
        .bind(input.probed_unix_ms)
        .bind(input.status.as_str())
        .bind(&input.detail)
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() == 0 {
            return Err(StoreError::NotFound {
                entity: "node",
                id: input.node_id.to_string(),
            });
        }
        sqlx::query("DELETE FROM node_hugepage_pools WHERE node_id = ?")
            .bind(input.node_id.as_str())
            .execute(&mut *tx)
            .await?;
        for pool in &input.pools {
            sqlx::query(
                "INSERT INTO node_hugepage_pools (node_id, page_size_bytes, total_pages, free_pages, reserved_pages, surplus_pages) VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(input.node_id.as_str())
            .bind(pool.page_size_bytes)
            .bind(pool.total_pages)
            .bind(pool.free_pages)
            .bind(pool.reserved_pages)
            .bind(pool.surplus_pages)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn get(
        &self,
        node_id: &NodeId,
    ) -> Result<Option<HugepageInventoryRecord>, StoreError> {
        let mut conn = self.pool.acquire().await?;
        Self::get_on(&mut conn, node_id).await
    }

    /// All persisted node hugepage inventory facts ordered by node id. Used
    /// for additive operator readback without fabricating absent facts.
    pub async fn list_all(&self) -> Result<Vec<HugepageInventoryRecord>, StoreError> {
        let mut conn = self.pool.acquire().await?;
        let rows = sqlx::query_as::<_, (String, i64, i64, String, Option<String>, String)>(
            "SELECT node_id, default_page_size_bytes, probed_unix_ms, status, detail, updated_at FROM node_hugepage_inventory ORDER BY node_id",
        )
        .fetch_all(&mut *conn)
        .await?;
        let mut records = Vec::with_capacity(rows.len());
        for (node_id, default_page_size_bytes, probed_unix_ms, status, detail, updated_at) in rows {
            let status = HugepageProbeStatus::try_from(status)
                .map_err(|error| StoreError::Database(sqlx::Error::Decode(Box::new(error))))?;
            let pools = sqlx::query_as::<_, HugepagePoolRecord>(
                "SELECT node_id, page_size_bytes, total_pages, free_pages, reserved_pages, surplus_pages FROM node_hugepage_pools WHERE node_id = ? ORDER BY page_size_bytes",
            )
            .bind(&node_id)
            .fetch_all(&mut *conn)
            .await?;
            records.push(HugepageInventoryRecord {
                node_id,
                default_page_size_bytes,
                probed_unix_ms,
                status,
                detail,
                updated_at,
                pools,
            });
        }
        Ok(records)
    }

    pub async fn get_on(
        conn: &mut sqlx::SqliteConnection,
        node_id: &NodeId,
    ) -> Result<Option<HugepageInventoryRecord>, StoreError> {
        let row = sqlx::query_as::<_, (String, i64, i64, String, Option<String>, String)>(
            "SELECT node_id, default_page_size_bytes, probed_unix_ms, status, detail, updated_at FROM node_hugepage_inventory WHERE node_id = ?",
        )
        .bind(node_id.as_str())
        .fetch_optional(&mut *conn)
        .await?;
        let Some((node_id, default_page_size_bytes, probed_unix_ms, status, detail, updated_at)) =
            row
        else {
            return Ok(None);
        };
        let status = HugepageProbeStatus::try_from(status)
            .map_err(|error| StoreError::Database(sqlx::Error::Decode(Box::new(error))))?;
        let pools = sqlx::query_as::<_, HugepagePoolRecord>(
            "SELECT node_id, page_size_bytes, total_pages, free_pages, reserved_pages, surplus_pages FROM node_hugepage_pools WHERE node_id = ? ORDER BY page_size_bytes",
        )
        .bind(&node_id)
        .fetch_all(&mut *conn)
        .await?;
        Ok(Some(HugepageInventoryRecord {
            node_id,
            default_page_size_bytes,
            probed_unix_ms,
            status,
            detail,
            updated_at,
            pools,
        }))
    }

    /// Withdraw facts for a node that stopped reporting or reported non-OK.
    pub async fn delete(&self, node_id: &NodeId) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM node_hugepage_pools WHERE node_id = ?")
            .bind(node_id.as_str())
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM node_hugepage_inventory WHERE node_id = ?")
            .bind(node_id.as_str())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::create_test_pool;
    use crate::{NodeRemovalInput, NodeRepository, StorePool};
    use chv_controlplane_types::domain::{
        Generation, NodeId, OperationId, OperationStatus, ResourceId, ResourceKind,
    };

    async fn seed_node(pool: &StorePool, node_id: &str) {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES ($1, 'host', 'host')",
        )
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
    }

    fn input(node_id: &str, status: HugepageProbeStatus) -> HugepageInventoryInput {
        HugepageInventoryInput {
            node_id: NodeId::new(node_id).unwrap(),
            default_page_size_bytes: 2_097_152,
            probed_unix_ms: 1_700_000_000_000,
            status,
            detail: None,
            pools: vec![HugepagePoolInput {
                page_size_bytes: 2_097_152,
                total_pages: 8,
                free_pages: 6,
                reserved_pages: 1,
                surplus_pages: 0,
            }],
        }
    }

    #[tokio::test]
    async fn hugepage_inventory_replace_get_list_withdraw_and_missing_node() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_node(&pool, "node-b").await;
        let repo = HugepageInventoryRepository::new(pool.clone());
        let mut a = input("node-a", HugepageProbeStatus::Ok);
        a.pools.push(HugepagePoolInput {
            page_size_bytes: 1_073_741_824,
            total_pages: 2,
            free_pages: 2,
            reserved_pages: 0,
            surplus_pages: 0,
        });
        repo.replace(&a).await.unwrap();
        let record = repo.get(&a.node_id).await.unwrap().unwrap();
        assert_eq!(record.status, HugepageProbeStatus::Ok);
        assert!(record.is_ok());
        assert_eq!(record.pools.len(), 2);
        assert_eq!(record.pool(2_097_152).unwrap().free_pages, 6);
        assert_eq!(repo.list_all().await.unwrap().len(), 1);
        assert!(record.is_fresh(
            a.probed_unix_ms + HUGEPAGE_INVENTORY_STALE_AFTER_MS,
            HUGEPAGE_INVENTORY_STALE_AFTER_MS
        ));
        assert!(!record.is_fresh(
            a.probed_unix_ms + HUGEPAGE_INVENTORY_STALE_AFTER_MS + 1,
            HUGEPAGE_INVENTORY_STALE_AFTER_MS
        ));
        assert!(!record.is_fresh(
            a.probed_unix_ms - HUGEPAGE_INVENTORY_FUTURE_SKEW_MS - 1,
            HUGEPAGE_INVENTORY_STALE_AFTER_MS
        ));

        // Atomic replace removes stale pool rows that are no longer reported.
        let mut a_replaced = input("node-a", HugepageProbeStatus::Partial);
        a_replaced.detail = Some("degraded".into());
        a_replaced.pools.clear();
        repo.replace(&a_replaced).await.unwrap();
        let record = repo.get(&a.node_id).await.unwrap().unwrap();
        assert_eq!(record.status, HugepageProbeStatus::Partial);
        assert!(!record.is_ok());
        assert!(record.pools.is_empty());
        assert_eq!(record.detail.as_deref(), Some("degraded"));

        repo.replace(&input("node-b", HugepageProbeStatus::Ok))
            .await
            .unwrap();
        assert_eq!(repo.list_all().await.unwrap().len(), 2);
        repo.delete(&NodeId::new("node-a").unwrap()).await.unwrap();
        assert!(repo
            .get(&NodeId::new("node-a").unwrap())
            .await
            .unwrap()
            .is_none());
        let missing = NodeId::new("node-missing").unwrap();
        assert!(matches!(
            repo.replace(&input("node-missing", HugepageProbeStatus::Ok))
                .await,
            Err(StoreError::NotFound { entity: "node", .. })
        ));
        assert!(repo.get(&missing).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn hugepage_inventory_refuses_tombstoned_node_and_tombstone_withdraws_facts() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-rm").await;
        let repo = HugepageInventoryRepository::new(pool.clone());
        repo.replace(&input("node-rm", HugepageProbeStatus::Ok))
            .await
            .unwrap();

        // Create the removal operation that the tombstone transaction owns.
        let op_repo = crate::OperationRepository::new(pool.clone());
        op_repo
            .create_or_get(&crate::OperationCreateInput {
                operation_id: OperationId::new("op-remove-hp").unwrap(),
                idempotency_key: "remove:node-rm".into(),
                resource_kind: ResourceKind::Node,
                resource_id: Some(ResourceId::new("node-rm").unwrap()),
                operation_type: "RemoveNode".into(),
                status: OperationStatus::Pending,
                requested_by: Some("admin".into()),
                updated_by: Some("admin".into()),
                desired_generation: Some(Generation::new(1)),
                observed_generation: None,
                correlation_id: None,
                requested_unix_ms: 1000,
            })
            .await
            .unwrap();
        let nodes = NodeRepository::new(pool.clone());
        let outcome = nodes
            .tombstone_node(
                &NodeRemovalInput {
                    node_id: NodeId::new("node-rm").unwrap(),
                    operation_id: "op-remove-hp".into(),
                    reason: "test removal".into(),
                    removed_by: Some("admin".into()),
                    removed_unix_ms: 1000,
                },
                None,
            )
            .await
            .unwrap();
        assert!(!outcome.already_removed, "{outcome:?}");
        assert_eq!(
            repo.get(&NodeId::new("node-rm").unwrap()).await.unwrap(),
            None,
            "node tombstone must withdraw hugepage inventory atomically"
        );
        let pool_rows: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM node_hugepage_pools WHERE node_id = 'node-rm'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(pool_rows, 0);
        assert!(matches!(
            repo.replace(&input("node-rm", HugepageProbeStatus::Ok))
                .await,
            Err(StoreError::NotFound { entity: "node", .. })
        ));
        assert!(repo
            .get(&NodeId::new("node-rm").unwrap())
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn migration_0114_adds_hugepage_columns_and_constraints() {
        let pool = create_test_pool().await;
        let columns: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info('vms')")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert!(columns.iter().any(|c| c == "hv_memory_hugepage_size_bytes"));
        for table in ["node_hugepage_inventory", "node_hugepage_pools"] {
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name = ?",
            )
            .bind(table)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(count, 1, "missing table {table}");
        }
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-hp', 'vm-hp')")
            .execute(&pool)
            .await
            .unwrap();
        for bad in [0i64, -1] {
            let result = sqlx::query(
                "UPDATE vms SET hv_memory_hugepage_size_bytes = ? WHERE vm_id = 'vm-hp'",
            )
            .bind(bad)
            .execute(&pool)
            .await;
            assert!(result.is_err(), "size {bad} must be rejected by CHECK");
        }
        sqlx::query("UPDATE vms SET hv_memory_hugepage_size_bytes = 2097152 WHERE vm_id = 'vm-hp'")
            .execute(&pool)
            .await
            .unwrap();
        let stored: Option<i64> = sqlx::query_scalar(
            "SELECT hv_memory_hugepage_size_bytes FROM vms WHERE vm_id = 'vm-hp'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stored, Some(2_097_152));
    }
}
