//! #1204 B4.1 create-time compute reservation admission fence.
//!
//! B4.1 deliberately adds no CP durable reservation column. The internal agent
//! support-report fence is therefore observed only in this in-memory cache and
//! every reservation-bearing spec reaching a CP boundary that lacks a durable
//! carrier is refused fail-closed before journaling, placement, or dispatch.
//!
//! Cache freshness is anchored to the control plane's receipt time for each
//! accepted inventory report. Every fresh report replaces the previous entry
//! (including a fresh `false`), and process restart / absent report / stale
//! report all make support unproven until a new positive report arrives.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use cellhv_core_types::{
    COMPUTE_RESERVATION_DURABLE_CARRIER_UNAVAILABLE, COMPUTE_RESERVATION_MIGRATION_UNSUPPORTED,
    COMPUTE_RESERVATION_SUPPORT_UNPROVEN,
};
use chv_controlplane_store::StorePool;
use chv_controlplane_types::cluster::INVENTORY_STALE_AFTER_SECONDS;
use chv_controlplane_types::domain::OperationStatus;
use chv_errors::ChvError;
use std::str::FromStr;

use crate::error::ControlPlaneServiceError;

#[derive(Debug, Clone, Copy)]
struct NodeComputeReservationSupportRecord {
    supported: bool,
    observed_at_ms: i64,
}

/// Process-local admission cache for the internal inventory support fence.
/// There is no durable CP backing by design (no migration in B4.1).
#[derive(Debug, Default)]
pub struct NodeComputeReservationSupportCache {
    entries: RwLock<HashMap<String, NodeComputeReservationSupportRecord>>,
}

impl NodeComputeReservationSupportCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the node's support state from an accepted inventory report.
    /// A fresh `false` withdraws prior positive support; it is never merged.
    pub fn record_report(&self, node_id: &str, supported: bool, now_ms: i64) {
        let mut entries = self
            .entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        entries.insert(
            node_id.to_string(),
            NodeComputeReservationSupportRecord {
                supported,
                observed_at_ms: now_ms,
            },
        );
    }

    /// Fail-closed support check: absent, false, or stale entries are all
    /// unproven. The freshness bound is inclusive, matching the inventory
    /// schedulability gate.
    pub fn is_supported(&self, node_id: &str, now_ms: i64) -> bool {
        let entries = self
            .entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(record) = entries.get(node_id) else {
            return false;
        };
        if !record.supported {
            return false;
        }
        let age_ms = now_ms.saturating_sub(record.observed_at_ms);
        age_ms <= INVENTORY_STALE_AFTER_SECONDS.saturating_mul(1000)
    }

    /// Clear all entries. Production never calls this during normal operation
    /// (process restart naturally starts empty); tests use it to model restart.
    #[cfg(test)]
    pub fn clear_for_test(&self) {
        let mut entries = self
            .entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        entries.clear();
    }
}

/// #1204 B4.2 process-local admission cache for the internal
/// `NodeInventory.live_compute_update_support` fence. No durable CP backing
/// (no migration); every fresh accepted inventory report replaces the prior
/// value, and absent/false/stale/restart/withdrawal all fail closed.
#[derive(Debug, Default)]
pub struct NodeLiveComputeUpdateSupportCache {
    entries: RwLock<HashMap<String, NodeComputeReservationSupportRecord>>,
}

impl NodeLiveComputeUpdateSupportCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the node's live-compute support state from a fresh accepted
    /// inventory report. A fresh `false` withdraws prior positive support;
    /// entries are never merged/COALESCEd.
    pub fn record_report(&self, node_id: &str, supported: bool, now_ms: i64) {
        let mut entries = self
            .entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        entries.insert(
            node_id.to_string(),
            NodeComputeReservationSupportRecord {
                supported,
                observed_at_ms: now_ms,
            },
        );
    }

    /// Fail-closed support check: absent, false, or stale entries are all
    /// unproven. The freshness bound is inclusive, matching inventory
    /// schedulability.
    pub fn is_supported(&self, node_id: &str, now_ms: i64) -> bool {
        let entries = self
            .entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(record) = entries.get(node_id) else {
            return false;
        };
        if !record.supported {
            return false;
        }
        let age_ms = now_ms.saturating_sub(record.observed_at_ms);
        age_ms <= INVENTORY_STALE_AFTER_SECONDS.saturating_mul(1000)
    }

    /// Clear all entries to model CP restart. Production never calls this in
    /// normal operation (restart starts with an empty cache).
    #[cfg(test)]
    pub fn clear_for_test(&self) {
        let mut entries = self
            .entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        entries.clear();
    }
}

/// #1204 B4.2 internal default-off CP pre-dispatch support fence. Refuses any
/// live compute intent before journaling/dispatch unless the target node has a
/// fresh positive internal `live_compute_update_support` report and the
/// internal default-false CP gate is explicitly enabled for a hermetic test
/// seam. This is defense in depth: the public stopped-only compute-resize gate
/// remains first and unchanged, so production CP still refuses every running
/// compute resize and sends no agent wire request.
pub(crate) fn ensure_live_compute_update_support(
    target_node_id: Option<&str>,
    cache: Option<&Arc<NodeLiveComputeUpdateSupportCache>>,
    gate_enabled: bool,
    now_ms: i64,
    boundary: &str,
) -> Result<(), ControlPlaneServiceError> {
    let support_proven = gate_enabled
        && match (target_node_id, cache) {
            (Some(node_id), Some(cache)) => cache.is_supported(node_id, now_ms),
            _ => false,
        };
    if !support_proven {
        return Err(ControlPlaneServiceError::ClusterApi {
            status: 409,
            code: cellhv_core_types::LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN.to_string(),
            message: format!(
                "{boundary}: live compute update support is unproven or disabled (absent, false, stale, restarted, or withdrawn internal support proof); refused before journaling/dispatch with no agent wire request"
            ),
        });
    }
    Ok(())
}

/// Refuse a raw reservation-bearing CP spec at a boundary with no durable
/// carrier. The target support cache is consulted first so an absent, false,
/// or stale report yields the stable `COMPUTE_RESERVATION_SUPPORT_UNPROVEN`
/// code; even a fresh positive report still refuses because the CP cannot
/// faithfully derive or charge the reservation from an existing durable
/// carrier.
pub(crate) fn refuse_reservation_bearing_cp_spec(
    target_node_id: Option<&str>,
    cache: Option<&Arc<NodeComputeReservationSupportCache>>,
    now_ms: i64,
    boundary: &str,
) -> ControlPlaneServiceError {
    let support_proven = match (target_node_id, cache) {
        (Some(node_id), Some(cache)) => cache.is_supported(node_id, now_ms),
        _ => false,
    };
    if !support_proven {
        return ControlPlaneServiceError::ClusterApi {
            status: 409,
            code: COMPUTE_RESERVATION_SUPPORT_UNPROVEN.to_string(),
            message: format!(
                "{boundary}: target node compute reservation support is unproven (absent, false, or stale inventory report); create-time compute reservations are refused before journaling/dispatch"
            ),
        };
    }
    ControlPlaneServiceError::ClusterApi {
        status: 409,
        code: COMPUTE_RESERVATION_DURABLE_CARRIER_UNAVAILABLE.to_string(),
        message: format!(
            "{boundary}: reservation-bearing compute spec cannot be faithfully preserved or charged by this control plane (no durable reservation carrier); refused before journaling/dispatch"
        ),
    }
}

/// Conservative durable CP-side migration fence for #1204 B4.1.
///
/// The control plane has no durable reservation column, so a reservation-bearing
/// VM can only be detected from durable evidence that still carries the raw
/// spec JSON (operation correlation/event details). Pending-resize is detected
/// conservatively from any non-terminal `UpdateVm`/`ResizeVm` operation for the
/// VM or any durable live-compute progress event that is not clearly terminal.
/// Both refuse with the stable migration-unsupported code before journaling,
/// dispatch, or destination staging.
pub(crate) async fn refuse_cp_vm_migration_compute_progress(
    pool: &StorePool,
    vm_id: &str,
) -> Result<(), ChvError> {
    let operations: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT operation_type, status, correlation_id FROM operations \
         WHERE resource_kind = 'vm' AND resource_id = ?",
    )
    .bind(vm_id)
    .fetch_all(pool)
    .await
    .map_err(|error| ChvError::Internal {
        reason: format!(
            "failed to read durable operations for vm {vm_id} migration fence: {error}"
        ),
    })?;

    for (operation_type, status, correlation_id) in &operations {
        if correlation_id.as_deref().is_some_and(|correlation| {
            cellhv_core_types::json_bytes_have_compute_reservation_fields(correlation.as_bytes())
        }) {
            return Err(ChvError::Precondition {
                code: COMPUTE_RESERVATION_MIGRATION_UNSUPPORTED.to_string(),
                reason: format!(
                    "vm {vm_id} has durable {operation_type} evidence carrying create-time compute reservation fields; cross-host migration is refused in B4.1"
                ),
            });
        }
        if operation_type == "UpdateVm" || operation_type == "ResizeVm" {
            // Unknown statuses fail closed as active.
            let terminal = OperationStatus::from_str(status)
                .map(OperationStatus::is_terminal)
                .unwrap_or(false);
            if !terminal {
                return Err(ChvError::Precondition {
                    code: COMPUTE_RESERVATION_MIGRATION_UNSUPPORTED.to_string(),
                    reason: format!(
                        "vm {vm_id} has a non-terminal {operation_type} operation in status {status}; pending-resize migration is refused in B4.1"
                    ),
                });
            }
        }
    }

    type MigrationEventRow = (Option<String>, String, Option<String>, Option<String>);
    let events: Vec<MigrationEventRow> = sqlx::query_as(
        "SELECT operation_id, event_type, details, message FROM events \
         WHERE (resource_kind = 'vm' AND resource_id = ?) \
            OR operation_id IN (SELECT operation_id FROM operations \
                                WHERE resource_kind = 'vm' AND resource_id = ?) \
         ORDER BY created_at, event_id",
    )
    .bind(vm_id)
    .bind(vm_id)
    .fetch_all(pool)
    .await
    .map_err(|error| ChvError::Internal {
        reason: format!("failed to read durable events for vm {vm_id} migration fence: {error}"),
    })?;

    let mut live_by_operation: std::collections::BTreeMap<
        String,
        Vec<(String, serde_json::Value)>,
    > = std::collections::BTreeMap::new();
    for (operation_id, event_type, details, message) in &events {
        for payload in [details.as_deref(), message.as_deref()]
            .into_iter()
            .flatten()
        {
            if cellhv_core_types::json_bytes_have_compute_reservation_fields(payload.as_bytes()) {
                return Err(ChvError::Precondition {
                    code: COMPUTE_RESERVATION_MIGRATION_UNSUPPORTED.to_string(),
                    reason: format!(
                        "vm {vm_id} has durable event {event_type} evidence carrying create-time compute reservation fields; cross-host migration is refused in B4.1"
                    ),
                });
            }
        }
        let normalized_type = event_type.to_ascii_lowercase();
        if normalized_type.contains("live_compute") || normalized_type.contains("live.compute") {
            let payload = details
                .as_deref()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
            let group = operation_id
                .clone()
                .unwrap_or_else(|| "<unscoped>".to_string());
            match payload {
                Some(payload) => live_by_operation
                    .entry(group)
                    .or_default()
                    .push((event_type.clone(), payload)),
                None => {
                    // Malformed/missing payload is always pending fail-closed.
                    live_by_operation.entry(group).or_default().push((
                        event_type.clone(),
                        serde_json::Value::String("<malformed>".to_string()),
                    ));
                }
            }
        }
    }
    for (operation_id, live_events) in live_by_operation {
        if cellhv_core_types::live_compute_event_sequence_keeps_pending(&live_events) {
            return Err(ChvError::Precondition {
                code: COMPUTE_RESERVATION_MIGRATION_UNSUPPORTED.to_string(),
                reason: format!(
                    "vm {vm_id} has unresolved durable live-compute progress for operation {operation_id}; cross-boundary migration is refused in B4.1"
                ),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cellhv_core_types::LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN;

    fn now() -> i64 {
        1_800_000_000_000
    }

    #[test]
    fn absent_report_is_unproven() {
        let cache = NodeComputeReservationSupportCache::new();
        assert!(!cache.is_supported("node-a", now()));
    }

    #[test]
    fn fresh_positive_report_proves_support_until_stale() {
        let cache = NodeComputeReservationSupportCache::new();
        let observed = now();
        cache.record_report("node-a", true, observed);
        assert!(cache.is_supported("node-a", observed));
        let boundary_ms = INVENTORY_STALE_AFTER_SECONDS * 1000;
        assert!(cache.is_supported("node-a", observed + boundary_ms));
        assert!(!cache.is_supported("node-a", observed + boundary_ms + 1));
        assert!(!cache.is_supported("node-b", observed));
    }

    #[test]
    fn fresh_false_report_replaces_prior_positive_support() {
        let cache = NodeComputeReservationSupportCache::new();
        let observed = now();
        cache.record_report("node-a", true, observed);
        assert!(cache.is_supported("node-a", observed));
        cache.record_report("node-a", false, observed + 1_000);
        assert!(!cache.is_supported("node-a", observed + 1_000));
        assert!(!cache.is_supported("node-a", observed));
    }

    #[test]
    fn fresh_positive_report_replaces_prior_false_support() {
        let cache = NodeComputeReservationSupportCache::new();
        let observed = now();
        cache.record_report("node-a", false, observed);
        cache.record_report("node-a", true, observed + 1_000);
        assert!(cache.is_supported("node-a", observed + 1_000));
    }

    #[test]
    fn restart_withdraws_prior_positive_support() {
        let cache = NodeComputeReservationSupportCache::new();
        let observed = now();
        cache.record_report("node-a", true, observed);
        cache.clear_for_test();
        assert!(!cache.is_supported("node-a", observed));
    }

    #[test]
    fn refusal_uses_unproven_code_when_fence_absent_and_carrier_code_when_proven() {
        let cache = Arc::new(NodeComputeReservationSupportCache::new());
        let observed = now();
        let absent = refuse_reservation_bearing_cp_spec(
            Some("node-a"),
            Some(&cache),
            observed,
            "test boundary",
        );
        assert!(matches!(
            absent,
            ControlPlaneServiceError::ClusterApi { status: 409, ref code, .. }
                if code == COMPUTE_RESERVATION_SUPPORT_UNPROVEN
        ));
        cache.record_report("node-a", true, observed);
        let proven = refuse_reservation_bearing_cp_spec(
            Some("node-a"),
            Some(&cache),
            observed,
            "test boundary",
        );
        assert!(matches!(
            proven,
            ControlPlaneServiceError::ClusterApi { status: 409, ref code, .. }
                if code == COMPUTE_RESERVATION_DURABLE_CARRIER_UNAVAILABLE
        ));
        let no_target =
            refuse_reservation_bearing_cp_spec(None, Some(&cache), observed, "test boundary");
        assert!(matches!(
            no_target,
            ControlPlaneServiceError::ClusterApi { ref code, .. }
                if code == COMPUTE_RESERVATION_SUPPORT_UNPROVEN
        ));
    }
    #[test]
    fn b4_2_live_compute_support_cache_replaces_and_fails_closed() {
        let cache = NodeLiveComputeUpdateSupportCache::new();
        assert!(!cache.is_supported("node-a", now()));
        cache.record_report("node-a", true, now());
        assert!(cache.is_supported("node-a", now()));
        let boundary_ms = INVENTORY_STALE_AFTER_SECONDS * 1000;
        assert!(cache.is_supported("node-a", now() + boundary_ms));
        assert!(!cache.is_supported("node-a", now() + boundary_ms + 1));
        assert!(!cache.is_supported("node-b", now()));
        cache.record_report("node-a", false, now() + 1_000);
        assert!(!cache.is_supported("node-a", now() + 1_000));
        cache.record_report("node-a", true, now() + 2_000);
        assert!(cache.is_supported("node-a", now() + 2_000));
        cache.clear_for_test();
        assert!(!cache.is_supported("node-a", now() + 2_000));
        // A fresh positive report replaces a prior false report.
        cache.record_report("node-a", false, now() + 3_000);
        cache.record_report("node-a", true, now() + 4_000);
        assert!(cache.is_supported("node-a", now() + 4_000));
    }

    #[test]
    fn b4_2_live_compute_fence_requires_gate_and_fresh_positive_report() {
        let cache = Arc::new(NodeLiveComputeUpdateSupportCache::new());
        let observed = now();
        let code_of = |result: Result<(), ControlPlaneServiceError>| match result {
            Err(ControlPlaneServiceError::ClusterApi { status, code, .. }) => {
                assert_eq!(status, 409);
                code
            }
            other => panic!("expected typed 409 refusal, got {other:?}"),
        };
        // Default-off gate refuses even a fresh positive report.
        cache.record_report("node-a", true, observed);
        assert_eq!(
            code_of(ensure_live_compute_update_support(
                Some("node-a"),
                Some(&cache),
                false,
                observed,
                "test",
            )),
            LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN
        );
        // Gate alone without cache/report refuses.
        assert_eq!(
            code_of(ensure_live_compute_update_support(
                Some("node-a"),
                None,
                true,
                observed,
                "test",
            )),
            LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN
        );
        assert_eq!(
            code_of(ensure_live_compute_update_support(
                None,
                Some(&cache),
                true,
                observed,
                "test",
            )),
            LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN
        );
        assert!(ensure_live_compute_update_support(
            Some("node-a"),
            Some(&cache),
            true,
            observed,
            "test",
        )
        .is_ok());
        // Stale proof refuses.
        assert_eq!(
            code_of(ensure_live_compute_update_support(
                Some("node-a"),
                Some(&cache),
                true,
                observed + INVENTORY_STALE_AFTER_SECONDS * 1000 + 1,
                "test",
            )),
            LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN
        );
        // Withdrawn proof refuses.
        cache.record_report("node-a", false, observed + 1_000);
        assert_eq!(
            code_of(ensure_live_compute_update_support(
                Some("node-a"),
                Some(&cache),
                true,
                observed + 1_000,
                "test",
            )),
            LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN
        );
        // Restart (empty cache) refuses.
        cache.record_report("node-a", true, observed + 2_000);
        cache.clear_for_test();
        assert_eq!(
            code_of(ensure_live_compute_update_support(
                Some("node-a"),
                Some(&cache),
                true,
                observed + 2_000,
                "test",
            )),
            LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN
        );
    }
}
