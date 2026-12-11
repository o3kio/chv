use chv_nwd_api::chv_nwd_api::NamespaceState;
use control_plane_node_api::control_plane_node_api as proto;
use std::collections::{HashMap, HashSet};

pub struct TelemetryReporter {
    node_id: String,
}

impl TelemetryReporter {
    pub fn new(node_id: impl Into<String>) -> Self {
        Self {
            node_id: node_id.into(),
        }
    }

    pub fn node_state_report(
        &self,
        state: &str,
        observed_generation: &str,
        health_status: &str,
        last_error: Option<String>,
    ) -> proto::NodeStateReport {
        proto::NodeStateReport {
            node_id: self.node_id.clone(),
            state: state.to_string(),
            observed_generation: observed_generation.to_string(),
            health_status: health_status.to_string(),
            last_error: last_error.unwrap_or_default(),
            reported_unix_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64,
        }
    }

    pub fn vm_state_report(
        &self,
        vm_id: &str,
        runtime_status: &str,
        observed_generation: &str,
        health_status: &str,
    ) -> proto::VmStateReport {
        proto::VmStateReport {
            node_id: self.node_id.clone(),
            vm_id: vm_id.to_string(),
            runtime_status: runtime_status.to_string(),
            observed_generation: observed_generation.to_string(),
            health_status: health_status.to_string(),
            last_error: "".to_string(),
            reported_unix_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64,
            cpu_percent: 0.0,
            memory_bytes_used: 0,
            memory_bytes_total: 0,
            disk_bytes_read: 0,
            disk_bytes_written: 0,
            net_bytes_rx: 0,
            net_bytes_tx: 0,
        }
    }

    pub fn volume_state_report(
        &self,
        volume_id: &str,
        runtime_status: &str,
        observed_generation: &str,
        health_status: &str,
    ) -> proto::VolumeStateReport {
        proto::VolumeStateReport {
            node_id: self.node_id.clone(),
            volume_id: volume_id.to_string(),
            runtime_status: runtime_status.to_string(),
            observed_generation: observed_generation.to_string(),
            health_status: health_status.to_string(),
            last_error: "".to_string(),
            reported_unix_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64,
        }
    }

    pub fn network_state_report(
        &self,
        network_id: &str,
        runtime_status: &str,
        observed_generation: &str,
        health_status: &str,
    ) -> proto::NetworkStateReport {
        proto::NetworkStateReport {
            node_id: self.node_id.clone(),
            network_id: network_id.to_string(),
            runtime_status: runtime_status.to_string(),
            observed_generation: observed_generation.to_string(),
            health_status: health_status.to_string(),
            last_error: "".to_string(),
            reported_unix_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64,
        }
    }

    pub fn event_report(
        &self,
        meta: proto::RequestMeta,
        severity: &str,
        event_type: &str,
        summary: &str,
    ) -> proto::PublishEventRequest {
        proto::PublishEventRequest {
            meta: Some(meta),
            node_id: self.node_id.clone(),
            severity: severity.to_string(),
            event_type: event_type.to_string(),
            summary: summary.to_string(),
            details_json: vec![],
        }
    }
}

/// Map nwd's authoritative namespace topology to network observed-state
/// reports.
///
/// nwd reports `runtime_status` as `ensured` once a topology is materialized
/// and `updating` while a reconciler is still converging it. The control
/// plane and overview query expect lowercase health values, so the mapping
/// emits `healthy`/`degraded` (not the legacy `Healthy`).
///
/// The observed generation comes from the network's desired-state fragment
/// when the control plane has delivered one (legacy mode); core-managed
/// deployments never receive that fragment, so an unseen network reports
/// generation `"0"` while still updating runtime/health. Duplicate network ids
/// are collapsed to a single report.
pub fn network_state_reports_from_topology(
    reporter: &TelemetryReporter,
    items: &[NamespaceState],
    fragment_generations: &HashMap<String, String>,
) -> Vec<proto::NetworkStateReport> {
    let mut seen = HashSet::new();
    let mut reports = Vec::with_capacity(items.len());
    for item in items {
        if !seen.insert(item.network_id.as_str()) {
            continue;
        }
        reports.push(network_state_report_from_topology_item(
            reporter,
            item,
            fragment_generations,
        ));
    }
    reports
}

fn network_state_report_from_topology_item(
    reporter: &TelemetryReporter,
    item: &NamespaceState,
    fragment_generations: &HashMap<String, String>,
) -> proto::NetworkStateReport {
    let ensured = item.runtime_status.eq_ignore_ascii_case("ensured");
    let (runtime_status, health_status) = if ensured {
        ("Ready", "healthy")
    } else {
        ("Pending", "degraded")
    };
    let observed_generation = fragment_generations
        .get(&item.network_id)
        .map(String::as_str)
        .unwrap_or("0");
    reporter.network_state_report(
        &item.network_id,
        runtime_status,
        observed_generation,
        health_status,
    )
}

/// Fragment-derived fallback used when nwd is unreachable or owns no topology.
///
/// Legacy deployments still receive network desired-state fragments, so those
/// networks are reported as materialized. Reports are sorted by network id for
/// deterministic dispatch.
pub fn network_state_reports_from_fragments(
    reporter: &TelemetryReporter,
    fragment_generations: &HashMap<String, String>,
) -> Vec<proto::NetworkStateReport> {
    let mut reports: Vec<_> = fragment_generations
        .iter()
        .map(|(network_id, generation)| {
            network_state_report_from_fragment(reporter, network_id, generation)
        })
        .collect();
    reports.sort_by(|a, b| a.network_id.cmp(&b.network_id));
    reports
}

fn network_state_report_from_fragment(
    reporter: &TelemetryReporter,
    network_id: &str,
    generation: &str,
) -> proto::NetworkStateReport {
    reporter.network_state_report(network_id, "Ready", generation, "healthy")
}

/// Build one tick's network reports from both sources.
///
/// nwd's topology is authoritative for the networks it owns, but a fragment
/// can still exist for a network nwd does not currently expose (for example a
/// legacy desired-state network being materialized, or a partial nwd view).
/// Reporting only topology would silently stop refreshing those legacy rows,
/// so topology wins per network and fragment-only ids are appended. The final
/// list is sorted by network id for deterministic dispatch.
pub fn network_state_reports_for_tick(
    reporter: &TelemetryReporter,
    topology: &[NamespaceState],
    fragment_generations: &HashMap<String, String>,
) -> Vec<proto::NetworkStateReport> {
    let mut covered = HashSet::new();
    let mut reports = Vec::with_capacity(topology.len() + fragment_generations.len());
    for item in topology {
        if !covered.insert(item.network_id.as_str()) {
            continue;
        }
        reports.push(network_state_report_from_topology_item(
            reporter,
            item,
            fragment_generations,
        ));
    }
    for (network_id, generation) in fragment_generations {
        if covered.contains(network_id.as_str()) {
            continue;
        }
        reports.push(network_state_report_from_fragment(
            reporter, network_id, generation,
        ));
    }
    reports.sort_by(|a, b| a.network_id.cmp(&b.network_id));
    reports
}

/// Build the volume-id → observed-generation map for one telemetry tick.
///
/// #876: telemetry used to iterate only `volume_handles`, so a raw disk
/// attached by `CreateVm` (present only in `vm_attachments`) never produced a
/// `VolumeStateReport` and its control-plane observed row stayed absent —
/// permanent drift. The union now also covers attachment-only volumes.
///
/// Generation precedence:
/// 1. the volume's own applied generation (`volume_generations`), written by
///    standalone create/attach;
/// 2. the generation frozen when the VM attachment was first observed
///    (`VmAttachmentState::volume_generations`), written by VM create and
///    reconciliation;
/// 3. the VM's current generation, the only value a pre-fix cache has for a
///    raw disk.
///
/// An unknown generation stays empty; the control plane records that as
/// generation 0, which remains visible as drift rather than being hidden.
pub fn volume_generations_for_tick(
    volume_handles: &HashMap<String, String>,
    volume_generations: &HashMap<String, String>,
    vm_attachments: &HashMap<String, crate::cache::VmAttachmentState>,
    vm_generations: &HashMap<String, String>,
) -> std::collections::BTreeMap<String, String> {
    let mut reports = std::collections::BTreeMap::new();
    for volume_id in volume_handles.keys() {
        reports.insert(
            volume_id.clone(),
            volume_generations
                .get(volume_id)
                .cloned()
                .unwrap_or_default(),
        );
    }
    for (vm_id, state) in vm_attachments {
        for volume_id in &state.volume_ids {
            let generation = volume_generations
                .get(volume_id)
                .cloned()
                .or_else(|| state.volume_generations.get(volume_id).cloned())
                .or_else(|| vm_generations.get(vm_id).cloned())
                .unwrap_or_default();
            match reports.entry(volume_id.clone()) {
                std::collections::btree_map::Entry::Occupied(mut existing) => {
                    // A handle with no recorded generation can still be
                    // backfilled from the VM that owns it (old cache).
                    if existing.get().is_empty() {
                        existing.insert(generation);
                    }
                }
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(generation);
                }
            }
        }
    }
    reports
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_tick_includes_attachment_only_volumes() {
        use crate::cache::VmAttachmentState;

        let volume_handles = HashMap::from([("vol-handle".to_string(), "h".to_string())]);
        let volume_generations = HashMap::from([
            ("vol-handle".to_string(), "5".to_string()),
            ("vol-attached".to_string(), "7".to_string()),
        ]);
        let vm_attachments = HashMap::from([(
            "vm-1".to_string(),
            VmAttachmentState {
                volume_ids: vec![
                    "vol-attached".to_string(),
                    "vol-fallback".to_string(),
                    "vol-created".to_string(),
                ],
                volume_generations: HashMap::from([("vol-created".to_string(), "11".to_string())]),
                nics: Vec::new(),
            },
        )]);
        let vm_generations = HashMap::from([("vm-1".to_string(), "9".to_string())]);

        let reports = volume_generations_for_tick(
            &volume_handles,
            &volume_generations,
            &vm_attachments,
            &vm_generations,
        );

        assert_eq!(reports.get("vol-handle"), Some(&"5".to_string()));
        // A volume known by its own attach generation wins.
        assert_eq!(reports.get("vol-attached"), Some(&"7".to_string()));
        // An attachment-only volume with no recorded generation falls back
        // to the VM intent that attached it (#876).
        assert_eq!(reports.get("vol-fallback"), Some(&"9".to_string()));
        // The per-attachment create generation is authoritative for a raw
        // disk and does not drift when the VM's power-op generation moves.
        assert_eq!(reports.get("vol-created"), Some(&"11".to_string()));
    }

    #[test]
    fn volume_tick_empty_cache_reports_nothing() {
        let reports = volume_generations_for_tick(
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
        );
        assert!(reports.is_empty());
    }

    #[test]
    fn telemetry_report_has_node_id() {
        let rep = TelemetryReporter::new("node-1");
        let report = rep.node_state_report("TenantReady", "10", "Healthy", None);
        assert_eq!(report.node_id, "node-1");
        assert_eq!(report.state, "TenantReady");
    }

    #[test]
    fn volume_report_has_volume_id() {
        let rep = TelemetryReporter::new("node-1");
        let report = rep.volume_state_report("vol-1", "Attached", "5", "Healthy");
        assert_eq!(report.node_id, "node-1");
        assert_eq!(report.volume_id, "vol-1");
        assert_eq!(report.runtime_status, "Attached");
    }

    #[test]
    fn network_report_has_network_id() {
        let rep = TelemetryReporter::new("node-1");
        let report = rep.network_state_report("net-1", "Ready", "3", "Healthy");
        assert_eq!(report.node_id, "node-1");
        assert_eq!(report.network_id, "net-1");
        assert_eq!(report.runtime_status, "Ready");
    }

    #[test]
    fn event_report_has_event_type() {
        let rep = TelemetryReporter::new("node-1");
        let meta = proto::RequestMeta {
            operation_id: "op-1".to_string(),
            requested_by: "agent".to_string(),
            target_node_id: "node-1".to_string(),
            desired_state_version: "v1".to_string(),
            request_unix_ms: 0,
        };
        let event = rep.event_report(meta, "warning", "NodeStateTransition", "test");
        assert_eq!(event.node_id, "node-1");
        assert_eq!(event.event_type, "NodeStateTransition");
        assert_eq!(event.severity, "warning");
        assert_eq!(event.summary, "test");
    }

    #[test]
    fn event_report_has_severity() {
        let rep = TelemetryReporter::new("node-1");
        let meta = proto::RequestMeta {
            operation_id: "op-2".to_string(),
            requested_by: "agent".to_string(),
            target_node_id: "node-1".to_string(),
            desired_state_version: "v2".to_string(),
            request_unix_ms: 0,
        };
        let event = rep.event_report(meta, "critical", "HealthAlert", "disk full");
        assert_eq!(event.severity, "critical");
        assert_eq!(event.summary, "disk full");
    }

    fn namespace_state(network_id: &str, runtime_status: &str) -> NamespaceState {
        NamespaceState {
            network_id: network_id.to_string(),
            namespace_name: format!("ns-{network_id}"),
            bridge_name: format!("br-{network_id}"),
            runtime_status: runtime_status.to_string(),
        }
    }

    #[test]
    fn topology_ensured_maps_to_ready_and_healthy() {
        let rep = TelemetryReporter::new("node-1");
        let items = vec![namespace_state("net-1", "ensured")];
        let reports = network_state_reports_from_topology(&rep, &items, &HashMap::new());
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].network_id, "net-1");
        assert_eq!(reports[0].runtime_status, "Ready");
        assert_eq!(reports[0].health_status, "healthy");
    }

    #[test]
    fn topology_ensured_is_case_insensitive() {
        let rep = TelemetryReporter::new("node-1");
        let items = vec![namespace_state("net-1", "ENSURED")];
        let reports = network_state_reports_from_topology(&rep, &items, &HashMap::new());
        assert_eq!(reports[0].runtime_status, "Ready");
        assert_eq!(reports[0].health_status, "healthy");
    }

    #[test]
    fn topology_updating_maps_to_pending_and_degraded() {
        let rep = TelemetryReporter::new("node-1");
        let items = vec![namespace_state("net-1", "updating")];
        let reports = network_state_reports_from_topology(&rep, &items, &HashMap::new());
        assert_eq!(reports[0].runtime_status, "Pending");
        assert_eq!(reports[0].health_status, "degraded");
    }

    #[test]
    fn topology_unknown_status_maps_to_pending_and_degraded() {
        let rep = TelemetryReporter::new("node-1");
        let items = vec![namespace_state("net-1", "unknown")];
        let reports = network_state_reports_from_topology(&rep, &items, &HashMap::new());
        assert_eq!(reports[0].runtime_status, "Pending");
        assert_eq!(reports[0].health_status, "degraded");
    }

    #[test]
    fn topology_carries_fragment_generation() {
        let rep = TelemetryReporter::new("node-1");
        let items = vec![
            namespace_state("net-known", "ensured"),
            namespace_state("net-unseen", "ensured"),
        ];
        let fragments = HashMap::from([("net-known".to_string(), "7".to_string())]);
        let reports = network_state_reports_from_topology(&rep, &items, &fragments);
        let known = reports
            .iter()
            .find(|r| r.network_id == "net-known")
            .expect("known network reported");
        let unseen = reports
            .iter()
            .find(|r| r.network_id == "net-unseen")
            .expect("unseen network reported");
        assert_eq!(known.observed_generation, "7");
        assert_eq!(unseen.observed_generation, "0");
    }

    #[test]
    fn topology_deduplicates_by_network_id() {
        let rep = TelemetryReporter::new("node-1");
        let items = vec![
            namespace_state("net-1", "ensured"),
            namespace_state("net-1", "updating"),
            namespace_state("net-2", "ensured"),
        ];
        let reports = network_state_reports_from_topology(&rep, &items, &HashMap::new());
        assert_eq!(reports.len(), 2);
        assert_eq!(
            reports
                .iter()
                .find(|r| r.network_id == "net-1")
                .expect("net-1 reported")
                .runtime_status,
            "Ready"
        );
    }

    #[test]
    fn tick_unions_topology_with_uncovered_fragments() {
        let rep = TelemetryReporter::new("node-1");
        let topology = vec![namespace_state("net-a", "ensured")];
        let fragments = HashMap::from([
            ("net-a".to_string(), "7".to_string()),
            ("net-b".to_string(), "4".to_string()),
        ]);
        let reports = network_state_reports_for_tick(&rep, &topology, &fragments);
        assert_eq!(reports.len(), 2);
        // Deterministic ordering by network id.
        assert_eq!(reports[0].network_id, "net-a");
        assert_eq!(reports[0].runtime_status, "Ready");
        assert_eq!(reports[0].health_status, "healthy");
        assert_eq!(reports[0].observed_generation, "7");
        assert_eq!(reports[1].network_id, "net-b");
        assert_eq!(reports[1].runtime_status, "Ready");
        assert_eq!(reports[1].health_status, "healthy");
        assert_eq!(reports[1].observed_generation, "4");
        // The topology-covered id is not emitted twice.
        assert_eq!(
            reports.iter().filter(|r| r.network_id == "net-a").count(),
            1
        );
    }

    #[test]
    fn tick_deduplicates_topology_entries() {
        let rep = TelemetryReporter::new("node-1");
        let topology = vec![
            namespace_state("net-a", "ensured"),
            namespace_state("net-a", "updating"),
            namespace_state("net-b", "updating"),
        ];
        let reports = network_state_reports_for_tick(&rep, &topology, &HashMap::new());
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0].network_id, "net-a");
        assert_eq!(reports[0].runtime_status, "Ready");
        assert_eq!(reports[1].network_id, "net-b");
        assert_eq!(reports[1].runtime_status, "Pending");
    }

    #[test]
    fn tick_topology_updating_overrides_same_id_fragment() {
        let rep = TelemetryReporter::new("node-1");
        let topology = vec![namespace_state("net-a", "updating")];
        let fragments = HashMap::from([("net-a".to_string(), "7".to_string())]);
        let reports = network_state_reports_for_tick(&rep, &topology, &fragments);
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].network_id, "net-a");
        assert_eq!(reports[0].runtime_status, "Pending");
        assert_eq!(reports[0].health_status, "degraded");
        assert_eq!(reports[0].observed_generation, "7");
    }

    #[test]
    fn fragment_fallback_reports_ready_and_healthy() {
        let rep = TelemetryReporter::new("node-1");
        let fragments = HashMap::from([
            ("net-b".to_string(), "2".to_string()),
            ("net-a".to_string(), "1".to_string()),
        ]);
        let reports = network_state_reports_from_fragments(&rep, &fragments);
        assert_eq!(reports.len(), 2);
        // Deterministically ordered by network id.
        assert_eq!(reports[0].network_id, "net-a");
        assert_eq!(reports[0].runtime_status, "Ready");
        assert_eq!(reports[0].health_status, "healthy");
        assert_eq!(reports[0].observed_generation, "1");
        assert_eq!(reports[1].network_id, "net-b");
    }
}
