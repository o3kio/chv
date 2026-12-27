//! Shared #1256 slice 2 hugepage policy resolution and preflight helpers.
//!
//! The CP persists explicit hugepage policy on `vms` and fresh host inventory
//! in `node_hugepage_*`. This module keeps the read-only preflight rules in
//! one place so shared-migration admission and desired-state dispatch agree
//! on coherence, capability gating, inventory freshness, policy match, and
//! inventory-based capacity fast-fail. The destination node's Core admission
//! remains the authoritative durable reservation gate.

use chv_common::hypervisor::{
    validate_hugepage_policy, validate_hugepage_size_bytes, HUGE_PAGE_ACCOUNTING_CAPABILITY,
};
use chv_controlplane_store::{
    HugepageInventoryRecord, HugepageInventoryRepository, HugepageProbeStatus,
    HypervisorSettingsRepository, NodeRepository, StorePool,
};
use chv_controlplane_types::domain::NodeId;
use chv_errors::ChvError;

use crate::migration_shared::refusal;

/// Persisted per-VM hugepage policy plus effective global fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VmHugepagePolicy {
    pub memory_hugepages: Option<bool>,
    pub memory_hugepage_size_bytes: Option<u64>,
    pub memory_bytes: u64,
}

impl VmHugepagePolicy {
    pub(crate) fn effective_hugepages(&self, global_memory_hugepages: bool) -> bool {
        self.memory_hugepages.unwrap_or(global_memory_hugepages)
    }
}

/// Resolve the persisted hugepage columns for a VM without mutation.
///
/// Reads through `live_vms`, so a succeeded `DeleteVm` tombstone is reported
/// as `NotFound`. Callers that gate raw-row desired-state dispatch must use
/// [`load_vm_hugepage_policy_including_tombstones`] instead.
pub(crate) async fn load_vm_hugepage_policy(
    pool: &StorePool,
    vm_id: &str,
) -> Result<VmHugepagePolicy, ChvError> {
    load_vm_hugepage_policy_with_scope(pool, vm_id, false).await
}

/// Resolve the persisted hugepage columns from the raw `vms` row, including a
/// succeeded-delete tombstone. `build_agent_vm_spec_inner` reads raw `vms` +
/// `vm_desired_state`, so capability gating must inspect the same row rather
/// than letting a tombstone (or deleted-id reuse that preserves the retained
/// hugepage columns) bypass the node capability check.
pub(crate) async fn load_vm_hugepage_policy_including_tombstones(
    pool: &StorePool,
    vm_id: &str,
) -> Result<VmHugepagePolicy, ChvError> {
    load_vm_hugepage_policy_with_scope(pool, vm_id, true).await
}

async fn load_vm_hugepage_policy_with_scope(
    pool: &StorePool,
    vm_id: &str,
    include_tombstones: bool,
) -> Result<VmHugepagePolicy, ChvError> {
    let sql = if include_tombstones {
        r#"SELECT v.hv_memory_hugepages, v.hv_memory_hugepage_size_bytes, vds.memory_bytes
           FROM vms v
           LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
           WHERE v.vm_id = ?"#
    } else {
        r#"SELECT v.hv_memory_hugepages, v.hv_memory_hugepage_size_bytes, vds.memory_bytes
           FROM live_vms v
           LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
           WHERE v.vm_id = ?"#
    };
    let row: Option<(Option<bool>, Option<i64>, Option<i64>)> = sqlx::query_as(sql)
        .bind(vm_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to read VM hugepage policy for {vm_id}: {e}"),
        })?;
    let Some((memory_hugepages, size_bytes, memory_bytes)) = row else {
        return Err(ChvError::NotFound {
            resource: "vm".to_string(),
            id: vm_id.to_string(),
        });
    };
    let size_bytes = match size_bytes {
        Some(size) if size > 0 => Some(size as u64),
        Some(size) => {
            return Err(ChvError::InvalidArgument {
                field: "memory_hugepage_size_bytes".to_string(),
                reason: format!("persisted hugepage size {size} must be positive"),
            })
        }
        None => None,
    };
    if size_bytes.is_some() && memory_hugepages == Some(false) {
        return Err(ChvError::InvalidArgument {
            field: "memory_hugepage_size_bytes".to_string(),
            reason: format!(
                "persisted memory_hugepage_size_bytes requires effective memory_hugepages=true for VM {vm_id}"
            ),
        });
    }
    Ok(VmHugepagePolicy {
        memory_hugepages,
        memory_hugepage_size_bytes: size_bytes,
        memory_bytes: memory_bytes.unwrap_or(512 * 1024 * 1024) as u64,
    })
}

/// Translate a node/Core admission refusal code into the shared-migration
/// contract vocabulary when one exists.
pub(crate) fn map_node_hugepage_refusal_code(code: &str) -> Option<&'static str> {
    match code {
        "HUGE_PAGE_INVENTORY_UNAVAILABLE" => Some("MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE"),
        "HUGE_PAGE_SIZE_UNSUPPORTED" => Some("MIGRATION_HUGE_PAGE_UNSUPPORTED"),
        "HUGE_PAGE_CAPACITY_EXHAUSTED" => Some("MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED"),
        "MIGRATION_HUGE_PAGE_UNSUPPORTED" => Some("MIGRATION_HUGE_PAGE_UNSUPPORTED"),
        "MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE" => {
            Some("MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE")
        }
        "MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED" => Some("MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED"),
        "MIGRATION_HUGE_PAGE_POLICY_MISMATCH" => Some("MIGRATION_HUGE_PAGE_POLICY_MISMATCH"),
        _ => None,
    }
}

pub(crate) async fn load_global_memory_hugepages(pool: &StorePool) -> Result<bool, ChvError> {
    let settings = HypervisorSettingsRepository::new(pool.clone())
        .get_settings()
        .await
        .map_err(|e| ChvError::BackendUnavailable {
            backend: "controlplane-store".to_string(),
            reason: format!("failed to read hypervisor_settings: {e}"),
        })?;
    Ok(settings.memory_hugepages)
}

/// Validate the modelled hugepage policy against the VM's memory size.
pub(crate) fn validate_vm_hugepage_policy_fields(
    memory_hugepages: Option<bool>,
    memory_hugepage_size_bytes: Option<u64>,
    memory_bytes: u64,
    field_prefix: &str,
) -> Result<(), ChvError> {
    validate_hugepage_policy(
        memory_hugepages,
        memory_hugepage_size_bytes,
        Some(memory_bytes),
    )
    .map_err(|reason| ChvError::InvalidArgument {
        field: format!("{field_prefix}memory_hugepage_size_bytes"),
        reason,
    })
}

pub(crate) async fn node_advertises_hugepage_accounting(
    pool: &StorePool,
    node_id: &str,
    role: &str,
) -> Result<bool, ChvError> {
    let node = NodeId::new(node_id.to_string()).map_err(|error| ChvError::InvalidArgument {
        field: "node_id".to_string(),
        reason: format!("invalid {role} node id {node_id:?}: {error}"),
    })?;
    NodeRepository::new(pool.clone())
        .has_feature_capability(&node, HUGE_PAGE_ACCOUNTING_CAPABILITY)
        .await
        .map_err(|error| ChvError::BackendUnavailable {
            backend: "controlplane-store".to_string(),
            reason: format!(
                "failed to read feature capabilities for {role} node {node_id}: {error}"
            ),
        })
}

/// Inventory-based CP preflight for any migration of a VM with effective
/// hugepages. Refusals happen before journaling and carry the contract
/// `MIGRATION_HUGE_PAGE_*` codes. This is read-only fast-fail only; the
/// destination node Core admission remains authoritative for durable
/// capacity.
pub(crate) async fn preflight_migration_hugepages(
    pool: &StorePool,
    vm_id: &str,
    source_node_id: &str,
    dest_node_id: &str,
) -> Result<(), ChvError> {
    let policy = load_vm_hugepage_policy(pool, vm_id).await?;
    let global = load_global_memory_hugepages(pool).await?;
    if !policy.effective_hugepages(global) {
        if policy.memory_hugepage_size_bytes.is_some() {
            return Err(ChvError::InvalidArgument {
                field: "memory_hugepage_size_bytes".to_string(),
                reason: format!(
                    "vm {vm_id} persisted memory_hugepage_size_bytes requires effective memory_hugepages=true"
                ),
            });
        }
        return Ok(());
    }
    if source_node_id == dest_node_id {
        return Err(refusal(
            "MIGRATION_HUGE_PAGE_UNSUPPORTED",
            format!(
                "vm {vm_id} has effective hugepages; same-node hugepage transfer is out of \
                 slice-2 scope and is refused"
            ),
        ));
    }

    if let Some(size) = policy.memory_hugepage_size_bytes {
        validate_hugepage_size_bytes(size).map_err(|reason| {
            refusal(
                "MIGRATION_HUGE_PAGE_UNSUPPORTED",
                format!("vm {vm_id} persisted hugepage size is unsupported: {reason}"),
            )
        })?;
    }
    validate_hugepage_policy(
        Some(true),
        policy.memory_hugepage_size_bytes,
        Some(policy.memory_bytes),
    )
    .map_err(|reason| {
        refusal(
            "MIGRATION_HUGE_PAGE_UNSUPPORTED",
            format!("vm {vm_id} hugepage policy is invalid: {reason}"),
        )
    })?;

    for (node_id, role) in [(source_node_id, "source"), (dest_node_id, "destination")] {
        if !node_advertises_hugepage_accounting(pool, node_id, role).await? {
            return Err(refusal(
                "MIGRATION_HUGE_PAGE_UNSUPPORTED",
                format!(
                    "{role} node {node_id} does not advertise {HUGE_PAGE_ACCOUNTING_CAPABILITY}; \
                     hugepage migration is refused before journaling"
                ),
            ));
        }
    }

    let repo = HugepageInventoryRepository::new(pool.clone());
    let now_ms = chv_common::now_unix_ms();
    let mut records = Vec::with_capacity(2);
    for (node_id, role) in [(source_node_id, "source"), (dest_node_id, "destination")] {
        let node = NodeId::new(node_id.to_string()).map_err(|error| ChvError::InvalidArgument {
            field: "node_id".to_string(),
            reason: format!("invalid {role} node id {node_id:?}: {error}"),
        })?;
        let record = repo
            .get(&node)
            .await
            .map_err(|error| ChvError::BackendUnavailable {
                backend: "controlplane-store".to_string(),
                reason: format!(
                    "failed to read hugepage inventory for {role} node {node_id}: {error}"
                ),
            })?
            .ok_or_else(|| {
                refusal(
                    "MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE",
                    format!("{role} node {node_id} has no host hugepage inventory report"),
                )
            })?;
        if record.status != HugepageProbeStatus::Ok
            || !record.is_fresh(
                now_ms,
                chv_controlplane_store::HUGEPAGE_INVENTORY_STALE_AFTER_MS,
            )
        {
            return Err(refusal(
                "MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE",
                format!(
                    "{role} node {node_id} hugepage inventory is {} or stale (status {:?}, \
                     probed_unix_ms {})",
                    if record.is_fresh(
                        now_ms,
                        chv_controlplane_store::HUGEPAGE_INVENTORY_STALE_AFTER_MS
                    ) {
                        "not OK"
                    } else {
                        "stale"
                    },
                    record.status,
                    record.probed_unix_ms
                ),
            ));
        }
        records.push((node_id, role, record));
    }

    let (_, _, source_record) = &records[0];
    let (dest_node_id_ref, _, dest_record) = &records[1];
    let source_default = source_record.default_page_size_bytes;
    let dest_default = dest_record.default_page_size_bytes;
    let source_size = match policy.memory_hugepage_size_bytes {
        Some(size) => size,
        None => {
            if source_default <= 0 {
                return Err(refusal(
                    "MIGRATION_HUGE_PAGE_UNSUPPORTED",
                    format!(
                        "source node {source_node_id} reports no default hugepage size; \
                         legacy boolean hugepages cannot be accounted"
                    ),
                ));
            }
            source_default as u64
        }
    };
    let dest_size = match policy.memory_hugepage_size_bytes {
        Some(size) => size,
        None => {
            if dest_default <= 0 {
                return Err(refusal(
                    "MIGRATION_HUGE_PAGE_UNSUPPORTED",
                    format!(
                        "destination node {dest_node_id_ref} reports no default hugepage size; \
                         legacy boolean hugepages cannot be accounted"
                    ),
                ));
            }
            dest_default as u64
        }
    };
    for (node_id, role, size) in [
        (source_node_id, "source", source_size),
        ((*dest_node_id_ref), "destination", dest_size),
    ] {
        if validate_hugepage_size_bytes(size).is_err() {
            return Err(refusal(
                "MIGRATION_HUGE_PAGE_UNSUPPORTED",
                format!("{role} node {node_id} hugepage size {size} bytes is unsupported"),
            ));
        }
    }
    if source_size != dest_size {
        return Err(refusal(
            "MIGRATION_HUGE_PAGE_POLICY_MISMATCH",
            format!(
                "source node {source_node_id} effective hugepage size {source_size} bytes differs \
                 from destination node {dest_node_id_ref} effective size {dest_size} bytes"
            ),
        ));
    }
    let page_size = source_size;
    if policy.memory_bytes == 0 || policy.memory_bytes % page_size != 0 {
        return Err(refusal(
            "MIGRATION_HUGE_PAGE_UNSUPPORTED",
            format!(
                "vm {vm_id} memory_bytes {} is not a positive exact multiple of hugepage size \
                 {page_size}",
                policy.memory_bytes
            ),
        ));
    }
    let required_pages = policy.memory_bytes / page_size;
    for (node_id, role, record) in [
        (source_node_id, "source", source_record),
        ((*dest_node_id_ref), "destination", dest_record),
    ] {
        let Some(pool) = record.pool(page_size as i64) else {
            return Err(refusal(
                "MIGRATION_HUGE_PAGE_UNSUPPORTED",
                format!(
                    "{role} node {node_id} host has no hugepage pool for size {page_size} bytes"
                ),
            ));
        };
        if role == "destination"
            && (pool.total_pages < 0
                || pool.free_pages < 0
                || required_pages > i64::MAX as u64
                || pool.free_pages < required_pages as i64
                || pool.total_pages < required_pages as i64)
        {
            return Err(refusal(
                "MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED",
                format!(
                    "destination node {node_id} size {page_size} bytes requires \
                     {required_pages} pages, free {}, total {} (inventory-based fast-fail; \
                     node Core admission remains authoritative)",
                    pool.free_pages, pool.total_pages
                ),
            ));
        }
    }
    Ok(())
}

/// Fail closed for the legacy `local_precopy` path (including same-node unix)
/// when the VM has effective hugepage policy: that path is not
/// reservation-aware and cannot transfer/duplicate pages with accounting.
pub(crate) async fn refuse_local_precopy_hugepages(
    pool: &StorePool,
    vm_id: &str,
) -> Result<(), ChvError> {
    let policy = match load_vm_hugepage_policy(pool, vm_id).await {
        Ok(policy) => policy,
        // Preflight fixtures/requests for a VM that does not exist must not be
        // reclassified as a hugepage refusal; downstream admission reports the
        // missing VM. Only an existing persisted policy can block this path.
        Err(ChvError::NotFound { .. }) => return Ok(()),
        Err(error) => return Err(error),
    };
    let global = load_global_memory_hugepages(pool).await?;
    if policy.effective_hugepages(global) {
        return Err(refusal(
            "MIGRATION_HUGE_PAGE_UNSUPPORTED",
            format!(
                "vm {vm_id} has effective hugepages; legacy local_precopy migration is not a \
                 reservation-aware hugepage transfer path and is refused"
            ),
        ));
    }
    if policy.memory_hugepage_size_bytes.is_some() {
        return Err(ChvError::InvalidArgument {
            field: "memory_hugepage_size_bytes".to_string(),
            reason: format!(
                "vm {vm_id} persisted memory_hugepage_size_bytes requires effective memory_hugepages=true"
            ),
        });
    }
    Ok(())
}

fn _assert_inventory_record_type(_: &HugepageInventoryRecord) {}

#[cfg(test)]
mod tests {
    use super::*;
    use chv_common::hypervisor::HUGE_PAGE_ACCOUNTING_CAPABILITY;
    use chv_controlplane_store::test_util::create_test_pool;
    use chv_controlplane_store::{
        HugepageInventoryInput, HugepageInventoryRepository, HugepagePoolInput,
        HugepageProbeStatus, NodeRepository, StorePool,
    };

    async fn seed_node(pool: &StorePool, node_id: &str, advertised: &[String]) {
        sqlx::query(
            "INSERT OR IGNORE INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)",
        )
        .bind(node_id)
        .bind(format!("host-{node_id}"))
        .bind(format!("Node {node_id}"))
        .execute(pool)
        .await
        .expect("seed node");
        NodeRepository::new(pool.clone())
            .set_feature_capabilities(
                &NodeId::new(node_id.to_string()).unwrap(),
                advertised,
                chv_common::now_unix_ms(),
            )
            .await
            .expect("seed capabilities");
    }

    async fn seed_vm(
        pool: &StorePool,
        vm_id: &str,
        source: &str,
        hugepages: Option<bool>,
        size: Option<i64>,
        memory_bytes: i64,
    ) {
        sqlx::query(
            "INSERT INTO vms (vm_id, node_id, display_name, hv_memory_shared, hv_memory_hugepages, hv_memory_hugepage_size_bytes, placement_generation) VALUES (?, ?, ?, 0, ?, ?, 1)",
        )
        .bind(vm_id)
        .bind(source)
        .bind(vm_id)
        .bind(hugepages)
        .bind(size)
        .execute(pool)
        .await
        .expect("seed vm");
        sqlx::query(
            "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id, cpu_count, memory_bytes, desired_power_state) VALUES (?, 1, ?, 1, ?, 'Running')",
        )
        .bind(vm_id)
        .bind(source)
        .bind(memory_bytes)
        .execute(pool)
        .await
        .expect("seed desired state");
    }

    async fn seed_inventory(
        pool: &StorePool,
        node_id: &str,
        default_size: i64,
        status: HugepageProbeStatus,
        probed_unix_ms: i64,
        pools: Vec<(i64, i64, i64, i64, i64)>,
    ) {
        HugepageInventoryRepository::new(pool.clone())
            .replace(&HugepageInventoryInput {
                node_id: NodeId::new(node_id.to_string()).unwrap(),
                default_page_size_bytes: default_size,
                probed_unix_ms,
                status,
                detail: None,
                pools: pools
                    .into_iter()
                    .map(
                        |(
                            page_size_bytes,
                            total_pages,
                            free_pages,
                            reserved_pages,
                            surplus_pages,
                        )| HugepagePoolInput {
                            page_size_bytes,
                            total_pages,
                            free_pages,
                            reserved_pages,
                            surplus_pages,
                        },
                    )
                    .collect(),
            })
            .await
            .expect("seed inventory");
    }

    async fn seed_pair(pool: &StorePool, capabilities: bool, pools_2m: (i64, i64)) {
        let caps = if capabilities {
            vec![HUGE_PAGE_ACCOUNTING_CAPABILITY.to_string()]
        } else {
            Vec::new()
        };
        seed_node(pool, "node-a", &caps).await;
        seed_node(pool, "node-b", &caps).await;
        let now = chv_common::now_unix_ms();
        seed_inventory(
            pool,
            "node-a",
            2_097_152,
            HugepageProbeStatus::Ok,
            now,
            vec![(2_097_152, 128, 128, 0, 0)],
        )
        .await;
        seed_inventory(
            pool,
            "node-b",
            2_097_152,
            HugepageProbeStatus::Ok,
            now,
            vec![(2_097_152, pools_2m.0, pools_2m.1, 0, 0)],
        )
        .await;
    }

    fn assert_code(error: ChvError, expected: &str) {
        match error {
            ChvError::Precondition { code, .. } => assert_eq!(code, expected),
            other => panic!("expected precondition {expected}, got {other:?}"),
        }
    }

    #[test]
    fn policy_helpers_validate_coherence_alignment_and_node_refusal_mapping() {
        assert!(validate_vm_hugepage_policy_fields(
            Some(true),
            Some(2_097_152),
            2 * 1024 * 1024 * 1024,
            "hypervisor_overrides."
        )
        .is_ok());
        assert!(matches!(
            validate_vm_hugepage_policy_fields(
                Some(true),
                Some(2_097_152),
                3 * 1024 * 1024,
                "hypervisor_overrides."
            ),
            Err(ChvError::InvalidArgument { field, .. })
                if field == "hypervisor_overrides.memory_hugepage_size_bytes"
        ));
        assert!(matches!(
            validate_vm_hugepage_policy_fields(
                Some(false),
                Some(2_097_152),
                1024 * 1024 * 1024,
                "hypervisor_overrides."
            ),
            Err(ChvError::InvalidArgument { .. })
        ));
        assert_eq!(
            map_node_hugepage_refusal_code("HUGE_PAGE_INVENTORY_UNAVAILABLE"),
            Some("MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE")
        );
        assert_eq!(
            map_node_hugepage_refusal_code("HUGE_PAGE_SIZE_UNSUPPORTED"),
            Some("MIGRATION_HUGE_PAGE_UNSUPPORTED")
        );
        assert_eq!(
            map_node_hugepage_refusal_code("HUGE_PAGE_CAPACITY_EXHAUSTED"),
            Some("MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED")
        );
        assert_eq!(
            map_node_hugepage_refusal_code("MIGRATION_HUGE_PAGE_POLICY_MISMATCH"),
            Some("MIGRATION_HUGE_PAGE_POLICY_MISMATCH")
        );
        assert_eq!(map_node_hugepage_refusal_code("NOT_HUGEPAGE"), None);
    }

    #[tokio::test]
    async fn persisted_policy_loads_and_refuses_false_with_size() {
        let pool = create_test_pool().await;
        seed_pair(&pool, true, (128, 128)).await;
        seed_vm(
            &pool,
            "vm-false-size",
            "node-a",
            Some(false),
            Some(2_097_152),
            2 * 1024 * 1024 * 1024,
        )
        .await;
        assert!(matches!(
            load_vm_hugepage_policy(&pool, "vm-false-size").await,
            Err(ChvError::InvalidArgument { .. })
        ));
        seed_vm(
            &pool,
            "vm-global-inherit",
            "node-a",
            None,
            Some(2_097_152),
            2 * 1024 * 1024 * 1024,
        )
        .await;
        let policy = load_vm_hugepage_policy(&pool, "vm-global-inherit")
            .await
            .expect("load inherit");
        assert_eq!(policy.memory_hugepages, None);
        assert_eq!(policy.memory_hugepage_size_bytes, Some(2_097_152));
        assert!(!policy.effective_hugepages(false));
        assert!(policy.effective_hugepages(true));
    }

    #[tokio::test]
    async fn migration_preflight_refuses_token_absence_and_same_node_before_inventory() {
        let pool = create_test_pool().await;
        seed_pair(&pool, false, (128, 128)).await;
        seed_vm(
            &pool,
            "vm-hp",
            "node-a",
            Some(true),
            Some(2_097_152),
            2 * 1024 * 1024 * 1024,
        )
        .await;
        assert_code(
            preflight_migration_hugepages(&pool, "vm-hp", "node-a", "node-b")
                .await
                .unwrap_err(),
            "MIGRATION_HUGE_PAGE_UNSUPPORTED",
        );
        assert_code(
            preflight_migration_hugepages(&pool, "vm-hp", "node-a", "node-a")
                .await
                .unwrap_err(),
            "MIGRATION_HUGE_PAGE_UNSUPPORTED",
        );
    }

    #[tokio::test]
    async fn migration_preflight_refuses_missing_stale_non_ok_inventory_and_missing_pool() {
        let pool = create_test_pool().await;
        seed_pair(&pool, true, (128, 128)).await;
        seed_vm(
            &pool,
            "vm-hp",
            "node-a",
            Some(true),
            Some(2_097_152),
            2 * 1024 * 1024 * 1024,
        )
        .await;
        let repo = HugepageInventoryRepository::new(pool.clone());
        let node_b = NodeId::new("node-b".to_string()).unwrap();
        repo.delete(&node_b).await.unwrap();
        assert_code(
            preflight_migration_hugepages(&pool, "vm-hp", "node-a", "node-b")
                .await
                .unwrap_err(),
            "MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE",
        );
        let now = chv_common::now_unix_ms();
        let stale = now - chv_controlplane_store::HUGEPAGE_INVENTORY_STALE_AFTER_MS - 1;
        seed_inventory(
            &pool,
            "node-b",
            2_097_152,
            HugepageProbeStatus::Ok,
            stale,
            vec![(2_097_152, 128, 128, 0, 0)],
        )
        .await;
        assert_code(
            preflight_migration_hugepages(&pool, "vm-hp", "node-a", "node-b")
                .await
                .unwrap_err(),
            "MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE",
        );
        seed_inventory(
            &pool,
            "node-b",
            2_097_152,
            HugepageProbeStatus::Partial,
            now,
            vec![(2_097_152, 128, 128, 0, 0)],
        )
        .await;
        assert_code(
            preflight_migration_hugepages(&pool, "vm-hp", "node-a", "node-b")
                .await
                .unwrap_err(),
            "MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE",
        );
        seed_inventory(
            &pool,
            "node-b",
            2_097_152,
            HugepageProbeStatus::Ok,
            now,
            vec![(1_073_741_824, 128, 128, 0, 0)],
        )
        .await;
        assert_code(
            preflight_migration_hugepages(&pool, "vm-hp", "node-a", "node-b")
                .await
                .unwrap_err(),
            "MIGRATION_HUGE_PAGE_UNSUPPORTED",
        );
    }

    #[tokio::test]
    async fn migration_preflight_maps_capacity_policy_mismatch_and_admits_valid_policy() {
        let pool = create_test_pool().await;
        seed_pair(&pool, true, (512, 128)).await;
        seed_vm(
            &pool,
            "vm-hp",
            "node-a",
            Some(true),
            Some(2_097_152),
            2 * 1024 * 1024 * 1024,
        )
        .await;
        // Requires 1024 pages, destination has only 128.
        assert_code(
            preflight_migration_hugepages(&pool, "vm-hp", "node-a", "node-b")
                .await
                .unwrap_err(),
            "MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED",
        );

        // Enough destination capacity admits.
        seed_pair(&pool, true, (4096, 2048)).await;
        preflight_migration_hugepages(&pool, "vm-hp", "node-a", "node-b")
            .await
            .expect("valid hugepage migration preflight");

        // Default-size mismatch (source 2 MiB default vs destination 1 GiB)
        // is a policy mismatch for legacy boolean-only hugepages.
        seed_vm(
            &pool,
            "vm-legacy",
            "node-a",
            Some(true),
            None,
            2 * 1024 * 1024 * 1024,
        )
        .await;
        let now = chv_common::now_unix_ms();
        seed_inventory(
            &pool,
            "node-a",
            2_097_152,
            HugepageProbeStatus::Ok,
            now,
            vec![(2_097_152, 4096, 4096, 0, 0)],
        )
        .await;
        seed_inventory(
            &pool,
            "node-b",
            1_073_741_824,
            HugepageProbeStatus::Ok,
            now,
            vec![(1_073_741_824, 8, 8, 0, 0), (2_097_152, 4096, 4096, 0, 0)],
        )
        .await;
        assert_code(
            preflight_migration_hugepages(&pool, "vm-legacy", "node-a", "node-b")
                .await
                .unwrap_err(),
            "MIGRATION_HUGE_PAGE_POLICY_MISMATCH",
        );
        // Matching default size admits legacy boolean-only hugepages.
        seed_inventory(
            &pool,
            "node-b",
            2_097_152,
            HugepageProbeStatus::Ok,
            now,
            vec![(2_097_152, 4096, 2048, 0, 0)],
        )
        .await;
        preflight_migration_hugepages(&pool, "vm-legacy", "node-a", "node-b")
            .await
            .expect("legacy boolean hugepages admitted through host-default accounting");
    }

    #[tokio::test]
    async fn local_precopy_refuses_effective_hugepages_and_incoherent_size() {
        let pool = create_test_pool().await;
        seed_pair(&pool, true, (128, 128)).await;
        seed_vm(
            &pool,
            "vm-hp",
            "node-a",
            Some(true),
            Some(2_097_152),
            2 * 1024 * 1024 * 1024,
        )
        .await;
        assert_code(
            refuse_local_precopy_hugepages(&pool, "vm-hp")
                .await
                .unwrap_err(),
            "MIGRATION_HUGE_PAGE_UNSUPPORTED",
        );
        seed_vm(
            &pool,
            "vm-bad-size",
            "node-a",
            Some(false),
            Some(2_097_152),
            2 * 1024 * 1024 * 1024,
        )
        .await;
        assert!(matches!(
            refuse_local_precopy_hugepages(&pool, "vm-bad-size").await,
            Err(ChvError::InvalidArgument { .. })
        ));
        seed_vm(
            &pool,
            "vm-plain",
            "node-a",
            None,
            None,
            2 * 1024 * 1024 * 1024,
        )
        .await;
        refuse_local_precopy_hugepages(&pool, "vm-plain")
            .await
            .expect("non-hugepage local_precopy is unaffected");
    }
}
