use chv_agent_core::network_replay::replay_network_topologies;
use chv_agent_core::{
    agent_server::{AgentAuth, AgentServer, TcpListenerConfig},
    cache::{NodeCache, PendingControlPlaneMessage},
    config::{load_agent_config, AgentAuthorityMode, AgentConfig},
    connectivity::{ConnectivityState, ConnectivityTracker},
    console_server::ConsoleServer,
    control_plane::{
        is_permanent_dispatch_error, log_permanent_dispatch_drop, mark_permanent_dispatch_resolved,
        ControlPlaneClient, CONTROL_PLANE_CONNECT_TIMEOUT,
    },
    daemon_clients::{NwdClient, StordClient},
    enrollment::{BootstrapResponse, EnrollmentClient, RotatedCertificate},
    health::{check_host_resources, HealthAggregator},
    inventory::InventoryReporter,
    metrics_server::{metrics_router, MetricsState},
    projection::ProjectingCoreRuntime,
    reconcile::{apply_core_create_states, Reconciler},
    state_machine::NodeState,
    stord_backend::StordBackendInfo,
    supervisor::DaemonSupervisor,
    telemetry::TelemetryReporter,
    tls::all_certificate_ders_from_pem,
    vm_runtime::VmRuntime,
};
use chv_agent_runtime_ch::process::{
    ObservedVmPower, ProcessCloudHypervisorAdapter, VmPowerLifecycle,
};
use chv_config::{AgentGrpcConfig, DeploymentTopology};
use chv_errors::ChvError;
use chv_observability::init_logger;
use identity::{GenerationMaterial, IdentityPaths, ServerValidation, StageHooks};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::signal::unix::{signal, SignalKind};
use tracing::{info, warn};

mod identity;

const FAILED_THRESHOLD: u32 = 6; // 6 ticks * 5s = 30s
/// How often the composition-internal journal poller drives `scan_ready`.
const CORE_SCAN_INTERVAL: Duration = Duration::from_millis(250);
/// Upper bound on a single `scan_ready`. A wedged authority/store can hang the
/// scan RPC; the timeout turns a hang into a counted scan failure (health goes
/// unhealthy, backoff engages) instead of wedging the poller and shutdown.
const CORE_SCAN_TIMEOUT: Duration = Duration::from_secs(5);
/// Upper bound on the graceful journal drain at shutdown. The CH adapter bounds
/// individual ops at ~10s internally, so 60s covers a stalled batch; beyond
/// that the executor is explicitly cancelled (fail-closed -> InspectRequired).
const CORE_EXECUTOR_DRAIN_BUDGET: Duration = Duration::from_secs(60);
const CERT_ROTATION_INTERVAL_SECS: i64 = 12 * 60 * 60;
/// Bounded startup enrollment retry schedule (#1035).
///
/// The first attempt is immediate. After a failed connect/enroll, wait 1, 2,
/// 4, 8, then 16 seconds before the next attempt, then give up (six attempts,
/// 31 s of backoff). Each attempt also has bounded inventory and network
/// budgets: [`ENROLLMENT_INVENTORY_TIMEOUT`] for the concurrent nwd/NFS probes,
/// the shared [`CONTROL_PLANE_CONNECT_TIMEOUT`] for the dial, and
/// [`ENROLLMENT_RPC_TIMEOUT`] for enrollment. One attempt is therefore at most
/// about 20 s, and the whole startup sequence (six attempts plus 31 s of
/// backoff) is bounded at roughly 2.5 minutes even when every dependency is
/// blackholed.
///
/// A failed *connect* does not consume the one-time bootstrap token. A failed
/// `EnrollNode` RPC may: the control plane consumes the token before minting
/// identity material, so a post-consumption/lost-response failure spends it
/// and retries cannot recover. Only a pre-consumption failure is retried
/// usefully; the durable enrollment marker is still the only thing that can
/// finalize an interrupted enrollment.
const ENROLLMENT_RETRY_DELAYS: [Duration; 5] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(16),
];
/// Overall budget for the best-effort enrollment inventory. nwd has ~35 s of
/// internal connect/RPC budget and the NFS probe uses its configured timeout,
/// but neither may dominate an enrollment attempt: fabric identity is re-sent
/// by the periodic inventory loop, and a missed NFS probe is re-probed on the
/// next cycle. Both probes run concurrently under this cap.
const ENROLLMENT_INVENTORY_TIMEOUT: Duration = Duration::from_secs(10);
/// Deadline for one `EnrollNode` / bootstrap-result RPC. Minting is fast on a
/// healthy control plane; this keeps a wedged connection from holding the
/// loop or the startup retry sequence open. The dial reuses the shared
/// [`CONTROL_PLANE_CONNECT_TIMEOUT`], so one enrollment attempt is bounded to
/// about 20 s including the inventory cap.
const ENROLLMENT_RPC_TIMEOUT: Duration = Duration::from_secs(5);
/// Hard deadline for the whole background late-enrollment task.
///
/// The per-stage timeouts bound inventory, dial, RPC, and reporting, but not
/// every await in the task (cache locks and identity publication). Certificate
/// rotation is deferred while the task runs, so a wedge must not suppress
/// rotation forever. The main loop checks this deadline on each 5 s tick,
/// aborts and joins an unfinished task before evaluating rotation in the same
/// tick. A task canceled here may have already spent the one-time token, which
/// is the documented post-consumption limitation.
const LATE_ENROLLMENT_TASK_TIMEOUT: Duration = Duration::from_secs(30);
/// Default `/metrics` listener address when `metrics_bind` is unset. Loopback,
/// not `0.0.0.0`: an omitted key must never expose the Prometheus endpoint on
/// every interface. Operators wanting another bind set `metrics_bind`
/// explicitly (honored verbatim).
const DEFAULT_METRICS_BIND: &str = "127.0.0.1:9100";

/// Wire the guest-liveness (boot) watchdog when the agent config opts
/// in (`[watchdog] enabled = true`). Drives the adapter's watchdog tick
/// on a 5 s interval for the agent's lifetime. Disabled by default: the
/// detection is marker-based and cannot distinguish a frozen boot from
/// a legitimately quiet marker-less guest, so operators opt in per
/// node (see `BootWatchdogAgentConfig`).
/// G5 (prompt-06 task 3): the node-side vsock monitoring relay manager,
/// wired from the node's control-plane address — the per-VM relays pipe
/// guest TLS bytes to the control plane's existing mTLS listener.
/// Fail-soft by design: an unparseable address disables the relay
/// (vsock VMs still run; guest monitoring over vsock is unavailable and
/// the gap is logged loudly) — monitoring plumbing must never gate VM
/// lifecycle.
fn maybe_vsock_relay(
    config: &AgentConfig,
) -> Option<Arc<chv_agent_runtime_ch::vsock_relay::VsockRelayManager>> {
    match chv_agent_runtime_ch::vsock_relay::VsockRelayManager::new(&config.control_plane_addr) {
        Ok(manager) => Some(Arc::new(manager)),
        Err(e) => {
            warn!(
                error = %e,
                control_plane_addr = %config.control_plane_addr,
                "vsock monitoring relay disabled for this agent process"
            );
            None
        }
    }
}

/// #1253 / ADR-022: materialize the node's configured firmware into the
/// node-local managed boot-artifact store derived from this agent's
/// `runtime_dir`. The control plane registers firmware into its own
/// `agent_runtime_dir` store, but every remote agent must have the firmware
/// digest under its local store for v1 firmware VMs to resolve at dispatch.
/// A missing or invalid configured firmware never fails agent startup: v1
/// firmware boot fails closed later, matching control-plane bootstrap.
fn register_configured_firmware(
    config: &AgentConfig,
) -> Option<cellhv_core_types::BootArtifactRef> {
    let store = chv_agent_runtime_ch::boot_artifacts::boot_artifact_store_for_runtime_dir(
        &config.runtime_dir,
    );
    match store.register_firmware_file(Path::new(&config.firmware_path)) {
        Ok(artifact) => {
            info!(
                digest = %artifact.digest,
                size_bytes = artifact.size_bytes,
                architecture = %artifact.architecture,
                path = %config.firmware_path.display(),
                "registered configured firmware boot artifact"
            );
            Some(artifact)
        }
        Err(error) => {
            warn!(
                error = %error,
                path = %config.firmware_path.display(),
                "configured firmware artifact is unavailable; v1 firmware boot dispatch will fail closed"
            );
            None
        }
    }
}

fn spawn_boot_watchdog(
    process_adapter: &Arc<ProcessCloudHypervisorAdapter>,
    config: &chv_config::BootWatchdogAgentConfig,
) {
    if !config.enabled {
        return;
    }
    process_adapter.configure_boot_watchdog(chv_agent_runtime_ch::process::BootWatchdogConfig {
        boot_marker: config.boot_marker.clone(),
        stall_secs: config.stall_secs,
        max_reboots: config.max_reboots,
        healthy_reset_secs: config.healthy_reset_secs,
    });
    let adapter = Arc::clone(process_adapter);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        loop {
            interval.tick().await;
            adapter.boot_watchdog_tick().await;
        }
    });
    info!(
        stall_secs = config.stall_secs,
        marker = %config.boot_marker,
        max_reboots = config.max_reboots,
        "guest-liveness (boot) watchdog enabled"
    );
}

/// Build the durable network-usage lookup for last-detach teardown
/// (#356 N5): a READ-ONLY handle onto the Core store the runtime owner is
/// about to activate. The store file exists by the time this runs (both
/// start paths activate it first). If it cannot be opened read-only, fail
/// closed — `AlwaysInUse` — and say so loudly: no network teardown will
/// fire on this node until the store is readable, leaving residue instead
/// of risking an outage.
fn network_usage_lookup(config: &AgentConfig) -> Arc<dyn chv_hypervisor_api::NetworkUsageLookup> {
    match chv_agent_core::network_usage::CoreStoreNetworkUsage::open(&config.core_store_path) {
        Ok(lookup) => Arc::new(lookup),
        Err(error) => {
            warn!(
                path = %config.core_store_path.display(),
                %error,
                "cannot open the Core store read-only for the network-usage lookup; \
                 last-detach network teardown is disabled (fail closed) on this node"
            );
            Arc::new(chv_hypervisor_api::AlwaysInUse)
        }
    }
}

/// Map Cloud Hypervisor's `vm.info` state to the additive wire observed-power
/// vocabulary and Core's observed power enum. `Shutdown` is a stopped guest
/// (`--no-shutdown` keeps only the VMM shell); any other state is the
/// non-running `Created` shell. Callers must only invoke this with a real
/// adapter observation (never a failed probe).
fn observed_power_state_from_ch_state(
    state: &str,
) -> (&'static str, cellhv_core_types::ObservedPowerState) {
    if state.eq_ignore_ascii_case("Running") {
        ("Running", cellhv_core_types::ObservedPowerState::Running)
    } else if state.eq_ignore_ascii_case("Paused") {
        ("Paused", cellhv_core_types::ObservedPowerState::Paused)
    } else if state.eq_ignore_ascii_case("Shutdown") {
        ("Stopped", cellhv_core_types::ObservedPowerState::Stopped)
    } else {
        ("Created", cellhv_core_types::ObservedPowerState::Created)
    }
}

/// Whether the reported VM lifecycle is a clean stopped/created state that
/// can be paired with a proven-absent VMM to report explicit `Stopped`
/// (#1253). Authority/failed, unhealthy, running/paused, and transient or
/// unknown lifecycle states fail closed.
fn vm_lifecycle_allows_proven_stopped(
    runtime_status: &str,
    health_status: &str,
    last_error: Option<&str>,
) -> bool {
    let status_is_clean = runtime_status.eq_ignore_ascii_case("Stopped")
        || runtime_status.eq_ignore_ascii_case("Created");
    status_is_clean && !health_status.eq_ignore_ascii_case("Unhealthy") && last_error.is_none()
}

/// Translate the adapter's truthful power observation into the telemetry wire
/// value, the Core observation to persist (`None` means clear to `Unknown`),
/// and the same-probe live actual-memory measurement.
fn map_observed_vm_power(
    observation: ObservedVmPower,
) -> (
    String,
    Option<cellhv_core_types::ObservedPowerState>,
    Option<u64>,
) {
    use cellhv_core_types::ObservedPowerState;
    match observation {
        ObservedVmPower::Live {
            state,
            memory_actual_bytes,
        } => {
            let (wire, observed) = observed_power_state_from_ch_state(&state);
            (wire.to_string(), Some(observed), memory_actual_bytes)
        }
        ObservedVmPower::ProvenStopped => (
            observed_power_state_wire(ObservedPowerState::Stopped).to_string(),
            Some(ObservedPowerState::Stopped),
            None,
        ),
        ObservedVmPower::Unknown => (String::new(), None, None),
    }
}

/// Map Core's persisted observed power state to the additive wire vocabulary.
/// `Unknown` is an unavailable observation and emits an empty wire value so
/// telemetry clears any prior control-plane observation (fail closed).
fn observed_power_state_wire(state: cellhv_core_types::ObservedPowerState) -> &'static str {
    use cellhv_core_types::ObservedPowerState;
    match state {
        ObservedPowerState::Running => "Running",
        ObservedPowerState::Paused => "Paused",
        ObservedPowerState::Stopped => "Stopped",
        ObservedPowerState::Created => "Created",
        ObservedPowerState::Failed => "Failed",
        ObservedPowerState::Unknown => "",
    }
}

/// Whether a latest-create journal status is an authority state that must win
/// over (and suppress) any explicit observed-power report.
fn latest_create_status_is_authority(status: cellhv_core_types::OperationStatus) -> bool {
    matches!(
        status,
        cellhv_core_types::OperationStatus::Failed
            | cellhv_core_types::OperationStatus::Unsupported
            | cellhv_core_types::OperationStatus::Accepted
            | cellhv_core_types::OperationStatus::Running
    )
}

/// Inventory cadence: the first tick after startup, then every 30 s
/// (6 × 5 s ticks). The first report is not an optimization: the control
/// plane marks a node's inventory stale after 45 s
/// (`INVENTORY_STALE_AFTER_SECONDS`) and refuses placement. Waiting for
/// tick 6 leaves a restarted but healthy node unschedulable for up to
/// ~30 s; m4.7 leg F3 hit `PLACEMENT_UNSATISFIABLE: inventory is stale`
/// that way after an agent SIGKILL/restart.
fn inventory_report_due(tick_count: u64) -> bool {
    tick_count > 0 && (tick_count - 1).is_multiple_of(6)
}

/// ADR-056 §3: a durable migration record protects its TLS snapshot while it
/// is active or non-terminal (`terminal_at` unset, including
/// `NeedsAttention`).
fn migration_tls_active_migrations_from_core_records(
    records: &[cellhv_core_operations::MigrationRecord],
) -> std::collections::BTreeSet<(String, String)> {
    records
        .iter()
        .filter(|record| record.active || record.terminal_at.is_none())
        .map(|record| {
            (
                record.vm_id.as_str().to_owned(),
                record.migration_id.as_str().to_owned(),
            )
        })
        .collect()
}

/// ADR-056 §3 startup orphan-sweep scope from Core authority state.
///
/// A migration snapshot is preserved while its durable Core record is active
/// or non-terminal (`terminal_at` unset, including `NeedsAttention`). Every
/// VM the Core authority still lists is also treated as live, plus the
/// caller-supplied startup-adoption protections. Any authority read failure
/// returns `None` so no snapshot is deleted on incomplete information.
type MigrationTlsCoreScope = (
    std::collections::BTreeSet<(String, String)>,
    std::collections::BTreeSet<String>,
);

fn migration_tls_core_scope(
    service: &cellhv_core_operations::OperationService,
    extra_live_vms: impl IntoIterator<Item = String>,
) -> Option<MigrationTlsCoreScope> {
    let records = match service.migration_records() {
        Ok(records) => records,
        Err(error) => {
            warn!(
                %error,
                "skipping migration TLS orphan sweep: cannot list Core migration records"
            );
            return None;
        }
    };
    let vms = match service.vms() {
        Ok(vms) => vms,
        Err(error) => {
            warn!(
                %error,
                "skipping migration TLS orphan sweep: cannot list Core VMs"
            );
            return None;
        }
    };
    let active_migrations = migration_tls_active_migrations_from_core_records(&records);
    let mut live_vms: std::collections::BTreeSet<String> =
        vms.iter().map(|vm| vm.id.as_str().to_owned()).collect();
    live_vms.extend(extra_live_vms);
    Some((active_migrations, live_vms))
}

/// ADR-056 §3 startup orphan-sweep scope for the legacy composition.
///
/// Legacy has no durable role-migration table. An unresolved source migration
/// intent is the only durable migration marker, and its request-supplied
/// migration id is not retained in the cache, so every snapshot for a VM with
/// an unresolved intent is preserved by treating that VM as live. Live runtime
/// VMs and startup-adoption protections are added by the caller.
fn migration_tls_legacy_scope(
    cache: &NodeCache,
    extra_live_vms: impl IntoIterator<Item = String>,
) -> (
    std::collections::BTreeSet<(String, String)>,
    std::collections::BTreeSet<String>,
) {
    let mut active_migrations = std::collections::BTreeSet::new();
    let mut live_vms: std::collections::BTreeSet<String> = extra_live_vms.into_iter().collect();
    for (vm_id, intent) in &cache.migration_intents {
        active_migrations.insert((vm_id.clone(), intent.operation_id.clone()));
        live_vms.insert(vm_id.clone());
    }
    (active_migrations, live_vms)
}

fn sweep_orphaned_migration_tls_at_startup(
    runtime_dir: &Path,
    active_migrations: &std::collections::BTreeSet<(String, String)>,
    live_vms: &std::collections::BTreeSet<String>,
) {
    match chv_agent_core::migration_tls_material::sweep_orphaned_migration_tls(
        runtime_dir,
        active_migrations,
        live_vms,
    ) {
        Ok(0) => {}
        Ok(removed) => info!(removed, "swept orphaned migration TLS snapshots at startup"),
        Err(error) => warn!(
            %error,
            "migration TLS startup orphan sweep skipped; ambiguous entries and root retained"
        ),
    }
}

#[cfg(test)]
thread_local! {
    static INJECT_CORE_PROJECTION_QUERY_FAILURE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Query the Core projection VM list for startup. Kept as a helper so the
/// fail-closed startup contract for projection-query failures can be exercised
/// deterministically in tests.
fn core_vms_for_projection(
    service: &cellhv_core_operations::OperationService,
    context: &str,
) -> Result<Vec<cellhv_core_types::VmDefinition>, Box<dyn std::error::Error>> {
    #[cfg(test)]
    if INJECT_CORE_PROJECTION_QUERY_FAILURE.with(|flag| flag.replace(false)) {
        return Err(format!(
            "{context}: cannot list Core projection VMs: injected projection query failure"
        )
        .into());
    }
    service
        .vms_for_projection()
        .map_err(|error| format!("{context}: cannot list Core projection VMs: {error}").into())
}

// Startup wiring carries both the adoption snapshot and the guarded release
// callback; keeping them explicit makes the ordering contract testable.
#[allow(clippy::too_many_arguments)]
async fn start_core_managed<R, W>(
    config: &AgentConfig,
    adapter: Arc<dyn chv_agent_runtime_ch::adapter::CloudHypervisorAdapter>,
    startup_adoption: &chv_agent_runtime_ch::StartupVmAdoption,
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
    cache_path: PathBuf,
    stord_backend: &StordBackendInfo,
    volume_leases: Option<chv_agent_core::VolumeLeaseManager>,
    release_stale_adopted: R,
    wire_host_resources: W,
) -> Result<cellhv_core_runtime_owner::CoreRuntimeOwner, Box<dyn std::error::Error>>
where
    R: Fn(&str, u32) -> bool,
    W: FnOnce(Arc<dyn chv_hypervisor_api::resources::HostResourceController>),
{
    let paths = cellhv_core_startup::StartupPaths {
        node_cache: config.cache_path.clone(),
        core_database: config.core_store_path.clone(),
        node_cache_archive: config.core_archive_path.clone(),
    };
    // #1070: quarantine refuses to move a runtime directory created after the
    // agent started (it may be a create in flight that has not journaled yet).
    let agent_started_unix_ms = chv_common::now_unix_ms();
    let configured_seed = match config.node_id.trim() {
        "" => None,
        node_id => Some(node_id.to_owned()),
    };
    let mut activated =
        cellhv_core_startup::StartupTransaction::begin(&paths)?.activate(configured_seed, None)?;
    activated
        .service_mut()
        .set_hugepage_probe_provider(std::sync::Arc::new(
            chv_agent_core::inventory::probe_core_hugepage_snapshot,
        ));
    activated
        .service_mut()
        .set_compute_reservation_support(true);
    // Refuse ineligible authorities BEFORE any pre-start work mutates
    // on-disk state: the startup rebuild below persists a rebuilt cache,
    // and it must not clobber the live cache of an authority the runtime
    // owner is about to refuse (foreign migration provenance).
    cellhv_core_runtime_owner::validate_activation(&activated)?;
    // M2.2b startup rebuild: seed NodeCache's VM axis from the Core store's
    // authoritative VM list BEFORE the executor poller starts, so a
    // crash-recovery operation can never race the rebuild (a projection that
    // landed after the snapshot would otherwise be wiped and never re-added
    // while the Reconciler is observe-only). A projection-query failure fails
    // startup closed instead of continuing with the persisted cache: that
    // cache may still contain a completed migration source (or other stale
    // projection) and would be reported upstream as live. systemd then retries
    // startup once the authority is readable.
    //
    // Divergence guard (#1070): when the live cache references VMs the
    // authority does not know (a stale projection or a restored legacy cache
    // that activation did not import — the Core database wins by design), the
    // rebuild would DESTROY the only surviving record of those VMs. Retire
    // exactly those ids instead, but only when the authority has no
    // non-terminal operation for them and no live VMM owns their runtime
    // directory. Any refusal changes nothing and skips the rebuild.
    // (The decision itself is `NodeCache::unadopted_cache_vm_ids`, unit
    // tested in chv-agent-core.)
    let startup_vms = activated
        .service()
        .vms()
        .map_err(|error| format!("core startup rebuild: cannot list Core VMs: {error}"))?;
    let projection_vms = core_vms_for_projection(activated.service(), "core startup rebuild")?;
    let projection_generations = activated
        .service()
        .projection_generations()
        .map_err(|error| {
            format!(
                "core startup rebuild: cannot read durable Core projection generations: {error}"
            )
        })?;
    {
        // Snapshot the projection before the rebuild: ids in it are owned
        // by fragment retirement, not by the projection-less pass below.
        let mut cache_guard = cache.lock().await;
        let projected_vm_ids: std::collections::BTreeSet<String> =
            cache_guard.vm_generations.keys().cloned().collect();
        let outcome = chv_agent_core::startup_retirement::rebuild_projection_from_core_at_startup_with_projection_and_generations(
            &mut cache_guard,
            startup_vms.as_slice(),
            projection_vms.as_slice(),
            &projection_generations,
            |vm_id| {
                activated
                    .service()
                    .has_non_terminal_vm_operation(vm_id)
                    .map_err(|error| ChvError::Internal {
                        reason: format!(
                            "cannot read non-terminal operations for vm {vm_id}: {error}"
                        ),
                    })
            },
            chv_agent_runtime_ch::probe_vm_runtime_liveness,
            &config.runtime_dir.join("vms"),
            &cache_path,
            agent_started_unix_ms,
        )
        .await;
        if let chv_agent_core::startup_retirement::StartupRebuildOutcome::Refused { refusals } =
            &outcome
        {
            warn!(
                ?refusals,
                "core startup rebuild: refusing to overwrite the NodeCache because \
                 authority-unknown VMs could not be retired; Core remains authoritative \
                 and the on-disk cache is unchanged"
            );
        }
        drop(cache_guard);

        // #1070 residual: a runtime directory that never reached the
        // projection is invisible to fragment retirement. Reconcile it
        // after adoption and before the journal poller/executor starts,
        // under the authority, retention, non-terminal-operation,
        // liveness, and quarantine guards. This runs even when the
        // rebuild was Refused: the refused cache fragment stays protected
        // by `projected_vm_ids`, while unrelated orphan directories must
        // still be reclaimed.
        //
        // A failed tombstone read fails closed for the whole pass: a
        // directory that might belong to a normally deleted VM must never
        // be mistaken for an orphan.
        match activated.service().retained_deleted_vm_ids() {
            Ok(retained_deleted_vm_ids) => {
                let protection = chv_agent_core::startup_retirement::ProjectionlessProtection {
                    projected_vm_ids,
                    adopted_vm_ids: startup_adoption.protected_vm_ids.clone(),
                    dead_adopted_vm_pids: startup_adoption.dead_adopted_vm_pids.clone(),
                    retained_deleted_vm_ids: retained_deleted_vm_ids.into_iter().collect(),
                };
                let reconciled
                    = chv_agent_core::startup_retirement::reconcile_projectionless_runtime_dirs_at_startup(
                        startup_vms.as_slice(),
                        &protection,
                        |vm_id| {
                            activated
                                .service()
                                .has_non_terminal_vm_operation(vm_id)
                                .map_err(|error| ChvError::Internal {
                                    reason: format!(
                                        "cannot read non-terminal operations for vm {vm_id}: {error}"
                                    ),
                                })
                        },
                        chv_agent_runtime_ch::probe_vm_runtime_liveness,
                        &release_stale_adopted,
                        &config.runtime_dir.join("vms"),
                        agent_started_unix_ms,
                    );
                if !reconciled.quarantined.is_empty() {
                    info!(
                        quarantined = reconciled.quarantined.len(),
                        skipped = reconciled.skipped.len(),
                        "reconciled projection-less VM runtime directories at startup"
                    );
                }
            }
            Err(error) => {
                warn!(
                    %error,
                    "skipping projection-less runtime reconciliation: cannot read retained VM delete tombstones"
                );
            }
        }
    }
    let mut resources = chv_agent_core::resources::AgentResourceController::new(
        config.stord_socket.clone(),
        config.nwd_socket.clone(),
    );
    if let Some(volume_leases) = volume_leases {
        resources = resources.with_volume_leases(volume_leases);
    }
    let resources = Arc::new(resources);
    // #1252a: the same host-resource controller used by the Core runtime is
    // wired into the process adapter before the executor starts so stopped-VM
    // compute updates can reconcile cross-boundary NIC TAP multi_queue flags.
    let host_resources: Arc<dyn chv_hypervisor_api::resources::HostResourceController> =
        resources.clone();
    wire_host_resources(host_resources);
    // B9 (rc.8): re-ensure every network the Core authority says a live VM
    // uses. This seeds nwd's durable journal after a cold start/upgrade from
    // a pre-journal RC, while a later nwd-only restart recovers the journal
    // on its own. Best effort: a down nwd must not block agent startup.
    if let Err(e) = replay_network_topologies(resources.as_ref(), &startup_vms).await {
        warn!(
            error = %e,
            "startup network topology replay did not complete; nwd will journal \
             each topology on its next ensure"
        );
    }
    // ADR-056 §3: bounded startup orphan sweep before the runtime/executor can
    // materialize a new snapshot. Synchronous so no late sweep can race a
    // migration that starts after this point.
    if let Some((active_migrations, live_vms)) = migration_tls_core_scope(
        activated.service(),
        startup_adoption.protected_vm_ids.iter().cloned(),
    ) {
        sweep_orphaned_migration_tls_at_startup(&config.runtime_dir, &active_migrations, &live_vms);
    }
    let runtime = Arc::new(
        chv_agent_runtime_ch::core_runtime::CloudHypervisorCoreRuntime::new(
            adapter,
            resources,
            config.runtime_dir.clone(),
        )
        .with_migration_tls_materializer(Arc::new(
            chv_agent_core::migration_tls_material::NodeCacheMigrationTlsMaterializer::new(
                cache.clone(),
                config.runtime_dir.clone(),
                parsed_migration_advertise_addr(config),
            ),
        ))
        .with_network_usage(network_usage_lookup(config))
        // #379 DP5: LVM-class opens locate against the operator's VG
        // (the same stord-config source as the reported backend class).
        .with_lvm_volume_group(stord_backend.volume_group())
        // #1213: node-local ISO media-root allowlist (empty fails closed).
        .with_media_roots(config.media_roots.clone())
        // #405: delete-time side-effect fallback drain. The in-memory
        // handle map dies with the process; without this, a delete of a
        // VM created before an agent restart leaks its host taps and
        // stord sessions behind an HTTP 200. The cache's VM axis is
        // re-seeded from the Core store by the startup rebuild above,
        // BEFORE the executor starts, so it is a durable observed
        // source for exactly those pre-restart VMs.
        .with_observed_attachments(Arc::new(
            chv_agent_core::resources::NodeCacheAttachmentSource::new(cache.clone())
                .with_runtime_dir(config.runtime_dir.clone()),
        ))
        // E04 M2: never copy a live disk. The NodeCache is the durable
        // projection of Core VM attachments/desired power state; a volume
        // attached to a Running VM is refused with SNAPSHOT_IN_USE.
        .with_volume_in_use(Arc::new(
            chv_agent_core::resources::NodeCacheVolumeInUse::new(cache.clone()),
        ))
        // #1080 F1: the delete equality gate reads this node's authoritative
        // last-observed volume generation; absent/mismatched values fail closed.
        .with_volume_generation(Arc::new(
            chv_agent_core::resources::NodeCacheVolumeGeneration::new(cache.clone()),
        ))
        // E07 round-4 (D-CL1 rule 3): the Core executor itself consults the
        // durable lease fence, so a fenced VM cannot be started from the Core
        // journal without the explicit handler's operation-scoped
        // authorization.
        .with_lease_fence_oracle(Arc::new(chv_agent_core::CacheLeaseFenceOracle::new(
            cache.clone(),
            Some(cache_path.clone()),
        ))),
    );
    // M2.2b: wrap the single effector with the NodeCache compatibility
    // projection — Succeeded Core outcomes are projected into NodeCache and
    // persisted before the executor finishes the operation.
    let projecting = Arc::new(ProjectingCoreRuntime::new(
        runtime,
        cache.clone(),
        cache_path,
    ));
    Ok(cellhv_core_runtime_owner::CoreRuntimeOwner::start(
        projecting,
        activated,
        &config.core_api_socket_path,
        128,
        Duration::from_secs(2),
        cellhv_core_runtime_owner::JournalPollerConfig {
            scan_interval: CORE_SCAN_INTERVAL,
            scan_timeout: CORE_SCAN_TIMEOUT,
            drain_budget: CORE_EXECUTOR_DRAIN_BUDGET,
        },
    )
    .await?)
}

async fn start_core_native(
    config: &AgentConfig,
    stord_backend: &StordBackendInfo,
) -> Result<
    (
        cellhv_core_runtime_owner::CoreRuntimeOwner,
        Arc<ProcessCloudHypervisorAdapter>,
    ),
    Box<dyn std::error::Error>,
> {
    let paths = cellhv_core_startup::StartupPaths {
        node_cache: config.cache_path.clone(),
        core_database: config.core_store_path.clone(),
        node_cache_archive: config.core_archive_path.clone(),
    };
    let configured_seed = match config.node_id.trim() {
        "" => None,
        node_id => Some(node_id.to_owned()),
    };
    let mut activated = cellhv_core_startup::StartupTransaction::begin(&paths)?
        .activate_native_only(configured_seed)?;
    activated
        .service_mut()
        .set_hugepage_probe_provider(std::sync::Arc::new(
            chv_agent_core::inventory::probe_core_hugepage_snapshot,
        ));
    activated
        .service_mut()
        .set_compute_reservation_support(true);
    let _ = register_configured_firmware(config);
    let process_adapter =
        chv_agent_runtime_ch::process::ProcessCloudHypervisorAdapter::new(&config.chv_binary_path)
            // #1064: operator-configured bounded boot-liveness window.
            .with_boot_liveness_timeout(Duration::from_secs(config.boot_liveness_timeout_secs))
            // #1213: revalidate persisted ISO media/boot-order state against
            // the same node-local media roots before create/boot replay.
            .with_media_roots(config.media_roots.clone())
            // G5: wire the vsock monitoring relay BEFORE adoption so live vsock
            // VMs get their endpoint back at startup.
            .with_vsock_relay(maybe_vsock_relay(config));
    if let Err(e) = process_adapter.adopt_running_vms(&config.runtime_dir).await {
        warn!(error = %e, "vm runtime state adoption failed; starting with an empty runtime map");
    }
    let startup_adoption = process_adapter.startup_adoption_state().await;
    // Keep a concrete handle for the graceful-shutdown console drain;
    // the dyn Arc below is the one the runtime uses.
    let process_adapter = Arc::new(process_adapter);
    spawn_boot_watchdog(&process_adapter, &config.watchdog);
    let adapter: Arc<dyn chv_agent_runtime_ch::adapter::CloudHypervisorAdapter> =
        process_adapter.clone();
    // E07.3 core-native: the deployed authority has no VmRuntime, so the lease
    // manager is built here and the renewal worker pauses through the same
    // adapter the Core runtime uses. The startup transaction above has already
    // released its NodeCache authority lock; the manager is the only writer of
    // the dedicated lease-hint file.
    let cache = load_core_native_cache(config).await?;
    // The Core store owns host identity in core-native. When the operator did
    // not configure a node id, activation may have generated one; the lease
    // holder must be that identity, never the cache bootstrap default.
    match activated.service().host() {
        Ok(host) => {
            cache.lock().await.set_node_id(host.identity.id.to_string());
        }
        Err(error) => {
            warn!(
                error = %error,
                "core-native host identity unavailable; lease grants will use the configured node id"
            );
        }
    }
    // The Core store, not NodeCache, is the VM authority in core-native. Seed
    // the compatibility VM/attachment projection from it so the renewal worker
    // can find the VMs attached to a volume when it must self-pause. This is
    // in-memory only; core-native never persists `cache.json`.
    let startup_vms = activated.service().vms();
    let projection_vms =
        core_vms_for_projection(activated.service(), "core-native startup projection")?;
    let projection_generations = activated
        .service()
        .projection_generations()
        .map_err(|error| {
            format!(
                "core-native startup projection: cannot read durable Core projection generations: {error}"
            )
        })?;
    cache
        .lock()
        .await
        .rebuild_from_core_with_generations(&projection_vms, &projection_generations);
    let volume_leases = core_native_volume_leases(config, &cache).await;
    // Adoption never re-opens volumes for VMs that survived the restart.
    // Rebuild live-open authority from the restored hints and the projection
    // before the renewal worker starts so enforcement can act on a failed
    // renewal (D-CL1 rule 3).
    let restored = volume_leases.restore_open_authority().await;
    if restored > 0 {
        info!(
            volumes = restored,
            "restored class nfs volume lease authority for adopted VMs"
        );
    }
    chv_agent_core::spawn_volume_lease_renewal(
        volume_leases.clone(),
        Arc::new(chv_agent_core::AdapterLeasePauser::new(adapter.clone())),
    );
    let resources = Arc::new(core_native_resources(config, volume_leases));
    // #1252a: resources are constructed after the process adapter here; wire
    // the same controller before the Core runtime/executor starts.
    let host_resources: Arc<dyn chv_hypervisor_api::resources::HostResourceController> =
        resources.clone();
    process_adapter.set_host_resources(host_resources);
    // B9 (rc.8): same replay as the core-managed path. core-native is not the
    // qualified authority, but the nwd journal seeding contract is identical.
    match &startup_vms {
        Ok(vms) => {
            if let Err(e) = replay_network_topologies(resources.as_ref(), vms).await {
                warn!(
                    error = %e,
                    "startup network topology replay did not complete; nwd will journal \
                     each topology on its next ensure"
                );
            }
        }
        Err(e) => {
            warn!(
                error = %e,
                "startup network topology replay skipped: the Core VM list is unavailable"
            );
        }
    }
    // ADR-056 §3: synchronous bounded startup orphan sweep before the
    // runtime/executor starts.
    if let Some((active_migrations, live_vms)) = migration_tls_core_scope(
        activated.service(),
        startup_adoption.protected_vm_ids.iter().cloned(),
    ) {
        sweep_orphaned_migration_tls_at_startup(&config.runtime_dir, &active_migrations, &live_vms);
    }
    let runtime = Arc::new(
        chv_agent_runtime_ch::core_runtime::CloudHypervisorCoreRuntime::new(
            adapter,
            resources,
            config.runtime_dir.clone(),
        )
        .with_migration_tls_materializer(Arc::new(
            chv_agent_core::migration_tls_material::NodeCacheMigrationTlsMaterializer::new(
                cache.clone(),
                config.runtime_dir.clone(),
                parsed_migration_advertise_addr(config),
            ),
        ))
        .with_network_usage(network_usage_lookup(config))
        // #379 DP5: LVM-class opens locate against the operator's VG
        // (the same stord-config source as the reported backend class).
        .with_lvm_volume_group(stord_backend.volume_group())
        // #1213: same node-local ISO media-root allowlist as core-managed.
        .with_media_roots(config.media_roots.clone())
        // E04 M2: same live-disk gate as core-managed. The in-memory cache is
        // re-seeded from the `vms()` projection above, so a volume attached to
        // a Running Core VM is refused instead of copied.
        .with_volume_in_use(Arc::new(
            chv_agent_core::resources::NodeCacheVolumeInUse::new(cache.clone()),
        ))
        // #1080 F1: same authoritative generation gate as core-managed.
        .with_volume_generation(Arc::new(
            chv_agent_core::resources::NodeCacheVolumeGeneration::new(cache.clone()),
        ))
        // E07 round-4 (D-CL1 rule 3): same executor fence oracle as
        // core-managed. core-native cannot use `cache.json` (a live NodeCache
        // file trips the native-only activation fence), so the fence and hint
        // state share the dedicated hint file. An admitted start's fence clear
        // must be durable: the in-memory-only variant would resurrect the
        // fence on the next boot and block a legitimate start.
        .with_lease_fence_oracle(Arc::new(chv_agent_core::CacheLeaseFenceOracle::new(
            cache.clone(),
            Some(core_native_lease_hint_path(config)),
        ))),
    );
    Ok((
        cellhv_core_runtime_owner::CoreRuntimeOwner::start(
            runtime,
            activated,
            &config.core_api_socket_path,
            128,
            Duration::from_secs(2),
            cellhv_core_runtime_owner::JournalPollerConfig {
                scan_interval: CORE_SCAN_INTERVAL,
                scan_timeout: CORE_SCAN_TIMEOUT,
                drain_budget: CORE_EXECUTOR_DRAIN_BUDGET,
            },
        )
        .await?,
        process_adapter,
    ))
}

async fn run_core_native(
    config: &AgentConfig,
    stord_backend: &StordBackendInfo,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut sigterm = signal(SignalKind::terminate())?;
    let mut sigint = signal(SignalKind::interrupt())?;
    let (owner, process_adapter) = start_core_native(config, stord_backend).await?;
    info!(socket = %owner.socket_path().display(), "core-native authority ready");
    let mut fatality_check = tokio::time::interval(Duration::from_millis(500));
    fatality_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = sigterm.recv() => {
                info!("received SIGTERM, shutting down core-native authority");
                break;
            }
            _ = sigint.recv() => {
                info!("received SIGINT, shutting down core-native authority");
                break;
            }
            _ = fatality_check.tick() => {
                // A fatally terminated executor must fail the process: the
                // authority would keep acknowledging operations that are
                // never executed. Exit non-zero so the supervisor restarts
                // the agent.
                if owner.executor_fatal() {
                    tracing::error!(
                        "core journal executor terminated fatally — exiting for supervisor restart"
                    );
                    // Drain consoles even when the owner shutdown itself
                    // errors: an early `?` here would exit the process
                    // with live serial connections undrained — the exact
                    // freeze hazard the drain exists to prevent.
                    let shutdown_result = owner.shutdown().await;
                    // VMs outlive the agent: convert process exit into a
                    // clean close of every live serial connection so a
                    // running guest cannot be frozen by the exit itself.
                    process_adapter.drain_and_close_consoles().await;
                    shutdown_result?;
                    return Err("core journal executor terminated fatally".into());
                }
            }
        }
    }
    // Same discipline on the graceful exit: drain consoles even when the
    // owner shutdown errors, then propagate the shutdown failure.
    let shutdown_result = owner.shutdown().await;
    // VMs outlive the agent: convert process exit into a clean close of
    // every live serial connection so a running guest cannot be frozen
    // by the exit itself (cloud-hypervisor v43 serial-manager defect —
    // see ProcessCloudHypervisorAdapter::drain_and_close_consoles).
    // Runs AFTER the owner shutdown: the executor's bounded drain inside
    // it can keep lifecycle ops and console traffic alive until then.
    process_adapter.drain_and_close_consoles().await;
    shutdown_result?;
    Ok(())
}

fn initial_node_id(config: &AgentConfig) -> String {
    if config.node_id.is_empty() {
        "unknown".to_string()
    } else {
        config.node_id.clone()
    }
}

async fn load_or_initialize_cache(config: &AgentConfig) -> Result<NodeCache, ChvError> {
    // Fail fast and loud when the cache parent is unusable: a missing
    // directory would otherwise make every later save fail as a per-tick
    // warning while the node re-enrolls on each boot (state silently
    // non-persistent). Creating the parent here is best-effort; a
    // permission problem still surfaces through the first save's warn.
    if let Some(parent) = config.cache_path.parent() {
        if let Err(e) = tokio::fs::create_dir_all(parent).await {
            warn!(parent = %parent.display(), error = %e, "cannot create cache parent directory");
        }
    }
    match NodeCache::load_with_projection_upgrade(&config.cache_path).await {
        Ok((cache, upgraded)) => {
            if upgraded {
                // #1203: write the normalized projection back before Core
                // activation/import reads the raw cache bytes, so a legacy
                // fragment-less volume generation cannot trip the import
                // planner with a stale malformed-shape warning. No fragments
                // or capacity are fabricated; only known legacy shapes were
                // normalized by `NodeCache::load`.
                if let Err(error) = cache.save(&config.cache_path).await {
                    // #1203: Core activation reads the raw cache bytes, so a
                    // failed normalization write must fail closed rather than
                    // let Core plan against the stale legacy shape.
                    warn!(
                        path = %config.cache_path.display(),
                        error = %error,
                        "failed to persist upgraded legacy NodeCache projection"
                    );
                    return Err(error);
                }
                info!(
                    path = %config.cache_path.display(),
                    "persisted upgraded legacy NodeCache projection"
                );
            }
            info!(
                node_id = %cache.node_id,
                node_state = %cache.node_state,
                "loaded cache"
            );
            Ok(cache)
        }
        Err(ChvError::NotFound { .. }) => Ok(NodeCache::new(initial_node_id(config))),
        Err(error) => {
            // #1203: never replace an unreadable/malformed cache with a fresh
            // empty one. Starting fresh would silently drop node-local
            // evidence (enrollment identity, observed volume generations,
            // projection fragments) on the next save.
            warn!(
                path = %config.cache_path.display(),
                error = %error,
                "failed to load cache; refusing to start with a fresh cache"
            );
            Err(error)
        }
    }
}

/// ADR-029 §1: `CHV_ALLOW_INSECURE` is a dev-only compile-time escape hatch.
/// A production build refuses it unconditionally; a multi-host deployment
/// refuses it even on a `dev` build, because relaxing the peer-identity
/// requirement on a network listener is exactly the posture the ADR prohibits.
fn refuse_insecure_mode(
    requested: bool,
    dev_build: bool,
    topology: DeploymentTopology,
) -> Result<(), String> {
    if !requested {
        return Ok(());
    }
    if !dev_build {
        return Err(
            "CHV_ALLOW_INSECURE=1 is set but this build does not have the 'dev' Cargo feature. \
             This env var relaxes the enrolled-agent mTLS credential requirement and must never \
             be enabled in production. To use it for local development, rebuild with: \
             cargo build --features dev"
                .to_string(),
        );
    }
    if topology == DeploymentTopology::MultiHost {
        return Err(
            "CHV_ALLOW_INSECURE=1 is refused when deployment.topology = multi-host \
             (ADR-029 §1): the insecure mode relaxes the enrolled-agent mTLS credential \
             requirement and a multi-host node must never run without its peer identity"
                .to_string(),
        );
    }
    Ok(())
}

fn now_unix_ms() -> i64 {
    chv_common::now_unix_ms()
}

/// Resolve the CA the agent uses to verify the control-plane **server**.
///
/// Precedence: the explicitly configured `control_plane_ca_cert_path` always
/// wins, so enrollment can never overwrite it with the node CA
/// (`cache.ca_path`); that cached/enrolled CA is the single-host fallback,
/// and the legacy `ca_cert_path` is the last resort.
fn resolve_control_plane_ca_path(
    config: &AgentConfig,
    cached_ca_path: Option<&str>,
) -> Option<PathBuf> {
    config
        .control_plane_ca_cert_path
        .clone()
        .or_else(|| cached_ca_path.map(PathBuf::from))
        .or_else(|| config.ca_cert_path.clone())
}

async fn resolve_tls_paths(
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
    config: &AgentConfig,
) -> (Option<PathBuf>, Option<PathBuf>, Option<PathBuf>) {
    let cache = cache.lock().await;
    let tls_cert = cache
        .certificate_path
        .as_ref()
        .map(PathBuf::from)
        .or_else(|| config.tls_cert_path.clone());
    let tls_key = cache
        .private_key_path
        .as_ref()
        .map(PathBuf::from)
        .or_else(|| config.tls_key_path.clone());
    let ca_cert = resolve_control_plane_ca_path(config, cache.ca_path.as_deref());
    (tls_cert, tls_key, ca_cert)
}

/// Refuse an explicitly configured listener identity.
///
/// `[agent.grpc]` is only valid on a multi-host node, and enrollment always
/// issues a managed node-server identity. Serving an operator-supplied pair
/// would bypass the control plane's rotation and the default revocation of the
/// managed serial, so there is no supported configuration that needs it.
#[derive(Debug)]
struct ExplicitListenerIdentityOverride;

impl std::fmt::Display for ExplicitListenerIdentityOverride {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "[agent.grpc] cert_path/key_path is not supported: the TCP listener must serve \
             the managed node-server identity issued by the control plane at enrollment and \
             rotated by it (the cached generation under {{runtime_dir}}/identity). An \
             operator-supplied pair would bypass managed rotation and the default revocation \
             of the served certificate. Remove cert_path and key_path from [agent.grpc] and \
             restart the agent; it uses the enrolled node-server identity recorded in the \
             cache and rotates once at startup if that identity is missing."
        )
    }
}

impl std::error::Error for ExplicitListenerIdentityOverride {}

fn refuse_explicit_server_identity_override(
    grpc: Option<&AgentGrpcConfig>,
) -> Result<(), ExplicitListenerIdentityOverride> {
    match grpc {
        Some(grpc) if grpc.cert_path.is_some() || grpc.key_path.is_some() => {
            Err(ExplicitListenerIdentityOverride)
        }
        _ => Ok(()),
    }
}

/// Node-server identity for the TCP listener. Only the managed identity
/// recorded by enrollment (and recovered from a generation) is eligible. The
/// node-client credential is never a fallback, and `[agent].tls_*` is
/// deliberately not consulted: after E01.3 that credential is the
/// `clientAuth`-only node-client identity and must never be served
/// (ADR-029 §3).
async fn resolve_server_identity_paths(
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
) -> Result<(PathBuf, PathBuf), String> {
    let cache = cache.lock().await;
    match (
        cache.server_certificate_path.as_deref(),
        cache.server_private_key_path.as_deref(),
    ) {
        (Some(cert), Some(key)) => Ok((PathBuf::from(cert), PathBuf::from(key))),
        _ => Err(
            "[agent.grpc] requires the managed node-server identity issued at enrollment \
             (the cache records no node-server certificate and private key); complete \
             enrollment or re-enroll — an operator-supplied cert_path/key_path is not \
             supported because the control plane must be able to rotate and revoke the \
             served certificate"
                .to_string(),
        ),
    }
}

/// True when the TCP listener is enabled but no adopted node-server identity is
/// usable on disk.
///
/// A control plane upgraded before its agents has already minted and recorded a
/// `server_certificate_serial` for a keypair this node never adopted. Starting
/// the listener without that identity would leave the store pointing at a
/// certificate nobody holds, so the node must rotate once at startup (§5 of
/// E01.3a). Both cache paths must be present *and* the files must exist;
/// anything else triggers exactly one adoption attempt.
fn needs_server_identity_adoption(grpc: Option<&AgentGrpcConfig>, cache: &NodeCache) -> bool {
    if grpc.is_none() {
        return false;
    }
    let (Some(cert), Some(key)) = (
        cache.server_certificate_path.as_deref(),
        cache.server_private_key_path.as_deref(),
    ) else {
        return true;
    };
    !(Path::new(cert).exists() && Path::new(key).exists())
}

fn cached_identity_paths(cache: &NodeCache) -> Option<IdentityPaths> {
    Some(IdentityPaths {
        generation: None,
        client_certificate: PathBuf::from(cache.certificate_path.as_deref()?),
        client_private_key: PathBuf::from(cache.private_key_path.as_deref()?),
        ca_certificate: PathBuf::from(cache.ca_path.as_deref()?),
        server_certificate: cache.server_certificate_path.as_deref().map(PathBuf::from),
        server_private_key: cache.server_private_key_path.as_deref().map(PathBuf::from),
        node_credential: cache.node_credential_path.as_deref().map(PathBuf::from),
        migration_ca_certificate: cache.migration_ca_path.as_deref().map(PathBuf::from),
        migration_client_certificate: cache
            .migration_client_certificate_path
            .as_deref()
            .map(PathBuf::from),
        migration_client_private_key: cache
            .migration_client_private_key_path
            .as_deref()
            .map(PathBuf::from),
        migration_server_certificate: cache
            .migration_server_certificate_path
            .as_deref()
            .map(PathBuf::from),
        migration_server_private_key: cache
            .migration_server_private_key_path
            .as_deref()
            .map(PathBuf::from),
    })
}

/// Owned public+private migration identity material for one generation.
/// Debug redacts private keys so a logged error can never leak them.
struct MigrationIdentityMaterial {
    ca_certificate: Vec<u8>,
    client_certificate: Vec<u8>,
    client_private_key: Vec<u8>,
    server_certificate: Vec<u8>,
    server_private_key: Vec<u8>,
}

impl std::fmt::Debug for MigrationIdentityMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MigrationIdentityMaterial")
            .field("ca_certificate_len", &self.ca_certificate.len())
            .field("client_certificate_len", &self.client_certificate.len())
            .field("client_private_key", &"<redacted>")
            .field("server_certificate_len", &self.server_certificate.len())
            .field("server_private_key", &"<redacted>")
            .finish()
    }
}

/// Generate fresh migration keypairs/CSRs when the node advertises a
/// migration address and has a node id. No request is sent for a node that
/// does not advertise migration (no `[migration] advertise_address`).
fn migration_request_bundle(
    node_id: &str,
    migration_address: Option<std::net::Ipv4Addr>,
) -> Result<Option<chv_agent_core::migration_tls::MigrationTlsCsrBundle>, String> {
    if migration_address.is_none() || node_id.trim().is_empty() {
        return Ok(None);
    }
    chv_agent_core::migration_tls::generate_migration_tls_csrs(node_id).map(Some)
}

fn migration_request_proto(
    keys: Option<&chv_agent_core::migration_tls::MigrationTlsCsrBundle>,
    migration_address: Option<std::net::Ipv4Addr>,
) -> Option<control_plane_node_api::control_plane_node_api::MigrationIdentityRequest> {
    let (keys, address) = (keys?, migration_address?);
    Some(
        control_plane_node_api::control_plane_node_api::MigrationIdentityRequest {
            client_csr_pem: keys.client_csr_pem.clone(),
            server_csr_pem: keys.server_csr_pem.clone(),
            migration_advertise_addr: address.to_string(),
        },
    )
}

fn migration_material_for_issued(
    issued: Option<&control_plane_node_api::control_plane_node_api::MigrationTlsIdentity>,
    local_keys: Option<&chv_agent_core::migration_tls::MigrationTlsCsrBundle>,
    expected_node_id: &str,
) -> Result<Option<MigrationIdentityMaterial>, String> {
    let Some(issued) = issued else {
        return Ok(None);
    };
    let Some(keys) = local_keys else {
        return Err(
            "control plane returned a migration TLS identity but no local migration keypairs exist              for this request"
                .to_string(),
        );
    };
    if issued.ca_certificate_pem.is_empty()
        || issued.client_certificate_pem.is_empty()
        || issued.server_certificate_pem.is_empty()
    {
        return Err("control plane returned incomplete migration TLS certificates".to_string());
    }
    let material = MigrationIdentityMaterial {
        ca_certificate: issued.ca_certificate_pem.clone(),
        client_certificate: issued.client_certificate_pem.clone(),
        client_private_key: keys.client_key_pem.clone(),
        server_certificate: issued.server_certificate_pem.clone(),
        server_private_key: keys.server_key_pem.clone(),
    };
    chv_agent_core::migration_tls::validate_migration_tls_identity_material(
        &material.ca_certificate,
        &material.client_certificate,
        &material.client_private_key,
        &material.server_certificate,
        &material.server_private_key,
        expected_node_id,
    )?;
    Ok(Some(material))
}

/// Existing migration material from the cache is carried across an old-CP
/// rotation only when it is still valid. Expired/invalid/missing material is
/// dropped so inventory reports `MISSING` and `tcp:` remains refused.
async fn existing_valid_migration_material(
    cache: &NodeCache,
    expected_node_id: &str,
) -> Option<MigrationIdentityMaterial> {
    let paths = cached_migration_tls_paths(cache)?;
    let (inspection, material) =
        chv_agent_core::migration_tls::inspect_migration_tls_paths_with_material(
            &paths,
            expected_node_id,
            now_unix_ms(),
        );
    if inspection.status != chv_common::migration_tls::MigrationTlsStatus::Ready {
        warn!(
            status = %chv_agent_core::migration_tls::migration_tls_status_text(inspection.status),
            "existing migration TLS identity is not valid; dropping it instead of carrying it              across identity rotation"
        );
        return None;
    }
    let material = material?;
    Some(MigrationIdentityMaterial {
        ca_certificate: material.ca_certificate,
        client_certificate: material.client_certificate,
        client_private_key: material.client_private_key,
        server_certificate: material.server_certificate,
        server_private_key: material.server_private_key,
    })
}

fn cached_migration_tls_paths(
    cache: &NodeCache,
) -> Option<chv_agent_core::migration_tls::MigrationIdentityPaths> {
    let ca_certificate = PathBuf::from(cache.migration_ca_path.as_deref()?);
    let client_certificate = PathBuf::from(cache.migration_client_certificate_path.as_deref()?);
    let client_private_key = PathBuf::from(cache.migration_client_private_key_path.as_deref()?);
    let server_certificate = PathBuf::from(cache.migration_server_certificate_path.as_deref()?);
    let server_private_key = PathBuf::from(cache.migration_server_private_key_path.as_deref()?);
    let parent = ca_certificate.parent()?;
    let generation = parent.file_name()?.to_str()?.to_string();
    if !chv_common::migration_tls::is_safe_migration_generation_id(&generation)
        || [
            &client_certificate,
            &client_private_key,
            &server_certificate,
            &server_private_key,
        ]
        .iter()
        .any(|path| path.parent() != Some(parent))
    {
        return None;
    }
    Some(chv_agent_core::migration_tls::MigrationIdentityPaths {
        generation: Some(generation),
        ca_certificate,
        client_certificate,
        client_private_key,
        server_certificate,
        server_private_key,
    })
}

fn server_validation(grpc: Option<&AgentGrpcConfig>) -> Option<ServerValidation<'_>> {
    grpc.map(|grpc| ServerValidation {
        client_ca_path: &grpc.client_ca_path,
        allowed_client_identity: &grpc.allowed_client_identity,
    })
}

/// The node id a recovered identity must name.
///
/// The durable cache record is authoritative once it holds a real id; the
/// configured id seeds a fresh node. If neither is known this returns an empty
/// string, which makes every candidate fail the identity binding and is the
/// intended fail-closed outcome: a certificate for an unknown node is not
/// adopted.
fn expected_identity_node_id(config: &AgentConfig, cache: &NodeCache) -> String {
    let cached = cache.node_id.trim();
    if !cached.is_empty() && cached != "unknown" {
        return cached.to_string();
    }
    config.node_id.trim().to_string()
}

/// Finish an interrupted enrollment, then resolve the ordinary identity.
///
/// This is the production startup sequence. It is one function so the
/// regression tests exercise exactly what `run` performs: the marker is the
/// only trigger for pointerless adoption, and ordinary recovery afterwards
/// considers only `current`/`previous` (plus the legacy cache/layout paths).
async fn recover_startup_identity(config: &AgentConfig, cache: &mut NodeCache) {
    if finalize_enrollment_from_marker(config, cache).await {
        info!("finished an interrupted enrollment from the committed identity generation");
    }
    recover_identity_layout(config, cache).await;
}

/// Resolve and record the newest valid identity before enrollment, adoption,
/// or listener assembly. A pointer-committed generation wins over stale cache
/// paths, and a damaged current generation falls back to the previous one. A
/// legacy flat cache identity remains usable as the last resort. A generation
/// the pointers do not name is never considered here; only
/// [`finalize_enrollment_from_marker`] may adopt one.
///
/// The resolved paths are always persisted when they differ from the cache,
/// including a `generation: None` fallback, so an interrupted cache write
/// cannot make the next startup re-resolve a different identity. This routine
/// never sets `enrollment_complete`: only the durable enrollment marker may
/// finalize an enrollment, otherwise a cache-only delete would never re-enroll.
async fn recover_identity_layout(config: &AgentConfig, cache: &mut NodeCache) {
    let cached = cached_identity_paths(cache);
    let expected_node_id = expected_identity_node_id(config, cache);
    let Some(resolved) = identity::resolve_identity(
        &config.runtime_dir,
        &expected_node_id,
        cached.as_ref(),
        server_validation(config.agent.grpc.as_ref()),
        config.agent.grpc.is_some(),
    )
    .await
    else {
        return;
    };

    let client_certificate = resolved
        .paths
        .client_certificate
        .to_string_lossy()
        .to_string();
    let client_private_key = resolved
        .paths
        .client_private_key
        .to_string_lossy()
        .to_string();
    let ca_certificate = resolved.paths.ca_certificate.to_string_lossy().to_string();
    let server_certificate = resolved
        .paths
        .server_certificate
        .as_ref()
        .map(|path| path.to_string_lossy().to_string());
    let server_private_key = resolved
        .paths
        .server_private_key
        .as_ref()
        .map(|path| path.to_string_lossy().to_string());
    let node_credential_path = resolved
        .paths
        .node_credential
        .as_ref()
        .map(|path| path.to_string_lossy().to_string());

    let changed = cache.certificate_path.as_deref() != Some(client_certificate.as_str())
        || cache.private_key_path.as_deref() != Some(client_private_key.as_str())
        || cache.ca_path.as_deref() != Some(ca_certificate.as_str())
        || (server_certificate.is_some()
            && cache.server_certificate_path.as_deref() != server_certificate.as_deref())
        || (server_private_key.is_some()
            && cache.server_private_key_path.as_deref() != server_private_key.as_deref())
        || cache.node_credential_path.as_deref() != node_credential_path.as_deref()
        || cache.migration_ca_path.as_deref()
            != resolved
                .paths
                .migration_ca_certificate
                .as_ref()
                .map(|path| path.to_string_lossy())
                .as_deref()
        || cache.migration_client_certificate_path.as_deref()
            != resolved
                .paths
                .migration_client_certificate
                .as_ref()
                .map(|path| path.to_string_lossy())
                .as_deref()
        || cache.migration_client_private_key_path.as_deref()
            != resolved
                .paths
                .migration_client_private_key
                .as_ref()
                .map(|path| path.to_string_lossy())
                .as_deref()
        || cache.migration_server_certificate_path.as_deref()
            != resolved
                .paths
                .migration_server_certificate
                .as_ref()
                .map(|path| path.to_string_lossy())
                .as_deref()
        || cache.migration_server_private_key_path.as_deref()
            != resolved
                .paths
                .migration_server_private_key
                .as_ref()
                .map(|path| path.to_string_lossy())
                .as_deref();
    if !changed {
        return;
    }

    let generation = resolved.generation.as_deref();
    match generation {
        Some(generation) => info!(
            generation,
            "recovered the managed node identity generation and rewrote the cache"
        ),
        None => info!(
            "no managed identity generation is usable; rewrote the cache with the resolved \
             cached/legacy fallback paths"
        ),
    }
    record_generation_paths(cache, &resolved.paths);
    if let Err(error) = cache.save(&config.cache_path).await {
        warn!(
            error = %error,
            generation = ?generation,
            "resolved identity is usable but the cache could not be rewritten; the next \
             startup will resolve it again"
        );
    }
}

/// Finish an enrollment that published an identity generation but did not
/// durably save the cache (a crash between the pointer commit and the cache
/// save, a failed cache write, or a crash after the generation rename before
/// the pointer replace).
///
/// The durable marker is the only trigger. The generation must be complete,
/// validated, and carry an `enrollment.json` whose enrollment id **and** node
/// id match the marker; the pointerless window after the generation rename is
/// the deliberate recovery path because the control plane has already consumed
/// the one-time bootstrap token. A pre-existing generation without a marker
/// never finalizes, and an orphaned generation with a mismatched or missing
/// enrollment identity is never adopted. The generation is made `current`
/// before the cache is saved, so the pointer names the identity that the cache
/// records.
///
/// Returns `true` when the cache now records the enrollment. The marker is
/// cleared only after the repoint and that save; any failure leaves it in
/// place for the next startup.
async fn finalize_enrollment_from_marker(config: &AgentConfig, cache: &mut NodeCache) -> bool {
    let Some(intent) = identity::enrollment_intent(&config.runtime_dir).await else {
        return false;
    };
    let Some(adopted) = identity::resolve_enrollment_generation(
        &config.runtime_dir,
        &intent,
        server_validation(config.agent.grpc.as_ref()),
        config.agent.grpc.is_some(),
    )
    .await
    else {
        warn!(
            enrollment_id = %intent.enrollment_id,
            "an enrollment marker exists but no complete, valid generation carries matching \
             enrollment metadata; enrollment must run again"
        );
        return false;
    };
    let generation = adopted.generation.as_str();
    let metadata = &adopted.metadata;
    if cache.node_credential_path.is_some() && adopted.paths.node_credential.is_none() {
        warn!(
            generation,
            enrollment_id = %intent.enrollment_id,
            "the matching enrollment generation has no per-node credential but the cache \
             records one; refusing to finalize a credential downgrade"
        );
        return false;
    }

    // `identity/current` is the commit pointer for serving. A crash between
    // the generation rename and the pointer replace leaves the matching
    // generation pointerless; repoint it before recording the enrollment so
    // startup/rotation cannot select a different generation.
    if let Err(error) = identity::adopt_generation(&config.runtime_dir, generation).await {
        warn!(
            %error,
            generation,
            enrollment_id = %intent.enrollment_id,
            "the matching enrollment generation could not be made current; the marker stays \
             and startup will retry the finalize"
        );
        return false;
    }

    record_generation_paths(cache, &adopted.paths);
    let previously_complete = cache.enrollment_complete;
    cache.set_node_id(metadata.node_id.clone());
    cache.last_certificate_rotation_unix_ms = Some(metadata.issued_unix_ms);
    cache.enrollment_complete = true;
    if let Err(error) = cache.save(&config.cache_path).await {
        warn!(
            error = %error,
            generation,
            enrollment_id = %intent.enrollment_id,
            "the enrollment generation is committed but the cache still cannot be saved; the \
             marker stays and startup will retry the finalize"
        );
        cache.enrollment_complete = previously_complete;
        return false;
    }

    if let Err(error) = identity::prune_generations(&config.runtime_dir, &[generation]).await {
        warn!(%error, "cannot prune older identity generations after enrollment finalize");
    }
    if let Err(error) = identity::clear_enrollment_marker(&config.runtime_dir).await {
        warn!(
            %error,
            enrollment_id = %intent.enrollment_id,
            "cache records the enrollment but the marker could not be cleared; the next \
             startup will finalize the same generation again"
        );
    }
    info!(
        node_id = %metadata.node_id,
        generation,
        client_serial = ?metadata.client_serial,
        server_serial = ?metadata.server_serial,
        "finalized an interrupted enrollment from the committed identity generation"
    );
    true
}

/// Build the inbound agent authentication state from the enrolled identity.
///
/// A present per-node credential is bound to this node/audience and installed
/// with the shared token allowed only in single-host deployments. A missing
/// credential is accepted only for single-host compatibility with a control
/// plane that predates #1054; multi-host fails closed before serving.
async fn build_agent_auth(
    config: &AgentConfig,
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
) -> Result<AgentAuth, ChvError> {
    let credential = load_cached_node_credential(config, cache).await?;
    let multi_host = config.deployment.topology == DeploymentTopology::MultiHost;
    if multi_host && credential.is_none() && !config.security.allow_insecure_agent_auth {
        return Err(ChvError::InvalidArgument {
            field: "node_credential".to_string(),
            reason: "deployment.topology = multi-host requires the per-node agent credential \
                     issued at enrollment (ADR-029 §6); refusing to start without it"
                .to_string(),
        });
    }
    let allow_legacy_token = !multi_host;
    Ok(match credential {
        Some(credential) => AgentAuth::with_node_credential(
            config.effective_agent_auth_token(),
            credential,
            allow_legacy_token,
            config.security.allow_insecure_agent_auth,
            config.security.agent_auth_allowed_peer_uids.clone(),
        ),
        None => AgentAuth::new(
            config.effective_agent_auth_token(),
            config.security.allow_insecure_agent_auth,
            config.security.agent_auth_allowed_peer_uids.clone(),
        ),
    })
}

/// Load and validate the per-node credential recorded by the live identity
/// generation. `Ok(None)` means the generation (or legacy layout) has no
/// credential file, which is only acceptable on the single-host compat path.
async fn load_cached_node_credential(
    config: &AgentConfig,
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
) -> Result<Option<chv_common::NodeAgentCredential>, ChvError> {
    let (path, expected_node_id) = {
        let cache = cache.lock().await;
        (
            cache.node_credential_path.clone(),
            expected_identity_node_id(config, &cache),
        )
    };
    let Some(path) = path else {
        return Ok(None);
    };
    identity::read_runtime_node_credential(&config.runtime_dir, Path::new(&path), &expected_node_id)
        .await
        .map(Some)
        .map_err(|error| ChvError::InvalidArgument {
            field: "node_credential".to_string(),
            reason: format!("{error}; refusing to start or authenticate with it"),
        })
}

/// Update the running server's accepted credential after enrollment/rotation.
/// The previous credential stops authenticating immediately because every
/// `AgentAuth` clone shares the same state.
///
/// Failure fails closed: any load/validation error (or a multi-host
/// deployment with no credential) disables both the old per-node credential
/// and the legacy shared token before returning, so the caller's shutdown for
/// supervisor restart can never leave the superseded credential accepted.
async fn refresh_agent_auth_credential(
    auth: &AgentAuth,
    config: &AgentConfig,
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
) -> Result<(), String> {
    let result = async {
        let credential = load_cached_node_credential(config, cache)
            .await
            .map_err(|error| error.to_string())?;
        if config.deployment.topology == DeploymentTopology::MultiHost
            && credential.is_none()
            && !config.security.allow_insecure_agent_auth
        {
            return Err(
                "deployment.topology = multi-host requires a per-node agent credential \
                 (ADR-029 §6)"
                    .to_string(),
            );
        }
        auth.set_node_credential(credential).map_err(str::to_string)
    }
    .await;
    if result.is_err() {
        if let Err(close_error) = auth.fail_closed() {
            tracing::error!(
                error = %close_error,
                "failed to fail-close agent authentication after credential refresh error"
            );
        }
    }
    result
}

/// Resolve and validate the mTLS material the agent's TCP listener serves.
///
/// Called at startup (fatal on failure) and after every successful applicable
/// certificate rotation (non-fatal on failure: the running listener keeps the
/// old identity). The bundle is parsed before it can be handed to a listener.
async fn load_tcp_listener_config(
    grpc: &AgentGrpcConfig,
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
) -> Result<TcpListenerConfig, String> {
    let (cert_path, key_path) = resolve_server_identity_paths(cache).await?;
    TcpListenerConfig::from_files(
        &cert_path,
        &key_path,
        &grpc.client_ca_path,
        grpc.allowed_client_identity.clone(),
    )
    .await
    .map_err(|e| {
        format!(
            "cannot load the agent gRPC mTLS material (cert {}, key {}, client CA {}): {e}",
            cert_path.display(),
            key_path.display(),
            grpc.client_ca_path.display()
        )
    })
}

/// Read a PEM file used by startup TLS checks. Every failure names the path and
/// role and is fatal: a node must not start with TLS material it cannot use,
/// and it must never fall back to Unix-only in a multi-host deployment.
async fn read_tls_pem(path: &Path, role: &str) -> Result<Vec<u8>, String> {
    tokio::fs::read(path)
        .await
        .map_err(|e| format!("failed to read {role} at {}: {e}", path.display()))
}

/// ADR-029 §3: on a multi-host node the control-plane server CA must not be
/// the enrolled node CA. Any holder of a node certificate could otherwise
/// impersonate the control plane. The file reads and PEM decoding live here;
/// the certificate comparison is the pure [`ensure_ca_bundles_are_distinct`]
/// helper.
async fn ensure_control_plane_ca_is_not_node_ca(
    config: &AgentConfig,
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
) -> Result<(), String> {
    if config.deployment.topology != DeploymentTopology::MultiHost {
        return Ok(());
    }
    let control_plane_ca_path = config.control_plane_ca_cert_path.as_ref().ok_or_else(|| {
        "deployment.topology = multi-host requires control_plane_ca_cert_path (ADR-029 §3)"
            .to_string()
    })?;
    let node_ca_path = {
        let cache = cache.lock().await;
        cache.ca_path.clone()
    };
    // Not enrolled yet: there is no node CA to confuse with the CP CA. The
    // configured anchor is still what the enrollment connection uses.
    let Some(node_ca_path) = node_ca_path else {
        return Ok(());
    };

    let control_plane_pem = read_tls_pem(control_plane_ca_path, "control-plane server CA").await?;
    let node_pem = read_tls_pem(Path::new(&node_ca_path), "enrolled node CA").await?;
    let control_plane_ders =
        all_certificate_ders_from_pem(&control_plane_pem, "control-plane server CA")
            .map_err(|e| format!("{e} (at {})", control_plane_ca_path.display()))?;
    let node_ders = all_certificate_ders_from_pem(&node_pem, "enrolled node CA")
        .map_err(|e| format!("{e} (at {node_ca_path})"))?;
    ensure_ca_bundles_are_distinct(
        &control_plane_ders,
        control_plane_ca_path,
        "control-plane server CA",
        &node_ders,
        Path::new(&node_ca_path),
    )
}

/// Reject any overlap between the configured control-plane CA bundle and the
/// node CA bundle.
///
/// The TLS stack trusts **every** certificate in a PEM bundle, so comparing
/// only the first block is ordering-dependent: a legitimate CA first and the
/// node CA second would pass while the listener trusts the node CA. The whole
/// trust set must be disjoint from the node CA set (ADR-029 §3).
fn ensure_ca_bundles_are_distinct(
    control_plane_ders: &[Vec<u8>],
    control_plane_path: &Path,
    control_plane_role: &str,
    node_ders: &[Vec<u8>],
    node_path: &Path,
) -> Result<(), String> {
    if control_plane_ders
        .iter()
        .any(|control_plane| node_ders.iter().any(|node| node == control_plane))
    {
        return Err(format!(
            "{control_plane_role} at {} includes the enrolled node CA at {}; the \
             {control_plane_role} must not be the node CA (ADR-029 §3). Remove the node CA \
             from the bundle: every certificate in it is trusted",
            control_plane_path.display(),
            node_path.display()
        ));
    }
    Ok(())
}

/// ADR-029 §3: the agent's TCP listener must not trust the enrolled node CA as
/// its **control-plane client CA**. `client_ca_path` verifies the certificate
/// the control plane presents; if it is the node CA, any node certificate
/// holder could authenticate as the control plane.
///
/// The comparison decodes **every** PEM block of each file to DER, because the
/// listener's root store trusts every certificate a bundle contains; checking
/// only the first block would be satisfiable by ordering. A re-encoded PEM for
/// the same certificate is still caught. An unreadable or unparseable file
/// stays fatal: the listener cannot verify peers without it, and startup must
/// say so.
async fn ensure_client_ca_is_not_node_ca(
    grpc: &AgentGrpcConfig,
    config: &AgentConfig,
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
) -> Result<(), String> {
    let node_ca_path = {
        let cache = cache.lock().await;
        cache.ca_path.clone()
    }
    .or_else(|| {
        config
            .ca_cert_path
            .as_ref()
            .map(|path| path.to_string_lossy().to_string())
    });
    // Not enrolled and no configured node CA: there is nothing to confuse with
    // the control-plane client CA yet.
    let Some(node_ca_path) = node_ca_path else {
        return Ok(());
    };
    if grpc.client_ca_path.as_path() == Path::new(&node_ca_path) {
        return Err(format!(
            "[agent.grpc].client_ca_path ({}) is the node CA; a node certificate must never \
             authenticate as the control plane (ADR-029 §3)",
            grpc.client_ca_path.display()
        ));
    }

    let client_ca_pem = read_tls_pem(&grpc.client_ca_path, "[agent.grpc].client_ca_path").await?;
    let node_ca_pem = read_tls_pem(Path::new(&node_ca_path), "enrolled node CA").await?;
    let client_ca_ders = all_certificate_ders_from_pem(&client_ca_pem, "client_ca_path")
        .map_err(|e| format!("{e} (at {})", grpc.client_ca_path.display()))?;
    let node_ders = all_certificate_ders_from_pem(&node_ca_pem, "enrolled node CA")
        .map_err(|e| format!("{e} (at {node_ca_path})"))?;
    ensure_ca_bundles_are_distinct(
        &client_ca_ders,
        &grpc.client_ca_path,
        "client_ca_path",
        &node_ders,
        Path::new(&node_ca_path),
    )
}

/// Core-native cannot persist lease hints in `config.cache_path`: a live
/// NodeCache file trips the native-only activation fence
/// (`StartupError::LegacyCachePresent` / `ActivationProvenance::
/// live_cache_present`) on the next boot. The manager therefore persists its
/// hints in a dedicated sibling file. Only the `VolumeLeaseManager` writes
/// this file, and it does so through `NodeCache::save`'s ordered temp+rename.
fn core_native_lease_hint_path(config: &AgentConfig) -> PathBuf {
    config.cache_path.with_extension("lease-hints.json")
}

/// Load the core-native cache after activation and re-seed the durable lease
/// hints from the dedicated hint file.
///
/// Ordering: `StartupTransaction::activate_native_only` returns the
/// `ActivatedStore` only after `PendingActivatedStore::finish` releases the
/// NodeCache transaction/authority lock, so this load and every later manager
/// save happen strictly after the startup transaction has finished. Core-native
/// writes no other NodeCache file.
async fn load_core_native_cache(
    config: &AgentConfig,
) -> Result<Arc<tokio::sync::Mutex<NodeCache>>, ChvError> {
    let mut cache = load_or_initialize_cache(config).await?;
    let hint_path = core_native_lease_hint_path(config);
    match NodeCache::load(&hint_path).await {
        Ok(saved) => {
            cache.volume_leases = saved.volume_leases;
            // E07 review F1: the enforcement fences are durable too. Restoring
            // only the hints would let the Core journal poller dispatch an
            // accepted start/reboot for a fenced VM on the first boot after a
            // restart (the executor oracle would find no fence and admit it,
            // with no CP authorization check in that path).
            cache.lease_fenced_vms = saved.lease_fenced_vms;
            info!(
                path = %hint_path.display(),
                leases = cache.volume_leases.len(),
                fences = cache.lease_fenced_vms.len(),
                "restored core-native volume lease hints and enforcement fences"
            );
        }
        Err(ChvError::NotFound { .. }) => {}
        Err(error) => {
            warn!(
                path = %hint_path.display(),
                error = %error,
                "failed to load core-native volume lease hints; a restart may not know its committed epochs"
            );
        }
    }
    Ok(Arc::new(tokio::sync::Mutex::new(cache)))
}

/// Build the core-native class-`nfs` lease manager with the same authority,
/// witness, node id and cache plumbing as the legacy/core-managed composition.
async fn core_native_volume_leases(
    config: &AgentConfig,
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
) -> chv_agent_core::VolumeLeaseManager {
    let (tls_cert, tls_key, ca_cert) = resolve_tls_paths(cache, config).await;
    let node_id = cache.lock().await.node_id.clone();
    chv_agent_core::VolumeLeaseManager::new(
        Arc::new(chv_agent_core::ControlPlaneVolumeLease::reconnecting(
            config.control_plane_addr.clone(),
            tls_cert,
            tls_key,
            ca_cert,
        )),
        Arc::new(chv_agent_core::StordLeaseWitness::new(
            config.stord_socket.clone(),
        )),
        node_id,
        cache.clone(),
        Some(core_native_lease_hint_path(config)),
    )
}

fn core_native_resources(
    config: &AgentConfig,
    volume_leases: chv_agent_core::VolumeLeaseManager,
) -> chv_agent_core::resources::AgentResourceController {
    chv_agent_core::resources::AgentResourceController::new(
        config.stord_socket.clone(),
        config.nwd_socket.clone(),
    )
    .with_volume_leases(volume_leases)
}

async fn connect_control_plane(
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
    config: &AgentConfig,
) -> Result<ControlPlaneClient, ChvError> {
    let (tls_cert, tls_key, ca_cert) = resolve_tls_paths(cache, config).await;
    ControlPlaneClient::new(
        &config.control_plane_addr,
        tls_cert.as_deref(),
        tls_key.as_deref(),
        ca_cert.as_deref(),
    )
    .await
}

async fn connect_enrollment_client(
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
    config: &AgentConfig,
) -> Result<EnrollmentClient, ChvError> {
    let (tls_cert, tls_key, ca_cert) = resolve_tls_paths(cache, config).await;
    EnrollmentClient::connect_with_tls(
        &config.control_plane_addr,
        tls_cert.as_deref(),
        tls_key.as_deref(),
        ca_cert.as_deref(),
    )
    .await
}

/// Whether an enrollment attempt is still useful.
///
/// The durable cache marker is authoritative: once enrollment is complete a
/// retry would only consume a second (already unavailable) bootstrap token,
/// and without a readable token there is nothing to consume at all.
fn should_attempt_enrollment(enrollment_complete: bool, token_readable: bool) -> bool {
    !enrollment_complete && token_readable
}

/// Cheap readiness probe for the one-time bootstrap token.
///
/// Contents are read by each attempt; retries only need to know whether a
/// token is configured and openable. Distinguishing missing from
/// permission/I-O failures lets startup report the original diagnostic once
/// instead of silently treating every failure as "no token".
enum BootstrapTokenState {
    NotConfigured,
    Missing,
    Unreadable(std::io::Error),
    Readable,
}

impl BootstrapTokenState {
    fn is_readable(&self) -> bool {
        matches!(self, Self::Readable)
    }
}

async fn bootstrap_token_state(config: &AgentConfig) -> BootstrapTokenState {
    let Some(path) = config.bootstrap_token_path.as_ref() else {
        return BootstrapTokenState::NotConfigured;
    };
    match tokio::fs::File::open(path).await {
        Ok(_) => BootstrapTokenState::Readable,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => BootstrapTokenState::Missing,
        Err(error) => BootstrapTokenState::Unreadable(error),
    }
}

async fn bootstrap_token_readable(config: &AgentConfig) -> bool {
    bootstrap_token_state(config).await.is_readable()
}

/// Result of a bounded enrollment attempt sequence.
#[derive(Debug, Default, PartialEq, Eq)]
struct EnrollmentRetryOutcome {
    /// The cache recorded the enrolled identity; the sequence stopped early.
    completed: bool,
    /// Number of `attempt` calls actually made (zero when ineligible).
    attempts: usize,
}

/// Run a bounded enrollment attempt sequence.
///
/// `should_attempt` is evaluated before every attempt, so enrollment that was
/// finalized elsewhere (or a token that disappeared) stops the loop without
/// dialing. `attempt` returns true only when enrollment is durable. `delays`
/// has one entry per *retry*: the first attempt is immediate, then
/// `delays[0]` precedes attempt two, and so on. An empty schedule therefore
/// means exactly one attempt.
async fn run_enrollment_retries<S, SFut, A, AFut>(
    delays: &[Duration],
    mut should_attempt: S,
    mut attempt: A,
) -> EnrollmentRetryOutcome
where
    S: FnMut() -> SFut,
    SFut: std::future::Future<Output = bool>,
    A: FnMut() -> AFut,
    AFut: std::future::Future<Output = bool>,
{
    let mut outcome = EnrollmentRetryOutcome::default();
    for index in 0..=delays.len() {
        if index > 0 {
            let delay = delays[index - 1];
            info!(
                attempt = index + 1,
                delay_secs = delay.as_secs(),
                "waiting before the next enrollment attempt"
            );
            tokio::time::sleep(delay).await;
        }
        if !should_attempt().await {
            break;
        }
        outcome.attempts += 1;
        if attempt().await {
            outcome.completed = true;
            break;
        }
    }
    outcome
}

/// One enrollment attempt: read the one-time bootstrap token and enroll with
/// the control plane.
///
/// The token is passed only to `EnrollNode`. A failed dial leaves it usable,
/// but a control plane consumes it before minting, so an RPC failure after
/// consumption (including a lost response) spends it; retries cannot recover
/// that case. Returns `true` only when the issued identity and the cache
/// record are durable.
async fn attempt_enrollment(
    config: &AgentConfig,
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
    stord_backend: &StordBackendInfo,
    nfs_prober: &chv_agent_core::NfsProber,
) -> bool {
    let Some(token_path) = &config.bootstrap_token_path else {
        return false;
    };
    let token = match tokio::fs::read_to_string(token_path).await {
        Ok(token) => token,
        Err(e) => {
            warn!(error = %e, path = %token_path.display(), "failed to read bootstrap token");
            return false;
        }
    };
    let token = token.trim();

    let (node_id, tls_cert, tls_key, ca_cert) = {
        let cache = cache.lock().await;
        (
            cache.node_id.clone(),
            cache
                .certificate_path
                .as_ref()
                .map(PathBuf::from)
                .or_else(|| config.tls_cert_path.clone()),
            cache
                .private_key_path
                .as_ref()
                .map(PathBuf::from)
                .or_else(|| config.tls_key_path.clone()),
            resolve_control_plane_ca_path(config, cache.ca_path.as_deref()),
        )
    };

    let migration_address = parsed_migration_advertise_addr(config);
    let migration_keys = match migration_request_bundle(&node_id, migration_address) {
        Ok(bundle) => bundle,
        Err(error) => {
            warn!(error = %error, "cannot generate migration TLS CSRs for enrollment");
            return false;
        }
    };
    let migration_request = migration_request_proto(migration_keys.as_ref(), migration_address);
    let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .unwrap_or_else(|_| "unknown".to_string())
        .trim()
        .to_string();
    let reporter = InventoryReporter::new(&node_id, &hostname)
        .with_stord_backend(stord_backend.clone())
        .with_authority_mode(config.authority_mode.clone())
        .with_agent_grpc(config.agent.grpc.clone())
        .with_network_features(config.network.clone())
        .with_compute_reservation_support(true)
        .with_console_rpc_available(config.console_rpc_available())
        .with_migration_advertise_addr(migration_address);
    // Best-effort fabric identity (ADR-021): nwd may not be up yet during
    // enrollment; the empty identity is reported then and re-sent on the
    // periodic inventory cycle once nwd is reachable. The NFS probe is also
    // best-effort (E07.1c) and is re-probed on the next inventory cycle. Run
    // both concurrently under one cap so a slow nwd or hung mount cannot make
    // an enrollment attempt (or the six-attempt startup budget) unbounded.
    let inventory_probes = tokio::time::timeout(ENROLLMENT_INVENTORY_TIMEOUT, async {
        tokio::join!(
            chv_agent_core::inventory::fetch_fabric_identity(&config.nwd_socket),
            chv_agent_core::nfs_advertisement::probe_for_inventory(
                &config.storage.nfs,
                &stord_backend.backend_class,
                nfs_prober,
            ),
        )
    })
    .await;
    let (fabric_identity, nfs_report) = match inventory_probes {
        Ok(facts) => facts,
        Err(_) => {
            warn!(
                timeout_secs = ENROLLMENT_INVENTORY_TIMEOUT.as_secs(),
                "timed out collecting enrollment inventory; reporting without fabric/NFS facts \
                 (the periodic inventory loop will retry)"
            );
            (chv_agent_core::inventory::FabricIdentity::default(), None)
        }
    };
    let inventory =
        reporter.build_inventory_with_nfs_and_fabric_identity(fabric_identity, nfs_report.as_ref());
    let versions = reporter.build_versions();

    let connect = tokio::time::timeout(
        CONTROL_PLANE_CONNECT_TIMEOUT,
        EnrollmentClient::connect_with_tls(
            &config.control_plane_addr,
            tls_cert.as_deref(),
            tls_key.as_deref(),
            ca_cert.as_deref(),
        ),
    )
    .await;
    let mut client = match connect {
        Ok(Ok(client)) => client,
        Ok(Err(e)) => {
            warn!(error = %e, "failed to connect to enrollment endpoint");
            return false;
        }
        Err(_) => {
            warn!(
                timeout_secs = CONTROL_PLANE_CONNECT_TIMEOUT.as_secs(),
                "timed out connecting to enrollment endpoint"
            );
            return false;
        }
    };

    let enrolled = tokio::time::timeout(
        ENROLLMENT_RPC_TIMEOUT,
        client.enroll_node(token, inventory, versions, migration_request),
    )
    .await;
    match enrolled {
        Ok(Ok(resp)) => {
            let persisted = {
                let mut cache = cache.lock().await;
                persist_enrollment_material_with_local_migration_keys(
                    config,
                    &mut cache,
                    &resp,
                    migration_keys.as_ref(),
                    StageHooks::default(),
                )
                .await
            };
            // Report from a snapshot so the bootstrap-result RPC does not
            // hold the cache lock across the network. The report is
            // best-effort; a deadline only skips the success/failure row.
            let cache_snapshot = cache.lock().await.clone();
            if tokio::time::timeout(
                ENROLLMENT_RPC_TIMEOUT,
                report_enrollment_result(config, &cache_snapshot, &resp, persisted),
            )
            .await
            .is_err()
            {
                warn!(
                    timeout_secs = ENROLLMENT_RPC_TIMEOUT.as_secs(),
                    "timed out reporting bootstrap result"
                );
            }
            persisted
        }
        Ok(Err(e)) => {
            warn!(error = %e, "enrollment failed");
            false
        }
        Err(_) => {
            warn!(
                timeout_secs = ENROLLMENT_RPC_TIMEOUT.as_secs(),
                "enrollment RPC timed out"
            );
            false
        }
    }
}

/// Per-connection guard for the late-enrollment path.
///
/// `connection_generation` comes from [`ConnectivityTracker`], which advances
/// on every actual transition into or out of `Connected` — including a failure
/// and reconnect that both happen inside one send call. An attempt is allowed
/// once per generation, so a failed attempt is not repeated every 5 s on the
/// same connection, while an actual reconnect always re-arms it.
#[derive(Debug, Default)]
struct LateEnrollmentState {
    checked_generation: Option<u64>,
}

impl LateEnrollmentState {
    fn needs_attempt(&self, generation: u64, connected: bool, enrollment_complete: bool) -> bool {
        connected && !enrollment_complete && self.checked_generation != Some(generation)
    }

    fn mark_checked(&mut self, generation: u64) {
        self.checked_generation = Some(generation);
    }
}

/// Result of a background late-enrollment attempt.
#[derive(Debug)]
struct LateEnrollmentTaskResult {
    outcome: EnrollmentRetryOutcome,
    connection_generation: u64,
}

/// A late-enrollment task plus its hard-deadline start time.
struct LateEnrollmentTask {
    handle: tokio::task::JoinHandle<LateEnrollmentTaskResult>,
    started_at: tokio::time::Instant,
}

impl LateEnrollmentTask {
    fn new(handle: tokio::task::JoinHandle<LateEnrollmentTaskResult>) -> Self {
        Self {
            handle,
            started_at: tokio::time::Instant::now(),
        }
    }

    fn is_finished(&self) -> bool {
        self.handle.is_finished()
    }

    fn expired(&self, timeout: Duration) -> bool {
        self.started_at.elapsed() >= timeout
    }

    async fn join(self) -> Result<LateEnrollmentTaskResult, tokio::task::JoinError> {
        self.handle.await
    }

    /// Cancel the task and wait for it to drop before another identity writer
    /// (certificate rotation) is allowed to run.
    async fn abort_and_join(self) -> Result<LateEnrollmentTaskResult, tokio::task::JoinError> {
        self.handle.abort();
        self.handle.await
    }
}

/// Result of polling the background late-enrollment task.
enum LateEnrollmentPoll {
    Pending,
    Finished(Result<LateEnrollmentTaskResult, tokio::task::JoinError>),
    TimedOut(Result<LateEnrollmentTaskResult, tokio::task::JoinError>),
}

/// Consume a finished late-enrollment task, or abort and join one that has
/// exceeded its hard deadline. An unfinished task is left in place.
async fn poll_late_enrollment_task(
    task: &mut Option<LateEnrollmentTask>,
    timeout: Duration,
) -> LateEnrollmentPoll {
    let Some(inflight) = task.take() else {
        return LateEnrollmentPoll::Pending;
    };
    if inflight.is_finished() {
        return LateEnrollmentPoll::Finished(inflight.join().await);
    }
    if inflight.expired(timeout) {
        return LateEnrollmentPoll::TimedOut(inflight.abort_and_join().await);
    }
    *task = Some(inflight);
    LateEnrollmentPoll::Pending
}

/// Run the late-enrollment attempt in the background.
///
/// The main loop must keep polling the fatality watchdog and signals while an
/// `EnrollNode` is in flight; awaiting this inline could suspend both for the
/// full inventory/dial/RPC budget. The caller allows at most one task at a
/// time, awaits only finished handles, and aborts+joins a task that exceeds
/// [`LATE_ENROLLMENT_TASK_TIMEOUT`], so finishing a tick never cancels an
/// in-flight enrollment but a wedge cannot suppress rotation forever. The
/// returned task carries its start time so the main loop can enforce that
/// per-task hard deadline.
fn spawn_late_enrollment(
    config: AgentConfig,
    cache: Arc<tokio::sync::Mutex<NodeCache>>,
    stord_backend: StordBackendInfo,
    nfs_prober: Arc<chv_agent_core::NfsProber>,
    connection_generation: u64,
) -> LateEnrollmentTask {
    let handle = tokio::spawn(async move {
        let outcome = run_enrollment_retries(
            &[],
            || async {
                let enrollment_complete = cache.lock().await.enrollment_complete;
                should_attempt_enrollment(
                    enrollment_complete,
                    bootstrap_token_readable(&config).await,
                )
            },
            || attempt_enrollment(&config, &cache, &stord_backend, &nfs_prober),
        )
        .await;
        LateEnrollmentTaskResult {
            outcome,
            connection_generation,
        }
    });
    LateEnrollmentTask::new(handle)
}

/// Apply the state changes that follow a successful late enrollment.
///
/// The TCP listener is assembled once before the main loop and would otherwise
/// keep the identity it started with. Re-run the post-enrollment mTLS
/// requirement and the listener CA invariants (the node CA did not exist at
/// startup if enrollment was still pending), then publish the newly enrolled
/// node-server identity through the same reload channel certificate rotation
/// uses. With `[agent.grpc]` configured and no node-server identity at all,
/// startup is fatal long before this runs, so the Unix-only listener is the
/// normal late-enrollment path; it already reads the shared cache per request.
async fn apply_late_enrollment_state(
    config: &AgentConfig,
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
    tls_reload_tx: Option<&tokio::sync::watch::Sender<TcpListenerConfig>>,
) -> Result<(), String> {
    enforce_enrolled_agent_tls(cache).await?;
    enforce_listener_ca_invariants(config, cache).await?;
    if let Some(grpc) = config.agent.grpc.as_ref() {
        match load_tcp_listener_config(grpc, cache).await {
            Ok(tls) => {
                if let Some(tx) = tls_reload_tx {
                    if tx.send(tls).is_err() {
                        warn!(
                            "TCP listener reload receiver is gone; the late-enrolled identity \
                             applies on restart"
                        );
                    }
                }
            }
            Err(error) => {
                warn!(
                    error = %error,
                    "late-enrolled node-server identity failed validation; continuing to serve \
                     the previous identity"
                );
            }
        }
    }
    Ok(())
}

/// Enforce the mTLS credential requirement after enrollment (unless dev mode).
///
/// Run after startup enrollment and again after a late enrollment: a cache
/// that claims enrollment without all three client paths cannot authenticate
/// control-plane calls, so it is a fatal configuration state rather than a
/// warning.
async fn enforce_enrolled_agent_tls(
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
) -> Result<(), String> {
    let allow_insecure = std::env::var("CHV_ALLOW_INSECURE")
        .map(|v| v == "1")
        .unwrap_or(false);
    if allow_insecure {
        return Ok(());
    }
    let cache = cache.lock().await;
    if !cache.enrollment_complete {
        return Ok(());
    }
    let has_certs = cache.certificate_path.is_some()
        && cache.private_key_path.is_some()
        && cache.ca_path.is_some();
    if !has_certs {
        return Err(
            "mTLS required: agent is enrolled but TLS credentials are missing. Set CHV_ALLOW_INSECURE=1 for dev"
                .to_string(),
        );
    }
    Ok(())
}

/// Re-check the listener CA invariants after a late enrollment.
///
/// Startup skips these checks when the cache has no node CA yet; a later
/// enrollment creates one, so the comparison must run again before the
/// listener is handed the new identity.
async fn enforce_listener_ca_invariants(
    config: &AgentConfig,
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
) -> Result<(), String> {
    ensure_control_plane_ca_is_not_node_ca(config, cache).await?;
    if let Some(grpc) = config.agent.grpc.as_ref() {
        ensure_client_ca_is_not_node_ca(grpc, config, cache).await?;
    }
    Ok(())
}

fn bootstrap_result_meta(
    node_id: &str,
) -> control_plane_node_api::control_plane_node_api::RequestMeta {
    control_plane_node_api::control_plane_node_api::RequestMeta {
        operation_id: format!("bootstrap-result-{node_id}"),
        requested_by: "agent".to_string(),
        target_node_id: node_id.to_string(),
        desired_state_version: String::new(),
        request_unix_ms: now_unix_ms(),
    }
}

/// Persist the newly issued identities as one validated generation and record
/// it in the NodeCache.
///
/// Enrollment uses exactly the rotation machinery: a durable "in progress"
/// marker is written first, the client/server/CA material is staged,
/// validated, renamed into a generation, and published by the atomic
/// `identity/current` pointer replace. The cache is saved only after that
/// commit; the marker is cleared only after the cache is durable. A crash at
/// any boundary leaves enough state for startup to finish the enrollment
/// instead of consuming a second (unavailable) bootstrap token.
///
/// Returns `true` only when the generation and the NodeCache record are both
/// durable. A failure after the pointer commit keeps the committed generation
/// (it is authoritative) and leaves the marker for startup to finalize.
#[cfg(test)]
async fn persist_enrollment_material(
    config: &AgentConfig,
    cache: &mut NodeCache,
    issued: &BootstrapResponse,
) -> bool {
    persist_enrollment_material_with_hooks(config, cache, issued, StageHooks::default()).await
}

#[cfg(test)]
async fn persist_enrollment_material_with_hooks(
    config: &AgentConfig,
    cache: &mut NodeCache,
    issued: &BootstrapResponse,
    hooks: StageHooks,
) -> bool {
    persist_enrollment_material_inner(config, cache, issued, None, hooks).await
}

async fn persist_enrollment_material_with_local_migration_keys(
    config: &AgentConfig,
    cache: &mut NodeCache,
    issued: &BootstrapResponse,
    local_migration_keys: Option<&chv_agent_core::migration_tls::MigrationTlsCsrBundle>,
    hooks: StageHooks,
) -> bool {
    persist_enrollment_material_inner(config, cache, issued, local_migration_keys, hooks).await
}

async fn persist_enrollment_material_inner(
    config: &AgentConfig,
    cache: &mut NodeCache,
    issued: &BootstrapResponse,
    local_migration_keys: Option<&chv_agent_core::migration_tls::MigrationTlsCsrBundle>,
    hooks: StageHooks,
) -> bool {
    if let Err(e) = tokio::fs::create_dir_all(&config.runtime_dir).await {
        warn!(error = %e, "failed to create runtime dir");
        return false;
    }

    let client_serial = match chv_agent_core::tls::certificate_serial_from_pem(
        &issued.certificate_pem,
        "issued node-client certificate",
    ) {
        Ok(serial) => serial,
        Err(error) => {
            warn!(%error, "cannot read the serial of the issued node-client certificate");
            return false;
        }
    };
    // Older control planes return no node-server identity. Keep any existing
    // server pair inside the new generation rather than clearing an identity
    // this node may already serve.
    let issued_server = server_identity_present(
        &issued.server_certificate_pem,
        &issued.server_private_key_pem,
    );
    let server_serial = if issued_server {
        match chv_agent_core::tls::certificate_serial_from_pem(
            &issued.server_certificate_pem,
            "issued node-server certificate",
        ) {
            Ok(serial) => Some(serial),
            Err(error) => {
                warn!(%error, "cannot read the serial of the issued node-server certificate");
                return false;
            }
        }
    } else {
        None
    };
    let existing_server = if issued_server {
        None
    } else {
        existing_server_material(cache).await
    };
    let server_material = if issued_server {
        Some((
            issued.server_certificate_pem.as_slice(),
            issued.server_private_key_pem.as_slice(),
        ))
    } else {
        existing_server
            .as_ref()
            .map(|(certificate, private_key)| (certificate.as_slice(), private_key.as_slice()))
    };
    if config.agent.grpc.is_some() && server_material.is_none() {
        warn!(
            "the control plane returned no node-server identity and the cache has no usable \
             node-server pair; refusing to publish an enrollment generation that cannot serve \
             the configured TCP listener"
        );
        return false;
    }

    // Older control planes omit the per-node credential from enrollment too.
    // Never downgrade an adopted credential by dropping it; carry it into the
    // new generation only when it is bound to the node being enrolled.
    let node_credential = if let Some(credential) = issued.node_credential.as_ref() {
        if credential.node_id != issued.node_id
            || credential.audience != chv_common::node_agent_audience(&issued.node_id)
            || credential.credential_id.trim().is_empty()
            || credential.secret.trim().is_empty()
            || credential.epoch == 0
        {
            warn!(
                node_id = %issued.node_id,
                credential_id = %credential.credential_id,
                "control plane returned a node credential that is not bound to this node; \
                 refusing to persist the enrollment"
            );
            return false;
        }
        Some(credential.clone())
    } else if let Some(path) = cache.node_credential_path.as_deref() {
        if expected_identity_node_id(config, cache) != issued.node_id {
            warn!(
                node_id = %issued.node_id,
                "existing recorded node credential belongs to a different node id; refusing to \
                 enroll without a credential (would downgrade to the legacy path)"
            );
            return false;
        }
        match identity::read_runtime_node_credential(
            &config.runtime_dir,
            Path::new(path),
            &issued.node_id,
        )
        .await
        {
            Ok(credential) => Some(credential),
            Err(error) => {
                warn!(
                    error = %error,
                    path,
                    "existing recorded node credential is unusable; refusing to persist an \
                     enrollment generation without it (would downgrade)"
                );
                return false;
            }
        }
    } else {
        None
    };
    if node_credential.is_none()
        && config.deployment.topology == DeploymentTopology::MultiHost
        && !config.security.allow_insecure_agent_auth
    {
        warn!(
            node_id = %issued.node_id,
            "multi-host enrollment requires a per-node agent credential (ADR-029 §6); refusing \
             to persist a credential-less enrollment"
        );
        return false;
    }

    let migration_material = match migration_material_for_issued(
        issued.migration_tls.as_ref(),
        local_migration_keys,
        &issued.node_id,
    ) {
        Ok(Some(material)) => Some(material),
        Ok(None) => existing_valid_migration_material(cache, &issued.node_id).await,
        Err(error) => {
            warn!(
                error = %error,
                node_id = %issued.node_id,
                "control plane returned invalid migration TLS identity material; refusing to \
                 publish the enrollment"
            );
            return false;
        }
    };

    let now = now_unix_ms();
    let intent =
        identity::EnrollmentIntent::new(issued.node_id.clone(), Some(client_serial.clone()), now);
    if let Err(error) = identity::begin_enrollment(&config.runtime_dir, &intent).await {
        warn!(%error, "cannot record the durable enrollment intent; refusing to enroll");
        return false;
    }

    let metadata = identity::EnrollmentMetadata {
        schema: identity::EnrollmentMetadata::SCHEMA,
        enrollment_id: intent.enrollment_id.clone(),
        node_id: issued.node_id.clone(),
        client_serial: Some(client_serial),
        server_serial,
        issued_unix_ms: now,
    };
    let material = GenerationMaterial {
        client_certificate: &issued.certificate_pem,
        client_private_key: &issued.private_key_pem,
        ca_certificate: &issued.ca_pem,
        server_certificate: server_material.map(|(certificate, _)| certificate),
        server_private_key: server_material.map(|(_, private_key)| private_key),
        enrollment: Some(&metadata),
        node_credential: node_credential.as_ref(),
        migration_ca_certificate: migration_material
            .as_ref()
            .map(|material| material.ca_certificate.as_slice()),
        migration_client_certificate: migration_material
            .as_ref()
            .map(|material| material.client_certificate.as_slice()),
        migration_client_private_key: migration_material
            .as_ref()
            .map(|material| material.client_private_key.as_slice()),
        migration_server_certificate: migration_material
            .as_ref()
            .map(|material| material.server_certificate.as_slice()),
        migration_server_private_key: migration_material
            .as_ref()
            .map(|material| material.server_private_key.as_slice()),
    };
    let published = match identity::publish_generation(
        &config.runtime_dir,
        material,
        server_validation(config.agent.grpc.as_ref()),
        hooks,
    )
    .await
    {
        Ok(published) => published,
        Err(error) => {
            warn!(
                %error,
                enrollment_id = %intent.enrollment_id,
                "failed to publish the enrollment identity generation; the durable marker \
                 remains and startup retries enrollment if no generation was committed"
            );
            return false;
        }
    };

    record_generation_paths(cache, &published.paths);
    cache.set_node_id(issued.node_id.clone());
    cache.last_certificate_rotation_unix_ms = Some(now);
    cache.enrollment_complete = true;
    if let Err(e) = cache.save(&config.cache_path).await {
        // The generation is committed and authoritative, but the cache does
        // not record it. The marker stays: startup finalizes the cache from
        // the generation's enrollment.json instead of re-enrolling.
        warn!(
            error = %e,
            generation = %published.generation,
            enrollment_id = %intent.enrollment_id,
            "committed the enrollment generation but failed to save the cache; startup will \
             finalize the enrollment from the durable generation"
        );
        cache.enrollment_complete = false;
        return false;
    }

    // Only after the cache is durable may old generations and the marker be
    // removed.
    if let Err(error) =
        identity::prune_generations(&config.runtime_dir, &[published.generation.as_str()]).await
    {
        warn!(%error, "cannot prune older identity generations after enrollment");
    }
    if let Err(error) = identity::clear_enrollment_marker(&config.runtime_dir).await {
        warn!(
            %error,
            enrollment_id = %intent.enrollment_id,
            "enrollment is durable but the in-progress marker could not be cleared; startup \
             will finalize the same generation again"
        );
    }
    info!(
        node_id = %issued.node_id,
        generation = %published.generation,
        "enrollment complete"
    );
    true
}

/// Mark a generation's paths in the cache. Both server paths are written
/// together or neither is, so a half-pair can never be recorded.
fn record_generation_paths(cache: &mut NodeCache, paths: &IdentityPaths) {
    cache.certificate_path = Some(paths.client_certificate.to_string_lossy().to_string());
    cache.private_key_path = Some(paths.client_private_key.to_string_lossy().to_string());
    cache.ca_path = Some(paths.ca_certificate.to_string_lossy().to_string());
    if let (Some(certificate), Some(private_key)) = (
        paths.server_certificate.as_ref(),
        paths.server_private_key.as_ref(),
    ) {
        cache.server_certificate_path = Some(certificate.to_string_lossy().to_string());
        cache.server_private_key_path = Some(private_key.to_string_lossy().to_string());
    }
    cache.node_credential_path = paths
        .node_credential
        .as_ref()
        .map(|path| path.to_string_lossy().to_string());
    cache.migration_ca_path = paths
        .migration_ca_certificate
        .as_ref()
        .map(|path| path.to_string_lossy().to_string());
    cache.migration_client_certificate_path = paths
        .migration_client_certificate
        .as_ref()
        .map(|path| path.to_string_lossy().to_string());
    cache.migration_client_private_key_path = paths
        .migration_client_private_key
        .as_ref()
        .map(|path| path.to_string_lossy().to_string());
    cache.migration_server_certificate_path = paths
        .migration_server_certificate
        .as_ref()
        .map(|path| path.to_string_lossy().to_string());
    cache.migration_server_private_key_path = paths
        .migration_server_private_key
        .as_ref()
        .map(|path| path.to_string_lossy().to_string());
}

/// Warn once and return `false` when the control plane returned no node-server
/// identity (an older control plane, or a malformed empty half-pair). Callers
/// then keep whatever node-server identity the node already holds.
fn server_identity_present(certificate_pem: &[u8], private_key_pem: &[u8]) -> bool {
    if certificate_pem.is_empty() || private_key_pem.is_empty() {
        warn!(
            "control plane returned no node-server identity; keeping the existing \
             node-server certificate and private key"
        );
        return false;
    }
    true
}

#[derive(Debug, Clone)]
struct RotationOutcome {
    generation: String,
    server_paths: Option<(PathBuf, PathBuf)>,
    migration_tls_paths: Option<chv_agent_core::migration_tls::MigrationIdentityPaths>,
}

async fn existing_server_material(cache: &NodeCache) -> Option<(Vec<u8>, Vec<u8>)> {
    let certificate = cache.server_certificate_path.as_deref()?;
    let private_key = cache.server_private_key_path.as_deref()?;
    match (
        tokio::fs::read(certificate).await,
        tokio::fs::read(private_key).await,
    ) {
        (Ok(certificate), Ok(private_key)) => Some((certificate, private_key)),
        _ => None,
    }
}

/// Persist a rotation as one validated generation and commit it with the
/// `identity/current` pointer. The cache is updated only after that commit.
///
/// The committed pointer is authoritative. If the cache save fails after the
/// commit, the process keeps the newly validated generation (rolling the
/// pointer back would make the running listener and the durable identity
/// disagree) and the next startup repairs the cache from the pointer. That
/// repair is logged as a warning; the rotation itself is not reported as a
/// failure because the new identity is already live and valid.
#[cfg(test)]
async fn apply_rotation(
    config: &AgentConfig,
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
    rotated: &RotatedCertificate,
    hooks: StageHooks,
) -> Result<RotationOutcome, String> {
    apply_rotation_inner(config, cache, rotated, None, hooks).await
}

async fn apply_rotation_with_migration_keys(
    config: &AgentConfig,
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
    rotated: &RotatedCertificate,
    local_migration_keys: Option<&chv_agent_core::migration_tls::MigrationTlsCsrBundle>,
    hooks: StageHooks,
) -> Result<RotationOutcome, String> {
    apply_rotation_inner(config, cache, rotated, local_migration_keys, hooks).await
}

async fn apply_rotation_inner(
    config: &AgentConfig,
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
    rotated: &RotatedCertificate,
    local_migration_keys: Option<&chv_agent_core::migration_tls::MigrationTlsCsrBundle>,
    hooks: StageHooks,
) -> Result<RotationOutcome, String> {
    let snapshot = cache.lock().await.clone();
    if snapshot.certificate_path.is_none()
        || snapshot.private_key_path.is_none()
        || snapshot.ca_path.is_none()
    {
        return Err("cache records no node-client certificate/key/CA path".to_string());
    }

    let server_material = if server_identity_present(
        &rotated.server_certificate_pem,
        &rotated.server_private_key_pem,
    ) {
        Some((
            rotated.server_certificate_pem.clone(),
            rotated.server_private_key_pem.clone(),
        ))
    } else {
        existing_server_material(&snapshot).await
    };
    if config.agent.grpc.is_some() && server_material.is_none() {
        return Err(
            "the control plane returned no node-server identity and the cache has no usable \
             node-server pair; refusing to replace the listener identity with an incomplete \
             generation"
                .to_string(),
        );
    }

    // A rotation response from a #1054 control plane carries the fresh
    // per-node credential. An older control plane omits it; keep the existing
    // generation's credential (if any) rather than silently downgrading. A
    // recorded credential whose file is missing is an error, never a legacy
    // fallback.
    let node_credential = match rotated.node_credential.as_ref() {
        Some(credential) => {
            let expected_node_id = expected_identity_node_id(config, &snapshot);
            if credential.node_id != expected_node_id
                || credential.audience != chv_common::node_agent_audience(&expected_node_id)
                || credential.credential_id.trim().is_empty()
                || credential.secret.trim().is_empty()
                || credential.epoch == 0
            {
                return Err(format!(
                    "control plane returned a node credential for node {:?} / audience {:?} \
                     that does not match this node {:?}; refusing the rotation",
                    credential.node_id, credential.audience, expected_node_id
                ));
            }
            Some(credential.clone())
        }
        None => match snapshot.node_credential_path.as_deref() {
            Some(path) => {
                let expected_node_id = expected_identity_node_id(config, &snapshot);
                Some(
                    identity::read_runtime_node_credential(
                        &config.runtime_dir,
                        Path::new(path),
                        &expected_node_id,
                    )
                    .await
                    .map_err(|error| {
                        format!(
                            "existing node credential at {} is unusable; refusing the rotation \
                             without downgrading: {error}",
                            path
                        )
                    })?,
                )
            }
            None => None,
        },
    };
    if node_credential.is_none()
        && config.deployment.topology == DeploymentTopology::MultiHost
        && !config.security.allow_insecure_agent_auth
    {
        return Err(
            "deployment.topology = multi-host requires a per-node agent credential; refusing a \
             rotation response without one (ADR-029 §6)"
                .to_string(),
        );
    }
    let expected_node_id = expected_identity_node_id(config, &snapshot);
    let migration_material = match rotated.migration_tls.as_ref() {
        Some(_) => migration_material_for_issued(
            rotated.migration_tls.as_ref(),
            local_migration_keys,
            &expected_node_id,
        )
        .map_err(|error| {
            format!("control plane returned invalid migration TLS identity material: {error}")
        })?,
        None => existing_valid_migration_material(&snapshot, &expected_node_id).await,
    };
    let material = GenerationMaterial {
        client_certificate: &rotated.certificate_pem,
        client_private_key: &rotated.private_key_pem,
        ca_certificate: &rotated.ca_pem,
        server_certificate: server_material
            .as_ref()
            .map(|(certificate, _)| certificate.as_slice()),
        server_private_key: server_material
            .as_ref()
            .map(|(_, private_key)| private_key.as_slice()),
        enrollment: None,
        node_credential: node_credential.as_ref(),
        migration_ca_certificate: migration_material
            .as_ref()
            .map(|material| material.ca_certificate.as_slice()),
        migration_client_certificate: migration_material
            .as_ref()
            .map(|material| material.client_certificate.as_slice()),
        migration_client_private_key: migration_material
            .as_ref()
            .map(|material| material.client_private_key.as_slice()),
        migration_server_certificate: migration_material
            .as_ref()
            .map(|material| material.server_certificate.as_slice()),
        migration_server_private_key: migration_material
            .as_ref()
            .map(|material| material.server_private_key.as_slice()),
    };
    let published = identity::publish_generation(
        &config.runtime_dir,
        material,
        server_validation(config.agent.grpc.as_ref()),
        hooks,
    )
    .await
    .map_err(|error| format!("failed to publish the rotated certificate generation: {error}"))?;

    let client_certificate = published
        .paths
        .client_certificate
        .to_string_lossy()
        .to_string();
    let client_private_key = published
        .paths
        .client_private_key
        .to_string_lossy()
        .to_string();
    let ca_certificate = published.paths.ca_certificate.to_string_lossy().to_string();
    let server_paths = match (
        published.paths.server_certificate.as_ref(),
        published.paths.server_private_key.as_ref(),
    ) {
        (Some(certificate), Some(private_key)) => Some((certificate.clone(), private_key.clone())),
        _ => None,
    };
    let server_certificate = server_paths
        .as_ref()
        .map(|(certificate, _)| certificate.to_string_lossy().to_string());
    let server_private_key = server_paths
        .as_ref()
        .map(|(_, private_key)| private_key.to_string_lossy().to_string());

    let save_result = {
        let mut cache = cache.lock().await;
        cache.certificate_path = Some(client_certificate);
        cache.private_key_path = Some(client_private_key);
        cache.ca_path = Some(ca_certificate);
        if server_certificate.is_some() {
            cache.server_certificate_path = server_certificate;
        }
        if server_private_key.is_some() {
            cache.server_private_key_path = server_private_key;
        }
        cache.node_credential_path = published
            .paths
            .node_credential
            .as_ref()
            .map(|path| path.to_string_lossy().to_string());
        record_generation_paths(&mut cache, &published.paths);
        cache.last_certificate_rotation_unix_ms = Some(now_unix_ms());
        cache.save(&config.cache_path).await
    };

    if let Err(error) = save_result {
        // The pointer commit already made this generation authoritative. Do
        // not roll it back: the listener will serve it, and the next startup
        // must agree. Keep the in-memory cache on the new paths and let
        // `recover_identity_layout` rewrite the durable record.
        warn!(
            error = %error,
            generation = %published.generation,
            "committed a validated certificate rotation but failed to save the cache; the new \
             generation stays authoritative and startup will repair the cache from the pointer"
        );
    } else if let Err(error) =
        identity::prune_generations(&config.runtime_dir, &[published.generation.as_str()]).await
    {
        warn!(%error, "cannot prune older identity generations after rotation");
    }

    Ok(RotationOutcome {
        generation: published.generation,
        server_paths,
        migration_tls_paths: published.paths.migration_tls_paths(),
    })
}

/// Adopt the node-server identity once at startup (E01.3a §5).
///
/// Used by an agent whose control plane was upgraded first: the store already
/// records a `server_certificate_serial`, but this node never adopted the
/// matching keypair. One rotation issues both identities; the generation is
/// committed before the cache records it, and the TCP listener only starts
/// afterwards.
async fn adopt_server_identity(
    config: &AgentConfig,
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
) -> Result<RotationOutcome, String> {
    let mut client = connect_enrollment_client(cache, config)
        .await
        .map_err(|e| format!("failed to connect for node-server identity adoption: {e}"))?;
    let node_id = cache.lock().await.node_id.clone();
    let meta = control_plane_node_api::control_plane_node_api::RequestMeta {
        operation_id: format!("server-identity-adoption-{node_id}"),
        requested_by: "agent".to_string(),
        target_node_id: node_id.clone(),
        desired_state_version: String::new(),
        request_unix_ms: now_unix_ms(),
    };
    let migration_address = parsed_migration_advertise_addr(config);
    let migration_keys = migration_request_bundle(&node_id, migration_address)
        .map_err(|e| format!("cannot generate migration TLS CSRs for node {node_id}: {e}"))?;
    let migration_request = migration_request_proto(migration_keys.as_ref(), migration_address);
    let rotated = client
        .rotate_node_certificate(meta, &node_id, migration_request)
        .await
        .map_err(|e| format!("node-server identity rotation failed for node {node_id}: {e}"))?;
    let outcome = apply_rotation_with_migration_keys(
        config,
        cache,
        &rotated,
        migration_keys.as_ref(),
        StageHooks::default(),
    )
    .await
    .map_err(|e| format!("cannot persist the adopted node-server identity: {e}"))?;
    if outcome.server_paths.is_none() {
        return Err(format!(
            "control plane returned no node-server identity for node {node_id}; the TCP \
             listener cannot start without it (upgrade the control plane)"
        ));
    }
    info!(
        node_id = %node_id,
        generation = %outcome.generation,
        "adopted the enrolled node-server identity"
    );
    Ok(outcome)
}

/// Report the first-enrollment result on the newly issued node identity.
///
/// The enrollment connection intentionally uses the *pre-enrollment* client
/// certificate, so the control plane's peer-node-id check rejects
/// `ReportBootstrapResult` on that channel (#709). Success is reported through
/// a fresh client resolved from the cache, which now points at the issued
/// certificate/key.
///
/// When persisting the issued material failed, the issued certificate may not
/// be on disk, but the response still holds it. Report the failure with that
/// in-memory identity: it is the credential the control plane just issued for
/// this node, and using it keeps the peer-node-id binding intact. The
/// pre-enrollment channel is deliberately not used as a fallback: the control
/// plane's peer identity check rejects it, so attempting it would only add a
/// misleading denied audit row.
async fn report_enrollment_result(
    config: &AgentConfig,
    cache: &NodeCache,
    issued: &BootstrapResponse,
    persisted: bool,
) {
    let (status, message) = if persisted {
        ("ok", "bootstrap complete")
    } else {
        ("failed", "failed to persist enrollment material")
    };

    let result = if persisted {
        let tls_cert = cache
            .certificate_path
            .as_ref()
            .map(PathBuf::from)
            .or_else(|| config.tls_cert_path.clone());
        let tls_key = cache
            .private_key_path
            .as_ref()
            .map(PathBuf::from)
            .or_else(|| config.tls_key_path.clone());
        let ca_cert = resolve_control_plane_ca_path(config, cache.ca_path.as_deref());
        match ControlPlaneClient::new(
            &config.control_plane_addr,
            tls_cert.as_deref(),
            tls_key.as_deref(),
            ca_cert.as_deref(),
        )
        .await
        {
            Ok(mut client) => {
                client
                    .report_bootstrap_result(
                        bootstrap_result_meta(&issued.node_id),
                        &issued.node_id,
                        status,
                        message,
                    )
                    .await
            }
            Err(e) => Err(e),
        }
    } else {
        // ADR-029 §3: a configured control-plane server CA is the only
        // acceptable trust anchor. Read it here; a read failure fails the
        // report attempt instead of silently presenting the node CA.
        let ca_pem = match config.control_plane_ca_cert_path.as_ref() {
            Some(path) => tokio::fs::read(path)
                .await
                .map(Some)
                .map_err(|e| ChvError::Io {
                    path: path.to_string_lossy().to_string(),
                    source: e,
                }),
            None => Ok(Some(issued.ca_pem.clone())),
        };
        match ca_pem {
            Ok(ca_pem) => match ControlPlaneClient::new_with_pem(
                &config.control_plane_addr,
                issued.certificate_pem.clone(),
                issued.private_key_pem.clone(),
                ca_pem,
            )
            .await
            {
                Ok(mut client) => {
                    client
                        .report_bootstrap_result(
                            bootstrap_result_meta(&issued.node_id),
                            &issued.node_id,
                            status,
                            message,
                        )
                        .await
                }
                Err(e) => {
                    // The issued identity is the only channel the control plane
                    // will accept for this node. Do not fall back to the
                    // pre-enrollment certificate: it is guaranteed to be rejected
                    // and would leave a misleading denied audit row.
                    warn!(
                        error = %e,
                        "issued identity unusable for bootstrap failure report; \
                         not attempting the pre-enrollment channel"
                    );
                    Err(e)
                }
            },
            Err(e) => Err(e),
        }
    };

    if let Err(e) = result {
        warn!(error = %e, "failed to report bootstrap result");
    }
}

async fn enqueue_pending_message(
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
    cache_path: &Path,
    message: PendingControlPlaneMessage,
    connectivity: &mut ConnectivityTracker,
) {
    connectivity.record_message_deferred();
    let mut cache = cache.lock().await;
    cache.enqueue_pending_message(message);
    if let Err(e) = cache.save(cache_path).await {
        warn!(error = %e, "failed to save cache after queueing deferred control-plane message");
    }
}

/// What the direct dispatch path should do with a failed message.
///
/// The direct path mirrors the shared queue drain's classification
/// ([`is_permanent_dispatch_error`]): a deterministic refusal can never
/// succeed on retry, so dropping it is the only way the report stops
/// churning; everything else defers and is retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirectDispatchAction {
    Drop,
    Defer,
}

fn direct_dispatch_action(error: &ChvError) -> DirectDispatchAction {
    if is_permanent_dispatch_error(error) {
        DirectDispatchAction::Drop
    } else {
        DirectDispatchAction::Defer
    }
}

async fn send_or_defer_control_plane_message(
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
    cache_path: &Path,
    config: &AgentConfig,
    telemetry: &mut Option<ControlPlaneClient>,
    message: PendingControlPlaneMessage,
    connectivity: &mut ConnectivityTracker,
) {
    let now = now_unix_ms();
    if telemetry.is_none() {
        match connect_control_plane(cache, config).await {
            Ok(client) => {
                info!("connected to control plane");
                // Flush the deferred backlog through the shared drain
                // (#582): snapshot-dispatch-commit, outside the cache
                // lock, deadline-bounded per dispatch. On failure the
                // drain has already recorded the connectivity failure
                // and dropped the client; the in-flight message then
                // defers like any other.
                let client = chv_agent_core::control_plane::drain_pending_control_plane_queue(
                    cache,
                    cache_path,
                    Some(client),
                    connectivity,
                )
                .await;
                match client {
                    Some(client) => {
                        connectivity.record_success(now);
                        *telemetry = Some(client);
                    }
                    None => {
                        enqueue_pending_message(cache, cache_path, message, connectivity).await;
                        return;
                    }
                }
            }
            Err(e) => {
                warn!(error = %e, "control plane unavailable; deferring report");
                connectivity.record_failure(now);
                enqueue_pending_message(cache, cache_path, message, connectivity).await;
                return;
            }
        }
    }

    let Some(client) = telemetry.as_mut() else {
        connectivity.record_failure(now);
        enqueue_pending_message(cache, cache_path, message, connectivity).await;
        return;
    };

    // Same legacy-queue repair as the shared drain: a message persisted by
    // a build that predates `MigrationProgress.node_id` has an empty field,
    // and the control plane will reject it. Fill it from the local identity
    // before dispatch.
    let local_node_id = cache.lock().await.node_id.clone();
    if let Err(e) = client
        .dispatch_pending_message(&message, &local_node_id)
        .await
    {
        match direct_dispatch_action(&e) {
            DirectDispatchAction::Drop => {
                // A deterministic refusal (missing VM row, undecodable
                // persisted payload, ...) can never succeed on retry. Drop it
                // exactly like the shared drain and keep the client: this is
                // not a connectivity failure, so it must not clear telemetry,
                // record a failure, or re-enqueue the message. #1070: the
                // shared deduper warns once per (kind, code, subject) so a
                // stale projection cannot flood the log every tick.
                log_permanent_dispatch_drop(&message, &e);
            }
            DirectDispatchAction::Defer => {
                warn!(error = %e, "failed to send control-plane message, deferring");
                *telemetry = None;
                connectivity.record_failure(now);
                enqueue_pending_message(cache, cache_path, message, connectivity).await;
            }
        }
    } else {
        mark_permanent_dispatch_resolved(&message);
        connectivity.record_success(now);
    }
}

/// Compare the configured `[migration] advertise_address` with the committed
/// migration server leaf's validated IPv4 SAN. Returns `Some(false)` only when
/// a valid committed server certificate names a different address. Missing,
/// unreadable, or invalid committed material returns `None` so address-change
/// rotation falls back to the normal interval instead of looping against a
/// control plane that does not issue migration identities (or a consistently
/// invalid generation).
fn committed_migration_address_matches(config: &AgentConfig, cache: &NodeCache) -> Option<bool> {
    let expected = parsed_migration_advertise_addr(config)?;
    let ca_path = cache.migration_ca_path.as_deref()?;
    let server_path = cache.migration_server_certificate_path.as_deref()?;
    let node_id = expected_identity_node_id(config, cache);
    match chv_agent_core::migration_tls::committed_migration_server_advertise_addr(
        std::path::Path::new(ca_path),
        std::path::Path::new(server_path),
        &node_id,
    ) {
        Ok(actual) => Some(actual == expected),
        Err(error) => {
            tracing::debug!(
                error = %error,
                "committed migration server certificate is missing or invalid; address-change rotation falls back to the normal interval"
            );
            None
        }
    }
}

fn certificate_rotation_due(config: &AgentConfig, cache: &NodeCache, now_unix_ms: i64) -> bool {
    if !cache.enrollment_complete {
        return false;
    }
    let (cert_path, key_path) = match (
        cache.certificate_path.as_ref(),
        cache.private_key_path.as_ref(),
    ) {
        (Some(c), Some(k)) => (c, k),
        _ => return false,
    };
    if !std::path::Path::new(cert_path).exists() || !std::path::Path::new(key_path).exists() {
        return false;
    }
    let interval_due = cache
        .last_certificate_rotation_unix_ms
        .map(|last| now_unix_ms - last >= CERT_ROTATION_INTERVAL_SECS * 1000)
        .unwrap_or(true);
    // ADR-056 §2: changing `[migration] advertise_address` requires rotating
    // the migration server identity so its IP SAN matches the advertised
    // address; otherwise the old leaf remains a preflight trust mismatch.
    interval_due || committed_migration_address_matches(config, cache) == Some(false)
}

/// Certificate rotation must wait for an in-flight late-enrollment task: both
/// publish identity generations. The task has a hard deadline and is aborted
/// and joined before this is evaluated again, so a wedge cannot suppress
/// rotation forever.
fn certificate_rotation_allowed(
    config: &AgentConfig,
    late_enrollment_task: Option<&LateEnrollmentTask>,
    cache: &NodeCache,
    now_unix_ms: i64,
) -> bool {
    late_enrollment_task.is_none() && certificate_rotation_due(config, cache, now_unix_ms)
}

/// Resolve `[migration] advertise_address` once for inventory and the
/// destination role (E09 §5.7).
///
/// `load_agent_config` already validated it, so an error here only means a
/// programmatically constructed config skipped validation. Never substitute a
/// management/interface address: log and report "not advertised", which
/// refuses every shared-storage migration involving this node.
fn parsed_migration_advertise_addr(config: &AgentConfig) -> Option<std::net::Ipv4Addr> {
    match config.migration.parsed_advertise_address() {
        Ok(addr) => addr,
        Err(error) => {
            warn!(
                error = %error,
                "invalid [migration] advertise_address; not advertising or binding a migration address"
            );
            None
        }
    }
}

/// Seed the runtime bookkeeping for VM VMMs adopted at startup.
///
/// This is the missing half of `adopt_running_vms`: the adapter rebuilds the
/// process map, this restores the runtime records telemetry and reconciliation
/// read. Only VMs with a desired-state fragment are recovered (the fragment
/// supplies the generation and sizing); the state comes from Cloud Hypervisor,
/// and a VMM that cannot answer is skipped rather than guessed at.
async fn recover_adopted_vm_records(
    adapter: &ProcessCloudHypervisorAdapter,
    vm_runtime: &VmRuntime,
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
) {
    for vm_id in adapter.tracked_vm_ids().await {
        let Some((state, live_balloon_target)) =
            adapter.observed_vm_state_and_balloon(&vm_id).await
        else {
            warn!(
                vm_id = %vm_id,
                "adopted vm did not answer vm.info; leaving its runtime record unset"
            );
            continue;
        };
        let recovered = {
            let cache = cache.lock().await;
            cache.vm_fragments.get(&vm_id).and_then(|fragment| {
                let raw = std::str::from_utf8(&fragment.spec_json).ok()?;
                let spec = chv_agent_core::spec::VmSpec::from_json(raw).ok()?;
                Some((
                    fragment.generation.clone(),
                    spec.cpus,
                    spec.memory_bytes,
                    spec.balloon,
                ))
            })
        };
        let Some((generation, cpus, memory_bytes, balloon)) = recovered else {
            warn!(
                vm_id = %vm_id,
                "adopted vm has no decodable desired-state fragment; leaving its runtime record unset"
            );
            continue;
        };
        let runtime_status = VmRuntime::runtime_status_from_ch_state(&state);
        let balloon = balloon.map(|config| chv_agent_core::vm_runtime::AdoptedBalloon {
            config,
            live_target_bytes: live_balloon_target,
        });
        vm_runtime
            .record_adopted_with_live_balloon(
                &vm_id,
                generation,
                cpus,
                memory_bytes,
                runtime_status,
                balloon,
            )
            .await;
        info!(
            vm_id = %vm_id,
            state = %state,
            runtime_status = %runtime_status,
            "recovered adopted vm runtime record"
        );
    }
}

#[allow(
    clippy::print_stdout,
    reason = "CLI --version output is part of the daemon operator interface"
)]
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args().any(|a| a == "--version" || a == "-V") {
        println!(
            "{} {} (commit {}, build {}, channel {})",
            env!("CARGO_PKG_NAME"),
            env!("CHV_VERSION"),
            env!("CHV_GIT_SHA"),
            env!("CHV_BUILD_DATE"),
            env!("CHV_RELEASE_CHANNEL"),
        );
        return Ok(());
    }

    // ring is the workspace-wide provider (root Cargo.toml; sqlx
    // `tls-rustls-ring`). Rustls 0.23.48 deprecates it only to prefer a
    // post-quantum-capable provider; that migration is separate.
    #[allow(deprecated)]
    if rustls::crypto::ring::default_provider()
        .install_default()
        .is_err()
    {
        return Err("failed to install rustls ring crypto provider".into());
    }

    let config_path = std::env::args().nth(1).map(PathBuf::from);
    let config = load_agent_config(config_path.as_deref())?;

    init_logger(&config.log_level)?;

    // A listener identity supplied by the operator cannot be rotated or revoked
    // by the control plane. Refuse it before any cache, network, or listener
    // work so the remediation is unambiguous.
    refuse_explicit_server_identity_override(config.agent.grpc.as_ref())?;

    // The agent's view of the node's stord backend (#379 DP4/DP5): learned
    // from the operator's stord.toml via the #385 stord_config_path key —
    // the same file the supervisor parses for respawn validation — so it
    // is available BEFORE the supervisor starts stord. Absent path (the
    // config default) or an unusable file means local; the supervisor's
    // own stord class validation remains the enforcement boundary.
    // Computed before every authority-mode branch: the inventory reporter,
    // the AgentServer/Reconciler, AND the core runtimes (native and
    // managed) all consume it.
    let stord_backend =
        StordBackendInfo::from_stord_config_path(config.stord_config_path.as_deref());

    // Security-mode gate (production-readiness prompt 03, workstream A;
    // mirrors the control plane's `validate_security_mode` from #233/PR #253):
    // `CHV_ALLOW_INSECURE=1` relaxes the enrolled-agent mTLS credential
    // requirement and is valid only on builds compiled with the `dev` Cargo
    // feature. Validated here — before the authority-mode branch, the cache,
    // any listener, adapter, or runtime wiring — so a production build that
    // requests insecure mode exits with a clean, operator-greppable error
    // instead of running without its peer identity.
    let allow_insecure_requested = std::env::var("CHV_ALLOW_INSECURE")
        .map(|v| v == "1")
        .unwrap_or(false);
    refuse_insecure_mode(
        allow_insecure_requested,
        cfg!(feature = "dev"),
        config.deployment.topology,
    )?;

    // #662: the agent-auth bypass is a second local-development escape
    // hatch. Config validation already refuses it when production = true;
    // also require the same compile-time `dev` feature as CHV_ALLOW_INSECURE
    // so a production build cannot be talked into disabling authentication
    // by configuration alone.
    if config.security.allow_insecure_agent_auth && !cfg!(feature = "dev") {
        return Err(
            "security.allow_insecure_agent_auth = true is set but this build does not have \
             the 'dev' Cargo feature. The bypass disables control-plane authentication on the \
             agent socket and must never be enabled in production. To use it for local \
             development, rebuild with: cargo build --features dev"
                .into(),
        );
    }

    info!(
        "{} starting (version {}, commit {}, channel {})",
        env!("CARGO_PKG_NAME"),
        env!("CHV_VERSION"),
        env!("CHV_GIT_SHA"),
        env!("CHV_RELEASE_CHANNEL"),
    );

    if config.authority_mode == AgentAuthorityMode::CoreNative {
        return run_core_native(&config, &stord_backend).await;
    }

    // E07.1c: one prober per process. Its single-flight guard must be shared
    // by enrollment and the periodic inventory loop; creating one per call
    // would let a hung mount leak a blocking thread every cycle.
    let nfs_prober = Arc::new(chv_agent_core::NfsProber::new());

    let mut cache = load_or_initialize_cache(&config).await?;
    // Finish an interrupted enrollment first: the marker plus a committed
    // generation carrying matching enrollment metadata means the control
    // plane already consumed the one-time token. Finalizing here avoids a
    // doomed second enrollment. Without a marker this is a no-op. Ordinary
    // recovery then selects only `current`/`previous` (plus legacy paths), so
    // a pointerless generation that finalization refused can never be adopted.
    recover_startup_identity(&config, &mut cache).await;

    // Everything after this point (including the main loop's late-enrollment
    // path and every control-plane client) shares one cache handle.
    let cache = Arc::new(tokio::sync::Mutex::new(cache));

    // Enrollment (#1035). A control plane that is still running migrations or
    // an integrity check may refuse the connection for longer than the old
    // single attempt allowed, so retry on a bounded schedule. Retries recover
    // pre-consumption failures only: the control plane consumes the one-time
    // token before minting, so a response lost after consumption cannot be
    // retried. The durable marker is still the only thing that can finalize an
    // interrupted enrollment.
    let enrollment_complete_at_start = cache.lock().await.enrollment_complete;
    let token_state = bootstrap_token_state(&config).await;
    if !enrollment_complete_at_start {
        match &token_state {
            BootstrapTokenState::Missing => warn!(
                path = ?config.bootstrap_token_path,
                "bootstrap token not found; enrollment will wait for one to be provisioned"
            ),
            BootstrapTokenState::Unreadable(error) => warn!(
                error = %error,
                path = ?config.bootstrap_token_path,
                "failed to read bootstrap token"
            ),
            BootstrapTokenState::NotConfigured | BootstrapTokenState::Readable => {}
        }
    }
    let enrollment_eligible =
        should_attempt_enrollment(enrollment_complete_at_start, token_state.is_readable());
    if enrollment_eligible {
        let outcome = run_enrollment_retries(
            &ENROLLMENT_RETRY_DELAYS,
            || async {
                let enrollment_complete = cache.lock().await.enrollment_complete;
                should_attempt_enrollment(
                    enrollment_complete,
                    bootstrap_token_readable(&config).await,
                )
            },
            || attempt_enrollment(&config, &cache, &stord_backend, &nfs_prober),
        )
        .await;
        if !outcome.completed {
            warn!(
                attempts = outcome.attempts,
                "enrollment did not complete during startup retries; it will be retried on the \
                 next control-plane connection"
            );
        }
    }

    // Enforce mTLS post-enrollment (unless dev mode)
    if let Err(error) = enforce_enrolled_agent_tls(&cache).await {
        return Err(error.into());
    }

    // #1054 / ADR-029 §6: resolve the per-node credential persisted with the
    // enrolled identity. Multi-host requires one and never falls back to the
    // legacy shared token; single-host keeps the legacy token only for old
    // control planes that do not issue a per-node credential.
    let agent_auth = build_agent_auth(&config, &cache).await?;

    let _ = register_configured_firmware(&config);
    let process_adapter = Arc::new(
        ProcessCloudHypervisorAdapter::new(&config.chv_binary_path)
            // #1064: operator-configured bounded boot-liveness window.
            .with_boot_liveness_timeout(Duration::from_secs(config.boot_liveness_timeout_secs))
            // #1213: revalidate persisted ISO media/boot-order state against
            // the same node-local media roots before create/boot replay.
            .with_media_roots(config.media_roots.clone())
            // G5: wire the vsock monitoring relay BEFORE adoption so
            // live vsock VMs get their endpoint back at startup.
            .with_vsock_relay(maybe_vsock_relay(&config)),
    );
    // Rebuild the in-memory VM map from on-disk runtime state before any
    // mode wiring: VMs outlive agent restarts, and lifecycle ops must not
    // fail with NotFound against VMs this node still runs. Fail-soft: an
    // adoption failure degrades to today's empty-map semantics (warned)
    // rather than bricking the agent.
    if let Err(e) = process_adapter.adopt_running_vms(&config.runtime_dir).await {
        warn!(error = %e, "vm runtime state adoption failed; starting with an empty runtime map");
    }
    spawn_boot_watchdog(&process_adapter, &config.watchdog);
    // The dyn Arc is the one the runtime uses; the concrete handle stays
    // for the graceful-shutdown console drain at process exit.
    let adapter: Arc<dyn chv_agent_runtime_ch::adapter::CloudHypervisorAdapter> =
        process_adapter.clone();
    let vm_runtime = VmRuntime::new(adapter.clone());

    // E09 lab finding: startup adoption rebuilds the adapter's process map but
    // not the runtime bookkeeping. Without this, an agent restart makes
    // reconciliation treat a live VM as missing (and try to re-create it over
    // its own VMM), `start_vm` fail with NotFound, and telemetry stop
    // refreshing the control plane's observed state. Seed the record from the
    // state Cloud Hypervisor itself reports plus the desired-state fragment.
    recover_adopted_vm_records(&process_adapter, &vm_runtime, &cache).await;

    // #1070 residual: classify startup adoption. Live/liveness-unknown
    // entries keep their runtime directories unconditionally; a dead
    // `Adopted(pid)` may be reclaimed only after the authority, journal, and
    // real-/proc liveness guards pass, and its stale map entry is released
    // immediately before the rename.
    let startup_adoption = process_adapter.startup_adoption_state().await;

    // E01.3a §5 (upgrade window): a control plane upgraded before its agents
    // already minted a `server_certificate_serial` for a keypair this node
    // never adopted. One rotation at startup adopts both identities; a failure
    // is fatal, because a TCP listener without the recorded node-server
    // identity is worse than no listener at all. Exactly one attempt: no loop,
    // no background retry.
    let adoption_needed = {
        let cache = cache.lock().await;
        cache.enrollment_complete
            && needs_server_identity_adoption(config.agent.grpc.as_ref(), &cache)
    };
    if adoption_needed {
        info!("node-server identity is missing; adopting it with one certificate rotation");
        adopt_server_identity(&config, &cache)
            .await
            .map_err(|e| format!("cannot start the TCP listener: {e}"))?;
        // Adoption is a rotation and may have issued a fresh per-node
        // credential; switch the already-built auth state to it before the
        // server starts accepting control-plane RPCs.
        refresh_agent_auth_credential(&agent_auth, &config, &cache)
            .await
            .map_err(|e| format!("cannot adopt the rotated per-node credential: {e}"))?;
    }

    // E07.3: one class-`nfs` lease coordinator for every agent surface
    // (AgentServer lifecycle RPCs, legacy reconcile, and the Core runtime's
    // HostResourceController). The authority connects lazily from the
    // persisted CP address + mTLS material, so a control plane that is down at
    // boot simply makes `nfs` opens fail closed instead of failing startup.
    let volume_leases = {
        let (tls_cert, tls_key, ca_cert) = resolve_tls_paths(&cache, &config).await;
        let node_id = cache.lock().await.node_id.clone();
        chv_agent_core::VolumeLeaseManager::new(
            Arc::new(chv_agent_core::ControlPlaneVolumeLease::reconnecting(
                config.control_plane_addr.clone(),
                tls_cert,
                tls_key,
                ca_cert,
            )),
            Arc::new(chv_agent_core::StordLeaseWitness::new(
                config.stord_socket.clone(),
            )),
            node_id,
            cache.clone(),
            Some(config.cache_path.clone()),
        )
    };

    // E07.3: supervise renewal (TTL/3 = 10 s for the 30 s TTL) for every
    // cached class-`nfs` lease. The worker self-pauses attached VMs after
    // `t_self_pause` of failed renewal or on definitive authority loss and
    // hard-stops a VM whose pause is unconfirmed; it never releases authority
    // and never deletes a VM. Each action records a durable per-VM lease fence
    // that every automatic start/re-create/create path refuses, until an
    // explicit, successful StartVm/RebootVm (under the current epoch) or a
    // delete lifts it. A renewal panic or hang
    // is logged by the supervisor and cannot take the agent down.
    // Core-managed and core-native restore live-open authority from the Core
    // projection before starting the worker. Legacy restores only the volumes
    // attached to VMs its runtime lists; a volume attached to an absent VM is
    // left to reconcile's create/open path.

    let mut core_owner = None;
    if config.authority_mode == AgentAuthorityMode::CoreManaged {
        let release_adapter = process_adapter.clone();
        let resources_adapter = process_adapter.clone();
        let owner = match start_core_managed(
            &config,
            adapter.clone(),
            &startup_adoption,
            &cache,
            config.cache_path.clone(),
            &stord_backend,
            Some(volume_leases.clone()),
            move |vm_id, pid| release_adapter.release_stale_adopted_vm(vm_id, pid),
            move |resources| resources_adapter.set_host_resources(resources),
        )
        .await
        {
            Ok(owner) => owner,
            Err(e) => {
                // Adoption above already attached live consoles: exit via
                // the same clean-close discipline as the graceful paths
                // so an early-startup failure cannot freeze a running
                // guest.
                process_adapter.drain_and_close_consoles().await;
                return Err(e);
            }
        };
        // Core-managed adoption does not re-open volumes for VMs that were
        // already running. Rebuild live-open authority from the durable hints
        // and the projection so a failed renewal can still enforce the
        // D-CL1 pause -> stop -> write_unfenced ladder.
        let restored = volume_leases.restore_open_authority().await;
        if restored > 0 {
            info!(
                volumes = restored,
                "restored class nfs volume lease authority for adopted VMs"
            );
        }
        core_owner = Some(owner);
    } else {
        // E07 round-4 (D-CL1 rule 3): the legacy composition also needs
        // live-open authority for VMs that survived an agent restart.
        // Reconcile re-attaches through `grant_for_open`, but the renewal
        // worker starts first; without this reconstruction every failed
        // renewal would be discarded at `current_open_epoch`. Restore only
        // volumes whose every attached VM the runtime actually knows about;
        // a volume attached to an absent VM is left to reconcile's
        // create/open path so `live_opens` is not double-counted.
        let live_vm_ids: std::collections::HashSet<String> = vm_runtime
            .list()
            .await
            .into_iter()
            .map(|record| record.vm_id)
            .collect();
        // ADR-056 §3: legacy composition has no durable Core migration table;
        // preserve snapshots for unresolved migration intents, startup
        // adoption protections, and live runtime VMs, then sweep orphans
        // synchronously before the AgentServer starts.
        let (active_migrations, live_vms) = {
            let cache_guard = cache.lock().await;
            migration_tls_legacy_scope(
                &cache_guard,
                startup_adoption
                    .protected_vm_ids
                    .iter()
                    .cloned()
                    .chain(live_vm_ids.iter().cloned()),
            )
        };
        sweep_orphaned_migration_tls_at_startup(&config.runtime_dir, &active_migrations, &live_vms);
        let restored = volume_leases.restore_open_authority_for(&live_vm_ids).await;
        if restored > 0 {
            info!(
                volumes = restored,
                live_vms = live_vm_ids.len(),
                "restored class nfs volume lease authority for adopted VMs (legacy composition)"
            );
        }
    }
    // #1249: one shared per-VM lifecycle lock registry for the legacy
    // AgentServer handlers, the legacy reconciler, the lease-loss pauser, and
    // any other legacy transition path in this composition.
    let vm_lifecycle_locks = chv_agent_core::lifecycle_locks::VmLifecycleLocks::new();
    chv_agent_core::spawn_volume_lease_renewal(
        volume_leases.clone(),
        Arc::new(chv_agent_core::LegacyLeaseVmPauser::new(
            vm_runtime.clone(),
            cache.clone(),
            Some(config.cache_path.clone()),
            vm_lifecycle_locks.clone(),
        )),
    );
    // #1348: a joined/disabled or multi-host node never falls back to the
    // shared or placeholder legacy secret. The console service exists only
    // with a configured hardened per-node verification key or the explicit
    // single-host legacy compatibility mode.
    let console_rpc_available = config.console_rpc_available();
    let console_server = if console_rpc_available {
        // Validate the console/boot-log ticket verifier before any console
        // listener or gRPC surface accepts tickets. A configured hardened
        // key must parse; without one, single-host/loopback compatibility
        // uses the domain-separated legacy HS256 secret.
        let console_ticket_verifier = match config.console_ticket_verify_key_path() {
            Some(path) => {
                match chv_common::ConsoleTicketVerifier::from_ed25519_pem_file(
                    &path,
                    &config.node_id,
                ) {
                    Ok(verifier) => verifier,
                    Err(error) => {
                        tracing::error!(
                            path = %path.display(),
                            error = %error,
                            "FATAL: invalid console ticket verification key"
                        );
                        process_adapter.drain_and_close_consoles().await;
                        return Err(
                            format!("invalid console ticket verification key: {error}").into()
                        );
                    }
                }
            }
            None => chv_common::ConsoleTicketVerifier::legacy_hs256(
                config.effective_console_jwt_secret(),
                &config.node_id,
            )
            .map_err(|error| format!("invalid legacy console ticket secret: {error}"))?,
        };
        tracing::info!(
            mode = console_ticket_verifier.mode_name(),
            node_id = %config.node_id,
            "console ticket verification configured"
        );
        // One shared console security core backs both the legacy loopback
        // WebSocket listener and the gRPC ConsoleService RPCs on the existing
        // mTLS/UDS listener (#1348).
        Some(ConsoleServer::new(
            vm_runtime.clone(),
            console_ticket_verifier,
            config.runtime_dir.clone(),
        ))
    } else {
        tracing::info!(
            console_enabled = config.console_enabled,
            topology = ?config.deployment.topology,
            "console/boot-log service unavailable: disabled or multi-host without a configured \
             per-node console verification key; legacy shared-secret fallback is refused"
        );
        None
    };

    let mut agent_server = AgentServer::new(
        cache.clone(),
        vm_runtime.clone(),
        config.stord_socket.clone(),
        config.nwd_socket.clone(),
        Some(config.cache_path.clone()),
        config.runtime_dir.clone(),
    )
    .with_stord_backend(stord_backend.clone())
    .with_volume_leases(volume_leases.clone())
    .with_vm_lifecycle_locks(vm_lifecycle_locks.clone())
    .with_migration_advertise_addr(parsed_migration_advertise_addr(&config))
    .with_migration_tls_materializer(Arc::new(
        chv_agent_core::migration_tls_material::NodeCacheMigrationTlsMaterializer::new(
            cache.clone(),
            config.runtime_dir.clone(),
            parsed_migration_advertise_addr(&config),
        ),
    ))
    .with_authority_mode(config.authority_mode.clone())
    // #662: fail-closed application-layer authentication for the
    // control-plane → agent Unix socket. Config validation has already
    // refused the insecure bypass in production.
    .with_agent_auth(agent_auth.clone())
    .with_allow_insecure_migration_dispatch(config.allow_insecure_migration_dispatch);
    if let Some(console_server) = &console_server {
        agent_server = agent_server.with_console_server(console_server.clone());
    }
    if config.allow_insecure_migration_dispatch {
        tracing::warn!(
            "SECURITY: allow_insecure_migration_dispatch = true — this agent will honor a \
             control-plane request to dispatch disk migrations WITHOUT per-volume \
             authorizations. Development-only; never run this in production"
        );
    }
    if let Some(owner) = &core_owner {
        agent_server = agent_server.with_core_authority(owner.authority());
    }
    // Share the migration registry with the reconciler so drain evacuation
    // can gate on in-flight migrations (see reconcile.rs Draining arm).
    let migration_registry = agent_server.migration_tasks.clone();
    let server_socket = config.socket_path.clone();

    let topology_requires_tcp = config.deployment.topology == DeploymentTopology::MultiHost;
    agent_server = agent_server.with_require_tcp(topology_requires_tcp);

    // ADR-029 §3: a multi-host node must trust a control-plane server CA that
    // is not the node CA. Checked after enrollment (the node CA now exists)
    // and before the TCP listener is assembled. Fatal for multi-host: a
    // missing/unparseable file or a shared CA must not start.
    ensure_control_plane_ca_is_not_node_ca(&config, &cache).await?;

    // ADR-029 §1–§3: resolve the node-server identity and the control-plane
    // client CA *before* either listener starts. Every read/parse failure is a
    // fatal startup error, never a Unix-only fallback. The node-client
    // credential is never served (§4 of E01.3a).
    //
    // The listening socket is bound once here, for the process lifetime, so a
    // rotation can swap the TLS identity without rebinding the port (and
    // without a window in which the node is undialable).
    let tcp_plan = match config.agent.grpc.as_ref() {
        Some(grpc) => {
            // ADR-029 §3: the listener's client CA verifies the control plane.
            // It must not be the node CA, or any node certificate could
            // authenticate as the control plane. Fatal before the listener is
            // assembled.
            ensure_client_ca_is_not_node_ca(grpc, &config, &cache).await?;
            let tcp = load_tcp_listener_config(grpc, &cache).await?;

            let node_id = cache.lock().await.node_id.clone();
            if grpc.allowed_client_identity == node_id {
                return Err(format!(
                    "[agent.grpc].allowed_client_identity = {node_id:?} equals this node's id; \
                     it must be the control-plane client certificate CN, never a node identity"
                )
                .into());
            }

            let std_listener =
                std::net::TcpListener::bind(grpc.bind).map_err(|e| ChvError::Io {
                    path: grpc.bind.to_string(),
                    source: e,
                })?;
            std_listener
                .set_nonblocking(true)
                .map_err(|e| ChvError::Io {
                    path: grpc.bind.to_string(),
                    source: e,
                })?;
            info!(
                bind = %grpc.bind,
                advertise_addr = %grpc.advertise_addr,
                port = grpc.port,
                allowed_client_identity = %grpc.allowed_client_identity,
                "agent gRPC TCP listener configured"
            );
            Some((std_listener, tcp))
        }
        None => None,
    };
    // Certificate rotation publishes a *validated* replacement here. The
    // receiver lives with the TCP serving loop; the sender stays in this
    // function's rotation path. No TCP listener means no channel.
    let (tls_reload_tx, tls_reload_rx) = match &tcp_plan {
        Some((_, tls)) => {
            let (tx, rx) = tokio::sync::watch::channel(tls.clone());
            (Some(tx), Some(rx))
        }
        None => (None, None),
    };

    let agent_server_clone = agent_server.clone();
    let agent_server_exit: Arc<std::sync::Mutex<Option<String>>> =
        Arc::new(std::sync::Mutex::new(None));
    let exit_slot = agent_server_exit.clone();
    let mut agent_server_handle = tokio::spawn(async move {
        // Both transports must stay alive together: whichever future fails
        // first cancels the other and the process exits non-zero, so a failed
        // TCP bind can never leave a Unix-only agent running (ADR-029 §1).
        let result = match (tcp_plan, tls_reload_rx) {
            (Some((listener, tls)), Some(reload)) => tokio::try_join!(
                agent_server_clone.clone().serve_unix(&server_socket),
                agent_server_clone.serve_tcp_with_reload(listener, tls, reload)
            )
            .map(|_| ()),
            _ => agent_server_clone.serve(&server_socket).await,
        };
        if let Err(e) = result {
            tracing::error!(error = %e, "agent server exited with error — node is unreachable");
            if let Ok(mut slot) = exit_slot.lock() {
                *slot = Some(e.to_string());
            }
        }
    });

    match console_server.clone() {
        Some(console_server_for_legacy) if config.console_enabled => {
            let console_bind = config.console_bind.clone();
            let console_listener = match ConsoleServer::try_bind(&console_bind).await {
                Ok(listener) => listener,
                Err(e) => {
                    tracing::error!(
                        bind = %console_bind,
                        error = %e,
                        "FATAL: console server cannot bind"
                    );
                    // Adoption above already attached live consoles: exit via
                    // the same clean-close discipline as the graceful paths so
                    // an early-startup failure cannot freeze a running guest.
                    process_adapter.drain_and_close_consoles().await;
                    return Err(e.into());
                }
            };
            tokio::spawn(async move {
                if let Err(e) = console_server_for_legacy.run(console_listener).await {
                    warn!(error = %e, bind = %console_bind, "console server exited");
                }
            });
        }
        Some(_) => {
            info!(
                "legacy serial console listener is disabled for this node \
                 (console_enabled = false); hardened managed console/boot-log RPCs remain \
                 available with configured per-node console trust"
            );
        }
        None => {
            // Already logged at service selection above; no console listener
            // is bound and ConsoleService returns typed CONSOLE_UNAVAILABLE.
        }
    }

    // Metrics HTTP server for Prometheus scraping
    let metrics_bind_addr = resolve_metrics_bind(config.metrics_bind.as_deref());
    if config.metrics_bind.is_none() {
        warn!(
            bind = %metrics_bind_addr,
            "metrics_bind is not set; binding /metrics on loopback — set metrics_bind \
             explicitly to serve a different address"
        );
    }
    let node_id = cache.lock().await.node_id.clone();
    let metrics_state = Arc::new(tokio::sync::Mutex::new(MetricsState::new(node_id.clone())));
    // Native monitoring sampler (G1/G2, #602): one bounded task,
    // independent of reconciliation and state reports, collecting node
    // contract samples (5 s cadence) and VM samples (10 s cadence)
    // through chv-monitoring-core. Health counters are exported on
    // /metrics without VM identifiers; the latest samples feed the
    // batch sender below.
    let (sampler_health, latest_samples) = monitoring::spawn_monitoring_sampler(
        node_id.clone(),
        vm_runtime.clone(),
        chv_monitoring_core::sampler::SamplerConfig::default(),
    );
    metrics_state.lock().await.sampler_health = Some(sampler_health);

    // Node metric batch sender (G2, #602): ships the latest samples to
    // the control plane every 15 s on a DEDICATED client so manager
    // backpressure can never pause reconciliation. Purely best-effort:
    // connection failures retry with backoff and nothing here can
    // affect the agent's control loops.
    {
        let (tls_cert, tls_key, ca_cert) = resolve_tls_paths(&cache, &config).await;
        monitoring::spawn_monitoring_ingest_sender(
            node_id.clone(),
            latest_samples,
            config.control_plane_addr.clone(),
            tls_cert,
            tls_key,
            ca_cert,
        );
    }
    let metrics_state_clone = metrics_state.clone();
    tokio::spawn(async move {
        let app = metrics_router(metrics_state_clone);
        let listener = match tokio::net::TcpListener::bind(&metrics_bind_addr).await {
            Ok(l) => l,
            Err(e) => {
                tracing::error!(bind = %metrics_bind_addr, error = %e, "metrics server cannot bind");
                return;
            }
        };
        // Match the shared listener's posture: a wildcard address exposes the
        // unauthenticated scrape surface on every interface, which needs an
        // explicit firewall/reverse-proxy decision (#657 review N2).
        if metrics_bind_addr
            .parse::<std::net::SocketAddr>()
            .map(|addr| addr.ip().is_unspecified())
            .unwrap_or(false)
        {
            tracing::warn!(
                bind = %metrics_bind_addr,
                "metrics_bind is an unspecified/wildcard address: the unauthenticated /metrics \
                 listener is exposed on ALL interfaces. Restrict it with a firewall or network \
                 policy, or front it with an authenticated reverse proxy; prefer a specific \
                 management address or loopback (issue #657)"
            );
        }
        info!(bind = %metrics_bind_addr, "metrics server listening");
        if let Err(e) = axum::serve(listener, app).await {
            tracing::error!(error = %e, "metrics server exited with error");
        }
    });

    // The Reconciler drives the node state machine (including daemon health
    // probes) in every mode. Its provider-MUTATION surface is mode-selected at
    // construction (M2.3): core-managed builds an observe-only Reconciler that
    // structurally holds no mutation state and has no setter, so it can never
    // act as a second authority — the Core runtime is the sole provider
    // effector (NodeCache is rebuilt from the Core store and projected only
    // after Core execution). Legacy mode keeps the full mutation surface.
    let mut reconciler = match config.authority_mode {
        // Core-managed: observe-only Reconciler (no mutation surface at all).
        AgentAuthorityMode::CoreManaged => Reconciler::new_observe_only(
            cache.clone(),
            vm_runtime.clone(),
            config.stord_socket.clone(),
            config.nwd_socket.clone(),
            migration_registry,
        )
        .await
        .with_stord_backend(stord_backend.clone())
        .with_volume_leases(volume_leases.clone())
        .with_vm_lifecycle_locks(vm_lifecycle_locks.clone()),
        // Legacy: the full legacy provider-mutation surface (explicit opt-in).
        AgentAuthorityMode::Legacy => {
            warn!(
                "authority_mode=legacy: the agent keeps its own provider-mutation \
                 surface (compatibility adapter). The qualified single-authority \
                 deployment is core-managed; legacy requires an explicit opt-in"
            );
            Reconciler::new_legacy(
                cache.clone(),
                vm_runtime.clone(),
                config.stord_socket.clone(),
                config.nwd_socket.clone(),
                config.runtime_dir.clone(),
                migration_registry,
            )
            .await
            .with_stord_backend(stord_backend.clone())
            .with_volume_leases(volume_leases.clone())
            .with_vm_lifecycle_locks(vm_lifecycle_locks.clone())
        }
        // CoreNative returns in run_core_native() well before this point; a
        // future variant here becomes a compile error instead of silently
        // defaulting to the mutation-capable Reconciler.
        AgentAuthorityMode::CoreNative => {
            unreachable!("CoreNative mode exited normally before Reconciler composition")
        }
    };

    let mut supervisor = DaemonSupervisor::new(
        config.stord_binary_path.clone(),
        config.nwd_binary_path.clone(),
        config.stord_socket.clone(),
        config.nwd_socket.clone(),
        config.runtime_dir.clone(),
        config.stord_path_allowlist.clone(),
        config.stord_config_path.clone(),
        config.nwd_config_path.clone(),
    );

    if let Err(e) = supervisor.start_all().await {
        warn!(error = %e, "failed to start local daemons during bootstrap");
    }

    let mut telemetry = match connect_control_plane(&cache, &config).await {
        Ok(client) => {
            info!("connected to control plane");
            Some(client)
        }
        Err(e) => {
            warn!(error = %e, "control plane unavailable; will retry later");
            None
        }
    };

    // Connectivity tracker — makes partition-autonomous operation explicit and observable.
    let mut connectivity = ConnectivityTracker::new();
    if telemetry.is_some() {
        connectivity.record_success(now_unix_ms());
    }

    let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .unwrap_or_else(|_| "unknown".to_string())
        .trim()
        .to_string();
    let node_id = cache.lock().await.node_id.clone();
    let initial_migration_tls_paths = {
        let cache = cache.lock().await;
        cached_migration_tls_paths(&cache)
    };
    let inventory_reporter = InventoryReporter::new(&node_id, hostname)
        .with_stord_backend(stord_backend.clone())
        .with_authority_mode(config.authority_mode.clone())
        .with_agent_grpc(config.agent.grpc.clone())
        .with_network_features(config.network.clone())
        .with_compute_reservation_support(true)
        .with_console_rpc_available(console_rpc_available)
        .with_migration_advertise_addr(parsed_migration_advertise_addr(&config))
        .with_migration_tls_paths(initial_migration_tls_paths);
    let mut tick_count = 0u64;
    let mut consecutive_health_failures = 0u32;
    let mut consecutive_reconcile_failures: u32 = 0;
    let mut prev_connectivity = connectivity.state();
    // Per-connection guard for the late-enrollment path. The attempt runs in a
    // background task so the 500 ms fatality watchdog and signal branches stay
    // responsive for its inventory/dial/RPC budget; at most one task is
    // allowed in flight.
    let mut late_enrollment = LateEnrollmentState::default();
    let mut late_enrollment_task: Option<LateEnrollmentTask> = None;

    let mut sigterm = signal(SignalKind::terminate())?;
    let mut sigint = signal(SignalKind::interrupt())?;

    let mut interval = tokio::time::interval(Duration::from_secs(5));
    // Fatality watchdog: a fatally terminated Core executor must fail the
    // process promptly (≤500 ms, matching the core-native loop's cadence),
    // not on the next 5 s tick — the authority would otherwise keep
    // acknowledging operations that are never executed for up to 5 s.
    let mut fatality_check = tokio::time::interval(Duration::from_millis(500));
    loop {
        tokio::select! {
            _ = interval.tick() => {}
            _ = fatality_check.tick() => {
                // The health aggregation and telemetry paths have already
                // marked the node Degraded and reported it; exit non-zero so
                // the supervisor restarts the agent.
                if core_owner
                    .as_ref()
                    .is_some_and(|owner| owner.executor_fatal())
                {
                    tracing::error!(
                        "core journal executor terminated fatally — shutting down for supervisor restart"
                    );
                    supervisor.shutdown().await;
                    if let Some(owner) = core_owner.take() {
                        let _ = owner.shutdown().await;
                    }
                    // VMs outlive the agent: convert process exit into a
                    // clean close of every live serial connection so a
                    // running guest cannot be frozen by the exit itself.
                    process_adapter.drain_and_close_consoles().await;
                    return Err("core journal executor terminated fatally".into());
                }
                // Watchdog tick only: skip the 5 s body's heavy work.
                continue;
            }
            _ = sigterm.recv() => {
                info!("received SIGTERM, shutting down gracefully");
                supervisor.shutdown().await;
                if let Some(owner) = core_owner.take() { let _ = owner.shutdown().await; }
                break;
            }
            _ = sigint.recv() => {
                info!("received SIGINT, shutting down gracefully");
                supervisor.shutdown().await;
                if let Some(owner) = core_owner.take() { let _ = owner.shutdown().await; }
                break;
            }
            _ = &mut agent_server_handle => {
                let reason = agent_server_exit
                    .lock()
                    .ok()
                    .and_then(|slot| slot.clone())
                    .unwrap_or_else(|| "agent gRPC server exited unexpectedly".to_string());
                tracing::error!(error = %reason, "agent gRPC server exited unexpectedly — shutting down");
                supervisor.shutdown().await;
                if let Some(owner) = core_owner.take() { let _ = owner.shutdown().await; }
                // Exit non-zero: the systemd unit uses Restart=on-failure,
                // and in core-managed mode this process is the sole Core
                // authority — a clean exit here would strand the node with
                // no supervisor recovery (mirrors the executor-fatal path).
                process_adapter.drain_and_close_consoles().await;
                return Err(reason.into());
            }
        }

        if let Err(e) = supervisor.restart_if_needed().await {
            warn!(error = %e, "supervisor restart failed");
        }

        // Consume a finished late-enrollment task, or abort and join one that
        // has exceeded its hard deadline. An unfinished, unexpired task stays
        // in flight across ticks, so the select above remains free to poll the
        // fatality watchdog and signals.
        let polled =
            poll_late_enrollment_task(&mut late_enrollment_task, LATE_ENROLLMENT_TASK_TIMEOUT)
                .await;
        let (joined, timed_out) = match polled {
            LateEnrollmentPoll::Pending => (None, false),
            LateEnrollmentPoll::Finished(joined) => (Some(joined), false),
            LateEnrollmentPoll::TimedOut(joined) => (Some(joined), true),
        };
        if let Some(joined) = joined {
            if timed_out && matches!(&joined, Err(error) if error.is_cancelled()) {
                warn!(
                    timeout_secs = LATE_ENROLLMENT_TASK_TIMEOUT.as_secs(),
                    "late enrollment exceeded its hard deadline; aborted and joined the task so \
                     certificate rotation can resume (a new connection re-arms enrollment)"
                );
            }
            match joined {
                Ok(result) => {
                    if result.outcome.completed {
                        info!(
                            attempts = result.outcome.attempts,
                            connection_generation = result.connection_generation,
                            "enrollment completed on the control-plane connection"
                        );
                        match apply_late_enrollment_state(&config, &cache, tls_reload_tx.as_ref())
                            .await
                        {
                            Ok(()) => {
                                let migration_paths = {
                                    let cache = cache.lock().await;
                                    cached_migration_tls_paths(&cache)
                                };
                                inventory_reporter.set_migration_tls_paths(migration_paths);
                                if let Err(error) =
                                    refresh_agent_auth_credential(&agent_auth, &config, &cache)
                                        .await
                                {
                                    tracing::error!(
                                        error = %error,
                                        "late enrollment left the agent without a usable per-node credential — shutting down for supervisor restart"
                                    );
                                    supervisor.shutdown().await;
                                    process_adapter.drain_and_close_consoles().await;
                                    return Err(error.into());
                                }
                                // Drop the pre-enrollment control-plane pool.
                                // The drain below only uses an existing client;
                                // the next `send_or_defer_control_plane_message`
                                // reconnects with the enrolled identity.
                                telemetry = None;
                                // These workers snapshot TLS paths when they
                                // are built, which is before a late enrollment
                                // can happen. State that plainly rather than
                                // implying the whole process switched
                                // identities.
                                warn!(
                                    "late enrollment updated the agent cache; the volume-lease \
                                     authority and monitoring ingest sender captured \
                                     pre-enrollment TLS paths and reconnect with the enrolled \
                                     identity only after an agent restart"
                                );
                            }
                            Err(error) => {
                                tracing::error!(
                                    error = %error,
                                    "late enrollment left the agent without a usable enrolled \
                                     identity — shutting down for supervisor restart"
                                );
                                supervisor.shutdown().await;
                                process_adapter.drain_and_close_consoles().await;
                                return Err(error.into());
                            }
                        }
                    } else if result.outcome.attempts > 0 {
                        warn!(
                            attempts = result.outcome.attempts,
                            attempt_generation = result.connection_generation,
                            current_generation = connectivity.connection_generation(),
                            "enrollment attempt on a control-plane connection did not \
                             complete; a newer connection (if any) will retry"
                        );
                    }
                }
                Err(error) => {
                    if !(timed_out && error.is_cancelled()) {
                        warn!(
                            error = %error,
                            "late enrollment task failed to join; it will retry on a new \
                             control-plane connection"
                        );
                    }
                }
            }
        }

        // Detect connectivity transition for the log line; the pending queue
        // is flushed by the per-tick drain below on this very tick — outside
        // the cache lock and with a per-dispatch deadline — so the transition
        // itself only needs the log (the pre-#582 dedicated reconnect flush
        // held the cache lock across unbounded dispatch and is subsumed).
        let current_connectivity = connectivity.state();
        let current_generation = connectivity.connection_generation();
        if current_connectivity == ConnectivityState::Connected
            && prev_connectivity != ConnectivityState::Connected
        {
            info!("connectivity restored; pending control-plane messages drain on this tick");
        }
        // #1035: a failed startup enrollment must not need an operator restart.
        // The first Connected tick of each connection generation gets one
        // bounded background attempt. The eligibility probe re-reads the
        // durable marker and token before attempting, so a completed
        // enrollment (or a consumed/absent token) is a no-op.
        if late_enrollment_task.is_none() && current_connectivity == ConnectivityState::Connected {
            let enrollment_complete = cache.lock().await.enrollment_complete;
            if enrollment_complete {
                // No attempt is needed on this connection; do not re-read the
                // token every tick while enrolled.
                late_enrollment.mark_checked(current_generation);
            } else if late_enrollment.needs_attempt(current_generation, true, false)
                && bootstrap_token_readable(&config).await
            {
                late_enrollment.mark_checked(current_generation);
                info!(
                    connection_generation = current_generation,
                    "starting a late enrollment attempt on the control-plane connection"
                );
                late_enrollment_task = Some(spawn_late_enrollment(
                    config.clone(),
                    cache.clone(),
                    stord_backend.clone(),
                    nfs_prober.clone(),
                    current_generation,
                ));
            }
        }
        prev_connectivity = current_connectivity;

        // Publish the outbound tracker state on the cache the inbound RPC
        // server reads. The split-brain guards in `create_vm`/`migrate_vm`
        // consult `cache.connectivity_state`; it starts `Disconnected` and
        // was only ever written by test helpers, so every direct gRPC create
        // or migrate saw a permanently "unreachable" control plane even
        // while heartbeats succeeded. That refused real live migrations at
        // the destination with a misleading split-brain error.
        {
            let mut cache = cache.lock().await;
            cache.connectivity_state = current_connectivity;
        }

        // #582: drain the pending control-plane queue on every tick
        // while connected — migration progress reports (and other
        // unconditional enqueues) would otherwise sit queued until the
        // next reconnect, which never comes during a stable
        // connection. See drain_pending_control_plane_queue for the
        // full rationale and failure handling.
        telemetry = chv_agent_core::control_plane::drain_pending_control_plane_queue(
            &cache,
            &config.cache_path,
            telemetry,
            &mut connectivity,
        )
        .await;

        let now = now_unix_ms();
        // A late enrollment writes the same identity-generation machinery as
        // rotation. Do not start a rotation while that background attempt is
        // still in flight; a task that exceeds its hard deadline is aborted and
        // joined above, so a wedge cannot suppress rotation indefinitely.
        let rotate_due = {
            let cache = cache.lock().await;
            certificate_rotation_allowed(&config, late_enrollment_task.as_ref(), &cache, now)
        };
        if rotate_due {
            match connect_enrollment_client(&cache, &config).await {
                Ok(mut client) => {
                    let node_id = cache.lock().await.node_id.clone();
                    let meta = control_plane_node_api::control_plane_node_api::RequestMeta {
                        operation_id: format!("cert-rotate-{}", tick_count),
                        requested_by: "agent".to_string(),
                        target_node_id: node_id.clone(),
                        desired_state_version: String::new(),
                        request_unix_ms: now,
                    };
                    let migration_address = parsed_migration_advertise_addr(&config);
                    let migration_keys = match migration_request_bundle(&node_id, migration_address)
                    {
                        Ok(bundle) => bundle,
                        Err(error) => {
                            warn!(error = %error, "cannot generate migration TLS CSRs for rotation");
                            None
                        }
                    };
                    let migration_request =
                        migration_request_proto(migration_keys.as_ref(), migration_address);
                    match client
                        .rotate_node_certificate(meta, &node_id, migration_request)
                        .await
                    {
                        Ok(resp) => {
                            match apply_rotation_with_migration_keys(
                                &config,
                                &cache,
                                &resp,
                                migration_keys.as_ref(),
                                StageHooks::default(),
                            )
                            .await
                            {
                                Ok(outcome) => {
                                    info!(
                                        generation = %outcome.generation,
                                        "published a complete rotated identity generation"
                                    );
                                    inventory_reporter.set_migration_tls_paths(
                                        outcome.migration_tls_paths.clone(),
                                    );
                                    if let Err(error) =
                                        refresh_agent_auth_credential(&agent_auth, &config, &cache)
                                            .await
                                    {
                                        tracing::error!(
                                            error = %error,
                                            "rotated identity has no usable per-node credential — \
                                             authentication is fail-closed; shutting down for \
                                             supervisor restart"
                                        );
                                        supervisor.shutdown().await;
                                        process_adapter.drain_and_close_consoles().await;
                                        return Err(error.into());
                                    }
                                    // Only now — the generation is durable,
                                    // validated, pointer-committed, and the
                                    // cache saved — may the live listener
                                    // switch identity. The replacement is read
                                    // from disk and fully parsed first.
                                    if outcome.server_paths.is_some() {
                                        if let Some(grpc) = config.agent.grpc.as_ref() {
                                            match load_tcp_listener_config(grpc, &cache).await {
                                                Ok(tls) => {
                                                    if let Some(tx) = tls_reload_tx.as_ref() {
                                                        if tx.send(tls).is_err() {
                                                            warn!(
                                                                "TCP listener reload receiver is gone; \
                                                                 the rotated identity applies on restart"
                                                            );
                                                        }
                                                    }
                                                }
                                                Err(e) => {
                                                    tracing::error!(
                                                        error = %e,
                                                        "rotated node-server identity failed validation; \
                                                         continuing to serve the previous identity"
                                                    );
                                                }
                                            }
                                        }
                                    }
                                }
                                Err(e) => {
                                    warn!(error = %e, "failed to persist rotated certificate material");
                                }
                            }
                        }
                        Err(e) => {
                            warn!(error = %e, "certificate rotation failed");
                        }
                    }
                }
                Err(e) => {
                    warn!(error = %e, "failed to connect for certificate rotation");
                }
            }
        }

        let stord_ok = match StordClient::connect(&config.stord_socket).await {
            Ok(mut c) => c.health_probe().await.unwrap_or(false),
            Err(_) => false,
        };

        // One nwd RPC per tick: `ListNamespaceState` is exactly what the old
        // `health_probe()` called and discarded. Retain its payload for the
        // telemetry section below — in core-managed mode the legacy network
        // fragment never arrives, so nwd is the only source of observed
        // network state.
        let (nwd_ok, nwd_topology) = match NwdClient::connect(&config.nwd_socket).await {
            Ok(mut c) => match c.list_namespace_state().await {
                Ok(response) => (true, Some(response.items)),
                Err(_) => (false, None),
            },
            Err(_) => (false, None),
        };

        // #562 (Option 1, maintainer ruling 2026-10-08): the host-resource
        // pressure check runs once per tick — the same sysinfo getters the
        // #558 migration verified (memory refresh + root-mount disk probe)
        // — and feeds both consumers the aggregator was designed for: the
        // node-state derivation below (a TenantReady node under the 90%
        // memory / 5 GB disk thresholds degrades) and the /metrics
        // pressure gauges, updated with the rest of MetricsState at the
        // end of the tick so `chv_agent_memory_pressure` /
        // `chv_agent_disk_pressure` stop emitting constant 0. The
        // scrape-time collector in `metrics_server.rs` keeps its own
        // sample for the byte counters — one read per tick, one per
        // scrape, the per-scrape precedent.
        let host_pressure = check_host_resources();

        let mut health = HealthAggregator::new();
        health.update_stord(stord_ok);
        health.update_nwd(nwd_ok);
        health.update_resource_pressure(host_pressure.clone());
        if let Some(owner) = &core_owner {
            // A wedged Core journal must not silently pass for a healthy node:
            // accepted operations would stop executing while the API keeps
            // acknowledging them. A fatal executor termination is included
            // here even though the poller stopped scanning at that point.
            health.update_core_journal(owner.journal_scan_healthy() && !owner.executor_fatal());
        }

        let current_state = reconciler.current_state().await;
        let derived = health.derive_node_state(current_state);
        if derived != current_state {
            let from_str = current_state.as_str().to_string();
            info!(
                from = %from_str,
                to = %derived.as_str(),
                "state transition"
            );
            if let Err(e) = reconciler.transition_state(derived).await {
                warn!(error = %e, "invalid state transition ignored");
            } else {
                {
                    let cache = cache.lock().await;
                    if let Err(e) = cache.save(&config.cache_path).await {
                        warn!(error = %e, "failed to save cache");
                    }
                }
                if derived != NodeState::Degraded {
                    consecutive_health_failures = 0;
                }
                let severity = match derived {
                    NodeState::Failed => "Critical",
                    NodeState::Degraded => "Warning",
                    NodeState::TenantReady => "Info",
                    _ => "Info",
                };
                let (target_node_id, desired_state_version) = {
                    let cache = cache.lock().await;
                    (cache.node_id.clone(), cache.observed_generation.clone())
                };
                let reporter = TelemetryReporter::new(&target_node_id);
                let event = reporter.event_report(
                    control_plane_node_api::control_plane_node_api::RequestMeta {
                        operation_id: format!("state-transition-{}", tick_count),
                        requested_by: "agent".to_string(),
                        target_node_id,
                        desired_state_version,
                        request_unix_ms: now_unix_ms(),
                    },
                    severity,
                    "StateTransition",
                    &format!(
                        "node transitioned from {} to {}",
                        from_str,
                        derived.as_str()
                    ),
                );
                send_or_defer_control_plane_message(
                    &cache,
                    &config.cache_path,
                    &config,
                    &mut telemetry,
                    PendingControlPlaneMessage::event(event),
                    &mut connectivity,
                )
                .await;
            }
        } else if current_state == NodeState::Degraded {
            consecutive_health_failures += 1;
            if consecutive_health_failures >= FAILED_THRESHOLD {
                info!("health failures exceeded threshold, transitioning to Failed");
                if let Err(e) = reconciler.transition_state(NodeState::Failed).await {
                    warn!(error = %e, "failed to transition to Failed");
                } else {
                    {
                        let cache = cache.lock().await;
                        if let Err(e) = cache.save(&config.cache_path).await {
                            warn!(error = %e, "failed to save cache");
                        }
                    }
                    let (target_node_id, desired_state_version) = {
                        let cache = cache.lock().await;
                        (cache.node_id.clone(), cache.observed_generation.clone())
                    };
                    let reporter = TelemetryReporter::new(&target_node_id);
                    let event = reporter.event_report(
                        control_plane_node_api::control_plane_node_api::RequestMeta {
                            operation_id: format!("state-transition-failed-{}", tick_count),
                            requested_by: "agent".to_string(),
                            target_node_id,
                            desired_state_version,
                            request_unix_ms: now_unix_ms(),
                        },
                        "Critical",
                        "StateTransition",
                        "node transitioned to Failed after persistent health degradation",
                    );
                    send_or_defer_control_plane_message(
                        &cache,
                        &config.cache_path,
                        &config,
                        &mut telemetry,
                        PendingControlPlaneMessage::event(event),
                        &mut connectivity,
                    )
                    .await;
                }
                consecutive_health_failures = 0;
            }
        } else {
            consecutive_health_failures = 0;
        }

        let (node_id, node_state, observed_generation, last_error) = {
            let cache = cache.lock().await;
            (
                cache.node_id.clone(),
                cache.node_state.clone(),
                cache.observed_generation.clone(),
                cache.last_error.clone(),
            )
        };
        let reporter = TelemetryReporter::new(&node_id);
        let report = reporter.node_state_report(
            node_state.as_str(),
            observed_generation.as_str(),
            if reconciler.current_state().await == NodeState::TenantReady {
                "Healthy"
            } else {
                "Degraded"
            },
            last_error,
        );
        send_or_defer_control_plane_message(
            &cache,
            &config.cache_path,
            &config,
            &mut telemetry,
            PendingControlPlaneMessage::node_state(report),
            &mut connectivity,
        )
        .await;

        let mut reported = reconciler.reported_vms().await;
        let mut core_authority_vms = std::collections::HashSet::new();
        let mut core_observed_states: std::collections::HashMap<
            String,
            cellhv_core_types::ObservedPowerState,
        > = std::collections::HashMap::new();
        // #368 P1: in core-managed mode, merge the journal's latest-create
        // states into the report set BEFORE emitting — a terminally failed
        // create must report Failed with its public-safe code (never the
        // desired-state phantom), an incomplete create must report Pending,
        // and a failed create with no cache fragment (the projection only
        // follows Succeeded outcomes) must still be reported at all.
        if let Some(owner) = &core_owner {
            match owner.authority().latest_create_states().await {
                Ok(latest) => {
                    for (vm_id, state) in &latest {
                        if state
                            .as_ref()
                            .is_some_and(|state| latest_create_status_is_authority(state.status))
                        {
                            core_authority_vms.insert(vm_id.as_str().to_owned());
                        }
                    }
                    reported = apply_core_create_states(reported, latest);
                }
                Err(error) => {
                    warn!(
                        %error,
                        "failed to read latest create states from the Core authority; \
                         emitting fragment-derived VM states only"
                    );
                }
            }
            match owner.authority().vms().await {
                Ok(vms) => {
                    for vm in vms {
                        core_observed_states
                            .insert(vm.id.as_str().to_owned(), vm.observed_power_state);
                    }
                }
                Err(error) => {
                    warn!(
                        %error,
                        "failed to read Core VM observed power states; \
                         reporting adapter observations without refreshing Core"
                    );
                }
            }
        }
        for vm in reported {
            // Real observation: probe the hypervisor for every reported VM
            // whose Core create authority is not Failed/Pending. This applies
            // to legacy VMs too, so their telemetry carries the adapter's
            // explicit observed power state instead of relying on the desired
            // projection. A live `vm.info` answer keeps its existing mapping;
            // when no live probe is possible, a proven clean stop (no tracked
            // VMM, persisted config, completed `/proc` socket scan, clean
            // stopped/created lifecycle) reports explicit `Stopped` (#1253).
            // Any ambiguous/unknown state reports no explicit observation so
            // the control plane clears any prior observation (fail closed);
            // never guess from desired state. Producer-side convergence is
            // telemetry-tick based: `StopVm` removes the VMM but does not
            // itself write observed power, so the next 5 s telemetry loop
            // tick proves absence and persists/emits `Stopped`. Until that
            // bounded tick completes, a stale observation (or `Unknown`)
            // remains and the BFF restore gate fails closed rather than
            // inferring `Stopped` from desired state. Core-authority VMs
            // (failed/in-flight create) skip the probe and report Core's
            // persisted observation—or empty when Unknown/missing—so the
            // control plane never keeps a stale Running. On Core-managed
            // nodes an observation also refreshes Core's persisted observed
            // state when it changed (including clearing it to Unknown on
            // genuine ambiguity), so migration acceptance and post-restart
            // adoption see real state.
            let mut memory_actual_bytes = None;
            let observed_power_state = if !core_authority_vms.contains(&vm.vm_id) {
                let lifecycle = if vm_lifecycle_allows_proven_stopped(
                    &vm.runtime_status,
                    &vm.health_status,
                    vm.last_error.as_deref(),
                ) {
                    VmPowerLifecycle::CleanStoppedOrCreated
                } else {
                    VmPowerLifecycle::Other
                };
                let observation = process_adapter
                    .observed_vm_power(&vm.vm_id, lifecycle)
                    .await;
                let (wire, observed_to_persist, memory_actual) = map_observed_vm_power(observation);
                memory_actual_bytes = memory_actual;
                if let Some(owner) = &core_owner {
                    match observed_to_persist {
                        Some(observed) => {
                            if core_observed_states.get(&vm.vm_id).copied() != Some(observed) {
                                match cellhv_core_types::VmId::new(&vm.vm_id) {
                                    Ok(vm_id) => {
                                        if let Err(error) = owner
                                            .authority()
                                            .persist_observed_vm_state(vm_id, observed)
                                            .await
                                        {
                                            warn!(
                                                vm_id = %vm.vm_id,
                                                %error,
                                                "failed to refresh Core observed VM power state from adapter; continuing"
                                            );
                                        } else {
                                            core_observed_states.insert(vm.vm_id.clone(), observed);
                                        }
                                    }
                                    Err(error) => {
                                        warn!(
                                            vm_id = %vm.vm_id,
                                            %error,
                                            "cannot refresh Core observed VM power state for invalid vm id; continuing"
                                        );
                                    }
                                }
                            }
                        }
                        None => {
                            if let Some(current) = core_observed_states.get(&vm.vm_id).copied() {
                                if current != cellhv_core_types::ObservedPowerState::Unknown {
                                    match cellhv_core_types::VmId::new(&vm.vm_id) {
                                        Ok(vm_id) => {
                                            if let Err(error) = owner
                                                .authority()
                                                .persist_observed_vm_state(
                                                    vm_id,
                                                    cellhv_core_types::ObservedPowerState::Unknown,
                                                )
                                                .await
                                            {
                                                warn!(
                                                    vm_id = %vm.vm_id,
                                                    %error,
                                                    "failed to clear Core observed VM power state after failed adapter probe; continuing"
                                                );
                                            } else {
                                                core_observed_states.insert(
                                                    vm.vm_id.clone(),
                                                    cellhv_core_types::ObservedPowerState::Unknown,
                                                );
                                            }
                                        }
                                        Err(error) => {
                                            warn!(
                                                vm_id = %vm.vm_id,
                                                %error,
                                                "cannot clear Core observed VM power state for invalid vm id; continuing"
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                wire
            } else {
                core_observed_states
                    .get(&vm.vm_id)
                    .copied()
                    .map(observed_power_state_wire)
                    .unwrap_or_default()
                    .to_string()
            };
            let mut counters = control_plane_node_api::control_plane_node_api::VmStateReport {
                node_id: node_id.clone(),
                vm_id: vm.vm_id.clone(),
                runtime_status: vm.runtime_status.clone(),
                observed_generation: vm.observed_generation.clone(),
                // #1032: legacy telemetry emits the runtime record's observed
                // health (Unknown until a start is observed, Healthy after a
                // successful start, Unhealthy after a recorded failure). A VM
                // whose explicit start timed out is Running + Unhealthy with
                // the typed BOOT_DID_NOT_EXECUTE last_error, never a healthy
                // Running phantom. Core-managed telemetry reports desired
                // runtime_status plus the separate explicit observed-power
                // field; health stays honestly Unknown when unmeasured.
                health_status: if core_owner.is_some() {
                    "Unknown"
                } else {
                    vm.health_status.as_str()
                }
                .to_string(),
                last_error: vm.last_error.unwrap_or_default(),
                reported_unix_ms: now_unix_ms(),
                cpu_percent: 0.0,
                memory_bytes_used: 0,
                // Configured guest memory is configuration, not a
                // measurement — the spec (VmRecord) is authoritative
                // here; the sampler's measured host-accounted used
                // bytes fill the field below.
                memory_bytes_total: vm.memory_bytes as i64,
                disk_bytes_read: 0,
                disk_bytes_written: 0,
                net_bytes_rx: 0,
                net_bytes_tx: 0,
                observed_power_state,
                // #1254: same-probe live `vm.info.memory_actual_size`; None
                // when the runtime did not report it (never fabricated).
                memory_actual_bytes,
            };

            if vm.runtime_status == "Running" {
                if let Ok(c) = reconciler.vm_runtime().vm_counters(&vm.vm_id).await {
                    counters.cpu_percent = c.cpu_percent;
                    counters.memory_bytes_used = c.memory_bytes_used as i64;
                    // memory_bytes_total stays the spec-derived value
                    // above: the adapter returns 0 for it by contract
                    // (configuration, not measurement — see VmCounters'
                    // field docs), so overwriting here would zero the
                    // configured total for every Running VM.
                    counters.disk_bytes_read = c.disk_bytes_read as i64;
                    counters.disk_bytes_written = c.disk_bytes_written as i64;
                    counters.net_bytes_rx = c.net_bytes_rx as i64;
                    counters.net_bytes_tx = c.net_bytes_tx as i64;
                }
            }

            send_or_defer_control_plane_message(
                &cache,
                &config.cache_path,
                &config,
                &mut telemetry,
                PendingControlPlaneMessage::vm_state(counters),
                &mut connectivity,
            )
            .await;
        }

        let volume_states = {
            let cache = cache.lock().await;
            chv_agent_core::telemetry::volume_states_for_tick_from_cache(&cache)
        };
        for (volume_id, state) in volume_states {
            let vol_report = reporter.volume_state_report(
                &volume_id,
                state.runtime_status,
                state.observed_generation.as_str(),
                // The agent cannot measure per-volume health; report the
                // shared unknown casing instead of inventing "Healthy".
                "unknown",
                state.attached_vm_id.as_deref(),
            );
            send_or_defer_control_plane_message(
                &cache,
                &config.cache_path,
                &config,
                &mut telemetry,
                PendingControlPlaneMessage::volume_state(vol_report),
                &mut connectivity,
            )
            .await;
        }

        let fragment_generations: std::collections::HashMap<String, String> = {
            let cache = cache.lock().await;
            cache
                .network_fragments
                .iter()
                .map(|(k, v)| (k.clone(), v.generation.clone()))
                .collect()
        };

        // #794: nwd is the data-plane authority. In core-managed mode the
        // control plane never sends the legacy network fragment, so the old
        // fragment-only loop reported nothing and networks stayed Pending.
        // Report topology plus any fragment-only ids (a partial nwd view must
        // not make a legacy network stop refreshing); fall back to fragments
        // alone only when nwd is unreachable or reports no topology.
        let network_reports = match nwd_topology {
            Some(items) if !items.is_empty() => {
                chv_agent_core::telemetry::network_state_reports_for_tick(
                    &reporter,
                    &items,
                    &fragment_generations,
                )
            }
            _ => chv_agent_core::telemetry::network_state_reports_from_fragments(
                &reporter,
                &fragment_generations,
            ),
        };
        for net_report in network_reports {
            send_or_defer_control_plane_message(
                &cache,
                &config.cache_path,
                &config,
                &mut telemetry,
                PendingControlPlaneMessage::network_state(net_report),
                &mut connectivity,
            )
            .await;
        }

        tick_count += 1;
        if inventory_report_due(tick_count) {
            let op_id = format!("inventory-{}", tick_count);
            // Best-effort fabric identity (ADR-021): a transient nwd outage
            // must not block the periodic inventory report; the empty
            // identity is re-reported on the next cycle.
            let fabric_identity =
                chv_agent_core::inventory::fetch_fabric_identity(&config.nwd_socket).await;
            // E07.1c: one bounded probe per inventory cycle, before the
            // report is built. A failed probe must never skip or fail the
            // inventory send.
            let nfs_report = chv_agent_core::nfs_advertisement::probe_for_inventory(
                &config.storage.nfs,
                &stord_backend.backend_class,
                &nfs_prober,
            )
            .await;
            let inv = inventory_reporter
                .build_inventory_with_nfs_and_fabric_identity(fabric_identity, nfs_report.as_ref());
            let ver = inventory_reporter.build_versions();
            let inv_req =
                control_plane_node_api::control_plane_node_api::ReportNodeInventoryRequest {
                    meta: Some(
                        control_plane_node_api::control_plane_node_api::RequestMeta {
                            operation_id: op_id.clone(),
                            requested_by: "agent".to_string(),
                            target_node_id: node_id.clone(),
                            desired_state_version: String::new(),
                            request_unix_ms: now_unix_ms(),
                        },
                    ),
                    inventory: Some(inv),
                };
            send_or_defer_control_plane_message(
                &cache,
                &config.cache_path,
                &config,
                &mut telemetry,
                PendingControlPlaneMessage::node_inventory(inv_req),
                &mut connectivity,
            )
            .await;

            let ver_req =
                control_plane_node_api::control_plane_node_api::ReportServiceVersionsRequest {
                    meta: Some(
                        control_plane_node_api::control_plane_node_api::RequestMeta {
                            operation_id: op_id,
                            requested_by: "agent".to_string(),
                            target_node_id: node_id.clone(),
                            desired_state_version: String::new(),
                            request_unix_ms: now_unix_ms(),
                        },
                    ),
                    versions: Some(ver),
                };
            send_or_defer_control_plane_message(
                &cache,
                &config.cache_path,
                &config,
                &mut telemetry,
                PendingControlPlaneMessage::service_versions(ver_req),
                &mut connectivity,
            )
            .await;
        }

        if let Err(e) = reconciler.run_once().await {
            warn!(error = %e, "reconcile tick failed");
            consecutive_reconcile_failures += 1;
            let backoff_secs = std::cmp::min(1u64 << consecutive_reconcile_failures.min(6), 60);
            tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
        } else {
            consecutive_reconcile_failures = 0;
        }

        // Periodically persist cache so gRPC mutations are durable even without state transitions.
        {
            let cache = cache.lock().await;
            if let Err(e) = cache.save(&config.cache_path).await {
                warn!(error = %e, "failed to save cache");
            }
        }

        // Update metrics state for Prometheus scraping
        {
            let mut ms = metrics_state.lock().await;
            ms.node_id = cache.lock().await.node_id.clone();
            ms.node_state = reconciler.current_state().await.as_str().to_string();
            ms.vm_count = reconciler.reported_vms().await.len();
            ms.tick_count = tick_count;
            ms.reconcile_failures = consecutive_reconcile_failures;
            ms.health_failures = consecutive_health_failures;
            let cp_snapshot = connectivity.metrics_snapshot(now_unix_ms());
            ms.cp_connectivity_state = cp_snapshot.state;
            ms.cp_disconnected_duration_ms = cp_snapshot.disconnected_duration_ms;
            ms.cp_consecutive_failures = cp_snapshot.consecutive_failures;
            ms.cp_total_deferred_messages = cp_snapshot.total_deferred_messages;
            // #562: the same per-tick pressure sample the health
            // derivation consumed above — the gauges and the derived node
            // state can never disagree about which sample they saw.
            ms.disk_pressure = host_pressure.disk_pressure;
            ms.memory_pressure = host_pressure.memory_pressure;
            // Core journal health: emitted only when the core-managed owner
            // exists (legacy mode has no journal poller — the metrics are
            // absent, not zeroed).
            ms.core_journal = core_owner.as_ref().map(|owner| {
                chv_agent_core::metrics_server::CoreJournalMetrics {
                    scan_failures_total: owner.journal_scan_failures(),
                    healthy: owner.journal_scan_healthy() && !owner.executor_fatal(),
                    inspect_required: owner.journal_inspect_required_count(),
                }
            });
        }
    }

    // VMs outlive the agent: convert process exit into a clean close of
    // every live serial connection so a running guest cannot be frozen
    // by the exit itself (cloud-hypervisor v43 serial-manager defect —
    // see ProcessCloudHypervisorAdapter::drain_and_close_consoles).
    // Runs as the last act: the core owner / supervisor shutdown above
    // (and the executor's bounded drain inside it) can keep lifecycle
    // ops and console traffic alive until this point.
    process_adapter.drain_and_close_consoles().await;

    Ok(())
}

/// Resolve the agent's `/metrics` listener address. An explicit `metrics_bind`
/// is honored verbatim; only an unset key falls back to loopback.
fn resolve_metrics_bind(configured: Option<&str>) -> String {
    configured.unwrap_or(DEFAULT_METRICS_BIND).to_string()
}

/// Native monitoring sampler wiring (gate G1, #602).
mod monitoring;

#[cfg(test)]
mod tests {
    use super::*;
    use control_plane_node_api::control_plane_node_api as proto;
    use proto::enrollment_service_server::{EnrollmentService, EnrollmentServiceServer};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::oneshot;
    use tokio_stream::wrappers::TcpListenerStream;
    use tonic::transport::server::{TcpConnectInfo, TlsConnectInfo};
    use tonic::transport::{Certificate, Identity, ServerTlsConfig};
    use tonic::{Request, Response, Status};

    #[test]
    fn register_configured_firmware_materializes_into_node_local_store() {
        let directory = tempfile::tempdir().unwrap();
        let runtime_root = directory.path().join("chv-data");
        let runtime_dir = runtime_root.join("agent");
        let firmware = directory.path().join("firmware.fd");
        let fw_bytes = b"test-firmware-bytes";
        std::fs::write(&firmware, fw_bytes).unwrap();

        let mut config = AgentConfig {
            runtime_dir: runtime_dir.clone(),
            firmware_path: firmware,
            ..Default::default()
        };

        let artifact =
            register_configured_firmware(&config).expect("firmware registration must succeed");
        let store =
            chv_agent_runtime_ch::boot_artifacts::boot_artifact_store_for_runtime_dir(&runtime_dir);
        assert_eq!(store.root(), runtime_root.join("boot-artifacts"));
        assert_eq!(artifact.size_bytes, fw_bytes.len() as u64);
        let resolved = store
            .resolve_firmware(&artifact)
            .expect("registered firmware must resolve from the node-local store");
        assert_eq!(std::fs::read(resolved).unwrap(), fw_bytes);

        // Missing configured firmware is fail-soft: v1 firmware dispatch fails
        // closed later instead of blocking agent startup.
        config.firmware_path = directory.path().join("missing.fd");
        assert!(register_configured_firmware(&config).is_none());
    }

    #[test]
    fn observed_power_state_from_ch_state_maps_all_states() {
        use cellhv_core_types::ObservedPowerState;
        assert_eq!(
            observed_power_state_from_ch_state("Running"),
            ("Running", ObservedPowerState::Running)
        );
        assert_eq!(
            observed_power_state_from_ch_state("Paused"),
            ("Paused", ObservedPowerState::Paused)
        );
        assert_eq!(
            observed_power_state_from_ch_state("Shutdown"),
            ("Stopped", ObservedPowerState::Stopped)
        );
        assert_eq!(
            observed_power_state_from_ch_state("Created"),
            ("Created", ObservedPowerState::Created)
        );
        assert_eq!(
            observed_power_state_from_ch_state("BreakPoint"),
            ("Created", ObservedPowerState::Created)
        );
    }

    #[test]
    fn observed_power_state_wire_maps_core_states_and_clears_unknown() {
        use cellhv_core_types::ObservedPowerState;
        assert_eq!(
            observed_power_state_wire(ObservedPowerState::Running),
            "Running"
        );
        assert_eq!(
            observed_power_state_wire(ObservedPowerState::Paused),
            "Paused"
        );
        assert_eq!(
            observed_power_state_wire(ObservedPowerState::Stopped),
            "Stopped"
        );
        assert_eq!(
            observed_power_state_wire(ObservedPowerState::Created),
            "Created"
        );
        assert_eq!(
            observed_power_state_wire(ObservedPowerState::Failed),
            "Failed"
        );
        assert_eq!(
            observed_power_state_wire(ObservedPowerState::Unknown),
            "",
            "unknown Core observation must clear control-plane state (fail closed)"
        );
    }

    #[test]
    fn map_observed_vm_power_reports_explicit_stopped_only_for_proven_stop() {
        use cellhv_core_types::ObservedPowerState;
        let (wire, observed, memory) = map_observed_vm_power(ObservedVmPower::ProvenStopped);
        assert_eq!(wire, "Stopped");
        assert_eq!(observed, Some(ObservedPowerState::Stopped));
        assert_eq!(
            memory, None,
            "proven absence must not fabricate live memory"
        );

        let (wire, observed, memory) = map_observed_vm_power(ObservedVmPower::Unknown);
        assert_eq!(wire, "");
        assert_eq!(observed, None, "unknown must clear Core observed state");
        assert_eq!(memory, None);

        let (wire, observed, memory) = map_observed_vm_power(ObservedVmPower::Live {
            state: "Running".to_string(),
            memory_actual_bytes: Some(3072),
        });
        assert_eq!(wire, "Running");
        assert_eq!(observed, Some(ObservedPowerState::Running));
        assert_eq!(memory, Some(3072));

        // Stale Running followed by a proven clean stop transitions
        // truthfully to explicit Stopped (the loop persists the change).
        let (wire, observed, _) = map_observed_vm_power(ObservedVmPower::Live {
            state: "Running".to_string(),
            memory_actual_bytes: None,
        });
        assert_eq!(
            (wire.as_str(), observed),
            ("Running", Some(ObservedPowerState::Running))
        );
        let (wire, observed, _) = map_observed_vm_power(ObservedVmPower::ProvenStopped);
        assert_eq!(
            (wire.as_str(), observed),
            ("Stopped", Some(ObservedPowerState::Stopped))
        );
    }

    #[test]
    fn vm_lifecycle_allows_proven_stopped_only_for_clean_stopped_or_created() {
        assert!(vm_lifecycle_allows_proven_stopped(
            "Stopped", "Unknown", None
        ));
        assert!(vm_lifecycle_allows_proven_stopped(
            "Created", "Healthy", None
        ));
        assert!(vm_lifecycle_allows_proven_stopped(
            "stopped", "unknown", None
        ));
        for (runtime, health, error) in [
            ("Running", "Healthy", None),
            ("Paused", "Healthy", None),
            ("Failed", "Unknown", Some("CREATE_FAILED")),
            ("Pending", "Unknown", None),
            ("Starting", "Unknown", None),
            ("Stopping", "Unknown", None),
            ("Unknown", "Unknown", None),
            ("Stopped", "Unhealthy", None),
            ("Created", "Unknown", Some("BOOT_DID_NOT_EXECUTE")),
        ] {
            assert!(
                !vm_lifecycle_allows_proven_stopped(runtime, health, error),
                "{runtime}/{health}/{error:?} must fail closed"
            );
        }
    }

    #[test]
    fn latest_create_authority_statuses_are_failed_and_in_flight_only() {
        use cellhv_core_types::OperationStatus;
        for status in [
            OperationStatus::Failed,
            OperationStatus::Unsupported,
            OperationStatus::Accepted,
            OperationStatus::Running,
        ] {
            assert!(latest_create_status_is_authority(status), "{status:?}");
        }
        assert!(!latest_create_status_is_authority(
            OperationStatus::Succeeded
        ));
    }

    #[test]
    fn enrollment_is_eligible_only_when_incomplete_and_token_readable() {
        assert!(should_attempt_enrollment(false, true));
        assert!(!should_attempt_enrollment(true, true));
        assert!(!should_attempt_enrollment(false, false));
        assert!(!should_attempt_enrollment(true, false));
    }

    #[test]
    fn direct_dispatch_drops_permanent_errors_and_defers_transient_ones() {
        let status = |code| ChvError::GrpcStatus {
            code,
            message: "refused".to_string(),
        };
        for error in [
            status(tonic::Code::NotFound),
            ChvError::InvalidArgument {
                field: "pending_control_plane_message".to_string(),
                reason: "truncated protobuf".to_string(),
            },
        ] {
            assert_eq!(
                direct_dispatch_action(&error),
                DirectDispatchAction::Drop,
                "{error:?} must be dropped on the direct path"
            );
        }
        for error in [
            status(tonic::Code::Unavailable),
            ChvError::ControlPlaneUnavailable {
                reason: "connection refused".to_string(),
            },
        ] {
            assert_eq!(
                direct_dispatch_action(&error),
                DirectDispatchAction::Defer,
                "{error:?} must be deferred on the direct path"
            );
        }
    }

    /// Spawn a plaintext tonic endpoint that registers only the enrollment
    /// service, so direct dispatches to the telemetry/inventory services fail
    /// with `UNIMPLEMENTED` (a transient refusal).
    async fn spawn_enrollment_only_control_plane(
    ) -> (String, oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let server = tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(EnrollmentServiceServer::new(MockBootstrapService {
                    expected_peer_der: Vec::new(),
                    reports: Default::default(),
                }))
                .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                    shutdown_rx.await.ok();
                })
                .await
                .unwrap();
        });
        (format!("http://{addr}"), shutdown_tx, server)
    }

    /// The direct path must drop a permanent refusal without any connectivity
    /// transition, not merely without counter changes. `vec![0xFF]` is invalid
    /// protobuf, so decoding fails as `ChvError::InvalidArgument` before any
    /// RPC; the shared classifier tests pin the node3 `NotFound` case to the
    /// same permanent category.
    #[tokio::test]
    async fn direct_dispatch_drops_permanent_error_without_touching_connectivity() {
        let (endpoint, shutdown_tx, server) = spawn_enrollment_only_control_plane().await;
        let client = ControlPlaneClient::new(endpoint, None, None, None)
            .await
            .unwrap();
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let cache_path = dir.path().join("agent-cache.json");
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        // Start Connected and stamp a sentinel success so an unexpected
        // internal record_success(now_unix_ms()) would change both the
        // generation and the recorded timestamp.
        let mut connectivity = ConnectivityTracker::new();
        connectivity.record_success(0);
        let generation_before = connectivity.connection_generation();
        let last_success_before = connectivity.last_successful_contact_ms();
        let config = AgentConfig::default();
        let message = PendingControlPlaneMessage {
            kind: chv_agent_core::cache::PendingControlPlaneMessageKind::VmStateReport,
            payload: vec![0xFF],
        };
        let mut telemetry = Some(client);

        send_or_defer_control_plane_message(
            &cache,
            &cache_path,
            &config,
            &mut telemetry,
            message,
            &mut connectivity,
        )
        .await;

        assert!(
            telemetry.is_some(),
            "a permanent refusal must keep the client"
        );
        assert!(
            cache
                .lock()
                .await
                .pending_control_plane_messages()
                .is_empty(),
            "a permanent refusal must not be re-enqueued"
        );
        assert_eq!(connectivity.state(), ConnectivityState::Connected);
        assert_eq!(
            connectivity.connection_generation(),
            generation_before,
            "a permanent refusal must not open a new connection generation"
        );
        assert_eq!(
            connectivity.last_successful_contact_ms(),
            last_success_before,
            "a permanent refusal must not record a success"
        );
        assert_eq!(connectivity.last_successful_contact_ms(), Some(0));
        assert_eq!(connectivity.consecutive_failures(), 0);
        assert_eq!(connectivity.total_deferred_messages(), 0);

        shutdown_tx.send(()).ok();
        server.await.unwrap();
    }

    /// A transient refusal must still defer exactly as before: the endpoint has
    /// no telemetry service, so `report_node_state` returns `UNIMPLEMENTED`,
    /// which is not in the permanent set.
    #[tokio::test]
    async fn direct_dispatch_defers_transient_error_and_records_failure() {
        let (endpoint, shutdown_tx, server) = spawn_enrollment_only_control_plane().await;
        let client = ControlPlaneClient::new(endpoint, None, None, None)
            .await
            .unwrap();
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let cache_path = dir.path().join("agent-cache.json");
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        let mut connectivity = ConnectivityTracker::new();
        let config = AgentConfig::default();
        let message = PendingControlPlaneMessage::node_state(proto::NodeStateReport::default());
        let mut telemetry = Some(client);

        send_or_defer_control_plane_message(
            &cache,
            &cache_path,
            &config,
            &mut telemetry,
            message,
            &mut connectivity,
        )
        .await;

        assert!(
            telemetry.is_none(),
            "a transient refusal must drop the client"
        );
        assert_eq!(
            cache.lock().await.pending_control_plane_messages().len(),
            1,
            "a transient refusal must be re-enqueued"
        );
        assert_eq!(connectivity.total_deferred_messages(), 1);
        assert_eq!(connectivity.consecutive_failures(), 1);

        shutdown_tx.send(()).ok();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn enrollment_retries_stop_on_success() {
        let attempts = std::cell::Cell::new(0usize);
        let outcome = run_enrollment_retries(
            &[],
            || async { true },
            || async {
                attempts.set(attempts.get() + 1);
                true
            },
        )
        .await;
        assert!(outcome.completed);
        assert_eq!(outcome.attempts, 1);
        assert_eq!(attempts.get(), 1);
    }

    #[tokio::test]
    async fn enrollment_retries_exhaust_the_bounded_schedule() {
        let delays = [Duration::ZERO; 2];
        let attempts = std::cell::Cell::new(0usize);
        let outcome = run_enrollment_retries(
            &delays,
            || async { true },
            || async {
                attempts.set(attempts.get() + 1);
                false
            },
        )
        .await;
        assert!(!outcome.completed);
        assert_eq!(outcome.attempts, delays.len() + 1);
        assert_eq!(attempts.get(), delays.len() + 1);
    }

    #[tokio::test]
    async fn enrollment_retries_do_not_attempt_when_already_complete() {
        let attempts = std::cell::Cell::new(0usize);
        let outcome = run_enrollment_retries(
            &ENROLLMENT_RETRY_DELAYS,
            || async { false },
            || async {
                attempts.set(attempts.get() + 1);
                true
            },
        )
        .await;
        assert!(!outcome.completed);
        assert_eq!(outcome.attempts, 0);
        assert_eq!(attempts.get(), 0);
    }

    #[tokio::test]
    async fn enrollment_retries_do_not_attempt_without_a_token() {
        let attempts = std::cell::Cell::new(0usize);
        let token_readable = false;
        let outcome = run_enrollment_retries(
            &ENROLLMENT_RETRY_DELAYS,
            || async move { should_attempt_enrollment(false, token_readable) },
            || async {
                attempts.set(attempts.get() + 1);
                true
            },
        )
        .await;
        assert!(!outcome.completed);
        assert_eq!(outcome.attempts, 0);
        assert_eq!(attempts.get(), 0);
    }

    #[tokio::test]
    async fn enrollment_retries_stop_when_eligibility_flips_after_a_failure() {
        // Mirrors a concurrent finalize: a marker becomes durable between the
        // failed attempt and the next eligibility probe, so no second token
        // attempt is made.
        let eligible = std::cell::Cell::new(true);
        let outcome = run_enrollment_retries(
            &[Duration::ZERO; 2],
            || async { eligible.get() },
            || async {
                eligible.set(false);
                false
            },
        )
        .await;
        assert!(!outcome.completed);
        assert_eq!(outcome.attempts, 1);
    }

    #[tokio::test]
    async fn enrollment_retries_fail_then_succeed_stop_the_schedule() {
        let delays = [Duration::ZERO; 3];
        let attempts = std::cell::Cell::new(0usize);
        let outcome = run_enrollment_retries(
            &delays,
            || async { true },
            || async {
                attempts.set(attempts.get() + 1);
                attempts.get() >= 2
            },
        )
        .await;
        assert!(outcome.completed);
        assert_eq!(outcome.attempts, 2);
        assert_eq!(attempts.get(), 2);
    }

    #[test]
    fn late_enrollment_guard_allows_one_attempt_per_connection_generation() {
        let mut guard = LateEnrollmentState::default();
        assert!(guard.needs_attempt(1, true, false));
        assert!(!guard.needs_attempt(1, false, false));
        assert!(!guard.needs_attempt(1, true, true));

        guard.mark_checked(1);
        assert!(!guard.needs_attempt(1, true, false));
        assert!(
            guard.needs_attempt(2, true, false),
            "a new connection generation re-arms late enrollment"
        );
        guard.mark_checked(2);
        assert!(!guard.needs_attempt(2, true, false));
    }

    #[test]
    fn enrollment_retry_production_call_sites_are_wired() {
        // Executing the real sites needs a live control plane. Pin the
        // production wiring instead: the per-connection guard, the background
        // task, both retry call sites, the attempt call sites, and the exact
        // timeout wrappers (the constants also appear in imports/comments, so
        // matching their names alone would not prove they wrap anything).
        let source = include_str!("main.rs");
        let production = source
            .split("#[cfg(test)]\nmod tests {")
            .next()
            .expect("production module before tests");
        let compact: String = production
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect();
        assert!(production.contains("struct LateEnrollmentState"));
        assert!(production.contains("fn spawn_late_enrollment("));
        assert!(production.contains(") -> LateEnrollmentTask {"));
        assert!(production.contains("fn abort_and_join("));
        assert!(compact.contains(
            "poll_late_enrollment_task(&mutlate_enrollment_task,LATE_ENROLLMENT_TASK_TIMEOUT)"
        ));
        assert!(compact.contains(
            "certificate_rotation_allowed(&config,late_enrollment_task.as_ref(),&cache,now)"
        ));
        assert!(compact.contains("spawn_late_enrollment("));
        assert!(compact.contains("late_enrollment_task=Some(spawn_late_enrollment("));
        assert!(compact.contains("run_enrollment_retries(&[],"));
        assert!(production.contains("async fn run_enrollment_retries<"));
        assert!(
            production
                .matches("attempt_enrollment(&config, &cache, &stord_backend, &nfs_prober)")
                .count()
                >= 2
        );
        assert!(compact.contains("tokio::time::timeout(ENROLLMENT_INVENTORY_TIMEOUT,async{"));
        assert!(compact.contains(
            "tokio::time::timeout(CONTROL_PLANE_CONNECT_TIMEOUT,EnrollmentClient::connect_with_tls("
        ));
        assert!(compact.contains(
            "tokio::time::timeout(ENROLLMENT_RPC_TIMEOUT,client.enroll_node(token,inventory,versions,migration_request),"
        ));
        assert!(compact.contains(
            "tokio::time::timeout(ENROLLMENT_RPC_TIMEOUT,report_enrollment_result(config,&cache_snapshot,&resp,persisted),"
        ));
    }

    fn core_config(directory: &tempfile::TempDir) -> AgentConfig {
        let cache = directory.path().join("cache");
        let core = directory.path().join("core");
        let run = directory.path().join("run");
        for path in [&cache, &core, &run] {
            std::fs::create_dir(path).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let runtime = run.join("runtime");
        std::fs::create_dir(&runtime).unwrap();
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
        AgentConfig {
            authority_mode: AgentAuthorityMode::CoreNative,
            cache_path: cache.join("agent-cache.json"),
            core_store_path: core.join("core.db"),
            core_archive_path: core.join("node-cache.archive"),
            core_api_socket_path: run.join("core.sock"),
            node_id: "native-test-host".to_owned(),
            runtime_dir: run.join("runtime"),
            ..AgentConfig::default()
        }
    }

    fn core_managed_config(directory: &tempfile::TempDir) -> AgentConfig {
        let mut config = core_config(directory);
        config.authority_mode = AgentAuthorityMode::CoreManaged;
        config.runtime_dir = directory.path().join("runtime");
        std::fs::create_dir(&config.runtime_dir).unwrap();
        std::fs::set_permissions(&config.runtime_dir, std::fs::Permissions::from_mode(0o700))
            .unwrap();
        config
    }

    fn startup_vm_definition(id: &str) -> cellhv_core_types::VmDefinition {
        use cellhv_core_types::{
            BootSpec, ComputeSpec, ObservedPowerState, RequestedPowerState, ResourceVersion,
            VmDefinition, VmId,
        };
        VmDefinition {
            balloon: None,
            id: VmId::new(id).unwrap(),

            display_name: None,
            description: None,
            labels: std::collections::BTreeMap::new(),
            name: format!("{id}-guest"),
            boot: BootSpec::new("/kernel").unwrap(),
            compute: ComputeSpec::new(1, 1024).unwrap(),
            storage: Vec::new(),
            networks: Vec::new(),
            requested_power_state: RequestedPowerState::Stopped,
            observed_power_state: ObservedPowerState::Unknown,
            resource_version: ResourceVersion::new(1).unwrap(),
            cloud_init_userdata: None,
            hypervisor_tuning: None,
            vsock: None,
            platform: None,
            media: Vec::new(),
            boot_order: Vec::new(),
        }
    }

    fn startup_migration_vm_definition(id: &str) -> cellhv_core_types::VmDefinition {
        use cellhv_core_types::{
            HypervisorTuning, NetworkAttachmentL2, NetworkAttachmentRef, StorageAttachmentRef,
        };
        let mut definition = startup_vm_definition(id);
        definition.storage = vec![StorageAttachmentRef {
            attachment_id: "vol-0".to_owned(),
            storage_ref: "vol-0".to_owned(),
            read_only: false,
            size_bytes: None,
            seed_from: None,
            backend_class: Some("nfs".to_owned()),
            nfs_mount_path: Some("/mnt/chv-shared".to_owned()),
            nfs_fsid: Some("0x5f3a1c2b0000000a".to_owned()),
            image_type: Some("raw".to_owned()),
            migratable: Some(true),
            direct: Some(true),
            locator: None,
            qos: None,
        }];
        definition.networks = vec![NetworkAttachmentRef {
            attachment_id: "nic-0".to_owned(),
            network_ref: "net-0".to_owned(),
            mac_address: None,
            addressing: None,
            firewall_policy_json: None,
            l2: Some(NetworkAttachmentL2 {
                vlan_id: None,
                uplink_iface: Some("eth1".to_owned()),
                l2_segment_id: Some("seg-a".to_owned()),
                mtu: None,
                dhcp_mode: Some("external".to_owned()),
                migratable: true,
                role: Some("tenant".to_owned()),
            }),
        }];
        definition.hypervisor_tuning = Some(HypervisorTuning {
            memory_shared: Some(true),
            ..HypervisorTuning::default()
        });
        definition
    }

    /// Seed a cleaned destination staging tombstone (with its preserved
    /// storage/network attachment projection) through the production staging
    /// acceptance and cleanup path, then release the startup runtime lease
    /// before the test invokes `start_core_managed`.
    fn seed_cleaned_staging_tombstone(config: &AgentConfig, vm_id: &str, migration_id: &str) {
        use cellhv_core_store::{AcceptMigration, CoreStore, MigrationAccept};
        use cellhv_core_types::{
            canonical_request_fingerprint, HostId, IdempotencyKey, MigrationId, MigrationMode,
            MigrationRole, Operation, OperationId, OperationKind, OperationRequestMetadata,
            OperationStatus, OperationSubject, ResourceVersion, VmId,
        };

        let paths = cellhv_core_startup::StartupPaths {
            node_cache: config.cache_path.clone(),
            core_database: config.core_store_path.clone(),
            node_cache_archive: config.core_archive_path.clone(),
        };
        drop(
            cellhv_core_startup::StartupTransaction::begin(&paths)
                .unwrap()
                .activate(Some(config.node_id.clone()), None)
                .unwrap(),
        );

        let vm = VmId::new(vm_id).unwrap();
        let definition = startup_migration_vm_definition(vm_id);
        let request = serde_json::json!({
            "command": {
                "command": "migrate_vm",
                "migration_id": migration_id,
                "vm_id": vm_id,
                "role": "destination",
                "peer_node_id": "peer-node-1",
                "mode": "shared_storage_memory",
                "expected_placement_generation": 3,
                "handoff_epoch": 4,
                "receiver_url": "tcp://10.0.0.1:49200",
                "destination_vm_definition": serde_json::to_value(&definition).unwrap(),
            },
            "expected_vm_version": 1,
        });
        let operation_id =
            OperationId::new(format!("migration:{migration_id}:destination")).unwrap();
        let operation = Operation {
            id: operation_id.clone(),
            kind: OperationKind::MigrateVm,
            subject: OperationSubject::Vm(vm.clone()),
            status: OperationStatus::Accepted,
            request_fingerprint: canonical_request_fingerprint(&request).unwrap(),
            attempt_count: 0,
            max_attempts: 3,
        };
        let migration = MigrationId::new(migration_id).unwrap();
        let peer = HostId::new("peer-node-1").unwrap();
        let key = IdempotencyKey::new(format!("key-{migration_id}")).unwrap();
        let metadata = OperationRequestMetadata {
            requested_by: "startup-test".to_owned(),
            external_operation_id: format!("startup-{migration_id}"),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        };
        let mut store = CoreStore::open_existing(&config.core_store_path).unwrap();
        store
            .accept_migration_operation(&AcceptMigration {
                operation: &operation,
                request: &request,
                metadata: &metadata,
                idempotency_scope: "startup-test",
                idempotency_key: &key,
                expected_vm_version: Some(ResourceVersion::new(1).unwrap()),
                migration: MigrationAccept::Migrate {
                    migration_id: &migration,
                    vm_id: &vm,
                    role: MigrationRole::Destination,
                    peer_node_id: &peer,
                    mode: MigrationMode::SharedStorageMemory,
                    placement_generation: ResourceVersion::new(3).unwrap(),
                    handoff_epoch: ResourceVersion::new(4).unwrap(),
                    receiver_url: "tcp://10.0.0.1:49200",
                    destination_definition: Some(&definition),
                },
            })
            .unwrap();
        store
            .claim_operation(&operation_id, "attempt-startup-staging-cleanup")
            .unwrap();
        store
            .cleanup_migration_destination_staging(&migration, &operation_id)
            .unwrap();
        let staging = store
            .migration_destination_staging(&migration, &vm)
            .unwrap()
            .expect("cleaned staging provenance");
        assert_eq!(staging.state, "cleaned");
        assert_eq!(staging.staged_vm_version.get(), 1);
        assert_eq!(staging.cleaned_vm_version.unwrap().get(), 2);
        drop(store);
    }

    fn submit_startup_mutation(
        service: &mut cellhv_core_operations::OperationService,
        command: cellhv_core_operations::MutationCommand,
        operation_id: &str,
        expected_version: u64,
    ) {
        use cellhv_core_types::{
            IdempotencyKey, OperationId, OperationRequestMetadata, ResourceVersion,
        };
        service
            .submit(cellhv_core_operations::SubmitMutation {
                operation_id: OperationId::new(operation_id).unwrap(),
                idempotency_scope: "startup-test".to_owned(),
                idempotency_key: IdempotencyKey::new(operation_id).unwrap(),
                expected_vm_version: Some(ResourceVersion::new(expected_version).unwrap()),
                metadata: OperationRequestMetadata {
                    requested_by: "startup-test".to_owned(),
                    external_operation_id: operation_id.to_owned(),
                    request_unix_ms: 1_700_000_000_000,
                    legacy_generation: None,
                },
                command,
            })
            .unwrap();
    }

    /// Seed live and tombstoned authority rows through the production
    /// OperationService, then release the startup runtime lease before the
    /// test invokes `start_core_managed`.
    fn seed_core_authority(config: &AgentConfig, live_vm_ids: &[&str], deleted_vm_ids: &[&str]) {
        use cellhv_core_operations::MutationCommand;
        use cellhv_core_types::VmId;

        let paths = cellhv_core_startup::StartupPaths {
            node_cache: config.cache_path.clone(),
            core_database: config.core_store_path.clone(),
            node_cache_archive: config.core_archive_path.clone(),
        };
        let mut activated = cellhv_core_startup::StartupTransaction::begin(&paths)
            .unwrap()
            .activate(Some(config.node_id.clone()), None)
            .unwrap();
        for (index, vm_id) in live_vm_ids.iter().enumerate() {
            submit_startup_mutation(
                activated.service_mut(),
                MutationCommand::CreateVm {
                    definition: startup_vm_definition(vm_id),
                },
                &format!("op-create-live-{index}"),
                1,
            );
        }
        for (index, vm_id) in deleted_vm_ids.iter().enumerate() {
            submit_startup_mutation(
                activated.service_mut(),
                MutationCommand::CreateVm {
                    definition: startup_vm_definition(vm_id),
                },
                &format!("op-create-deleted-{index}"),
                1,
            );
            submit_startup_mutation(
                activated.service_mut(),
                MutationCommand::DeleteVm {
                    vm_id: VmId::new(*vm_id).unwrap(),
                },
                &format!("op-delete-deleted-{index}"),
                1,
            );
        }
        drop(activated);
    }

    /// Seed a live VM that durably completed as a migration source at its
    /// current Core version, so `vms_for_projection` omits it while the
    /// authority-known `vms()` list still retains its no-resume fence.
    fn seed_completed_migration_source(config: &AgentConfig, vm_id: &str) {
        use cellhv_core_operations::MutationCommand;
        use cellhv_core_store::{AcceptMigration, CoreStore, MigrationAccept};
        use cellhv_core_types::{
            canonical_request_fingerprint, HostId, IdempotencyKey, MigrationId, MigrationMode,
            MigrationRole, Operation, OperationId, OperationKind, OperationRequestMetadata,
            OperationStatus, OperationSubject, ResourceVersion, VmId,
        };

        let paths = cellhv_core_startup::StartupPaths {
            node_cache: config.cache_path.clone(),
            core_database: config.core_store_path.clone(),
            node_cache_archive: config.core_archive_path.clone(),
        };
        let vm = VmId::new(vm_id).unwrap();
        {
            let mut activated = cellhv_core_startup::StartupTransaction::begin(&paths)
                .unwrap()
                .activate(Some(config.node_id.clone()), None)
                .unwrap();
            submit_startup_mutation(
                activated.service_mut(),
                MutationCommand::CreateVm {
                    definition: startup_vm_definition(vm_id),
                },
                &format!("op-create-{vm_id}"),
                1,
            );
            activated
                .service_mut()
                .persist_observed_vm_state(&vm, cellhv_core_types::ObservedPowerState::Running)
                .unwrap();
            submit_startup_mutation(
                activated.service_mut(),
                MutationCommand::StartVm { vm_id: vm.clone() },
                &format!("op-start-{vm_id}"),
                1,
            );
        }

        let mut store = CoreStore::open_existing(&config.core_store_path).unwrap();
        let expected_version = store.get_vm(&vm).unwrap().resource_version.get();
        let migration_id_text = format!("m-completed-{vm_id}");
        let operation_id_text = format!("migration:{migration_id_text}:source");
        let request = serde_json::json!({
            "command": "migrate_vm",
            "migration_id": migration_id_text,
            "vm_id": vm_id,
            "role": "source",
            "expected_vm_version": expected_version,
        });
        let operation_id = OperationId::new(operation_id_text).unwrap();
        let migration_id = MigrationId::new(migration_id_text).unwrap();
        let peer = HostId::new("peer-node-2").unwrap();
        let key = IdempotencyKey::new(format!("key-m-completed-{vm_id}")).unwrap();
        let metadata = OperationRequestMetadata {
            requested_by: "startup-test".to_owned(),
            external_operation_id: "startup-completed-source".to_owned(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        };
        let operation = Operation {
            id: operation_id.clone(),
            kind: OperationKind::MigrateVm,
            subject: OperationSubject::Vm(vm.clone()),
            status: OperationStatus::Accepted,
            request_fingerprint: canonical_request_fingerprint(&request).unwrap(),
            attempt_count: 0,
            max_attempts: 3,
        };
        store
            .accept_migration_operation(&AcceptMigration {
                operation: &operation,
                request: &request,
                metadata: &metadata,
                idempotency_scope: "startup-test",
                idempotency_key: &key,
                expected_vm_version: Some(ResourceVersion::new(expected_version).unwrap()),
                migration: MigrationAccept::Migrate {
                    migration_id: &migration_id,
                    vm_id: &vm,
                    role: MigrationRole::Source,
                    peer_node_id: &peer,
                    mode: MigrationMode::SharedStorageMemory,
                    placement_generation: ResourceVersion::new(7).unwrap(),
                    handoff_epoch: ResourceVersion::new(8).unwrap(),
                    receiver_url: "tcp://10.0.0.2:49152",
                    destination_definition: None,
                },
            })
            .unwrap();
        store
            .claim_operation(&operation_id, "attempt-startup-completed-source")
            .unwrap();
        store
            .record_migration_source_intent(&migration_id, &operation_id, None)
            .unwrap();
        store
            .record_migration_send_invoked(&migration_id, &operation_id, None)
            .unwrap();
        store
            .record_migration_cutover_observed(&migration_id, &operation_id, None)
            .unwrap();
        let completed = store
            .record_migration_source_completed(&migration_id, &operation_id, None)
            .unwrap();
        assert!(!completed.active);
        assert!(completed.has_unresolved_source_intent());
    }

    /// A shell stand-in whose exe name and argv satisfy production VMM
    /// identity checks. The shell blocks in the `read` builtin with its
    /// stdin pipe held open, so there is no child process to leak; Drop
    /// kills and reaps the shell itself.
    struct StandinVmm {
        child: std::process::Child,
        _stdin: std::process::ChildStdin,
    }

    impl StandinVmm {
        fn spawn(binary: &std::path::Path, api_socket: &std::path::Path) -> Self {
            use std::process::Stdio;

            let mut child = std::process::Command::new(binary)
                .arg("-c")
                .arg("read x")
                .arg("--api-socket")
                .arg(api_socket)
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            let stdin = child.stdin.take().unwrap();
            let mut standin = Self {
                child,
                _stdin: stdin,
            };
            standin.wait_until_identity_visible();
            standin
        }

        fn pid(&self) -> u32 {
            self.child.id()
        }

        fn wait_until_identity_visible(&mut self) {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                let cmdline =
                    std::fs::read(format!("/proc/{}/cmdline", self.pid())).unwrap_or_default();
                let exe_matches = std::fs::read_link(format!("/proc/{}/exe", self.pid()))
                    .ok()
                    .and_then(|path| path.file_name().map(|name| name == "cloud-hypervisor"))
                    .unwrap_or(false);
                if exe_matches
                    && cmdline
                        .windows(b"--api-socket".len())
                        .any(|window| window == b"--api-socket")
                {
                    assert!(
                        self.child.try_wait().unwrap().is_none(),
                        "stand-in must still be running"
                    );
                    return;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "stand-in never became visible in /proc"
                );
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
    }

    impl Drop for StandinVmm {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn write_standin_binary(directory: &std::path::Path) -> std::path::PathBuf {
        let binary = directory.join("cloud-hypervisor");
        std::fs::copy("/bin/sh", &binary).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        binary
    }

    fn dead_pid() -> u32 {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    }

    fn quarantine_entries(runtime_dir: &std::path::Path) -> Vec<String> {
        let orphaned = runtime_dir.join("orphaned-vms");
        match std::fs::read_dir(orphaned) {
            Ok(entries) => entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().to_string())
                .collect(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => panic!("cannot read quarantine: {error}"),
        }
    }

    fn write_migration_tls_snapshot(
        runtime_dir: &std::path::Path,
        vm_id: &str,
        migration_id: &str,
        role: &str,
        file_name: &str,
    ) -> std::path::PathBuf {
        let dir = runtime_dir
            .join("migration-tls")
            .join(vm_id)
            .join(migration_id)
            .join(role);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(file_name), b"fixture-secret-material").unwrap();
        dir
    }

    fn startup_migration_record(
        vm_id: &str,
        migration_id: &str,
        active: bool,
        terminal_at: Option<&str>,
    ) -> cellhv_core_operations::MigrationRecord {
        use cellhv_core_operations::{
            MigrationMode, MigrationPhase, MigrationRecord, MigrationRole,
        };
        use cellhv_core_types::{HostId, MigrationId, OperationId, ResourceVersion, VmId};
        MigrationRecord {
            migration_id: MigrationId::new(migration_id).unwrap(),
            role: MigrationRole::Source,
            operation_id: OperationId::new(format!("op-{migration_id}")).unwrap(),
            vm_id: VmId::new(vm_id).unwrap(),
            peer_node_id: HostId::new("node-b").unwrap(),
            mode: MigrationMode::SharedStorageMemory,
            placement_generation: ResourceVersion::new(1).unwrap(),
            handoff_epoch: ResourceVersion::new(1).unwrap(),
            receiver_url: String::new(),
            local_phase: MigrationPhase::Prepared,
            intent_recorded_at: None,
            intent_cleared_at: None,
            intent_clear_reason: None,
            send_invoked_at: None,
            receiver_ready_at: None,
            receive_started_at: None,
            receive_completed_at: None,
            cutover_observed_at: None,
            activation_observed_at: None,
            activated_at: None,
            refusal_code: None,
            refusal_reason: None,
            resolution_note: None,
            resolution_completed: None,
            resolution_recorded_at: None,
            terminal_at: terminal_at.map(str::to_owned),
            active,
        }
    }

    #[test]
    fn startup_migration_tls_active_scope_preserves_active_and_nonterminal_records() {
        let records = vec![
            startup_migration_record("vm-active", "mig-active", true, Some("2026-01-01")),
            startup_migration_record("vm-needs-attention", "mig-na", false, None),
            startup_migration_record("vm-completed", "mig-done", false, Some("2026-01-01")),
        ];
        let active = migration_tls_active_migrations_from_core_records(&records);
        assert!(active.contains(&("vm-active".into(), "mig-active".into())));
        assert!(active.contains(&("vm-needs-attention".into(), "mig-na".into())));
        assert!(!active.contains(&("vm-completed".into(), "mig-done".into())));
    }

    #[test]
    fn startup_migration_tls_legacy_scope_preserves_unresolved_intent_vm() {
        let mut cache = NodeCache::new("node-a".to_owned());
        cache.record_migration_intent("vm-migrating", "op-1", "node-b", 1_700_000_000_000);
        let (active, live) = migration_tls_legacy_scope(&cache, ["vm-runtime".to_owned()]);
        assert!(active.contains(&("vm-migrating".into(), "op-1".into())));
        assert!(live.contains("vm-migrating"));
        assert!(live.contains("vm-runtime"));
    }

    #[test]
    fn startup_migration_tls_sweep_preserves_active_live_and_ambiguous_entries() {
        let directory = tempfile::tempdir().unwrap();
        let runtime_dir = directory.path();
        let active = write_migration_tls_snapshot(
            runtime_dir,
            "vm-active",
            "mig-active",
            "source",
            "ca-cert.pem",
        );
        let live = write_migration_tls_snapshot(
            runtime_dir,
            "vm-live",
            "mig-live",
            "destination",
            "server-cert.pem",
        );
        let orphan = write_migration_tls_snapshot(
            runtime_dir,
            "vm-orphan",
            "mig-orphan",
            "source",
            "ca-cert.pem",
        );
        let unknown_role = write_migration_tls_snapshot(
            runtime_dir,
            "vm-unknown-role",
            "mig-unknown",
            "unexpected-role",
            "note.txt",
        );
        let root = runtime_dir.join("migration-tls");
        let outside = directory.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("vm-link")).unwrap();
        std::fs::write(root.join("unexpected-entry"), b"keep").unwrap();

        let active_migrations =
            std::collections::BTreeSet::from([("vm-active".to_owned(), "mig-active".to_owned())]);
        let live_vms = std::collections::BTreeSet::from(["vm-live".to_owned()]);
        sweep_orphaned_migration_tls_at_startup(runtime_dir, &active_migrations, &live_vms);

        assert!(active.exists());
        assert!(live.exists());
        assert!(!orphan.exists());
        assert!(unknown_role.exists());
        assert!(root.join("vm-link").symlink_metadata().is_ok());
        assert!(root.join("unexpected-entry").is_file());
    }

    #[tokio::test]
    async fn core_managed_startup_fails_closed_on_projection_query_failure_with_cached_source() {
        let directory = tempfile::tempdir().unwrap();
        let config = core_managed_config(&directory);
        seed_completed_migration_source(&config, "vm-cached-source");
        {
            let store =
                cellhv_core_store::CoreStore::open_read_only(&config.core_store_path).unwrap();
            let authority_ids: Vec<String> = store
                .list_vms()
                .unwrap()
                .into_iter()
                .map(|definition| definition.id.to_string())
                .collect();
            assert_eq!(authority_ids, vec!["vm-cached-source".to_string()]);
            assert!(
                store.list_vms_for_projection().unwrap().is_empty(),
                "the completed-source row must be omitted from a healthy projection"
            );
        }

        // A persisted compatibility cache still projects a VM that completed
        // as a migration source before the restart. Startup must not silently
        // continue with this un-rebuilt cache when the projection query fails.
        let mut persisted = NodeCache::new(config.node_id.clone());
        persisted.project_vm_with_generation(
            &startup_vm_definition("vm-cached-source"),
            "8000".to_string(),
            "cp".to_string(),
            "core".to_string(),
        );
        persisted.save(&config.cache_path).await.unwrap();
        let cache = Arc::new(tokio::sync::Mutex::new(
            NodeCache::load(&config.cache_path).await.unwrap(),
        ));
        let adapter: Arc<dyn chv_agent_runtime_ch::adapter::CloudHypervisorAdapter> =
            Arc::new(chv_agent_runtime_ch::MockCloudHypervisorAdapter::default());

        INJECT_CORE_PROJECTION_QUERY_FAILURE.with(|flag| flag.set(true));
        let result = start_core_managed(
            &config,
            adapter,
            &chv_agent_runtime_ch::StartupVmAdoption::default(),
            &cache,
            config.cache_path.clone(),
            &StordBackendInfo::default(),
            None,
            |_, _| true,
            |_| {},
        )
        .await;
        INJECT_CORE_PROJECTION_QUERY_FAILURE.with(|flag| flag.set(false));

        let error = result
            .err()
            .expect("projection-query failure must fail startup closed")
            .to_string();
        assert!(
            error.contains("cannot list Core projection VMs"),
            "unexpected startup error: {error}"
        );
        {
            let cache = cache.lock().await;
            assert!(
                cache.get_fragment("vm", "vm-cached-source").is_some(),
                "the un-rebuilt cached projection must remain untouched"
            );
            assert_eq!(
                cache.get_generation("vm", "vm-cached-source"),
                Some(&"8000".to_string())
            );
        }
        let on_disk = NodeCache::load(&config.cache_path).await.unwrap();
        assert!(
            on_disk.get_fragment("vm", "vm-cached-source").is_some(),
            "startup must not continue or rewrite the persisted cache on query failure"
        );
    }

    #[tokio::test]
    async fn core_native_startup_fails_closed_on_projection_query_failure_with_cached_source() {
        let directory = tempfile::tempdir().unwrap();
        let config = core_config(&directory);
        let (owner, _process_adapter) = start_core_native(&config, &StordBackendInfo::default())
            .await
            .unwrap();
        let body = serde_json::json!({"request_id":"create-cached-source","definition":{
            "id":"vm-cached-source","name":"vm-cached-source","boot":{"kernel":"/kernel","firmware":null,"initial_disk":null},
            "compute":{"vcpus":1,"memory_bytes":1048576},"storage":[],"networks":[],
            "requested_power_state":"stopped","observed_power_state":"unknown","resource_version":1
        }}).to_string();
        let response = unix_http(
            &config,
            &format!("POST /v1/vms HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nIdempotency-Key: create-cached-source\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body),
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 202"), "{response}");
        owner.shutdown().await.unwrap();

        INJECT_CORE_PROJECTION_QUERY_FAILURE.with(|flag| flag.set(true));
        let result = start_core_native(&config, &StordBackendInfo::default()).await;
        INJECT_CORE_PROJECTION_QUERY_FAILURE.with(|flag| flag.set(false));

        let error = result
            .err()
            .expect("projection-query failure must fail core-native startup closed")
            .to_string();
        assert!(
            error.contains("cannot list Core projection VMs"),
            "unexpected core-native startup error: {error}"
        );
        assert!(
            !config.cache_path.exists(),
            "core-native must still never persist a compatibility cache"
        );
    }

    #[tokio::test]
    async fn core_managed_startup_sweeps_migration_tls_but_keeps_live_vm_snapshot() {
        let directory = tempfile::tempdir().unwrap();
        let config = core_managed_config(&directory);
        seed_core_authority(&config, &["vm-live"], &[]);
        let live = write_migration_tls_snapshot(
            &config.runtime_dir,
            "vm-live",
            "mig-live",
            "source",
            "ca-cert.pem",
        );
        let orphan = write_migration_tls_snapshot(
            &config.runtime_dir,
            "vm-orphan",
            "mig-orphan",
            "destination",
            "server-cert.pem",
        );
        let cache = Arc::new(tokio::sync::Mutex::new(
            load_or_initialize_cache(&config).await.unwrap(),
        ));
        let adapter: Arc<dyn chv_agent_runtime_ch::adapter::CloudHypervisorAdapter> =
            Arc::new(chv_agent_runtime_ch::MockCloudHypervisorAdapter::default());
        let owner = start_core_managed(
            &config,
            adapter,
            &chv_agent_runtime_ch::StartupVmAdoption::default(),
            &cache,
            config.cache_path.clone(),
            &StordBackendInfo::default(),
            None,
            |_, _| true,
            |_| {},
        )
        .await
        .unwrap();
        assert!(live.exists(), "snapshot for authority-listed VM retained");
        assert!(!orphan.exists(), "unreferenced snapshot swept at startup");
        owner.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn core_native_startup_sweeps_orphaned_migration_tls_snapshot() {
        let directory = tempfile::tempdir().unwrap();
        let config = core_config(&directory);
        let orphan = write_migration_tls_snapshot(
            &config.runtime_dir,
            "vm-orphan",
            "mig-orphan",
            "source",
            "ca-cert.pem",
        );
        let (owner, _process_adapter) = start_core_native(&config, &StordBackendInfo::default())
            .await
            .unwrap();
        assert!(!orphan.exists(), "unreferenced snapshot swept at startup");
        owner.shutdown().await.unwrap();
    }

    /// #1070 residual (finding 1): a refused cache-fragment retirement must
    /// not disable the independent projection-less pass for unrelated
    /// directories. The refused fragment stays protected by the pre-rebuild
    /// cache keys; the true orphan is still reclaimed.
    #[tokio::test]
    async fn core_managed_refused_fragment_does_not_block_unrelated_orphan_reclaim() {
        let directory = tempfile::tempdir().unwrap();
        let config = core_managed_config(&directory);
        seed_core_authority(&config, &[], &[]);

        let mut stale_cache = NodeCache::new(config.node_id.clone());
        stale_cache.project_vm_with_generation(
            &startup_vm_definition("vm-refused"),
            "1".to_string(),
            "test".to_string(),
            "test".to_string(),
        );
        stale_cache.save(&config.cache_path).await.unwrap();
        let cache = Arc::new(tokio::sync::Mutex::new(
            NodeCache::load(&config.cache_path).await.unwrap(),
        ));

        let vms_root = config.runtime_dir.join("vms");
        std::fs::create_dir_all(&vms_root).unwrap();
        // A non-directory runtime path is a deterministic fragment-retirement
        // refusal (NotADirectory), leaving the cache untouched.
        std::fs::write(vms_root.join("vm-refused"), b"not a directory").unwrap();
        std::fs::create_dir_all(vms_root.join("vm-orphan")).unwrap();

        let adapter: Arc<dyn chv_agent_runtime_ch::adapter::CloudHypervisorAdapter> =
            Arc::new(chv_agent_runtime_ch::MockCloudHypervisorAdapter::default());
        let owner = start_core_managed(
            &config,
            adapter,
            &chv_agent_runtime_ch::StartupVmAdoption::default(),
            &cache,
            config.cache_path.clone(),
            &StordBackendInfo::default(),
            None,
            |_, _| true,
            |_| {},
        )
        .await
        .unwrap();

        assert!(vms_root.join("vm-refused").is_file());
        assert!(
            !vms_root.join("vm-orphan").exists(),
            "the unrelated true orphan must be reclaimed despite the refused rebuild"
        );
        let quarantined = quarantine_entries(&config.runtime_dir);
        assert_eq!(quarantined.len(), 1, "{quarantined:?}");
        assert!(quarantined[0].starts_with("vm-orphan-"), "{quarantined:?}");
        let cache = cache.lock().await;
        assert!(
            cache.vm_generations.contains_key("vm-refused")
                && cache.vm_fragments.contains_key("vm-refused"),
            "a refused rebuild must leave the cache fragment untouched"
        );
        drop(cache);
        owner.shutdown().await.unwrap();
    }

    /// #1070 residual (finding 1), exercised through the real
    /// `start_core_managed` sequence: a stale but parseable `ch.pid` creates
    /// an `Adopted` map entry even though the VMM is dead. That entry must
    /// not protect an authority-unknown directory forever. The live-ch.pid
    /// control stays protected; the dead entry passes the guards, is released
    /// from the adapter map, and only then is its directory quarantined.
    #[tokio::test]
    async fn core_managed_dead_adopted_pid_is_released_and_reclaimed() {
        let directory = tempfile::tempdir().unwrap();
        let config = core_managed_config(&directory);
        seed_core_authority(&config, &[], &[]);

        let vms_root = config.runtime_dir.join("vms");
        let dead_dir = vms_root.join("vm-dead-orphan");
        let live_dir = vms_root.join("vm-live-control");
        std::fs::create_dir_all(&dead_dir).unwrap();
        std::fs::create_dir_all(&live_dir).unwrap();

        let standin_binary = write_standin_binary(directory.path());
        let dead_pid = dead_pid();
        std::fs::write(dead_dir.join("ch.pid"), dead_pid.to_string()).unwrap();
        std::fs::write(dead_dir.join("vm-config.json"), "{}").unwrap();

        let live = StandinVmm::spawn(&standin_binary, &live_dir.join("vm.sock"));
        std::fs::write(live_dir.join("ch.pid"), live.pid().to_string()).unwrap();
        std::fs::write(live_dir.join("vm-config.json"), "{}").unwrap();

        let process_adapter = Arc::new(ProcessCloudHypervisorAdapter::new(&standin_binary));
        process_adapter
            .adopt_running_vms(&config.runtime_dir)
            .await
            .unwrap();
        let startup_adoption = process_adapter.startup_adoption_state().await;
        assert_eq!(
            startup_adoption.dead_adopted_vm_pids.get("vm-dead-orphan"),
            Some(&dead_pid),
            "the stale ch.pid is adopted as dead, not live: {startup_adoption:?}"
        );
        assert!(
            startup_adoption
                .protected_vm_ids
                .contains("vm-live-control"),
            "the live ch.pid control must be protected: {startup_adoption:?}"
        );

        let cache = Arc::new(tokio::sync::Mutex::new(
            load_or_initialize_cache(&config).await.unwrap(),
        ));
        let adapter: Arc<dyn chv_agent_runtime_ch::adapter::CloudHypervisorAdapter> =
            Arc::new(chv_agent_runtime_ch::MockCloudHypervisorAdapter::default());
        let release_adapter = process_adapter.clone();
        let owner = start_core_managed(
            &config,
            adapter,
            &startup_adoption,
            &cache,
            config.cache_path.clone(),
            &StordBackendInfo::default(),
            None,
            move |vm_id, pid| release_adapter.release_stale_adopted_vm(vm_id, pid),
            |_| {},
        )
        .await
        .unwrap();

        assert!(
            !dead_dir.exists(),
            "the authority-unknown dead-adopted directory must be reclaimed"
        );
        assert!(
            live_dir.is_dir(),
            "the live-ch.pid control directory must stay in the live namespace"
        );
        let quarantined = quarantine_entries(&config.runtime_dir);
        assert_eq!(quarantined.len(), 1, "{quarantined:?}");
        assert!(
            quarantined[0].starts_with("vm-dead-orphan-"),
            "{quarantined:?}"
        );
        let after = process_adapter.startup_adoption_state().await;
        assert!(
            !after.dead_adopted_vm_pids.contains_key("vm-dead-orphan"),
            "the stale adapter entry must be released before the rename: {after:?}"
        );
        assert!(
            after.protected_vm_ids.contains("vm-live-control"),
            "the live control must remain tracked and protected: {after:?}"
        );

        drop(live);
        owner.shutdown().await.unwrap();
    }

    /// #1397: a cleaned destination staging tombstone with preserved
    /// storage/network attachment rows must not fail Core validation at
    /// startup, and a still-running smoke VMM for that tombstoned VM must be
    /// adopted and remain in the live namespace rather than quarantined.
    #[tokio::test]
    async fn core_managed_startup_adopts_running_vmm_after_cleaned_staging_tombstone() {
        let directory = tempfile::tempdir().unwrap();
        let config = core_managed_config(&directory);
        let vm_id = "vm-cleaned-staging";
        seed_cleaned_staging_tombstone(&config, vm_id, "m-cleaned-staging");

        let vms_root = config.runtime_dir.join("vms");
        let live_dir = vms_root.join(vm_id);
        std::fs::create_dir_all(&live_dir).unwrap();
        let standin_binary = write_standin_binary(directory.path());
        let mut live = StandinVmm::spawn(&standin_binary, &live_dir.join("vm.sock"));
        std::fs::write(live_dir.join("ch.pid"), live.pid().to_string()).unwrap();
        std::fs::write(live_dir.join("vm-config.json"), "{}").unwrap();

        let process_adapter = Arc::new(ProcessCloudHypervisorAdapter::new(&standin_binary));
        process_adapter
            .adopt_running_vms(&config.runtime_dir)
            .await
            .unwrap();
        let startup_adoption = process_adapter.startup_adoption_state().await;
        assert!(
            startup_adoption.protected_vm_ids.contains(vm_id),
            "running smoke VMM must be adopted before startup: {startup_adoption:?}"
        );
        assert!(
            !startup_adoption.dead_adopted_vm_pids.contains_key(vm_id),
            "running smoke VMM must not be classified dead: {startup_adoption:?}"
        );

        let cache = Arc::new(tokio::sync::Mutex::new(
            load_or_initialize_cache(&config).await.unwrap(),
        ));
        let adapter: Arc<dyn chv_agent_runtime_ch::adapter::CloudHypervisorAdapter> =
            Arc::new(chv_agent_runtime_ch::MockCloudHypervisorAdapter::default());
        let release_adapter = process_adapter.clone();
        let owner = start_core_managed(
            &config,
            adapter,
            &startup_adoption,
            &cache,
            config.cache_path.clone(),
            &StordBackendInfo::default(),
            None,
            move |vm_id, pid| release_adapter.release_stale_adopted_vm(vm_id, pid),
            |_| {},
        )
        .await
        .expect("cleaned staging tombstone authority must start and adopt the running VMM");

        assert!(
            live_dir.is_dir(),
            "adopted VMM runtime directory must remain in the live namespace"
        );
        assert!(
            quarantine_entries(&config.runtime_dir).is_empty(),
            "adopted running VMM must not be quarantined"
        );
        assert!(
            live.child.try_wait().unwrap().is_none(),
            "adopted smoke VMM must remain running across startup"
        );
        let after = process_adapter.startup_adoption_state().await;
        assert!(
            after.protected_vm_ids.contains(vm_id),
            "adopted smoke VMM must remain protected after startup: {after:?}"
        );

        drop(live);
        owner.shutdown().await.unwrap();
    }

    /// #1070 residual (findings 2 and 3): the actual core-managed startup
    /// sequence must distinguish four directory classes. Only the true
    /// projection-less orphan may be quarantined; live adoption, an
    /// authority-known stopped VM (even with a dead ch.pid), and normal
    /// delete tombstone retention all keep their directories.
    #[tokio::test]
    async fn core_managed_startup_quarantines_only_the_true_orphan() {
        use cellhv_core_types::VmId;

        let directory = tempfile::tempdir().unwrap();
        let config = core_managed_config(&directory);
        seed_core_authority(&config, &["vm-stopped"], &["vm-deleted"]);

        let vms_root = config.runtime_dir.join("vms");
        for vm_id in ["vm-live", "vm-stopped", "vm-deleted", "vm-orphan"] {
            std::fs::create_dir_all(vms_root.join(vm_id)).unwrap();
        }

        // Live adopted VMM.
        let live_dir = vms_root.join("vm-live");
        let standin_binary = write_standin_binary(directory.path());
        let live = StandinVmm::spawn(&standin_binary, &live_dir.join("vm.sock"));
        std::fs::write(live_dir.join("ch.pid"), live.pid().to_string()).unwrap();
        std::fs::write(live_dir.join("vm-config.json"), "{}").unwrap();

        // Authority-known stopped VM: a stale dead ch.pid is adopted, but the
        // authority guard must protect it before any dead-entry release.
        let stopped_pid = dead_pid();
        std::fs::write(
            vms_root.join("vm-stopped").join("ch.pid"),
            stopped_pid.to_string(),
        )
        .unwrap();
        std::fs::write(vms_root.join("vm-stopped").join("vm-config.json"), "{}").unwrap();

        // Normal Core-managed deletion: the authority row is a tombstone and
        // the storage-layer backing remains. This is not an orphan.
        let backing = vms_root.join("vm-deleted").join("vol-0.img");
        std::fs::write(&backing, b"retained disk bytes").unwrap();

        let process_adapter = Arc::new(ProcessCloudHypervisorAdapter::new(&standin_binary));
        process_adapter
            .adopt_running_vms(&config.runtime_dir)
            .await
            .unwrap();
        let startup_adoption = process_adapter.startup_adoption_state().await;
        assert!(
            startup_adoption.protected_vm_ids.contains("vm-live"),
            "the live ch.pid entry must be protected: {startup_adoption:?}"
        );
        assert_eq!(
            startup_adoption.dead_adopted_vm_pids.get("vm-stopped"),
            Some(&stopped_pid),
            "the stopped VM's dead ch.pid must be classified for guarded handling: {startup_adoption:?}"
        );

        let cache = Arc::new(tokio::sync::Mutex::new(
            load_or_initialize_cache(&config).await.unwrap(),
        ));
        let adapter: Arc<dyn chv_agent_runtime_ch::adapter::CloudHypervisorAdapter> =
            Arc::new(chv_agent_runtime_ch::MockCloudHypervisorAdapter::default());
        let release_adapter = process_adapter.clone();
        let owner = start_core_managed(
            &config,
            adapter,
            &startup_adoption,
            &cache,
            config.cache_path.clone(),
            &StordBackendInfo::default(),
            None,
            move |vm_id, pid| release_adapter.release_stale_adopted_vm(vm_id, pid),
            |_| {},
        )
        .await
        .unwrap();

        for vm_id in ["vm-live", "vm-stopped", "vm-deleted"] {
            assert!(
                vms_root.join(vm_id).is_dir(),
                "{vm_id} must remain in the live namespace"
            );
        }
        assert_eq!(
            std::fs::read(&backing).unwrap(),
            b"retained disk bytes",
            "normal delete retention must preserve volume backing"
        );
        assert!(!vms_root.join("vm-orphan").exists());
        let quarantined = quarantine_entries(&config.runtime_dir);
        assert_eq!(quarantined.len(), 1, "{quarantined:?}");
        assert!(
            quarantined[0].starts_with("vm-orphan-"),
            "only the true orphan may be quarantined: {quarantined:?}"
        );

        // Neither live protection nor an authority-known dead entry may be
        // released from the adapter map by the projection-less pass.
        let after = process_adapter.startup_adoption_state().await;
        assert!(after.protected_vm_ids.contains("vm-live"));
        assert_eq!(
            after.dead_adopted_vm_pids.get("vm-stopped"),
            Some(&stopped_pid),
            "authority-known stopped VM must not be released as an orphan"
        );
        let _ = VmId::new("vm-stopped").unwrap();
        drop(live);
        owner.shutdown().await.unwrap();
    }

    async fn unix_http(config: &AgentConfig, request: &str) -> String {
        let mut stream = tokio::net::UnixStream::connect(&config.core_api_socket_path)
            .await
            .unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        response
    }

    #[tokio::test]
    async fn core_native_http_create_survives_restart_and_excludes_second_instance() {
        let directory = tempfile::tempdir().unwrap();
        let config = core_config(&directory);
        let (owner, _process_adapter) = start_core_native(&config, &StordBackendInfo::default())
            .await
            .unwrap();
        assert!(start_core_native(&config, &StordBackendInfo::default())
            .await
            .is_err());
        let body = serde_json::json!({"request_id":"create-1","definition":{
            "id":"vm-1","name":"vm-1","boot":{"kernel":"/kernel","firmware":null,"initial_disk":null},
            "compute":{"vcpus":1,"memory_bytes":1048576},"storage":[],"networks":[],
            "requested_power_state":"stopped","observed_power_state":"unknown","resource_version":1
        }}).to_string();
        let response = unix_http(
            &config,
            &format!("POST /v1/vms HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nIdempotency-Key: create-vm-1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body),
        ).await;
        assert!(response.starts_with("HTTP/1.1 202"), "{response}");
        owner.shutdown().await.unwrap();

        let (owner, _process_adapter) = start_core_native(&config, &StordBackendInfo::default())
            .await
            .unwrap();
        let response = unix_http(
            &config,
            "GET /v1/vms HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 200"));
        assert!(response.contains("vm-1"));
        owner.shutdown().await.unwrap();
        assert!(!config.cache_path.exists());
    }

    #[tokio::test]
    async fn core_native_concurrent_identical_creates_commit_once() {
        let directory = tempfile::tempdir().unwrap();
        let config = core_config(&directory);
        let (owner, _process_adapter) = start_core_native(&config, &StordBackendInfo::default())
            .await
            .unwrap();
        let body = serde_json::json!({"request_id":"create-1","definition":{
            "id":"vm-1","name":"vm-1","boot":{"kernel":"/kernel","firmware":null,"initial_disk":null},
            "compute":{"vcpus":1,"memory_bytes":1048576},"storage":[],"networks":[],
            "requested_power_state":"stopped","observed_power_state":"unknown","resource_version":1
        }}).to_string();
        let request = format!("POST /v1/vms HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nIdempotency-Key: create-vm-1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);

        async fn send(socket: &std::path::Path, request: &str) -> String {
            let mut stream = tokio::net::UnixStream::connect(socket).await.unwrap();
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).await.unwrap();
            response
        }

        // Two concurrent, byte-identical submissions race the acceptance
        // path. The store's transactional idempotency resolution must let
        // exactly one accept and turn the other into a replay of the same
        // operation: never two operations, never a double creation, never
        // a 5xx from a lost acceptance race.
        let (first, second) = tokio::join!(
            send(&config.core_api_socket_path, &request),
            send(&config.core_api_socket_path, &request)
        );
        let mut dispositions = Vec::new();
        for response in [&first, &second] {
            assert!(response.starts_with("HTTP/1.1 202"), "{response}");
            let body: serde_json::Value =
                serde_json::from_str(response.split("\r\n\r\n").nth(1).unwrap()).unwrap();
            dispositions.push(
                body["disposition"]
                    .as_str()
                    .expect("disposition in acceptance body")
                    .to_owned(),
            );
        }
        dispositions.sort();
        assert_eq!(dispositions, vec!["accepted", "replay"]);

        // Exactly one creation committed: the listing contains the VM once.
        let listing = send(
            &config.core_api_socket_path,
            "GET /v1/vms HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(listing.starts_with("HTTP/1.1 200"), "{listing}");
        let entries: serde_json::Value =
            serde_json::from_str(listing.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        let count = entries
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["id"] == "vm-1")
            .count();
        assert_eq!(count, 1, "{entries}");
        owner.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn core_native_refuses_legacy_cache_without_creating_core_state() {
        let directory = tempfile::tempdir().unwrap();
        let config = core_config(&directory);
        std::fs::write(&config.cache_path, b"{}").unwrap();
        std::fs::set_permissions(&config.cache_path, std::fs::Permissions::from_mode(0o600))
            .unwrap();
        assert!(start_core_native(&config, &StordBackendInfo::default())
            .await
            .is_err());
        assert!(!config.core_store_path.exists());
        assert!(!config.core_api_socket_path.exists());
    }

    #[tokio::test]
    async fn core_native_treats_whitespace_node_id_as_absent() {
        let directory = tempfile::tempdir().unwrap();
        let mut config = core_config(&directory);
        config.node_id = "  \t ".to_owned();
        let (owner, _process_adapter) = start_core_native(&config, &StordBackendInfo::default())
            .await
            .unwrap();
        let response = unix_http(
            &config,
            "GET /v1/host HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 200"));
        let body = response.split("\r\n\r\n").nth(1).unwrap();
        let body: serde_json::Value = serde_json::from_str(body).unwrap();
        let id = body["identity"]["id"].as_str().unwrap();
        assert!(!id.trim().is_empty());
        assert_ne!(id, config.node_id);
        owner.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn core_native_listener_start_failure_releases_runtime_lease() {
        let directory = tempfile::tempdir().unwrap();
        let config = core_config(&directory);
        std::fs::write(&config.core_api_socket_path, b"occupied").unwrap();
        assert!(start_core_native(&config, &StordBackendInfo::default())
            .await
            .is_err());
        std::fs::remove_file(&config.core_api_socket_path).unwrap();
        let (owner, _process_adapter) = start_core_native(&config, &StordBackendInfo::default())
            .await
            .unwrap();
        owner.shutdown().await.unwrap();
    }

    #[test]
    fn omitted_authority_mode_defaults_to_core_managed() {
        // Fail-closed: a config that omits `authority_mode` must not select
        // the legacy fail-open mutation surface.
        let config = AgentConfig::default();
        assert_eq!(config.authority_mode, AgentAuthorityMode::CoreManaged);
    }

    #[test]
    fn metrics_bind_defaults_to_loopback_and_honors_explicit_bind() {
        // Regression pin: an agent config omitting `metrics_bind` used to bind
        // the Prometheus endpoint on 0.0.0.0:9100 (all interfaces). The
        // fallback must stay on loopback; an explicit bind is passed through
        // unchanged so packaged configs keep working verbatim.
        assert_eq!(DEFAULT_METRICS_BIND, "127.0.0.1:9100");
        assert_eq!(resolve_metrics_bind(None), "127.0.0.1:9100");
        assert_eq!(resolve_metrics_bind(Some("0.0.0.0:9901")), "0.0.0.0:9901");
        assert_eq!(
            resolve_metrics_bind(Some("127.0.0.1:9901")),
            "127.0.0.1:9901"
        );
    }

    #[tokio::test]
    async fn load_or_initialize_cache_preserves_persisted_state() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("agent-cache.json");
        let mut cache = NodeCache::new("node-1");
        cache.node_state = NodeState::Maintenance.as_str().to_string();
        cache.save(&cache_path).await.unwrap();

        let config = AgentConfig {
            cache_path,
            ..AgentConfig::default()
        };

        let loaded = load_or_initialize_cache(&config).await.unwrap();
        assert_eq!(loaded.node_state, "Maintenance");
    }

    #[tokio::test]
    async fn load_or_initialize_cache_bootstraps_new_node() {
        let dir = tempfile::tempdir().unwrap();
        let config = AgentConfig {
            cache_path: dir.path().join("missing-cache.json"),
            node_id: "node-123".to_string(),
            ..AgentConfig::default()
        };

        let cache = load_or_initialize_cache(&config).await.unwrap();
        assert_eq!(cache.node_id, "node-123");
        assert_eq!(cache.node_state, "Bootstrapping");
    }

    #[tokio::test]
    async fn load_or_initialize_cache_rejects_malformed_cache_without_rewrite() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("agent-cache.json");
        let malformed = b"{\"cache_version\":1,\"node_id\":\"node-1\"}";
        std::fs::write(&cache_path, malformed).unwrap();
        std::fs::set_permissions(&cache_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let config = AgentConfig {
            cache_path: cache_path.clone(),
            node_id: "fallback-ignored".to_string(),
            ..AgentConfig::default()
        };

        let error = load_or_initialize_cache(&config)
            .await
            .expect_err("a malformed cache must fail closed instead of starting fresh");
        assert!(
            matches!(error, ChvError::InvalidArgument { .. }),
            "unexpected error: {error}"
        );
        assert_eq!(
            std::fs::read(&cache_path).unwrap(),
            malformed,
            "a rejected cache must not be replaced"
        );
    }

    #[tokio::test]
    async fn load_or_initialize_cache_persists_known_legacy_projection_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("agent-cache.json");
        let mut cache = NodeCache::new("node-1");
        cache
            .volume_generations
            .insert("vol-legacy".to_string(), "7".to_string());
        std::fs::write(&cache_path, serde_json::to_vec_pretty(&cache).unwrap()).unwrap();
        std::fs::set_permissions(&cache_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let config = AgentConfig {
            cache_path: cache_path.clone(),
            ..AgentConfig::default()
        };

        let loaded = load_or_initialize_cache(&config).await.unwrap();
        assert!(loaded.volume_generations.is_empty());
        assert_eq!(loaded.observed_volume_generation("vol-legacy"), Some("7"));
        loaded.validate_projection_invariants().unwrap();
        let reloaded = NodeCache::load(&cache_path).await.unwrap();
        assert!(reloaded.volume_generations.is_empty());
        assert_eq!(reloaded.observed_volume_generation("vol-legacy"), Some("7"));
    }

    #[tokio::test]
    async fn core_native_resources_supplies_a_volume_lease_manager() {
        let dir = tempfile::tempdir().unwrap();
        let config = AgentConfig {
            cache_path: dir.path().join("node-cache.json"),
            node_id: "node-native".to_string(),
            stord_socket: dir.path().join("stord.sock"),
            nwd_socket: dir.path().join("nwd.sock"),
            ..AgentConfig::default()
        };

        let cache = load_core_native_cache(&config).await.unwrap();
        let volume_leases = core_native_volume_leases(&config, &cache).await;
        let resources = core_native_resources(&config, volume_leases);

        assert!(
            resources.has_volume_leases(),
            "core-native must pass a lease manager to the Core resource seam"
        );
        assert_eq!(
            core_native_lease_hint_path(&config),
            dir.path().join("node-cache.lease-hints.json"),
            "lease hints use a dedicated file so the native-only activation fence never sees cache.json"
        );
        assert!(
            !config.cache_path.exists(),
            "constructing the manager must not create the fenced NodeCache file"
        );
    }

    #[tokio::test]
    async fn core_native_cache_projects_core_attachments_for_self_pause() {
        use cellhv_core_types::{
            BootSpec, ComputeSpec, NetworkAttachmentRef, ObservedPowerState, RequestedPowerState,
            ResourceVersion, StorageAttachmentRef, VmDefinition, VmId,
        };

        let dir = tempfile::tempdir().unwrap();
        let config = AgentConfig {
            cache_path: dir.path().join("node-cache.json"),
            node_id: "node-native".to_string(),
            ..AgentConfig::default()
        };
        let cache = load_core_native_cache(&config).await.unwrap();
        let definition = VmDefinition {
            balloon: None,
            id: VmId::new("vm-1").unwrap(),

            display_name: None,
            description: None,
            labels: std::collections::BTreeMap::new(),
            name: "vm-1-guest".to_string(),
            boot: BootSpec::new("/kernel").unwrap(),
            compute: ComputeSpec::new(1, 1024).unwrap(),
            storage: vec![StorageAttachmentRef {
                attachment_id: "vol-1".to_string(),
                storage_ref: "vol-1".to_string(),
                read_only: false,
                size_bytes: None,
                seed_from: None,
                backend_class: Some("nfs".to_string()),
                nfs_mount_path: Some("/mnt/chv-shared".to_string()),
                nfs_fsid: Some("0x5f3a1c2b0000000a".to_string()),
                image_type: Some("raw".to_string()),
                migratable: Some(true),
                direct: Some(true),
                locator: None,
                qos: None,
            }],
            networks: vec![NetworkAttachmentRef {
                attachment_id: "vm-1-net-0".to_string(),
                network_ref: "net-0".to_string(),
                mac_address: None,
                addressing: None,
                firewall_policy_json: None,
                l2: None,
            }],
            requested_power_state: RequestedPowerState::Running,
            observed_power_state: ObservedPowerState::Unknown,
            resource_version: ResourceVersion::ONE,
            cloud_init_userdata: None,
            hypervisor_tuning: None,
            vsock: None,
            platform: None,
            media: Vec::new(),
            boot_order: Vec::new(),
        };
        cache
            .lock()
            .await
            .rebuild_from_core(std::slice::from_ref(&definition));

        assert_eq!(
            cache
                .lock()
                .await
                .vm_attachment_state("vm-1")
                .map(|state| state.volume_ids.clone()),
            Some(vec!["vol-1".to_string()]),
            "the renewal worker must find the VM attached to an nfs volume"
        );
        assert!(!config.cache_path.exists());
    }

    #[tokio::test]
    async fn core_native_loads_persisted_lease_hints_from_the_dedicated_file() {
        let dir = tempfile::tempdir().unwrap();
        let config = AgentConfig {
            cache_path: dir.path().join("node-cache.json"),
            node_id: "node-native".to_string(),
            ..AgentConfig::default()
        };
        let hint_path = core_native_lease_hint_path(&config);
        let mut saved = NodeCache::new("node-native");
        saved.volume_leases.insert(
            "vol-1".to_string(),
            chv_agent_core::cache::LeaseRecordHint {
                node_id: "node-native".to_string(),
                epoch: 4,
                operation_id: "op".to_string(),
                expires_unix_ms: 1_700_000_000_000,
                backend_class: "nfs".to_string(),
                locator: "/mnt/chv-shared/vol-1.img".to_string(),
                options: std::collections::HashMap::new(),
                purpose: String::new(),
                handed_off: false,
            },
        );
        saved.record_lease_fence(
            "vm-1",
            chv_agent_core::cache::LeaseFence {
                volume_id: "vol-1".to_string(),
                epoch: 4,
                action: chv_agent_core::cache::LeaseFenceAction::Paused,
                at_unix_ms: 1_700_000_000_000,
                authorized_operation_id: None,
                resume_authorized_operation_id: None,
            },
        );
        saved.save(&hint_path).await.unwrap();

        let cache = load_core_native_cache(&config).await.unwrap();
        let cache = cache.lock().await;
        assert_eq!(
            cache.volume_leases.get("vol-1").map(|hint| hint.epoch),
            Some(4)
        );
        assert!(
            cache.lease_fence("vm-1").is_some(),
            "a durable enforcement fence must survive a core-native restart"
        );
        assert!(!config.cache_path.exists());
    }

    /// E07 review F1 (Blocker): a core-native restart used to copy only
    /// `volume_leases` out of the hint file, dropping `lease_fenced_vms`. The
    /// Core journal poller then dispatched an already-accepted start row to an
    /// executor oracle that found no fence, booting a fence-enforced VM without
    /// the operation-scoped CP authorization (D-CL1 rule 8). The restored fence
    /// must refuse the accepted operation id.
    #[tokio::test]
    async fn core_native_restart_keeps_the_fence_the_core_executor_honours() {
        let dir = tempfile::tempdir().unwrap();
        let config = AgentConfig {
            cache_path: dir.path().join("node-cache.json"),
            node_id: "node-native".to_string(),
            ..AgentConfig::default()
        };
        let hint_path = core_native_lease_hint_path(&config);
        let mut saved = NodeCache::new("node-native");
        saved.record_lease_fence(
            "vm-1",
            chv_agent_core::cache::LeaseFence {
                volume_id: "vol-1".to_string(),
                epoch: 4,
                action: chv_agent_core::cache::LeaseFenceAction::Stopped,
                at_unix_ms: 1_700_000_000_000,
                authorized_operation_id: None,
                resume_authorized_operation_id: None,
            },
        );
        saved.save(&hint_path).await.unwrap();

        let cache = load_core_native_cache(&config).await.unwrap();
        let oracle = chv_agent_core::CacheLeaseFenceOracle::new(
            cache.clone(),
            Some(core_native_lease_hint_path(&config)),
        );
        use chv_agent_runtime_ch::core_runtime::LeaseFenceOracle as _;
        let refusal = oracle
            .start_refusal("vm-1", "op-already-accepted")
            .await
            .expect("the poller's accepted start must be refused after a restart");
        assert!(
            refusal.contains(chv_agent_core::volume_lease_renewal::NFS_LEASE_FENCED_VM_MARKER),
            "refusal must carry the stable fence marker: {refusal}"
        );
    }

    #[test]
    fn inventory_reports_on_the_first_tick_then_every_thirty_seconds() {
        let due: Vec<u64> = (1..=19)
            .filter(|tick_count| inventory_report_due(*tick_count))
            .collect();
        assert_eq!(due, vec![1, 7, 13, 19]);
        assert!(!inventory_report_due(0));
    }

    #[test]
    fn certificate_rotation_due_respects_interval() {
        let cert_file = tempfile::NamedTempFile::new().unwrap();
        let key_file = tempfile::NamedTempFile::new().unwrap();
        let config = AgentConfig::default();

        let mut cache = NodeCache::new("node-1");
        cache.enrollment_complete = true;
        cache.certificate_path = Some(cert_file.path().to_str().unwrap().to_string());
        cache.private_key_path = Some(key_file.path().to_str().unwrap().to_string());
        assert!(certificate_rotation_due(
            &config,
            &cache,
            CERT_ROTATION_INTERVAL_SECS * 1000
        ));

        cache.last_certificate_rotation_unix_ms = Some(1_000);
        assert!(!certificate_rotation_due(
            &config,
            &cache,
            1_000 + (CERT_ROTATION_INTERVAL_SECS * 1000) - 1
        ));
        assert!(certificate_rotation_due(
            &config,
            &cache,
            1_000 + (CERT_ROTATION_INTERVAL_SECS * 1000)
        ));
    }

    fn issue_migration_test_server_cert(
        ca: &EnrollmentTestCa,
        node_id: &str,
        address: std::net::Ipv4Addr,
    ) -> Vec<u8> {
        use rcgen::string::Ia5String;
        let key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::default();
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, node_id);
        params.subject_alt_names = vec![
            rcgen::SanType::DnsName(Ia5String::try_from(node_id).unwrap()),
            rcgen::SanType::IpAddress(address.into()),
        ];
        params.is_ca = rcgen::IsCa::NoCa;
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        let issuer = rcgen::Issuer::from_params(&ca.params, &ca.key);
        params.signed_by(&key, &issuer).unwrap().pem().into_bytes()
    }

    #[test]
    fn certificate_rotation_due_forces_rotation_on_migration_address_change() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let cert_path = dir.path().join("node.crt");
        let key_path = dir.path().join("node.key");
        std::fs::write(&cert_path, "node").unwrap();
        std::fs::write(&key_path, "key").unwrap();

        let ca = enrollment_test_ca("migration-ca");
        let ca_path = dir.path().join("migration-ca.crt");
        std::fs::write(&ca_path, &ca.cert_pem).unwrap();
        std::fs::set_permissions(&ca_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let server_path = dir.path().join("migration-server.crt");
        std::fs::write(
            &server_path,
            issue_migration_test_server_cert(&ca, "node-1", "10.44.0.11".parse().unwrap()),
        )
        .unwrap();
        std::fs::set_permissions(&server_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        let mut config = AgentConfig::default();
        config.migration.advertise_address = Some("10.44.0.11".to_string());
        let mut cache = NodeCache::new("node-1");
        cache.enrollment_complete = true;
        cache.certificate_path = Some(cert_path.to_str().unwrap().to_string());
        cache.private_key_path = Some(key_path.to_str().unwrap().to_string());
        cache.migration_ca_path = Some(ca_path.to_str().unwrap().to_string());
        cache.migration_server_certificate_path = Some(server_path.to_str().unwrap().to_string());
        cache.last_certificate_rotation_unix_ms = Some(1_000);
        let now = 1_000 + 1_000;

        // Unchanged address inside the interval is not due.
        assert!(!certificate_rotation_due(&config, &cache, now));
        // Changed advertise_address forces immediate rotation even inside the
        // interval, without waiting for the periodic schedule.
        config.migration.advertise_address = Some("10.44.0.12".to_string());
        assert!(certificate_rotation_due(&config, &cache, now));
        // Restoring the matching address removes the forced condition.
        config.migration.advertise_address = Some("10.44.0.11".to_string());
        assert!(!certificate_rotation_due(&config, &cache, now));
        // Interval still triggers normally for a matching committed cert.
        assert!(certificate_rotation_due(
            &config,
            &cache,
            1_000 + CERT_ROTATION_INTERVAL_SECS * 1000
        ));

        // Unconfigured advertise_address never forces rotation.
        config.migration.advertise_address = None;
        assert!(!certificate_rotation_due(&config, &cache, now));
        config.migration.advertise_address = Some("10.44.0.12".to_string());

        // Missing/invalid committed material falls back to interval semantics
        // (no rotation storm) while still rotating once the interval elapses.
        cache.migration_server_certificate_path = None;
        assert!(!certificate_rotation_due(&config, &cache, now));
        assert!(certificate_rotation_due(
            &config,
            &cache,
            1_000 + CERT_ROTATION_INTERVAL_SECS * 1000
        ));

        cache.migration_server_certificate_path =
            Some(dir.path().join("absent.crt").to_str().unwrap().to_string());
        assert!(!certificate_rotation_due(&config, &cache, now));

        let malformed_path = dir.path().join("malformed.crt");
        std::fs::write(&malformed_path, "not a certificate").unwrap();
        std::fs::set_permissions(&malformed_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        cache.migration_server_certificate_path =
            Some(malformed_path.to_str().unwrap().to_string());
        assert!(!certificate_rotation_due(&config, &cache, now));

        // A committed server cert for the wrong node or with an unsafe mode is
        // also treated as invalid material rather than a trust mismatch.
        let wrong_node_path = dir.path().join("wrong-node.crt");
        std::fs::write(
            &wrong_node_path,
            issue_migration_test_server_cert(&ca, "other-node", "10.44.0.11".parse().unwrap()),
        )
        .unwrap();
        std::fs::set_permissions(&wrong_node_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        cache.migration_server_certificate_path =
            Some(wrong_node_path.to_str().unwrap().to_string());
        assert!(!certificate_rotation_due(&config, &cache, now));

        std::fs::set_permissions(&server_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        cache.migration_server_certificate_path = Some(server_path.to_str().unwrap().to_string());
        assert!(!certificate_rotation_due(&config, &cache, now));
    }

    #[tokio::test]
    async fn late_enrollment_hard_deadline_lets_rotation_resume() {
        let cert_file = tempfile::NamedTempFile::new().unwrap();
        let key_file = tempfile::NamedTempFile::new().unwrap();
        let config = AgentConfig::default();

        let mut cache = NodeCache::new("node-1");
        cache.enrollment_complete = true;
        cache.certificate_path = Some(cert_file.path().to_str().unwrap().to_string());
        cache.private_key_path = Some(key_file.path().to_str().unwrap().to_string());
        let now = CERT_ROTATION_INTERVAL_SECS * 1000;
        assert!(certificate_rotation_due(&config, &cache, now));

        // A task that never completes would otherwise suppress rotation
        // forever, because the main loop only consumes finished handles.
        let mut task = Some(LateEnrollmentTask::new(tokio::spawn(async {
            std::future::pending::<LateEnrollmentTaskResult>().await
        })));
        assert!(!certificate_rotation_allowed(
            &config,
            task.as_ref(),
            &cache,
            now
        ));

        // Before the deadline the task stays in flight and rotation remains
        // deferred.
        assert!(matches!(
            poll_late_enrollment_task(&mut task, Duration::from_secs(3600)).await,
            LateEnrollmentPoll::Pending
        ));
        assert!(task.is_some());
        assert!(!certificate_rotation_allowed(
            &config,
            task.as_ref(),
            &cache,
            now
        ));

        // At the deadline the task is aborted and joined first, so no
        // certificate write can overlap, and rotation becomes eligible again.
        let polled = poll_late_enrollment_task(&mut task, Duration::ZERO).await;
        assert!(
            matches!(polled, LateEnrollmentPoll::TimedOut(Err(ref error)) if error.is_cancelled()),
            "an expired task must be aborted and joined"
        );
        assert!(task.is_none());
        assert!(certificate_rotation_allowed(
            &config,
            task.as_ref(),
            &cache,
            now
        ));
    }

    // ---- first-enrollment bootstrap result (#709) -------------------------

    struct EnrollmentTestCa {
        params: rcgen::CertificateParams,
        key: rcgen::KeyPair,
        cert_pem: Vec<u8>,
    }

    fn enrollment_test_ca(cn: &str) -> EnrollmentTestCa {
        let key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::default();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        params.key_usages = vec![
            rcgen::KeyUsagePurpose::KeyCertSign,
            rcgen::KeyUsagePurpose::CrlSign,
        ];
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, cn);
        let cert = params.self_signed(&key).unwrap();
        EnrollmentTestCa {
            params,
            key,
            cert_pem: cert.pem().into_bytes(),
        }
    }

    /// Issue a leaf and return `(cert_pem, key_pem, cert_der)`.
    fn issue_enrollment_test_leaf(
        ca: &EnrollmentTestCa,
        cn: &str,
        server: bool,
    ) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        use rcgen::string::Ia5String;

        let key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::default();
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, cn);
        params.is_ca = rcgen::IsCa::NoCa;
        params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![if server {
            rcgen::ExtendedKeyUsagePurpose::ServerAuth
        } else {
            rcgen::ExtendedKeyUsagePurpose::ClientAuth
        }];
        if server {
            params.subject_alt_names.push(rcgen::SanType::DnsName(
                Ia5String::try_from("localhost").unwrap(),
            ));
            params.subject_alt_names.push(rcgen::SanType::IpAddress(
                std::net::Ipv4Addr::LOCALHOST.into(),
            ));
        }
        let issuer = rcgen::Issuer::from_params(&ca.params, &ca.key);
        let cert = params.signed_by(&key, &issuer).unwrap();
        let der = cert.der().to_vec();
        (
            cert.pem().into_bytes(),
            key.serialize_pem().into_bytes(),
            der,
        )
    }

    #[derive(Debug, Clone)]
    struct RecordedBootstrapReport {
        node_id: String,
        status: String,
        message: String,
    }

    #[derive(Clone)]
    struct MockBootstrapService {
        expected_peer_der: Vec<u8>,
        reports: Arc<tokio::sync::Mutex<Vec<RecordedBootstrapReport>>>,
    }

    fn peer_leaf_der<T>(request: &Request<T>) -> Option<Vec<u8>> {
        let info = request
            .extensions()
            .get::<TlsConnectInfo<TcpConnectInfo>>()?;
        let certs = info.peer_certs()?;
        certs.first().map(|cert| cert.as_ref().to_vec())
    }

    #[tonic::async_trait]
    impl EnrollmentService for MockBootstrapService {
        async fn enroll_node(
            &self,
            _request: Request<proto::EnrollmentRequest>,
        ) -> Result<Response<proto::EnrollmentResponse>, Status> {
            Err(Status::unimplemented("not used by this test"))
        }

        async fn rotate_node_certificate(
            &self,
            _request: Request<proto::RotateNodeCertificateRequest>,
        ) -> Result<Response<proto::RotateNodeCertificateResponse>, Status> {
            Err(Status::unimplemented("not used by this test"))
        }

        async fn get_enrollment_trust(
            &self,
            _request: Request<proto::EnrollmentTrustRequest>,
        ) -> Result<Response<proto::EnrollmentTrustResponse>, Status> {
            Err(Status::unimplemented("not used by this test"))
        }

        async fn join_node(
            &self,
            _request: Request<proto::JoinNodeRequest>,
        ) -> Result<Response<proto::JoinNodeResponse>, Status> {
            Err(Status::unimplemented("not used by this test"))
        }

        async fn report_bootstrap_result(
            &self,
            request: Request<proto::ReportBootstrapResultRequest>,
        ) -> Result<Response<proto::AckResponse>, Status> {
            let Some(peer_der) = peer_leaf_der(&request) else {
                return Err(Status::unauthenticated("missing peer certificate"));
            };
            // Mirror the control plane's peer-node-id binding: only the
            // newly issued identity may report this node's bootstrap result.
            if peer_der != self.expected_peer_der {
                return Err(Status::permission_denied("peer node_id mismatch"));
            }
            let payload = request.into_inner();
            self.reports.lock().await.push(RecordedBootstrapReport {
                node_id: payload.node_id,
                status: payload.bootstrap_status,
                message: payload.message,
            });
            Ok(Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: "bootstrap-report".to_string(),
                    status: "ok".to_string(),
                    node_observed_generation: String::new(),
                    error_code: String::new(),
                    human_summary: "bootstrap reported".to_string(),
                    receiver_url: String::new(),
                }),
            }))
        }
    }

    async fn spawn_mock_control_plane(
        ca: &EnrollmentTestCa,
        expected_peer_der: Vec<u8>,
    ) -> (
        String,
        Arc<tokio::sync::Mutex<Vec<RecordedBootstrapReport>>>,
        oneshot::Sender<()>,
    ) {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (server_cert, server_key, _) = issue_enrollment_test_leaf(ca, "localhost", true);
        let service = MockBootstrapService {
            expected_peer_der,
            reports: Arc::new(tokio::sync::Mutex::new(Vec::new())),
        };
        let reports = service.reports.clone();
        let tls = ServerTlsConfig::new()
            .identity(Identity::from_pem(server_cert, server_key))
            .client_ca_root(Certificate::from_pem(ca.cert_pem.clone()));
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .tls_config(tls)
                .unwrap()
                .add_service(EnrollmentServiceServer::new(service))
                .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                    shutdown_rx.await.ok();
                })
                .await
                .unwrap();
        });
        (
            format!("https://localhost:{}", addr.port()),
            reports,
            shutdown_tx,
        )
    }

    #[tokio::test]
    async fn first_enrollment_reports_success_on_issued_identity() {
        let ca = enrollment_test_ca("test-ca");
        let (issued_cert, issued_key, issued_der) =
            issue_enrollment_test_leaf(&ca, "qual-node-1", false);
        let (endpoint, reports, shutdown) = spawn_mock_control_plane(&ca, issued_der).await;

        let dir = tempfile::tempdir().unwrap();
        let config = AgentConfig {
            control_plane_addr: endpoint.clone(),
            runtime_dir: dir.path().join("runtime"),
            cache_path: dir.path().join("agent-cache.json"),
            ..AgentConfig::default()
        };
        let issued = BootstrapResponse {
            node_id: "qual-node-1".to_string(),
            certificate_pem: issued_cert,
            private_key_pem: issued_key,
            ca_pem: ca.cert_pem.clone(),
            // Older control planes return no node-server identity; these
            // tests cover the node-client/reporting path only.
            server_certificate_pem: Vec::new(),
            server_private_key_pem: Vec::new(),
            node_credential: None,
            migration_tls: None,
        };
        let mut cache = NodeCache::new("qual-enroll");

        let persisted = persist_enrollment_material(&config, &mut cache, &issued).await;
        assert!(persisted, "issued material must persist");
        report_enrollment_result(&config, &cache, &issued, persisted).await;

        let reports = reports.lock().await;
        assert_eq!(reports.len(), 1, "exactly one successful report");
        assert_eq!(reports[0].node_id, "qual-node-1");
        assert_eq!(reports[0].status, "ok");
        assert_eq!(reports[0].message, "bootstrap complete");
        drop(reports);

        assert!(cache.enrollment_complete);
        assert_eq!(cache.node_id, "qual-node-1");
        let client_certificate = cache
            .certificate_path
            .as_deref()
            .expect("client certificate");
        let client_private_key = cache
            .private_key_path
            .as_deref()
            .expect("client private key");
        let ca_certificate = cache.ca_path.as_deref().expect("client CA");
        assert!(
            client_certificate.contains("/identity/g"),
            "enrollment must record a managed generation, got {client_certificate}"
        );
        assert_eq!(
            std::fs::read(client_certificate).unwrap(),
            issued.certificate_pem,
            "the cache must point at the issued client certificate"
        );
        assert_eq!(
            std::fs::read(client_private_key).unwrap(),
            issued.private_key_pem
        );
        assert_eq!(std::fs::read(ca_certificate).unwrap(), issued.ca_pem);
        assert!(
            identity::enrollment_intent(&config.runtime_dir)
                .await
                .is_none(),
            "a durable enrollment must clear its in-progress marker"
        );
        let _ = shutdown.send(());
    }

    #[tokio::test]
    async fn persist_failure_reports_failure_on_issued_identity() {
        let ca = enrollment_test_ca("test-ca");
        let (issued_cert, issued_key, issued_der) =
            issue_enrollment_test_leaf(&ca, "qual-node-1", false);
        let (endpoint, reports, shutdown) = spawn_mock_control_plane(&ca, issued_der).await;

        let dir = tempfile::tempdir().unwrap();
        let runtime_dir = dir.path().join("runtime");
        // A file where the runtime directory belongs makes every persist
        // attempt fail, simulating an unwritable runtime directory.
        std::fs::write(&runtime_dir, b"not a directory").unwrap();
        let config = AgentConfig {
            control_plane_addr: endpoint.clone(),
            runtime_dir,
            cache_path: dir.path().join("agent-cache.json"),
            ..AgentConfig::default()
        };
        let issued = BootstrapResponse {
            node_id: "qual-node-1".to_string(),
            certificate_pem: issued_cert,
            private_key_pem: issued_key,
            ca_pem: ca.cert_pem.clone(),
            // Older control planes return no node-server identity; these
            // tests cover the node-client/reporting path only.
            server_certificate_pem: Vec::new(),
            server_private_key_pem: Vec::new(),
            node_credential: None,
            migration_tls: None,
        };
        let mut cache = NodeCache::new("qual-enroll");

        let persisted = persist_enrollment_material(&config, &mut cache, &issued).await;
        assert!(!persisted, "persist failure must be detected");
        assert!(!cache.enrollment_complete, "failed persist must not enroll");
        report_enrollment_result(&config, &cache, &issued, persisted).await;

        let reports = reports.lock().await;
        assert_eq!(reports.len(), 1, "exactly one failure report");
        assert_eq!(reports[0].node_id, "qual-node-1");
        assert_eq!(reports[0].status, "failed");
        assert_eq!(reports[0].message, "failed to persist enrollment material");
        drop(reports);
        let _ = shutdown.send(());
    }

    /// The identity generation can commit while the NodeCache record cannot be
    /// written (disk full, permission change). The persist step must fail
    /// closed rather than claim durable enrollment, but the committed
    /// generation is authoritative and the marker stays so the next startup
    /// finalizes the cache from `identity/enrollment.json` instead of
    /// re-enrolling with a consumed bootstrap token.
    #[tokio::test]
    async fn cache_save_failure_is_reported_and_finalized_at_startup() {
        let ca = enrollment_test_ca("test-ca");
        let (issued_cert, issued_key, issued_der) =
            issue_enrollment_test_leaf(&ca, "qual-node-1", false);
        let (endpoint, reports, shutdown) = spawn_mock_control_plane(&ca, issued_der).await;

        let dir = tempfile::tempdir().unwrap();
        // A directory where the cache file belongs makes the atomic rename
        // fail after the certificate/key/CA writes have succeeded.
        let cache_path = dir.path().join("agent-cache.json");
        std::fs::create_dir(&cache_path).unwrap();
        let config = AgentConfig {
            control_plane_addr: endpoint.clone(),
            runtime_dir: dir.path().join("runtime"),
            cache_path,
            ..AgentConfig::default()
        };
        let issued = BootstrapResponse {
            node_id: "qual-node-1".to_string(),
            certificate_pem: issued_cert,
            private_key_pem: issued_key,
            ca_pem: ca.cert_pem.clone(),
            // Older control planes return no node-server identity; these
            // tests cover the node-client/reporting path only.
            server_certificate_pem: Vec::new(),
            server_private_key_pem: Vec::new(),
            node_credential: None,
            migration_tls: None,
        };
        let mut cache = NodeCache::new("qual-enroll");

        let persisted = persist_enrollment_material(&config, &mut cache, &issued).await;
        assert!(
            !persisted,
            "a cache-save failure must not be reported as durable enrollment"
        );
        assert!(
            !cache.enrollment_complete,
            "a cache-save failure must clear enrollment_complete"
        );
        let committed_certificate = cache
            .certificate_path
            .clone()
            .expect("the committed generation is still recorded in memory");
        assert!(
            committed_certificate.contains("/identity/g"),
            "the committed generation must be on disk, got {committed_certificate}"
        );
        let current =
            std::fs::read_to_string(identity::identity_dir(&config.runtime_dir).join("current"))
                .expect("the pointer commit must survive the cache failure");
        assert!(current.trim().starts_with('g'));
        assert!(
            identity::enrollment_intent(&config.runtime_dir)
                .await
                .is_some(),
            "the marker must stay until the cache is durable"
        );
        report_enrollment_result(&config, &cache, &issued, persisted).await;

        let reports = reports.lock().await;
        assert_eq!(reports.len(), 1, "exactly one failure report");
        assert_eq!(reports[0].node_id, "qual-node-1");
        assert_eq!(reports[0].status, "failed");
        assert_eq!(reports[0].message, "failed to persist enrollment material");
        drop(reports);

        // Repair the cache and simulate a restart: the marker finalizes the
        // committed generation without contacting the enrollment endpoint.
        std::fs::remove_dir(&config.cache_path).unwrap();
        let mut restarted = NodeCache::new("qual-enroll");
        assert!(
            finalize_enrollment_from_marker(&config, &mut restarted).await,
            "startup must finalize the committed enrollment generation"
        );
        assert!(restarted.enrollment_complete);
        assert_eq!(restarted.node_id, "qual-node-1");
        assert_eq!(
            restarted.certificate_path.as_deref(),
            Some(committed_certificate.as_str())
        );
        assert!(identity::enrollment_intent(&config.runtime_dir)
            .await
            .is_none());
        let _ = shutdown.send(());
    }

    // ---- E01.3a-3: node-server identity ----------------------------------

    const EXPECTED_FILE_MODES: [(&str, u32); 6] = [
        ("client.crt", 0o644),
        ("client.key", 0o600),
        ("ca.crt", 0o644),
        ("server.crt", 0o644),
        ("server.key", 0o600),
        ("enrollment.json", 0o644),
    ];

    fn enrollment_response_with_server_identity(
        ca: &EnrollmentTestCa,
    ) -> (BootstrapResponse, Vec<u8>, Vec<u8>) {
        let (client_cert, client_key, _) = issue_enrollment_test_leaf(ca, "node-1", false);
        let (server_cert, server_key, _) = issue_enrollment_test_leaf(ca, "node-1", true);
        let issued = BootstrapResponse {
            node_id: "node-1".to_string(),
            certificate_pem: client_cert,
            private_key_pem: client_key,
            ca_pem: ca.cert_pem.clone(),
            server_certificate_pem: server_cert.clone(),
            server_private_key_pem: server_key.clone(),
            node_credential: None,
            migration_tls: None,
        };
        (issued, server_cert, server_key)
    }

    fn enrollment_test_config(dir: &tempfile::TempDir) -> AgentConfig {
        AgentConfig {
            runtime_dir: dir.path().join("runtime"),
            cache_path: dir.path().join("agent-cache.json"),
            ..AgentConfig::default()
        }
    }

    fn enrollment_test_metadata(
        intent: &identity::EnrollmentIntent,
        node_id: &str,
    ) -> identity::EnrollmentMetadata {
        identity::EnrollmentMetadata {
            schema: identity::EnrollmentMetadata::SCHEMA,
            enrollment_id: intent.enrollment_id.clone(),
            node_id: node_id.to_string(),
            client_serial: None,
            server_serial: None,
            issued_unix_ms: intent.started_unix_ms,
        }
    }

    fn enrollment_test_material<'a>(
        issued: &'a BootstrapResponse,
        metadata: Option<&'a identity::EnrollmentMetadata>,
    ) -> GenerationMaterial<'a> {
        GenerationMaterial {
            client_certificate: &issued.certificate_pem,
            client_private_key: &issued.private_key_pem,
            ca_certificate: &issued.ca_pem,
            server_certificate: Some(&issued.server_certificate_pem),
            server_private_key: Some(&issued.server_private_key_pem),
            enrollment: metadata,
            node_credential: issued.node_credential.as_ref(),
            migration_ca_certificate: None,
            migration_client_certificate: None,
            migration_client_private_key: None,
            migration_server_certificate: None,
            migration_server_private_key: None,
        }
    }

    fn managed_generation_names(config: &AgentConfig) -> Vec<String> {
        let mut names = Vec::new();
        let identity_dir = identity::identity_dir(&config.runtime_dir);
        for entry in std::fs::read_dir(&identity_dir).expect("identity directory") {
            let name = entry
                .expect("identity directory entry")
                .file_name()
                .to_string_lossy()
                .to_string();
            if !name.starts_with('.') {
                names.push(name);
            }
        }
        names.sort();
        names
    }

    fn grpc_test_config() -> AgentGrpcConfig {
        AgentGrpcConfig {
            bind: "0.0.0.0:9443".parse().unwrap(),
            advertise_addr: "192.0.2.10".parse().unwrap(),
            port: 9443,
            allow_wildcard_bind: true,
            client_ca_path: PathBuf::from("/etc/chv/tls/control-plane-client-ca.crt"),
            cert_path: None,
            key_path: None,
            allowed_client_identity: "chv-controlplane-client".to_string(),
        }
    }

    #[tokio::test]
    async fn enrollment_persists_both_node_identities() {
        let ca = enrollment_test_ca("test-ca");
        let (issued, server_cert, server_key) = enrollment_response_with_server_identity(&ca);
        let dir = tempfile::tempdir().unwrap();
        let config = enrollment_test_config(&dir);
        let mut cache = NodeCache::new("qual-enroll");

        assert!(
            persist_enrollment_material(&config, &mut cache, &issued).await,
            "both identities must persist"
        );
        assert!(cache.enrollment_complete, "enrollment must be complete");

        let client_certificate = cache
            .certificate_path
            .as_deref()
            .expect("client certificate");
        let client_private_key = cache
            .private_key_path
            .as_deref()
            .expect("client private key");
        let ca_certificate = cache.ca_path.as_deref().expect("client CA");
        let server_certificate = cache
            .server_certificate_path
            .as_deref()
            .expect("node-server certificate");
        let server_private_key = cache
            .server_private_key_path
            .as_deref()
            .expect("node-server private key");
        let generation_dir = Path::new(client_certificate)
            .parent()
            .expect("generation directory");
        assert!(
            generation_dir.starts_with(identity::identity_dir(&config.runtime_dir)),
            "enrollment must publish a managed generation under identity/"
        );
        for path in [
            client_private_key,
            ca_certificate,
            server_certificate,
            server_private_key,
        ] {
            assert_eq!(
                Path::new(path).parent(),
                Some(generation_dir),
                "every identity file belongs to the same generation"
            );
        }

        for (name, mode) in EXPECTED_FILE_MODES {
            let metadata = std::fs::metadata(generation_dir.join(name)).unwrap();
            assert_eq!(metadata.permissions().mode() & 0o777, mode, "{name} mode");
        }
        assert_eq!(
            std::fs::read(server_certificate).unwrap(),
            server_cert,
            "the generation must carry the issued node-server certificate"
        );
        assert_eq!(std::fs::read(server_private_key).unwrap(), server_key);

        let generation = generation_dir
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let metadata = identity::read_generation_metadata(&config.runtime_dir, &generation)
            .await
            .expect("enrollment metadata must be durable inside the generation");
        assert_eq!(metadata.node_id, "node-1");
        let issued_client_serial = chv_agent_core::tls::certificate_serial_from_pem(
            &issued.certificate_pem,
            "issued client certificate",
        )
        .unwrap();
        let issued_server_serial = chv_agent_core::tls::certificate_serial_from_pem(
            &issued.server_certificate_pem,
            "issued server certificate",
        )
        .unwrap();
        assert_eq!(
            metadata.client_serial.as_deref(),
            Some(issued_client_serial.as_str())
        );
        assert_eq!(
            metadata.server_serial.as_deref(),
            Some(issued_server_serial.as_str())
        );

        // The persisted node-server key must be usable by the listener: the
        // issuer mints ECDSA PKCS#8, and rustls parses it here exactly as
        // `serve_tcp` will. `validate` builds a rustls config, so the
        // process-level provider must be installed (this test also runs in
        // isolation, where no other test installed it).
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let listener = TcpListenerConfig::from_pem(
            std::fs::read(server_certificate).unwrap(),
            std::fs::read(server_private_key).unwrap(),
            ca.cert_pem.clone(),
            "chv-controlplane-client",
        )
        .expect("persisted node-server material must build a listener config");
        listener
            .validate()
            .expect("rustls must accept the persisted ECDSA PKCS#8 node-server key");
    }

    fn test_node_agent_credential(
        node_id: &str,
        credential_id: &str,
        secret: &str,
        epoch: u64,
    ) -> chv_common::NodeAgentCredential {
        chv_common::NodeAgentCredential {
            credential_id: credential_id.to_string(),
            secret: secret.to_string(),
            node_id: node_id.to_string(),
            audience: chv_common::node_agent_audience(node_id),
            epoch,
        }
    }

    #[tokio::test]
    async fn enrollment_persists_node_credential_mode_0600_without_caching_the_secret() {
        let ca = enrollment_test_ca("test-ca");
        let (mut issued, _server_cert, _server_key) = enrollment_response_with_server_identity(&ca);
        let credential = test_node_agent_credential(
            "node-1",
            "chv-cred-test-1",
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            1,
        );
        issued.node_credential = Some(credential.clone());
        let dir = tempfile::tempdir().unwrap();
        let config = enrollment_test_config(&dir);
        let mut cache = NodeCache::new("qual-enroll");

        assert!(
            persist_enrollment_material(&config, &mut cache, &issued).await,
            "enrollment with a node credential must persist"
        );
        assert!(cache.enrollment_complete);
        let credential_path = cache
            .node_credential_path
            .as_deref()
            .expect("credential path recorded");
        let credential_path = Path::new(credential_path);
        let client_certificate = Path::new(cache.certificate_path.as_deref().unwrap());
        assert_eq!(
            credential_path.parent(),
            client_certificate.parent(),
            "the credential belongs to the same identity generation"
        );
        let mode = std::fs::metadata(credential_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "node credential file must be mode 0600");
        assert_eq!(
            identity::read_node_credential(credential_path, "node-1")
                .await
                .expect("persisted credential is readable and bound"),
            credential
        );
        let cache_text = std::fs::read_to_string(&config.cache_path).expect("cache file written");
        assert!(cache_text.contains("node_credential_path"));
        assert!(
            !cache_text.contains(&credential.secret),
            "cache.json must never contain the credential secret"
        );

        // Validation is fail-closed on mode, node/audience binding, and
        // malformed records; error text never includes the secret.
        std::fs::set_permissions(credential_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = identity::read_node_credential(credential_path, "node-1")
            .await
            .expect_err("mode 0644 must be refused");
        assert!(err.to_string().contains("0600"), "{err}");
        assert!(!err.to_string().contains(&credential.secret));
        std::fs::set_permissions(credential_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        let err = identity::read_node_credential(credential_path, "node-2")
            .await
            .expect_err("credential issued to node-1 must not be adopted by node-2");
        assert!(err.to_string().contains("node-1") || err.to_string().contains("node-2"));

        let mut record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(credential_path).unwrap()).unwrap();
        record["audience"] = serde_json::json!("chv:agent:node-2");
        std::fs::write(credential_path, serde_json::to_vec(&record).unwrap()).unwrap();
        std::fs::set_permissions(credential_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        identity::read_node_credential(credential_path, "node-1")
            .await
            .expect_err("wrong audience must be refused");
    }

    fn write_test_credential_file(path: &Path, credential: &chv_common::NodeAgentCredential) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let record = identity::NodeCredentialRecord::from_credential(credential);
        std::fs::write(path, serde_json::to_vec(&record).unwrap()).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn credential_auth_request(credential: &chv_common::NodeAgentCredential) -> tonic::Request<()> {
        let mut request = tonic::Request::new(());
        for (key, value) in [
            (
                chv_common::NODE_CREDENTIAL_ID_METADATA_KEY,
                credential.credential_id.as_str(),
            ),
            (
                chv_common::NODE_CREDENTIAL_SECRET_METADATA_KEY,
                credential.secret.as_str(),
            ),
            (
                chv_common::NODE_CREDENTIAL_NODE_METADATA_KEY,
                credential.node_id.as_str(),
            ),
            (
                chv_common::NODE_CREDENTIAL_AUDIENCE_METADATA_KEY,
                credential.audience.as_str(),
            ),
        ] {
            request
                .metadata_mut()
                .insert(key, value.parse().expect("credential metadata value"));
        }
        request.metadata_mut().insert(
            chv_common::NODE_CREDENTIAL_EPOCH_METADATA_KEY,
            credential.epoch.to_string().parse().unwrap(),
        );
        request
    }

    fn legacy_token_auth_request(token: &str) -> tonic::Request<()> {
        let mut request = tonic::Request::new(());
        request.metadata_mut().insert(
            chv_common::NODE_AUTH_METADATA_KEY,
            token.parse().expect("legacy token metadata value"),
        );
        request
    }

    #[tokio::test]
    async fn credential_refresh_failure_fails_closed_and_blocks_restart_in_both_topologies() {
        for topology in [
            DeploymentTopology::SingleHost,
            DeploymentTopology::MultiHost,
        ] {
            let ca = enrollment_test_ca("node-ca");
            let dir = tempfile::tempdir().unwrap();
            let mut config = enrollment_test_config(&dir);
            config.deployment.topology = topology;
            let (mut issued, _, _) = enrollment_response_with_server_identity(&ca);
            let old = test_node_agent_credential(
                "node-1",
                "chv-cred-old",
                "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                1,
            );
            issued.node_credential = Some(old.clone());
            let mut cache = NodeCache::new("qual-enroll");
            assert!(persist_enrollment_material(&config, &mut cache, &issued).await);
            let credential_path = PathBuf::from(
                cache
                    .node_credential_path
                    .clone()
                    .expect("credential recorded"),
            );
            let cache = Arc::new(tokio::sync::Mutex::new(cache));
            let mut auth = AgentAuth::with_node_credential(
                "legacy-shared-token",
                old.clone(),
                true,
                false,
                Vec::new(),
            );
            tonic::service::Interceptor::call(&mut auth, credential_auth_request(&old))
                .expect("the old credential authenticates before the failed refresh");

            std::fs::remove_file(&credential_path).unwrap();
            let error = refresh_agent_auth_credential(&auth, &config, &cache)
                .await
                .expect_err("a missing recorded credential must fail the refresh");
            assert!(
                error.contains("node credential") || error.contains("node_credential"),
                "refresh error must name the credential failure: {error}"
            );
            let status =
                tonic::service::Interceptor::call(&mut auth, credential_auth_request(&old))
                    .expect_err("failure after rotation must retire the superseded credential");
            assert_eq!(status.code(), tonic::Code::Unauthenticated);
            let status = tonic::service::Interceptor::call(
                &mut auth,
                legacy_token_auth_request("legacy-shared-token"),
            )
            .expect_err("failure must not reopen the legacy shared token");
            assert_eq!(status.code(), tonic::Code::Unauthenticated);

            let restart = build_agent_auth(&config, &cache)
                .await
                .err()
                .expect("restart with a missing recorded credential must fail closed");
            let message = restart.to_string();
            assert!(
                message.contains("credential") || message.contains("node_credential"),
                "restart error must explain the missing credential: {message}"
            );
        }
    }

    #[tokio::test]
    async fn old_control_plane_rotation_omission_preserves_existing_credential_and_rejects_missing_one(
    ) {
        for topology in [
            DeploymentTopology::SingleHost,
            DeploymentTopology::MultiHost,
        ] {
            let ca = enrollment_test_ca("node-ca");
            let dir = tempfile::tempdir().unwrap();
            let mut config = enrollment_test_config(&dir);
            config.deployment.topology = topology;
            let (mut issued, _, _) = enrollment_response_with_server_identity(&ca);
            let credential = test_node_agent_credential(
                "node-1",
                "chv-cred-stable",
                "1111111111111111111111111111111111111111111111111111111111111111",
                1,
            );
            issued.node_credential = Some(credential.clone());
            let mut cache = NodeCache::new("qual-enroll");
            assert!(persist_enrollment_material(&config, &mut cache, &issued).await);
            let old_path = PathBuf::from(
                cache
                    .node_credential_path
                    .clone()
                    .expect("credential recorded"),
            );
            let cache = Arc::new(tokio::sync::Mutex::new(cache));

            // An older control plane omits node_credential on rotation. The
            // existing credential must be carried into the new generation.
            let mut rotated = issued_rotation(&ca);
            rotated.node_credential = None;
            apply_rotation(&config, &cache, &rotated, StageHooks::default())
                .await
                .expect("old-control-plane rotation must preserve the existing credential");
            let new_path = PathBuf::from(
                cache
                    .lock()
                    .await
                    .node_credential_path
                    .clone()
                    .expect("new generation still records the credential"),
            );
            assert_ne!(new_path, old_path);
            assert_eq!(
                identity::read_runtime_node_credential(&config.runtime_dir, &new_path, "node-1",)
                    .await
                    .unwrap(),
                credential
            );

            // A recorded credential whose file disappeared is never treated as
            // legacy compatibility: an old-CP rotation without a credential
            // must fail instead of publishing a credential-less generation.
            std::fs::remove_file(&new_path).unwrap();
            let before = cache.lock().await.certificate_path.clone();
            let error = apply_rotation(
                &config,
                &cache,
                &issued_rotation(&ca),
                StageHooks::default(),
            )
            .await
            .expect_err("missing recorded credential must fail the rotation");
            assert!(
                error.contains("downgrading") || error.contains("unusable"),
                "rotation error must refuse the downgrade: {error}"
            );
            assert_eq!(
                cache.lock().await.certificate_path,
                before,
                "{topology:?}: failed rotation must leave the cache untouched"
            );
        }

        // A pre-#1054 single-host identity with no credential history remains
        // compatible with an old control plane's rotation response.
        let ca = enrollment_test_ca("node-ca");
        let dir = tempfile::tempdir().unwrap();
        let config = rotation_config(&dir, &ca);
        let mut cache = NodeCache::new("node-1");
        seed_legacy_identity(&config, &mut cache, &ca);
        let cache = Arc::new(tokio::sync::Mutex::new(cache));
        let mut rotated = issued_rotation(&ca);
        rotated.node_credential = None;
        apply_rotation(&config, &cache, &rotated, StageHooks::default())
            .await
            .expect("single-host legacy identity keeps working without a credential");
        assert!(cache.lock().await.node_credential_path.is_none());

        // Multi-host has no legacy compatibility: omitting the credential
        // without prior credential history is refused before publish.
        let ca = enrollment_test_ca("node-ca");
        let dir = tempfile::tempdir().unwrap();
        let mut config = rotation_config(&dir, &ca);
        config.deployment.topology = DeploymentTopology::MultiHost;
        let mut cache = NodeCache::new("node-1");
        seed_legacy_identity(&config, &mut cache, &ca);
        let cache = Arc::new(tokio::sync::Mutex::new(cache));
        let mut rotated = issued_rotation(&ca);
        rotated.node_credential = None;
        let error = apply_rotation(&config, &cache, &rotated, StageHooks::default())
            .await
            .expect_err("multi-host must refuse a credential-less rotation");
        assert!(error.contains("multi-host"), "{error}");
    }

    #[tokio::test]
    async fn old_control_plane_enrollment_omission_does_not_drop_an_adopted_credential() {
        for topology in [
            DeploymentTopology::SingleHost,
            DeploymentTopology::MultiHost,
        ] {
            let ca = enrollment_test_ca("node-ca");
            let dir = tempfile::tempdir().unwrap();
            let mut config = enrollment_test_config(&dir);
            config.deployment.topology = topology;
            let (mut issued, _, _) = enrollment_response_with_server_identity(&ca);
            let credential = test_node_agent_credential(
                "node-1",
                "chv-cred-keep",
                "2222222222222222222222222222222222222222222222222222222222222222",
                1,
            );
            issued.node_credential = Some(credential.clone());
            let mut cache = NodeCache::new("qual-enroll");
            assert!(persist_enrollment_material(&config, &mut cache, &issued).await);

            let (mut old_cp, _, _) = enrollment_response_with_server_identity(&ca);
            old_cp.node_credential = None;
            assert!(
                persist_enrollment_material(&config, &mut cache, &old_cp).await,
                "{topology:?}: old-CP re-enrollment must preserve the adopted credential"
            );
            let path = PathBuf::from(
                cache
                    .node_credential_path
                    .clone()
                    .expect("credential recorded"),
            );
            assert_eq!(
                identity::read_runtime_node_credential(&config.runtime_dir, &path, "node-1")
                    .await
                    .unwrap(),
                credential
            );
        }
    }

    async fn assert_missing_recorded_credential_cannot_fall_back_to_legacy(
        config: &AgentConfig,
        cache: &mut NodeCache,
    ) {
        let recorded = PathBuf::from(
            cache
                .node_credential_path
                .clone()
                .expect("credential path recorded"),
        );
        std::fs::remove_file(&recorded).unwrap();
        let cached = cached_identity_paths(cache);
        let resolved = identity::resolve_identity(
            &config.runtime_dir,
            "node-1",
            cached.as_ref(),
            server_validation(config.agent.grpc.as_ref()),
            config.agent.grpc.is_some(),
        )
        .await;
        assert!(
            resolved.is_none(),
            "a missing recorded credential must fail closed, not fall back to the legacy layout"
        );
    }

    #[tokio::test]
    async fn missing_recorded_credential_file_fails_closed_in_both_topologies() {
        for topology in [
            DeploymentTopology::SingleHost,
            DeploymentTopology::MultiHost,
        ] {
            let ca = enrollment_test_ca("node-ca");
            let dir = tempfile::tempdir().unwrap();
            let mut config = enrollment_test_config(&dir);
            config.deployment.topology = topology;
            // Seed the flat legacy layout as well: once a credential is
            // recorded, its missing file must not fall back to this layout.
            let mut cache = NodeCache::new("node-1");
            seed_legacy_identity(&config, &mut cache, &ca);
            let (mut issued, _, _) = enrollment_response_with_server_identity(&ca);
            issued.node_credential = Some(test_node_agent_credential(
                "node-1",
                "chv-cred-missing",
                "3333333333333333333333333333333333333333333333333333333333333333",
                1,
            ));
            assert!(persist_enrollment_material(&config, &mut cache, &issued).await);
            let cache_arc = Arc::new(tokio::sync::Mutex::new(cache.clone()));
            load_cached_node_credential(&config, &cache_arc)
                .await
                .expect("recorded credential loads before deletion");
            assert_missing_recorded_credential_cannot_fall_back_to_legacy(&config, &mut cache)
                .await;
            let cache_arc = Arc::new(tokio::sync::Mutex::new(cache));
            let err = build_agent_auth(&config, &cache_arc)
                .await
                .err()
                .expect("missing recorded credential must block startup auth");
            assert!(
                err.to_string().contains("credential"),
                "{topology:?}: {err}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn identity_credential_loader_rejects_symlinks_path_escape_and_insecure_mode() {
        let dir = tempfile::tempdir().unwrap();
        let runtime_dir = dir.path().join("runtime");
        let identity_dir = runtime_dir.join("identity");
        let generation = "g0000000000001-abc";
        let credential = test_node_agent_credential(
            "node-1",
            "chv-cred-loader",
            "4444444444444444444444444444444444444444444444444444444444444444",
            1,
        );
        let credential_path = identity_dir
            .join(generation)
            .join(identity::NODE_CREDENTIAL);
        write_test_credential_file(&credential_path, &credential);

        assert_eq!(
            identity::read_runtime_node_credential(&runtime_dir, &credential_path, "node-1")
                .await
                .expect("valid runtime credential loads"),
            credential
        );

        // Mode rejection on the runtime loader.
        std::fs::set_permissions(&credential_path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let error =
            identity::read_runtime_node_credential(&runtime_dir, &credential_path, "node-1")
                .await
                .expect_err("mode 0640 must be rejected");
        assert!(error.to_string().contains("0600"), "{error}");
        std::fs::set_permissions(&credential_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        // A special file (FIFO) at the credential path must be rejected by
        // regular-file validation without waiting for a writer.
        std::fs::remove_file(&credential_path).unwrap();
        let fifo_path = std::ffi::CString::new(credential_path.as_os_str().as_bytes()).unwrap();
        // SAFETY: fifo_path is a valid NUL-terminated path in our tempdir.
        let mkfifo_result = unsafe { libc::mkfifo(fifo_path.as_ptr(), 0o600) };
        assert_eq!(
            mkfifo_result,
            0,
            "mkfifo failed: {}",
            std::io::Error::last_os_error()
        );
        let fifo_runtime_dir = runtime_dir.clone();
        let fifo_credential_path = credential_path.clone();
        let fifo_load = tokio::spawn(async move {
            identity::read_runtime_node_credential(
                &fifo_runtime_dir,
                &fifo_credential_path,
                "node-1",
            )
            .await
        });
        let error = tokio::time::timeout(Duration::from_secs(2), fifo_load)
            .await
            .expect("special-file credential validation must not block")
            .expect("credential loader task must not panic")
            .expect_err("FIFO credential path must be rejected");
        assert!(error.to_string().contains("regular file"), "{error}");

        // Final-component symlink must be rejected even when it targets a
        // valid 0600 credential file.
        let outside = dir.path().join("outside");
        let outside_credential = outside.join("node-credential.json");
        write_test_credential_file(&outside_credential, &credential);
        std::fs::remove_file(&credential_path).unwrap();
        std::os::unix::fs::symlink(&outside_credential, &credential_path).unwrap();
        let error =
            identity::read_runtime_node_credential(&runtime_dir, &credential_path, "node-1")
                .await
                .expect_err("symlinked credential file must be rejected");
        assert!(
            error.to_string().contains("symlink") || error.to_string().contains("regular file"),
            "{error}"
        );
        std::fs::remove_file(&credential_path).unwrap();

        // Symlinked generation directory must be rejected via O_NOFOLLOW.
        let outside_generation = outside.join("generation");
        write_test_credential_file(
            &outside_generation.join(identity::NODE_CREDENTIAL),
            &credential,
        );
        std::os::unix::fs::symlink(&outside_generation, identity_dir.join("g0000000000002-def"))
            .unwrap();
        let symlinked_generation = identity_dir
            .join("g0000000000002-def")
            .join(identity::NODE_CREDENTIAL);
        let error =
            identity::read_runtime_node_credential(&runtime_dir, &symlinked_generation, "node-1")
                .await
                .expect_err("symlinked identity generation must be rejected");
        assert!(
            error.to_string().contains("symlink") || error.to_string().contains("real directory"),
            "{error}"
        );

        // Symlinked identity directory itself must be rejected.
        let symlink_root = dir.path().join("runtime-symlink");
        std::fs::create_dir_all(&symlink_root).unwrap();
        std::os::unix::fs::symlink(&identity_dir, symlink_root.join("identity")).unwrap();
        let through_identity_symlink = symlink_root
            .join("identity")
            .join(generation)
            .join(identity::NODE_CREDENTIAL);
        let error = identity::read_runtime_node_credential(
            &symlink_root,
            &through_identity_symlink,
            "node-1",
        )
        .await
        .expect_err("symlinked identity path component must be rejected");
        assert!(
            error.to_string().contains("symlink") || error.to_string().contains("real directory"),
            "{error}"
        );

        // A path outside the expected runtime identity generation is rejected
        // before any file is opened.
        let outside_runtime = dir.path().join("other-runtime");
        let outside_path = outside_runtime
            .join("identity")
            .join(generation)
            .join("node-credential.json");
        write_test_credential_file(&outside_path, &credential);
        let error = identity::read_runtime_node_credential(&runtime_dir, &outside_path, "node-1")
            .await
            .expect_err("credential path outside runtime identity dir must be rejected");
        assert!(error.to_string().contains("must be inside"), "{error}");
        let traversal = identity_dir
            .join("..")
            .join("outside")
            .join("node-credential.json");
        write_test_credential_file(
            &runtime_dir.join("outside").join("node-credential.json"),
            &credential,
        );
        let error = identity::read_runtime_node_credential(&runtime_dir, &traversal, "node-1")
            .await
            .expect_err("path traversal outside identity dir must be rejected");
        assert!(error.to_string().contains("must be inside"), "{error}");
    }

    #[tokio::test]
    async fn enrollment_refuses_a_node_credential_bound_to_another_node() {
        let ca = enrollment_test_ca("test-ca");
        let (mut issued, _server_cert, _server_key) = enrollment_response_with_server_identity(&ca);
        issued.node_credential = Some(test_node_agent_credential(
            "node-other",
            "chv-cred-other",
            "secret-other",
            1,
        ));
        let dir = tempfile::tempdir().unwrap();
        let config = enrollment_test_config(&dir);
        let mut cache = NodeCache::new("qual-enroll");

        assert!(
            !persist_enrollment_material(&config, &mut cache, &issued).await,
            "a credential bound to another node must not be persisted"
        );
        assert!(!cache.enrollment_complete);
        assert!(cache.node_credential_path.is_none());
        assert!(
            cache.certificate_path.is_none(),
            "no identity generation may be published"
        );
    }

    #[tokio::test]
    async fn enrollment_without_server_pems_keeps_existing_server_identity() {
        let ca = enrollment_test_ca("test-ca");
        let (client_cert, client_key, _) = issue_enrollment_test_leaf(&ca, "node-1", false);
        let dir = tempfile::tempdir().unwrap();
        let config = enrollment_test_config(&dir);
        std::fs::create_dir_all(&config.runtime_dir).unwrap();
        let server_cert_path = config.runtime_dir.join("agent-server.crt");
        let server_key_path = config.runtime_dir.join("agent-server.key");
        std::fs::write(&server_cert_path, b"old-server-cert").unwrap();
        std::fs::write(&server_key_path, b"old-server-key").unwrap();

        let mut cache = NodeCache::new("qual-enroll");
        cache.server_certificate_path = Some(server_cert_path.to_string_lossy().to_string());
        cache.server_private_key_path = Some(server_key_path.to_string_lossy().to_string());

        let issued = BootstrapResponse {
            node_id: "node-1".to_string(),
            certificate_pem: client_cert,
            private_key_pem: client_key,
            ca_pem: ca.cert_pem.clone(),
            // An older control plane: no node-server identity in the response.
            server_certificate_pem: Vec::new(),
            server_private_key_pem: Vec::new(),
            node_credential: None,
            migration_tls: None,
        };

        assert!(
            persist_enrollment_material(&config, &mut cache, &issued).await,
            "client material alone must still enroll"
        );
        assert!(cache.enrollment_complete);
        assert_eq!(
            std::fs::read(&server_cert_path).unwrap(),
            b"old-server-cert",
            "the pre-generation server files must never be overwritten"
        );
        assert_eq!(std::fs::read(&server_key_path).unwrap(), b"old-server-key");

        let published_server_certificate = cache
            .server_certificate_path
            .as_deref()
            .expect("the retained server pair belongs to the new generation");
        let published_server_private_key = cache
            .server_private_key_path
            .as_deref()
            .expect("the retained server pair belongs to the new generation");
        assert!(
            published_server_certificate.contains("/identity/g"),
            "the retained pair must be carried inside the enrollment generation"
        );
        assert_eq!(
            std::fs::read(published_server_certificate).unwrap(),
            b"old-server-cert"
        );
        assert_eq!(
            std::fs::read(published_server_private_key).unwrap(),
            b"old-server-key"
        );
    }

    #[tokio::test]
    async fn failed_server_key_write_keeps_enrollment_incomplete() {
        let ca = enrollment_test_ca("test-ca");
        let (issued, _, _) = enrollment_response_with_server_identity(&ca);
        let dir = tempfile::tempdir().unwrap();
        let config = enrollment_test_config(&dir);
        let mut cache = NodeCache::new("qual-enroll");

        assert!(
            !persist_enrollment_material_with_hooks(
                &config,
                &mut cache,
                &issued,
                StageHooks {
                    // Index 4 is the staged node-server private key.
                    fail_write_at: Some(4),
                    ..StageHooks::default()
                },
            )
            .await,
            "a failed node-server key write must not claim durable enrollment"
        );
        assert!(!cache.enrollment_complete);
        assert!(cache.server_certificate_path.is_none());
        assert!(cache.server_private_key_path.is_none());
        assert!(
            identity::enrollment_intent(&config.runtime_dir)
                .await
                .is_some(),
            "a failed publish keeps the intent marker"
        );
        assert!(
            !identity::identity_dir(&config.runtime_dir)
                .join("current")
                .exists(),
            "a failed publish must not commit a pointer"
        );
    }

    fn identity_serial(path: &str, role: &str) -> String {
        let pem = std::fs::read(path).unwrap();
        chv_agent_core::tls::certificate_serial_from_pem(&pem, role).unwrap()
    }

    #[tokio::test]
    async fn re_enrollment_publishes_a_generation_that_outranks_the_old_identity() {
        let ca = enrollment_test_ca("test-ca");
        let dir = tempfile::tempdir().unwrap();
        let config = rotation_config(&dir, &ca);
        let mut cache = NodeCache::new("old-node");

        let (old, _, _) = enrollment_response_with_server_identity(&ca);
        assert!(persist_enrollment_material(&config, &mut cache, &old).await);
        let old_generation = Path::new(cache.certificate_path.as_deref().unwrap())
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let old_client_serial =
            identity_serial(cache.certificate_path.as_deref().unwrap(), "old client");
        let old_server_serial = identity_serial(
            cache.server_certificate_path.as_deref().unwrap(),
            "old server",
        );

        // Operator reset of the enrollment state: the cache (and, in the real
        // runbook, the whole identity directory) is gone before a fresh
        // issued identity arrives.
        std::fs::remove_file(&config.cache_path).unwrap();
        let (fresh, _, _) = enrollment_response_with_server_identity(&ca);
        assert!(persist_enrollment_material(&config, &mut cache, &fresh).await);
        let fresh_client_serial =
            identity_serial(cache.certificate_path.as_deref().unwrap(), "fresh client");
        let fresh_server_serial = identity_serial(
            cache.server_certificate_path.as_deref().unwrap(),
            "fresh server",
        );
        assert_ne!(old_client_serial, fresh_client_serial);
        assert_ne!(old_server_serial, fresh_server_serial);
        let identity_dir = identity::identity_dir(&config.runtime_dir);
        assert!(
            identity_dir.join(&old_generation).exists(),
            "the superseded generation is retained as the last-known-good fallback"
        );
        assert_eq!(
            std::fs::read_to_string(identity_dir.join("previous"))
                .unwrap()
                .trim(),
            old_generation,
            "the old generation may only be `previous`, never current"
        );

        for restart in 0..2 {
            let mut restarted = load_or_initialize_cache(&config).await.unwrap();
            assert!(
                !finalize_enrollment_from_marker(&config, &mut restarted).await,
                "restart {restart}: a completed enrollment has no marker"
            );
            recover_identity_layout(&config, &mut restarted).await;
            assert!(restarted.enrollment_complete);
            let resolved = identity::resolve_identity(
                &config.runtime_dir,
                "node-1",
                cached_identity_paths(&restarted).as_ref(),
                Some(test_server_validation(config.agent.grpc.as_ref().unwrap())),
                true,
            )
            .await
            .expect("startup must resolve the enrolled generation");
            let generation = resolved.generation.expect("managed generation");
            assert_ne!(
                generation, old_generation,
                "restart {restart}: the old generation must never outrank the new enrollment"
            );
            assert_eq!(
                identity_serial(
                    resolved.paths.client_certificate.to_str().unwrap(),
                    "restart client"
                ),
                fresh_client_serial,
                "restart {restart}: startup must serve the newly issued client certificate"
            );
            assert_eq!(
                identity_serial(
                    resolved
                        .paths
                        .server_certificate
                        .as_deref()
                        .unwrap()
                        .to_str()
                        .unwrap(),
                    "restart server"
                ),
                fresh_server_serial,
                "restart {restart}: startup must serve the newly issued node-server certificate"
            );
        }
    }

    #[tokio::test]
    async fn cache_only_delete_without_a_marker_does_not_finalize_an_old_generation() {
        let ca = enrollment_test_ca("test-ca");
        let dir = tempfile::tempdir().unwrap();
        let config = rotation_config(&dir, &ca);
        let mut cache = NodeCache::new("node-1");
        let (issued, _, _) = enrollment_response_with_server_identity(&ca);
        assert!(persist_enrollment_material(&config, &mut cache, &issued).await);

        // Only the cache is deleted. No enrollment marker exists, so startup
        // must not adopt the pre-existing generation: the node re-enrolls.
        std::fs::remove_file(&config.cache_path).unwrap();
        let mut restarted = NodeCache::new("node-1");
        assert!(!finalize_enrollment_from_marker(&config, &mut restarted).await);
        recover_identity_layout(&config, &mut restarted).await;
        assert!(
            !restarted.enrollment_complete,
            "a markerless cache-only delete must still re-enroll"
        );
        assert_eq!(
            restarted.certificate_path.as_deref(),
            Some(cache.certificate_path.as_deref().unwrap()),
            "recovery may persist the usable paths, but must not mark enrollment complete"
        );
    }

    #[tokio::test]
    async fn crash_after_the_response_before_the_marker_leaves_a_normal_enrollment() {
        let dir = tempfile::tempdir().unwrap();
        let config = enrollment_test_config(&dir);
        // Nothing was written: the bootstrap response arrived but the process
        // died before recording the durable intent. There is nothing to
        // finalize, and startup must take the ordinary enrollment path.
        let mut cache = NodeCache::new("unknown");
        assert!(!finalize_enrollment_from_marker(&config, &mut cache).await);
        recover_identity_layout(&config, &mut cache).await;
        assert!(!cache.enrollment_complete);
        assert!(cache.certificate_path.is_none());
    }

    #[tokio::test]
    async fn enrollment_marker_without_a_matching_generation_does_not_finalize() {
        let ca = enrollment_test_ca("test-ca");
        let dir = tempfile::tempdir().unwrap();
        let config = enrollment_test_config(&dir);
        let (issued, _, _) = enrollment_response_with_server_identity(&ca);
        let now = now_unix_ms();
        let intent = identity::EnrollmentIntent::new(issued.node_id.clone(), None, now);
        identity::begin_enrollment(&config.runtime_dir, &intent)
            .await
            .unwrap();

        let metadata = identity::EnrollmentMetadata {
            schema: identity::EnrollmentMetadata::SCHEMA,
            enrollment_id: "a-different-enrollment".to_string(),
            node_id: issued.node_id.clone(),
            client_serial: None,
            server_serial: None,
            issued_unix_ms: now,
        };
        let material = GenerationMaterial {
            client_certificate: &issued.certificate_pem,
            client_private_key: &issued.private_key_pem,
            ca_certificate: &issued.ca_pem,
            server_certificate: Some(&issued.server_certificate_pem),
            server_private_key: Some(&issued.server_private_key_pem),
            enrollment: Some(&metadata),
            node_credential: None,
            migration_ca_certificate: None,
            migration_client_certificate: None,
            migration_client_private_key: None,
            migration_server_certificate: None,
            migration_server_private_key: None,
        };
        identity::publish_generation(&config.runtime_dir, material, None, StageHooks::default())
            .await
            .unwrap();

        let mut cache = NodeCache::new("unknown");
        assert!(
            !finalize_enrollment_from_marker(&config, &mut cache).await,
            "a generation from another enrollment must not satisfy this marker"
        );
        assert!(!cache.enrollment_complete);
        assert!(identity::enrollment_intent(&config.runtime_dir)
            .await
            .is_some());
    }

    #[tokio::test]
    async fn crash_after_marker_before_generation_commit_does_not_finalize() {
        let ca = enrollment_test_ca("test-ca");
        let dir = tempfile::tempdir().unwrap();
        let config = enrollment_test_config(&dir);
        let (issued, _, _) = enrollment_response_with_server_identity(&ca);
        let now = now_unix_ms();
        let intent = identity::EnrollmentIntent::new(issued.node_id.clone(), None, now);
        identity::begin_enrollment(&config.runtime_dir, &intent)
            .await
            .unwrap();
        let metadata = enrollment_test_metadata(&intent, &issued.node_id);
        let material = enrollment_test_material(&issued, Some(&metadata));
        // Fail before the staging directory becomes a generation: the marker
        // survives, but there is no complete renamed generation to adopt.
        let error = identity::publish_generation(
            &config.runtime_dir,
            material,
            None,
            StageHooks {
                fail_write_at: Some(5),
                ..StageHooks::default()
            },
        )
        .await
        .expect_err("the injected publish failure must abort the commit");
        assert!(error.to_string().contains("injected"), "{error}");
        assert!(
            !identity::identity_dir(&config.runtime_dir)
                .join("current")
                .exists(),
            "an aborted publish must not leave a pointer"
        );
        // Leave a staging directory behind too: it is never a candidate.
        let staging = identity::identity_dir(&config.runtime_dir).join(".staging-interrupted");
        std::fs::create_dir(&staging).unwrap();
        std::fs::write(staging.join("client.crt"), &issued.certificate_pem).unwrap();
        assert!(
            managed_generation_names(&config).is_empty(),
            "a staging-only failure must leave no complete generation"
        );
        let mut cache = NodeCache::new("unknown");
        assert!(!finalize_enrollment_from_marker(&config, &mut cache).await);
        assert!(!cache.enrollment_complete);
        assert!(
            identity::resolve_identity(
                &config.runtime_dir,
                "node-1",
                None,
                Some(test_server_validation(grpc_test_config_ref())),
                false,
            )
            .await
            .is_none(),
            "no generation was committed, so none may be selectable"
        );
        assert!(identity::enrollment_intent(&config.runtime_dir)
            .await
            .is_some());
    }

    #[tokio::test]
    async fn crash_after_generation_rename_before_pointer_is_finalized_and_repoints_current() {
        let ca = enrollment_test_ca("test-ca");
        let dir = tempfile::tempdir().unwrap();
        let config = rotation_config(&dir, &ca);
        let (issued, _, _) = enrollment_response_with_server_identity(&ca);
        let now = now_unix_ms();
        let intent = identity::EnrollmentIntent::new(issued.node_id.clone(), None, now);
        identity::begin_enrollment(&config.runtime_dir, &intent)
            .await
            .unwrap();
        let metadata = enrollment_test_metadata(&intent, &issued.node_id);

        // A crash after the staging rename but before the pointer replace: the
        // generation is complete and durable, but `identity/current` does not
        // name it. The control plane has already consumed the token.
        let error = identity::publish_generation(
            &config.runtime_dir,
            enrollment_test_material(&issued, Some(&metadata)),
            server_validation(config.agent.grpc.as_ref()),
            StageHooks {
                fail_after_generation_rename_keeping_generation: true,
                ..StageHooks::default()
            },
        )
        .await
        .expect_err("the simulated crash must abort the publish");
        assert!(error.to_string().contains("injected"), "{error}");

        let identity_dir = identity::identity_dir(&config.runtime_dir);
        assert!(
            !identity_dir.join("current").exists(),
            "the simulated crash is before the pointer replace"
        );
        let generations = managed_generation_names(&config);
        assert_eq!(generations.len(), 1, "{generations:?}");
        let adopted = generations[0].clone();
        let issued_client_serial = chv_agent_core::tls::certificate_serial_from_pem(
            &issued.certificate_pem,
            "issued client",
        )
        .unwrap();
        let issued_server_serial = chv_agent_core::tls::certificate_serial_from_pem(
            &issued.server_certificate_pem,
            "issued server",
        )
        .unwrap();

        // Restart 1: the marker plus the matching complete generation must
        // finalize, repoint `current`, save the cache, then clear the marker.
        let mut restarted = NodeCache::new("unknown");
        assert!(finalize_enrollment_from_marker(&config, &mut restarted).await);
        assert!(restarted.enrollment_complete);
        assert_eq!(restarted.node_id, issued.node_id);
        assert_eq!(
            std::fs::read_to_string(identity_dir.join("current"))
                .unwrap()
                .trim(),
            adopted,
            "finalization must repoint identity/current at the adopted generation"
        );
        assert!(
            identity::enrollment_intent(&config.runtime_dir)
                .await
                .is_none(),
            "the marker may be cleared only after the repoint and cache save"
        );
        assert_eq!(
            restarted.certificate_path.as_deref(),
            Some(
                identity_dir
                    .join(&adopted)
                    .join("client.crt")
                    .to_string_lossy()
                    .as_ref()
            )
        );

        let resolved = identity::resolve_identity(
            &config.runtime_dir,
            "node-1",
            cached_identity_paths(&restarted).as_ref(),
            Some(test_server_validation(config.agent.grpc.as_ref().unwrap())),
            true,
        )
        .await
        .expect("the adopted generation must be the serving identity");
        assert_eq!(resolved.generation.as_deref(), Some(adopted.as_str()));
        assert_eq!(
            identity_serial(
                resolved.paths.client_certificate.to_str().unwrap(),
                "restart client"
            ),
            issued_client_serial
        );
        assert_eq!(
            identity_serial(
                resolved
                    .paths
                    .server_certificate
                    .as_deref()
                    .unwrap()
                    .to_str()
                    .unwrap(),
                "restart server"
            ),
            issued_server_serial
        );

        // Restart 2: the cache and pointer already agree; a new finalize is a
        // no-op and the same generation stays current.
        let mut second = load_or_initialize_cache(&config).await.unwrap();
        assert!(!finalize_enrollment_from_marker(&config, &mut second).await);
        recover_identity_layout(&config, &mut second).await;
        assert!(second.enrollment_complete);
        let resolved = identity::resolve_identity(
            &config.runtime_dir,
            "node-1",
            cached_identity_paths(&second).as_ref(),
            Some(test_server_validation(config.agent.grpc.as_ref().unwrap())),
            true,
        )
        .await
        .expect("the adopted generation must survive the second restart");
        assert_eq!(resolved.generation.as_deref(), Some(adopted.as_str()));
        assert_eq!(
            identity_serial(
                resolved.paths.client_certificate.to_str().unwrap(),
                "second restart client"
            ),
            issued_client_serial
        );
        assert_eq!(
            identity_serial(
                resolved
                    .paths
                    .server_certificate
                    .as_deref()
                    .unwrap()
                    .to_str()
                    .unwrap(),
                "second restart server"
            ),
            issued_server_serial
        );
    }

    #[tokio::test]
    async fn enrollment_finalize_refuses_a_pointerless_generation_with_a_different_node_id() {
        let ca = enrollment_test_ca("test-ca");
        let dir = tempfile::tempdir().unwrap();
        let config = enrollment_test_config(&dir);
        let (issued, _, _) = enrollment_response_with_server_identity(&ca);
        let now = now_unix_ms();
        let intent = identity::EnrollmentIntent::new(issued.node_id.clone(), None, now);
        identity::begin_enrollment(&config.runtime_dir, &intent)
            .await
            .unwrap();
        let metadata = enrollment_test_metadata(&intent, "a-different-node");
        let error = identity::publish_generation(
            &config.runtime_dir,
            enrollment_test_material(&issued, Some(&metadata)),
            None,
            StageHooks {
                fail_after_generation_rename_keeping_generation: true,
                ..StageHooks::default()
            },
        )
        .await
        .expect_err("the simulated crash must abort the publish");
        assert!(error.to_string().contains("injected"), "{error}");

        let mut cache = NodeCache::new("unknown");
        recover_startup_identity(&config, &mut cache).await;
        assert_startup_adopted_no_identity(&config, &cache).await;
        assert!(
            !identity::identity_dir(&config.runtime_dir)
                .join("current")
                .exists(),
            "the refused generation must stay pointerless"
        );
        assert!(identity::enrollment_intent(&config.runtime_dir)
            .await
            .is_some());
    }

    #[tokio::test]
    async fn enrollment_finalize_refuses_a_pointerless_generation_without_enrollment_metadata() {
        let ca = enrollment_test_ca("test-ca");
        let dir = tempfile::tempdir().unwrap();
        let config = enrollment_test_config(&dir);
        let (issued, _, _) = enrollment_response_with_server_identity(&ca);
        let now = now_unix_ms();
        let intent = identity::EnrollmentIntent::new(issued.node_id.clone(), None, now);
        identity::begin_enrollment(&config.runtime_dir, &intent)
            .await
            .unwrap();
        let error = identity::publish_generation(
            &config.runtime_dir,
            enrollment_test_material(&issued, None),
            None,
            StageHooks {
                fail_after_generation_rename_keeping_generation: true,
                ..StageHooks::default()
            },
        )
        .await
        .expect_err("the simulated crash must abort the publish");
        assert!(error.to_string().contains("injected"), "{error}");

        let mut cache = NodeCache::new("unknown");
        recover_startup_identity(&config, &mut cache).await;
        assert_startup_adopted_no_identity(&config, &cache).await;
        assert!(
            !identity::identity_dir(&config.runtime_dir)
                .join("current")
                .exists(),
            "the refused generation must stay pointerless"
        );
        assert!(identity::enrollment_intent(&config.runtime_dir)
            .await
            .is_some());
    }

    /// The complete startup sequence must leave the refused generation
    /// supplying nothing: no enrollment client paths and no listener identity.
    async fn assert_startup_adopted_no_identity(config: &AgentConfig, cache: &NodeCache) {
        assert!(!cache.enrollment_complete);
        assert!(
            cache.certificate_path.is_none(),
            "a refused generation must not supply the enrollment client certificate"
        );
        assert!(
            cache.private_key_path.is_none(),
            "a refused generation must not supply the enrollment client key"
        );
        assert!(
            cache.ca_path.is_none(),
            "a refused generation must not supply the enrollment CA"
        );
        assert!(
            cache.server_certificate_path.is_none(),
            "a refused generation must not supply the listener certificate"
        );
        assert!(
            cache.server_private_key_path.is_none(),
            "a refused generation must not supply the listener key"
        );
        let resolved = identity::resolve_identity(
            &config.runtime_dir,
            &expected_identity_node_id(config, cache),
            cached_identity_paths(cache).as_ref(),
            server_validation(config.agent.grpc.as_ref()),
            config.agent.grpc.is_some(),
        )
        .await;
        assert!(
            resolved.is_none(),
            "a refused generation must not supply the listener identity"
        );
    }

    /// A pointer-committed generation whose certificate names a different node
    /// must never be adopted by ordinary recovery, even though every pointer
    /// and key pair is internally consistent.
    #[tokio::test]
    async fn recovery_refuses_a_current_generation_for_a_different_node_id() {
        let ca = enrollment_test_ca("test-ca");
        let dir = tempfile::tempdir().unwrap();
        let config = enrollment_test_config(&dir);
        let (issued, _, _) = enrollment_response_with_server_identity(&ca);
        identity::publish_generation(
            &config.runtime_dir,
            enrollment_test_material(&issued, None),
            None,
            StageHooks::default(),
        )
        .await
        .expect("publish a valid generation for node-1");
        assert!(identity::identity_dir(&config.runtime_dir)
            .join("current")
            .exists());

        let mut cache = NodeCache::new("a-different-node");
        recover_identity_layout(&config, &mut cache).await;
        assert_startup_adopted_no_identity(&config, &cache).await;
    }

    fn grpc_test_config_ref() -> &'static AgentGrpcConfig {
        // `resolve_identity` only needs a validation bundle when the caller
        // requires the server pair; this call does not.
        static CONFIG: std::sync::OnceLock<AgentGrpcConfig> = std::sync::OnceLock::new();
        CONFIG.get_or_init(grpc_test_config)
    }

    #[tokio::test]
    async fn cache_saved_before_marker_clear_finalizes_idempotently() {
        let ca = enrollment_test_ca("test-ca");
        let dir = tempfile::tempdir().unwrap();
        let config = enrollment_test_config(&dir);
        let (issued, _, _) = enrollment_response_with_server_identity(&ca);
        let now = now_unix_ms();
        let intent = identity::EnrollmentIntent::new(issued.node_id.clone(), None, now);
        identity::begin_enrollment(&config.runtime_dir, &intent)
            .await
            .unwrap();
        let metadata = identity::EnrollmentMetadata {
            schema: identity::EnrollmentMetadata::SCHEMA,
            enrollment_id: intent.enrollment_id.clone(),
            node_id: issued.node_id.clone(),
            client_serial: None,
            server_serial: None,
            issued_unix_ms: now,
        };
        let material = GenerationMaterial {
            client_certificate: &issued.certificate_pem,
            client_private_key: &issued.private_key_pem,
            ca_certificate: &issued.ca_pem,
            server_certificate: Some(&issued.server_certificate_pem),
            server_private_key: Some(&issued.server_private_key_pem),
            enrollment: Some(&metadata),
            node_credential: None,
            migration_ca_certificate: None,
            migration_client_certificate: None,
            migration_client_private_key: None,
            migration_server_certificate: None,
            migration_server_private_key: None,
        };
        let published = identity::publish_generation(
            &config.runtime_dir,
            material,
            None,
            StageHooks::default(),
        )
        .await
        .unwrap();

        // Crash after the cache save but before the marker clear: the cache
        // already records the generation and the marker is still present.
        let mut cache = NodeCache::new("unknown");
        record_generation_paths(&mut cache, &published.paths);
        cache.set_node_id(issued.node_id.clone());
        cache.enrollment_complete = true;
        cache.save(&config.cache_path).await.unwrap();

        assert!(finalize_enrollment_from_marker(&config, &mut cache).await);
        assert!(cache.enrollment_complete);
        assert!(identity::enrollment_intent(&config.runtime_dir)
            .await
            .is_none());
        assert!(
            !finalize_enrollment_from_marker(&config, &mut cache).await,
            "a cleared marker is not a finalize trigger"
        );
    }

    #[tokio::test]
    async fn recover_identity_layout_persists_a_generation_none_fallback() {
        let ca = enrollment_test_ca("node-ca");
        let dir = tempfile::tempdir().unwrap();
        let config = rotation_config(&dir, &ca);
        let mut cache = NodeCache::new("node-1");
        let legacy_paths = seed_legacy_identity(&config, &mut cache, &ca);
        let mut cache = NodeCache::new("node-1");

        recover_identity_layout(&config, &mut cache).await;

        assert_eq!(
            cache.certificate_path.as_deref(),
            Some(legacy_paths[0].to_string_lossy().as_ref()),
            "the resolved legacy fallback must be persisted, not dropped"
        );
        assert!(
            !cache.enrollment_complete,
            "stale files never enroll the node"
        );
        let reloaded = NodeCache::load(&config.cache_path).await.unwrap();
        assert_eq!(
            reloaded.certificate_path.as_deref(),
            Some(legacy_paths[0].to_string_lossy().as_ref())
        );
        assert!(!reloaded.enrollment_complete);
    }

    fn grpc_with_client_ca(ca: &EnrollmentTestCa, dir: &Path) -> AgentGrpcConfig {
        let client_ca = dir.join("control-plane-client-ca.crt");
        std::fs::write(&client_ca, &ca.cert_pem).unwrap();
        AgentGrpcConfig {
            client_ca_path: client_ca,
            ..grpc_test_config()
        }
    }

    fn rotation_config(dir: &tempfile::TempDir, ca: &EnrollmentTestCa) -> AgentConfig {
        // The rotation validates the node-server pair with the same
        // `TcpListenerConfig` builder the listener uses; installing the
        // process provider here keeps these tests valid in isolation
        // (nextest runs each test in its own process).
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut config = enrollment_test_config(dir);
        config.agent.grpc = Some(grpc_with_client_ca(ca, dir.path()));
        config
    }

    fn issued_rotation(ca: &EnrollmentTestCa) -> RotatedCertificate {
        let (client_cert, client_key, _) = issue_enrollment_test_leaf(ca, "node-1", false);
        let (server_cert, server_key, _) = issue_enrollment_test_leaf(ca, "node-1", true);
        RotatedCertificate {
            certificate_pem: client_cert,
            private_key_pem: client_key,
            ca_pem: ca.cert_pem.clone(),
            server_certificate_pem: server_cert,
            server_private_key_pem: server_key,
            node_credential: None,
            migration_tls: None,
        }
    }

    fn seed_legacy_identity(
        config: &AgentConfig,
        cache: &mut NodeCache,
        ca: &EnrollmentTestCa,
    ) -> [PathBuf; 5] {
        let (client_cert, client_key, _) = issue_enrollment_test_leaf(ca, "node-1", false);
        let (server_cert, server_key, _) = issue_enrollment_test_leaf(ca, "node-1", true);
        let paths = [
            config.runtime_dir.join("agent.crt"),
            config.runtime_dir.join("agent.key"),
            config.runtime_dir.join("ca.crt"),
            config.runtime_dir.join("agent-server.crt"),
            config.runtime_dir.join("agent-server.key"),
        ];
        std::fs::create_dir_all(&config.runtime_dir).unwrap();
        for (path, contents) in paths.iter().zip([
            client_cert.as_slice(),
            client_key.as_slice(),
            ca.cert_pem.as_slice(),
            server_cert.as_slice(),
            server_key.as_slice(),
        ]) {
            std::fs::write(path, contents).unwrap();
        }
        cache.certificate_path = Some(paths[0].to_string_lossy().to_string());
        cache.private_key_path = Some(paths[1].to_string_lossy().to_string());
        cache.ca_path = Some(paths[2].to_string_lossy().to_string());
        cache.server_certificate_path = Some(paths[3].to_string_lossy().to_string());
        cache.server_private_key_path = Some(paths[4].to_string_lossy().to_string());
        paths
    }

    fn generation_material<'a>(rotated: &'a RotatedCertificate) -> GenerationMaterial<'a> {
        GenerationMaterial {
            client_certificate: &rotated.certificate_pem,
            client_private_key: &rotated.private_key_pem,
            ca_certificate: &rotated.ca_pem,
            server_certificate: Some(&rotated.server_certificate_pem),
            server_private_key: Some(&rotated.server_private_key_pem),
            enrollment: None,
            node_credential: rotated.node_credential.as_ref(),
            migration_ca_certificate: None,
            migration_client_certificate: None,
            migration_client_private_key: None,
            migration_server_certificate: None,
            migration_server_private_key: None,
        }
    }

    fn read_files(paths: &[PathBuf]) -> Vec<Vec<u8>> {
        paths
            .iter()
            .map(|path| std::fs::read(path).unwrap())
            .collect()
    }

    fn test_server_validation(grpc: &AgentGrpcConfig) -> ServerValidation<'_> {
        ServerValidation {
            client_ca_path: &grpc.client_ca_path,
            allowed_client_identity: &grpc.allowed_client_identity,
        }
    }

    #[tokio::test]
    async fn rotation_publishes_a_complete_generation_and_never_overwrites_live_files() {
        let ca = enrollment_test_ca("node-ca");
        let dir = tempfile::tempdir().unwrap();
        let config = rotation_config(&dir, &ca);
        let mut seeded = NodeCache::new("node-1");
        let live_paths = seed_legacy_identity(&config, &mut seeded, &ca);
        let live_bytes = read_files(&live_paths);
        let cache = Arc::new(tokio::sync::Mutex::new(seeded));
        let rotated = issued_rotation(&ca);

        let outcome = apply_rotation(&config, &cache, &rotated, StageHooks::default())
            .await
            .expect("a complete validated rotation must commit");

        assert!(
            outcome.generation.starts_with('g'),
            "generation {} must be managed",
            outcome.generation
        );
        assert_eq!(
            read_files(&live_paths),
            live_bytes,
            "the previous live files must never be overwritten"
        );
        let current =
            std::fs::read_to_string(identity::identity_dir(&config.runtime_dir).join("current"))
                .unwrap();
        assert_eq!(current.trim(), outcome.generation);
        let (server_cert, server_key) = outcome.server_paths.expect("server pair published");
        assert_eq!(
            std::fs::read(server_cert).unwrap(),
            rotated.server_certificate_pem
        );
        assert_eq!(
            std::fs::read(server_key).unwrap(),
            rotated.server_private_key_pem
        );

        let cache = cache.lock().await;
        assert!(cache
            .certificate_path
            .as_deref()
            .unwrap()
            .contains("/identity/g"));
        assert_eq!(
            std::fs::read(cache.certificate_path.as_deref().unwrap()).unwrap(),
            rotated.certificate_pem
        );
        assert!(cache.last_certificate_rotation_unix_ms.is_some());
    }

    #[tokio::test]
    async fn rotation_without_server_pems_reuses_the_last_known_good_server_pair() {
        let ca = enrollment_test_ca("node-ca");
        let dir = tempfile::tempdir().unwrap();
        let config = rotation_config(&dir, &ca);
        let mut seeded = NodeCache::new("node-1");
        let live_paths = seed_legacy_identity(&config, &mut seeded, &ca);
        let live_server_certificate = std::fs::read(&live_paths[3]).unwrap();
        let live_server_private_key = std::fs::read(&live_paths[4]).unwrap();
        let cache = Arc::new(tokio::sync::Mutex::new(seeded));
        let mut rotated = issued_rotation(&ca);
        rotated.server_certificate_pem.clear();
        rotated.server_private_key_pem.clear();

        let outcome = apply_rotation(&config, &cache, &rotated, StageHooks::default())
            .await
            .expect("a client-only rotation must reuse the live server pair");

        let (server_cert, server_key) = outcome.server_paths.expect("server pair carried over");
        assert_eq!(std::fs::read(server_cert).unwrap(), live_server_certificate);
        assert_eq!(std::fs::read(server_key).unwrap(), live_server_private_key);
        assert_eq!(
            std::fs::read(&live_paths[3]).unwrap(),
            live_server_certificate,
            "the old listener files stay untouched"
        );
    }

    #[tokio::test]
    async fn rotation_write_failure_at_every_file_leaves_files_cache_and_restart_identity_untouched(
    ) {
        for fail_at in 0..5 {
            let ca = enrollment_test_ca("node-ca");
            let dir = tempfile::tempdir().unwrap();
            let config = rotation_config(&dir, &ca);
            let mut seeded = NodeCache::new("node-1");
            let live_paths = seed_legacy_identity(&config, &mut seeded, &ca);
            seeded.save(&config.cache_path).await.unwrap();
            let live_bytes = read_files(&live_paths);
            let cache_bytes = std::fs::read(&config.cache_path).unwrap();
            let cache = Arc::new(tokio::sync::Mutex::new(seeded));
            let rotated = issued_rotation(&ca);

            let error = apply_rotation(
                &config,
                &cache,
                &rotated,
                StageHooks {
                    fail_write_at: Some(fail_at),
                    ..StageHooks::default()
                },
            )
            .await
            .expect_err("an injected staged write failure must abort the rotation");
            assert!(
                error.contains("injected staged identity write failure"),
                "failure {fail_at} must preserve the injected IO reason: {error}"
            );

            assert_eq!(
                read_files(&live_paths),
                live_bytes,
                "failure {fail_at}: every pre-existing file must be byte-identical"
            );
            assert_eq!(
                std::fs::read(&config.cache_path).unwrap(),
                cache_bytes,
                "failure {fail_at}: the cache must be unchanged"
            );

            let cache_guard = cache.lock().await;
            let resolved = identity::resolve_identity(
                &config.runtime_dir,
                "node-1",
                cached_identity_paths(&cache_guard).as_ref(),
                Some(test_server_validation(config.agent.grpc.as_ref().unwrap())),
                true,
            )
            .await
            .expect("a simulated restart must still load a valid identity");
            assert!(
                resolved.generation.is_none(),
                "failure {fail_at}: no generation was committed, so the legacy pair must win"
            );
            assert_eq!(read_files(&live_paths), live_bytes);
        }
    }

    #[tokio::test]
    async fn crash_after_pointer_commit_before_cache_save_recovers_the_new_generation() {
        let ca = enrollment_test_ca("node-ca");
        let dir = tempfile::tempdir().unwrap();
        let config = rotation_config(&dir, &ca);
        let mut seeded = NodeCache::new("node-1");
        seed_legacy_identity(&config, &mut seeded, &ca);
        let rotated = issued_rotation(&ca);
        let grpc = config.agent.grpc.as_ref().unwrap();

        // Simulate the commit and a crash immediately after it: the pointer is
        // new, the cache still points at the old flat files.
        let published = identity::publish_generation(
            &config.runtime_dir,
            generation_material(&rotated),
            Some(test_server_validation(grpc)),
            StageHooks::default(),
        )
        .await
        .expect("pointer commit");

        let resolved = identity::resolve_identity(
            &config.runtime_dir,
            "node-1",
            cached_identity_paths(&seeded).as_ref(),
            Some(test_server_validation(grpc)),
            true,
        )
        .await
        .expect("startup must recover a valid identity");
        assert_eq!(
            resolved.generation.as_deref(),
            Some(published.generation.as_str()),
            "the pointer-committed generation must win over the stale cache"
        );
    }

    #[tokio::test]
    async fn publish_failure_before_commit_keeps_the_old_identity_and_the_next_rotation_succeeds() {
        let ca = enrollment_test_ca("node-ca");
        let dir = tempfile::tempdir().unwrap();
        let config = rotation_config(&dir, &ca);
        let grpc = config.agent.grpc.as_ref().unwrap();
        let mut seeded = NodeCache::new("node-1");
        let live_paths = seed_legacy_identity(&config, &mut seeded, &ca);
        seeded.enrollment_complete = true;
        seeded.save(&config.cache_path).await.unwrap();
        let live_bytes = read_files(&live_paths);
        let cache = Arc::new(tokio::sync::Mutex::new(seeded));

        let error = apply_rotation(
            &config,
            &cache,
            &issued_rotation(&ca),
            StageHooks {
                fail_previous_pointer: true,
                ..StageHooks::default()
            },
        )
        .await
        .expect_err("the injected pre-commit failure must abort");
        assert!(error.contains("injected"), "{error}");
        assert_eq!(read_files(&live_paths), live_bytes);
        let cache_guard = cache.lock().await;
        assert_eq!(
            cache_guard.certificate_path.as_deref(),
            Some(live_paths[0].to_string_lossy().as_ref())
        );
        let resolved = identity::resolve_identity(
            &config.runtime_dir,
            "node-1",
            cached_identity_paths(&cache_guard).as_ref(),
            Some(test_server_validation(grpc)),
            true,
        )
        .await
        .expect("the old identity still serves after an aborted publish");
        assert!(resolved.generation.is_none());
        drop(cache_guard);

        let outcome = apply_rotation(
            &config,
            &cache,
            &issued_rotation(&ca),
            StageHooks::default(),
        )
        .await
        .expect("the next rotation must not be wedged by the aborted publish");
        assert_eq!(
            std::fs::read_to_string(identity::identity_dir(&config.runtime_dir).join("current"))
                .unwrap()
                .trim(),
            outcome.generation
        );
        assert!(
            !identity::identity_dir(&config.runtime_dir)
                .join("previous")
                .exists(),
            "the first successful rotation has no previous generation to record"
        );
    }

    #[tokio::test]
    async fn damaged_current_generation_falls_back_to_the_previous_one() {
        let ca = enrollment_test_ca("node-ca");
        let dir = tempfile::tempdir().unwrap();
        let config = rotation_config(&dir, &ca);
        let grpc = config.agent.grpc.as_ref().unwrap();
        let first = issued_rotation(&ca);
        let second = issued_rotation(&ca);

        let first_published = identity::publish_generation(
            &config.runtime_dir,
            generation_material(&first),
            Some(test_server_validation(grpc)),
            StageHooks::default(),
        )
        .await
        .unwrap();
        let second_published = identity::publish_generation(
            &config.runtime_dir,
            generation_material(&second),
            Some(test_server_validation(grpc)),
            StageHooks::default(),
        )
        .await
        .unwrap();

        // A partially deleted current generation must not brick startup.
        std::fs::remove_file(
            identity::identity_dir(&config.runtime_dir)
                .join(&second_published.generation)
                .join("server.key"),
        )
        .unwrap();
        let resolved = identity::resolve_identity(
            &config.runtime_dir,
            "node-1",
            None,
            Some(test_server_validation(grpc)),
            true,
        )
        .await
        .expect("the previous complete generation must be used");
        assert_eq!(
            resolved.generation.as_deref(),
            Some(first_published.generation.as_str())
        );

        // A corrupted current pointer is not a licence to scan the directory:
        // recovery falls back to the recorded `previous` generation only.
        std::fs::write(
            identity::identity_dir(&config.runtime_dir).join("current"),
            "../escape",
        )
        .unwrap();
        let resolved = identity::resolve_identity(
            &config.runtime_dir,
            "node-1",
            None,
            Some(test_server_validation(grpc)),
            true,
        )
        .await
        .expect("a corrupted current pointer must fall back to the recorded previous generation");
        assert_eq!(
            resolved.generation.as_deref(),
            Some(first_published.generation.as_str())
        );
    }

    #[tokio::test]
    async fn damaged_first_generation_falls_back_to_the_enrollment_layout() {
        let ca = enrollment_test_ca("node-ca");
        let dir = tempfile::tempdir().unwrap();
        let config = rotation_config(&dir, &ca);
        let grpc = config.agent.grpc.as_ref().unwrap();
        let mut seeded = NodeCache::new("node-1");
        let live_paths = seed_legacy_identity(&config, &mut seeded, &ca);
        let live_bytes = read_files(&live_paths);

        let published = identity::publish_generation(
            &config.runtime_dir,
            generation_material(&issued_rotation(&ca)),
            Some(test_server_validation(grpc)),
            StageHooks::default(),
        )
        .await
        .unwrap();
        std::fs::remove_file(
            identity::identity_dir(&config.runtime_dir)
                .join(&published.generation)
                .join("client.key"),
        )
        .unwrap();

        let resolved = identity::resolve_identity(
            &config.runtime_dir,
            "node-1",
            None,
            Some(test_server_validation(grpc)),
            true,
        )
        .await
        .expect("the enrollment layout is the last-known-good identity");
        assert!(resolved.generation.is_none());
        assert_eq!(resolved.paths.client_certificate, live_paths[0]);
        assert_eq!(read_files(&live_paths), live_bytes);
    }

    #[tokio::test]
    async fn cache_save_failure_after_pointer_commit_keeps_the_new_generation() {
        let ca = enrollment_test_ca("node-ca");
        let dir = tempfile::tempdir().unwrap();
        let config = rotation_config(&dir, &ca);
        let mut seeded = NodeCache::new("node-1");
        let live_paths = seed_legacy_identity(&config, &mut seeded, &ca);
        seeded.enrollment_complete = true;
        seeded.save(&config.cache_path).await.unwrap();
        let live_bytes = read_files(&live_paths);
        let previous_cache_bytes = std::fs::read(&config.cache_path).unwrap();
        // A directory where the cache file belongs makes the atomic cache save
        // fail after the generation has been published and committed. The
        // previous cache file is restored below, exactly as a failed atomic
        // save leaves the last durable record in place.
        std::fs::remove_file(&config.cache_path).unwrap();
        std::fs::create_dir(&config.cache_path).unwrap();
        let cache = Arc::new(tokio::sync::Mutex::new(seeded));
        let rotated = issued_rotation(&ca);

        let outcome = apply_rotation(&config, &cache, &rotated, StageHooks::default())
            .await
            .expect("the committed rotation must stay authoritative even when the cache fails");
        assert_eq!(
            std::fs::read_to_string(identity::identity_dir(&config.runtime_dir).join("current"))
                .unwrap()
                .trim(),
            outcome.generation,
            "the committed pointer must not be rolled back"
        );
        assert_eq!(
            read_files(&live_paths),
            live_bytes,
            "pre-generation files are still never overwritten"
        );
        let expected_client_certificate = identity::identity_dir(&config.runtime_dir)
            .join(&outcome.generation)
            .join("client.crt")
            .to_string_lossy()
            .to_string();
        {
            let cache = cache.lock().await;
            assert_eq!(
                cache.certificate_path.as_deref(),
                Some(expected_client_certificate.as_str()),
                "the running process keeps the new generation"
            );
        }

        // Repair the cache path, restore the last durable cache record, and
        // simulate a restart. The pointer is the source of truth; recovery
        // rewrites the cache and agrees with the generation this process is
        // already serving.
        std::fs::remove_dir(&config.cache_path).unwrap();
        std::fs::write(&config.cache_path, previous_cache_bytes).unwrap();
        let mut restarted = load_or_initialize_cache(&config).await.unwrap();
        recover_identity_layout(&config, &mut restarted).await;
        assert!(restarted.enrollment_complete);
        assert!(
            restarted
                .certificate_path
                .as_deref()
                .unwrap()
                .contains(&outcome.generation),
            "startup must repair the cache to the committed generation"
        );
        let resolved = identity::resolve_identity(
            &config.runtime_dir,
            "node-1",
            cached_identity_paths(&restarted).as_ref(),
            Some(test_server_validation(config.agent.grpc.as_ref().unwrap())),
            true,
        )
        .await
        .expect("startup must resolve the committed generation");
        assert_eq!(
            resolved.generation.as_deref(),
            Some(outcome.generation.as_str())
        );
    }

    #[tokio::test]
    async fn prune_keeps_current_and_previous_and_removes_staging_and_discard() {
        let ca = enrollment_test_ca("node-ca");
        let dir = tempfile::tempdir().unwrap();
        let config = rotation_config(&dir, &ca);
        let grpc = config.agent.grpc.as_ref().unwrap();
        let identity_dir = identity::identity_dir(&config.runtime_dir);

        let first = identity::publish_generation(
            &config.runtime_dir,
            generation_material(&issued_rotation(&ca)),
            Some(test_server_validation(grpc)),
            StageHooks::default(),
        )
        .await
        .unwrap();
        let second = identity::publish_generation(
            &config.runtime_dir,
            generation_material(&issued_rotation(&ca)),
            Some(test_server_validation(grpc)),
            StageHooks::default(),
        )
        .await
        .unwrap();
        let third = identity::publish_generation(
            &config.runtime_dir,
            generation_material(&issued_rotation(&ca)),
            Some(test_server_validation(grpc)),
            StageHooks::default(),
        )
        .await
        .unwrap();

        std::fs::create_dir(identity_dir.join(".staging-leftover")).unwrap();
        std::fs::create_dir(identity_dir.join(".discard-leftover")).unwrap();

        // Even though the caller only names the new current generation, the
        // `previous` pointer must keep its target alive.
        identity::prune_generations(&config.runtime_dir, &[third.generation.as_str()])
            .await
            .unwrap();

        assert!(!identity_dir.join(&first.generation).exists());
        assert!(identity_dir.join(&second.generation).exists());
        assert!(identity_dir.join(&third.generation).exists());
        assert_eq!(
            std::fs::read_to_string(identity_dir.join("previous"))
                .unwrap()
                .trim(),
            second.generation,
            "previous is the last-known-good fallback and is never pruned"
        );
        assert!(!identity_dir.join(".staging-leftover").exists());
        assert!(!identity_dir.join(".discard-leftover").exists());
        // The discarded directory is gone, and no dot-named directory can be
        // selected as identity material.
        let resolved = identity::resolve_identity(
            &config.runtime_dir,
            "node-1",
            None,
            Some(test_server_validation(grpc)),
            true,
        )
        .await
        .expect("current generation remains usable");
        assert_eq!(
            resolved.generation.as_deref(),
            Some(third.generation.as_str())
        );
    }

    #[tokio::test]
    async fn identity_generation_prune_does_not_touch_pinned_migration_tls_snapshot() {
        let ca = enrollment_test_ca("node-ca");
        let dir = tempfile::tempdir().unwrap();
        let config = rotation_config(&dir, &ca);
        let grpc = config.agent.grpc.as_ref().unwrap();

        // A live/in-flight migration pins a materialized independent snapshot
        // under migration-tls, outside the identity generation tree.
        let pinned = config
            .runtime_dir
            .join("migration-tls")
            .join("vm-rot")
            .join("mig-rot")
            .join("source");
        std::fs::create_dir_all(&pinned).unwrap();
        for (name, bytes) in [
            ("ca-cert.pem", b"pinned-ca\n".as_slice()),
            ("client-cert.pem", b"pinned-cert\n".as_slice()),
            ("client-key.pem", b"pinned-key\n".as_slice()),
        ] {
            std::fs::write(pinned.join(name), bytes).unwrap();
        }

        let first = identity::publish_generation(
            &config.runtime_dir,
            generation_material(&issued_rotation(&ca)),
            Some(test_server_validation(grpc)),
            StageHooks::default(),
        )
        .await
        .unwrap();
        let second = identity::publish_generation(
            &config.runtime_dir,
            generation_material(&issued_rotation(&ca)),
            Some(test_server_validation(grpc)),
            StageHooks::default(),
        )
        .await
        .unwrap();
        let third = identity::publish_generation(
            &config.runtime_dir,
            generation_material(&issued_rotation(&ca)),
            Some(test_server_validation(grpc)),
            StageHooks::default(),
        )
        .await
        .unwrap();

        identity::prune_generations(&config.runtime_dir, &[third.generation.as_str()])
            .await
            .unwrap();

        let identity_dir = identity::identity_dir(&config.runtime_dir);
        assert!(!identity_dir.join(&first.generation).exists());
        assert!(identity_dir.join(&second.generation).exists());
        assert!(pinned.is_dir(), "prune must not remove pinned snapshot");
        assert_eq!(
            std::fs::read(pinned.join("client-cert.pem")).unwrap(),
            b"pinned-cert\n"
        );
        assert_eq!(
            std::fs::read(pinned.join("client-key.pem")).unwrap(),
            b"pinned-key\n"
        );
    }

    #[test]
    fn explicit_listener_identity_override_is_refused_before_binding() {
        let dir = tempfile::tempdir().unwrap();
        let mut grpc = grpc_test_config();
        grpc.cert_path = Some(dir.path().join("explicit.crt"));
        grpc.key_path = Some(dir.path().join("explicit.key"));

        let error = refuse_explicit_server_identity_override(Some(&grpc))
            .expect_err("an operator-supplied listener identity must be refused");
        let message = error.to_string();
        assert!(message.contains("[agent.grpc]"), "{message}");
        assert!(
            message.contains("managed node-server identity"),
            "{message}"
        );
        assert!(message.contains("rotation"), "{message}");
        assert!(message.contains("revocation"), "{message}");
        assert!(
            refuse_explicit_server_identity_override(Some(&grpc_test_config())).is_ok(),
            "the enrolled identity is the only supported listener source"
        );
        assert!(refuse_explicit_server_identity_override(None).is_ok());
    }

    #[tokio::test]
    async fn server_identity_resolution_uses_enrolled_identity() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        cache.lock().await.server_certificate_path = Some(
            dir.path()
                .join("agent-server.crt")
                .to_string_lossy()
                .to_string(),
        );
        cache.lock().await.server_private_key_path = Some(
            dir.path()
                .join("agent-server.key")
                .to_string_lossy()
                .to_string(),
        );

        let (cert, key) = resolve_server_identity_paths(&cache).await.unwrap();
        assert_eq!(cert, dir.path().join("agent-server.crt"));
        assert_eq!(key, dir.path().join("agent-server.key"));
    }

    #[tokio::test]
    async fn server_identity_resolution_rejects_client_only_cache() {
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        {
            let mut cache = cache.lock().await;
            cache.certificate_path = Some("/cached/agent.crt".to_string());
            cache.private_key_path = Some("/cached/agent.key".to_string());
            cache.ca_path = Some("/cached/ca.crt".to_string());
        }

        let err = resolve_server_identity_paths(&cache)
            .await
            .expect_err("a node-client credential must never serve the listener");
        assert!(
            err.contains("node-server identity"),
            "error must name the node-server identity: {err}"
        );
        assert!(
            err.contains("operator-supplied"),
            "error must explain the removed override: {err}"
        );
    }

    #[tokio::test]
    async fn control_plane_ca_precedence_is_configured_then_cached_then_legacy() {
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        let configured = PathBuf::from("/etc/chv/tls/control-plane-server-ca.crt");
        let cached = "/run/chv/agent/ca.crt";
        let legacy = PathBuf::from("/etc/chv/certs/ca.crt");
        let mut config = AgentConfig {
            control_plane_ca_cert_path: Some(configured.clone()),
            ca_cert_path: Some(legacy.clone()),
            ..AgentConfig::default()
        };
        cache.lock().await.ca_path = Some(cached.to_string());

        let (_, _, ca) = resolve_tls_paths(&cache, &config).await;
        assert_eq!(
            ca.as_deref(),
            Some(configured.as_path()),
            "the configured CP server CA must beat the enrolled node CA"
        );

        config.control_plane_ca_cert_path = None;
        let (_, _, ca) = resolve_tls_paths(&cache, &config).await;
        assert_eq!(
            ca.as_deref(),
            Some(Path::new(cached)),
            "the cached/enrolled CA is the single-host fallback"
        );

        cache.lock().await.ca_path = None;
        let (_, _, ca) = resolve_tls_paths(&cache, &config).await;
        assert_eq!(
            ca.as_deref(),
            Some(legacy.as_path()),
            "the legacy ca_cert_path is the last resort"
        );
    }

    #[tokio::test]
    async fn multi_host_refuses_the_node_ca_as_control_plane_server_ca() {
        let ca = enrollment_test_ca("shared-ca");
        let dir = tempfile::tempdir().unwrap();
        let control_plane_ca = dir.path().join("control-plane-ca.crt");
        let node_ca = dir.path().join("node-ca.crt");
        std::fs::write(&control_plane_ca, &ca.cert_pem).unwrap();
        std::fs::write(&node_ca, &ca.cert_pem).unwrap();

        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        cache.lock().await.ca_path = Some(node_ca.to_string_lossy().to_string());
        let mut config = AgentConfig {
            control_plane_ca_cert_path: Some(control_plane_ca),
            ..AgentConfig::default()
        };
        config.deployment.topology = DeploymentTopology::MultiHost;

        let err = ensure_control_plane_ca_is_not_node_ca(&config, &cache)
            .await
            .expect_err("the node CA must never be the control-plane server CA");
        assert!(err.contains("must not be the node CA"), "{err}");
        assert!(err.contains("ADR-029"), "{err}");
    }

    #[tokio::test]
    async fn multi_host_refuses_the_node_ca_in_any_bundle_position() {
        let control_plane_ca = enrollment_test_ca("control-plane-server-ca");
        let node_ca = enrollment_test_ca("node-ca");
        let dir = tempfile::tempdir().unwrap();
        let control_plane_path = dir.path().join("control-plane-ca.crt");
        let node_ca_path = dir.path().join("node-ca.crt");
        // The node CA is trusted by rustls even in second position; the check
        // must inspect the whole bundle, not just the first certificate.
        let bundle = [
            control_plane_ca.cert_pem.as_slice(),
            node_ca.cert_pem.as_slice(),
        ]
        .concat();
        std::fs::write(&control_plane_path, &bundle).unwrap();
        std::fs::write(&node_ca_path, &node_ca.cert_pem).unwrap();

        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        cache.lock().await.ca_path = Some(node_ca_path.to_string_lossy().to_string());
        let mut config = AgentConfig {
            control_plane_ca_cert_path: Some(control_plane_path.clone()),
            ..AgentConfig::default()
        };
        config.deployment.topology = DeploymentTopology::MultiHost;

        let err = ensure_control_plane_ca_is_not_node_ca(&config, &cache)
            .await
            .expect_err("a node CA after the first bundle entry must still be refused");
        assert!(err.contains("includes the enrolled node CA"), "{err}");
        assert!(
            err.contains(&control_plane_path.display().to_string()),
            "the error must name the offending bundle path: {err}"
        );
        assert!(err.contains("must not be the node CA"), "{err}");
        assert!(err.contains("ADR-029"), "{err}");
    }

    #[tokio::test]
    async fn agent_refuses_the_node_ca_in_any_client_ca_bundle_position() {
        let node_ca = enrollment_test_ca("node-ca");
        let client_ca = enrollment_test_ca("control-plane-client-ca");
        let dir = tempfile::tempdir().unwrap();
        let node_ca_path = dir.path().join("node-ca.crt");
        let client_ca_path = dir.path().join("client-ca.crt");
        let bundle = [client_ca.cert_pem.as_slice(), node_ca.cert_pem.as_slice()].concat();
        std::fs::write(&client_ca_path, &bundle).unwrap();
        std::fs::write(&node_ca_path, &node_ca.cert_pem).unwrap();

        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        cache.lock().await.ca_path = Some(node_ca_path.to_string_lossy().to_string());
        let err = ensure_client_ca_is_not_node_ca(
            &grpc_config_with_client_ca(&client_ca_path),
            &AgentConfig::default(),
            &cache,
        )
        .await
        .expect_err("a node CA after the first client-CA bundle entry must still be refused");
        assert!(err.contains("includes the enrolled node CA"), "{err}");
        assert!(
            err.contains(&client_ca_path.display().to_string()),
            "the error must name the offending bundle path: {err}"
        );
        assert!(err.contains("node CA"), "{err}");
        assert!(err.contains("ADR-029"), "{err}");
    }

    /// Re-encode a PEM certificate body as one long line with CRLF endings.
    /// The DER is identical; only the text encoding differs.
    fn pem_with_single_line_body(pem: &str) -> String {
        let body: String = pem
            .lines()
            .filter(|line| !line.starts_with("-----"))
            .collect();
        format!("-----BEGIN CERTIFICATE-----\r\n\r\n{body}\r\n-----END CERTIFICATE-----\r\n")
    }

    fn grpc_config_with_client_ca(path: &Path) -> AgentGrpcConfig {
        AgentGrpcConfig {
            client_ca_path: path.to_path_buf(),
            ..grpc_test_config()
        }
    }

    #[tokio::test]
    async fn agent_refuses_the_node_ca_as_client_ca_even_reencoded() {
        let ca = enrollment_test_ca("shared-ca");
        let dir = tempfile::tempdir().unwrap();
        let node_ca = dir.path().join("node-ca.crt");
        let client_ca = dir.path().join("client-ca.crt");
        std::fs::write(&node_ca, &ca.cert_pem).unwrap();
        // Same DER, different PEM line wrapping and line endings.
        std::fs::write(
            &client_ca,
            pem_with_single_line_body(std::str::from_utf8(&ca.cert_pem).unwrap()),
        )
        .unwrap();

        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        cache.lock().await.ca_path = Some(node_ca.to_string_lossy().to_string());
        let err = ensure_client_ca_is_not_node_ca(
            &grpc_config_with_client_ca(&client_ca),
            &AgentConfig::default(),
            &cache,
        )
        .await
        .expect_err("a re-encoded node CA must still be refused as client_ca_path");
        assert!(err.contains("client_ca_path"), "{err}");
        assert!(err.contains("node CA"), "{err}");
        assert!(err.contains("ADR-029"), "{err}");
    }

    #[tokio::test]
    async fn agent_accepts_a_distinct_client_ca() {
        let node_ca = enrollment_test_ca("node-ca");
        let client_ca_pki = enrollment_test_ca("control-plane-client-ca");
        let dir = tempfile::tempdir().unwrap();
        let node_ca_path = dir.path().join("node-ca.crt");
        let client_ca_path = dir.path().join("client-ca.crt");
        std::fs::write(&node_ca_path, &node_ca.cert_pem).unwrap();
        std::fs::write(&client_ca_path, &client_ca_pki.cert_pem).unwrap();

        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        cache.lock().await.ca_path = Some(node_ca_path.to_string_lossy().to_string());
        ensure_client_ca_is_not_node_ca(
            &grpc_config_with_client_ca(&client_ca_path),
            &AgentConfig::default(),
            &cache,
        )
        .await
        .expect("a distinct control-plane client CA is the intended configuration");
    }

    #[tokio::test]
    async fn agent_refuses_an_unparseable_client_ca_as_fatal() {
        let node_ca = enrollment_test_ca("node-ca");
        let dir = tempfile::tempdir().unwrap();
        let node_ca_path = dir.path().join("node-ca.crt");
        let client_ca_path = dir.path().join("client-ca.crt");
        std::fs::write(&node_ca_path, &node_ca.cert_pem).unwrap();
        std::fs::write(&client_ca_path, b"not a certificate").unwrap();

        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        cache.lock().await.ca_path = Some(node_ca_path.to_string_lossy().to_string());
        let err = ensure_client_ca_is_not_node_ca(
            &grpc_config_with_client_ca(&client_ca_path),
            &AgentConfig::default(),
            &cache,
        )
        .await
        .expect_err("unparseable client CA material remains fatal");
        assert!(err.contains("client_ca_path"), "{err}");
        assert!(err.contains("not a valid PEM certificate"), "{err}");
    }

    #[tokio::test]
    async fn multi_host_missing_control_plane_ca_names_the_path_and_role() {
        let ca = enrollment_test_ca("node-ca");
        let dir = tempfile::tempdir().unwrap();
        let node_ca = dir.path().join("node-ca.crt");
        std::fs::write(&node_ca, &ca.cert_pem).unwrap();
        let missing = dir.path().join("missing-control-plane-ca.crt");

        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        cache.lock().await.ca_path = Some(node_ca.to_string_lossy().to_string());
        let mut config = AgentConfig {
            control_plane_ca_cert_path: Some(missing.clone()),
            ..AgentConfig::default()
        };
        config.deployment.topology = DeploymentTopology::MultiHost;

        let err = ensure_control_plane_ca_is_not_node_ca(&config, &cache)
            .await
            .expect_err("a missing CP server CA is fatal on multi-host");
        assert!(err.contains("control-plane server CA"), "{err}");
        assert!(err.contains(&missing.display().to_string()), "{err}");
    }

    #[tokio::test]
    async fn server_identity_resolution_ignores_agent_tls_paths() {
        // `[agent].tls_*` remains configured for the node-client channel, but
        // it is not a listener fallback: with no `[agent.grpc]` pair and no
        // adopted identity the listener must refuse to start.
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        let agent_config = AgentConfig {
            tls_cert_path: Some(PathBuf::from("/etc/chv/certs/agent-client.crt")),
            tls_key_path: Some(PathBuf::from("/etc/chv/certs/agent-client.key")),
            ..AgentConfig::default()
        };
        assert!(agent_config.tls_cert_path.is_some());
        assert!(agent_config.tls_key_path.is_some());

        let err = resolve_server_identity_paths(&cache)
            .await
            .expect_err("[agent].tls_* must not stand in for the node-server identity");
        assert!(err.contains("node-server identity"), "{err}");
    }

    #[test]
    fn refuses_insecure_mode_on_a_multi_host_deployment() {
        use chv_config::DeploymentTopology;
        assert!(refuse_insecure_mode(false, true, DeploymentTopology::MultiHost).is_ok());
        assert!(refuse_insecure_mode(true, true, DeploymentTopology::SingleHost).is_ok());

        let dev_multi = refuse_insecure_mode(true, true, DeploymentTopology::MultiHost)
            .expect_err("multi-host refuses the insecure bypass even on a dev build");
        assert!(dev_multi.contains("multi-host"), "{dev_multi}");
        assert!(dev_multi.contains("ADR-029"), "{dev_multi}");

        let non_dev = refuse_insecure_mode(true, false, DeploymentTopology::MultiHost)
            .expect_err("a production build refuses the insecure bypass first");
        assert!(non_dev.contains("dev' Cargo feature"), "{non_dev}");
    }

    #[test]
    fn needs_server_identity_adoption_requires_present_files() {
        let dir = tempfile::tempdir().unwrap();
        let cert = dir.path().join("agent-server.crt");
        let key = dir.path().join("agent-server.key");
        std::fs::write(&cert, b"cert").unwrap();
        std::fs::write(&key, b"key").unwrap();

        let grpc = grpc_test_config();
        let mut cache = NodeCache::new("node-1");
        assert!(
            !needs_server_identity_adoption(None, &cache),
            "a node without a TCP listener needs no server identity"
        );
        assert!(
            needs_server_identity_adoption(Some(&grpc), &cache),
            "both paths missing must trigger adoption"
        );
        cache.server_certificate_path = Some(cert.to_string_lossy().to_string());
        assert!(
            needs_server_identity_adoption(Some(&grpc), &cache),
            "a missing private-key path must trigger adoption"
        );
        cache.server_private_key_path = Some(key.to_string_lossy().to_string());
        assert!(
            !needs_server_identity_adoption(Some(&grpc), &cache),
            "both files present must not trigger adoption"
        );
        std::fs::remove_file(&key).unwrap();
        assert!(
            needs_server_identity_adoption(Some(&grpc), &cache),
            "a recorded path whose file is gone must trigger adoption"
        );
    }

    #[test]
    fn needs_server_identity_adoption_only_considers_the_managed_identity() {
        // An explicit [agent.grpc] pair is refused before this point, so a
        // listener without a managed identity always needs one adoption.
        let cache = NodeCache::new("node-1");
        assert!(
            needs_server_identity_adoption(Some(&grpc_test_config()), &cache),
            "an enrolled node with no managed server identity needs adoption"
        );
        assert!(
            !needs_server_identity_adoption(None, &cache),
            "a node without a TCP listener needs no server identity"
        );
    }
}
