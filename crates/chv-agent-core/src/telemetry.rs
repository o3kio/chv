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
            observed_power_state: String::new(),
            memory_actual_bytes: None,
        }
    }

    pub fn volume_state_report(
        &self,
        volume_id: &str,
        runtime_status: &str,
        observed_generation: &str,
        health_status: &str,
        attached_vm_id: Option<&str>,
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
            attached_vm_id: attached_vm_id.unwrap_or_default().to_string(),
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

/// One volume's state for a telemetry tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeTickState {
    pub observed_generation: String,
    pub runtime_status: &'static str,
    /// VM this volume is attached to, when known. The telemetry contract
    /// carries one scalar, so a volume attached to multiple VMs reports the
    /// lexicographically smallest VM id deterministically.
    pub attached_vm_id: Option<String>,
}

/// Build the volume reports for one telemetry tick from legacy map inputs.
///
/// #876: telemetry used to iterate only `volume_handles`, so a raw disk
/// attached by `CreateVm` (present only in `vm_attachments`) never produced a
/// `VolumeStateReport` and its control-plane observed row stayed absent —
/// permanent drift. Available inventory now comes only from node-bound
/// observed evidence or a local handle; `volume_generations` is a paired
/// desired-state map and never proves a volume was created/observed by itself.
///
/// Generation precedence for a reported volume: node-bound observed evidence,
/// then the paired `volume_generations` fallback for handles/attachments, then
/// the generation frozen when the VM attachment was observed
/// (`VmAttachmentState::volume_generations`).
///
/// There is deliberately no fallback to the VM's current generation. A power
/// op advances the VM without moving the disk's desired row, and a pre-fix
/// cache would then report a too-high volume generation; the monotonic CP
/// upsert would make that false convergence permanent. An unknown generation
/// stays empty, the CP records generation 0, and the drift remains visible
/// until a re-attach/reconcile records the real generation.
pub fn volume_states_for_tick(
    volume_handles: &HashMap<String, String>,
    volume_generations: &HashMap<String, String>,
    vm_attachments: &HashMap<String, crate::cache::VmAttachmentState>,
) -> std::collections::BTreeMap<String, VolumeTickState> {
    volume_states_for_tick_inner(
        volume_handles,
        volume_generations,
        &HashMap::new(),
        vm_attachments,
    )
}

/// Build volume reports from the full cache, including the node-bound
/// `observed_volume_generations` evidence for standalone fragment-less
/// volumes (#1203). Foreign-node observations are ignored by
/// [`crate::cache::NodeCache::observed_volume_generation`].
///
/// Available inventory requires observed evidence or a local handle; a
/// desired-only volume fragment/generation pair is never synthesized into an
/// Available report. Generation precedence: the node's observed volume
/// generation, then the paired `volume_generations` entry (for handles and
/// attachments only), then the VM attachment frozen generation. An unknown
/// generation stays empty (visible drift); it never falls back to the VM's
/// current generation.
pub fn volume_states_for_tick_from_cache(
    cache: &crate::cache::NodeCache,
) -> std::collections::BTreeMap<String, VolumeTickState> {
    let observed: HashMap<String, String> = cache
        .observed_volume_generations
        .keys()
        .filter_map(|volume_id| {
            cache
                .observed_volume_generation(volume_id)
                .map(|generation| (volume_id.clone(), generation.to_string()))
        })
        .collect();
    volume_states_for_tick_inner(
        &cache.volume_handles,
        &cache.volume_generations,
        &observed,
        &cache.vm_attachments,
    )
}

fn volume_states_for_tick_inner(
    volume_handles: &HashMap<String, String>,
    volume_generations: &HashMap<String, String>,
    observed_generations: &HashMap<String, String>,
    vm_attachments: &HashMap<String, crate::cache::VmAttachmentState>,
) -> std::collections::BTreeMap<String, VolumeTickState> {
    let effective_generation = |volume_id: &str| -> Option<&String> {
        observed_generations
            .get(volume_id)
            .or_else(|| volume_generations.get(volume_id))
    };
    let mut reports = std::collections::BTreeMap::new();

    // Created/standalone volumes are proven by node-bound observed evidence
    // (for example a Core CreateVolume/Resize projection or a legacy create).
    // A paired `volume_generations` entry alone is desired state and must not
    // synthesize an Available report.
    for (volume_id, generation) in observed_generations {
        reports.insert(
            volume_id.clone(),
            VolumeTickState {
                observed_generation: generation.clone(),
                runtime_status: "Available",
                attached_vm_id: None,
            },
        );
    }
    // A handle without a recorded generation still names a volume this node
    // knows about; report it so the missing/old generation is visible drift.
    for volume_id in volume_handles.keys() {
        reports
            .entry(volume_id.clone())
            .or_insert_with(|| VolumeTickState {
                observed_generation: effective_generation(volume_id).cloned().unwrap_or_default(),
                runtime_status: "Available",
                attached_vm_id: None,
            });
    }
    // An attachment is the only local proof a volume is actually attached.
    // The report has one scalar attachment identity, so visit VM ids in
    // sorted order and keep the first attachment for each volume. This makes
    // multi-VM (shareable) attachments deterministic: the lexicographically
    // smallest VM id is reported. A future fan-out contract would need a
    // repeated field; until then consumers must treat this as one identity.
    let mut attachments: Vec<_> = vm_attachments.iter().collect();
    attachments.sort_by_key(|(vm_id, _)| *vm_id);
    for (vm_id, state) in attachments {
        for volume_id in &state.volume_ids {
            if reports
                .get(volume_id)
                .is_some_and(|report| report.runtime_status == "Attached")
            {
                continue;
            }
            let generation = effective_generation(volume_id)
                .cloned()
                .or_else(|| state.volume_generations.get(volume_id).cloned())
                .unwrap_or_default();
            reports.insert(
                volume_id.clone(),
                VolumeTickState {
                    observed_generation: generation,
                    runtime_status: "Attached",
                    attached_vm_id: Some(vm_id.clone()),
                },
            );
        }
    }
    reports
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(generation: &str) -> VolumeTickState {
        VolumeTickState {
            observed_generation: generation.to_string(),
            runtime_status: "Available",
            attached_vm_id: None,
        }
    }

    #[test]
    fn volume_tick_unions_handles_attachments_and_created_volumes() {
        use crate::cache::VmAttachmentState;

        let volume_handles = HashMap::from([("vol-handle".to_string(), "h".to_string())]);
        let volume_generations = HashMap::from([
            ("vol-handle".to_string(), "5".to_string()),
            ("vol-attached".to_string(), "7".to_string()),
            ("vol-created".to_string(), "11".to_string()),
        ]);
        let vm_attachments = HashMap::from([(
            "vm-1".to_string(),
            VmAttachmentState {
                volume_ids: vec!["vol-attached".to_string(), "vol-frozen".to_string()],
                volume_generations: HashMap::from([("vol-frozen".to_string(), "13".to_string())]),
                nics: Vec::new(),
            },
        )]);

        let reports = volume_states_for_tick(&volume_handles, &volume_generations, &vm_attachments);

        assert_eq!(
            reports.get("vol-handle"),
            Some(&state("5")),
            "a handle-only volume is reportable"
        );
        assert_eq!(
            reports.get("vol-attached"),
            Some(&VolumeTickState {
                observed_generation: "7".to_string(),
                runtime_status: "Attached",
                attached_vm_id: Some("vm-1".to_string()),
            })
        );
        assert_eq!(
            reports.get("vol-created"),
            None,
            "a paired desired-only generation is not inventory and must not report Available"
        );
        assert_eq!(
            reports.get("vol-frozen"),
            Some(&VolumeTickState {
                observed_generation: "13".to_string(),
                runtime_status: "Attached",
                attached_vm_id: Some("vm-1".to_string()),
            }),
            "the frozen attach generation wins over any VM generation"
        );
    }

    #[test]
    fn volume_tick_multi_vm_attachment_has_deterministic_identity() {
        use crate::cache::VmAttachmentState;

        // A shareable volume attached to two VMs can only carry one scalar
        // identity in VolumeStateReport. The lexicographically smallest VM
        // id wins regardless of HashMap iteration order.
        let vm_attachments = HashMap::from([
            (
                "vm-b".to_string(),
                VmAttachmentState {
                    volume_ids: vec!["vol-shared".to_string()],
                    volume_generations: HashMap::from([(
                        "vol-shared".to_string(),
                        "22".to_string(),
                    )]),
                    nics: Vec::new(),
                },
            ),
            (
                "vm-a".to_string(),
                VmAttachmentState {
                    volume_ids: vec!["vol-shared".to_string()],
                    volume_generations: HashMap::from([(
                        "vol-shared".to_string(),
                        "11".to_string(),
                    )]),
                    nics: Vec::new(),
                },
            ),
        ]);

        let reports = volume_states_for_tick(&HashMap::new(), &HashMap::new(), &vm_attachments);

        assert_eq!(
            reports.get("vol-shared"),
            Some(&VolumeTickState {
                observed_generation: "11".to_string(),
                runtime_status: "Attached",
                attached_vm_id: Some("vm-a".to_string()),
            })
        );
    }

    #[test]
    fn volume_tick_pre_fix_attachment_does_not_invent_the_vm_generation() {
        use crate::cache::VmAttachmentState;

        // A pre-fix cache: the attachment has no frozen per-disk generation,
        // and the VM has since moved to generation 100 (a power op). The
        // volume must report no generation — visible drift — rather than the
        // VM's current generation, which the monotonic CP upsert would make
        // permanently wrong.
        let vm_attachments = HashMap::from([(
            "vm-1".to_string(),
            VmAttachmentState {
                volume_ids: vec!["vol-legacy".to_string()],
                volume_generations: HashMap::new(),
                nics: Vec::new(),
            },
        )]);

        let reports = volume_states_for_tick(&HashMap::new(), &HashMap::new(), &vm_attachments);

        assert_eq!(
            reports.get("vol-legacy"),
            Some(&VolumeTickState {
                observed_generation: String::new(),
                runtime_status: "Attached",
                attached_vm_id: Some("vm-1".to_string()),
            }),
            "an unknown attach generation must stay empty, never the VM's generation"
        );
    }

    #[test]
    fn detached_volume_is_available_not_attached() {
        let mut cache = crate::cache::NodeCache::new("node-1");
        cache.observe_generation("volume", "vol-1", "9");
        cache.observe_vm_attachment_with_generation("vm-1", &["vol-1".to_string()], &[], "7");
        let attached = volume_states_for_tick_from_cache(&cache);
        assert_eq!(
            attached.get("vol-1").map(|state| state.runtime_status),
            Some("Attached")
        );

        cache.observe_vm_detachment("vm-1", &["vol-1".to_string()], &[]);
        let detached = volume_states_for_tick_from_cache(&cache);
        assert_eq!(
            detached.get("vol-1"),
            Some(&state("9")),
            "after detach the volume is still known but no longer Attached"
        );
        assert!(
            cache.vm_attachment_state("vm-1").is_none(),
            "the attachment record must not keep a detached disk's generation"
        );

        cache.forget_volume("vol-1");
        let deleted = volume_states_for_tick_from_cache(&cache);
        assert!(
            !deleted.contains_key("vol-1"),
            "a deleted volume must stop being reported"
        );
    }

    #[test]
    fn volume_tick_from_cache_requires_observed_evidence_not_desired_pair() {
        let fragment = |volume_id: &str, generation: &str| crate::cache::DesiredStateFragment {
            id: volume_id.to_string(),
            kind: "volume".to_string(),
            generation: generation.to_string(),
            spec_json: b"{}".to_vec(),
            policy_json: Vec::new(),
            updated_at: String::new(),
            updated_by: String::new(),
        };
        let mut cache = crate::cache::NodeCache::new("node-1");
        cache.store_fragment("volume", "vol-desired", fragment("vol-desired", "7"));
        let desired_only = volume_states_for_tick_from_cache(&cache);
        assert!(
            !desired_only.contains_key("vol-desired"),
            "a desired-only fragment pair must not be reported Available"
        );

        cache.store_fragment("volume", "vol-split", fragment("vol-split", "9"));
        cache.record_observed_volume_generation("vol-split", "5");
        let split = volume_states_for_tick_from_cache(&cache);
        assert_eq!(
            split.get("vol-split"),
            Some(&state("5")),
            "observed evidence wins over a newer paired desired generation"
        );
    }

    #[test]
    fn volume_tick_empty_cache_reports_nothing() {
        let reports = volume_states_for_tick(&HashMap::new(), &HashMap::new(), &HashMap::new());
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
        let report = rep.volume_state_report("vol-1", "Attached", "5", "Healthy", Some("vm-1"));
        assert_eq!(report.node_id, "node-1");
        assert_eq!(report.volume_id, "vol-1");
        assert_eq!(report.runtime_status, "Attached");
        assert_eq!(report.attached_vm_id, "vm-1");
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
