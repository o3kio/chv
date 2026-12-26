use metrics_exporter_prometheus::{Matcher, PrometheusBuilder, PrometheusHandle};
use std::sync::OnceLock;
use tracing::Span;

pub mod grpc_metrics;
pub use grpc_metrics::{GrpcMetricsLayer, GrpcMetricsService};

#[cfg(feature = "http-metrics")]
pub mod metrics_server;
#[cfg(feature = "http-metrics")]
pub use metrics_server::{metrics_router, DaemonMetricsInfo};

/// ADR-009 mandated metric names.
pub const CHV_VMS_TOTAL: &str = "chv_vms_total";
pub const CHV_NODES_READY: &str = "chv_nodes_ready";
pub const CHV_OPERATION_DURATION_SECONDS: &str = "chv_operation_duration_seconds";

// ---------------------------------------------------------------------------
// gRPC server-side RED metric names (S3-2 / C-13)
// ---------------------------------------------------------------------------
pub const CHV_GRPC_SERVER_REQUESTS_TOTAL: &str = "chv_grpc_server_requests_total";
pub const CHV_GRPC_SERVER_DURATION_SECONDS: &str = "chv_grpc_server_duration_seconds";

// ---------------------------------------------------------------------------
// VM lifecycle RED metric names (S3-1 / C-11)
//
// Emitted by the agent's Cloud Hypervisor adapter for every VM lifecycle
// operation (create, start, stop, delete, pause, resume).
//
// Labels:
//   * `op`     — one of: `create`, `start`, `stop`, `delete`, `pause`, `resume`
//   * `result` — one of: `ok`, `err` (on the counter only; the histogram is
//                always recorded so dashboards can show error latency too)
// ---------------------------------------------------------------------------
pub const CHV_VM_OPS_TOTAL: &str = "chv_vm_ops_total";
pub const CHV_VM_OP_DURATION_SECONDS: &str = "chv_vm_op_duration_seconds";

// ---------------------------------------------------------------------------
// ADR-022 VM boot observability (contract §21)
//
// Labels are deliberately bounded and never include VM ID, image ID, artifact
// digest, host path, or kernel release.
//   * `chv_vm_boot_operations_total{boot_mode, result}`
//   * `chv_vm_boot_stage_duration_seconds{boot_mode, stage}`
// ---------------------------------------------------------------------------
pub const CHV_VM_BOOT_OPERATIONS_TOTAL: &str = "chv_vm_boot_operations_total";
pub const CHV_VM_BOOT_STAGE_DURATION_SECONDS: &str = "chv_vm_boot_stage_duration_seconds";

/// Bounded boot-mode label values (contract §3/§21).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmBootModeLabel {
    Firmware,
    DirectKernel,
}

impl VmBootModeLabel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Firmware => "firmware",
            Self::DirectKernel => "direct_kernel",
        }
    }
}

/// Bounded lifecycle timing stages (ADR-022 §13). Stages that cannot be
/// observed in the current runtime are declared but never emitted with
/// invented values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmBootStage {
    /// Create acceptance to VMM-created (`vm.create` accepted).
    CreateToVmmCreated,
    /// Start request to first serial-console output.
    StartToFirstConsoleOutput,
    /// Boot request (`vm.boot`/`vm.reboot`) to observed Linux kernel banner.
    BootStartToKernelBanner,
    /// Kernel banner to the configured userspace-ready marker.
    KernelBannerToUserspaceReady,
}

impl VmBootStage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CreateToVmmCreated => "create_to_vmm_created",
            Self::StartToFirstConsoleOutput => "start_to_first_console_output",
            Self::BootStartToKernelBanner => "boot_start_to_kernel_banner",
            Self::KernelBannerToUserspaceReady => "kernel_banner_to_userspace_ready",
        }
    }
}

/// Record one completed boot-mode operation with bounded labels.
pub fn record_vm_boot_operation(boot_mode: VmBootModeLabel, succeeded: bool) {
    metrics::counter!(
        CHV_VM_BOOT_OPERATIONS_TOTAL,
        "boot_mode" => boot_mode.as_str(),
        "result" => if succeeded { "ok" } else { "err" }
    )
    .increment(1);
}

/// Record one separated lifecycle stage duration with bounded labels.
pub fn record_vm_boot_stage(
    boot_mode: VmBootModeLabel,
    stage: VmBootStage,
    duration: std::time::Duration,
) {
    metrics::histogram!(
        CHV_VM_BOOT_STAGE_DURATION_SECONDS,
        "boot_mode" => boot_mode.as_str(),
        "stage" => stage.as_str()
    )
    .record(duration.as_secs_f64());
}

const VM_BOOT_STAGE_DURATION_BUCKETS: &[f64] = &[
    0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 20.0, 30.0, 45.0, 60.0, 120.0, 300.0,
];

/// Buckets for the VM lifecycle duration histogram.
///
/// The Prometheus alert and recording rules read
/// `chv_vm_op_duration_seconds_bucket`; without explicit buckets the exporter
/// renders histograms as summaries and those rules stay empty.
const VM_OP_DURATION_BUCKETS: &[f64] = &[
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 20.0, 30.0, 45.0, 60.0, 120.0,
    300.0,
];

/// Buckets for the server-side gRPC duration histogram.
///
/// `monitoring/rules/recording.yml` reads
/// `chv_grpc_server_duration_seconds_bucket`; like the VM-op histogram, this
/// must be exported as a real histogram, not a summary.
const GRPC_SERVER_DURATION_BUCKETS: &[f64] = &[
    0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0,
];

/// The BFF's HTTP request-duration histogram, registered by
/// `chv-webui-bff::metrics_middleware` in the control-plane process.
/// `monitoring/rules/recording.yml` reads its `_bucket` series.
/// The BFF records this histogram (`crates/chv-webui-bff/src/metrics_middleware.rs`);
/// the bucket override below must match the same series the recording rules
/// read. Exported so the producer and the matcher cannot drift (#702 review).
pub const HTTP_REQUEST_DURATION_SECONDS: &str = "http_request_duration_seconds";
const HTTP_REQUEST_DURATION_BUCKETS: &[f64] = &[
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0,
];

/// Configure one histogram's buckets without giving up the builder on the
/// error path. `set_buckets_for_metric` consumes the builder and rejects only
/// an empty bucket list, so check that first: a later empty list must not
/// discard the overrides already applied by earlier calls (#702 review).
fn with_buckets(builder: PrometheusBuilder, metric: &str, buckets: &[f64]) -> PrometheusBuilder {
    if buckets.is_empty() {
        tracing::error!(
            metric,
            "empty duration buckets; exporting the histogram as a summary"
        );
        return builder;
    }
    match builder.set_buckets_for_metric(Matcher::Full(metric.to_string()), buckets) {
        Ok(builder) => builder,
        Err(error) => {
            tracing::error!(
                metric,
                %error,
                "invalid duration buckets; exporting the histogram as a summary"
            );
            PrometheusBuilder::new()
        }
    }
}

// ---------------------------------------------------------------------------
// Multi-node metric names (Phase 10)
// ---------------------------------------------------------------------------

// Migration metrics
pub const CHV_MIGRATION_PHASE: &str = "chv_migration_phase";
pub const CHV_MIGRATION_BYTES_TRANSFERRED: &str = "chv_migration_bytes_transferred";
pub const CHV_MIGRATION_DURATION_SECONDS: &str = "chv_migration_duration_seconds";
pub const CHV_MIGRATION_DIRTY_BLOCKS: &str = "chv_migration_dirty_blocks";
/// Counter of non-terminal rows reconciled by restart recovery.
/// Label: `recovered_phase` (`RolledBack` or `Failed`).
pub const CHV_MIGRATION_RESTART_RECONCILED_TOTAL: &str = "chv_migration_restart_reconciled_total";
/// Counter of dropped progress reports for already-terminal migrations.
/// Labels: `stored_phase`, `reported_phase`.
pub const CHV_MIGRATION_PROGRESS_DROPPED_TOTAL: &str = "chv_migration_progress_dropped_total";

// Overlay metrics
pub const CHV_VXLAN_FDB_ENTRIES: &str = "chv_vxlan_fdb_entries";

// ---------------------------------------------------------------------------
// nwd fabric datapath observability (ADR-021)
// ---------------------------------------------------------------------------
// Counters incremented by the chv-nwd handlers wherever a fabric overlay is
// applied or removed (ensure path, UpdateOverlay path, teardown paths).
// Labels:
//   * `result` — one of: `success`, `failure`
// ---------------------------------------------------------------------------
pub const NWD_FABRIC_APPLY_TOTAL: &str = "nwd_fabric_apply_total";
pub const NWD_FABRIC_REMOVE_TOTAL: &str = "nwd_fabric_remove_total";

// eBPF metrics
pub const CHV_EBPF_PACKETS_TOTAL: &str = "chv_ebpf_packets_total";
pub const CHV_EBPF_BYTES_TOTAL: &str = "chv_ebpf_bytes_total";

// ---------------------------------------------------------------------------
// Control plane convergence metrics (M2 gap analysis)
// ---------------------------------------------------------------------------
pub const CHV_CP_DRIFT_COUNT: &str = "chv_cp_drift_count";
pub const CHV_CP_PENDING_OPERATIONS: &str = "chv_cp_pending_operations";
pub const CHV_CP_CONVERGENCE_AVG_MS: &str = "chv_cp_convergence_avg_ms";
pub const CHV_CP_CONSECUTIVE_DRIFT_TICKS: &str = "chv_cp_consecutive_drift_ticks";
pub const CHV_CP_RECONCILE_TICKS_TOTAL: &str = "chv_cp_reconcile_ticks_total";
pub const CHV_CP_OPERATIONS_DISPATCHED_TOTAL: &str = "chv_cp_operations_dispatched_total";

// ---------------------------------------------------------------------------
// cluster-1.0 canonical metric dictionary (E06, D-CL12)
// ---------------------------------------------------------------------------
//
// These names and label sets come verbatim from the cluster-1.0 contracts:
// `chv-cluster-api-v1` §9, `chv-network-model-v1` §9,
// `chv-cluster-storage-profile-v1` §9, `chv-live-migration-v1` §9,
// `chv-cluster-compatibility-matrix-v1` §9, `chv-backup-restore-v1` §9, and
// `chv-ha-policy-v1` §9. The D-CL12 five are normative: a differently spelled
// name or label set is a defect.
//
// The table in [`cluster_metrics::CLUSTER_METRICS`] is the machine-readable
// copy (kind, labels, histogram buckets) and is golden-tested. Feature epics
// emit these series; declaring a name here does not create a series.
//
// NOTE: `CHV_MIGRATION_DURATION_SECONDS` above is the legacy pre-copy emitter
// (`vm_id`, `outcome`). It is deliberately **not** part of this dictionary:
// D-CL12 fixes the cluster migration metric set, and the legacy pre-copy series
// keeps its own labels until the pre-copy path is retired. Do not add it to a
// cluster contract rule or mix the two spellings within one series.

// Cluster/node/placement (chv-cluster-api-v1 §9)
pub const CHV_CLUSTER_NODES: &str = "chv_cluster_nodes";
pub const CHV_CLUSTER_SCHEDULABLE_NODES: &str = "chv_cluster_schedulable_nodes";
pub const CHV_CLUSTER_NODE_LAST_SEEN_AGE_SECONDS: &str = "chv_cluster_node_last_seen_age_seconds";
/// E06 presence gauge: `1` while the node row exists, `0` after it is removed.
/// The recorder cannot delete a series, so a departed node is tombstoned rather
/// than left at its final (possibly fresh-looking) age.
pub const CHV_CLUSTER_NODE_PRESENT: &str = "chv_cluster_node_present";
pub const CHV_CLUSTER_PLACEMENT_DECISIONS_TOTAL: &str = "chv_cluster_placement_decisions_total";
pub const CHV_CLUSTER_PLACEMENT_REFUSALS_TOTAL: &str = "chv_cluster_placement_refusals_total";
pub const CHV_CLUSTER_DRAIN_DURATION_SECONDS: &str = "chv_cluster_drain_duration_seconds";
/// E06 operational gauge: `1` when the last cluster-metric collection tick
/// succeeded, `0` when its store query failed. It is not a cluster capability
/// series; it exists so an alert can distinguish "collector broken" from
/// "empty fleet" without fabricating zero node samples.
pub const CHV_CLUSTER_METRICS_COLLECTION_SUCCESS: &str = "chv_cluster_metrics_collection_success";

// Live migration and lease/quorum (chv-live-migration-v1 §9, D-CL12)
pub const CHV_MIGRATION_TOTAL: &str = "chv_migration_total";
pub const CHV_MIGRATION_PREFLIGHT_REFUSAL_TOTAL: &str = "chv_migration_preflight_refusal_total";
pub const CHV_MIGRATION_BLACKOUT_SECONDS: &str = "chv_migration_blackout_seconds";
pub const CHV_LEASE_RENEWAL_FAILURES_TOTAL: &str = "chv_lease_renewal_failures_total";
pub const CHV_CLUSTER_QUORUM_STATE: &str = "chv_cluster_quorum_state";

// Shared-storage leases (chv-cluster-storage-profile-v1 §9)
pub const CHV_NFS_EXPORT_HEALTH: &str = "chv_nfs_export_health";
pub const CHV_NFS_EXPORT_FREE_BYTES: &str = "chv_nfs_export_free_bytes";
pub const CHV_NFS_LEASE_HELD: &str = "chv_nfs_lease_held";
pub const CHV_NFS_LEASE_CONFLICTS_TOTAL: &str = "chv_nfs_lease_conflicts_total";
pub const CHV_NFS_LEASE_TAKEOVERS_TOTAL: &str = "chv_nfs_lease_takeovers_total";
pub const CHV_NFS_IO_ERRORS_TOTAL: &str = "chv_nfs_io_errors_total";

// Cluster network (chv-network-model-v1 §9)
pub const CHV_NETWORK_HEALTH: &str = "chv_network_health";
pub const CHV_NETWORK_VLAN_REALIZED: &str = "chv_network_vlan_realized";
pub const CHV_NETWORK_APPLY_TOTAL: &str = "chv_network_apply_total";
pub const CHV_NETWORK_MTU_MISMATCH_TOTAL: &str = "chv_network_mtu_mismatch_total";
pub const CHV_NETWORK_TAP_PRECREATE_FAILURES_TOTAL: &str =
    "chv_network_tap_precreate_failures_total";

// Rolling upgrade / compatibility (chv-cluster-compatibility-matrix-v1 §9)
pub const CHV_COMPAT_NODES_TOTAL: &str = "chv_compat_nodes_total";
pub const CHV_COMPAT_REFUSALS_TOTAL: &str = "chv_compat_refusals_total";
pub const CHV_COMPAT_HANDSHAKE_AGE_SECONDS: &str = "chv_compat_handshake_age_seconds";
pub const CHV_COMPAT_FEATURE_ENABLED: &str = "chv_compat_feature_enabled";
pub const CHV_UPGRADE_NODES_TOTAL: &str = "chv_upgrade_nodes_total";

// Backup and restore (chv-backup-restore-v1 §9)
pub const CHV_BACKUP_RUNS_TOTAL: &str = "chv_backup_runs_total";
pub const CHV_BACKUP_DURATION_SECONDS: &str = "chv_backup_duration_seconds";
pub const CHV_BACKUP_BYTES_TOTAL: &str = "chv_backup_bytes_total";
pub const CHV_BACKUP_PAUSE_WINDOW_SECONDS: &str = "chv_backup_pause_window_seconds";
pub const CHV_BACKUP_LAST_SUCCESS_AGE_SECONDS: &str = "chv_backup_last_success_age_seconds";
pub const CHV_RESTORE_DURATION_SECONDS: &str = "chv_restore_duration_seconds";
pub const CHV_RESTORE_VALIDATION_TOTAL: &str = "chv_restore_validation_total";
pub const CHV_BACKUP_RPO_VIOLATIONS_TOTAL: &str = "chv_backup_rpo_violations_total";

// HA-lite (chv-ha-policy-v1 §9)
pub const CHV_HA_VMS_TOTAL: &str = "chv_ha_vms_total";
pub const CHV_HA_FENCE_TOTAL: &str = "chv_ha_fence_total";
pub const CHV_HA_FENCE_DURATION_SECONDS: &str = "chv_ha_fence_duration_seconds";
pub const CHV_HA_RESTARTS_TOTAL: &str = "chv_ha_restarts_total";
pub const CHV_HA_RESTART_LATENCY_SECONDS: &str = "chv_ha_restart_latency_seconds";
pub const CHV_HA_LEASE_CONFLICTS_TOTAL: &str = "chv_ha_lease_conflicts_total";
pub const CHV_HA_OVERRIDES_TOTAL: &str = "chv_ha_overrides_total";

pub mod cluster_metrics;

static PROMETHEUS_HANDLE: OnceLock<PrometheusHandle> = OnceLock::new();

/// Returns the globally installed Prometheus metrics handle, if one exists.
pub fn prometheus_handle() -> Option<&'static PrometheusHandle> {
    PROMETHEUS_HANDLE.get()
}

/// Install only the Prometheus metrics recorder — no tracing
/// subscriber, no log-format env. Idempotent: succeeds immediately if
/// this process already installed the recorder through this function
/// or [`init_logger`]. Tests use this to render the exact exposition
/// the admin `/metrics` route serves without depending on tracing's
/// own once-per-process global.
pub fn install_prometheus_recorder() -> Result<(), Box<dyn std::error::Error>> {
    // Serialize the check-and-install: two callers racing here would both see
    // an unset handle, and the loser's `set_global_recorder` would fail after
    // the winner installed. The mutex makes the idempotence real for parallel
    // tests and for any daemon that initializes logging from multiple tasks.
    static INSTALL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = INSTALL_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if PROMETHEUS_HANDLE.get().is_some() {
        return Ok(());
    }
    // Every rule-backed duration histogram must be a real histogram, not a
    // summary: the recording rules read `_bucket` series. The bucket lists
    // are non-empty constants, so the error path is defensive only and never
    // fails recorder installation.
    //
    // Cluster-1.0 histograms carry their buckets in the dictionary (E06), so
    // they are registered from the same table the contracts are checked
    // against; a histogram added there without buckets fails the dictionary
    // unit test rather than silently exporting a summary.
    let builder = cluster_metrics::CLUSTER_METRICS
        .iter()
        .filter(|spec| spec.kind == cluster_metrics::MetricKind::Histogram)
        .fold(PrometheusBuilder::new(), |builder, spec| {
            with_buckets(builder, spec.name, spec.buckets)
        });
    let builder = with_buckets(
        with_buckets(
            with_buckets(
                with_buckets(builder, CHV_VM_OP_DURATION_SECONDS, VM_OP_DURATION_BUCKETS),
                CHV_GRPC_SERVER_DURATION_SECONDS,
                GRPC_SERVER_DURATION_BUCKETS,
            ),
            HTTP_REQUEST_DURATION_SECONDS,
            HTTP_REQUEST_DURATION_BUCKETS,
        ),
        CHV_VM_BOOT_STAGE_DURATION_SECONDS,
        VM_BOOT_STAGE_DURATION_BUCKETS,
    );
    let recorder = builder.build_recorder();
    let handle = recorder.handle();
    metrics::set_global_recorder(recorder)?;
    let _ = PROMETHEUS_HANDLE.set(handle);
    Ok(())
}

pub fn init_logger(filter: &str) -> Result<(), Box<dyn std::error::Error>> {
    let use_json = std::env::var("CHV_LOG_FORMAT")
        .map(|v| v.eq_ignore_ascii_case("json"))
        .unwrap_or(false);

    if use_json {
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_env_filter(filter)
            .with_target(true)
            .finish();
        tracing::subscriber::set_global_default(subscriber)?;
    } else {
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_target(true)
            .finish();
        tracing::subscriber::set_global_default(subscriber)?;
    }

    // Order-independent with `install_prometheus_recorder`: if that
    // already installed the recorder (tests), this is a no-op instead
    // of an error; a recorder set by anyone else still fails loudly.
    install_prometheus_recorder()?;

    Ok(())
}
pub fn operation_span(op_id: &str) -> Span {
    tracing::info_span!("operation", operation_id = op_id)
}

#[derive(Debug, Clone, Default)]
pub struct Metrics;

impl Metrics {
    pub fn new() -> Self {
        Self
    }

    pub fn increment_counter(&self, name: &'static str) {
        metrics::counter!(name).increment(1);
    }

    pub fn gauge(&self, name: &'static str, value: f64) {
        metrics::gauge!(name).set(value);
    }

    pub fn record_histogram(&self, name: &'static str, value: f64) {
        metrics::histogram!(name).record(value);
    }

    pub fn record_operation_duration(&self, operation: &'static str, duration_secs: f64) {
        metrics::histogram!(CHV_OPERATION_DURATION_SECONDS, "operation" => operation)
            .record(duration_secs);
    }

    // -----------------------------------------------------------------------
    // Multi-node metric helpers (Phase 10)
    // -----------------------------------------------------------------------

    /// Record the current migration phase as a gauge (0=Pending .. 7=RolledBack).
    ///
    /// NOTE: No call sites exist yet — wiring is deferred until dirty-sync rounds
    /// are implemented in chv-stord (see docs/production-readiness-report.md P0 #7).
    pub fn set_migration_phase(&self, vm_id: &str, phase: f64) {
        metrics::gauge!(
            CHV_MIGRATION_PHASE,
            "vm_id" => vm_id.to_string()
        )
        .set(phase);
    }

    /// Increment migration bytes transferred counter.
    ///
    /// NOTE: No call sites exist yet — wiring is deferred until dirty-sync rounds
    /// are implemented in chv-stord (see docs/production-readiness-report.md P0 #7).
    pub fn add_migration_bytes(&self, vm_id: &str, bytes: u64) {
        metrics::counter!(
            CHV_MIGRATION_BYTES_TRANSFERRED,
            "vm_id" => vm_id.to_string()
        )
        .increment(bytes);
    }

    /// Record total migration duration.
    pub fn record_migration_duration(&self, vm_id: &str, outcome: &str, duration_secs: f64) {
        metrics::histogram!(
            CHV_MIGRATION_DURATION_SECONDS,
            "vm_id" => vm_id.to_string(),
            "outcome" => outcome.to_string()
        )
        .record(duration_secs);
    }

    /// Set current dirty block count during migration convergence.
    ///
    /// NOTE: No call sites exist yet — wiring is deferred until dirty-sync rounds
    /// are implemented in chv-stord (see docs/production-readiness-report.md P0 #7).
    pub fn set_migration_dirty_blocks(&self, blocks: f64) {
        metrics::gauge!(CHV_MIGRATION_DIRTY_BLOCKS).set(blocks);
    }

    /// Increment the fabric overlay apply counter (`nwd_fabric_apply_total`).
    /// `result` must be `"success"` or `"failure"`.
    pub fn increment_nwd_fabric_apply(&self, result: &'static str) {
        metrics::counter!(NWD_FABRIC_APPLY_TOTAL, "result" => result).increment(1);
    }

    /// Increment the fabric overlay remove counter (`nwd_fabric_remove_total`).
    /// `result` must be `"success"` or `"failure"`.
    pub fn increment_nwd_fabric_remove(&self, result: &'static str) {
        metrics::counter!(NWD_FABRIC_REMOVE_TOTAL, "result" => result).increment(1);
    }

    /// Set current FDB entry count for a VXLAN network.
    pub fn set_vxlan_fdb_entries(&self, network_id: &str, node_id: &str, count: f64) {
        metrics::gauge!(
            CHV_VXLAN_FDB_ENTRIES,
            "network_id" => network_id.to_string(),
            "node_id" => node_id.to_string()
        )
        .set(count);
    }

    /// Increment eBPF packet counter.
    pub fn add_ebpf_packets(&self, vm_id: &str, direction: &str, action: &str, count: u64) {
        metrics::counter!(
            CHV_EBPF_PACKETS_TOTAL,
            "vm_id" => vm_id.to_string(),
            "direction" => direction.to_string(),
            "action" => action.to_string()
        )
        .increment(count);
    }

    /// Increment eBPF byte counter.
    pub fn add_ebpf_bytes(&self, vm_id: &str, direction: &str, action: &str, bytes: u64) {
        metrics::counter!(
            CHV_EBPF_BYTES_TOTAL,
            "vm_id" => vm_id.to_string(),
            "direction" => direction.to_string(),
            "action" => action.to_string()
        )
        .increment(bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vm_boot_metric_labels_are_bounded_and_never_carry_identity() {
        assert_eq!(VmBootModeLabel::Firmware.as_str(), "firmware");
        assert_eq!(VmBootModeLabel::DirectKernel.as_str(), "direct_kernel");
        let stages = [
            VmBootStage::CreateToVmmCreated.as_str(),
            VmBootStage::StartToFirstConsoleOutput.as_str(),
            VmBootStage::BootStartToKernelBanner.as_str(),
            VmBootStage::KernelBannerToUserspaceReady.as_str(),
        ];
        assert_eq!(
            stages,
            [
                "create_to_vmm_created",
                "start_to_first_console_output",
                "boot_start_to_kernel_banner",
                "kernel_banner_to_userspace_ready",
            ]
        );

        install_prometheus_recorder().expect("install recorder");
        record_vm_boot_operation(VmBootModeLabel::Firmware, true);
        record_vm_boot_operation(VmBootModeLabel::DirectKernel, false);
        record_vm_boot_stage(
            VmBootModeLabel::DirectKernel,
            VmBootStage::BootStartToKernelBanner,
            std::time::Duration::from_millis(250),
        );
        let rendered = prometheus_handle().expect("handle").render();
        assert!(rendered
            .contains("chv_vm_boot_operations_total{boot_mode=\"firmware\",result=\"ok\"} 1"));
        assert!(rendered.contains(
            "chv_vm_boot_operations_total{boot_mode=\"direct_kernel\",result=\"err\"} 1"
        ));
        assert!(
            rendered.contains("chv_vm_boot_stage_duration_seconds_bucket{boot_mode=\"direct_kernel\",stage=\"boot_start_to_kernel_banner\""),
            "stage histogram must export bounded boot_mode/stage labels: {rendered}"
        );
        // Only the declared bounded label keys are present on these metrics.
        for line in rendered.lines().filter(|line| {
            line.starts_with("chv_vm_boot_operations_total{")
                || line.starts_with("chv_vm_boot_stage_duration_seconds_")
        }) {
            let labels = line
                .split_once('{')
                .and_then(|(_, rest)| rest.split_once('}'))
                .map(|(labels, _)| labels)
                .unwrap_or("");
            for forbidden in [
                "vm_id",
                "image_id",
                "digest",
                "path",
                "kernel_release",
                "cmdline",
            ] {
                assert!(
                    !labels.contains(forbidden),
                    "unbounded boot label {forbidden} in {line}"
                );
            }
        }
    }
}
