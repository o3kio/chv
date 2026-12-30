//! Per-VM portable CPU placement carrier (#1256 slice 3b).
//!
//! The additive `vm_cpu_placement` table stores only portable placement
//! semantics (`topology`, `core_scheduling`, `allocation_mode`, and explicit
//! sorted affinity ids). Node-local quarantine/fingerprint data is never
//! stored here. An absent row means no placement; clearing deletes the row;
//! updates replace it atomically. Slice 3b creates and tests this store
//! boundary only — create/update acceptance and placement enforcement belong
//! to stage 3e.

use std::fmt;
use std::str::FromStr;

use chv_common::cpu_topology::validate_host_cpu_id;
use chv_common::hypervisor::{CoreScheduling, CpuTopology, MAX_SUPPORTED_VCPUS};
use serde::{Deserialize, Serialize};

use crate::{StoreError, StorePool};

pub const CPU_PLACEMENT_TOPOLOGY_MAX_BYTES: usize = 512;
pub const CPU_PLACEMENT_AFFINITY_MAX_BYTES: usize = 1_048_576;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CpuAllocationMode {
    Explicit,
    Exclusive,
}

impl CpuAllocationMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Explicit => "explicit",
            Self::Exclusive => "exclusive",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownCpuAllocationMode(pub String);

impl fmt::Display for UnknownCpuAllocationMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown CPU allocation mode {:?}", self.0)
    }
}

impl std::error::Error for UnknownCpuAllocationMode {}

impl FromStr for CpuAllocationMode {
    type Err = UnknownCpuAllocationMode;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Ok(match raw {
            "explicit" => Self::Explicit,
            "exclusive" => Self::Exclusive,
            other => return Err(UnknownCpuAllocationMode(other.to_string())),
        })
    }
}

impl TryFrom<String> for CpuAllocationMode {
    type Error = UnknownCpuAllocationMode;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        raw.parse()
    }
}

/// Exact Cloud Hypervisor-compatible explicit affinity mapping object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CpuAffinityMapping {
    pub vcpu: u32,
    pub host_cpus: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CpuPlacementInput {
    pub topology: Option<CpuTopology>,
    pub core_scheduling: Option<CoreScheduling>,
    pub allocation_mode: Option<CpuAllocationMode>,
    pub affinity: Option<Vec<CpuAffinityMapping>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuPlacementRecord {
    pub vm_id: String,
    pub topology: Option<CpuTopology>,
    pub core_scheduling: Option<CoreScheduling>,
    pub allocation_mode: Option<CpuAllocationMode>,
    pub affinity: Option<Vec<CpuAffinityMapping>>,
}

fn invalid(reason: impl Into<String>) -> StoreError {
    StoreError::InvalidConfiguration {
        reason: reason.into(),
    }
}

/// Validate strict portable placement semantics before serialization or
/// persistence. The cross-field presence rules mirror the migration's
/// NULL-safe CASE CHECK.
pub fn validate_cpu_placement_input(input: &CpuPlacementInput) -> Result<(), StoreError> {
    if input.topology.is_none()
        && input.core_scheduling.is_none()
        && input.allocation_mode.is_none()
    {
        return Err(invalid(
            "CPU placement must carry topology, core_scheduling, or allocation_mode",
        ));
    }
    if let Some(topology) = input.topology {
        if topology.threads_per_core == 0
            || topology.cores_per_die == 0
            || topology.dies_per_package == 0
            || topology.packages == 0
        {
            return Err(invalid(
                "CPU placement topology dimensions must all be non-zero",
            ));
        }
        let encoded = serde_json::to_string(&topology)
            .map_err(|error| invalid(format!("failed to serialize topology: {error}")))?;
        if encoded.len() > CPU_PLACEMENT_TOPOLOGY_MAX_BYTES {
            return Err(invalid(format!(
                "CPU placement topology exceeds {CPU_PLACEMENT_TOPOLOGY_MAX_BYTES} bytes"
            )));
        }
    }
    match input.allocation_mode {
        None => {
            if input.affinity.is_some() {
                return Err(invalid(
                    "CPU placement affinity requires allocation_mode='explicit'",
                ));
            }
        }
        Some(CpuAllocationMode::Explicit) => {
            let affinity = input
                .affinity
                .as_ref()
                .ok_or_else(|| invalid("allocation_mode='explicit' requires affinity"))?;
            if affinity.is_empty() {
                return Err(invalid(
                    "allocation_mode='explicit' affinity must not be empty",
                ));
            }
            if affinity.len() > MAX_SUPPORTED_VCPUS as usize {
                return Err(invalid(format!(
                    "affinity exceeds maximum {MAX_SUPPORTED_VCPUS} vCPUs"
                )));
            }
            let mut assigned_host_cpus = std::collections::BTreeSet::new();
            for (index, mapping) in affinity.iter().enumerate() {
                if mapping.vcpu != index as u32 {
                    return Err(invalid(
                        "affinity must be sorted by vcpu and cover 0..vcpus-1 exactly once",
                    ));
                }
                if mapping.host_cpus.len() != 1 {
                    return Err(invalid(format!(
                        "affinity vcpu {} must list exactly one host CPU",
                        mapping.vcpu
                    )));
                }
                let host_cpu = mapping.host_cpus[0];
                validate_host_cpu_id(host_cpu)
                    .map_err(|reason| invalid(format!("affinity host CPU invalid: {reason}")))?;
                if !assigned_host_cpus.insert(host_cpu) {
                    return Err(invalid(format!("affinity repeats host CPU {host_cpu}")));
                }
            }
            let encoded = serde_json::to_string(affinity)
                .map_err(|error| invalid(format!("failed to serialize affinity: {error}")))?;
            if encoded.len() > CPU_PLACEMENT_AFFINITY_MAX_BYTES {
                return Err(invalid(format!(
                    "CPU placement affinity exceeds {CPU_PLACEMENT_AFFINITY_MAX_BYTES} bytes"
                )));
            }
        }
        Some(CpuAllocationMode::Exclusive) => {
            if input.affinity.is_some() {
                return Err(invalid(
                    "allocation_mode='exclusive' must not store explicit affinity ids",
                ));
            }
            if input.topology.is_none() {
                return Err(invalid(
                    "allocation_mode='exclusive' requires portable topology",
                ));
            }
            if input.core_scheduling != Some(CoreScheduling::Vm) {
                return Err(invalid(
                    "allocation_mode='exclusive' requires core_scheduling='Vm'",
                ));
            }
        }
    }
    Ok(())
}

#[derive(Clone)]
pub struct CpuPlacementRepository {
    pool: StorePool,
}

impl CpuPlacementRepository {
    pub fn new(pool: StorePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &StorePool {
        &self.pool
    }

    /// Read a live VM's portable placement carrier. Absent means no placement.
    pub async fn get(&self, vm_id: &str) -> Result<Option<CpuPlacementRecord>, StoreError> {
        let mut conn = self.pool.acquire().await?;
        Self::get_on(&mut conn, vm_id).await
    }

    pub async fn get_on(
        conn: &mut sqlx::SqliteConnection,
        vm_id: &str,
    ) -> Result<Option<CpuPlacementRecord>, StoreError> {
        let row = sqlx::query_as::<
            _,
            (
                String,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
            ),
        >(
            r#"SELECT p.vm_id, p.topology_json, p.core_scheduling, p.allocation_mode, p.affinity_json
               FROM vm_cpu_placement p
               JOIN live_vms v ON v.vm_id = p.vm_id
               WHERE p.vm_id = ?"#,
        )
        .bind(vm_id)
        .fetch_optional(&mut *conn)
        .await?;
        let Some((vm_id, topology_json, core_scheduling, allocation_mode, affinity_json)) = row
        else {
            return Ok(None);
        };
        let topology = topology_json
            .map(|raw| {
                serde_json::from_str::<CpuTopology>(&raw)
                    .map_err(|error| StoreError::Database(sqlx::Error::Decode(Box::new(error))))
            })
            .transpose()?;
        let core_scheduling = core_scheduling
            .map(|raw| match raw.as_str() {
                "Vm" => Ok(CoreScheduling::Vm),
                "Vcpu" => Ok(CoreScheduling::Vcpu),
                "Off" => Ok(CoreScheduling::Off),
                other => Err(StoreError::Database(sqlx::Error::Decode(Box::new(
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("unknown core_scheduling {other:?}"),
                    ),
                )))),
            })
            .transpose()?;
        let allocation_mode = allocation_mode
            .map(CpuAllocationMode::try_from)
            .transpose()
            .map_err(|error| StoreError::Database(sqlx::Error::Decode(Box::new(error))))?;
        let affinity = affinity_json
            .map(|raw| {
                serde_json::from_str::<Vec<CpuAffinityMapping>>(&raw)
                    .map_err(|error| StoreError::Database(sqlx::Error::Decode(Box::new(error))))
            })
            .transpose()?;
        Ok(Some(CpuPlacementRecord {
            vm_id,
            topology,
            core_scheduling,
            allocation_mode,
            affinity,
        }))
    }

    /// Atomically insert or replace a live VM's portable placement row.
    pub async fn replace(&self, vm_id: &str, input: &CpuPlacementInput) -> Result<(), StoreError> {
        validate_cpu_placement_input(input)?;
        let topology_json = input
            .topology
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| invalid(format!("failed to serialize topology: {error}")))?;
        let affinity_json = input
            .affinity
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| invalid(format!("failed to serialize affinity: {error}")))?;
        let mut tx = self.pool.begin().await?;
        let live: i64 = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM live_vms WHERE vm_id = ?)")
            .bind(vm_id)
            .fetch_one(&mut *tx)
            .await?;
        if live == 0 {
            return Err(StoreError::NotFound {
                entity: "vm",
                id: vm_id.to_string(),
            });
        }
        sqlx::query(
            r#"INSERT INTO vm_cpu_placement
               (vm_id, topology_json, core_scheduling, allocation_mode, affinity_json)
               VALUES (?, ?, ?, ?, ?)
               ON CONFLICT (vm_id) DO UPDATE SET
                   topology_json = excluded.topology_json,
                   core_scheduling = excluded.core_scheduling,
                   allocation_mode = excluded.allocation_mode,
                   affinity_json = excluded.affinity_json"#,
        )
        .bind(vm_id)
        .bind(&topology_json)
        .bind(input.core_scheduling.map(CoreScheduling::as_str))
        .bind(input.allocation_mode.map(CpuAllocationMode::as_str))
        .bind(&affinity_json)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Clear placement by deleting the row atomically.
    pub async fn delete(&self, vm_id: &str) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM vm_cpu_placement WHERE vm_id = ?")
            .bind(vm_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::create_test_pool;
    use crate::StorePool;

    async fn seed_vm(pool: &StorePool, vm_id: &str) {
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
            .bind(vm_id)
            .bind(vm_id)
            .execute(pool)
            .await
            .unwrap();
    }

    fn topology() -> CpuTopology {
        CpuTopology {
            threads_per_core: 1,
            cores_per_die: 2,
            dies_per_package: 1,
            packages: 1,
        }
    }

    fn explicit_input() -> CpuPlacementInput {
        CpuPlacementInput {
            topology: Some(topology()),
            core_scheduling: Some(CoreScheduling::Off),
            allocation_mode: Some(CpuAllocationMode::Explicit),
            affinity: Some(vec![
                CpuAffinityMapping {
                    vcpu: 0,
                    host_cpus: vec![0],
                },
                CpuAffinityMapping {
                    vcpu: 1,
                    host_cpus: vec![1],
                },
            ]),
        }
    }

    #[tokio::test]
    async fn placement_absent_insert_replace_clear_cascade_and_reuse() {
        let pool = create_test_pool().await;
        seed_vm(&pool, "vm-place").await;
        let repo = CpuPlacementRepository::new(pool.clone());
        assert!(repo.get("vm-place").await.unwrap().is_none());

        repo.replace("vm-place", &explicit_input()).await.unwrap();
        let record = repo.get("vm-place").await.unwrap().unwrap();
        assert_eq!(record.topology, Some(topology()));
        assert_eq!(record.core_scheduling, Some(CoreScheduling::Off));
        assert_eq!(record.allocation_mode, Some(CpuAllocationMode::Explicit));
        assert_eq!(record.affinity.as_ref().unwrap().len(), 2);

        // Updates replace atomically; exclusive stores no affinity ids.
        let exclusive = CpuPlacementInput {
            topology: Some(topology()),
            core_scheduling: Some(CoreScheduling::Vm),
            allocation_mode: Some(CpuAllocationMode::Exclusive),
            affinity: None,
        };
        repo.replace("vm-place", &exclusive).await.unwrap();
        let record = repo.get("vm-place").await.unwrap().unwrap();
        assert_eq!(record.allocation_mode, Some(CpuAllocationMode::Exclusive));
        assert_eq!(record.core_scheduling, Some(CoreScheduling::Vm));
        assert!(record.affinity.is_none());

        // Clearing deletes the row.
        repo.delete("vm-place").await.unwrap();
        assert!(repo.get("vm-place").await.unwrap().is_none());

        // Hard VM deletion cascades and a reused id cannot inherit placement.
        repo.replace("vm-place", &explicit_input()).await.unwrap();
        sqlx::query("DELETE FROM vms WHERE vm_id = 'vm-place'")
            .execute(&pool)
            .await
            .unwrap();
        let rows: i64 =
            sqlx::query_scalar("SELECT count(*) FROM vm_cpu_placement WHERE vm_id = 'vm-place'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(rows, 0, "hard VM delete must cascade placement");
        seed_vm(&pool, "vm-place").await;
        assert!(repo.get("vm-place").await.unwrap().is_none());

        // Missing VM fails closed.
        let missing = repo.replace("vm-missing", &explicit_input()).await;
        assert!(matches!(
            missing,
            Err(StoreError::NotFound { entity: "vm", .. })
        ));
    }

    #[tokio::test]
    async fn placement_rejects_invalid_semantics_before_persistence() {
        let pool = create_test_pool().await;
        seed_vm(&pool, "vm-invalid").await;
        let repo = CpuPlacementRepository::new(pool);
        let cases = vec![
            CpuPlacementInput::default(),
            CpuPlacementInput {
                allocation_mode: Some(CpuAllocationMode::Explicit),
                affinity: None,
                ..Default::default()
            },
            CpuPlacementInput {
                topology: Some(topology()),
                core_scheduling: Some(CoreScheduling::Vm),
                allocation_mode: None,
                affinity: Some(vec![CpuAffinityMapping {
                    vcpu: 0,
                    host_cpus: vec![0],
                }]),
            },
            CpuPlacementInput {
                topology: Some(topology()),
                core_scheduling: Some(CoreScheduling::Vcpu),
                allocation_mode: Some(CpuAllocationMode::Exclusive),
                affinity: None,
            },
            CpuPlacementInput {
                topology: Some(topology()),
                core_scheduling: Some(CoreScheduling::Vm),
                allocation_mode: Some(CpuAllocationMode::Exclusive),
                affinity: Some(vec![CpuAffinityMapping {
                    vcpu: 0,
                    host_cpus: vec![0],
                }]),
            },
            CpuPlacementInput {
                core_scheduling: Some(CoreScheduling::Off),
                allocation_mode: Some(CpuAllocationMode::Explicit),
                affinity: Some(vec![CpuAffinityMapping {
                    vcpu: 0,
                    host_cpus: vec![0, 1],
                }]),
                ..Default::default()
            },
            CpuPlacementInput {
                core_scheduling: Some(CoreScheduling::Off),
                allocation_mode: Some(CpuAllocationMode::Explicit),
                affinity: Some(vec![
                    CpuAffinityMapping {
                        vcpu: 1,
                        host_cpus: vec![0],
                    },
                    CpuAffinityMapping {
                        vcpu: 0,
                        host_cpus: vec![1],
                    },
                ]),
                ..Default::default()
            },
            CpuPlacementInput {
                core_scheduling: Some(CoreScheduling::Off),
                allocation_mode: Some(CpuAllocationMode::Explicit),
                affinity: Some(vec![
                    CpuAffinityMapping {
                        vcpu: 0,
                        host_cpus: vec![0],
                    },
                    CpuAffinityMapping {
                        vcpu: 1,
                        host_cpus: vec![0],
                    },
                ]),
                ..Default::default()
            },
        ];

        for case in cases {
            assert!(
                matches!(
                    repo.replace("vm-invalid", &case).await,
                    Err(StoreError::InvalidConfiguration { .. })
                ),
                "invalid placement must be rejected: {case:?}"
            );
        }
        assert!(repo.get("vm-invalid").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn placement_is_cleared_by_delete_tombstone_transaction() {
        let pool = create_test_pool().await;
        seed_vm(&pool, "vm-delete-place").await;
        let repo = CpuPlacementRepository::new(pool.clone());
        repo.replace("vm-delete-place", &explicit_input())
            .await
            .unwrap();

        // create_test_pool runs all migrations, including the delete-tombstone
        // view and operation tables. Seed an in-flight DeleteVm operation.
        sqlx::query(
            "INSERT INTO operations
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type,
              status, desired_generation, requested_at, updated_at)
             VALUES ('op-delete-place', 'idem-delete-place', 'vm', 'vm-delete-place',
                     'DeleteVm', 'Running', 2, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let ops = crate::OperationRepository::new(pool.clone());
        let completion = crate::OperationStatusUpdateInput {
            operation_id: chv_controlplane_types::domain::OperationId::new("op-delete-place")
                .unwrap(),
            status: chv_controlplane_types::domain::OperationStatus::Succeeded,
            error_code: None,
            error_message: None,
            observed_generation: Some(chv_controlplane_types::domain::Generation::new(2)),
            updated_by: Some("test".into()),
            updated_unix_ms: 2000,
        };
        let detached = ops
            .complete_delete_vm_succeeded(&completion, "vm-delete-place")
            .await
            .unwrap();
        assert_eq!(detached, 0);
        assert!(
            repo.get("vm-delete-place").await.unwrap().is_none(),
            "DeleteVm tombstone must clear placement so a reused id cannot inherit it"
        );
        let rows: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM vm_cpu_placement WHERE vm_id = 'vm-delete-place'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(rows, 0);
    }
}
