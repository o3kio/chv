//! Node host CPU topology inventory persistence (#1256 slice 3b).
//!
//! Mirrors the slice-2 hugepage inventory discipline: one atomic replace of
//! the inventory row plus all possible-CPU topology rows for an accepted
//! validated `OK` report; absent/non-`OK`/malformed reports withdraw the
//! node's rows so stale topology is never trusted.

use std::fmt;
use std::str::FromStr;

use chv_common::cpu_topology::{
    validate_cpu_topology_facts, CpuTopologyCpuFacts, CpuTopologyFacts,
};
use chv_controlplane_types::domain::NodeId;

use crate::{StoreError, StorePool};

/// Tolerated future clock skew, matching the inventory ingest clamp.
pub const CPU_INVENTORY_FUTURE_SKEW_MS: i64 = 5 * 60 * 1000;

/// Freshness bound: the E05 inventory staleness bound (45 s).
pub const CPU_INVENTORY_STALE_AFTER_MS: i64 =
    chv_controlplane_types::cluster::INVENTORY_STALE_AFTER_SECONDS * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuTopologyProbeStatus {
    Unspecified,
    Ok,
    Partial,
    Unavailable,
}

impl CpuTopologyProbeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unspecified => "UNSPECIFIED",
            Self::Ok => "OK",
            Self::Partial => "PARTIAL",
            Self::Unavailable => "UNAVAILABLE",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownCpuTopologyProbeStatus(pub String);

impl fmt::Display for UnknownCpuTopologyProbeStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown CPU topology probe status {:?}", self.0)
    }
}

impl std::error::Error for UnknownCpuTopologyProbeStatus {}

impl FromStr for CpuTopologyProbeStatus {
    type Err = UnknownCpuTopologyProbeStatus;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Ok(match raw {
            "UNSPECIFIED" => Self::Unspecified,
            "OK" => Self::Ok,
            "PARTIAL" => Self::Partial,
            "UNAVAILABLE" => Self::Unavailable,
            other => return Err(UnknownCpuTopologyProbeStatus(other.to_string())),
        })
    }
}

impl TryFrom<String> for CpuTopologyProbeStatus {
    type Error = UnknownCpuTopologyProbeStatus;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        raw.parse()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeCpuTopologyCpuInput {
    pub host_cpu: u32,
    pub online: bool,
    pub isolated: bool,
    pub package_id: u32,
    pub die_id: Option<u32>,
    pub core_id: u32,
    pub smt_siblings: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeCpuInventoryInput {
    pub node_id: NodeId,
    pub architecture: String,
    pub probed_unix_ms: i64,
    pub status: CpuTopologyProbeStatus,
    pub detail: Option<String>,
    pub cpus: Vec<NodeCpuTopologyCpuInput>,
}

/// Validate a store input as a full, bounded, internally consistent `OK`
/// report. `replace` accepts only `OK`; all other outcomes withdraw.
pub fn validate_node_cpu_inventory_input(input: &NodeCpuInventoryInput) -> Result<(), String> {
    if input.status != CpuTopologyProbeStatus::Ok {
        return Err(format!(
            "only an OK CPU topology report may be persisted, got {}",
            input.status.as_str()
        ));
    }
    if input.cpus.is_empty() {
        return Err("OK CPU topology report must contain at least one possible CPU".into());
    }
    let mut possible = Vec::with_capacity(input.cpus.len());
    let mut online = Vec::new();
    let mut offline = Vec::new();
    let mut isolated = Vec::new();
    let mut cpus = Vec::with_capacity(input.cpus.len());
    for cpu in &input.cpus {
        possible.push(cpu.host_cpu);
        if cpu.online {
            online.push(cpu.host_cpu);
        } else {
            offline.push(cpu.host_cpu);
        }
        if cpu.isolated {
            isolated.push(cpu.host_cpu);
        }
        cpus.push(CpuTopologyCpuFacts {
            cpu_id: cpu.host_cpu,
            online: cpu.online,
            isolated: cpu.isolated,
            package_id: cpu.package_id,
            die_id: cpu.die_id,
            core_id: cpu.core_id,
            smt_siblings: cpu.smt_siblings.clone(),
        });
    }
    let facts = CpuTopologyFacts {
        architecture: input.architecture.clone(),
        probed_unix_ms: input.probed_unix_ms,
        detail: input.detail.clone(),
        possible_cpu_ids: possible,
        online_cpu_ids: online,
        offline_cpu_ids: offline,
        isolated_cpu_ids: isolated,
        cpus,
    };
    validate_cpu_topology_facts(&facts)
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct NodeCpuTopologyRecord {
    pub node_id: String,
    pub host_cpu: u32,
    pub online: bool,
    pub isolated: bool,
    pub package_id: u32,
    pub die_id: Option<u32>,
    pub core_id: u32,
    pub smt_siblings: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeCpuInventoryRecord {
    pub node_id: String,
    pub architecture: String,
    pub probed_unix_ms: i64,
    pub status: CpuTopologyProbeStatus,
    pub detail: Option<String>,
    pub updated_at: String,
    pub cpus: Vec<NodeCpuTopologyRecord>,
}

impl NodeCpuInventoryRecord {
    pub fn is_fresh(&self, now_ms: i64, max_age_ms: i64) -> bool {
        if self.probed_unix_ms > now_ms.saturating_add(CPU_INVENTORY_FUTURE_SKEW_MS) {
            return false;
        }
        now_ms.saturating_sub(self.probed_unix_ms) <= max_age_ms
    }

    pub fn is_ok(&self) -> bool {
        self.status == CpuTopologyProbeStatus::Ok
    }

    pub fn possible_cpu_ids(&self) -> Vec<u32> {
        self.cpus.iter().map(|cpu| cpu.host_cpu).collect()
    }

    pub fn online_cpu_ids(&self) -> Vec<u32> {
        self.cpus
            .iter()
            .filter(|cpu| cpu.online)
            .map(|cpu| cpu.host_cpu)
            .collect()
    }

    pub fn offline_cpu_ids(&self) -> Vec<u32> {
        self.cpus
            .iter()
            .filter(|cpu| !cpu.online)
            .map(|cpu| cpu.host_cpu)
            .collect()
    }

    pub fn isolated_cpu_ids(&self) -> Vec<u32> {
        self.cpus
            .iter()
            .filter(|cpu| cpu.isolated)
            .map(|cpu| cpu.host_cpu)
            .collect()
    }

    pub fn cpu(&self, host_cpu: u32) -> Option<&NodeCpuTopologyRecord> {
        self.cpus.iter().find(|cpu| cpu.host_cpu == host_cpu)
    }
}

fn decode_error(message: impl std::fmt::Display) -> StoreError {
    StoreError::Database(sqlx::Error::Decode(Box::new(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        message.to_string(),
    ))))
}

fn decode_u32(value: i64, field: &str) -> Result<u32, StoreError> {
    u32::try_from(value).map_err(|_| decode_error(format!("{field} is out of range: {value}")))
}

fn decode_optional_u32(value: Option<i64>, field: &str) -> Result<Option<u32>, StoreError> {
    value.map(|value| decode_u32(value, field)).transpose()
}

fn decode_flag(value: i64, field: &str) -> Result<bool, StoreError> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        other => Err(decode_error(format!("{field} must be 0 or 1, got {other}"))),
    }
}

#[derive(Clone)]
pub struct CpuInventoryRepository {
    pool: StorePool,
}

impl CpuInventoryRepository {
    pub fn new(pool: StorePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &StorePool {
        &self.pool
    }

    /// Atomically replace one node's inventory and all topology rows for an
    /// accepted validated `OK` report. Missing or tombstoned nodes fail closed
    /// with NotFound.
    pub async fn replace(&self, input: &NodeCpuInventoryInput) -> Result<(), StoreError> {
        validate_node_cpu_inventory_input(input)
            .map_err(|reason| StoreError::InvalidConfiguration { reason })?;
        let mut tx = self.pool.begin().await?;
        let result = sqlx::query(
            r#"INSERT INTO node_cpu_inventory
               (node_id, architecture, probed_unix_ms, status, detail)
               SELECT $1, $2, $3, $4, $5 FROM nodes
               WHERE node_id = $1 AND removed_at IS NULL
               ON CONFLICT (node_id) DO UPDATE SET
                   architecture = excluded.architecture,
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
        .bind(&input.architecture)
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
        sqlx::query("DELETE FROM node_cpu_topology WHERE node_id = ?")
            .bind(input.node_id.as_str())
            .execute(&mut *tx)
            .await?;
        for cpu in &input.cpus {
            let siblings_json = serde_json::to_string(&cpu.smt_siblings).map_err(|error| {
                StoreError::InvalidConfiguration {
                    reason: format!("failed to serialize SMT siblings: {error}"),
                }
            })?;
            sqlx::query(
                "INSERT INTO node_cpu_topology (node_id, host_cpu, online, isolated, package_id, die_id, core_id, smt_siblings_json) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(input.node_id.as_str())
            .bind(i64::from(cpu.host_cpu))
            .bind(i64::from(cpu.online))
            .bind(i64::from(cpu.isolated))
            .bind(i64::from(cpu.package_id))
            .bind(cpu.die_id.map(i64::from))
            .bind(i64::from(cpu.core_id))
            .bind(siblings_json)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn get(
        &self,
        node_id: &NodeId,
    ) -> Result<Option<NodeCpuInventoryRecord>, StoreError> {
        let mut conn = self.pool.acquire().await?;
        Self::get_on(&mut conn, node_id).await
    }

    /// All persisted node CPU topology inventory facts ordered by node id.
    pub async fn list_all(&self) -> Result<Vec<NodeCpuInventoryRecord>, StoreError> {
        let mut conn = self.pool.acquire().await?;
        let rows = sqlx::query_as::<_, (String, String, i64, String, Option<String>, String)>(
            "SELECT node_id, architecture, probed_unix_ms, status, detail, updated_at FROM node_cpu_inventory ORDER BY node_id",
        )
        .fetch_all(&mut *conn)
        .await?;
        let mut records = Vec::with_capacity(rows.len());
        for (node_id, architecture, probed_unix_ms, status, detail, updated_at) in rows {
            let status = CpuTopologyProbeStatus::try_from(status)
                .map_err(|error| StoreError::Database(sqlx::Error::Decode(Box::new(error))))?;
            let cpus = Self::read_cpus_on(&mut conn, &node_id).await?;
            records.push(NodeCpuInventoryRecord {
                node_id,
                architecture,
                probed_unix_ms,
                status,
                detail,
                updated_at,
                cpus,
            });
        }
        Ok(records)
    }

    async fn read_cpus_on(
        conn: &mut sqlx::SqliteConnection,
        node_id: &str,
    ) -> Result<Vec<NodeCpuTopologyRecord>, StoreError> {
        let rows = sqlx::query_as::<_, (String, i64, i64, i64, i64, Option<i64>, i64, String)>(
            "SELECT node_id, host_cpu, online, isolated, package_id, die_id, core_id, smt_siblings_json FROM node_cpu_topology WHERE node_id = ? ORDER BY host_cpu",
        )
        .bind(node_id)
        .fetch_all(&mut *conn)
        .await?;
        let mut records = Vec::with_capacity(rows.len());
        for (node_id, host_cpu, online, isolated, package_id, die_id, core_id, smt_siblings_json) in
            rows
        {
            let smt_siblings: Vec<u32> =
                serde_json::from_str(&smt_siblings_json).map_err(decode_error)?;
            records.push(NodeCpuTopologyRecord {
                node_id,
                host_cpu: decode_u32(host_cpu, "host_cpu")?,
                online: decode_flag(online, "online")?,
                isolated: decode_flag(isolated, "isolated")?,
                package_id: decode_u32(package_id, "package_id")?,
                die_id: decode_optional_u32(die_id, "die_id")?,
                core_id: decode_u32(core_id, "core_id")?,
                smt_siblings,
            });
        }
        Ok(records)
    }

    pub async fn get_on(
        conn: &mut sqlx::SqliteConnection,
        node_id: &NodeId,
    ) -> Result<Option<NodeCpuInventoryRecord>, StoreError> {
        let row = sqlx::query_as::<_, (String, String, i64, String, Option<String>, String)>(
            "SELECT node_id, architecture, probed_unix_ms, status, detail, updated_at FROM node_cpu_inventory WHERE node_id = ?",
        )
        .bind(node_id.as_str())
        .fetch_optional(&mut *conn)
        .await?;
        let Some((node_id, architecture, probed_unix_ms, status, detail, updated_at)) = row else {
            return Ok(None);
        };
        let status = CpuTopologyProbeStatus::try_from(status)
            .map_err(|error| StoreError::Database(sqlx::Error::Decode(Box::new(error))))?;
        let cpus = Self::read_cpus_on(&mut *conn, &node_id).await?;
        Ok(Some(NodeCpuInventoryRecord {
            node_id,
            architecture,
            probed_unix_ms,
            status,
            detail,
            updated_at,
            cpus,
        }))
    }

    /// Withdraw facts for a node that stopped reporting or reported non-OK.
    pub async fn delete(&self, node_id: &NodeId) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM node_cpu_topology WHERE node_id = ?")
            .bind(node_id.as_str())
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM node_cpu_inventory WHERE node_id = ?")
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

    fn ok_input(node_id: &str) -> NodeCpuInventoryInput {
        NodeCpuInventoryInput {
            node_id: NodeId::new(node_id).unwrap(),
            architecture: "x86_64".into(),
            probed_unix_ms: 1_700_000_000_000,
            status: CpuTopologyProbeStatus::Ok,
            detail: None,
            cpus: vec![
                NodeCpuTopologyCpuInput {
                    host_cpu: 0,
                    online: true,
                    isolated: false,
                    package_id: 0,
                    die_id: None,
                    core_id: 0,
                    smt_siblings: vec![0, 2],
                },
                NodeCpuTopologyCpuInput {
                    host_cpu: 1,
                    online: true,
                    isolated: true,
                    package_id: 0,
                    die_id: None,
                    core_id: 1,
                    smt_siblings: vec![1, 3],
                },
                NodeCpuTopologyCpuInput {
                    host_cpu: 2,
                    online: false,
                    isolated: false,
                    package_id: 0,
                    die_id: None,
                    core_id: 0,
                    smt_siblings: vec![0, 2],
                },
                NodeCpuTopologyCpuInput {
                    host_cpu: 3,
                    online: false,
                    isolated: false,
                    package_id: 0,
                    die_id: None,
                    core_id: 1,
                    smt_siblings: vec![1, 3],
                },
            ],
        }
    }

    #[tokio::test]
    async fn cpu_inventory_replace_get_list_withdraw_and_missing_node() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_node(&pool, "node-b").await;
        let repo = CpuInventoryRepository::new(pool.clone());
        let a = ok_input("node-a");
        repo.replace(&a).await.unwrap();
        let record = repo.get(&a.node_id).await.unwrap().unwrap();
        assert_eq!(record.status, CpuTopologyProbeStatus::Ok);
        assert!(record.is_ok());
        assert_eq!(record.architecture, "x86_64");
        assert_eq!(record.possible_cpu_ids(), vec![0, 1, 2, 3]);
        assert_eq!(record.online_cpu_ids(), vec![0, 1]);
        assert_eq!(record.offline_cpu_ids(), vec![2, 3]);
        assert_eq!(record.isolated_cpu_ids(), vec![1]);
        assert_eq!(record.cpu(2).unwrap().smt_siblings, vec![0, 2]);
        assert_eq!(repo.list_all().await.unwrap().len(), 1);
        assert!(record.is_fresh(
            a.probed_unix_ms + CPU_INVENTORY_STALE_AFTER_MS,
            CPU_INVENTORY_STALE_AFTER_MS
        ));
        assert!(!record.is_fresh(
            a.probed_unix_ms + CPU_INVENTORY_STALE_AFTER_MS + 1,
            CPU_INVENTORY_STALE_AFTER_MS
        ));
        assert!(!record.is_fresh(
            a.probed_unix_ms - CPU_INVENTORY_FUTURE_SKEW_MS - 1,
            CPU_INVENTORY_STALE_AFTER_MS
        ));

        // Atomic replace removes old topology rows (e.g. shrunk CPU set).
        let mut replaced = ok_input("node-a");
        replaced.probed_unix_ms += 1000;
        replaced.detail = Some("replaced".into());
        replaced.cpus = vec![NodeCpuTopologyCpuInput {
            host_cpu: 0,
            online: true,
            isolated: false,
            package_id: 0,
            die_id: Some(7),
            core_id: 0,
            smt_siblings: vec![0],
        }];
        repo.replace(&replaced).await.unwrap();
        let record = repo.get(&a.node_id).await.unwrap().unwrap();
        assert_eq!(record.cpus.len(), 1);
        assert_eq!(record.cpus[0].die_id, Some(7));
        assert_eq!(record.detail.as_deref(), Some("replaced"));

        repo.replace(&ok_input("node-b")).await.unwrap();
        assert_eq!(repo.list_all().await.unwrap().len(), 2);
        repo.delete(&NodeId::new("node-a").unwrap()).await.unwrap();
        assert!(repo
            .get(&NodeId::new("node-a").unwrap())
            .await
            .unwrap()
            .is_none());
        let rows: i64 =
            sqlx::query_scalar("SELECT count(*) FROM node_cpu_topology WHERE node_id = 'node-a'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(rows, 0);
        let missing = NodeId::new("node-missing").unwrap();
        assert!(matches!(
            repo.replace(&ok_input("node-missing")).await,
            Err(StoreError::NotFound { entity: "node", .. })
        ));
        assert!(repo.get(&missing).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn cpu_inventory_replace_rejects_non_ok_and_invalid_facts() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-v").await;
        let repo = CpuInventoryRepository::new(pool);
        let bad_cases = {
            let mut non_ok = ok_input("node-v");
            non_ok.status = CpuTopologyProbeStatus::Partial;
            let mut asymmetric = ok_input("node-v");
            asymmetric.cpus[1].smt_siblings = vec![1];
            let mut duplicate = ok_input("node-v");
            duplicate.cpus.push(duplicate.cpus[0].clone());
            let mut out_of_range = ok_input("node-v");
            out_of_range.cpus[0].smt_siblings = vec![0, 4096];
            let mut oversized_siblings = ok_input("node-v");
            oversized_siblings.cpus[0].smt_siblings = (0..33).collect();
            let mut empty = ok_input("node-v");
            empty.cpus.clear();
            let mut contradictory = ok_input("node-v");
            contradictory.cpus[2].core_id = 9;
            vec![
                non_ok,
                asymmetric,
                duplicate,
                out_of_range,
                oversized_siblings,
                empty,
                contradictory,
            ]
        };
        for bad in bad_cases {
            assert!(
                matches!(
                    repo.replace(&bad).await,
                    Err(StoreError::InvalidConfiguration { .. })
                ),
                "invalid input must be rejected: {bad:?}"
            );
        }
        assert!(repo
            .get(&NodeId::new("node-v").unwrap())
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn cpu_inventory_refuses_tombstoned_node_and_tombstone_withdraws_facts() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-rm").await;
        let repo = CpuInventoryRepository::new(pool.clone());
        repo.replace(&ok_input("node-rm")).await.unwrap();

        let op_repo = crate::OperationRepository::new(pool.clone());
        op_repo
            .create_or_get(&crate::OperationCreateInput {
                operation_id: OperationId::new("op-remove-cpu").unwrap(),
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
                    operation_id: "op-remove-cpu".into(),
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
            "node tombstone must withdraw CPU topology inventory atomically"
        );
        let rows: i64 =
            sqlx::query_scalar("SELECT count(*) FROM node_cpu_topology WHERE node_id = 'node-rm'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(rows, 0);
        assert!(matches!(
            repo.replace(&ok_input("node-rm")).await,
            Err(StoreError::NotFound { entity: "node", .. })
        ));
    }

    #[tokio::test]
    async fn migration_0119_schema_checks_and_null_safe_placement_predicates() {
        let pool = create_test_pool().await;
        for table in [
            "vm_cpu_placement",
            "node_cpu_inventory",
            "node_cpu_topology",
        ] {
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name = ?",
            )
            .bind(table)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(count, 1, "missing table {table}");
        }

        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-s', 'h', 'h')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-p', 'vm-p')")
            .execute(&pool)
            .await
            .unwrap();

        for bad in [
            "INSERT INTO node_cpu_inventory (node_id, architecture, probed_unix_ms, status) VALUES ('node-s', 'x86_64', -1, 'OK')",
            "INSERT INTO node_cpu_inventory (node_id, architecture, probed_unix_ms, status) VALUES ('node-s', 'x86_64', 1, 'UNSPECIFIED')",
        ] {
            assert!(
                sqlx::query(sqlx::AssertSqlSafe(bad))
                    .execute(&pool)
                    .await
                    .is_err(),
                "{bad}"
            );
        }
        sqlx::query(
            "INSERT INTO node_cpu_inventory (node_id, architecture, probed_unix_ms, status) VALUES ('node-s', 'x86_64', 1, 'OK')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let bad_topology_inserts = vec![
            "INSERT INTO node_cpu_topology (node_id, host_cpu, online, isolated, package_id, die_id, core_id, smt_siblings_json) VALUES ('node-s', -1, 1, 0, 0, NULL, 0, '[0]')".to_string(),
            "INSERT INTO node_cpu_topology (node_id, host_cpu, online, isolated, package_id, die_id, core_id, smt_siblings_json) VALUES ('node-s', 0, 2, 0, 0, NULL, 0, '[0]')".to_string(),
            "INSERT INTO node_cpu_topology (node_id, host_cpu, online, isolated, package_id, die_id, core_id, smt_siblings_json) VALUES ('node-s', 0, 1, 0, 0, NULL, 0, '{}')".to_string(),
            "INSERT INTO node_cpu_topology (node_id, host_cpu, online, isolated, package_id, die_id, core_id, smt_siblings_json) VALUES ('node-s', 0, 1, 0, 0, NULL, 0, 'not-json')".to_string(),
            format!(
                "INSERT INTO node_cpu_topology (node_id, host_cpu, online, isolated, package_id, die_id, core_id, smt_siblings_json) VALUES ('node-s', 0, 1, 0, 0, NULL, 0, '[{}]')",
                vec!["9999"; 100].join(",")
            ),
        ];
        for bad in bad_topology_inserts {
            assert!(
                sqlx::query(sqlx::AssertSqlSafe(bad.clone()))
                    .execute(&pool)
                    .await
                    .is_err(),
                "{bad}"
            );
        }
        sqlx::query(
            "INSERT INTO node_cpu_topology (node_id, host_cpu, online, isolated, package_id, die_id, core_id, smt_siblings_json) VALUES ('node-s', 0, 1, 0, 0, NULL, 0, '[0]')",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(sqlx::query(
            "INSERT INTO node_cpu_topology (node_id, host_cpu, online, isolated, package_id, die_id, core_id, smt_siblings_json) VALUES ('node-s', 0, 1, 0, 0, NULL, 0, '[0]')",
        )
        .execute(&pool)
        .await
        .is_err());
        sqlx::query("DELETE FROM node_cpu_inventory WHERE node_id = 'node-s'")
            .execute(&pool)
            .await
            .unwrap();
        let cascade_rows: i64 =
            sqlx::query_scalar("SELECT count(*) FROM node_cpu_topology WHERE node_id = 'node-s'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            cascade_rows, 0,
            "deleting node_cpu_inventory must cascade to node_cpu_topology"
        );

        // Oversized JSON and invalid enum values are rejected by the
        // migration CHECK predicates, and placement requires a real VM row.
        let oversized_topology = format!("{{\"pad\":\"{}\"}}", "x".repeat(520));
        assert!(sqlx::query(
            "INSERT INTO vm_cpu_placement (vm_id, topology_json) VALUES ('vm-p', ?)"
        )
        .bind(&oversized_topology)
        .execute(&pool)
        .await
        .is_err());
        let oversized_affinity = format!("[{}null]", "null,".repeat(209_716));
        assert!(oversized_affinity.len() > 1_048_576);
        assert!(
            sqlx::query(
                "INSERT INTO vm_cpu_placement (vm_id, allocation_mode, affinity_json) VALUES ('vm-p', 'explicit', ?)"
            )
            .bind(&oversized_affinity)
            .execute(&pool)
            .await
            .is_err()
        );
        for (sql, label) in [
            (
                "INSERT INTO vm_cpu_placement (vm_id, core_scheduling) VALUES ('vm-p', 'Bad')",
                "invalid core_scheduling",
            ),
            (
                "INSERT INTO vm_cpu_placement (vm_id, allocation_mode) VALUES ('vm-p', 'bad')",
                "invalid allocation_mode",
            ),
            (
                "INSERT INTO vm_cpu_placement (vm_id, core_scheduling) VALUES ('vm-missing', 'Off')",
                "missing VM foreign key",
            ),
        ] {
            assert!(
                sqlx::query(sqlx::AssertSqlSafe(sql))
                    .execute(&pool)
                    .await
                    .is_err(),
                "{label}"
            );
        }

        // Placement CHECKs: NULL allocation_mode with affinity is rejected;
        // exclusive requires topology + core_scheduling='Vm' and no affinity.
        for (sql, ok) in [
            (
                "INSERT INTO vm_cpu_placement (vm_id, allocation_mode, affinity_json) VALUES ('vm-p', NULL, '[{\"vcpu\":0,\"host_cpus\":[0]}]')",
                false,
            ),
            (
                "INSERT INTO vm_cpu_placement (vm_id, allocation_mode) VALUES ('vm-p', 'explicit')",
                false,
            ),
            (
                "INSERT INTO vm_cpu_placement (vm_id, allocation_mode, affinity_json, core_scheduling) VALUES ('vm-p', 'explicit', '[{\"vcpu\":0,\"host_cpus\":[0]}]', 'Vm')",
                true,
            ),
            (
                "INSERT INTO vm_cpu_placement (vm_id, allocation_mode, topology_json, core_scheduling) VALUES ('vm-p', 'exclusive', '{\"threads_per_core\":1,\"cores_per_die\":1,\"dies_per_package\":1,\"packages\":1}', 'Vcpu')",
                false,
            ),
            (
                "INSERT INTO vm_cpu_placement (vm_id, allocation_mode, topology_json, core_scheduling, affinity_json) VALUES ('vm-p', 'exclusive', '{\"threads_per_core\":1,\"cores_per_die\":1,\"dies_per_package\":1,\"packages\":1}', 'Vm', '[]')",
                false,
            ),
            (
                "INSERT INTO vm_cpu_placement (vm_id, allocation_mode, topology_json) VALUES ('vm-p', 'exclusive', '{\"threads_per_core\":1,\"cores_per_die\":1,\"dies_per_package\":1,\"packages\":1}')",
                false,
            ),
            (
                "INSERT INTO vm_cpu_placement (vm_id, allocation_mode, topology_json, core_scheduling) VALUES ('vm-p', 'exclusive', '{\"threads_per_core\":1,\"cores_per_die\":1,\"dies_per_package\":1,\"packages\":1}', 'Vm')",
                true,
            ),
            (
                "INSERT INTO vm_cpu_placement (vm_id, core_scheduling) VALUES ('vm-p', 'Off')",
                true,
            ),
            (
                "INSERT INTO vm_cpu_placement (vm_id, topology_json) VALUES ('vm-p', '[]')",
                false,
            ),
            (
                "INSERT INTO vm_cpu_placement (vm_id, topology_json) VALUES ('vm-p', 'not-json')",
                false,
            ),
        ] {
            let result = sqlx::query(sqlx::AssertSqlSafe(sql)).execute(&pool).await;
            assert_eq!(result.is_ok(), ok, "{sql}: {result:?}");
            if ok {
                sqlx::query("DELETE FROM vm_cpu_placement WHERE vm_id = 'vm-p'")
                    .execute(&pool)
                    .await
                    .unwrap();
            }
        }
    }

    #[tokio::test]
    async fn migration_0119_applies_additively_to_pre_0119_database() {
        use crate::ControlPlaneStoreConfig;
        use std::str::FromStr;

        let source_dir = crate::migrations_path(None).into_owned();
        let staging = tempfile::tempdir().unwrap();
        for entry in std::fs::read_dir(&source_dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().to_string();
            let version = name
                .split('_')
                .next()
                .and_then(|prefix| prefix.parse::<u64>().ok());
            if version.is_some_and(|version| version < 119) {
                std::fs::copy(entry.path(), staging.path().join(entry.file_name())).unwrap();
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", dir.path().join("cpu.db").display());
        let options = sqlx::sqlite::SqliteConnectOptions::from_str(&url)
            .unwrap()
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
            .pragma("foreign_keys", "ON")
            .busy_timeout(std::time::Duration::from_secs(5));
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(4)
            .acquire_timeout(std::time::Duration::from_secs(5))
            .connect_with(options)
            .await
            .unwrap();
        let old_config = ControlPlaneStoreConfig {
            database_url: url,
            migrations_dir: staging.path().to_path_buf(),
            max_connections: 4,
            acquire_timeout_secs: 5,
        };
        crate::migrator(Some(&old_config))
            .await
            .unwrap()
            .run(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-old', 'h', 'h')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-old', 'vm-old')")
            .execute(&pool)
            .await
            .unwrap();
        let before: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(before < 119);
        let pre_table: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='vm_cpu_placement'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(pre_table, 0);

        crate::migrator(None)
            .await
            .unwrap()
            .run(&pool)
            .await
            .unwrap();
        let node_count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM nodes WHERE node_id = 'node-old'")
                .fetch_one(&pool)
                .await
                .unwrap();
        let vm_count: i64 = sqlx::query_scalar("SELECT count(*) FROM vms WHERE vm_id = 'vm-old'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!((node_count, vm_count), (1, 1));
        let applied: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM _sqlx_migrations WHERE version = 119 AND success = 1",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(applied, 1);
    }
}
