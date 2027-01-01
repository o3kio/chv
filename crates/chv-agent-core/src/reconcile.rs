use crate::cache::{NodeCache, PendingControlPlaneMessage, VmNicAttachment};
use crate::daemon_clients::{NwdClient, StordClient};
use crate::migration_registry::MigrationTaskRegistry;
use crate::state_machine::NodeState;
use crate::vm_runtime::VmRuntime;
use crate::volume_lease_client::{VolumeLeaseManager, REASON_RECONCILE_REPAIR, REASON_VM_DELETE};
use crate::volume_unwind::{PreparedVolumes, UnwindContext};
use cellhv_core_executor::RuntimeFailure;
use chv_errors::ChvError;
use chv_hypervisor_api::{NetworkL2Spec, VmConfig, VmDiskConfig, VmNicConfig};
use futures_util::stream::{self, StreamExt};
use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use tracing::{debug, error, info, warn};

// M2.2a (Decision 1): the pure `bridge_name_for_network` and `vm_runtime_dir`
// helpers moved verbatim into `chv_hypervisor_api::resources` so the legacy
// reconcile path and the Core runtime share one definition. They are re-exported
// here so every existing internal caller (including agent_server.rs) keeps
// compiling without touching their call sites.
//
// M2.3 (Decision): the legacy `prepare_vm_resources`/`cleanup_vm_resources`
// bodies and their `reconcile_*` mutation arms are NOT deleted. They are the
// provider mutation surface of *legacy mode*, which remains fully functional
// (a supported migration path, out of campaign scope). Single-authority for
// core-managed is instead enforced *structurally*: the mutation-only state (the
// VM `runtime_dir`) lives in `Reconciler::mutation: Option<LegacyMutation>`,
// which the legacy constructor populates and the observe-only constructor
// (`Reconciler::new_observe_only`, used by core-managed) leaves as `None`. An
// observe-only Reconciler therefore holds no mutation-specific state and has no
// setter to flip; the `reconcile_*` mutation methods fail closed at their first
// statement (the shared stord/nwd sockets remain on the struct purely for the
// node-state health observation the state machine needs in every mode). There
// is no way to construct a core-managed Reconciler that can express provider
// mutation.
pub use chv_hypervisor_api::{
    bridge_name_for_network,
    resources::{rotate_console_log, vm_runtime_dir},
};

/// Maximum number of VMs to reconcile concurrently within a single tick.
///
/// Each parallel slot performs full per-VM work — opening volumes via stord,
/// attaching NICs via nwd, and creating/starting/stopping/deleting the VM via
/// the hypervisor adapter. Each slot also opens its own short-lived stord and
/// nwd connections, so this constant doubles as a bound on per-tick socket
/// pressure on those daemons.
const VM_RECONCILE_CONCURRENCY: usize = 8;

/// Outcome of repairing a live-but-unattached `(vm, volume)` session
/// (see [`Reconciler::repair_volume_attachment`]).
enum RepairedAttachment {
    /// The cached session accepted the attach; the pair is confirmed.
    Attached,
    /// The repair could not be confirmed (or its stale session could not be
    /// closed); the next reconcile pass retries. Never fall through to a
    /// second open while the current one may still be live.
    Deferred,
    /// The cached session was stale and has been closed and released, so the
    /// caller should run the full open + attach on this pass.
    FallThrough,
}

pub struct Reconciler {
    pub cache: Arc<tokio::sync::Mutex<NodeCache>>,
    /// Hypervisor handle used for node-state/observation (`list`, `get`,
    /// `vm_counters`) and by the legacy `reconcile_*` mutation methods. Private:
    /// exposed only through the read-only `vm_runtime()` accessor (all
    /// `VmRuntime` methods take `&self`). The single-authority guarantee never
    /// rests on hiding this handle — it rests on the mutation `Option` being
    /// `None` for observe-only construction, the first-statement fail-closed
    /// gates, and the 28 fail-closed `agent_server` handlers.
    vm_runtime: VmRuntime,
    /// stord socket — used by the node-state health probes (all modes) and by
    /// the legacy `reconcile_*` mutation methods (legacy mode only). Private:
    /// accessors are not exposed; mutation is additionally gated by `mutation`.
    stord_socket: PathBuf,
    /// nwd socket — used by the node-state health probes (all modes) and by
    /// the legacy `reconcile_*` mutation methods (legacy mode only). Private.
    nwd_socket: PathBuf,
    reconcile_tick: u64,
    degraded_ticks: u32,
    /// Tracks VMs that have already been requested for drain migration
    /// to avoid re-requesting on every tick.
    drain_requested_vms: HashSet<String>,
    /// Remaining-VM count at the last observe-only drain-block warning, so a
    /// persistently blocked drain logs on change instead of every tick.
    drain_block_logged: Option<usize>,
    /// Shared registry of in-flight migration tasks. The drain transition to
    /// Maintenance must not fire while disk migrations are still in progress;
    /// a VM handed off to chv-stord leaves vm_runtime.list() but the transfer
    /// is ongoing.
    migration_registry: Arc<MigrationTaskRegistry>,
    /// The legacy provider-mutation surface, present ONLY in legacy mode.
    /// Core-managed constructs the Reconciler with
    /// `Reconciler::new_observe_only`, where this is `None`: the Reconciler
    /// then holds no mutation-specific state (VM `runtime_dir`) and every
    /// `reconcile_*` mutation method fails closed at its first statement.
    /// There is **no setter**: legacy vs observe-only is fixed at construction,
    /// so a core-managed composition cannot flip mutation on at runtime. The
    /// Core runtime is the only effector; NodeCache is rebuilt from the Core
    /// store at startup and projected only after Core execution.
    mutation: Option<LegacyMutation>,
    /// #379 DP5: the node's stord backend info (class + LVM volume
    /// group, from `AgentConfig.stord_config_path`) — the source the
    /// legacy open sites' LVM locator shaping uses. Defaults to
    /// local/no-VG (every pre-#379 construction is unchanged); set via
    /// [`Reconciler::with_stord_backend`]. Held on the Reconciler (not
    /// inside `LegacyMutation`) because it is read-only dispatch data,
    /// not a mutation surface.
    stord_backend: crate::stord_backend::StordBackendInfo,
    /// E07.3: class-`nfs` lease coordinator for the legacy reconcile open and
    /// cleanup sites. Absent means an `nfs` open fails closed; non-`nfs`
    /// classes never consult it.
    volume_leases: Option<VolumeLeaseManager>,
    /// #1249: shared per-VM lifecycle serialization with `AgentServer` and
    /// the other legacy transition paths. Reconcile acquires this before any
    /// per-VM provider transition and before its cache evidence updates.
    vm_lifecycle_locks: crate::lifecycle_locks::VmLifecycleLocks,
}

/// Mutation-only state for the legacy reconcile path: the VM runtime dir used
/// to place per-VM dirs (`{runtime_dir}/vms/{vm_id}`) during provider side
/// effects. Held only by a legacy-mode `Reconciler`; an observe-only
/// (core-managed) Reconciler never constructs this, so it has no runtime dir
/// and cannot stage provider side effects.
#[derive(Debug)]
struct LegacyMutation {
    runtime_dir: PathBuf,
}

/// Log the stable marker for a VM that lease-loss enforcement fenced and this
/// reconcile pass refuses to start/re-create.
///
/// Free function so the two start paths and their tests share one marker and
/// field shape without borrowing the reconciler.
fn log_lease_fenced_skip(vm_id: &str, fence: &crate::cache::LeaseFence) {
    warn!(
        marker = crate::volume_lease_renewal::NFS_LEASE_FENCED_VM_MARKER,
        vm_id = %vm_id,
        volume_id = %fence.volume_id,
        epoch = fence.epoch,
        action = fence.action.as_str(),
        "{} vm {vm_id} is lease-fenced (volume {} epoch {} action {}); refusing to start or re-create it. Only a successful operator StartVm/RebootVm or a delete clears the fence",
        crate::volume_lease_renewal::NFS_LEASE_FENCED_VM_MARKER,
        fence.volume_id,
        fence.epoch,
        fence.action.as_str()
    );
}

/// E09 (contract §4 rules 6 and 7, `live-migration-cluster-spec` §5.6): never
/// auto-start a VM that is a migration standby or whose source already handed
/// it off.
///
/// - A prepared `handoff_prepare` hint means this node is the destination and
///   the guest must not boot before the control plane promotes `E+1`.
/// - A `handed_off` hint means the source has already sent the memory stream;
///   the CP is activating the destination and must never resume the source.
///
/// Returns `true` when the caller must skip the start. It only reads the
/// cache: the caller still creates/re-attaches the standby VM and must not
/// delete it or record a failure.
async fn log_lease_hold_skip(cache: &Arc<tokio::sync::Mutex<NodeCache>>, vm_id: &str) -> bool {
    let (prepared, handed_off, intent) = {
        let cache = cache.lock().await;
        (
            cache.vm_has_prepared_hint(vm_id),
            cache.vm_has_handed_off_hint(vm_id),
            cache
                .migration_intent(vm_id)
                .map(|intent| intent.operation_id.clone()),
        )
    };
    if let Some(operation_id) = intent {
        warn!(
            marker = "MIGRATION_INTENT_UNRESOLVED",
            vm_id = %vm_id,
            operation_id = %operation_id,
            "refusing to auto-start or restart a VM with an unresolved migration intent; the source may have entered send_migration"
        );
        return true;
    }
    if let Some(volume_id) = prepared {
        warn!(
            marker = "NFS_LEASE_PREPARED_STANDBY",
            vm_id = %vm_id,
            volume_id = %volume_id,
            "refusing to auto-start a prepared migration standby before the control plane activates the destination at E+1"
        );
        return true;
    }
    if let Some(volume_id) = handed_off {
        warn!(
            marker = "NFS_LEASE_HANDED_OFF",
            vm_id = %vm_id,
            volume_id = %volume_id,
            "refusing to auto-start a VM the source already handed off; the control plane is activating the destination"
        );
        return true;
    }
    false
}

/// Backoff predicate: should we skip this VM on this tick?
///
/// Free function so it can be called from per-VM async closures running in
/// parallel without borrowing the Reconciler.
fn should_skip_vm_for_tick(reconcile_tick: u64, failures: u32) -> bool {
    if reconcile_tick <= 1 {
        return false;
    }
    if failures >= 10 {
        !reconcile_tick.is_multiple_of(60)
    } else if failures >= 3 {
        !reconcile_tick.is_multiple_of(6)
    } else {
        false
    }
}

/// Emit the standard "we are skipping this VM due to backoff" warning.
fn log_backoff_skip(vm_id: &str, failures: u32) {
    if failures >= 10 {
        warn!(vm_id = %vm_id, failures = failures, "VM in persistent failure, retrying every ~5min");
    } else {
        warn!(vm_id = %vm_id, failures = failures, "VM failing repeatedly, retrying every ~30s");
    }
}

/// Desired state ("Running"/"Stopped") recorded in a VM fragment, or `None`
/// when the fragment's spec cannot be decoded or parsed.
fn fragment_desired_state(fragment: &crate::cache::DesiredStateFragment) -> Option<String> {
    let raw = std::str::from_utf8(&fragment.spec_json).ok()?;
    let spec = crate::spec::VmSpec::from_json(raw).ok()?;
    Some(spec.desired_state)
}

impl Reconciler {
    /// Construct a legacy-mode Reconciler with the FULL legacy provider-mutation
    /// surface. This is the ONLY mutation-capable public constructor, and it is
    /// named `new_legacy` deliberately: composing a mutation-capable Reconciler
    /// requires an explicit opt-in. Core-managed must use
    /// `Reconciler::new_observe_only` instead.
    pub async fn new_legacy(
        cache: Arc<tokio::sync::Mutex<NodeCache>>,
        vm_runtime: VmRuntime,
        stord_socket: PathBuf,
        nwd_socket: PathBuf,
        runtime_dir: PathBuf,
        migration_registry: Arc<MigrationTaskRegistry>,
    ) -> Self {
        Self {
            cache,
            vm_runtime,
            stord_socket,
            nwd_socket,
            reconcile_tick: 0,
            degraded_ticks: 0,
            drain_requested_vms: HashSet::new(),
            drain_block_logged: None,
            migration_registry,
            mutation: Some(LegacyMutation { runtime_dir }),
            stord_backend: crate::stord_backend::StordBackendInfo::default(),
            volume_leases: None,
            vm_lifecycle_locks: crate::lifecycle_locks::VmLifecycleLocks::new(),
        }
    }

    /// Construct a Reconciler with NO provider-mutation surface, for
    /// core-managed mode (M2.3). The Reconciler keeps only the shared stord/nwd
    /// sockets it needs for node-state **health observation**; it holds no
    /// mutation-specific state and its `reconcile_networks/volumes/vms` methods
    /// fail closed at their first statement. There is no setter to re-enable
    /// them, and the only mutation-capable constructor is the explicit
    /// `Reconciler::new_legacy` (legacy mode only).
    pub async fn new_observe_only(
        cache: Arc<tokio::sync::Mutex<NodeCache>>,
        vm_runtime: VmRuntime,
        stord_socket: PathBuf,
        nwd_socket: PathBuf,
        migration_registry: Arc<MigrationTaskRegistry>,
    ) -> Self {
        Self {
            cache,
            vm_runtime,
            stord_socket,
            nwd_socket,
            reconcile_tick: 0,
            degraded_ticks: 0,
            drain_requested_vms: HashSet::new(),
            drain_block_logged: None,
            migration_registry,
            mutation: None,
            stord_backend: crate::stord_backend::StordBackendInfo::default(),
            volume_leases: None,
            vm_lifecycle_locks: crate::lifecycle_locks::VmLifecycleLocks::new(),
        }
    }

    /// Install the class-`nfs` lease coordinator (E07.3). Builder shape: this
    /// is read-only dispatch data, not a provider-mutation surface, so the
    /// observe-only/legacy split stays fixed at construction.
    pub fn with_volume_leases(mut self, volume_leases: VolumeLeaseManager) -> Self {
        self.volume_leases = Some(volume_leases);
        self
    }

    /// #1249: share the per-VM lifecycle lock registry with `AgentServer`
    /// and any other legacy transition path.
    pub fn with_vm_lifecycle_locks(
        mut self,
        vm_lifecycle_locks: crate::lifecycle_locks::VmLifecycleLocks,
    ) -> Self {
        self.vm_lifecycle_locks = vm_lifecycle_locks;
        self
    }

    /// Cloneable handle to the shared per-VM lifecycle lock registry.
    pub fn vm_lifecycle_locks(&self) -> crate::lifecycle_locks::VmLifecycleLocks {
        self.vm_lifecycle_locks.clone()
    }

    /// Set the node's stord backend info (#379 DP5): the LVM volume
    /// group the legacy open sites' LVM-class locators are shaped
    /// against. Builder shape (data, not a mutation surface): the
    /// observe-only/legacy split stays fixed at construction.
    pub fn with_stord_backend(
        mut self,
        stord_backend: crate::stord_backend::StordBackendInfo,
    ) -> Self {
        self.stord_backend = stord_backend;
        self
    }

    /// Fail closed on an observe-only (core-managed) Reconciler: the legacy
    /// `reconcile_*` provider-mutation methods must never run there — the Core
    /// runtime is the sole effector and no second authority may mutate stord/
    /// nwd/the hypervisor. Returns the mutation surface when present.
    fn require_mutation(&self) -> Result<&LegacyMutation, ChvError> {
        self.mutation.as_ref().ok_or_else(|| ChvError::Internal {
            reason: "provider mutation attempted on an observe-only Reconciler (core-managed); the Core runtime is the sole effector"
                .to_string(),
        })
    }

    pub async fn current_state(&self) -> NodeState {
        self.cache.lock().await.current_node_state()
    }

    /// Read-only access to the hypervisor handle, for observation (node-state
    /// metrics/reporting: `list`, `vm_counters`). Mutation flows exclusively
    /// through the Core runtime in core-managed and through the legacy
    /// `reconcile_*` methods (first-statement gated) in legacy mode.
    pub fn vm_runtime(&self) -> &VmRuntime {
        &self.vm_runtime
    }

    /// VMs to report in node telemetry. Legacy mode reports the live
    /// `VmRuntime` records its reconcile loop maintains. Observe-only
    /// (core-managed) mode derives the report set from the NodeCache
    /// fragments the Core projection maintains — `VmRuntime` is never
    /// populated in that mode (the Core runtime is the sole effector), so
    /// telemetry would otherwise report an empty node while VMs execute.
    ///
    /// Residual: the observe-only report carries the fragment's *desired*
    /// state as `runtime_status`; observed power state for core-managed VMs
    /// is not projected and remains a documented gap. #368 P1 narrows this
    /// at the call site: the telemetry loop merges the Core journal's
    /// latest-create states over this report (`apply_core_create_states`)
    /// before emitting, so a terminally failed or in-flight create reports
    /// Failed/Pending with its public-safe code instead of the desired
    /// state — converged VMs still report their desired state.
    pub async fn reported_vms(&self) -> Vec<crate::vm_runtime::VmRecord> {
        if self.mutation.is_some() {
            return self.vm_runtime.list().await;
        }
        let cache = self.cache.lock().await;
        cache
            .vm_fragments
            .iter()
            .filter_map(|(vm_id, fragment)| {
                let raw = match std::str::from_utf8(&fragment.spec_json) {
                    Ok(raw) => raw,
                    Err(error) => {
                        warn!(
                            vm_id = %vm_id.escape_debug(),
                            %error,
                            "failed to decode vm_fragment spec_json for telemetry"
                        );
                        return None;
                    }
                };
                let spec = match crate::spec::VmSpec::from_json(raw) {
                    Ok(spec) => spec,
                    Err(error) => {
                        warn!(
                            vm_id = %vm_id.escape_debug(),
                            %error,
                            "failed to parse vm_fragment spec_json for telemetry"
                        );
                        return None;
                    }
                };
                Some(crate::vm_runtime::VmRecord {
                    vm_id: vm_id.clone(),
                    observed_generation: fragment.generation.clone(),
                    runtime_status: spec.desired_state,
                    health_status: "Unknown".to_string(),
                    last_error: None,
                    consecutive_failures: 0,
                    cpus: spec.cpus,
                    memory_bytes: spec.memory_bytes,
                    balloon: spec.balloon,
                    balloon_target_verified: false,
                })
            })
            .collect()
    }

    pub async fn transition_state(&self, to: NodeState) -> Result<NodeState, ChvError> {
        let mut cache = self.cache.lock().await;
        cache.transition_node_state(to)
    }

    pub async fn run_once(&mut self) -> Result<(), ChvError> {
        self.reconcile_tick = self.reconcile_tick.wrapping_add(1);

        let operation_id = uuid::Uuid::new_v4().to_string();
        let span = tracing::info_span!(
            "reconcile_tick",
            operation_id = %operation_id,
            tick = self.reconcile_tick,
        );
        let _guard = span.enter();

        // Read state once under the lock to avoid a TOCTOU race where the
        // state could change between the debug-log read and the match read.
        let state = self.current_state().await;
        debug!(
            state = %state.as_str(),
            "reconcile tick"
        );
        // Leaving Draining without completing (e.g. an operator cancel)
        // must re-arm the drain-blocked warning: a later re-entry with an
        // unchanged remaining count must still log its first warning.
        if state != NodeState::Draining {
            self.drain_block_logged = None;
        }

        match state {
            NodeState::Discovered => {
                self.transition_state(NodeState::Bootstrapping).await?;
            }
            NodeState::Bootstrapping => {
                // Probe stord: if reachable, advance to HostReady
                match StordClient::connect(&self.stord_socket).await {
                    Ok(_) => {
                        self.transition_state(NodeState::HostReady).await?;
                    }
                    Err(e) => {
                        warn!(error = %e, "stord not reachable, staying in Bootstrapping");
                    }
                }
            }
            NodeState::HostReady => {
                // Verify stord can serve volume sessions, then advance to StorageReady
                match StordClient::connect(&self.stord_socket).await {
                    Ok(mut stord) => match stord.health_probe().await {
                        Ok(_) => {
                            self.transition_state(NodeState::StorageReady).await?;
                        }
                        Err(e) => {
                            warn!(error = %e, "stord health_probe failed, staying in HostReady");
                        }
                    },
                    Err(e) => {
                        warn!(error = %e, "stord not reachable, staying in HostReady");
                    }
                }
            }
            NodeState::StorageReady => {
                // Verify nwd can respond, then advance to NetworkReady
                match NwdClient::connect(&self.nwd_socket).await {
                    Ok(mut nwd) => match nwd.list_namespace_state().await {
                        Ok(_) => {
                            self.transition_state(NodeState::NetworkReady).await?;
                        }
                        Err(e) => {
                            warn!(error = %e, "nwd list_namespace_state failed, staying in StorageReady");
                        }
                    },
                    Err(e) => {
                        warn!(error = %e, "nwd not reachable, staying in StorageReady");
                    }
                }
            }
            NodeState::NetworkReady => {
                // Compound readiness: verify both storage and network daemons are
                // healthy before advancing to TenantReady. This prevents entering
                // the fully-operational state when one subsystem has regressed.
                let stord_ok = match StordClient::connect(&self.stord_socket).await {
                    Ok(mut c) => c.health_probe().await.unwrap_or(false),
                    Err(_) => false,
                };
                let nwd_ok = match NwdClient::connect(&self.nwd_socket).await {
                    Ok(mut c) => c.health_probe().await.unwrap_or(false),
                    Err(_) => false,
                };
                if stord_ok && nwd_ok {
                    self.transition_state(NodeState::TenantReady).await?;
                } else {
                    warn!(
                        stord_ok = stord_ok,
                        nwd_ok = nwd_ok,
                        "compound readiness check failed, staying in NetworkReady"
                    );
                }
            }
            NodeState::TenantReady => {
                // In legacy mode (`mutation: Some`) the Reconciler is the
                // provider effector and reconciles networks/volumes/VMs. In
                // observe-only (core-managed) mode (`mutation: None`) the Core
                // runtime is the only effector, so this arm converges nothing
                // (NodeCache is rebuilt from the Core store and projected after
                // Core execution) and never counts provider drift as degraded.
                let (net_ok, vol_ok, vm_ok) = match &self.mutation {
                    Some(_) => (
                        self.reconcile_networks().await.is_ok(),
                        self.reconcile_volumes().await.is_ok(),
                        self.reconcile_vms().await.is_ok(),
                    ),
                    None => (true, true, true),
                };
                if net_ok && vol_ok && vm_ok {
                    self.degraded_ticks = 0;
                } else {
                    self.degraded_ticks += 1;
                    warn!(
                        net_ok = net_ok,
                        vol_ok = vol_ok,
                        vm_ok = vm_ok,
                        degraded_ticks = self.degraded_ticks,
                        "reconcile failure detected"
                    );
                    if self.degraded_ticks >= 3 {
                        self.transition_state(NodeState::Degraded).await?;
                    }
                }
            }
            NodeState::Failed => {
                // Attempt recovery: if both daemons are healthy, restart bootstrap sequence
                let stord_ok = match StordClient::connect(&self.stord_socket).await {
                    Ok(mut c) => c.health_probe().await.unwrap_or(false),
                    Err(_) => false,
                };
                let nwd_ok = match NwdClient::connect(&self.nwd_socket).await {
                    Ok(mut c) => c.health_probe().await.unwrap_or(false),
                    Err(_) => false,
                };
                if stord_ok && nwd_ok {
                    info!("recovered from Failed, transitioning to HostReady");
                    self.transition_state(NodeState::HostReady).await?;
                } else {
                    warn!(stord_ok, nwd_ok, "remaining in Failed, daemons not healthy");
                }
            }
            NodeState::Degraded => {
                self.degraded_ticks += 1;
                // Probe daemons to check if recovery is possible
                let stord_ok = match StordClient::connect(&self.stord_socket).await {
                    Ok(mut c) => c.health_probe().await.unwrap_or(false),
                    Err(_) => false,
                };
                let nwd_ok = match NwdClient::connect(&self.nwd_socket).await {
                    Ok(mut c) => c.health_probe().await.unwrap_or(false),
                    Err(_) => false,
                };
                if stord_ok && nwd_ok {
                    info!("recovered from Degraded, transitioning to TenantReady");
                    self.transition_state(NodeState::TenantReady).await?;
                    self.degraded_ticks = 0;
                } else if self.degraded_ticks >= 30 {
                    // ~5 minutes at 10s tick interval — unrecoverable
                    error!(
                        degraded_ticks = self.degraded_ticks,
                        stord_ok, nwd_ok, "node degraded too long, transitioning to Failed"
                    );
                    self.transition_state(NodeState::Failed).await?;
                    self.degraded_ticks = 0;
                } else {
                    warn!(
                        degraded_ticks = self.degraded_ticks,
                        stord_ok, nwd_ok, "node degraded, waiting for recovery"
                    );
                }
            }
            NodeState::Draining => {
                // Evacuate running VMs by requesting migration to the control
                // plane. Observe-only (core-managed): the NodeCache fragments
                // the Core projection maintains are the drain-blocking set —
                // `VmRuntime` is never populated in that mode, so the legacy
                // list would report an empty node while VMs are desired
                // Running.
                let running_vms: Vec<String> = if self.mutation.is_some() {
                    self.vm_runtime
                        .list()
                        .await
                        .into_iter()
                        .filter(|r| r.runtime_status == "Running" || r.runtime_status == "Created")
                        .map(|r| r.vm_id)
                        .collect()
                } else {
                    let cache = self.cache.lock().await;
                    cache
                        .vm_fragments
                        .iter()
                        // Fail closed: only a fragment whose desired state
                        // is provably Stopped is drained. A fragment that
                        // cannot be decoded (corrupt spec_json) blocks the
                        // drain rather than silently evacuating a VM whose
                        // desired state is unknown.
                        .filter(|(_, fragment)| {
                            !fragment_desired_state(fragment)
                                .is_some_and(|state| state == "Stopped")
                        })
                        .map(|(vm_id, _)| vm_id.clone())
                        .collect()
                };

                if running_vms.is_empty() && self.migration_registry.is_empty() {
                    // All VMs evacuated and no in-flight disk migrations — safe to Maintenance
                    info!(
                        operation_id = %operation_id,
                        "drain complete, all VMs evacuated and no in-flight migrations — transitioning to Maintenance"
                    );
                    self.drain_requested_vms.clear();
                    self.drain_block_logged = None;
                    self.transition_state(NodeState::Maintenance).await?;
                } else if self.mutation.is_none() {
                    // Observe-only fail-closed: the Core runtime is the sole
                    // effector, so this Reconciler must not request
                    // migrations. The drain stays blocked until the control
                    // plane (sole writer of desired state) re-homes the
                    // desired-Running VMs. The warning logs on change only:
                    // a drain can legitimately stay blocked for a long time,
                    // and the state remains queryable via the node state.
                    let remaining = running_vms.len();
                    if self.drain_block_logged != Some(remaining) {
                        warn!(
                            remaining_vms = remaining,
                            operation_id = %operation_id,
                            "drain blocked on core-managed desired-Running VMs; the control plane must re-home them"
                        );
                        self.drain_block_logged = Some(remaining);
                        // Surface the blocked drain to the control plane as
                        // an alert (on change only, mirroring the warn): the
                        // Draining state itself is visible in node
                        // telemetry, but nothing at the CP escalates a
                        // fail-closed blocked drain — this is the
                        // actionable operator signal.
                        {
                            let mut cache = self.cache.lock().await;
                            let node_id = cache.node_id.clone();
                            let details = serde_json::json!({ "remaining_vms": running_vms });
                            cache.enqueue_pending_message(
                                PendingControlPlaneMessage::alert(
                                    control_plane_node_api::control_plane_node_api::PublishAlertRequest {
                                        meta: Some(
                                            control_plane_node_api::control_plane_node_api::RequestMeta {
                                                operation_id: format!(
                                                    "drain-blocked-{}-{}",
                                                    node_id, self.reconcile_tick
                                                ),
                                                requested_by: "agent".to_string(),
                                                target_node_id: node_id.clone(),
                                                desired_state_version: String::new(),
                                                request_unix_ms: chv_common::now_unix_ms(),
                                            },
                                        ),
                                        node_id,
                                        severity: "Warning".to_string(),
                                        alert_type: "drain_blocked".to_string(),
                                        summary: format!(
                                            "drain blocked on {remaining} core-managed desired-Running VM(s); the control plane must re-home them"
                                        ),
                                        details_json: details.to_string().into_bytes(),
                                    },
                                ),
                            );
                        }
                    }
                } else {
                    // Request migration for each running VM via control plane event,
                    // but only if we haven't already requested it.
                    let node_id = {
                        let cache = self.cache.lock().await;
                        cache.node_id.clone()
                    };
                    for vm_id in &running_vms {
                        if self.drain_requested_vms.contains(vm_id) {
                            debug!(vm_id = %vm_id, "drain migration already requested, skipping");
                            continue;
                        }
                        info!(vm_id = %vm_id, operation_id = %operation_id, "requesting evacuation migration for drain");
                        let event =
                            control_plane_node_api::control_plane_node_api::PublishEventRequest {
                                meta: Some(
                                    control_plane_node_api::control_plane_node_api::RequestMeta {
                                        operation_id: format!(
                                            "drain-migrate-{}-{}",
                                            vm_id, self.reconcile_tick
                                        ),
                                        requested_by: "agent".to_string(),
                                        target_node_id: node_id.clone(),
                                        desired_state_version: String::new(),
                                        request_unix_ms: chv_common::now_unix_ms(),
                                    },
                                ),
                                node_id: node_id.clone(),
                                severity: "Warning".to_string(),
                                event_type: "DrainMigrateRequest".to_string(),
                                summary: format!(
                                    "node drain: requesting migration for VM {}",
                                    vm_id
                                ),
                                details_json: serde_json::to_vec(&serde_json::json!({
                                    "vm_id": vm_id,
                                    "reason": "node_drain"
                                }))
                                .unwrap_or_default(),
                            };
                        let mut cache = self.cache.lock().await;
                        cache.enqueue_pending_message(
                            crate::cache::PendingControlPlaneMessage::event(event),
                        );
                        drop(cache);
                        self.drain_requested_vms.insert(vm_id.clone());
                    }
                    debug!(
                        remaining_vms = running_vms.len(),
                        operation_id = %operation_id,
                        "drain in progress — waiting for VM evacuation"
                    );
                }
            }
            NodeState::Maintenance => {}
        }

        Ok(())
    }

    async fn reconcile_networks(&mut self) -> Result<(), ChvError> {
        // M2.3 fail-closed: never run on an observe-only (core-managed)
        // Reconciler — the Core runtime is the sole provider effector.
        self.require_mutation()?;
        // Build a map of network_id -> cidr from network fragments (spec_json).
        // Falls back to the hardcoded default if the fragment has no cidr.
        const DEFAULT_CIDR: &str = "10.0.0.0/24";

        let (
            desired_networks,
            network_cidrs,
            network_gateways,
            network_bridges,
            network_l2,
            network_firewall_rules,
            network_nat_enabled,
            network_nat_rules,
            network_dhcp_enabled,
            network_dhcp_scopes,
            network_dns_enabled,
            network_dns_scopes,
        ) = {
            let cache = self.cache.lock().await;
            let mut desired_networks: BTreeSet<String> =
                cache.vm_network_ids().into_iter().collect();
            // Per-tick, per-network reconciliation noise: debug. A change in
            // the desired set or a failure is what an operator needs; the
            // steady-state "ensured N networks" stream only buries it.
            debug!(desired_networks = ?desired_networks, "reconcile_networks: desired networks");
            desired_networks.extend(cache.network_fragments.keys().cloned());

            let mut network_cidrs: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();
            let mut network_gateways: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();
            let mut network_bridges: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();
            let mut network_l2: std::collections::HashMap<String, NetworkL2Spec> =
                std::collections::HashMap::new();
            let mut network_firewall_rules: std::collections::HashMap<String, serde_json::Value> =
                std::collections::HashMap::new();
            let mut network_nat_enabled: std::collections::HashMap<String, bool> =
                std::collections::HashMap::new();
            let mut network_nat_rules: std::collections::HashMap<String, serde_json::Value> =
                std::collections::HashMap::new();
            let mut network_dhcp_enabled: std::collections::HashMap<String, bool> =
                std::collections::HashMap::new();
            let mut network_dhcp_scopes: std::collections::HashMap<String, serde_json::Value> =
                std::collections::HashMap::new();
            let mut network_dns_enabled: std::collections::HashMap<String, bool> =
                std::collections::HashMap::new();
            let mut network_dns_scopes: std::collections::HashMap<String, serde_json::Value> =
                std::collections::HashMap::new();
            for (net_id, frag) in &cache.network_fragments {
                let spec = match serde_json::from_slice::<serde_json::Value>(&frag.spec_json) {
                    Ok(v) => Some(v),
                    Err(e) => {
                        warn!(
                            network_id = %net_id,
                            error = %e,
                            fragment = %String::from_utf8_lossy(&frag.spec_json),
                            "failed to parse network spec_json, falling back to defaults (bridge=br-<id>, cidr=10.0.0.0/24)"
                        );
                        None
                    }
                };
                let cidr = spec
                    .as_ref()
                    .and_then(|v| {
                        v.get("cidr")
                            .and_then(|c| c.as_str())
                            .map(|s| s.to_string())
                    })
                    .unwrap_or_else(|| DEFAULT_CIDR.to_string());
                let gateway = spec
                    .as_ref()
                    .and_then(|v| {
                        v.get("gateway")
                            .and_then(|c| c.as_str())
                            .map(|s| s.to_string())
                    })
                    .unwrap_or_default();
                let bridge = spec
                    .as_ref()
                    .and_then(|v| {
                        v.get("bridge_name")
                            .and_then(|c| c.as_str())
                            .map(|s| s.to_string())
                    })
                    .unwrap_or_else(|| bridge_name_for_network(net_id));
                if let Some(rules) = spec.as_ref().and_then(|v| v.get("firewall_rules").cloned()) {
                    network_firewall_rules.insert(net_id.clone(), rules);
                }
                if let Some(enabled) = spec
                    .as_ref()
                    .and_then(|v| v.get("nat_enabled"))
                    .and_then(|v| v.as_bool())
                {
                    network_nat_enabled.insert(net_id.clone(), enabled);
                }
                if let Some(rules) = spec.as_ref().and_then(|v| v.get("nat_rules").cloned()) {
                    network_nat_rules.insert(net_id.clone(), rules);
                }
                if let Some(enabled) = spec
                    .as_ref()
                    .and_then(|v| v.get("dhcp_enabled"))
                    .and_then(|v| v.as_bool())
                {
                    network_dhcp_enabled.insert(net_id.clone(), enabled);
                }
                if let Some(scope) = spec.as_ref().and_then(|v| v.get("dhcp_scope").cloned()) {
                    network_dhcp_scopes.insert(net_id.clone(), scope);
                }
                if let Some(enabled) = spec
                    .as_ref()
                    .and_then(|v| v.get("dns_enabled"))
                    .and_then(|v| v.as_bool())
                {
                    network_dns_enabled.insert(net_id.clone(), enabled);
                }
                if let Some(scope) = spec.as_ref().and_then(|v| v.get("dns_scope").cloned()) {
                    network_dns_scopes.insert(net_id.clone(), scope);
                }
                if let Some(value) = spec.as_ref().and_then(|v| v.get("vlan_id")).cloned() {
                    let l2 = network_l2.entry(net_id.clone()).or_default();
                    l2.vlan_id = value.as_u64().map(|v| v as u32);
                }
                if let Some(value) = spec.as_ref().and_then(|v| v.get("uplink_iface")).cloned() {
                    let l2 = network_l2.entry(net_id.clone()).or_default();
                    l2.uplink_iface = value.as_str().map(str::to_string);
                }
                if let Some(value) = spec.as_ref().and_then(|v| v.get("l2_segment_id")).cloned() {
                    let l2 = network_l2.entry(net_id.clone()).or_default();
                    l2.l2_segment_id = value.as_str().map(str::to_string);
                }
                if let Some(value) = spec.as_ref().and_then(|v| v.get("mtu")) {
                    let raw = value.as_u64().ok_or_else(|| ChvError::InvalidArgument {
                        field: "network.mtu".to_string(),
                        reason: format!(
                            "network {net_id}: MTU must be a non-negative integer, got {value}"
                        ),
                    })?;
                    let mtu = u32::try_from(raw).map_err(|_| ChvError::InvalidArgument {
                        field: "network.mtu".to_string(),
                        reason: format!("network {net_id}: MTU {raw} exceeds u32::MAX"),
                    })?;
                    let mtu =
                        chv_hypervisor_api::normalize_net_mtu(Some(mtu)).map_err(|error| {
                            ChvError::InvalidArgument {
                                field: "network.mtu".to_string(),
                                reason: format!("network {net_id}: {error}"),
                            }
                        })?;
                    if let Some(mtu) = mtu {
                        let l2 = network_l2.entry(net_id.clone()).or_default();
                        l2.mtu = Some(mtu);
                    }
                }
                if let Some(value) = spec.as_ref().and_then(|v| v.get("dhcp_mode")).cloned() {
                    let l2 = network_l2.entry(net_id.clone()).or_default();
                    l2.dhcp_mode = value.as_str().map(str::to_string);
                }
                if let Some(value) = spec
                    .as_ref()
                    .and_then(|v| v.get("migratable"))
                    .and_then(|v| v.as_bool())
                {
                    let l2 = network_l2.entry(net_id.clone()).or_default();
                    l2.migratable = value;
                }
                if let Some(value) = spec.as_ref().and_then(|v| v.get("role")).cloned() {
                    let l2 = network_l2.entry(net_id.clone()).or_default();
                    l2.role = value.as_str().map(str::to_string);
                }
                network_cidrs.insert(net_id.clone(), cidr);
                network_gateways.insert(net_id.clone(), gateway);
                network_bridges.insert(net_id.clone(), bridge);
            }

            (
                desired_networks,
                network_cidrs,
                network_gateways,
                network_bridges,
                network_l2,
                network_firewall_rules,
                network_nat_enabled,
                network_nat_rules,
                network_dhcp_enabled,
                network_dhcp_scopes,
                network_dns_enabled,
                network_dns_scopes,
            )
        };
        // Cache lock is dropped here — all subsequent operations are lock-free async I/O.

        let mut nwd = NwdClient::connect(&self.nwd_socket).await?;
        for net_id in &desired_networks {
            let bridge = network_bridges
                .get(net_id)
                .cloned()
                .unwrap_or_else(|| bridge_name_for_network(net_id));
            let cidr = network_cidrs
                .get(net_id)
                .map(|s| s.as_str())
                .unwrap_or(DEFAULT_CIDR);
            let gateway = network_gateways
                .get(net_id)
                .map(|s| s.as_str())
                .unwrap_or("");
            let op_id = format!("reconcile-network-ensure-{}", net_id);
            let l2 = network_l2.get(net_id);
            debug!(network_id = %net_id, bridge = %bridge, "reconcile_networks: calling ensure_network_topology");
            if let Err(e) = nwd
                .ensure_network_topology(net_id, &bridge, cidr, gateway, l2, Some(&op_id))
                .await
            {
                warn!(network_id = %net_id, error = %e, "failed to ensure network topology");
            } else {
                debug!(network_id = %net_id, bridge = %bridge, "reconcile_networks: ensure_network_topology succeeded");
                // Network health check (Sprint 11 A1)
                match nwd.get_network_health(net_id).await {
                    Ok(health) => {
                        if health.health_status != "healthy" && health.health_status != "ok" {
                            warn!(network_id = %net_id, health_status = %health.health_status, last_error = %health.last_error, "network health degraded");
                        }
                    }
                    Err(e) => {
                        warn!(network_id = %net_id, error = %e, "failed to get network health");
                    }
                }
                // Firewall policy
                if let Some(rules) = network_firewall_rules.get(net_id) {
                    let fw_op_id = format!("{}-firewall", op_id);
                    match serde_json::to_vec(rules) {
                        Ok(policy_json) => {
                            // #360: only dispatch a SEMANTICALLY non-empty
                            // ruleset — nwd's engine engages default-deny even
                            // for an empty ruleset, which would cut a rule-less
                            // network's guests off entirely (including DHCP).
                            // #355 PR 3 note: the core-managed paths no
                            // longer share this predicate — they resolve
                            // the DP4 baseline for empty rulesets — but
                            // the legacy reconcile path keeps the #360
                            // skip (design §6: legacy paths unchanged).
                            if chv_common::firewall_ruleset_is_empty(&String::from_utf8_lossy(
                                &policy_json,
                            )) {
                                warn!(network_id = %net_id, "skipping empty firewall ruleset: applying it would engage default-deny with zero allows");
                            } else if let Err(e) = nwd
                                .set_firewall_policy(net_id, "v1", policy_json, Some(&fw_op_id))
                                .await
                            {
                                warn!(network_id = %net_id, error = %e, "failed to set firewall policy");
                            }
                        }
                        Err(e) => {
                            warn!(network_id = %net_id, error = %e, "failed to serialize firewall rules, skipping policy update");
                        }
                    }
                }
                // NAT policy
                if network_nat_enabled.get(net_id).copied().unwrap_or(false) {
                    let nat_op_id = format!("{}-nat", op_id);
                    let policy_json = match network_nat_rules.get(net_id) {
                        Some(v) => match serde_json::to_vec(v) {
                            Ok(json) => Some(json),
                            Err(e) => {
                                warn!(network_id = %net_id, error = %e, "failed to serialize NAT rules, skipping policy update");
                                None
                            }
                        },
                        None => Some(Vec::new()),
                    };
                    if let Some(policy_json) = policy_json {
                        if let Err(e) = nwd
                            .set_nat_policy(net_id, "v1", policy_json, Some(&nat_op_id))
                            .await
                        {
                            warn!(network_id = %net_id, error = %e, "failed to set nat policy");
                        }
                    }
                }
                // DHCP scope
                if network_dhcp_enabled.get(net_id).copied().unwrap_or(false) {
                    if let Some(scope) = network_dhcp_scopes.get(net_id) {
                        let dhcp_op_id = format!("{}-dhcp", op_id);
                        let range_start = scope
                            .get("range_start")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        let range_end = scope
                            .get("range_end")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        let dns_servers: Vec<String> = scope
                            .get("dns_servers")
                            .and_then(|v| v.as_array())
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|v| v.as_str().map(String::from))
                                    .collect()
                            })
                            .unwrap_or_default();
                        // Forward only an explicit fragment MTU; when the
                        // fragment leaves it unspecified send 0 so nwd
                        // resolves the topology/fabric effective MTU instead
                        // of this path hardcoding 1500.
                        let scope_mtu = network_l2
                            .get(net_id)
                            .and_then(|l2| l2.mtu)
                            .filter(|mtu| *mtu > 0)
                            .unwrap_or(0);
                        if let Err(e) = nwd
                            .ensure_dhcp_scope(
                                net_id,
                                cidr,
                                range_start,
                                range_end,
                                dns_servers,
                                scope_mtu,
                                Some(&dhcp_op_id),
                            )
                            .await
                        {
                            warn!(network_id = %net_id, error = %e, "failed to ensure dhcp scope");
                        }
                    }
                }
                // DNS scope
                if network_dns_enabled.get(net_id).copied().unwrap_or(false) {
                    if let Some(scope) = network_dns_scopes.get(net_id) {
                        let dns_op_id = format!("{}-dns", op_id);
                        let forwarders: Vec<String> = scope
                            .get("forwarders")
                            .and_then(|v| v.as_array())
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|v| v.as_str().map(String::from))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let static_records: std::collections::HashMap<String, String> = scope
                            .get("static_records")
                            .and_then(|v| v.as_object())
                            .map(|obj| {
                                obj.iter()
                                    .filter_map(|(k, v)| {
                                        v.as_str().map(|s| (k.clone(), s.to_string()))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        if let Err(e) = nwd
                            .ensure_dns_scope(net_id, forwarders, static_records, Some(&dns_op_id))
                            .await
                        {
                            warn!(network_id = %net_id, error = %e, "failed to ensure dns scope");
                        }
                    }
                }
            }
        }

        let actual = nwd.list_namespace_state().await?;
        for state in actual.items {
            if !desired_networks.contains(&state.network_id) {
                // TODO(Sprint 11): Wire withdraw_service_exposure for exposures removed from desired state before deleting topology.
                let op_id = format!("reconcile-network-delete-{}", state.network_id);
                if let Err(e) = nwd
                    .delete_network_topology(&state.network_id, Some(&op_id))
                    .await
                {
                    warn!(network_id = %state.network_id, error = %e, "failed to delete orphan network topology");
                }
            }
        }
        Ok(())
    }

    /// Fail-closed resolution of a cached volume's desired-state disk spec.
    ///
    /// The re-attach pair set and this map come from the same cache, so an
    /// absent entry is a bug. Defaulting it to `local` would silently
    /// re-attach a fresh file under `runtime_dir` instead of the real volume
    /// on the shared export (ADR-031 §2), so refuse instead.
    fn reattach_disk<'a>(
        vm_id: &str,
        volume_id: &str,
        disk_specs: &'a std::collections::HashMap<(String, String), crate::spec::DiskSpec>,
    ) -> Result<&'a crate::spec::DiskSpec, ChvError> {
        disk_specs
            .get(&(vm_id.to_string(), volume_id.to_string()))
            .ok_or_else(|| ChvError::Internal {
                reason: format!(
                    "cached volume handle for vm {vm_id} volume {volume_id} has no \
                     desired-state disk spec; refusing to guess its backend class"
                ),
            })
    }

    /// Repair the attachment of a volume that still has a confirmed live open
    /// but is not attached to `vm_id` in this process (E07 review finding 2).
    ///
    /// The failure window this closes: `open_volume` returned a handle, the
    /// attach failed, and the close that should have unwound the session also
    /// failed. The handle and `live_opens` stay in place, so the old
    /// `has_live_open`-only skip stranded the disk forever. Re-attaching the
    /// **cached** session creates no new grant and no second open; only a
    /// confirmed stale-handle close ends it, and only after that does the
    /// caller fall through to the normal `grant_for_open` + open path.
    async fn repair_volume_attachment(
        stord: &mut StordClient,
        manager: &VolumeLeaseManager,
        cache: &Arc<tokio::sync::Mutex<NodeCache>>,
        vm_id: &str,
        volume_id: &str,
        cached_handle: Option<&String>,
        operation_id: &str,
    ) -> RepairedAttachment {
        let Some(handle) = cached_handle else {
            // A live open without a cached handle cannot be repaired without
            // guessing a session id; retry when the cache has one.
            warn!(
                volume_id = %volume_id,
                vm_id = %vm_id,
                "volume has a live open but no cached stord handle; deferring attachment repair"
            );
            return RepairedAttachment::Deferred;
        };
        match stord
            .attach_volume_to_vm(volume_id, vm_id, handle, Some(operation_id))
            .await
        {
            Ok(_) => {
                manager.mark_attached(volume_id, vm_id);
                info!(
                    volume_id = %volume_id,
                    vm_id = %vm_id,
                    "repaired the attachment on the existing stord session without a new open or grant"
                );
                RepairedAttachment::Attached
            }
            Err(error) if Self::stord_handle_is_stale(&error) => {
                warn!(
                    volume_id = %volume_id,
                    vm_id = %vm_id,
                    error = %error,
                    "cached stord handle is stale; closing and releasing it before a full re-open"
                );
                match stord
                    .close_volume(volume_id, handle, Some(operation_id))
                    .await
                {
                    Ok(()) => {
                        // Confirmed close: the session no longer serves this
                        // VM, so the process's attachment proof and the cached
                        // handle are both gone. Release authority only now.
                        manager.mark_detached(volume_id, vm_id);
                        let mut cache = cache.lock().await;
                        if cache.volume_handles.get(volume_id) == Some(handle) {
                            cache.volume_handles.remove(volume_id);
                        }
                        drop(cache);
                        if let Err(error) =
                            manager.release(volume_id, REASON_RECONCILE_REPAIR).await
                        {
                            warn!(
                                volume_id = %volume_id,
                                error = %error,
                                "lease release after a stale-handle close failed; the hint is retained for retry"
                            );
                        }
                        RepairedAttachment::FallThrough
                    }
                    Err(close_error) => {
                        warn!(
                            volume_id = %volume_id,
                            vm_id = %vm_id,
                            error = %close_error,
                            "failed to close the stale stord session; keeping the live open and deferring repair"
                        );
                        RepairedAttachment::Deferred
                    }
                }
            }
            Err(error) => {
                // Any other attach failure may be transient (stord restarting,
                // backend busy). Keep the live open: releasing it without a
                // confirmed close could drop a grant the session still holds.
                warn!(
                    volume_id = %volume_id,
                    vm_id = %vm_id,
                    error = %error,
                    "attachment repair on the existing session failed; retrying on the next reconcile pass"
                );
                RepairedAttachment::Deferred
            }
        }
    }

    /// Whether a stord attach error says the session handle is gone.
    ///
    /// `StordClient::attach_volume_to_vm` maps the in-band `NOT_FOUND` result
    /// (stord's `sessions.get(...)` miss) to `BackendUnavailable` with the
    /// `check_stord_result` shape `stord attach_volume_to_vm failed (code
    /// NOT_FOUND): ...`. No other attach failure is treated as stale.
    fn stord_handle_is_stale(error: &ChvError) -> bool {
        matches!(
            error,
            ChvError::BackendUnavailable { reason, .. } if reason.contains("(code NOT_FOUND)")
        )
    }

    /// Whether this node holds a prepared migration-standby ticket for exactly
    /// this VM and volume (E09). While it does, the source still owns the
    /// lease row and a re-attach acquire must be refused; that refusal is the
    /// expected standby state, not provider drift.
    async fn prepared_standby_volume(&self, vm_id: &str, volume_id: &str) -> bool {
        let cache = self.cache.lock().await;
        cache.vm_has_prepared_hint(vm_id).as_deref() == Some(volume_id)
    }

    async fn reconcile_volumes(&mut self) -> Result<(), ChvError> {
        // M2.3 fail-closed: never run on an observe-only (core-managed)
        // Reconciler — the Core runtime is the sole provider effector.
        self.require_mutation()?;
        let (pairs, cached_handles, volume_fragments, disk_specs) = {
            let cache = self.cache.lock().await;
            let pairs: HashSet<(String, String)> = cache.vm_volume_handles().into_iter().collect();
            // #379 PR 1 / E07.2b: the re-attach open resolves the backend
            // class and the `nfs` export identity from the same
            // desired-state disk spec the pairs came from.
            let disk_specs = cache.vm_volume_disk_specs();
            let cached_handles = cache.volume_handles.clone();
            let volume_fragments = cache.volume_fragments.clone();
            (pairs, cached_handles, volume_fragments, disk_specs)
        };
        let needs_stord = !pairs.is_empty() || !volume_fragments.is_empty();
        if !needs_stord {
            return Ok(());
        }
        let mut stord = match StordClient::connect(&self.stord_socket).await {
            Ok(c) => c,
            Err(e) => {
                warn!(error = %e, "failed to connect to stord, skipping volume reconcile");
                return Ok(());
            }
        };
        for (vm_id, volume_id) in pairs {
            // Only re-attach volumes that were previously opened (cached).
            // Fresh volumes will be opened (with seed_from + size_bytes) by prepare_vm in reconcile_vms.
            // Without this guard, open_volume with no options defaults size_bytes to 10 GiB
            // and creates an empty sparse volume, skipping seeding when prepare_vm runs later.
            if !cached_handles.contains_key(&volume_id) {
                continue;
            }
            // E07 review finding 2: the grant for a same-epoch re-entry is
            // idempotent at the CP, but every call increments this process's
            // `live_opens`. Reconcile runs on every `TenantReady` pass, so
            // without this guard a steady state would accumulate one phantom
            // live open per pass and the eventual confirmed close could no
            // longer release the grant. `has_live_open` is empty after a
            // restart, so the first pass still re-attaches exactly once.
            //
            // A live open alone does NOT prove this VM is attached: an open
            // that succeeded followed by a failed attach whose unwind could
            // not close the session leaves both the handle and the live open
            // in place. Skipping on `has_live_open` alone stranded that disk
            // forever, so the skip is now per `(vm, volume)` attachment.
            if let Some(manager) = self.volume_leases.as_ref() {
                if manager.has_live_open(&volume_id) {
                    if manager.is_attached(&volume_id, &vm_id) {
                        debug!(
                            volume_id = %volume_id,
                            vm_id = %vm_id,
                            "volume already has a confirmed live open attached to this vm; skipping duplicate re-attach"
                        );
                        continue;
                    }
                    let repair_op_id =
                        format!("reconcile-volume-reattach-repair-{}-{}", vm_id, volume_id);
                    match Self::repair_volume_attachment(
                        &mut stord,
                        manager,
                        &self.cache,
                        &vm_id,
                        &volume_id,
                        cached_handles.get(&volume_id),
                        &repair_op_id,
                    )
                    .await
                    {
                        RepairedAttachment::Attached | RepairedAttachment::Deferred => continue,
                        RepairedAttachment::FallThrough => {
                            // The cached session was stale and has been closed
                            // and released; fall through to the full
                            // open + attach on this pass.
                        }
                    }
                }
            }
            // #379 PR 1 / E07.2b: the class and the `nfs` export identity
            // come from the disk's desired-state spec. The `pairs` set and
            // this map are derived from the same cache, so an absent spec is
            // a bug — and defaulting it to `local` would silently re-attach
            // a fresh file under runtime_dir instead of the real volume on
            // the shared export (ADR-031 §2).
            let disk = Self::reattach_disk(&vm_id, &volume_id, &disk_specs)?;
            let backend_class = disk.backend_class_or_local();
            let open_options =
                disk.locator_options()
                    .map_err(|reason| ChvError::InvalidArgument {
                        field: "nfs".to_string(),
                        reason: format!("vm {vm_id} volume {volume_id}: {reason}"),
                    })?;
            // #379 DP5: an LVM-class re-attach opens against the dm-path
            // locator convention (same shaping as the create path); an
            // `nfs` re-attach uses the absolute path under its validated
            // mount; every other class keeps the historical
            // {volume_id}.img default.
            let locator = if backend_class == "lvm" {
                chv_hypervisor_api::resources::lvm_locator(
                    self.stord_backend.volume_group(),
                    &volume_id,
                )
            } else if backend_class == "nfs" {
                disk.nfs_volume_locator()
                    .map_err(|reason| ChvError::InvalidArgument {
                        field: "nfs".to_string(),
                        reason: format!("vm {vm_id} volume {volume_id}: {reason}"),
                    })?
                    .ok_or_else(|| ChvError::InvalidArgument {
                        field: "nfs".to_string(),
                        reason: format!(
                            "vm {vm_id} volume {volume_id}: class nfs requires the export identity"
                        ),
                    })?
                    .to_string_lossy()
                    .into_owned()
            } else {
                format!("{}.img", volume_id)
            };
            let op_id = format!("reconcile-volume-attach-{}-{}", vm_id, volume_id);
            // E07.3: a class-`nfs` re-attach acquires the CP grant before
            // stord is contacted. A refusal leaves the volume closed here.
            let lease = match &self.volume_leases {
                Some(manager) => match manager
                    .grant_for_open_with_options(
                        &volume_id,
                        backend_class,
                        &locator,
                        &open_options,
                        &op_id,
                        disk.read_only,
                    )
                    .await
                {
                    Ok(lease) => lease,
                    // E09: while the destination holds a prepared ticket the
                    // source still owns the row, so the re-attach acquire is
                    // refused `NFS_LEASE_HELD` on every tick until the control
                    // plane activates `E+1`. That is the expected standby
                    // state, not provider drift: reporting it fails
                    // `reconcile_volumes` and drags the destination node to
                    // `Degraded` before the migration can finish. The next
                    // tick after activation acquires and promotes the ticket.
                    Err(ChvError::LeaseRefused { ref code, .. })
                        if code == "NFS_LEASE_HELD"
                            && self.prepared_standby_volume(&vm_id, &volume_id).await =>
                    {
                        debug!(
                            volume_id = %volume_id,
                            vm_id = %vm_id,
                            "prepared migration standby: the source still owns the volume \
                             lease; skipping the re-attach until the control plane activates E+1"
                        );
                        continue;
                    }
                    Err(e) => return Err(e),
                },
                None if backend_class == "nfs" => {
                    return Err(ChvError::ControlPlaneUnavailable {
                        reason: format!(
                            "class nfs re-attach of volume {volume_id} requires a volume lease authority, and none is configured"
                        ),
                    });
                }
                None => None,
            };
            let lease_epoch = lease.as_ref().map(|grant| grant.lease_epoch);
            let mut prepared = PreparedVolumes::new();
            prepared.bind(
                &self.cache,
                Some(&stord),
                None,
                self.volume_leases.as_ref(),
                &vm_id,
                &op_id,
                REASON_VM_DELETE,
            );
            // Record the grant before the open so a cancelled/dropped future
            // or a failed open still has a record whose lease can be released.
            prepared.record_grant(&volume_id, lease_epoch, backend_class, &locator);
            let open_result = if open_options.is_empty() {
                stord
                    .open_volume(
                        &volume_id,
                        backend_class,
                        &locator,
                        lease,
                        false,
                        Some(&op_id),
                    )
                    .await
            } else {
                stord
                    .open_volume_with_options(
                        &volume_id,
                        backend_class,
                        &locator,
                        open_options,
                        lease,
                        false,
                        Some(&op_id),
                    )
                    .await
            };
            match open_result {
                Ok((_, handle, _)) => {
                    prepared.record_open(&volume_id, &handle);
                    if let Err(e) = stord
                        .attach_volume_to_vm(&volume_id, &vm_id, &handle, Some(&op_id))
                        .await
                    {
                        warn!(volume_id = %volume_id, vm_id = %vm_id, error = %e, "failed to attach volume");
                        // The shared unwind closes the session it just
                        // opened (the pre-existing cached handle is left in
                        // place so the next tick retries the attachment) and
                        // releases authority only after a confirmed close
                        // (#711 review).
                        prepared
                            .unwind(UnwindContext {
                                stord: Some(&mut stord),
                                nwd: None,
                                cache: &self.cache,
                                leases: self.volume_leases.as_ref(),
                                vm_id: &vm_id,
                                operation_id: &op_id,
                                reason: REASON_VM_DELETE,
                            })
                            .await;
                    } else {
                        // The pair is confirmed for this process, so a later
                        // `TenantReady` pass skips the re-attach only while
                        // this exact VM is still attached.
                        if let Some(manager) = self.volume_leases.as_ref() {
                            manager.mark_attached(&volume_id, &vm_id);
                        }
                        prepared.commit();
                        // Volume health check (Sprint 11 A1)
                        match stord.get_volume_health(&volume_id).await {
                            Ok(health) => {
                                if health.health_status != "healthy" && health.health_status != "ok"
                                {
                                    warn!(volume_id = %volume_id, health_status = %health.health_status, last_error = %health.last_error, "volume health degraded");
                                }
                            }
                            Err(e) => {
                                warn!(volume_id = %volume_id, error = %e, "failed to get volume health");
                            }
                        }
                    }
                }
                Err(e) => {
                    // No session was returned. Release the grant (matching
                    // the create paths) instead of leaving the CP row held
                    // until expiry; the cached handle stays so the next tick
                    // retries the re-attach.
                    prepared
                        .unwind(UnwindContext {
                            stord: Some(&mut stord),
                            nwd: None,
                            cache: &self.cache,
                            leases: self.volume_leases.as_ref(),
                            vm_id: &vm_id,
                            operation_id: &op_id,
                            reason: REASON_VM_DELETE,
                        })
                        .await;
                    warn!(volume_id = %volume_id, error = %e, "failed to open volume during reconcile");
                }
            }
        }

        // Snapshot and clone operations from volume desired state fragments.
        for (volume_id, fragment) in &volume_fragments {
            let spec = match std::str::from_utf8(&fragment.spec_json) {
                Ok(r) => r,
                Err(e) => {
                    warn!(volume_id = %volume_id, error = %e, "failed to decode volume_fragment spec_json as utf-8");
                    continue;
                }
            };
            let spec = match serde_json::from_str::<serde_json::Value>(spec) {
                Ok(s) => s,
                Err(e) => {
                    warn!(volume_id = %volume_id, error = %e, "failed to parse volume_fragment spec_json");
                    continue;
                }
            };

            // Snapshot operations
            if let Some(snapshot_op) = spec.get("snapshot_op").and_then(|v| v.as_str()) {
                let snapshot_name = spec
                    .get("snapshot_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or(volume_id);
                let op_id = format!("reconcile-volume-snapshot-{}-{}", volume_id, snapshot_op);
                let result = match snapshot_op {
                    "create" => {
                        // The checked variant: a stord refusal would
                        // otherwise re-enter the success arm, clear the
                        // retry marker, and report a snapshot that does not
                        // exist (#978).
                        stord
                            .prepare_snapshot_checked(volume_id, snapshot_name, Some(&op_id))
                            .await
                    }
                    "restore" => {
                        // Checked like the create arm (#980): a refusal must
                        // keep `snapshot_op`/`snapshot_name` for the next
                        // tick, not look like a completed rollback.
                        stord
                            .restore_snapshot(volume_id, snapshot_name, Some(&op_id))
                            .await
                    }
                    "delete" => {
                        // Checked like the create arm (#980). `NOT_FOUND` is
                        // NOT idempotent success here: at the stord level it
                        // means the session is missing (no backend delete
                        // path returns it), an inconsistency worth retrying.
                        stord
                            .delete_snapshot(volume_id, snapshot_name, Some(&op_id))
                            .await
                    }
                    _ => {
                        warn!(volume_id = %volume_id, snapshot_op = %snapshot_op, "unknown snapshot_op");
                        continue;
                    }
                };
                if let Err(e) = result {
                    warn!(volume_id = %volume_id, snapshot_op = %snapshot_op, error = %e, "snapshot operation failed");
                } else {
                    info!(volume_id = %volume_id, snapshot_op = %snapshot_op, "snapshot operation succeeded");
                    let mut cache = self.cache.lock().await;
                    if let Some(frag) = cache.volume_fragments.get_mut(volume_id) {
                        if let Ok(mut spec) =
                            serde_json::from_slice::<serde_json::Value>(&frag.spec_json)
                        {
                            if let Some(obj) = spec.as_object_mut() {
                                obj.remove("snapshot_op");
                                obj.remove("snapshot_name");
                            }
                            if let Ok(bytes) = serde_json::to_vec(&spec) {
                                frag.spec_json = bytes;
                            }
                        }
                    }
                }
            }

            // Clone operations
            if let Some(source_volume_id) =
                spec.get("clone_source_volume_id").and_then(|v| v.as_str())
            {
                let op_id = format!(
                    "reconcile-volume-clone-{}-from-{}",
                    volume_id, source_volume_id
                );
                if let Err(e) = stord
                    // Checked: a refused clone must keep this fragment's
                    // `clone_source_volume_id` retry marker and log the
                    // failure instead of clearing it on a false success
                    // (#978).
                    .prepare_clone_checked(source_volume_id, volume_id, Some(&op_id))
                    .await
                {
                    warn!(volume_id = %volume_id, source_volume_id = %source_volume_id, error = %e, "clone operation failed");
                } else {
                    info!(volume_id = %volume_id, source_volume_id = %source_volume_id, "clone operation succeeded");
                    let mut cache = self.cache.lock().await;
                    if let Some(frag) = cache.volume_fragments.get_mut(volume_id) {
                        if let Ok(mut spec) =
                            serde_json::from_slice::<serde_json::Value>(&frag.spec_json)
                        {
                            if let Some(obj) = spec.as_object_mut() {
                                obj.remove("clone_source_volume_id");
                            }
                            if let Ok(bytes) = serde_json::to_vec(&spec) {
                                frag.spec_json = bytes;
                            }
                        }
                    }
                }
            }
        }

        Ok(())
    }
}

/// Per-VM volume-and-NIC preparation, factored out so it can run inside the
/// parallel reconcile fan-out without borrowing `&mut self`.
///
/// Takes the cache as an owned `Arc` so it can be cloned cheaply per parallel
/// slot. The stord/nwd clients are passed by `&mut` because each slot owns its
/// own short-lived clients in the parallel section. (The #379 stord-backend
/// arg is the DP5 locator source; bundling it would hide it from the open
/// sites that consume it.)
#[allow(clippy::too_many_arguments)]
async fn prepare_vm_resources(
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
    runtime_dir: &Path,
    stord: &mut StordClient,
    nwd: &mut NwdClient,
    vm_id: &str,
    // The VM desired-state intent whose disks this call opens, when the
    // caller knows it genuinely attached them for the first time. Frozen as
    // the volume's attach generation (#876); a later power op must not move
    // it. Recover/recreate reuse disks that were already attached, and a
    // pre-fix cache may have no recorded per-disk generation, so those
    // callers pass `None`: the VM's current generation is NOT the disk's
    // attach generation, and the monotonic CP upsert would make that
    // plausible-but-wrong value permanent. An unknown generation must stay
    // empty (visible drift).
    attach_generation: Option<&str>,
    vm_spec: &crate::spec::VmSpec,
    operation_id: &str,
    stord_backend: &crate::stord_backend::StordBackendInfo,
    volume_leases: Option<&VolumeLeaseManager>,
) -> Result<(VmConfig, PreparedVolumes), ChvError> {
    // ADR-055 slice 1: resolve and validate CPU placement (including named
    // profile refusal) before any stord/nwd/filesystem side effect, and carry
    // the resolved explicit knobs into the runtime config.
    let cpu_placement = cellhv_core_types::resolve_cpu_placement(
        vm_spec.cpus,
        vm_spec.profile,
        vm_spec.topology.flatten(),
        vm_spec.core_scheduling.flatten(),
    )?;
    // #1252a: derive tap multi_queue from vm_spec.cpus before any stord/nwd
    // side effect; fail closed on an invalid vCPU count.
    let nic_multi_queue = chv_agent_runtime_ch::process::multi_queue_required_for_boot_vcpus(
        vm_spec.cpus,
    )
    .map_err(|reason| ChvError::InvalidArgument {
        field: "cpus".to_string(),
        reason,
    })?;
    // #1252b: normalize/validate every NIC's effective MTU before any
    // stord/nwd side effect; default/1500 canonicalizes to omitted None and
    // invalid values fail closed with nothing opened or attached.
    let nic_mtus = vm_spec
        .nics
        .iter()
        .map(|nic| {
            chv_hypervisor_api::normalize_net_mtu(nic.mtu).map_err(|error| {
                ChvError::InvalidArgument {
                    field: "network.mtu".to_string(),
                    reason: format!("network '{}': {error}", nic.network_id),
                }
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    // #1254: validate an optional virtio-balloon configuration against this
    // VM's configured memory before any stord/nwd/filesystem side effect.
    let balloon = chv_common::balloon::BalloonConfig::validated_option(
        vm_spec.balloon,
        Some(vm_spec.memory_bytes),
    )
    .map_err(|reason| ChvError::InvalidArgument {
        field: "balloon".to_string(),
        reason,
    })?;
    // #1253: resolve/verify v1 boot identity from the node-local managed
    // artifact store before any stord/nwd/filesystem side effect. Failures
    // are typed and never fall back to the other boot mode.
    let resolved_boot = vm_spec.resolve_boot_config(runtime_dir)?;
    let vm_dir = vm_runtime_dir(runtime_dir, vm_id);
    tokio::fs::create_dir_all(&vm_dir)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to create vm dir: {}", e),
        })?;
    use std::os::unix::fs::PermissionsExt;
    let _ = tokio::fs::set_permissions(&vm_dir, std::fs::Permissions::from_mode(0o775)).await;
    if let Ok(Some(group)) = nix::unistd::Group::from_name("chv-stord") {
        let _ = nix::unistd::chown(&vm_dir, None, Some(group.gid));
    }

    // Validate every disk before the first open. A later disk's bad id,
    // locator or export identity is refused while this path still holds
    // nothing, so no earlier session/lease needs unwinding (and none can be
    // stranded if the refusal races a cancellation).
    let open_plans = crate::spec::preflight_disk_opens(
        &vm_spec.disks,
        stord_backend.volume_group(),
        |volume_id| {
            vm_dir
                .join(format!("{}.img", volume_id))
                .to_string_lossy()
                .into_owned()
        },
    )?;

    // #1251: derive every data-disk serial from the durable volume id
    // before any stord side effect, so an unsafe id fails closed without
    // leaving partially attached resources behind.
    let disk_serials: Vec<String> = vm_spec
        .disks
        .iter()
        .map(|disk| chv_hypervisor_api::virtio_blk_serial_for_volume_id(&disk.volume_id))
        .collect::<Result<_, _>>()?;

    let mut disks = Vec::new();
    let mut volume_ids = Vec::new();
    let mut prepared = PreparedVolumes::new();
    prepared.bind(
        cache,
        Some(stord),
        Some(nwd),
        volume_leases,
        vm_id,
        operation_id,
        REASON_VM_DELETE,
    );
    // #876 review: a failed create unwinds the attachment row, which would
    // erase the evidence that these disks predated the attempt. Record them
    // (with any generation already known, empty = unknown) in the dedicated
    // pre-existing-volume marker map first; it survives the unwind (and a
    // restart) without touching the fragment-backed `volume_generations`
    // registry. The retry's first-attach heuristic then still treats the
    // disks as pre-existing, keeps a known generation, and never freezes the
    // VM's newer power-op generation.
    {
        let mut cache_guard = cache.lock().await;
        let pre_existing = cache_guard
            .vm_attachment_state(vm_id)
            .map(|state| state.volume_ids.clone())
            .unwrap_or_default();
        cache_guard.remember_pre_existing_volumes(vm_id, &pre_existing);
    }
    for ((disk, plan), serial) in vm_spec.disks.iter().zip(open_plans).zip(disk_serials) {
        let open_op_id = format!("{}-open-volume-{}", operation_id, disk.volume_id);
        let mut open_options = std::collections::HashMap::new();
        if let Some(size_bytes) = disk.size_bytes {
            open_options.insert("size_bytes".to_string(), size_bytes.to_string());
        }
        if let Some(seed_from) = vm_spec
            .disk_seed_path
            .as_ref()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            open_options.insert("seed_from".to_string(), seed_from.to_string());
        }
        open_options.extend(plan.options);
        let backend_class = plan.backend_class.as_str();
        let locator = plan.locator;
        tracing::info!(
            vm_id = %vm_id,
            volume_id = %disk.volume_id,
            locator = %locator,
            "opening volume via stord"
        );
        // E09: a migration destination's disk is opened standby under a
        // non-writable `handoff_prepare` ticket; every other disk keeps the
        // E07.3 acquire-before-open write path.
        let handoff_prepare = match disk.handoff_prepare() {
            Ok(handoff_prepare) => handoff_prepare,
            Err(error) => {
                prepared
                    .unwind(UnwindContext {
                        stord: Some(stord),
                        nwd: Some(nwd),
                        cache,
                        leases: volume_leases,
                        vm_id,
                        operation_id,
                        reason: REASON_VM_DELETE,
                    })
                    .await;
                return Err(error);
            }
        };
        // E07.3: acquire the CP grant before stord is contacted. A class-`nfs`
        // open without a committed grant is refused here (fail closed). A
        // prepared disk acquires only the destination ticket and opens with
        // no lease at all, so the still-live source is never fenced.
        let lease = if handoff_prepare {
            let manager = match volume_leases {
                Some(manager) => manager,
                None => {
                    prepared
                        .unwind(UnwindContext {
                            stord: Some(stord),
                            nwd: Some(nwd),
                            cache,
                            leases: volume_leases,
                            vm_id,
                            operation_id,
                            reason: REASON_VM_DELETE,
                        })
                        .await;
                    return Err(ChvError::ControlPlaneUnavailable {
                        reason: format!(
                            "class nfs standby open of volume {} requires a volume lease \
                             authority, and none is configured",
                            disk.volume_id
                        ),
                    });
                }
            };
            if let Err(error) = manager
                .acquire_handoff_prepare_with_options(
                    &disk.volume_id,
                    backend_class,
                    &locator,
                    &open_options,
                    &open_op_id,
                )
                .await
            {
                prepared
                    .unwind(UnwindContext {
                        stord: Some(stord),
                        nwd: Some(nwd),
                        cache,
                        leases: volume_leases,
                        vm_id,
                        operation_id,
                        reason: REASON_VM_DELETE,
                    })
                    .await;
                return Err(error);
            }
            prepared.record_prepared(&disk.volume_id, backend_class, &locator);
            None
        } else {
            let granted = match volume_leases {
                Some(manager) => {
                    manager
                        .grant_for_open_with_options(
                            &disk.volume_id,
                            backend_class,
                            &locator,
                            &open_options,
                            &open_op_id,
                            disk.read_only,
                        )
                        .await
                }
                None if backend_class == "nfs" => Err(ChvError::ControlPlaneUnavailable {
                    reason: format!(
                        "class nfs open of volume {} requires a volume lease authority, and none is configured",
                        disk.volume_id
                    ),
                }),
                None => Ok(None),
            };
            let lease = match granted {
                Ok(lease) => lease,
                Err(error) => {
                    // No grant exists for this disk, but earlier disks of the
                    // same VM are already open+attached. The shared unwind
                    // gives them back instead of leaking a session and a
                    // lease behind a refused create.
                    prepared
                        .unwind(UnwindContext {
                            stord: Some(stord),
                            nwd: Some(nwd),
                            cache,
                            leases: volume_leases,
                            vm_id,
                            operation_id,
                            reason: REASON_VM_DELETE,
                        })
                        .await;
                    return Err(error);
                }
            };
            prepared.record_grant(
                &disk.volume_id,
                lease.as_ref().map(|grant| grant.lease_epoch),
                backend_class,
                &locator,
            );
            lease
        };
        let opened = stord
            .open_volume_with_options(
                &disk.volume_id,
                // #379 PR 1 (A1): the class value from the disk spec
                // instead of the inline "local" literal (absent → local).
                backend_class,
                &locator,
                open_options,
                lease,
                handoff_prepare,
                Some(&open_op_id),
            )
            .await;
        let (_volume_id, handle, export_path) = match opened {
            Ok(opened) => {
                if handoff_prepare {
                    if let Some(manager) = volume_leases {
                        manager.note_prepared_open(&disk.volume_id);
                    }
                }
                opened
            }
            Err(error) => {
                // The grant committed but no session was returned. The
                // shared unwind releases it (and any earlier disk's
                // session/lease) before the failure propagates.
                prepared
                    .unwind(UnwindContext {
                        stord: Some(stord),
                        nwd: Some(nwd),
                        cache,
                        leases: volume_leases,
                        vm_id,
                        operation_id,
                        reason: REASON_VM_DELETE,
                    })
                    .await;
                return Err(error);
            }
        };
        prepared.record_open(&disk.volume_id, &handle);
        tracing::info!(
            vm_id = %vm_id,
            volume_id = %disk.volume_id,
            export_path = %export_path,
            "stord returned export path"
        );
        if let Err(e) = stord
            .attach_volume_to_vm(&disk.volume_id, vm_id, &handle, Some(&open_op_id))
            .await
        {
            // The shared unwind detaches/closes every volume this path
            // opened (this one included) and releases a lease only after a
            // confirmed close; a failed close keeps both so a later cleanup
            // can retry (#711 review).
            prepared
                .unwind(UnwindContext {
                    stord: Some(stord),
                    nwd: Some(nwd),
                    cache,
                    leases: volume_leases,
                    vm_id,
                    operation_id,
                    reason: REASON_VM_DELETE,
                })
                .await;
            return Err(e);
        }
        prepared.record_attached(&disk.volume_id);
        if let Some(manager) = volume_leases {
            manager.mark_attached(&disk.volume_id, vm_id);
        }
        // TODO(Sprint 11): Wire set_device_policy when DiskSpec includes device policy configuration.
        disks.push(VmDiskConfig {
            path: PathBuf::from(export_path),
            read_only: disk.read_only,
            id: Some(disk.volume_id.clone()),
            serial: Some(serial),
            // E07.2d: the cached spec is the authority — a reconcile
            // re-attach must not silently switch a migratable nfs disk
            // back to buffered I/O. #961: the declared nfs image type
            // must ride the re-attach too, or stord's qcow2 open is
            // handed to Cloud Hypervisor as Raw.
            image_type: disk.declared_image_type()?.map(str::to_string),
            direct: disk.direct_io(),
            qos: disk.qos,
        });
        volume_ids.push(disk.volume_id.clone());
        let mut cache_guard = cache.lock().await;
        cache_guard
            .volume_handles
            .insert(disk.volume_id.clone(), handle);
        drop(cache_guard);
        prepared.record_cache_handle(&disk.volume_id);
    }

    const DEFAULT_NIC_CIDR: &str = "10.0.0.0/24";
    let mut nics = Vec::new();
    let mut nic_attachments = Vec::new();
    for (nic_index, nic) in vm_spec.nics.iter().enumerate() {
        let nic_mtu = nic_mtus[nic_index];
        let attachment_id = nic.attachment_id.clone().unwrap_or_else(|| {
            cellhv_nodecache_migration::legacy_network_attachment_id(vm_id, &nic.network_id)
        });
        let nic_id =
            chv_agent_runtime_ch::process::network_port_id(&attachment_id, &nic.network_id);
        let nic_op_id = format!("{}-attach-nic-{}", operation_id, nic_id);
        let nic_cidr = if nic.cidr.is_empty() {
            DEFAULT_NIC_CIDR.to_string()
        } else {
            nic.cidr.clone()
        };
        let nic_gateway = nic.gateway.clone();
        let bridge = if nic.network_id == "default" {
            "chvbr0".to_string()
        } else {
            bridge_name_for_network(&nic.network_id)
        };
        let l2 = NetworkL2Spec {
            vlan_id: nic.vlan_id,
            uplink_iface: nic.uplink_iface.clone(),
            l2_segment_id: nic.l2_segment_id.clone(),
            mtu: nic_mtu,
            dhcp_mode: nic.dhcp_mode.clone(),
            migratable: nic.migratable.unwrap_or(false),
            role: nic.role.clone(),
        };
        let l2 = (l2 != NetworkL2Spec::default()).then_some(l2);
        if let Err(e) = nwd
            .ensure_network_topology(
                &nic.network_id,
                &bridge,
                &nic_cidr,
                &nic_gateway,
                l2.as_ref(),
                Some(&nic_op_id),
            )
            .await
        {
            warn!(network_id = %nic.network_id, error = %e, "failed to ensure network topology");
        }
        let nic_result = nwd
            .attach_vm_nic(
                &nic_id,
                vm_id,
                &nic.network_id,
                &nic.mac_address,
                &nic.ip_address,
                "",
                nic_multi_queue,
                Some(&nic_op_id),
            )
            .await;
        let tap_handle = match nic_result {
            Ok(attached) => attached.tap_handle,
            Err(e) => {
                // The shared unwind detaches this path's NICs (none yet), the
                // volumes it attached, closes their sessions and releases their
                // leases only after a confirmed close.
                prepared
                    .unwind(UnwindContext {
                        stord: Some(stord),
                        nwd: Some(nwd),
                        cache,
                        leases: volume_leases,
                        vm_id,
                        operation_id,
                        reason: REASON_VM_DELETE,
                    })
                    .await;
                return Err(e);
            }
        };
        prepared.record_nic(&nic_id, &nic.network_id, &nic.mac_address);
        nics.push(VmNicConfig {
            id: Some(nic_id.clone()),
            network_id: nic.network_id.clone(),
            mac_address: nic.mac_address.clone(),
            ip_address: nic.ip_address.clone(),
            tap_name: tap_handle,
            cidr: nic.cidr.clone(),
            gateway: nic.gateway.clone(),
            mtu: nic_mtu,
        });
        nic_attachments.push(VmNicAttachment {
            nic_id,
            network_id: nic.network_id.clone(),
            mac_address: nic.mac_address.clone(),
        });
    }

    if !volume_ids.is_empty() || !nic_attachments.is_empty() {
        // Record the attachment for every disk, but freeze the intent
        // generation only for disks this call attached for the first time.
        // A disk that predates this call keeps whatever generation it
        // already recorded (possibly none), because the VM's current
        // generation is not that disk's attach generation. Recover/recreate
        // pass `None`: they reuse already-attached disks.
        let mut cache_guard = cache.lock().await;
        match attach_generation {
            Some(generation) => cache_guard.observe_vm_attachment_first_attach_generation(
                vm_id,
                &volume_ids,
                &nic_attachments,
                generation,
            ),
            None => cache_guard.observe_vm_attachment(vm_id, &volume_ids, &nic_attachments),
        }
        drop(cache_guard);
        prepared.record_attachment_observed();
    }

    // G5 vsock device (legacy path): same node-authority semantics as
    // the Core runtime — strictly opt-in, durable monotonic node-scoped
    // CID, device socket under the VM's runtime dir, fail closed. The
    // allocator does blocking I/O (flock cursor); it runs on the
    // blocking pool because this is an async context.
    let vsock = match vm_spec.vsock {
        Some(_) => {
            let runtime_dir = runtime_dir.to_path_buf();
            let vm_dir = vm_dir.clone();
            let prepared_device = tokio::task::spawn_blocking(move || {
                chv_hypervisor_api::prepare_vm_vsock_device(&runtime_dir, &vm_dir)
            })
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("vsock device preparation task failed: {e}"),
            })
            .and_then(|device| {
                device.map_err(|e| ChvError::Internal {
                    reason: format!("vsock device preparation failed: {e}"),
                })
            });
            match prepared_device {
                Ok(device) => Some(device),
                Err(error) => {
                    // The volumes and NICs are already attached; nothing is
                    // handed to the VM, so the shared unwind gives them back.
                    prepared
                        .unwind(UnwindContext {
                            stord: Some(stord),
                            nwd: Some(nwd),
                            cache,
                            leases: volume_leases,
                            vm_id,
                            operation_id,
                            reason: REASON_VM_DELETE,
                        })
                        .await;
                    return Err(error);
                }
            }
        }
        None => None,
    };

    let compute = cellhv_core_types::ComputeSpec::new_with_reservation(
        vm_spec.cpus,
        vm_spec.memory_bytes,
        cpu_placement.topology,
        cpu_placement.core_scheduling,
        vm_spec.max_vcpus,
        vm_spec.max_memory_bytes,
        vm_spec.memory_hotplug_method,
    )?;
    Ok((
        VmConfig {
            max_vcpus: compute.max_vcpus,
            max_memory_bytes: compute.max_memory_bytes,
            memory_hotplug_method: compute.memory_hotplug_method,
            balloon,
            vm_id: vm_id.to_string(),
            cpus: compute.vcpus,
            memory_bytes: compute.memory_bytes,
            topology: compute.topology,
            core_scheduling: compute.core_scheduling,
            kernel_path: resolved_boot.kernel_path,
            firmware_path: resolved_boot.firmware_path,
            disks,
            nics,
            api_socket_path: vm_dir.join("vm.sock"),
            cloud_init_userdata: vm_spec.cloud_init_userdata.clone(),
            hypervisor_overrides: vm_spec.hypervisor_overrides.clone(),
            vsock,
            platform_identity: vm_spec.platform.clone(),
            boot_mode: resolved_boot.boot_mode,
            initramfs_path: resolved_boot.initramfs_path,
            cmdline: resolved_boot.cmdline,
            boot_identity: resolved_boot.boot_identity,
        },
        prepared,
    ))
}

impl Reconciler {
    async fn reconcile_vms(&mut self) -> Result<(), ChvError> {
        // M2.3 fail-closed: never run on an observe-only (core-managed)
        // Reconciler — the Core runtime is the sole provider effector.
        let mutation = self.require_mutation()?;
        let (desired, actual) = {
            let cache = self.cache.lock().await;
            let desired: BTreeSet<String> = cache.vm_fragments.keys().cloned().collect();
            let actual: BTreeSet<String> = self
                .vm_runtime
                .list()
                .await
                .into_iter()
                .map(|r| r.vm_id)
                .collect();
            (desired, actual)
        };

        // Probe stord/nwd connectivity once before fanning out: if either
        // daemon is unreachable, every per-VM future would fail to even
        // connect, so we short-circuit the entire tick. The probe connections
        // are dropped immediately; each parallel slot opens its own.
        match StordClient::connect(&self.stord_socket).await {
            Ok(_) => {}
            Err(e) => {
                warn!(error = %e, "failed to connect to stord, skipping vm reconcile");
                return Ok(());
            }
        };
        match NwdClient::connect(&self.nwd_socket).await {
            Ok(_) => {}
            Err(e) => {
                warn!(error = %e, "failed to connect to nwd, skipping vm reconcile");
                return Ok(());
            }
        };

        let reconcile_tick = self.reconcile_tick;
        let vm_lifecycle_locks = self.vm_lifecycle_locks.clone();

        // ---- CREATE: missing VMs ---------------------------------------
        // Snapshot all per-VM inputs we'll need under a single lock, so the
        // parallel section never re-acquires the cache lock for reads.
        let create_inputs: Vec<CreateInput> = {
            let cache = self.cache.lock().await;
            desired
                .difference(&actual)
                .filter_map(|vm_id| {
                    let fragment = cache.vm_fragments.get(vm_id)?;
                    Some(CreateInput {
                        vm_id: vm_id.clone(),
                        generation: fragment.generation.clone(),
                        spec_raw: fragment.spec_json.clone(),
                    })
                })
                .collect()
        };

        if !create_inputs.is_empty() {
            let cache = self.cache.clone();
            let vm_runtime = self.vm_runtime.clone();
            let stord_socket: Arc<PathBuf> = Arc::new(self.stord_socket.clone());
            let nwd_socket: Arc<PathBuf> = Arc::new(self.nwd_socket.clone());
            let runtime_dir: Arc<PathBuf> = Arc::new(mutation.runtime_dir.clone());
            let stord_backend: Arc<crate::stord_backend::StordBackendInfo> =
                Arc::new(self.stord_backend.clone());
            let volume_leases = self.volume_leases.clone();
            let vm_lifecycle_locks = vm_lifecycle_locks.clone();

            let _: Vec<()> = stream::iter(create_inputs)
                .map(|input| {
                    let cache = cache.clone();
                    let vm_runtime = vm_runtime.clone();
                    let stord_socket = stord_socket.clone();
                    let nwd_socket = nwd_socket.clone();
                    let runtime_dir = runtime_dir.clone();
                    let stord_backend = stord_backend.clone();
                    let volume_leases = volume_leases.clone();
                    let vm_lifecycle_locks = vm_lifecycle_locks.clone();
                    async move {
                        create_one_vm(
                            input,
                            cache,
                            vm_runtime,
                            stord_socket,
                            nwd_socket,
                            runtime_dir,
                            reconcile_tick,
                            stord_backend,
                            volume_leases,
                            vm_lifecycle_locks,
                        )
                        .await
                    }
                })
                .buffer_unordered(VM_RECONCILE_CONCURRENCY)
                .collect()
                .await;
        }

        // ---- DELETE: extra VMs (in actual, not in desired) -------------
        let delete_ids: Vec<String> = actual.difference(&desired).cloned().collect();
        let mut delete_results: Vec<DeleteResult> = Vec::new();
        if !delete_ids.is_empty() {
            let cache = self.cache.clone();
            let vm_runtime = self.vm_runtime.clone();
            let stord_socket: Arc<PathBuf> = Arc::new(self.stord_socket.clone());
            let nwd_socket: Arc<PathBuf> = Arc::new(self.nwd_socket.clone());
            let runtime_dir: Arc<PathBuf> = Arc::new(mutation.runtime_dir.clone());
            let volume_leases = self.volume_leases.clone();
            let vm_lifecycle_locks = vm_lifecycle_locks.clone();

            delete_results = stream::iter(delete_ids)
                .map(|vm_id| {
                    let cache = cache.clone();
                    let vm_runtime = vm_runtime.clone();
                    let stord_socket = stord_socket.clone();
                    let nwd_socket = nwd_socket.clone();
                    let runtime_dir = runtime_dir.clone();
                    let volume_leases = volume_leases.clone();
                    let vm_lifecycle_locks = vm_lifecycle_locks.clone();
                    async move {
                        delete_one_vm(
                            vm_id,
                            cache,
                            vm_runtime,
                            stord_socket,
                            nwd_socket,
                            runtime_dir,
                            volume_leases,
                            vm_lifecycle_locks,
                        )
                        .await
                    }
                })
                .buffer_unordered(VM_RECONCILE_CONCURRENCY)
                .collect()
                .await;
        }

        // Apply the deferred cache mutations from delete loop. Each removal is
        // serialized under the same per-VM lifecycle lock as NMI/transition
        // handlers so a proof cannot be taken between adapter delete and cache
        // removal. Lock order: per-VM lifecycle lock, then cache.
        for r in &delete_results {
            if r.remove_state {
                let _lifecycle_guard = vm_lifecycle_locks.lock(&r.vm_id).await;
                let mut cache = self.cache.lock().await;
                cache.remove_vm_state(&r.vm_id);
            }
        }

        // ---- RECONCILE: existing VMs (in both desired and actual) ------
        let reconcile_inputs: Vec<ReconcileInput> = {
            let cache = self.cache.lock().await;
            desired
                .intersection(&actual)
                .filter_map(|vm_id| {
                    let fragment = cache.vm_fragments.get(vm_id)?;
                    Some(ReconcileInput {
                        vm_id: vm_id.clone(),
                        generation: fragment.generation.clone(),
                        spec_raw: fragment.spec_json.clone(),
                    })
                })
                .collect()
        };

        let mut reconcile_results: Vec<ReconcileResult> = Vec::new();
        if !reconcile_inputs.is_empty() {
            let cache = self.cache.clone();
            let vm_runtime = self.vm_runtime.clone();
            let stord_socket: Arc<PathBuf> = Arc::new(self.stord_socket.clone());
            let nwd_socket: Arc<PathBuf> = Arc::new(self.nwd_socket.clone());
            let runtime_dir: Arc<PathBuf> = Arc::new(mutation.runtime_dir.clone());
            let stord_backend: Arc<crate::stord_backend::StordBackendInfo> =
                Arc::new(self.stord_backend.clone());
            let volume_leases = self.volume_leases.clone();
            let vm_lifecycle_locks = vm_lifecycle_locks.clone();

            reconcile_results = stream::iter(reconcile_inputs)
                .map(|input| {
                    let cache = cache.clone();
                    let vm_runtime = vm_runtime.clone();
                    let stord_socket = stord_socket.clone();
                    let nwd_socket = nwd_socket.clone();
                    let runtime_dir = runtime_dir.clone();
                    let stord_backend = stord_backend.clone();
                    let volume_leases = volume_leases.clone();
                    let vm_lifecycle_locks = vm_lifecycle_locks.clone();
                    async move {
                        reconcile_one_vm(
                            input,
                            cache,
                            vm_runtime,
                            stord_socket,
                            nwd_socket,
                            runtime_dir,
                            reconcile_tick,
                            stord_backend,
                            volume_leases,
                            vm_lifecycle_locks,
                        )
                        .await
                    }
                })
                .buffer_unordered(VM_RECONCILE_CONCURRENCY)
                .collect()
                .await;
        }

        // Apply the deferred cache mutations from the existing-VM loop's
        // "Deleted" branch, serialized per VM under the shared lifecycle lock.
        for r in &reconcile_results {
            if r.remove_fragment || r.remove_state {
                let _lifecycle_guard = vm_lifecycle_locks.lock(&r.vm_id).await;
                let mut cache = self.cache.lock().await;
                if r.remove_fragment {
                    cache.remove_fragment("vm", &r.vm_id);
                }
                if r.remove_state {
                    cache.remove_vm_state(&r.vm_id);
                }
            }
        }

        Ok(())
    }
}

/// Snapshot of per-VM input for the parallel CREATE pass.
struct CreateInput {
    vm_id: String,
    generation: String,
    spec_raw: Vec<u8>,
}

/// Snapshot of per-VM input for the parallel RECONCILE pass over existing VMs.
struct ReconcileInput {
    vm_id: String,
    generation: String,
    spec_raw: Vec<u8>,
}

/// Per-VM cache mutations to apply serially after the parallel DELETE pass.
struct DeleteResult {
    vm_id: String,
    remove_state: bool,
}

/// Per-VM cache mutations to apply serially after the parallel RECONCILE pass.
struct ReconcileResult {
    vm_id: String,
    remove_fragment: bool,
    remove_state: bool,
}

/// The legacy `last_error` value for a create failure.
///
/// Telemetry persists this verbatim, and `redrive_failed_creates` treats the
/// whole string as the stable code and copies it into
/// `operations.error_code`. The boot-artifact refusals therefore record the
/// exact code (matching the #1042 convention); every other `ChvError` keeps
/// its historical Display text. The full detail stays in the `warn!` log.
fn create_failure_last_error(error: &ChvError) -> String {
    match error {
        ChvError::BootArtifactMissingEsp { .. } | ChvError::BootArtifactProbeFailed { .. } => {
            error.error_code().to_string()
        }
        ChvError::Precondition { code, .. } if code.starts_with("BOOT_") => code.clone(),
        _ => error.to_string(),
    }
}

/// #1249: record legacy desired/observed power evidence under the cache lock.
/// `desired = None` preserves the cached desired state (used when the spec is
/// unavailable or only the observation changed); updates are no-ops when the
/// VM has no fragment.
async fn record_power_evidence(
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
    vm_id: &str,
    desired: Option<&str>,
    observed: &str,
) {
    let mut cache = cache.lock().await;
    match desired {
        Some(desired) => cache.update_vm_power_state(vm_id, desired, observed),
        None => cache.update_vm_observed_power_state(vm_id, observed),
    }
}

/// Per-VM CREATE worker. Runs in parallel with up to
/// `VM_RECONCILE_CONCURRENCY-1` peers. Opens its own short-lived stord/nwd
/// clients so it does not contend with sibling slots on a shared connection.
/// (The #379 stord-backend arg is the DP5 locator source for the open sites.)
#[allow(clippy::too_many_arguments)]
async fn create_one_vm(
    input: CreateInput,
    cache: Arc<tokio::sync::Mutex<NodeCache>>,
    vm_runtime: VmRuntime,
    stord_socket: Arc<PathBuf>,
    nwd_socket: Arc<PathBuf>,
    runtime_dir: Arc<PathBuf>,
    reconcile_tick: u64,
    stord_backend: Arc<crate::stord_backend::StordBackendInfo>,
    volume_leases: Option<VolumeLeaseManager>,
    vm_lifecycle_locks: crate::lifecycle_locks::VmLifecycleLocks,
) {
    let CreateInput {
        vm_id,
        generation,
        spec_raw,
    } = input;

    let span = tracing::info_span!("reconcile_create_vm", vm_id = %vm_id);
    let _enter = span.enter();
    // #1249: serialize the entire per-VM create/start transition with legacy
    // NMI proof+adapter and direct lifecycle handlers.
    let _lifecycle_guard = vm_lifecycle_locks.lock(&vm_id).await;

    // D-CL1 rule 3: a VM that lease-loss enforcement paused or stopped must
    // not be created or started by the automatic create pass. This input is a
    // desired VM absent from the runtime (a fresh create, a restart replay, or
    // a reconcile after the VM disappeared); the fence is durable and only an
    // explicit, successful operator StartVm/RebootVm or a delete clears it.
    // Check before any stord/nwd contact so a fenced create provisions
    // nothing.
    if let Some(fence) = cache.lock().await.lease_fence(&vm_id).cloned() {
        log_lease_fenced_skip(&vm_id, &fence);
        return;
    }

    let failures = vm_runtime
        .consecutive_failures_for_generation(&vm_id, &generation)
        .await;
    if should_skip_vm_for_tick(reconcile_tick, failures) {
        log_backoff_skip(&vm_id, failures);
        return;
    }

    let op_id = format!("reconcile-vm-create-{}", vm_id);
    let raw = match std::str::from_utf8(&spec_raw) {
        Ok(r) => r,
        Err(e) => {
            warn!(vm_id = %vm_id, error = %e, "failed to decode vm_fragment spec_json as utf-8");
            record_power_evidence(&cache, &vm_id, None, "failed").await;
            vm_runtime
                .record_failure(vm_id.clone(), generation.clone(), e.to_string())
                .await;
            return;
        }
    };
    let spec = match crate::spec::VmSpec::from_json(raw) {
        Ok(s) => s,
        Err(e) => {
            warn!(vm_id = %vm_id, error = %e, "failed to parse vm_fragment spec_json");
            record_power_evidence(&cache, &vm_id, None, "failed").await;
            vm_runtime
                .record_failure(vm_id.clone(), generation.clone(), e.to_string())
                .await;
            return;
        }
    };

    let mut stord = match StordClient::connect(stord_socket.as_path()).await {
        Ok(c) => c,
        Err(e) => {
            warn!(vm_id = %vm_id, error = %e, "failed to connect to stord for create");
            record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed").await;
            vm_runtime
                .record_failure(vm_id.clone(), generation.clone(), e.to_string())
                .await;
            return;
        }
    };
    let mut nwd = match NwdClient::connect(nwd_socket.as_path()).await {
        Ok(c) => c,
        Err(e) => {
            warn!(vm_id = %vm_id, error = %e, "failed to connect to nwd for create");
            record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed").await;
            vm_runtime
                .record_failure(vm_id.clone(), generation.clone(), e.to_string())
                .await;
            return;
        }
    };

    let (config, prepared) = match prepare_vm_resources(
        &cache,
        runtime_dir.as_path(),
        &mut stord,
        &mut nwd,
        &vm_id,
        Some(&generation),
        &spec,
        &op_id,
        &stord_backend,
        volume_leases.as_ref(),
    )
    .await
    {
        Ok(c) => c,
        Err(e) => {
            warn!(vm_id = %vm_id, error = %e, "failed to prepare vm");
            record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed").await;
            vm_runtime
                .record_failure(vm_id.clone(), generation.clone(), e.to_string())
                .await;
            return;
        }
    };
    if let Err(e) = vm_runtime
        .create_vm(vm_id.clone(), generation.clone(), &config, Some(&op_id))
        .await
    {
        // The VM never took ownership: give the volumes (and their leases)
        // back instead of leaking a session that blocks destroy.
        prepared
            .unwind(UnwindContext {
                stord: Some(&mut stord),
                nwd: Some(&mut nwd),
                cache: &cache,
                leases: volume_leases.as_ref(),
                vm_id: &vm_id,
                operation_id: &op_id,
                reason: REASON_VM_DELETE,
            })
            .await;
        warn!(vm_id = %vm_id, error = %e, "failed to create vm");
        record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed").await;
        vm_runtime
            .record_failure(
                vm_id.clone(),
                generation.clone(),
                create_failure_last_error(&e),
            )
            .await;
        return;
    }
    prepared.commit();
    record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "created").await;
    if spec.desired_state == "Running" {
        // E09 §5.6: a created standby destination or a handed-off source is
        // never booted by the automatic create pass. The VM stays `Created`
        // (it must exist before `receive_migration`); this is not a failure.
        if log_lease_hold_skip(&cache, &vm_id).await {
            return;
        }
        let start_op_id = format!("{}-start", op_id);
        if let Err(e) = vm_runtime.start_vm(&vm_id, Some(&start_op_id)).await {
            // #1036/#1015: the VM and its storage were materialised before the
            // boot failed. Report the typed provenance (the control plane's
            // correction path keys retention on it) and log the real adapter
            // error. A raw `e.to_string()` would look like a generic failure
            // and the control plane would detach the live boot volume.
            warn!(
                vm_id = %vm_id,
                error = %e,
                "failed to start vm after create; retaining the materialised VM and storage for delete"
            );
            record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed").await;
            vm_runtime
                .record_failure(
                    vm_id.clone(),
                    generation.clone(),
                    RuntimeFailure::BootDidNotExecute.code(),
                )
                .await;
        } else {
            record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "running").await;
        }
    }
}

/// Per-VM DELETE worker for VMs that are in actual but not in desired.
/// Returns the cache mutations the caller must apply serially.
#[allow(clippy::too_many_arguments)]
async fn delete_one_vm(
    vm_id: String,
    cache: Arc<tokio::sync::Mutex<NodeCache>>,
    vm_runtime: VmRuntime,
    stord_socket: Arc<PathBuf>,
    nwd_socket: Arc<PathBuf>,
    runtime_dir: Arc<PathBuf>,
    volume_leases: Option<VolumeLeaseManager>,
    vm_lifecycle_locks: crate::lifecycle_locks::VmLifecycleLocks,
) -> DeleteResult {
    let span = tracing::info_span!("reconcile_delete_vm", vm_id = %vm_id);
    let _enter = span.enter();
    let _lifecycle_guard = vm_lifecycle_locks.lock(&vm_id).await;

    let op_id = format!("reconcile-vm-delete-{}", vm_id);
    match vm_runtime.stop_vm(&vm_id, false, Some(&op_id)).await {
        Ok(()) => {
            record_power_evidence(&cache, &vm_id, None, "stopped").await;
        }
        Err(e) => {
            warn!(vm_id = %vm_id, error = %e, "failed to stop vm before delete");
        }
    }
    let cleanup_op_id = format!("reconcile-vm-cleanup-{}", vm_id);
    if let Err(e) = cleanup_vm_resources(
        &cache,
        stord_socket.as_path(),
        nwd_socket.as_path(),
        runtime_dir.as_path(),
        volume_leases.as_ref(),
        &vm_id,
        Some(&cleanup_op_id),
    )
    .await
    {
        warn!(vm_id = %vm_id, error = %e, "cleanup vm failed");
    }
    if let Err(e) = vm_runtime.delete_vm(&vm_id, Some(&op_id)).await {
        warn!(vm_id = %vm_id, error = %e, "failed to delete vm");
        record_power_evidence(&cache, &vm_id, None, "failed").await;
        return DeleteResult {
            vm_id,
            remove_state: false,
        };
    }
    // Mark the deleted VM non-running in the cache before releasing the
    // lifecycle lock; the caller then removes the fragment/state under the
    // same lock. A concurrent NMI therefore either waits for removal or sees
    // the explicit non-running evidence, never stale Running.
    record_power_evidence(&cache, &vm_id, Some("Deleted"), "deleted").await;
    let vm_dir = vm_runtime_dir(runtime_dir.as_path(), &vm_id);
    let _ = tokio::fs::remove_dir_all(&vm_dir).await;
    vm_runtime.clear_failure_count(&vm_id).await;
    DeleteResult {
        vm_id,
        remove_state: true,
    }
}

/// Per-VM RECONCILE worker for VMs that exist in both desired and actual.
/// Drives the start/stop/recover/resize/delete state machine for one VM and
/// returns the cache mutations the caller must apply serially. (The #379
/// stord-backend arg is the DP5 locator source for the re-attach opens.)
#[allow(clippy::too_many_arguments)]
async fn reconcile_one_vm(
    input: ReconcileInput,
    cache: Arc<tokio::sync::Mutex<NodeCache>>,
    vm_runtime: VmRuntime,
    stord_socket: Arc<PathBuf>,
    nwd_socket: Arc<PathBuf>,
    runtime_dir: Arc<PathBuf>,
    reconcile_tick: u64,
    stord_backend: Arc<crate::stord_backend::StordBackendInfo>,
    volume_leases: Option<VolumeLeaseManager>,
    vm_lifecycle_locks: crate::lifecycle_locks::VmLifecycleLocks,
) -> ReconcileResult {
    let ReconcileInput {
        vm_id,
        generation,
        spec_raw,
    } = input;

    let span = tracing::info_span!("reconcile_existing_vm", vm_id = %vm_id);
    let _enter = span.enter();
    // #1249: serialize every per-VM reconcile transition and its cache
    // evidence update with legacy NMI proof+adapter and direct RPCs.
    let _lifecycle_guard = vm_lifecycle_locks.lock(&vm_id).await;

    let mut result = ReconcileResult {
        vm_id: vm_id.clone(),
        remove_fragment: false,
        remove_state: false,
    };

    let failures = vm_runtime
        .consecutive_failures_for_generation(&vm_id, &generation)
        .await;
    if should_skip_vm_for_tick(reconcile_tick, failures) {
        log_backoff_skip(&vm_id, failures);
        return result;
    }
    let raw = match std::str::from_utf8(&spec_raw) {
        Ok(r) => r,
        Err(e) => {
            warn!(vm_id = %vm_id, error = %e, "failed to decode vm_fragment spec_json as utf-8");
            record_power_evidence(&cache, &vm_id, None, "failed").await;
            vm_runtime
                .record_failure(vm_id.clone(), generation.clone(), e.to_string())
                .await;
            return result;
        }
    };
    let spec = match crate::spec::VmSpec::from_json(raw) {
        Ok(s) => s,
        Err(e) => {
            warn!(vm_id = %vm_id, error = %e, "failed to parse vm_fragment spec_json");
            record_power_evidence(&cache, &vm_id, None, "failed").await;
            vm_runtime
                .record_failure(vm_id.clone(), generation.clone(), e.to_string())
                .await;
            return result;
        }
    };
    if let Some(balloon) = spec.balloon {
        if let Err(reason) = balloon.validate_for_memory(spec.memory_bytes) {
            warn!(vm_id = %vm_id, error = %reason, "invalid balloon configuration in desired spec");
            record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed").await;
            vm_runtime
                .record_failure(
                    vm_id.clone(),
                    generation.clone(),
                    format!("INVALID_ARGUMENT: {reason}"),
                )
                .await;
            return result;
        }
    }
    let Some(record) = vm_runtime.get(&vm_id).await else {
        warn!(vm_id = %vm_id, "vm runtime record missing during reconcile");
        record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed").await;
        return result;
    };
    let balloon_identity_matches = match (record.balloon, spec.balloon) {
        (None, None) => true,
        (Some(current), Some(next)) => {
            current.enabled == next.enabled
                && current.deflate_on_oom == next.deflate_on_oom
                && current.free_page_reporting == next.free_page_reporting
        }
        _ => false,
    };
    if !balloon_identity_matches {
        warn!(
            vm_id = %vm_id,
            "virtio-balloon presence/features are create-time immutable; refusing reconcile"
        );
        record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed").await;
        vm_runtime
            .record_failure(
                vm_id.clone(),
                generation.clone(),
                "BALLOON_CONFIG_IMMUTABLE: balloon device presence/features cannot change after create".to_string(),
            )
            .await;
        return result;
    }

    // #1249: keep the cache's legacy power evidence in sync with the runtime
    // record before evaluating transitions. This also backfills pre-#1249
    // caches that have no evidence entry yet, while preserving the
    // desired/observed distinction the NMI gate proves.
    record_power_evidence(
        &cache,
        &vm_id,
        Some(&spec.desired_state),
        &record.runtime_status,
    )
    .await;

    // D-CL1 rule 3: a VM that lease-loss enforcement paused or stopped must
    // never be started again by this loop. The fence is durable (NodeCache)
    // and cleared only by an explicit, successful operator StartVm/RebootVm or
    // a delete — never by reconcile, renewal, recovery, or attach. A fencing
    // record is checked on both start paths below: the normal desired-Running
    // start and the Failed-state re-create, which starts the re-created VM
    // unconditionally.
    let lease_fence = { cache.lock().await.lease_fence(&vm_id).cloned() };

    // Recovery path for VMs stuck in "Failed" state.
    // After `should_skip_vm` has gated us here (meaning we are within retry
    // window), attempt to recover by re-creating the VM from scratch.
    if record.runtime_status == "Failed" {
        if let Some(fence) = &lease_fence {
            log_lease_fenced_skip(&vm_id, fence);
            return result;
        }
        warn!(vm_id = %vm_id, failures = failures, "VM in Failed state, attempting recovery via re-create");
        if let Err(e) = vm_runtime.delete_vm(&vm_id, None).await {
            // Fail closed on anything but NotFound: the delete's
            // liveness gate refuses (retryable Internal) while a live
            // VMM still owns the runtime dir and cannot be proven gone
            // — re-creating on top of it would fork a second VMM onto
            // one disk. NotFound (the VM never ran on this node) is the
            // only error the re-create below may recover from.
            if !matches!(e, ChvError::NotFound { .. }) {
                warn!(vm_id = %vm_id, error = %e, "delete_vm failed during recovery cleanup; deferring the re-create");
                record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed").await;
                vm_runtime
                    .record_failure(vm_id.clone(), generation.clone(), e.to_string())
                    .await;
                return result;
            }
            warn!(vm_id = %vm_id, "delete_vm NotFound during recovery cleanup; proceeding with the re-create");
        }
        let vm_dir = vm_runtime_dir(runtime_dir.as_path(), &vm_id);
        let _ = tokio::fs::remove_file(vm_dir.join("vm.sock")).await;
        // Rotate, never delete: the console log is the only record of
        // what the guest was doing before the recovery (see
        // `rotate_console_log`).
        if let Err(e) = rotate_console_log(&vm_dir).await {
            warn!(vm_id = %vm_id, error = %e, "failed to rotate console.log during recovery cleanup");
        }
        let recover_op_id = format!("reconcile-vm-recover-{}", vm_id);

        let mut stord = match StordClient::connect(stord_socket.as_path()).await {
            Ok(c) => c,
            Err(e) => {
                warn!(vm_id = %vm_id, error = %e, "failed to connect to stord for recovery");
                record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed").await;
                vm_runtime
                    .record_failure(vm_id.clone(), generation.clone(), e.to_string())
                    .await;
                return result;
            }
        };
        let mut nwd = match NwdClient::connect(nwd_socket.as_path()).await {
            Ok(c) => c,
            Err(e) => {
                warn!(vm_id = %vm_id, error = %e, "failed to connect to nwd for recovery");
                record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed").await;
                vm_runtime
                    .record_failure(vm_id.clone(), generation.clone(), e.to_string())
                    .await;
                return result;
            }
        };

        let (config, prepared) = match prepare_vm_resources(
            &cache,
            runtime_dir.as_path(),
            &mut stord,
            &mut nwd,
            &vm_id,
            // Recovery re-opens disks that were already attached; the
            // current VM generation is not their attach generation.
            None,
            &spec,
            &recover_op_id,
            &stord_backend,
            volume_leases.as_ref(),
        )
        .await
        {
            Ok(c) => c,
            Err(e) => {
                warn!(vm_id = %vm_id, error = %e, "failed to prepare vm for recovery");
                record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed").await;
                vm_runtime
                    .record_failure(vm_id.clone(), generation.clone(), e.to_string())
                    .await;
                return result;
            }
        };
        if let Err(e) = vm_runtime
            .create_vm(
                vm_id.clone(),
                generation.clone(),
                &config,
                Some(&recover_op_id),
            )
            .await
        {
            // The VM never took ownership of the recovered resources.
            prepared
                .unwind(UnwindContext {
                    stord: Some(&mut stord),
                    nwd: Some(&mut nwd),
                    cache: &cache,
                    leases: volume_leases.as_ref(),
                    vm_id: &vm_id,
                    operation_id: &recover_op_id,
                    reason: REASON_VM_DELETE,
                })
                .await;
            warn!(vm_id = %vm_id, error = %e, "failed to re-create vm during recovery");
            record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed").await;
            vm_runtime
                .record_failure(
                    vm_id.clone(),
                    generation.clone(),
                    create_failure_last_error(&e),
                )
                .await;
            return result;
        }
        prepared.commit();
        record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "created").await;
        if spec.desired_state == "Running" {
            // E09 §5.6: recovery must not boot a standby destination or a
            // handed-off source. The re-created VM stays `Created`.
            if log_lease_hold_skip(&cache, &vm_id).await {
                return result;
            }
            let start_op_id = format!("{}-start", recover_op_id);
            if let Err(e) = vm_runtime.start_vm(&vm_id, Some(&start_op_id)).await {
                // #1036/#1015: the recovery re-created the VM and re-attached
                // its storage before this boot failed. Report the typed
                // post-materialisation code so the control-plane correction
                // retains the boot volume until a delete drains it.
                warn!(
                    vm_id = %vm_id,
                    error = %e,
                    "failed to start vm after recovery; retaining the materialised VM and storage for delete"
                );
                record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed").await;
                vm_runtime
                    .record_failure(
                        vm_id.clone(),
                        generation.clone(),
                        RuntimeFailure::BootDidNotExecute.code(),
                    )
                    .await;
            } else {
                record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "running").await;
            }
        }
        return result;
    }

    if spec.desired_state == "Running" && record.runtime_status != "Running" {
        if let Some(fence) = &lease_fence {
            log_lease_fenced_skip(&vm_id, fence);
            return result;
        }
        // E09 §5.6: a prepared standby or a handed-off source is never
        // started by the automatic desired-Running path. Do not delete or
        // re-create it; the CP owns the next transition.
        if log_lease_hold_skip(&cache, &vm_id).await {
            return result;
        }
        let op_id = format!("reconcile-vm-start-{}", vm_id);
        if let Err(e) = vm_runtime.start_vm(&vm_id, Some(&op_id)).await {
            let err_str = e.to_string();
            if err_str.contains("No such file or directory")
                || err_str.contains("Connection refused")
                || err_str.contains("not found")
            {
                warn!(vm_id = %vm_id, "CH process dead, re-creating VM");
                if let Err(e) = vm_runtime.delete_vm(&vm_id, Some(&op_id)).await {
                    // Fail closed on anything but NotFound (same
                    // discipline as the Failed-state recovery above):
                    // the delete's liveness gate refusing means a live
                    // VMM still owns the runtime dir — re-creating on
                    // top of it would fork a second VMM onto one disk.
                    if !matches!(e, ChvError::NotFound { .. }) {
                        warn!(vm_id = %vm_id, error = %e, "delete_vm failed during re-creation cleanup; deferring the re-create");
                        record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed")
                            .await;
                        vm_runtime
                            .record_failure(vm_id.clone(), generation.clone(), e.to_string())
                            .await;
                        return result;
                    }
                }
                let vm_dir = vm_runtime_dir(runtime_dir.as_path(), &vm_id);
                let _ = tokio::fs::remove_file(vm_dir.join("vm.sock")).await;
                // Rotate, never delete (see `rotate_console_log`).
                if let Err(e) = rotate_console_log(&vm_dir).await {
                    warn!(vm_id = %vm_id, error = %e, "failed to rotate console.log during re-creation cleanup");
                }
                let recreate_op_id = format!("reconcile-vm-recreate-{}", vm_id);

                let mut stord = match StordClient::connect(stord_socket.as_path()).await {
                    Ok(c) => c,
                    Err(e) => {
                        warn!(vm_id = %vm_id, error = %e, "failed to connect to stord for re-creation");
                        record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed")
                            .await;
                        vm_runtime
                            .record_failure(vm_id.clone(), generation.clone(), e.to_string())
                            .await;
                        return result;
                    }
                };
                let mut nwd = match NwdClient::connect(nwd_socket.as_path()).await {
                    Ok(c) => c,
                    Err(e) => {
                        warn!(vm_id = %vm_id, error = %e, "failed to connect to nwd for re-creation");
                        record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed")
                            .await;
                        vm_runtime
                            .record_failure(vm_id.clone(), generation.clone(), e.to_string())
                            .await;
                        return result;
                    }
                };

                let (config, prepared) = match prepare_vm_resources(
                    &cache,
                    runtime_dir.as_path(),
                    &mut stord,
                    &mut nwd,
                    &vm_id,
                    // Re-creation re-opens disks that were already attached;
                    // the current VM generation is not their attach
                    // generation.
                    None,
                    &spec,
                    &recreate_op_id,
                    &stord_backend,
                    volume_leases.as_ref(),
                )
                .await
                {
                    Ok(c) => c,
                    Err(e) => {
                        warn!(vm_id = %vm_id, error = %e, "failed to prepare vm for re-creation");
                        record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed")
                            .await;
                        vm_runtime
                            .record_failure(vm_id.clone(), generation.clone(), e.to_string())
                            .await;
                        return result;
                    }
                };
                if let Err(e) = vm_runtime
                    .create_vm(
                        vm_id.clone(),
                        generation.clone(),
                        &config,
                        Some(&recreate_op_id),
                    )
                    .await
                {
                    prepared
                        .unwind(UnwindContext {
                            stord: Some(&mut stord),
                            nwd: Some(&mut nwd),
                            cache: &cache,
                            leases: volume_leases.as_ref(),
                            vm_id: &vm_id,
                            operation_id: &recreate_op_id,
                            reason: REASON_VM_DELETE,
                        })
                        .await;
                    warn!(vm_id = %vm_id, error = %e, "failed to re-create vm");
                    record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed")
                        .await;
                    vm_runtime
                        .record_failure(
                            vm_id.clone(),
                            generation.clone(),
                            create_failure_last_error(&e),
                        )
                        .await;
                    return result;
                }
                prepared.commit();
                record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "created").await;
                // E09 §5.6: the hint can appear while the VM was being
                // re-created (the destination acquires its `handoff_prepare`
                // ticket during this exact window). Never boot a re-created
                // standby/handed-off VM.
                if log_lease_hold_skip(&cache, &vm_id).await {
                    return result;
                }
                let start_op_id = format!("{}-start", recreate_op_id);
                if let Err(e) = vm_runtime.start_vm(&vm_id, Some(&start_op_id)).await {
                    // #1036/#1015: same post-materialisation rule as the
                    // create/recovery arms — the re-created VMM and storage
                    // exist, so report the typed code the CP retains on.
                    warn!(
                        vm_id = %vm_id,
                        error = %e,
                        "failed to start re-created vm; retaining the materialised VM and storage for delete"
                    );
                    record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed")
                        .await;
                    vm_runtime
                        .record_failure(
                            vm_id.clone(),
                            generation.clone(),
                            RuntimeFailure::BootDidNotExecute.code(),
                        )
                        .await;
                } else {
                    record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "running")
                        .await;
                }
            } else {
                warn!(vm_id = %vm_id, error = %e, "failed to start vm");
                record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed").await;
                // #1032: a boot-liveness timeout is deterministic and the
                // control plane's create correction keys retention on the
                // exact code. Store it unprefixed; other errors keep their
                // existing text.
                let last_error = match &e {
                    ChvError::BootDidNotExecute { .. } => {
                        RuntimeFailure::BootDidNotExecute.code().to_string()
                    }
                    _ => e.to_string(),
                };
                vm_runtime
                    .record_failure(vm_id.clone(), generation.clone(), last_error)
                    .await;
            }
            return result;
        }
        // Normal legacy start succeeded.
        record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "running").await;
    } else if spec.desired_state == "Stopped" && record.runtime_status == "Running" {
        let op_id = format!("reconcile-vm-stop-{}", vm_id);
        if let Err(e) = vm_runtime.stop_vm(&vm_id, false, Some(&op_id)).await {
            warn!(vm_id = %vm_id, error = %e, "failed to stop vm");
            record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed").await;
            vm_runtime
                .record_failure(vm_id.clone(), generation.clone(), e.to_string())
                .await;
            return result;
        }
        record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "stopped").await;
    } else if spec.desired_state == "Deleted" {
        let op_id = format!("reconcile-vm-delete-{}", vm_id);
        // Stop the VM if it is still running
        if record.runtime_status == "Running" {
            match vm_runtime.stop_vm(&vm_id, true, Some(&op_id)).await {
                Ok(()) => {
                    record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "stopped")
                        .await;
                }
                Err(e) => {
                    warn!(vm_id = %vm_id, error = %e, "failed to stop vm before delete");
                    record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed")
                        .await;
                }
            }
        }
        // Clean up associated resources (volumes, NICs)
        let cleanup_op_id = format!("reconcile-vm-cleanup-{}", vm_id);
        if let Err(e) = cleanup_vm_resources(
            &cache,
            stord_socket.as_path(),
            nwd_socket.as_path(),
            runtime_dir.as_path(),
            volume_leases.as_ref(),
            &vm_id,
            Some(&cleanup_op_id),
        )
        .await
        {
            warn!(vm_id = %vm_id, error = %e, "cleanup vm failed during delete");
        }
        // Remove from runtime
        if let Err(e) = vm_runtime.delete_vm(&vm_id, Some(&op_id)).await {
            warn!(vm_id = %vm_id, error = %e, "failed to delete vm");
            record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed").await;
            vm_runtime
                .record_failure(vm_id.clone(), generation.clone(), e.to_string())
                .await;
            return result;
        }
        // Explicitly mark the VM deleted/non-running before releasing the
        // lifecycle lock; the caller then applies the deferred removal under
        // the same lock, closing the NMI race window.
        record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "deleted").await;
        let vm_dir = vm_runtime_dir(runtime_dir.as_path(), &vm_id);
        let _ = tokio::fs::remove_dir_all(&vm_dir).await;
        vm_runtime.clear_failure_count(&vm_id).await;
        // Defer cache mutation: orchestrator will remove fragment and state
        // under one lock acquisition after the parallel section returns.
        result.remove_fragment = true;
        result.remove_state = true;
        return result;
    }

    // Resize if cpus or memory changed
    if record.cpus != spec.cpus || record.memory_bytes != spec.memory_bytes {
        let op_id = format!("reconcile-vm-resize-{}", vm_id);
        if let Err(e) = vm_runtime
            .resize_vm(
                &vm_id,
                Some(spec.cpus),
                Some(spec.memory_bytes),
                Some(&op_id),
            )
            .await
        {
            warn!(vm_id = %vm_id, error = %e, "failed to resize vm");
            record_power_evidence(&cache, &vm_id, Some(&spec.desired_state), "failed").await;
            vm_runtime
                .record_failure(vm_id.clone(), generation.clone(), e.to_string())
                .await;
            return result;
        }
        // Update stored config so we don't resize every tick
        vm_runtime
            .update_vm_config(&vm_id, spec.cpus, spec.memory_bytes)
            .await;
    }

    // #1254: converge a live balloon target change only while the VMM is
    // Running and the configured device identity already matches. Stopped,
    // Paused, and Created VMs defer to the next boot/respawn; the adapter
    // holds the lifecycle lock, validates bounds/state, and never restarts
    // the VM. A convergence failure is non-destructive and retryable: it must
    // never mark the VM Failed or route it into destructive recovery.
    if record.runtime_status == "Running" {
        if let (Some(desired), Some(current)) = (spec.balloon, record.balloon) {
            // Device presence/features already matched at the identity gate
            // above; the live balloon target size may differ here, or an
            // adopted record whose live target could not be observed remains
            // unverified and must be applied once.
            if current.size_bytes != desired.size_bytes || !record.balloon_target_verified {
                let op_id = format!("reconcile-vm-balloon-{}", vm_id);
                if let Err(e) = vm_runtime
                    .update_vm_balloon_target(&vm_id, desired.size_bytes, Some(&op_id))
                    .await
                {
                    warn!(
                        vm_id = %vm_id,
                        error = %e,
                        "balloon target convergence failed; will retry without failing the VM"
                    );
                }
            }
        }
    }

    result
}

pub(crate) async fn cleanup_vm_resources(
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
    stord_socket: &Path,
    nwd_socket: &Path,
    runtime_dir: &Path,
    volume_leases: Option<&VolumeLeaseManager>,
    vm_id: &str,
    operation_id: Option<&str>,
) -> Result<(), ChvError> {
    let (volumes, raw_nics) = {
        let cache = cache.lock().await;
        let derived_attachments = cache
            .vm_fragments
            .get(vm_id)
            .and_then(|fragment| std::str::from_utf8(&fragment.spec_json).ok())
            .and_then(|raw| crate::spec::VmSpec::from_json(raw).ok())
            .map(|spec| {
                let volume_ids = spec
                    .disks
                    .into_iter()
                    .map(|disk| disk.volume_id)
                    .collect::<Vec<_>>();
                let nics = spec
                    .nics
                    .into_iter()
                    .map(|nic| {
                        let nic_id = match nic.attachment_id {
                            Some(attachment_id) => chv_agent_runtime_ch::process::network_port_id(
                                &attachment_id,
                                &nic.network_id,
                            ),
                            None => cellhv_nodecache_migration::legacy_network_attachment_id(
                                vm_id,
                                &nic.network_id,
                            ),
                        };
                        chv_hypervisor_api::resources::VmNicAttachmentRef {
                            nic_id,
                            network_id: nic.network_id,
                            mac_address: nic.mac_address,
                        }
                    })
                    .collect::<Vec<_>>();
                (volume_ids, nics)
            })
            .unwrap_or_default();

        let volume_ids = cache
            .vm_attachment_state(vm_id)
            .map(|state| state.volume_ids.clone())
            .unwrap_or(derived_attachments.0);
        let nics = cache
            .vm_attachment_state(vm_id)
            .map(|state| {
                state
                    .nics
                    .iter()
                    .map(|nic| {
                        // #792: release the DHCP reservation with the MAC the
                        // attachment recorded. A cache written before the MAC
                        // field existed falls back to the projected VmSpec's
                        // MAC for the same network.
                        let mac_address = if nic.mac_address.is_empty() {
                            derived_attachments
                                .1
                                .iter()
                                .find(|derived| {
                                    derived.network_id == nic.network_id
                                        || crate::cache::nic_ids_same_attachment(
                                            &derived.nic_id,
                                            &nic.nic_id,
                                        )
                                })
                                .map(|derived| derived.mac_address.clone())
                                .unwrap_or_default()
                        } else {
                            nic.mac_address.clone()
                        };
                        chv_hypervisor_api::resources::VmNicAttachmentRef {
                            nic_id: nic.nic_id.clone(),
                            network_id: nic.network_id.clone(),
                            mac_address,
                        }
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_else(|| derived_attachments.1);

        let volumes = volume_ids
            .into_iter()
            .map(|volume_id| {
                let handle = cache.volume_handles.get(&volume_id).cloned();
                (volume_id, handle)
            })
            .collect::<Vec<_>>();

        (volumes, nics)
    };
    let nics =
        crate::resources::resolve_observed_nic_identities(vm_id, Some(runtime_dir), raw_nics)?
            .into_iter()
            .map(|nic| (nic.nic_id, nic.network_id, nic.mac_address))
            .collect::<Vec<_>>();

    let mut first_error: Option<ChvError> = None;

    if !volumes.is_empty() {
        let mut stord = StordClient::connect(stord_socket).await?;
        for (volume_id, cached_handle) in &volumes {
            // #711: the Core create path never records a handle in the
            // cache, so a post-restart delete must recover the session from
            // stord. Detach is idempotent and keyed by (volume, vm); once it
            // clears `vm_id`, close the cached handle (legacy path) and every
            // detached session for the volume. The latter also drains a
            // session left behind by a crash (or failed close) between an
            // earlier detach and close.
            if let Err(e) = stord
                .detach_volume_from_vm(volume_id, vm_id, false, operation_id)
                .await
            {
                tracing::warn!(volume_id = %volume_id, vm_id = %vm_id, error = %e, "cleanup: detach_volume failed, continuing");
                if first_error.is_none() {
                    first_error = Some(e);
                }
                continue;
            }
            // The detach is confirmed, so this process may no longer claim
            // `(vm, volume)` is attached even if the close below fails.
            if let Some(manager) = volume_leases {
                manager.mark_detached(volume_id, vm_id);
            }
            let mut sessions_closed = true;
            if let Some(handle) = cached_handle {
                if let Err(e) = stord.close_volume(volume_id, handle, operation_id).await {
                    tracing::warn!(volume_id = %volume_id, error = %e, "cleanup: close_volume failed, continuing");
                    if first_error.is_none() {
                        first_error = Some(e);
                    }
                    sessions_closed = false;
                }
            }
            if let Err(e) = stord
                .close_detached_volume_sessions(volume_id, operation_id)
                .await
            {
                tracing::warn!(volume_id = %volume_id, error = %e, "cleanup: close_detached_volume_sessions failed, continuing");
                if first_error.is_none() {
                    first_error = Some(e);
                }
                sessions_closed = false;
            }
            // E07.3: every session for the volume is closed above, so this
            // node's write authority ends. Release the CP row first and the
            // export witness second. A release failure is logged (and the
            // hint kept) but must not fail the cleanup: leaving the volume
            // leased is safer than blocking a stop/delete. A failed close
            // keeps the lease too — the session may still hold the export.
            if sessions_closed {
                if let Some(manager) = volume_leases {
                    if let Err(error) = manager.release(volume_id, REASON_VM_DELETE).await {
                        tracing::warn!(
                            volume_id = %volume_id,
                            vm_id = %vm_id,
                            error = %error,
                            "cleanup: volume lease release failed, continuing"
                        );
                    }
                }
            }
        }
    }

    if !nics.is_empty() {
        let mut nwd = NwdClient::connect(nwd_socket).await?;
        for (nic_id, network_id, mac_address) in &nics {
            if let Err(e) = nwd
                .detach_vm_nic(nic_id, vm_id, network_id, mac_address, operation_id)
                .await
            {
                tracing::warn!(nic_id = %nic_id, vm_id = %vm_id, error = %e, "cleanup: detach_nic failed, continuing");
                if first_error.is_none() {
                    first_error = Some(e);
                }
            }
        }
    }

    let mut cache = cache.lock().await;
    for (volume_id, _) in volumes {
        cache.volume_handles.remove(&volume_id);
    }
    cache.vm_attachments.remove(vm_id);

    match first_error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// #368 P1: merge the Core journal's latest-create states into the
/// telemetry report set (see `Reconciler::reported_vms` for why the
/// fragment projection alone reports a terminally-failed create as its
/// DESIRED state — or not at all).
///
/// - a VM whose latest create is terminally `failed` (or `unsupported`)
///   reports `runtime_status = "Failed"` with the journal's public-safe
///   failure code as `last_error` — the phantom becomes visible, and the
///   control plane's re-drive pass keys on exactly this signal;
/// - a VM whose latest create is incomplete (`accepted`/`running`, the
///   in-flight and inspect-required shapes) reports `runtime_status =
///   "Pending"` instead of the desired-state phantom, so the control
///   plane gates further re-drives on the in-flight create;
/// - a terminally-failed create for a VM with NO fragment (the common
///   case: the projection only follows Succeeded outcomes) is APPENDED as
///   a synthetic record — observed generation "0" (nothing converged).
///
/// VMs whose latest create succeeded (or that have no journaled create)
/// keep the fragment-derived report unchanged.
pub fn apply_core_create_states(
    reported: Vec<crate::vm_runtime::VmRecord>,
    latest: Vec<(
        cellhv_core_types::VmId,
        Option<cellhv_core_operations::LatestCreateState>,
    )>,
) -> Vec<crate::vm_runtime::VmRecord> {
    use cellhv_core_types::OperationStatus;
    use std::collections::HashMap;

    let latest: HashMap<String, cellhv_core_operations::LatestCreateState> = latest
        .into_iter()
        .filter_map(|(vm_id, state)| state.map(|state| (vm_id.as_str().to_owned(), state)))
        .collect();
    let mut merged = Vec::with_capacity(reported.len() + latest.len());
    let mut seen = std::collections::HashSet::new();
    for mut record in reported {
        seen.insert(record.vm_id.clone());
        if let Some(state) = latest.get(&record.vm_id) {
            match state.status {
                OperationStatus::Failed | OperationStatus::Unsupported => {
                    record.runtime_status = "Failed".to_owned();
                    record.last_error = Some(
                        state
                            .error_code
                            .clone()
                            .unwrap_or_else(|| "CREATE_FAILED".to_owned()),
                    );
                }
                OperationStatus::Accepted | OperationStatus::Running => {
                    record.runtime_status = "Pending".to_owned();
                }
                OperationStatus::Succeeded => {}
            }
        }
        merged.push(record);
    }
    for (vm_id, state) in latest {
        if seen.contains(&vm_id) {
            continue;
        }
        if !matches!(
            state.status,
            OperationStatus::Failed | OperationStatus::Unsupported
        ) {
            continue;
        }
        merged.push(crate::vm_runtime::VmRecord {
            vm_id,
            observed_generation: "0".to_owned(),
            runtime_status: "Failed".to_owned(),
            health_status: "Unknown".to_owned(),
            last_error: Some(
                state
                    .error_code
                    .clone()
                    .unwrap_or_else(|| "CREATE_FAILED".to_owned()),
            ),
            consecutive_failures: 0,
            cpus: 0,
            memory_bytes: 0,
            balloon: None,
            balloon_target_verified: false,
        });
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::PendingControlPlaneMessageKind;
    use std::collections::HashMap;
    use std::time::Duration;

    fn test_cache() -> NodeCache {
        use crate::cache::DesiredStateFragment;
        NodeCache {
            node_state: "TenantReady".to_string(),
            vm_fragments: {
                let mut m = HashMap::new();
                m.insert("vm-1".to_string(), DesiredStateFragment {
                    id: "vm-1".to_string(),
                    kind: "vm".to_string(),
                    generation: "1".to_string(),
                    spec_json: br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-1"}],"nics":[{"network_id":"net-1","mac_address":"00:00:00:00:00:01","ip_address":"10.0.0.2"}]}"#.to_vec(),
                    policy_json: vec![],
                    updated_at: "2024-01-01T00:00:00Z".to_string(),
                    updated_by: "cp".to_string(),
                });
                m
            },
            ..Default::default()
        }
    }

    fn empty_cache() -> NodeCache {
        NodeCache {
            node_state: "TenantReady".to_string(),
            ..Default::default()
        }
    }

    /// E07.3: a class-`nfs` reconcile test needs a lease authority that
    /// grants epoch 1 without a live control plane, plus an observable log of
    /// the CP releases it accepted. The witness still uses the test's stord
    /// socket, so witness release behavior stays real.
    #[derive(Default)]
    struct TestLeaseLog {
        cp_releases: std::sync::Mutex<Vec<(String, u64, String)>>,
        /// CP acquires, so a repair test can prove no second grant was taken.
        cp_acquires: std::sync::Mutex<Vec<(String, u64)>>,
    }

    fn test_volume_leases(stord_socket: PathBuf) -> VolumeLeaseManager {
        test_volume_leases_recording(
            stord_socket,
            Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1"))),
        )
        .0
    }

    fn test_volume_leases_recording(
        stord_socket: PathBuf,
        cache: Arc<tokio::sync::Mutex<NodeCache>>,
    ) -> (VolumeLeaseManager, Arc<TestLeaseLog>) {
        struct Granting {
            log: Arc<TestLeaseLog>,
        }

        #[async_trait::async_trait]
        impl crate::volume_lease_client::VolumeLeaseAuthority for Granting {
            async fn acquire(
                &self,
                node_id: &str,
                volume_id: &str,
                operation_id: &str,
                purpose: control_plane_node_api::control_plane_node_api::VolumeLeasePurpose,
            ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError>
            {
                use control_plane_node_api::control_plane_node_api::{
                    VolumeLeasePurpose, VolumeLeaseState,
                };
                let handoff = purpose == VolumeLeasePurpose::HandoffPrepare;
                self.log
                    .cp_acquires
                    .lock()
                    .unwrap()
                    .push((volume_id.to_string(), if handoff { 2 } else { 1 }));
                Ok(
                    control_plane_node_api::control_plane_node_api::VolumeLease {
                        volume_id: volume_id.to_string(),
                        // A prepared ticket leaves write ownership with the
                        // still-live source and names this node only as the
                        // handoff destination.
                        owner_node_id: if handoff {
                            "node-source".to_string()
                        } else {
                            node_id.to_string()
                        },
                        epoch: 1,
                        state: if handoff {
                            VolumeLeaseState::HandoffPrepared as i32
                        } else {
                            VolumeLeaseState::Held as i32
                        },
                        operation_id: operation_id.to_string(),
                        purpose: purpose as i32,
                        acquired_unix_ms: 1,
                        renewed_unix_ms: 1,
                        expires_unix_ms: 1_700_000_030_000,
                        handoff_destination_node_id: handoff.then(|| node_id.to_string()),
                        handoff_epoch: handoff.then_some(2),
                        violation_reason: None,
                    },
                )
            }

            async fn renew(
                &self,
                node_id: &str,
                volume_id: &str,
                epoch: u64,
            ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError>
            {
                Ok(control_plane_node_api::control_plane_node_api::VolumeLease {
                    volume_id: volume_id.to_string(),
                    owner_node_id: node_id.to_string(),
                    epoch,
                    state: control_plane_node_api::control_plane_node_api::VolumeLeaseState::Held
                        as i32,
                    operation_id: "op".to_string(),
                    purpose:
                        control_plane_node_api::control_plane_node_api::VolumeLeasePurpose::Write
                            as i32,
                    acquired_unix_ms: 1,
                    renewed_unix_ms: 1,
                    expires_unix_ms: 1_700_000_030_000,
                    handoff_destination_node_id: None,
                    handoff_epoch: None,
                    violation_reason: None,
                })
            }

            async fn release(
                &self,
                _node_id: &str,
                volume_id: &str,
                epoch: u64,
                reason: &str,
            ) -> Result<(), ChvError> {
                self.log.cp_releases.lock().unwrap().push((
                    volume_id.to_string(),
                    epoch,
                    reason.to_string(),
                ));
                Ok(())
            }

            async fn get(
                &self,
                _volume_id: &str,
            ) -> Result<Option<control_plane_node_api::control_plane_node_api::VolumeLease>, ChvError>
            {
                Ok(None)
            }

            async fn report_volume_lease_violation(
                &self,
                _node_id: &str,
                _volume_id: &str,
                _epoch: u64,
                _kind: &str,
                _reason: &str,
            ) -> Result<bool, ChvError> {
                Ok(true)
            }
        }

        let log = Arc::new(TestLeaseLog::default());
        (
            VolumeLeaseManager::new(
                Arc::new(Granting { log: log.clone() }),
                Arc::new(crate::volume_lease_client::StordLeaseWitness::new(
                    stord_socket,
                )),
                "node-1",
                cache,
                None,
            ),
            log,
        )
    }

    /// Like [`test_cache`] but vm-1 carries two disks — one with an
    /// explicit `backend_class` (#379 PR 1) and one without — so the
    /// class-threading tests can pin both the spec value and the
    /// absent-field default in one drive.
    fn class_test_cache() -> NodeCache {
        use crate::cache::DesiredStateFragment;
        NodeCache {
            node_state: "TenantReady".to_string(),
            vm_fragments: {
                let mut m = HashMap::new();
                m.insert("vm-1".to_string(), DesiredStateFragment {
                    id: "vm-1".to_string(),
                    kind: "vm".to_string(),
                    generation: "1".to_string(),
                    spec_json: br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-1","backend_class":"lvm"},{"volume_id":"vol-2"}],"nics":[{"network_id":"net-1","mac_address":"00:00:00:00:00:01","ip_address":"10.0.0.2"}]}"#.to_vec(),
                    policy_json: vec![],
                    updated_at: "2024-01-01T00:00:00Z".to_string(),
                    updated_by: "cp".to_string(),
                });
                m
            },
            ..Default::default()
        }
    }

    /// #876 review: a pre-fix cache shape used by the attach-generation
    /// tests — disks recorded in `vm_attachments` with no per-disk
    /// generation, and a later power op advancing the VM intent.
    fn pre_fix_attachment_cache_with_power_op(generation: &str) -> NodeCache {
        pre_fix_attachment_cache_with_disk_generations(generation, &[])
    }

    /// As [`pre_fix_attachment_cache_with_power_op`], but with the listed
    /// per-attachment disk generations known (e.g. `1` from volume creation).
    fn pre_fix_attachment_cache_with_disk_generations(
        generation: &str,
        known: &[(&str, &str)],
    ) -> NodeCache {
        let mut cache = class_test_cache();
        cache
            .vm_fragments
            .get_mut("vm-1")
            .expect("vm fragment")
            .generation = generation.to_string();
        cache
            .vm_generations
            .insert("vm-1".to_string(), generation.to_string());
        cache.vm_attachments.insert(
            "vm-1".to_string(),
            crate::cache::VmAttachmentState {
                volume_ids: vec!["vol-1".to_string(), "vol-2".to_string()],
                volume_generations: known
                    .iter()
                    .map(|(volume_id, generation)| (volume_id.to_string(), generation.to_string()))
                    .collect(),
                nics: Vec::new(),
            },
        );
        cache
    }

    fn assert_pre_existing_disks_report(cache: &NodeCache, expected: &str) {
        let reports = crate::telemetry::volume_states_for_tick(
            &cache.volume_handles,
            &cache.volume_generations,
            &cache.vm_attachments,
        );
        for volume_id in ["vol-1", "vol-2"] {
            assert_eq!(
                reports
                    .get(volume_id)
                    .map(|s| s.observed_generation.as_str()),
                Some(expected),
                "the tick must report {expected:?} for {volume_id}"
            );
        }
    }

    fn assert_pre_existing_disks_report_empty(cache: &NodeCache) {
        assert_pre_existing_disks_report(cache, "");
    }

    #[tokio::test]
    async fn reconciler_skips_when_not_tenant_ready() {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = test_cache();
        cache.node_state = "Bootstrapping".to_string();
        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            PathBuf::from("/tmp/fake-stord.sock"),
            PathBuf::from("/tmp/fake-nwd.sock"),
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        assert!(rec.run_once().await.is_ok());
    }

    #[tokio::test]
    async fn observe_only_reconciler_converges_nothing_and_stays_tenant_ready() {
        // test_cache() carries a VM fragment while both daemons are pointed at
        // unreachable sockets. A LEGACY reconciler would fail reconcile_vms and
        // the tick would go Degraded; an OBSERVE-ONLY (core-managed, M2.3)
        // Reconciler has no provider-mutation surface and its TenantReady arm
        // converges nothing — it must stay healthy TenantReady forever.
        let cache = Arc::new(tokio::sync::Mutex::new(test_cache()));
        let mut rec = Reconciler::new_observe_only(
            cache.clone(),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            PathBuf::from("/tmp/fake-stord.sock"),
            PathBuf::from("/tmp/fake-nwd.sock"),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        // Four ticks with unreachable daemon sockets: a mutation-capable
        // reconciler fails each tick and hits the >=3-tick degraded threshold to
        // flip to Degraded; the observe-only Reconciler has no mutation paths,
        // so every tick must stay healthy TenantReady. This discriminates the
        // structural gate instead of passing vacuously.
        for _ in 0..4 {
            assert!(rec.run_once().await.is_ok());
            assert_eq!(rec.current_state().await, NodeState::TenantReady);
        }
        // The observe-only Reconciler must leave the VM axis untouched:
        // reconcile_vms (which would otherwise act on the vm-1 fragment) can
        // never run, so the fragment is unchanged — no removal, no rewrite.
        let cache = cache.lock().await;
        let frag = cache.get_fragment("vm", "vm-1");
        assert!(frag.is_some());
        assert_eq!(frag.unwrap().updated_by, "cp");
    }

    #[tokio::test]
    async fn observe_only_reconciler_rejects_direct_provider_mutation_calls() {
        // M2.3 defense in depth: even a direct call to a legacy mutation method
        // on an observe-only (core-managed) Reconciler must fail closed at its
        // FIRST STATEMENT — before it can open any stord/nwd connection or
        // touch the cache VM axis. We assert the exact fail-closed error for
        // every method so the test proves the gate itself, not merely that a
        // dead socket produced an error.
        let gate_got: fn(chv_errors::ChvError) -> () = |err| {
            assert!(
                matches!(err, chv_errors::ChvError::Internal { ref reason, .. }
                    if reason.contains("observe-only Reconciler")),
                "expected the observe-only fail-closed gate, got: {err:?}"
            );
        };
        let cache = Arc::new(tokio::sync::Mutex::new(test_cache()));
        let mut rec = Reconciler::new_observe_only(
            cache.clone(),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            PathBuf::from("/tmp/fake-stord.sock"),
            PathBuf::from("/tmp/fake-nwd.sock"),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        gate_got(rec.reconcile_vms().await.unwrap_err());
        gate_got(rec.reconcile_networks().await.unwrap_err());
        gate_got(rec.reconcile_volumes().await.unwrap_err());
        // Nothing was touched: reconcile_vms on LEGACY would (equivalently
        // given a reachable stord/nwd) act on the vm-1 fragment; observe-only
        // must leave it byte-identical.
        let cache = cache.lock().await;
        let frag = cache.get_fragment("vm", "vm-1").unwrap();
        assert_eq!(frag.updated_by, "cp");
    }

    #[tokio::test]
    async fn observe_only_drain_blocks_on_desired_running_fragment() {
        // test_cache's vm-1 fragment omits desired_state, which defaults to
        // Running: the Core projection is the drain-blocking set. The
        // observe-only Reconciler must hold the node in Draining (fail
        // closed) and must not enqueue migration events — the Core runtime
        // is the sole effector and re-homing is the control plane's call.
        let cache = Arc::new(tokio::sync::Mutex::new(test_cache()));
        {
            let mut c = cache.lock().await;
            c.transition_node_state(NodeState::Draining).unwrap();
        }
        let mut rec = Reconciler::new_observe_only(
            cache.clone(),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            PathBuf::from("/tmp/fake-stord.sock"),
            PathBuf::from("/tmp/fake-nwd.sock"),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        for _ in 0..2 {
            assert!(rec.run_once().await.is_ok());
            assert_eq!(rec.current_state().await, NodeState::Draining);
        }
        let cache = cache.lock().await;
        // The blocked drain surfaces exactly one control-plane alert (first
        // blocked tick); the unchanged second tick must not spam, and no
        // migration events may ever be requested.
        assert_eq!(
            cache.pending_control_plane.len(),
            1,
            "exactly one drain-blocked alert, no migration events"
        );
        let message = &cache.pending_control_plane[0];
        assert_eq!(message.kind, PendingControlPlaneMessageKind::PublishAlert);
        let alert = message.decode_alert().unwrap();
        assert_eq!(alert.alert_type, "drain_blocked");
        assert_eq!(alert.severity, "Warning");
        assert!(alert.summary.contains("desired-Running"));
    }

    #[tokio::test]
    async fn observe_only_drain_blocks_on_undecodable_fragment() {
        // Fail-closed pin: a fragment whose desired state cannot be decoded
        // blocks the drain. Under the previous filter (only a decoded
        // desired-Running fragment blocks) this corrupt fragment would be
        // silently evacuated and the node would enter Maintenance while the
        // VM's desired state is unknown.
        let mut cache = test_cache();
        cache.vm_fragments.get_mut("vm-1").unwrap().spec_json = b"not-json{\xff".to_vec();
        let cache = Arc::new(tokio::sync::Mutex::new(cache));
        {
            let mut c = cache.lock().await;
            c.transition_node_state(NodeState::Draining).unwrap();
        }
        let mut rec = Reconciler::new_observe_only(
            cache.clone(),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            PathBuf::from("/tmp/fake-stord.sock"),
            PathBuf::from("/tmp/fake-nwd.sock"),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        for _ in 0..2 {
            assert!(rec.run_once().await.is_ok());
            assert_eq!(rec.current_state().await, NodeState::Draining);
        }
        let cache = cache.lock().await;
        // Undecodable fragments block the drain (fail closed) and surface
        // the same single drain-blocked alert.
        assert_eq!(cache.pending_control_plane.len(), 1);
        assert_eq!(
            cache.pending_control_plane[0].kind,
            PendingControlPlaneMessageKind::PublishAlert
        );
    }

    #[tokio::test]
    async fn observe_only_drain_completes_when_no_desired_running_vms() {
        // With every fragment desired-Stopped there is nothing to evacuate:
        // the drain gate must complete to Maintenance on cache evidence
        // alone (VmRuntime is never populated in observe-only mode).
        let mut cache = test_cache();
        cache
            .vm_fragments
            .get_mut("vm-1")
            .unwrap()
            .spec_json = br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[],"desired_state":"Stopped"}"#.to_vec();
        let cache = Arc::new(tokio::sync::Mutex::new(cache));
        {
            let mut c = cache.lock().await;
            c.transition_node_state(NodeState::Draining).unwrap();
        }
        let mut rec = Reconciler::new_observe_only(
            cache.clone(),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            PathBuf::from("/tmp/fake-stord.sock"),
            PathBuf::from("/tmp/fake-nwd.sock"),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        assert!(rec.run_once().await.is_ok());
        assert_eq!(rec.current_state().await, NodeState::Maintenance);
        // A completing drain raises no alert and requests no migrations.
        let cache = cache.lock().await;
        assert!(cache.pending_control_plane.is_empty());
    }

    #[tokio::test]
    async fn reported_vms_derive_from_fragments_in_observe_only_mode() {
        // Observe-only telemetry reports the Core projection's fragments
        // (desired state as runtime_status — documented residual); legacy
        // mode reports the VmRuntime records its reconcile loop maintains.
        let cache = Arc::new(tokio::sync::Mutex::new(test_cache()));
        let rec = Reconciler::new_observe_only(
            cache.clone(),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            PathBuf::from("/tmp/fake-stord.sock"),
            PathBuf::from("/tmp/fake-nwd.sock"),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        let vms = rec.reported_vms().await;
        assert_eq!(vms.len(), 1);
        assert_eq!(vms[0].vm_id, "vm-1");
        assert_eq!(vms[0].runtime_status, "Running");
        assert_eq!(vms[0].observed_generation, "1");
        assert_eq!(vms[0].cpus, 1);
        assert_eq!(vms[0].memory_bytes, 1024);
        assert!(vms[0].last_error.is_none());

        let dir = tempfile::tempdir().unwrap();
        let mut legacy_cache = test_cache();
        legacy_cache.node_state = "Bootstrapping".to_string();
        let legacy = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(legacy_cache)),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            PathBuf::from("/tmp/fake-stord.sock"),
            PathBuf::from("/tmp/fake-nwd.sock"),
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        // The legacy VmRuntime map starts empty (populated only by its own
        // reconcile loop), so the legacy arm reports nothing here.
        assert!(legacy.reported_vms().await.is_empty());
    }

    /// #1070: a retired authority-unknown fragment must disappear from the
    /// telemetry report set so the control plane stops answering NotFound.
    #[tokio::test]
    async fn reported_vms_excludes_retired_fragments() {
        let mut cache = test_cache();
        cache
            .vm_generations
            .insert("vm-1".to_string(), "1".to_string());
        let retired = cache
            .retire_vm_fragment("vm-1", "authority_unknown", 1)
            .expect("the test cache has a vm-1 fragment");
        assert_eq!(retired.generation, "1");

        let rec = Reconciler::new_observe_only(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            PathBuf::from("/tmp/fake-stord.sock"),
            PathBuf::from("/tmp/fake-nwd.sock"),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        assert!(
            rec.reported_vms().await.is_empty(),
            "a retired fragment must not be re-reported every telemetry tick"
        );
    }

    #[tokio::test]
    async fn reconciler_advances_from_discovered_to_bootstrapping() {
        let dir = tempfile::tempdir().unwrap();
        let cache = NodeCache {
            node_state: "Discovered".to_string(),
            ..Default::default()
        };
        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            PathBuf::from("/tmp/fake-stord-discovered.sock"),
            PathBuf::from("/tmp/fake-nwd-discovered.sock"),
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        assert!(rec.run_once().await.is_ok());
        assert_eq!(rec.current_state().await, NodeState::Bootstrapping);
    }

    #[tokio::test]
    async fn reconciler_uses_latest_cached_node_state() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(tokio::sync::Mutex::new(test_cache()));
        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(mock.clone()),
            PathBuf::from("/tmp/fake-stord.sock"),
            PathBuf::from("/tmp/fake-nwd.sock"),
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;

        {
            let mut cache = cache.lock().await;
            cache.transition_node_state(NodeState::Draining).unwrap();
        }

        assert!(rec.run_once().await.is_ok());
        assert!(mock.vms.lock().unwrap().is_empty());
    }

    // ------------------------------------------------------------------
    // Mock gRPC servers for stord/nwd (used by reconciler_creates_missing_vm)
    // ------------------------------------------------------------------
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;
    use chv_stord_api::chv_stord_api::storage_service_server::StorageService;
    use tonic::{Request, Response, Status};

    #[allow(clippy::result_large_err)]
    fn stord_operation_id(
        meta: Option<chv_stord_api::chv_stord_api::Meta>,
    ) -> Result<String, Status> {
        let operation_id = meta.map(|m| m.operation_id).unwrap_or_default();
        if operation_id.is_empty() {
            Err(Status::invalid_argument("missing operation_id"))
        } else {
            Ok(operation_id)
        }
    }

    #[allow(clippy::result_large_err)]
    fn nwd_operation_id(meta: Option<chv_nwd_api::chv_nwd_api::Meta>) -> Result<String, Status> {
        let operation_id = meta.map(|m| m.operation_id).unwrap_or_default();
        if operation_id.is_empty() {
            Err(Status::invalid_argument("missing operation_id"))
        } else {
            Ok(operation_id)
        }
    }

    /// Shared log of the `open_volume` RPCs the mock stord received:
    /// `(volume_id, backend_class)` per call, in call order — so tests can
    /// pin the backend class the agent threads into its opens (#379 PR 1).
    #[derive(Clone, Default)]
    struct StordOpenLog {
        opens: Arc<std::sync::Mutex<Vec<(String, String, String)>>>,
        /// E07.2b: the options the agent threaded into each open.
        open_options: Arc<std::sync::Mutex<Vec<std::collections::HashMap<String, String>>>>,
        /// #711 review: closes the agent issued, so a test can pin that a
        /// failed attach unwinds the session it just opened.
        closes: Arc<std::sync::Mutex<Vec<(String, String)>>>,
        /// Unwind coverage: detaches the agent issued, as
        /// `(volume_id, vm_id)`.
        detaches: Arc<std::sync::Mutex<Vec<(String, String)>>>,
        /// Attaches the agent issued, as `(volume_id, vm_id, handle)`, so a
        /// test can prove an attachment repair reused the cached session
        /// instead of opening a second one.
        attaches: Arc<std::sync::Mutex<Vec<(String, String, String)>>>,
        /// Handles whose attach answers the in-band `NOT_FOUND` stord returns
        /// for a missing/stale session, so the stale-handle branch is
        /// exercised through the real `check_stord_result` mapping.
        stale_handles: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
        fail_attach: Arc<std::sync::atomic::AtomicBool>,
        /// When set, `open_volume` for this volume id answers RPC-OK with an
        /// in-band error, modelling a backend open failure after the CP grant
        /// committed.
        fail_open: Arc<std::sync::Mutex<Option<String>>>,
        /// When true, `close_volume` answers an in-band error, so a test can
        /// pin that authority is not released without a confirmed close.
        fail_close: Arc<std::sync::atomic::AtomicBool>,
        /// #978: when set, `prepare_clone` answers RPC-OK with this in-band
        /// `(error_code, human_summary)` refusal, so a test can pin that the
        /// fragment's `clone_source_volume_id` retry marker survives.
        clone_refusal: Arc<std::sync::Mutex<Option<(String, String)>>>,
        /// #980: same shape for `restore_snapshot`, so a test can pin that a
        /// refused rollback keeps `snapshot_op`/`snapshot_name`.
        restore_snapshot_refusal: Arc<std::sync::Mutex<Option<(String, String)>>>,
        /// #980: same shape for `delete_snapshot`.
        delete_snapshot_refusal: Arc<std::sync::Mutex<Option<(String, String)>>>,
    }

    struct MockStordOk {
        opens: StordOpenLog,
    }
    #[tonic::async_trait]
    impl StorageService for MockStordOk {
        // E08: the offline copy RPCs are not exercised by these mocks; the
        // agent carrier has its own suite.
        async fn copy_volume(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::CopyVolumeRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::CopyVolumeResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn get_volume_copy_status(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::GetVolumeCopyStatusRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::GetVolumeCopyStatusResponse>, Status>
        {
            Err(Status::unimplemented(""))
        }

        async fn cancel_volume_copy(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::CancelVolumeCopyRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn commit_volume_copy(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::CommitVolumeCopyRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::CommitVolumeCopyResponse>, Status>
        {
            Err(Status::unimplemented(""))
        }

        async fn destroy_volume_copy(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::DestroyVolumeCopyRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn import_image(
            &self,
            _req: Request<tonic::Streaming<chv_stord_api::chv_stord_api::ImportImageRequest>>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::ImportImageResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn delete_image(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::DeleteImageRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::DeleteImageResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn list_volume_sessions(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::ListVolumeSessionsRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::ListVolumeSessionsResponse>, Status>
        {
            Ok(Response::new(
                chv_stord_api::chv_stord_api::ListVolumeSessionsResponse { sessions: vec![] },
            ))
        }
        async fn open_volume(
            &self,
            req: Request<chv_stord_api::chv_stord_api::OpenVolumeRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::OpenVolumeResponse>, Status> {
            let inner = req.into_inner();
            stord_operation_id(inner.meta.clone())?;
            if self
                .opens
                .fail_open
                .lock()
                .unwrap()
                .as_deref()
                .is_some_and(|volume_id| volume_id == inner.volume_id)
            {
                return Ok(Response::new(
                    chv_stord_api::chv_stord_api::OpenVolumeResponse {
                        result: Some(chv_stord_api::chv_stord_api::Result {
                            status: "error".to_string(),
                            error_code: "open_failed".to_string(),
                            human_summary: "simulated backend open failure".to_string(),
                        }),
                        volume_id: inner.volume_id,
                        attachment_handle: String::new(),
                        export_kind: String::new(),
                        export_path: String::new(),
                    },
                ));
            }
            self.opens.opens.lock().unwrap().push((
                inner.volume_id.clone(),
                inner
                    .backend
                    .as_ref()
                    .map(|b| b.backend_class.clone())
                    .unwrap_or_default(),
                inner
                    .backend
                    .as_ref()
                    .map(|b| b.locator.clone())
                    .unwrap_or_default(),
            ));
            self.opens.open_options.lock().unwrap().push(
                inner
                    .backend
                    .as_ref()
                    .map(|b| b.options.clone())
                    .unwrap_or_default(),
            );
            Ok(Response::new(
                chv_stord_api::chv_stord_api::OpenVolumeResponse {
                    result: Some(chv_stord_api::chv_stord_api::Result {
                        status: "ok".to_string(),
                        error_code: "".to_string(),
                        human_summary: "".to_string(),
                    }),
                    volume_id: inner.volume_id.clone(),
                    attachment_handle: format!("handle-{}", inner.volume_id),
                    export_kind: "local".to_string(),
                    export_path: format!("/tmp/{}.img", inner.volume_id),
                },
            ))
        }
        async fn create_volume(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::CreateVolumeRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::CreateVolumeResponse>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn close_volume(
            &self,
            req: Request<chv_stord_api::chv_stord_api::CloseVolumeRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            let inner = req.into_inner();
            stord_operation_id(inner.meta)?;
            self.opens
                .closes
                .lock()
                .unwrap()
                .push((inner.volume_id, inner.attachment_handle));
            if self
                .opens
                .fail_close
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                    status: "error".to_string(),
                    error_code: "close_failed".to_string(),
                    human_summary: "simulated backend close failure".to_string(),
                }));
            }
            Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }
        // E07.3: the agent's explicit release path does call this RPC with
        // the cached epoch. This mock leaves it unimplemented so a test that
        // asserts a witness release must install a recording witness; a
        // release against this mock surfaces as the logged witness failure.
        async fn release_volume_lease(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::ReleaseVolumeLeaseRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }
        // #522 PR 1: the reconcile suite does not drive the destroy
        // primitive (reconcile never unlinks, by design).
        async fn destroy_volume(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::DestroyVolumeRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn stat_volume(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::StatVolumeRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::StatVolumeResponse>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn get_volume_health(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::VolumeHealthRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::VolumeHealthResponse>, Status> {
            Ok(Response::new(
                chv_stord_api::chv_stord_api::VolumeHealthResponse {
                    result: Some(chv_stord_api::chv_stord_api::Result {
                        status: "ok".to_string(),
                        error_code: "".to_string(),
                        human_summary: "".to_string(),
                    }),
                    volume_id: "".to_string(),
                    health_status: "healthy".to_string(),
                    backend_state: "".to_string(),
                    last_error: "".to_string(),
                },
            ))
        }
        async fn attach_volume_to_vm(
            &self,
            req: Request<chv_stord_api::chv_stord_api::AttachVolumeToVmRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::AttachVolumeToVmResponse>, Status>
        {
            let inner = req.into_inner();
            stord_operation_id(inner.meta.clone())?;
            self.opens.attaches.lock().unwrap().push((
                inner.volume_id.clone(),
                inner.vm_id.clone(),
                inner.attachment_handle.clone(),
            ));
            if self
                .opens
                .stale_handles
                .lock()
                .unwrap()
                .remove(&inner.attachment_handle)
            {
                return Ok(Response::new(
                    chv_stord_api::chv_stord_api::AttachVolumeToVmResponse {
                        result: Some(chv_stord_api::chv_stord_api::Result {
                            status: "error".to_string(),
                            error_code: "NOT_FOUND".to_string(),
                            human_summary: "session not found".to_string(),
                        }),
                        volume_id: inner.volume_id.clone(),
                        vm_id: inner.vm_id.clone(),
                        export_kind: String::new(),
                        export_path: String::new(),
                    },
                ));
            }
            if self
                .opens
                .fail_attach
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Ok(Response::new(
                    chv_stord_api::chv_stord_api::AttachVolumeToVmResponse {
                        result: Some(chv_stord_api::chv_stord_api::Result {
                            status: "error".to_string(),
                            error_code: "attach_failed".to_string(),
                            human_summary: "simulated backend attach failure".to_string(),
                        }),
                        volume_id: inner.volume_id.clone(),
                        vm_id: inner.vm_id.clone(),
                        export_kind: "".to_string(),
                        export_path: "".to_string(),
                    },
                ));
            }
            Ok(Response::new(
                chv_stord_api::chv_stord_api::AttachVolumeToVmResponse {
                    result: Some(chv_stord_api::chv_stord_api::Result {
                        status: "ok".to_string(),
                        error_code: "".to_string(),
                        human_summary: "".to_string(),
                    }),
                    volume_id: inner.volume_id.clone(),
                    vm_id: inner.vm_id.clone(),
                    export_kind: "local".to_string(),
                    export_path: format!("/tmp/{}.img", inner.volume_id),
                },
            ))
        }
        async fn detach_volume_from_vm(
            &self,
            req: Request<chv_stord_api::chv_stord_api::DetachVolumeFromVmRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            let inner = req.into_inner();
            stord_operation_id(inner.meta)?;
            self.opens
                .detaches
                .lock()
                .unwrap()
                .push((inner.volume_id, inner.vm_id));
            Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }
        async fn resize_volume(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::ResizeVolumeRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }
        async fn prepare_snapshot(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::PrepareSnapshotRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }
        async fn prepare_clone(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::PrepareCloneRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            if let Some((error_code, human_summary)) =
                self.opens.clone_refusal.lock().unwrap().take()
            {
                return Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                    status: "error".to_string(),
                    error_code,
                    human_summary,
                }));
            }
            Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }
        async fn restore_snapshot(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::RestoreSnapshotRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            if let Some((error_code, human_summary)) =
                self.opens.restore_snapshot_refusal.lock().unwrap().take()
            {
                return Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                    status: "error".to_string(),
                    error_code,
                    human_summary,
                }));
            }
            Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }
        async fn delete_snapshot(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::DeleteSnapshotRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            if let Some((error_code, human_summary)) =
                self.opens.delete_snapshot_refusal.lock().unwrap().take()
            {
                return Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                    status: "error".to_string(),
                    error_code,
                    human_summary,
                }));
            }
            Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }
        async fn stat_snapshot(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::StatSnapshotRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::StatSnapshotResponse>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn set_device_policy(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::SetDevicePolicyRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }
        async fn trigger_disk_migration(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::TriggerDiskMigrationRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::TriggerDiskMigrationResponse>, Status>
        {
            Ok(Response::new(
                chv_stord_api::chv_stord_api::TriggerDiskMigrationResponse {
                    result: Some(chv_stord_api::chv_stord_api::Result {
                        status: "ok".to_string(),
                        error_code: "".to_string(),
                        human_summary: "".to_string(),
                    }),
                    migration_id: "dm-mock-123".to_string(),
                    // Echoes default mode — the reconcile tests never
                    // request pause-first.
                    pause_first: false,
                },
            ))
        }
        async fn get_disk_migration_status(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::GetDiskMigrationStatusRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::GetDiskMigrationStatusResponse>, Status>
        {
            Ok(Response::new(
                chv_stord_api::chv_stord_api::GetDiskMigrationStatusResponse {
                    result: Some(chv_stord_api::chv_stord_api::Result {
                        status: "ok".to_string(),
                        error_code: "".to_string(),
                        human_summary: "".to_string(),
                    }),
                    phase: 4, // Completed
                    convergence_round: 0,
                    dirty_blocks_remaining: 0,
                    bytes_transferred: 0,
                    total_bytes: 0,
                    needs_vm_pause: false,
                    error_message: "".to_string(),
                },
            ))
        }
        async fn resume_disk_migration(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::ResumeDiskMigrationRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::ResumeDiskMigrationResponse>, Status>
        {
            Ok(Response::new(
                chv_stord_api::chv_stord_api::ResumeDiskMigrationResponse {
                    result: Some(chv_stord_api::chv_stord_api::Result {
                        status: "ok".to_string(),
                        error_code: "".to_string(),
                        human_summary: "".to_string(),
                    }),
                },
            ))
        }
    }

    /// One dispatched `set_firewall_policy` RPC: `(network_id, policy_json)`.
    type FirewallCall = (String, Vec<u8>);

    /// What the mock nwd actually saw: one `FirewallCall` entry per
    /// `set_firewall_policy` RPC, plus every network whose topology was
    /// ensured. The ensure log lets firewall-skip tests prove the reconcile
    /// loop reached (and passed) the topology step, so an empty
    /// `firewall_calls` can never pass vacuously.
    #[derive(Clone, Default)]
    struct NwdCallLog {
        ensured_networks: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        topology_mtus: std::sync::Arc<std::sync::Mutex<Vec<(String, u32)>>>,
        dhcp_mtus: std::sync::Arc<std::sync::Mutex<Vec<(String, u32)>>>,
        firewall_calls: std::sync::Arc<std::sync::Mutex<Vec<FirewallCall>>>,
        /// Unwind coverage: NICs the agent detached, in call order.
        detached_nics: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        /// When true, `attach_vm_nic` answers an in-band error.
        fail_attach: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    #[derive(Clone, Default)]
    struct MockNwdOk {
        calls: NwdCallLog,
    }
    #[tonic::async_trait]
    impl NetworkService for MockNwdOk {
        async fn list_namespace_state(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::ListNamespaceStateRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::ListNamespaceStateResponse>, Status>
        {
            Ok(Response::new(
                chv_nwd_api::chv_nwd_api::ListNamespaceStateResponse { items: vec![] },
            ))
        }
        async fn ensure_network_topology(
            &self,
            req: Request<chv_nwd_api::chv_nwd_api::EnsureNetworkTopologyRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            let inner = req.into_inner();
            nwd_operation_id(inner.meta.clone())?;
            let (network_id, mtu) = inner
                .topology
                .map(|t| (t.network_id, t.mtu))
                .unwrap_or_default();
            self.calls
                .topology_mtus
                .lock()
                .unwrap()
                .push((network_id.clone(), mtu));
            self.calls.ensured_networks.lock().unwrap().push(network_id);
            Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }
        async fn delete_network_topology(
            &self,
            req: Request<chv_nwd_api::chv_nwd_api::DeleteNetworkTopologyRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            nwd_operation_id(req.into_inner().meta)?;
            Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }
        async fn get_network_health(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::NetworkHealthRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::NetworkHealthResponse>, Status> {
            Ok(Response::new(
                chv_nwd_api::chv_nwd_api::NetworkHealthResponse {
                    result: Some(chv_nwd_api::chv_nwd_api::Result {
                        status: "ok".to_string(),
                        error_code: "".to_string(),
                        human_summary: "".to_string(),
                    }),
                    network_id: "".to_string(),
                    health_status: "healthy".to_string(),
                    last_error: "".to_string(),
                },
            ))
        }
        async fn attach_vm_nic(
            &self,
            req: Request<chv_nwd_api::chv_nwd_api::AttachVmNicRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::AttachVmNicResponse>, Status> {
            let inner = req.into_inner();
            nwd_operation_id(inner.meta.clone())?;
            let nic = inner.nic.unwrap();
            if self
                .calls
                .fail_attach
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Ok(Response::new(
                    chv_nwd_api::chv_nwd_api::AttachVmNicResponse {
                        result: Some(chv_nwd_api::chv_nwd_api::Result {
                            status: "error".to_string(),
                            error_code: "attach_failed".to_string(),
                            human_summary: "simulated NIC attach failure".to_string(),
                        }),
                        namespace_handle: String::new(),
                        tap_handle: String::new(),
                        tap_created: false,
                    },
                ));
            }
            Ok(Response::new(
                chv_nwd_api::chv_nwd_api::AttachVmNicResponse {
                    result: Some(chv_nwd_api::chv_nwd_api::Result {
                        status: "ok".to_string(),
                        error_code: "".to_string(),
                        human_summary: "".to_string(),
                    }),
                    namespace_handle: format!("ns-{}", nic.network_id),
                    tap_handle: format!("tap-{}", nic.network_id),
                    tap_created: true,
                },
            ))
        }
        async fn detach_vm_nic(
            &self,
            req: Request<chv_nwd_api::chv_nwd_api::DetachVmNicRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            let inner = req.into_inner();
            nwd_operation_id(inner.meta)?;
            self.calls.detached_nics.lock().unwrap().push(inner.nic_id);
            Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }
        async fn set_firewall_policy(
            &self,
            req: Request<chv_nwd_api::chv_nwd_api::SetFirewallPolicyRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            let inner = req.into_inner();
            nwd_operation_id(inner.meta.clone())?;
            let policy_json = inner.policy.map(|p| p.policy_json).unwrap_or_default();
            self.calls
                .firewall_calls
                .lock()
                .unwrap()
                .push((inner.network_id, policy_json));
            Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }
        async fn set_nat_policy(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::SetNatPolicyRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }
        async fn ensure_dhcp_scope(
            &self,
            req: Request<chv_nwd_api::chv_nwd_api::EnsureDhcpScopeRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            let inner = req.into_inner();
            if let Some(scope) = inner.scope {
                self.calls
                    .dhcp_mtus
                    .lock()
                    .unwrap()
                    .push((scope.network_id, scope.mtu));
            }
            Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }
        async fn ensure_dns_scope(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::EnsureDnsScopeRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }
        async fn expose_service(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::ExposeServiceRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }
        async fn withdraw_service_exposure(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::WithdrawServiceExposureRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }

        async fn update_overlay(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::UpdateOverlayRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::UpdateOverlayResponse>, Status> {
            Ok(Response::new(
                chv_nwd_api::chv_nwd_api::UpdateOverlayResponse {
                    result: Some(chv_nwd_api::chv_nwd_api::Result {
                        status: "ok".to_string(),
                        error_code: "".to_string(),
                        human_summary: "".to_string(),
                    }),
                    effective_tenant_mtu: 0,
                },
            ))
        }

        async fn update_security_policy(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::SecurityPolicy>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::UpdateSecurityPolicyResponse>, Status>
        {
            Ok(Response::new(
                chv_nwd_api::chv_nwd_api::UpdateSecurityPolicyResponse {
                    result: Some(chv_nwd_api::chv_nwd_api::Result {
                        status: "ok".to_string(),
                        error_code: "".to_string(),
                        human_summary: "".to_string(),
                    }),
                },
            ))
        }

        async fn update_rate_limit(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::RateLimitPolicy>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::UpdateRateLimitResponse>, Status> {
            Ok(Response::new(
                chv_nwd_api::chv_nwd_api::UpdateRateLimitResponse {
                    result: Some(chv_nwd_api::chv_nwd_api::Result {
                        status: "ok".to_string(),
                        error_code: "".to_string(),
                        human_summary: "".to_string(),
                    }),
                },
            ))
        }

        async fn get_overlay_status(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::GetOverlayStatusRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::OverlayStatus>, Status> {
            Ok(Response::new(chv_nwd_api::chv_nwd_api::OverlayStatus {
                network_id: "".to_string(),
                vni: 0,
                vxlan_interface_up: false,
                fdb_entry_count: 0,
                ebpf_programs_loaded: 0,
            }))
        }

        async fn get_fabric_identity(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::GetFabricIdentityRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::FabricIdentityResponse>, Status> {
            Ok(Response::new(
                chv_nwd_api::chv_nwd_api::FabricIdentityResponse {
                    result: None,
                    public_key: String::new(),
                    underlay_mtu: 0,
                },
            ))
        }

        async fn send_gratuitous_arp(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::SendGratuitousArpRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::SendGratuitousArpResponse>, Status> {
            Ok(Response::new(
                chv_nwd_api::chv_nwd_api::SendGratuitousArpResponse {
                    result: Some(chv_nwd_api::chv_nwd_api::Result {
                        status: "ok".to_string(),
                        error_code: "".to_string(),
                        human_summary: "".to_string(),
                    }),
                },
            ))
        }
    }

    async fn start_mock_stord(socket: &std::path::Path) -> StordOpenLog {
        let opens = StordOpenLog::default();
        let uds = tokio::net::UnixListener::bind(socket).unwrap();
        let mock = MockStordOk {
            opens: opens.clone(),
        };
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        mock,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
        for _ in 0..10 {
            if StordClient::connect(socket).await.is_ok() {
                return opens;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        opens
    }

    async fn start_mock_nwd(socket: &std::path::Path) -> NwdCallLog {
        let calls = NwdCallLog::default();
        let uds = tokio::net::UnixListener::bind(socket).unwrap();
        let mock = MockNwdOk {
            calls: calls.clone(),
        };
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                        mock,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
        for _ in 0..10 {
            if NwdClient::connect(socket).await.is_ok() {
                return calls;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        calls
    }

    #[tokio::test]
    async fn reconciler_creates_missing_vm() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(test_cache())),
            VmRuntime::new(mock.clone()),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.reconcile_vms().await.unwrap();

        let vms = mock.vms.lock().unwrap();
        assert!(vms.contains_key("vm-1"));
        let config = vms.get("vm-1").unwrap();
        assert_eq!(config.cpus, 1);
        assert_eq!(config.memory_bytes, 1024);
        // G5: a spec without the opt-in creates device-less — the
        // legacy path never silently attaches vsock.
        assert!(config.vsock.is_none());
    }

    async fn reconcile_vm_with_spec_json(
        vm_id: &str,
        spec_json: &str,
    ) -> (
        NwdCallLog,
        std::sync::Arc<chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter>,
        std::sync::Arc<std::sync::Mutex<Vec<(String, String, String)>>>,
    ) {
        use crate::cache::DesiredStateFragment;
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = start_mock_stord(&stord_socket).await;
        let calls = start_mock_nwd(&nwd_socket).await;
        let cache = NodeCache {
            node_state: "TenantReady".to_string(),
            vm_fragments: {
                let mut m = HashMap::new();
                m.insert(
                    vm_id.to_string(),
                    DesiredStateFragment {
                        id: vm_id.to_string(),
                        kind: "vm".to_string(),
                        generation: "1".to_string(),
                        spec_json: spec_json.as_bytes().to_vec(),
                        policy_json: vec![],
                        updated_at: "2024-01-01T00:00:00Z".to_string(),
                        updated_by: "cp".to_string(),
                    },
                );
                m
            },
            ..Default::default()
        };
        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(mock.clone()),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.reconcile_vms().await.unwrap();
        (calls, mock, opens.opens)
    }

    #[tokio::test]
    async fn reconcile_vms_propagates_nic_mtu_to_adapter_config_and_nwd_topology() {
        let spec = r#"{"name":"vm-mtu","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[{"network_id":"net-1","mac_address":"00:00:00:00:00:01","ip_address":"10.0.0.2","mtu":1400}],"desired_state":"Stopped"}"#;
        let (calls, mock, _opens) = reconcile_vm_with_spec_json("vm-mtu", spec).await;
        assert_eq!(
            calls.topology_mtus.lock().unwrap().as_slice(),
            [("net-1".to_string(), 1400)],
            "reconcile create must propagate the NIC MTU to TopologySpec.mtu"
        );
        {
            let vms = mock.vms.lock().unwrap();
            let config = vms.get("vm-mtu").expect("vm created");
            assert_eq!(config.nics.len(), 1);
            assert_eq!(config.nics[0].mtu, Some(1400));
        }

        let spec = r#"{"name":"vm-mtu-default","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[{"network_id":"net-1","mac_address":"00:00:00:00:00:02","ip_address":"10.0.0.3","mtu":1500}],"desired_state":"Stopped"}"#;
        let (calls, mock, _opens) = reconcile_vm_with_spec_json("vm-mtu-default", spec).await;
        assert_eq!(
            calls.topology_mtus.lock().unwrap().as_slice(),
            [("net-1".to_string(), 0)],
            "explicit default MTU must canonicalize to omitted topology MTU"
        );
        {
            let vms = mock.vms.lock().unwrap();
            let config = vms.get("vm-mtu-default").expect("vm created");
            assert_eq!(config.nics[0].mtu, None);
        }
    }

    #[tokio::test]
    async fn reconcile_vms_invalid_nic_mtu_fails_closed_before_any_side_effect() {
        let spec = r#"{"name":"vm-mtu-bad","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-bad-mtu"}],"nics":[{"network_id":"net-1","mac_address":"00:00:00:00:00:03","ip_address":"10.0.0.4","mtu":9001}],"desired_state":"Stopped"}"#;
        let (calls, mock, opens) = reconcile_vm_with_spec_json("vm-mtu-bad", spec).await;
        assert!(
            opens.lock().unwrap().is_empty(),
            "no stord open side effect"
        );
        assert!(
            calls.topology_mtus.lock().unwrap().is_empty(),
            "no topology side effect"
        );
        assert!(calls.ensured_networks.lock().unwrap().is_empty());
        assert!(calls.detached_nics.lock().unwrap().is_empty());
        assert!(
            mock.vms.lock().unwrap().is_empty(),
            "no adapter create side effect"
        );
    }

    /// #1249: a minimal single-VM cache used by power-evidence reconcile
    /// tests. The fragment has no disks/NICs so reconcile needs no resource
    /// provisioning, and its cached evidence claims desired+observed Running.
    fn single_vm_power_cache(desired_state: &str) -> NodeCache {
        use crate::cache::{DesiredStateFragment, VmPowerStateEvidence};
        let mut cache = NodeCache::new("node-1");
        cache.node_state = NodeState::TenantReady.as_str().to_string();
        cache.vm_fragments.insert(
            "vm-1".to_string(),
            DesiredStateFragment {
                id: "vm-1".to_string(),
                kind: "vm".to_string(),
                generation: "1".to_string(),
                spec_json: format!(
                    r#"{{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[],"desired_state":"{desired_state}"}}"#
                )
                .into_bytes(),
                policy_json: vec![],
                updated_at: "2024-01-01T00:00:00Z".to_string(),
                updated_by: "cp".to_string(),
            },
        );
        cache.vm_power_states.insert(
            "vm-1".to_string(),
            VmPowerStateEvidence {
                desired_power_state: desired_state.to_ascii_lowercase(),
                observed_power_state: "running".to_string(),
            },
        );
        cache
    }

    /// #1249: legacy reconcile create+start records Running desired/observed
    /// evidence, and an existing-VM start transition flips stale non-running
    /// evidence to Running under the lifecycle lock.
    #[tokio::test]
    async fn reconcile_create_and_start_record_power_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let create_cache = Arc::new(tokio::sync::Mutex::new(test_cache()));
        let create_mock =
            Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let mut create_rec = Reconciler::new_legacy(
            create_cache.clone(),
            VmRuntime::new(create_mock.clone()),
            stord_socket.clone(),
            nwd_socket.clone(),
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        create_rec.reconcile_vms().await.unwrap();
        {
            let cache = create_cache.lock().await;
            let evidence = cache
                .vm_power_state_evidence("vm-1")
                .expect("reconcile create+start records power evidence");
            assert_eq!(evidence.desired_power_state, "running");
            assert_eq!(evidence.observed_power_state, "running");
        }
        assert_eq!(create_mock.start_calls.lock().unwrap().as_slice(), ["vm-1"]);

        // Existing VM State Stopped with desired Running: reconcile start must
        // replace the stale observed evidence with Running.
        let mut start_cache_value = single_vm_power_cache("Running");
        start_cache_value
            .vm_power_states
            .get_mut("vm-1")
            .unwrap()
            .observed_power_state = "stopped".to_string();
        let start_cache = Arc::new(tokio::sync::Mutex::new(start_cache_value));
        let start_mock =
            Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        start_mock.seed_vm("vm-1", "Stopped");
        let start_runtime = VmRuntime::new(start_mock.clone());
        start_runtime
            .record_adopted("vm-1", "1".to_string(), 1, 1024, "Stopped")
            .await;
        let mut start_rec = Reconciler::new_legacy(
            start_cache.clone(),
            start_runtime,
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        start_rec.reconcile_vms().await.unwrap();
        {
            let cache = start_cache.lock().await;
            let evidence = cache.vm_power_state_evidence("vm-1").expect("evidence");
            assert_eq!(evidence.desired_power_state, "running");
            assert_eq!(evidence.observed_power_state, "running");
        }
        assert_eq!(start_mock.start_calls.lock().unwrap().as_slice(), ["vm-1"]);
    }

    fn balloon_reconcile_spec_json(desired_state: &str, size_bytes: u64) -> String {
        format!(
            r#"{{"name":"vm-balloon","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[],"balloon":{{"enabled":true,"size_bytes":{size_bytes},"deflate_on_oom":true,"free_page_reporting":false}},"desired_state":"{desired_state}"}}"#
        )
    }

    fn balloon_reconcile_cache(desired_state: &str, size_bytes: u64) -> NodeCache {
        use crate::cache::{DesiredStateFragment, VmPowerStateEvidence};
        let mut cache = NodeCache::new("node-1");
        cache.node_state = NodeState::TenantReady.as_str().to_string();
        cache.vm_fragments.insert(
            "vm-balloon".to_string(),
            DesiredStateFragment {
                id: "vm-balloon".to_string(),
                kind: "vm".to_string(),
                generation: "1".to_string(),
                spec_json: balloon_reconcile_spec_json(desired_state, size_bytes).into_bytes(),
                policy_json: vec![],
                updated_at: "2024-01-01T00:00:00Z".to_string(),
                updated_by: "cp".to_string(),
            },
        );
        cache.vm_power_states.insert(
            "vm-balloon".to_string(),
            VmPowerStateEvidence {
                desired_power_state: desired_state.to_ascii_lowercase(),
                observed_power_state: "unknown".to_string(),
            },
        );
        cache
    }

    async fn set_balloon_reconcile_target(
        cache: &Arc<tokio::sync::Mutex<NodeCache>>,
        desired_state: &str,
        size_bytes: u64,
    ) {
        let mut cache = cache.lock().await;
        let fragment = cache
            .vm_fragments
            .get_mut("vm-balloon")
            .expect("balloon fragment");
        fragment.spec_json = balloon_reconcile_spec_json(desired_state, size_bytes).into_bytes();
        fragment.generation = "2".to_string();
    }

    /// #1254 review: a Running VM converges its live balloon target and the
    /// runtime record advances so the next reconcile tick is a no-op.
    #[tokio::test]
    async fn reconcile_running_balloon_target_converges() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let cache = Arc::new(tokio::sync::Mutex::new(balloon_reconcile_cache(
            "Running", 256,
        )));
        let mock = Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(mock.clone()),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.reconcile_vms().await.unwrap();
        assert!(
            mock.balloon_target_updates.lock().unwrap().is_empty(),
            "create uses the configured target without a live resize"
        );

        set_balloon_reconcile_target(&cache, "Running", 512).await;
        rec.reconcile_vms().await.unwrap();
        assert_eq!(
            mock.balloon_target_updates.lock().unwrap().as_slice(),
            [(
                "vm-balloon".to_string(),
                512,
                Some("reconcile-vm-balloon-vm-balloon".to_string())
            )]
        );
        let record = rec
            .vm_runtime
            .get("vm-balloon")
            .await
            .expect("runtime record");
        assert_eq!(record.runtime_status, "Running");
        assert_eq!(
            record.balloon.expect("balloon").size_bytes,
            512,
            "successful convergence updates the runtime target"
        );
    }

    /// #1254 review: balloon convergence failure is a retryable, non-destructive
    /// operation. It must not record a VM failure, flip power evidence to
    /// failed, or route the VM into Failed-state re-create; the next tick
    /// retries and converges.
    #[tokio::test]
    async fn reconcile_failed_balloon_target_is_retryable_non_destructive() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let cache = Arc::new(tokio::sync::Mutex::new(balloon_reconcile_cache(
            "Running", 256,
        )));
        let mock = Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(mock.clone()),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.reconcile_vms().await.unwrap();
        set_balloon_reconcile_target(&cache, "Running", 512).await;
        mock.fail_next_balloon_target_with(ChvError::OutcomeUnknown {
            operation: "vm.resize (balloon)".to_string(),
            reason: "reply lost after send".to_string(),
        });
        rec.reconcile_vms().await.unwrap();

        assert_eq!(mock.balloon_target_updates.lock().unwrap().len(), 1);
        let record = rec
            .vm_runtime
            .get("vm-balloon")
            .await
            .expect("runtime record");
        assert_eq!(record.runtime_status, "Running");
        assert_eq!(record.health_status, "Healthy");
        assert!(record.last_error.is_none());
        assert_eq!(record.consecutive_failures, 0);
        assert_eq!(
            record.balloon.expect("balloon").size_bytes,
            256,
            "failed convergence leaves the runtime target unchanged for retry"
        );
        assert_eq!(rec.vm_runtime.consecutive_failures("vm-balloon").await, 0);
        {
            let cache = cache.lock().await;
            let evidence = cache
                .vm_power_state_evidence("vm-balloon")
                .expect("power evidence");
            assert_eq!(evidence.observed_power_state, "running");
        }
        assert_eq!(
            mock.start_calls.lock().unwrap().as_slice(),
            ["vm-balloon"],
            "failure must not trigger re-create/start"
        );

        // The next tick retries the same convergence and succeeds.
        rec.reconcile_vms().await.unwrap();
        assert_eq!(mock.balloon_target_updates.lock().unwrap().len(), 2);
        let record = rec
            .vm_runtime
            .get("vm-balloon")
            .await
            .expect("runtime record");
        assert_eq!(record.balloon.expect("balloon").size_bytes, 512);
    }

    /// #1254 review: Stopped and Paused VMs defer balloon target convergence
    /// to the next boot/respawn rather than attempting a live resize.
    #[tokio::test]
    async fn reconcile_non_running_balloon_target_defers_without_side_effect() {
        for runtime_status in ["Stopped", "Paused"] {
            let dir = tempfile::tempdir().unwrap();
            let stord_socket = dir.path().join("stord.sock");
            let nwd_socket = dir.path().join("nwd.sock");
            start_mock_stord(&stord_socket).await;
            start_mock_nwd(&nwd_socket).await;

            let cache = Arc::new(tokio::sync::Mutex::new(balloon_reconcile_cache(
                "Stopped", 512,
            )));
            let mock = Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
            mock.seed_vm("vm-balloon", runtime_status);
            let runtime = VmRuntime::new(mock.clone());
            runtime
                .record_adopted_with_balloon(
                    "vm-balloon",
                    "1".to_string(),
                    1,
                    1024,
                    runtime_status,
                    Some(chv_common::balloon::BalloonConfig {
                        enabled: true,
                        size_bytes: 256,
                        deflate_on_oom: true,
                        free_page_reporting: false,
                    }),
                )
                .await;
            let mut rec = Reconciler::new_legacy(
                cache,
                runtime,
                stord_socket,
                nwd_socket,
                dir.path().to_path_buf(),
                Arc::new(MigrationTaskRegistry::new()),
            )
            .await;
            rec.reconcile_vms().await.unwrap();

            assert!(
                mock.balloon_target_updates.lock().unwrap().is_empty(),
                "{runtime_status} VM must not receive a live balloon resize"
            );
            let record = rec
                .vm_runtime
                .get("vm-balloon")
                .await
                .expect("runtime record");
            assert_eq!(record.runtime_status, runtime_status);
            assert_eq!(
                record.balloon.expect("balloon").size_bytes,
                256,
                "deferred target leaves the runtime target pending until boot/respawn"
            );
            assert_eq!(rec.vm_runtime.consecutive_failures("vm-balloon").await, 0);
        }
    }

    /// #1254 review (finding 2): restart adoption seeds the mutable balloon
    /// target from the live VMM observation while keeping immutable features
    /// from the fragment. When the fragment target differs from the live VMM
    /// target, reconcile must notice the mismatch and converge once.
    #[tokio::test]
    async fn reconcile_adopted_live_balloon_target_differs_from_fragment_and_converges() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let cache = Arc::new(tokio::sync::Mutex::new(balloon_reconcile_cache(
            "Running", 512,
        )));
        let mock = Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let mut initial_rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(mock.clone()),
            stord_socket.clone(),
            nwd_socket.clone(),
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        initial_rec.reconcile_vms().await.unwrap();
        assert!(mock.balloon_target_updates.lock().unwrap().is_empty());

        // Simulate agent restart: live VMM retained a different target (256)
        // than the desired fragment (512).
        {
            use chv_hypervisor_api::HypervisorAdapter;
            mock.update_vm_balloon_target("vm-balloon", 256, Some("pre-restart"))
                .await
                .expect("seed live VMM target");
        }
        mock.balloon_target_updates.lock().unwrap().clear();

        let runtime = VmRuntime::new(mock.clone());
        runtime
            .record_adopted_with_live_balloon(
                "vm-balloon",
                "1".to_string(),
                1,
                1024,
                "Running",
                Some(crate::vm_runtime::AdoptedBalloon {
                    config: chv_common::balloon::BalloonConfig {
                        enabled: true,
                        size_bytes: 512,
                        deflate_on_oom: true,
                        free_page_reporting: false,
                    },
                    live_target_bytes: Some(256),
                }),
            )
            .await;
        let adopted = runtime.get("vm-balloon").await.expect("adopted record");
        let balloon = adopted.balloon.expect("balloon");
        assert_eq!(
            balloon.size_bytes, 256,
            "adoption seeds mutable target from live VMM, not fragment"
        );
        assert!(balloon.deflate_on_oom);
        assert!(!balloon.free_page_reporting);
        assert!(adopted.balloon_target_verified);

        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            runtime,
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.reconcile_vms().await.unwrap();
        assert_eq!(
            mock.balloon_target_updates.lock().unwrap().as_slice(),
            [(
                "vm-balloon".to_string(),
                512,
                Some("reconcile-vm-balloon-vm-balloon".to_string())
            )],
            "live target 256 differs from desired 512 and must converge"
        );
        let record = rec
            .vm_runtime
            .get("vm-balloon")
            .await
            .expect("runtime record");
        assert_eq!(record.balloon.expect("balloon").size_bytes, 512);
        assert!(record.balloon_target_verified);

        // Second tick is a no-op because target is converged and verified.
        rec.reconcile_vms().await.unwrap();
        assert_eq!(mock.balloon_target_updates.lock().unwrap().len(), 1);
    }

    /// #1254 review (finding 2): when adoption cannot observe a live balloon
    /// target, the record stays unverified so the next Running reconcile
    /// applies the desired target once even if it happens to equal the
    /// fragment target.
    #[tokio::test]
    async fn reconcile_adopted_unverified_balloon_target_converges_once() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let cache = Arc::new(tokio::sync::Mutex::new(balloon_reconcile_cache(
            "Running", 512,
        )));
        let mock = Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let mut initial_rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(mock.clone()),
            stord_socket.clone(),
            nwd_socket.clone(),
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        initial_rec.reconcile_vms().await.unwrap();
        assert!(mock.balloon_target_updates.lock().unwrap().is_empty());

        // Simulate restart adoption where vm.info did not expose a live
        // balloon target. The fragment target matches the desired 512.
        let runtime = VmRuntime::new(mock.clone());
        runtime
            .record_adopted_with_live_balloon(
                "vm-balloon",
                "1".to_string(),
                1,
                1024,
                "Running",
                Some(crate::vm_runtime::AdoptedBalloon {
                    config: chv_common::balloon::BalloonConfig {
                        enabled: true,
                        size_bytes: 512,
                        deflate_on_oom: true,
                        free_page_reporting: false,
                    },
                    live_target_bytes: None,
                }),
            )
            .await;
        let adopted = runtime.get("vm-balloon").await.expect("adopted record");
        assert_eq!(adopted.balloon.expect("balloon").size_bytes, 512);
        assert!(
            !adopted.balloon_target_verified,
            "missing live observation must leave the adopted target unverified"
        );

        let mut rec = Reconciler::new_legacy(
            cache,
            runtime,
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.reconcile_vms().await.unwrap();
        assert_eq!(
            mock.balloon_target_updates.lock().unwrap().as_slice(),
            [(
                "vm-balloon".to_string(),
                512,
                Some("reconcile-vm-balloon-vm-balloon".to_string())
            )],
            "unverified adopted target must be applied once while Running"
        );
        let record = rec
            .vm_runtime
            .get("vm-balloon")
            .await
            .expect("runtime record");
        assert!(record.balloon_target_verified);

        rec.reconcile_vms().await.unwrap();
        assert_eq!(
            mock.balloon_target_updates.lock().unwrap().len(),
            1,
            "verified converged target is a no-op on the next tick"
        );
    }

    /// #1249: legacy reconcile stop records desired+observed Stopped evidence,
    /// and a failed stop records explicit Failed observed evidence rather than
    /// leaving stale Running NMI-admissible.
    #[tokio::test]
    async fn reconcile_stop_records_stopped_or_failed_power_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let stop_cache = Arc::new(tokio::sync::Mutex::new(single_vm_power_cache("Stopped")));
        let stop_mock = Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        stop_mock.seed_vm("vm-1", "Running");
        let stop_runtime = VmRuntime::new(stop_mock.clone());
        stop_runtime
            .record_adopted("vm-1", "1".to_string(), 1, 1024, "Running")
            .await;
        let mut stop_rec = Reconciler::new_legacy(
            stop_cache.clone(),
            stop_runtime,
            stord_socket.clone(),
            nwd_socket.clone(),
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        stop_rec.reconcile_vms().await.unwrap();
        {
            let cache = stop_cache.lock().await;
            let evidence = cache.vm_power_state_evidence("vm-1").expect("evidence");
            assert_eq!(evidence.desired_power_state, "stopped");
            assert_eq!(evidence.observed_power_state, "stopped");
        }
        assert_eq!(
            stop_mock.vm_states.lock().unwrap().get("vm-1"),
            Some(&"Stopped".to_string())
        );

        // Desired Running + runtime Stopped, but start fails: explicit Failed.
        let fail_cache_value = {
            let mut cache = single_vm_power_cache("Running");
            cache
                .vm_power_states
                .get_mut("vm-1")
                .unwrap()
                .observed_power_state = "stopped".to_string();
            cache
        };
        let fail_cache = Arc::new(tokio::sync::Mutex::new(fail_cache_value));
        let fail_mock = Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        fail_mock.seed_vm("vm-1", "Stopped");
        *fail_mock.fail_start.lock().unwrap() = true;
        let fail_runtime = VmRuntime::new(fail_mock.clone());
        fail_runtime
            .record_adopted("vm-1", "1".to_string(), 1, 1024, "Stopped")
            .await;
        let mut fail_rec = Reconciler::new_legacy(
            fail_cache.clone(),
            fail_runtime,
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        fail_rec.reconcile_vms().await.unwrap();
        {
            let cache = fail_cache.lock().await;
            let evidence = cache.vm_power_state_evidence("vm-1").expect("evidence");
            assert_eq!(evidence.desired_power_state, "running");
            assert_eq!(
                evidence.observed_power_state, "failed",
                "a failed reconcile start must fail closed at the NMI gate"
            );
        }
    }

    /// #1249: legacy reconcile delete of a desired-Deleted VM removes its
    /// fragment and evidence. A failed delete retains the fragment with
    /// explicit non-running Failed evidence so a retry can converge and NMI is
    /// refused in the meantime.
    #[tokio::test]
    async fn reconcile_delete_records_evidence_then_removes_or_retains_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let delete_cache = Arc::new(tokio::sync::Mutex::new(single_vm_power_cache("Deleted")));
        let delete_mock =
            Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        delete_mock.seed_vm("vm-1", "Running");
        let delete_runtime = VmRuntime::new(delete_mock.clone());
        delete_runtime
            .record_adopted("vm-1", "1".to_string(), 1, 1024, "Running")
            .await;
        let mut delete_rec = Reconciler::new_legacy(
            delete_cache.clone(),
            delete_runtime,
            stord_socket.clone(),
            nwd_socket.clone(),
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        delete_rec.reconcile_vms().await.unwrap();
        {
            let cache = delete_cache.lock().await;
            assert!(cache.get_fragment("vm", "vm-1").is_none());
            assert!(
                cache.vm_power_state_evidence("vm-1").is_none(),
                "successful delete removes power evidence"
            );
        }
        assert!(!delete_mock.vms.lock().unwrap().contains_key("vm-1"));

        let fail_cache = Arc::new(tokio::sync::Mutex::new(single_vm_power_cache("Deleted")));
        let fail_mock = Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        fail_mock.seed_vm("vm-1", "Running");
        *fail_mock.fail_delete.lock().unwrap() = true;
        let delete_fail_runtime = VmRuntime::new(fail_mock.clone());
        delete_fail_runtime
            .record_adopted("vm-1", "1".to_string(), 1, 1024, "Running")
            .await;
        let mut fail_rec = Reconciler::new_legacy(
            fail_cache.clone(),
            delete_fail_runtime,
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        fail_rec.reconcile_vms().await.unwrap();
        {
            let cache = fail_cache.lock().await;
            assert!(
                cache.get_fragment("vm", "vm-1").is_some(),
                "failed delete keeps the fragment for retry"
            );
            let evidence = cache
                .vm_power_state_evidence("vm-1")
                .expect("failed delete retains explicit power evidence");
            assert_eq!(evidence.desired_power_state, "deleted");
            assert_eq!(evidence.observed_power_state, "failed");
        }
        assert!(fail_mock.vms.lock().unwrap().contains_key("vm-1"));
    }

    /// #1249 review: reconcile stop and legacy NMI share one
    /// `VmLifecycleLocks` registry. While reconcile is parked inside stop_vm
    /// holding the per-VM lock, a concurrent NMI waits; after stop records
    /// Stopped evidence the NMI is refused without ever calling the adapter.
    #[tokio::test]
    async fn reconcile_stop_serializes_with_legacy_nmi() {
        use crate::agent_server::AgentServer;
        use crate::lifecycle_locks::VmLifecycleLocks;
        use control_plane_node_api::control_plane_node_api as proto;

        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let cache = Arc::new(tokio::sync::Mutex::new(single_vm_power_cache("Stopped")));
        let mock = Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        mock.seed_vm("vm-1", "Running");
        let runtime = VmRuntime::new(mock.clone());
        runtime
            .record_adopted("vm-1", "1".to_string(), 1, 1024, "Running")
            .await;
        let locks = VmLifecycleLocks::new();
        let server = AgentServer::new(
            cache.clone(),
            runtime.clone(),
            stord_socket.clone(),
            nwd_socket.clone(),
            None,
            dir.path().to_path_buf(),
        )
        .with_vm_lifecycle_locks(locks.clone());
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            runtime.clone(),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await
        .with_vm_lifecycle_locks(locks.clone());

        mock.park_next_stop();
        let reconcile_task = tokio::spawn(async move { rec.reconcile_vms().await });
        tokio::time::timeout(Duration::from_secs(5), mock.stop_started.notified())
            .await
            .expect("reconcile stop should enter the adapter and park");

        let nmi_server = server.clone();
        let nmi_task = tokio::spawn(async move {
            let request = proto::InjectNmiVmRequest {
                meta: Some(proto::RequestMeta {
                    operation_id: "op-nmi-reconcile-race".to_string(),
                    requested_by: "cp".to_string(),
                    target_node_id: "node-1".to_string(),
                    desired_state_version: "1".to_string(),
                    request_unix_ms: 1_759_000_000_000,
                }),
                node_id: "node-1".to_string(),
                vm_id: "vm-1".to_string(),
            };
            proto::lifecycle_service_server::LifecycleService::inject_nmi_vm(
                &nmi_server,
                tonic::Request::new(request),
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            mock.nmi_calls.lock().unwrap().is_empty(),
            "NMI must wait for reconcile's per-VM lifecycle lock instead of racing stop"
        );

        mock.stop_release.notify_one();
        reconcile_task
            .await
            .expect("reconcile task joins")
            .expect("reconcile succeeds");
        let refusal = nmi_task
            .await
            .expect("nmi task joins")
            .expect_err("queued NMI must be refused after reconcile stop");
        assert_eq!(refusal.code(), tonic::Code::FailedPrecondition);
        assert_eq!(
            refusal
                .metadata()
                .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
                .unwrap()
                .to_str()
                .unwrap(),
            "INJECT_NMI_VM_NOT_RUNNING"
        );
        assert!(
            mock.nmi_calls.lock().unwrap().is_empty(),
            "refused NMI must make zero adapter calls"
        );
        let cache = cache.lock().await;
        let evidence = cache.vm_power_state_evidence("vm-1").expect("evidence");
        assert_eq!(evidence.desired_power_state, "stopped");
        assert_eq!(evidence.observed_power_state, "stopped");
    }

    /// #978: a clone that stord refuses in-band must keep the fragment's
    /// `clone_source_volume_id` retry marker. Before the checked call, the
    /// refusal returned `Ok(())`, the success arm cleared the marker, and the
    /// next tick never retried the copy.
    #[tokio::test]
    async fn reconcile_clone_refusal_keeps_retry_marker() {
        use crate::cache::DesiredStateFragment;

        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");

        // Inline the mock so the refusal is installed on the shared log
        // before the server task owns its clone.
        let opens = StordOpenLog::default();
        *opens.clone_refusal.lock().unwrap() = Some((
            chv_errors::ErrorCode::CLONE_CAPACITY.to_string(),
            "destination is full".to_string(),
        ));
        let uds = tokio::net::UnixListener::bind(&stord_socket).unwrap();
        let mock = MockStordOk {
            opens: opens.clone(),
        };
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        mock,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
        for _ in 0..10 {
            if StordClient::connect(&stord_socket).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let mut cache = empty_cache();
        cache.volume_fragments.insert(
            "vol-clone".to_string(),
            DesiredStateFragment {
                id: "vol-clone".to_string(),
                kind: "volume".to_string(),
                generation: "1".to_string(),
                spec_json: br#"{"clone_source_volume_id":"vol-src"}"#.to_vec(),
                policy_json: vec![],
                updated_at: "2024-01-01T00:00:00Z".to_string(),
                updated_by: "cp".to_string(),
            },
        );
        let cache = Arc::new(tokio::sync::Mutex::new(cache));

        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;

        rec.reconcile_volumes().await.unwrap();

        assert!(
            opens.clone_refusal.lock().unwrap().is_none(),
            "the mock refusal must have been consumed, proving the clone was attempted"
        );
        let cache = cache.lock().await;
        let spec: serde_json::Value =
            serde_json::from_slice(&cache.volume_fragments["vol-clone"].spec_json).unwrap();
        assert_eq!(
            spec.get("clone_source_volume_id").and_then(|v| v.as_str()),
            Some("vol-src"),
            "a refused clone must keep its retry marker"
        );
    }

    /// #980: a restore/delete that stord refuses in-band must keep the
    /// fragment's `snapshot_op`/`snapshot_name` retry marker. Before the
    /// checked wrappers, the refusal returned `Ok(())`, the success arm
    /// cleared both keys, and the control plane believed the snapshot intent
    /// was satisfied.
    ///
    /// The delete case pins the idempotency rule chosen here: `NOT_FOUND` is
    /// NOT treated as success. At the stord level `DeleteSnapshot` only
    /// answers `NOT_FOUND` when the *volume* has no session (no backend
    /// delete path returns it), so there is no documented "already gone"
    /// code to exempt and any non-`ok` result keeps the retry marker.
    #[tokio::test]
    async fn reconcile_snapshot_restore_and_delete_refusals_keep_retry_markers() {
        use crate::cache::DesiredStateFragment;

        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");

        let opens = StordOpenLog::default();
        *opens.restore_snapshot_refusal.lock().unwrap() = Some((
            chv_errors::ErrorCode::RESOURCE_EXHAUSTED.to_string(),
            "snapshot rollback ran out of space".to_string(),
        ));
        *opens.delete_snapshot_refusal.lock().unwrap() = Some((
            chv_errors::ErrorCode::NOT_FOUND.to_string(),
            chv_errors::ChvError::NotFound {
                resource: "session".to_string(),
                id: "vol-delete".to_string(),
            }
            .to_string(),
        ));
        let uds = tokio::net::UnixListener::bind(&stord_socket).unwrap();
        let mock = MockStordOk {
            opens: opens.clone(),
        };
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        mock,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
        for _ in 0..10 {
            if StordClient::connect(&stord_socket).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let mut cache = empty_cache();
        for (volume_id, snapshot_op) in [("vol-restore", "restore"), ("vol-delete", "delete")] {
            cache.volume_fragments.insert(
                volume_id.to_string(),
                DesiredStateFragment {
                    id: volume_id.to_string(),
                    kind: "volume".to_string(),
                    generation: "1".to_string(),
                    spec_json: format!(
                        r#"{{"snapshot_op":"{snapshot_op}","snapshot_name":"snap-1"}}"#
                    )
                    .into_bytes(),
                    policy_json: vec![],
                    updated_at: "2024-01-01T00:00:00Z".to_string(),
                    updated_by: "cp".to_string(),
                },
            );
        }
        let cache = Arc::new(tokio::sync::Mutex::new(cache));

        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;

        rec.reconcile_volumes().await.unwrap();

        assert!(
            opens.restore_snapshot_refusal.lock().unwrap().is_none(),
            "the mock restore refusal must have been consumed, proving the restore was attempted"
        );
        assert!(
            opens.delete_snapshot_refusal.lock().unwrap().is_none(),
            "the mock delete refusal must have been consumed, proving the delete was attempted"
        );
        let cache = cache.lock().await;
        for volume_id in ["vol-restore", "vol-delete"] {
            let spec: serde_json::Value =
                serde_json::from_slice(&cache.volume_fragments[volume_id].spec_json).unwrap();
            assert_eq!(
                spec.get("snapshot_op").and_then(|v| v.as_str()),
                Some(if volume_id == "vol-restore" {
                    "restore"
                } else {
                    "delete"
                }),
                "a refused snapshot operation must keep its retry marker ({volume_id})"
            );
            assert_eq!(
                spec.get("snapshot_name").and_then(|v| v.as_str()),
                Some("snap-1"),
                "a refused snapshot operation must keep the snapshot name ({volume_id})"
            );
        }
    }

    /// Like [`test_cache`] but vm-1 opts into the vsock monitoring
    /// transport, so the legacy reconcile path's device threading can
    /// be pinned: the created payload must carry a node-allocated CID
    /// and the device socket under the VM's runtime dir, and the node
    /// cursor must be committed.
    fn vsock_test_cache() -> NodeCache {
        use crate::cache::DesiredStateFragment;
        NodeCache {
            node_state: "TenantReady".to_string(),
            vm_fragments: {
                let mut m = HashMap::new();
                m.insert("vm-1".to_string(), DesiredStateFragment {
                    id: "vm-1".to_string(),
                    kind: "vm".to_string(),
                    generation: "1".to_string(),
                    spec_json: br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-1"}],"nics":[{"network_id":"net-1","mac_address":"00:00:00:00:00:01","ip_address":"10.0.0.2"}],"vsock":{"enabled":true}}"#.to_vec(),
                    policy_json: vec![],
                    updated_at: "2024-01-01T00:00:00Z".to_string(),
                    updated_by: "cp".to_string(),
                });
                m
            },
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn reconcile_vms_threads_the_vsock_opt_in() {
        // G5 pin: the legacy reconciler's create path allocates the
        // device for an opted-in VM (fail closed, node-scoped CID from
        // the durable cursor, socket under the VM's runtime dir). The
        // opt-out shape is pinned by `reconciler_creates_missing_vm`.
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(vsock_test_cache())),
            VmRuntime::new(mock.clone()),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.reconcile_vms().await.unwrap();

        let vms = mock.vms.lock().unwrap();
        let config = vms.get("vm-1").expect("vm-1 created");
        let vsock = config
            .vsock
            .as_ref()
            .expect("opted-in VM carries the device");
        assert!(
            vsock.cid >= 1000,
            "CID must come from the node allocator (floor 1000), got {}",
            vsock.cid
        );
        assert_eq!(
            vsock.socket_path,
            dir.path().join("vms").join("vm-1").join("vsock.sock"),
            "the device socket lives under the VM's runtime dir"
        );
        let cursor = std::fs::read_to_string(dir.path().join("vsock-cid-cursor"))
            .expect("the node CID cursor is committed");
        assert_eq!(cursor, vsock.cid.to_string());
    }

    #[tokio::test]
    async fn reconcile_create_propagates_cpu_placement_and_refuses_invalid_profile() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let mut cache = empty_cache();
        let placed = serde_json::json!({
            "name": "vm-placement-reconcile",
            "cpus": 4,
            "memory_bytes": 1024,
            "kernel_path": "/dev/null",
            "disks": [],
            "nics": [],
            "desired_state": "Stopped",
            "topology": {
                "threads_per_core": 2,
                "cores_per_die": 2,
                "dies_per_package": 1,
                "packages": 1
            },
            "core_scheduling": "Off"
        });
        let refused = serde_json::json!({
            "name": "vm-profile-reconcile",
            "cpus": 2,
            "memory_bytes": 1024,
            "kernel_path": "/dev/null",
            "disks": [],
            "nics": [],
            "desired_state": "Stopped",
            "profile": "numa-aligned"
        });
        for (vm_id, spec) in [
            ("vm-placement-reconcile", placed),
            ("vm-profile-reconcile", refused),
        ] {
            cache.vm_fragments.insert(
                vm_id.to_string(),
                crate::cache::DesiredStateFragment {
                    id: vm_id.to_string(),
                    kind: "vm".to_string(),
                    generation: "1".to_string(),
                    spec_json: serde_json::to_vec(&spec).unwrap(),
                    policy_json: vec![],
                    updated_at: "2024-01-01T00:00:00Z".to_string(),
                    updated_by: "cp".to_string(),
                },
            );
        }
        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(mock.clone()),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.reconcile_vms().await.unwrap();

        let vms = mock.vms.lock().unwrap();
        let config = vms
            .get("vm-placement-reconcile")
            .expect("placement VM created");
        assert_eq!(
            config.topology,
            Some(chv_common::hypervisor::CpuTopology {
                threads_per_core: 2,
                cores_per_die: 2,
                dies_per_package: 1,
                packages: 1,
            })
        );
        assert_eq!(
            config.core_scheduling,
            Some(chv_common::hypervisor::CoreScheduling::Off)
        );
        assert!(
            vms.get("vm-profile-reconcile").is_none(),
            "unsupported profile must fail before runtime creation"
        );
    }

    #[tokio::test]
    async fn prepare_vm_threads_disk_backend_class_to_stord_open() {
        // #379 PR 1 pin (A1): the legacy VM-create open in
        // prepare_vm_resources resolves the backend class from the disk
        // spec instead of the "local" literal — vol-1's spec value must
        // arrive at stord verbatim, and vol-2 (no field) must get the
        // historical "local" default. Red/green: reverting the A1 site to
        // the literal fails the vol-1 assertion.
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(class_test_cache())),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.reconcile_vms().await.unwrap();

        let mut recorded = opens.opens.lock().unwrap().clone();
        recorded.sort();
        assert_eq!(
            recorded,
            vec![
                (
                    "vol-1".to_string(),
                    "lvm".to_string(),
                    "/dev/mapper/chv-vg-vol-1".to_string(),
                ),
                (
                    "vol-2".to_string(),
                    "local".to_string(),
                    // #533 (the no-regression pin): an embedded disk's
                    // open keeps A1's vm-dir-nested locator
                    // `{runtime_dir}/vms/{vm_id}/{volume_id}.img` — the
                    // standalone-attach fix must never move an embedded
                    // disk's file.
                    dir.path()
                        .join("vms")
                        .join("vm-1")
                        .join("vol-2.img")
                        .to_string_lossy()
                        .into_owned(),
                ),
            ],
            "A1 must thread the disk spec's backend_class (defaulting to local when absent) and keep the vm-dir-nested locator"
        );
    }

    fn direct_test_cache() -> NodeCache {
        use crate::cache::DesiredStateFragment;
        NodeCache {
            node_state: "TenantReady".to_string(),
            vm_fragments: {
                let mut m = HashMap::new();
                m.insert("vm-1".to_string(), DesiredStateFragment {
                    id: "vm-1".to_string(),
                    kind: "vm".to_string(),
                    generation: "1".to_string(),
                    spec_json: br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-direct","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true},"direct":true},{"volume_id":"vol-static","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"qcow2","migratable":false}}],"nics":[{"network_id":"net-1","mac_address":"00:00:00:00:00:01","ip_address":"10.0.0.2"}]}"#.to_vec(),
                    policy_json: vec![],
                    updated_at: "2024-01-01T00:00:00Z".to_string(),
                    updated_by: "cp".to_string(),
                });
                m
            },
            ..Default::default()
        }
    }

    /// Two disks where the second cannot possibly open: an `nfs` disk with no
    /// export identity is refused by `locator_options`. Preflight must reject
    /// it before the first disk is opened, so no stord session or lease is
    /// ever created.
    fn preflight_test_cache() -> NodeCache {
        use crate::cache::DesiredStateFragment;
        NodeCache {
            node_state: "TenantReady".to_string(),
            vm_fragments: {
                let mut m = HashMap::new();
                m.insert(
                    "vm-1".to_string(),
                    DesiredStateFragment {
                        id: "vm-1".to_string(),
                        kind: "vm".to_string(),
                        generation: "1".to_string(),
                        spec_json: br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-1"},{"volume_id":"vol-2","backend_class":"nfs"}],"nics":[{"network_id":"net-1","mac_address":"00:00:00:00:00:01","ip_address":"10.0.0.2"}]}"#.to_vec(),
                        policy_json: vec![],
                        updated_at: "2024-01-01T00:00:00Z".to_string(),
                        updated_by: "cp".to_string(),
                    },
                );
                m
            },
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn prepare_vm_preflights_every_disk_before_opening_any() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let cache = Arc::new(tokio::sync::Mutex::new(preflight_test_cache()));
        let (manager, _lease_log) =
            test_volume_leases_recording(stord_socket.clone(), cache.clone());
        let mock = Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(mock.clone()),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await
        .with_volume_leases(manager);
        rec.reconcile_vms().await.unwrap();

        let opened = opens.opens.lock().unwrap().clone();
        assert!(
            opened.is_empty(),
            "the valid first disk must never be opened when a later disk fails preflight: {opened:?}"
        );
        assert!(
            mock.vms.lock().unwrap().is_empty(),
            "a VM must not be created from an un-preflighted spec"
        );
        let cache = cache.lock().await;
        assert!(
            cache.volume_handles.is_empty(),
            "no handle may be recorded for an unopened disk: {:?}",
            cache.volume_handles
        );
        assert!(
            cache.volume_leases.is_empty(),
            "no lease hint may survive a refused preflight: {:?}",
            cache.volume_leases
        );
    }

    /// #876 review: a pre-fix cache has an attachment for `vol-1`/`vol-2`
    /// but no per-disk generation, and a power op has since advanced the VM
    /// fragment to 43. Reconcile create re-opens the same disks; it must not
    /// freeze 43 as their attach generation (their volume desired rows never
    /// moved). The tick must report empty, so the real drift stays visible
    /// rather than the monotonic CP upsert locking in a false convergence.
    #[tokio::test]
    async fn reconcile_create_does_not_freeze_the_vm_generation_for_pre_existing_disks() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let cache = Arc::new(tokio::sync::Mutex::new(
            pre_fix_attachment_cache_with_power_op("43"),
        ));

        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(mock.clone()),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.reconcile_vms().await.unwrap();
        assert!(
            mock.vms.lock().unwrap().contains_key("vm-1"),
            "the create/recover path must actually have run"
        );

        let cache = cache.lock().await;
        let state = cache.vm_attachment_state("vm-1").expect("attachment");
        assert!(
            state.volume_generations.is_empty(),
            "reconcile create must not adopt the VM's current generation for a pre-existing disk"
        );
        assert_pre_existing_disks_report_empty(&cache);
    }

    /// #876 review: a failed create unwinds the attachment row. The next
    /// tick takes CREATE again; without a surviving "pre-existing, unknown
    /// generation" marker it would mistake the boot disks for a first attach
    /// and freeze the power-op generation 43 (permanent false drift). The
    /// retry must still report an empty generation.
    #[tokio::test]
    async fn failed_create_retry_does_not_freeze_the_vm_generation() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let cache = Arc::new(tokio::sync::Mutex::new(
            pre_fix_attachment_cache_with_power_op("43"),
        ));
        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        *mock.fail_create.lock().unwrap() = true;
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(mock.clone()),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;

        rec.reconcile_vms().await.unwrap();
        assert!(
            !mock.vms.lock().unwrap().contains_key("vm-1"),
            "the injected create failure must not record a VM"
        );
        {
            let cache = cache.lock().await;
            assert!(
                cache.vm_attachment_state("vm-1").is_none(),
                "the failed create unwinds the attachment row"
            );
            for volume_id in ["vol-1", "vol-2"] {
                assert_eq!(
                    cache
                        .pre_existing_volume_generations
                        .get("vm-1")
                        .and_then(|markers| markers.get(volume_id)),
                    Some(&String::new()),
                    "the pre-existing/unknown marker must survive the unwind"
                );
                assert!(
                    !cache.volume_generations.contains_key(volume_id),
                    "a raw disk must never enter the fragment-backed registry"
                );
            }
            // The failed attempt unwound the attachment, so the disks are not
            // reported as attached; the marker only prevents a retry from
            // adopting the newer generation.
            let reports = crate::telemetry::volume_states_for_tick(
                &cache.volume_handles,
                &cache.volume_generations,
                &cache.vm_attachments,
            );
            for volume_id in ["vol-1", "vol-2"] {
                assert!(
                    !reports.contains_key(volume_id),
                    "a failed create leaves {volume_id} unattached and unreported"
                );
            }
        }

        // A restart must not lose the marker: round-trip the whole cache
        // through the serde form the agent persists.
        {
            let bytes = {
                let cache = cache.lock().await;
                serde_json::to_vec(&*cache).unwrap()
            };
            let restored: NodeCache = serde_json::from_slice(&bytes).unwrap();
            *cache.lock().await = restored;
        }

        // The retry succeeds; the disks are still pre-existing, not new.
        *mock.fail_create.lock().unwrap() = false;
        rec.reconcile_vms().await.unwrap();
        assert!(
            mock.vms.lock().unwrap().contains_key("vm-1"),
            "the retry must create the VM"
        );

        let cache = cache.lock().await;
        let state = cache.vm_attachment_state("vm-1").expect("attachment");
        assert!(
            state.volume_generations.is_empty(),
            "the retry must not freeze the power-op generation for pre-existing disks"
        );
        assert_pre_existing_disks_report_empty(&cache);
    }

    /// #1032 review: the legacy authority must surface the adapter's stable
    /// ESP refusal code, not only the display text. The exact code is stored
    /// in the runtime `last_error`, which the control plane's
    /// `redrive_failed_creates()` copies verbatim into
    /// `operations.error_code`; a prefixed string would corrupt that field.
    #[tokio::test]
    async fn failed_create_records_the_typed_boot_artifact_code() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let cache = Arc::new(tokio::sync::Mutex::new(test_cache()));
        let spec_raw = {
            let cache = cache.lock().await;
            cache
                .vm_fragments
                .get("vm-1")
                .expect("fragment")
                .spec_json
                .clone()
        };
        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        mock.fail_next_create_with(ChvError::BootArtifactMissingEsp {
            detail: "fixture: raw image proves no ESP".to_string(),
        });
        let vm_runtime = VmRuntime::new(mock.clone());
        // record_failure updates an existing record rather than creating a
        // phantom, so model the VM/record an adopted VMM would have.
        vm_runtime
            .record_adopted("vm-1", "1".to_string(), 1, 1024, "Created")
            .await;

        create_one_vm(
            CreateInput {
                vm_id: "vm-1".to_string(),
                generation: "1".to_string(),
                spec_raw,
            },
            cache,
            vm_runtime.clone(),
            Arc::new(stord_socket),
            Arc::new(nwd_socket),
            Arc::new(dir.path().to_path_buf()),
            1,
            Arc::new(crate::stord_backend::StordBackendInfo::default()),
            None,
            crate::lifecycle_locks::VmLifecycleLocks::new(),
        )
        .await;

        assert!(
            !mock.vms.lock().unwrap().contains_key("vm-1"),
            "the ESP refusal must not materialise a VMM"
        );
        let record = vm_runtime.get("vm-1").await.expect("runtime record");
        assert_eq!(record.runtime_status, "Failed");
        let last_error = record.last_error.expect("recorded failure");
        assert_eq!(
            last_error, "BOOT_ARTIFACT_MISSING_ESP",
            "redrive_failed_creates treats last_error as the exact operation error_code"
        );
    }

    #[test]
    fn create_failure_last_error_keeps_the_exact_boot_artifact_codes() {
        assert_eq!(
            create_failure_last_error(&ChvError::BootArtifactMissingEsp {
                detail: "no ESP".to_string(),
            }),
            "BOOT_ARTIFACT_MISSING_ESP"
        );
        assert_eq!(
            create_failure_last_error(&ChvError::BootArtifactProbeFailed {
                reason: "unreadable".to_string(),
            }),
            "BOOT_ARTIFACT_PROBE_FAILED"
        );
        let other = ChvError::Internal {
            reason: "generic failure".to_string(),
        };
        assert_eq!(
            create_failure_last_error(&other),
            other.to_string(),
            "non-boot errors keep their historical Display text"
        );
    }

    /// #876 review: a failed create must not downgrade a known per-disk
    /// generation to unknown. The marker preserves the attachment generation
    /// across the unwind, and the retry restores it into the new row.
    #[tokio::test]
    async fn failed_create_retry_preserves_known_pre_existing_generations() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let cache = Arc::new(tokio::sync::Mutex::new(
            pre_fix_attachment_cache_with_disk_generations("43", &[("vol-1", "1"), ("vol-2", "1")]),
        ));
        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        *mock.fail_create.lock().unwrap() = true;
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(mock.clone()),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;

        rec.reconcile_vms().await.unwrap();
        {
            let cache = cache.lock().await;
            assert!(cache.vm_attachment_state("vm-1").is_none());
            for volume_id in ["vol-1", "vol-2"] {
                assert_eq!(
                    cache
                        .pre_existing_volume_generations
                        .get("vm-1")
                        .and_then(|markers| markers.get(volume_id)),
                    Some(&"1".to_string()),
                    "the marker must keep the known generation"
                );
            }
        }

        *mock.fail_create.lock().unwrap() = false;
        rec.reconcile_vms().await.unwrap();
        assert!(mock.vms.lock().unwrap().contains_key("vm-1"));

        let cache = cache.lock().await;
        let state = cache.vm_attachment_state("vm-1").expect("attachment");
        for volume_id in ["vol-1", "vol-2"] {
            assert_eq!(
                state.volume_generations.get(volume_id),
                Some(&"1".to_string()),
                "the retry must restore, not downgrade, the known generation"
            );
        }
        assert_pre_existing_disks_report(&cache, "1");
    }

    /// #876 review: the recovery branch (`None` attach generation) re-opens
    /// disks that were already attached; it must never adopt the VM's
    /// current generation for them.
    #[tokio::test]
    async fn reconcile_recover_does_not_freeze_the_vm_generation() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let cache = Arc::new(tokio::sync::Mutex::new(
            pre_fix_attachment_cache_with_power_op("43"),
        ));
        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(mock.clone()),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.vm_runtime
            .record_adopted("vm-1", "43".to_string(), 1, 1024, "Failed")
            .await;

        rec.reconcile_vms().await.unwrap();
        assert!(
            mock.vms.lock().unwrap().contains_key("vm-1"),
            "the recovery branch must re-create the failed VM"
        );

        let cache = cache.lock().await;
        let state = cache.vm_attachment_state("vm-1").expect("attachment");
        assert!(
            state.volume_generations.is_empty(),
            "recovery must not freeze the VM's current generation for a pre-existing disk"
        );
        assert_pre_existing_disks_report_empty(&cache);
    }

    /// #876 review: the CH-death re-create branch (`None` attach generation)
    /// re-opens disks that were already attached; it must never adopt the
    /// VM's current generation for them.
    #[tokio::test]
    async fn reconcile_recreate_does_not_freeze_the_vm_generation() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let cache = Arc::new(tokio::sync::Mutex::new(
            pre_fix_attachment_cache_with_power_op("43"),
        ));
        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(mock.clone()),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        // The runtime believes the VM exists but the VMM process is gone:
        // `start_vm` reports NotFound and reconciliation re-creates it.
        rec.vm_runtime
            .record_adopted("vm-1", "43".to_string(), 1, 1024, "Created")
            .await;
        *mock.start_not_found.lock().unwrap() = true;

        rec.reconcile_vms().await.unwrap();
        assert!(
            mock.vms.lock().unwrap().contains_key("vm-1"),
            "the re-create branch must replace the dead VM"
        );

        let cache = cache.lock().await;
        let state = cache.vm_attachment_state("vm-1").expect("attachment");
        assert!(
            state.volume_generations.is_empty(),
            "re-creation must not freeze the VM's current generation for a pre-existing disk"
        );
        assert_pre_existing_disks_report_empty(&cache);
    }

    /// #876 review: recovery must preserve a known per-disk generation; the
    /// VM's newer power-op generation must never replace it, and the known
    /// value must not be downgraded to empty.
    #[tokio::test]
    async fn reconcile_recover_preserves_known_pre_existing_generations() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let cache = Arc::new(tokio::sync::Mutex::new(
            pre_fix_attachment_cache_with_disk_generations("43", &[("vol-1", "1"), ("vol-2", "1")]),
        ));
        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(mock.clone()),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.vm_runtime
            .record_adopted("vm-1", "43".to_string(), 1, 1024, "Failed")
            .await;

        rec.reconcile_vms().await.unwrap();
        assert!(mock.vms.lock().unwrap().contains_key("vm-1"));

        let cache = cache.lock().await;
        let state = cache.vm_attachment_state("vm-1").expect("attachment");
        for volume_id in ["vol-1", "vol-2"] {
            assert_eq!(
                state.volume_generations.get(volume_id),
                Some(&"1".to_string()),
                "recovery must keep the known generation"
            );
        }
        assert_pre_existing_disks_report(&cache, "1");
    }

    /// #876 review: the CH-death re-create branch (`None` attach generation)
    /// must preserve a known per-disk generation too.
    #[tokio::test]
    async fn reconcile_recreate_preserves_known_pre_existing_generations() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let cache = Arc::new(tokio::sync::Mutex::new(
            pre_fix_attachment_cache_with_disk_generations("43", &[("vol-1", "1"), ("vol-2", "1")]),
        ));
        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(mock.clone()),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.vm_runtime
            .record_adopted("vm-1", "43".to_string(), 1, 1024, "Created")
            .await;
        *mock.start_not_found.lock().unwrap() = true;

        rec.reconcile_vms().await.unwrap();
        assert!(mock.vms.lock().unwrap().contains_key("vm-1"));

        let cache = cache.lock().await;
        let state = cache.vm_attachment_state("vm-1").expect("attachment");
        for volume_id in ["vol-1", "vol-2"] {
            assert_eq!(
                state.volume_generations.get(volume_id),
                Some(&"1".to_string()),
                "re-creation must keep the known generation"
            );
        }
        assert_pre_existing_disks_report(&cache, "1");
    }

    #[tokio::test]
    async fn prepare_vm_threads_disk_direct_flag_to_hypervisor_config() {
        // E07.2d: a reconcile (re-)attach rebuilds the VmConfig from the
        // cached spec, so the O_DIRECT decision must ride it — a
        // respawned/reattached VMM must not silently switch a migratable
        // disk back to buffered I/O. vol-direct carries the flag;
        // vol-static (the explicit non-migratable opt-out) does not.
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(direct_test_cache())),
            VmRuntime::new(mock.clone()),
            stord_socket.clone(),
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await
        .with_volume_leases(test_volume_leases(stord_socket));
        rec.reconcile_vms().await.unwrap();

        let vms = mock.vms.lock().unwrap();
        let config = vms.get("vm-1").expect("vm-1 created");
        let direct = config
            .disks
            .iter()
            .find(|d| d.id.as_deref() == Some("vol-direct"))
            .expect("vol-direct disk");
        assert!(
            direct.direct,
            "a migratable nfs disk must keep O_DIRECT through a reconcile re-attach"
        );
        let static_disk = config
            .disks
            .iter()
            .find(|d| d.id.as_deref() == Some("vol-static"))
            .expect("vol-static disk");
        assert!(
            !static_disk.direct,
            "an absent direct flag must stay buffered (no inferred O_DIRECT)"
        );
        // #961: the cached spec's declared image type must ride the
        // re-attach, or a qcow2 volume stord opened as qcow2 is handed to
        // Cloud Hypervisor as Raw (the locator is always `.img`).
        assert_eq!(
            direct.image_type.as_deref(),
            Some("raw"),
            "the declared raw type must reach the re-attach config"
        );
        assert_eq!(
            static_disk.image_type.as_deref(),
            Some("qcow2"),
            "a declared qcow2 nfs volume must not be re-inferred as Raw on reconcile"
        );
    }

    /// #711 review: a failed in-band attach in `prepare_vm_resources` must
    /// close the session its own `open_volume` just created, or the
    /// stranded `open` row blocks `destroy_volume` forever.
    #[tokio::test]
    async fn prepare_vm_closes_the_session_when_attach_fails_in_band() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;
        opens
            .fail_attach
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(class_test_cache())),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.reconcile_vms().await.unwrap();

        assert_eq!(
            opens.closes.lock().unwrap().as_slice(),
            [("vol-1".to_string(), "handle-vol-1".to_string())],
            "the first opened volume must be closed after its attach fails"
        );
    }

    /// Finding D (cancellation safety): dropping an uncommitted guard after
    /// `record_open` (a client disconnect / dropped future) must still close
    /// the session and release the lease, not leak them.
    #[tokio::test]
    async fn dropping_a_prepared_volumes_guard_closes_and_releases() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let opens = start_mock_stord(&stord_socket).await;

        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        let (manager, lease_log) =
            test_volume_leases_recording(stord_socket.clone(), cache.clone());
        let grant = manager
            .grant_for_open("vol-1", "nfs", "/mnt/shared/vol-1.img", "op-create", false)
            .await
            .unwrap()
            .expect("nfs grant");
        let stord = StordClient::connect(&stord_socket).await.unwrap();
        let mut prepared = PreparedVolumes::new();
        prepared.bind(
            &cache,
            Some(&stord),
            None,
            Some(&manager),
            "vm-1",
            "op-create",
            crate::volume_lease_client::REASON_VM_DELETE,
        );
        prepared.record_grant(
            "vol-1",
            Some(grant.lease_epoch),
            "nfs",
            "/mnt/shared/vol-1.img",
        );
        prepared.record_open("vol-1", "handle-vol-1");
        prepared.record_attached("vol-1");
        cache
            .lock()
            .await
            .volume_handles
            .insert("vol-1".to_string(), "handle-vol-1".to_string());
        prepared.record_cache_handle("vol-1");

        drop(prepared);

        // The cleanup is scheduled on the runtime; wait for it to finish.
        for _ in 0..200 {
            let released = !lease_log.cp_releases.lock().unwrap().is_empty();
            let hint_cleared = cache.lock().await.volume_leases.is_empty();
            if released && hint_cleared {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            opens.detaches.lock().unwrap().as_slice(),
            [("vol-1".to_string(), "vm-1".to_string())],
            "cancellation cleanup must detach the attached volume"
        );
        assert_eq!(
            opens.closes.lock().unwrap().as_slice(),
            [("vol-1".to_string(), "handle-vol-1".to_string())],
            "cancellation cleanup must close the session"
        );
        assert_eq!(
            lease_log.cp_releases.lock().unwrap().as_slice(),
            [("vol-1".to_string(), 1, "vm_delete".to_string())],
            "the lease is released only after the confirmed close"
        );
        assert!(
            cache.lock().await.volume_handles.is_empty(),
            "the cache handle is removed after the cleanup close"
        );
        assert!(
            cache.lock().await.volume_leases.is_empty(),
            "the lease hint is cleared after the release"
        );
    }

    /// Finding D: when the cancellation cleanup cannot confirm the close, it
    /// must keep the handle and the durable lease hint for a later retry.
    #[tokio::test]
    async fn dropping_a_prepared_volumes_guard_keeps_the_hint_when_close_fails() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let opens = start_mock_stord(&stord_socket).await;
        opens
            .fail_close
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        let (manager, lease_log) =
            test_volume_leases_recording(stord_socket.clone(), cache.clone());
        let grant = manager
            .grant_for_open("vol-1", "nfs", "/mnt/shared/vol-1.img", "op-create", false)
            .await
            .unwrap()
            .expect("nfs grant");
        let stord = StordClient::connect(&stord_socket).await.unwrap();
        let mut prepared = PreparedVolumes::new();
        prepared.bind(
            &cache,
            Some(&stord),
            None,
            Some(&manager),
            "vm-1",
            "op-create",
            crate::volume_lease_client::REASON_VM_DELETE,
        );
        prepared.record_grant(
            "vol-1",
            Some(grant.lease_epoch),
            "nfs",
            "/mnt/shared/vol-1.img",
        );
        prepared.record_open("vol-1", "handle-vol-1");

        drop(prepared);

        for _ in 0..200 {
            if !opens.closes.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            opens.closes.lock().unwrap().as_slice(),
            [("vol-1".to_string(), "handle-vol-1".to_string())],
            "the cleanup attempted the close"
        );
        assert!(
            lease_log.cp_releases.lock().unwrap().is_empty(),
            "an unconfirmed close must not release authority"
        );
        assert_eq!(
            cache
                .lock()
                .await
                .volume_leases
                .get("vol-1")
                .map(|hint| hint.epoch),
            Some(1),
            "the durable hint stays for the next cleanup/reconcile"
        );
    }

    /// Finding 2 (shared unwind): when a later disk's open fails, every
    /// volume the create path already opened+attached is given back —
    /// detach, confirmed close, lease release — and no VM is recorded.
    #[tokio::test]
    async fn prepare_vm_unwinds_opened_volumes_when_a_later_open_fails() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;
        opens
            .fail_open
            .lock()
            .unwrap()
            .replace("vol-static".to_string());

        let cache = Arc::new(tokio::sync::Mutex::new(direct_test_cache()));
        let (manager, lease_log) =
            test_volume_leases_recording(stord_socket.clone(), cache.clone());
        let mock = Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(mock.clone()),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await
        .with_volume_leases(manager);
        rec.reconcile_vms().await.unwrap();

        assert!(
            mock.vms.lock().unwrap().is_empty(),
            "a VM must not be created from half-prepared resources"
        );
        assert_eq!(
            opens.detaches.lock().unwrap().as_slice(),
            [("vol-direct".to_string(), "vm-1".to_string())],
            "the already-attached volume must be detached"
        );
        assert_eq!(
            opens.closes.lock().unwrap().as_slice(),
            [("vol-direct".to_string(), "handle-vol-direct".to_string())],
            "its session must be closed before the failure propagates"
        );
        assert_eq!(
            lease_log
                .cp_releases
                .lock()
                .unwrap()
                .iter()
                .map(|(volume_id, epoch, _)| (volume_id.as_str(), *epoch))
                .collect::<Vec<_>>(),
            [("vol-static", 1), ("vol-direct", 1)],
            "the failed open's grant and the closed volume's lease are both released"
        );
        assert!(
            cache.lock().await.volume_handles.is_empty(),
            "the closed session's cached handle must be gone"
        );
    }

    /// Finding 2: a NIC attach failure unwinds the volumes that path already
    /// opened (the NIC itself was never attached, so it is not detached).
    #[tokio::test]
    async fn prepare_vm_unwinds_volumes_and_leases_when_a_nic_attach_fails() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = start_mock_stord(&stord_socket).await;
        let nwd_calls = start_mock_nwd(&nwd_socket).await;
        nwd_calls
            .fail_attach
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let cache = Arc::new(tokio::sync::Mutex::new(direct_test_cache()));
        let (manager, lease_log) =
            test_volume_leases_recording(stord_socket.clone(), cache.clone());
        let mock = Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(mock.clone()),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await
        .with_volume_leases(manager);
        rec.reconcile_vms().await.unwrap();

        assert!(mock.vms.lock().unwrap().is_empty());
        let mut detached = opens.detaches.lock().unwrap().clone();
        detached.sort();
        assert_eq!(
            detached,
            vec![
                ("vol-direct".to_string(), "vm-1".to_string()),
                ("vol-static".to_string(), "vm-1".to_string()),
            ],
            "both attached volumes must be detached"
        );
        let mut closed = opens.closes.lock().unwrap().clone();
        closed.sort();
        assert_eq!(
            closed,
            vec![
                ("vol-direct".to_string(), "handle-vol-direct".to_string()),
                ("vol-static".to_string(), "handle-vol-static".to_string()),
            ],
            "both sessions must be closed"
        );
        assert_eq!(
            lease_log.cp_releases.lock().unwrap().len(),
            2,
            "both committed leases must be released after their close"
        );
        assert!(cache.lock().await.volume_handles.is_empty());
        assert!(
            nwd_calls.detached_nics.lock().unwrap().is_empty(),
            "the NIC whose attach failed was never recorded as attached"
        );
    }

    /// Finding 2: a runtime create failure after a successful prepare gives
    /// the volumes, their leases and the attached NIC back, and drops the
    /// cache's attachment record so the next tick re-prepares from scratch.
    #[tokio::test]
    async fn reconcile_create_failure_unwinds_the_prepared_volumes_and_nic() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = start_mock_stord(&stord_socket).await;
        let nwd_calls = start_mock_nwd(&nwd_socket).await;

        let cache = Arc::new(tokio::sync::Mutex::new(direct_test_cache()));
        let (manager, lease_log) =
            test_volume_leases_recording(stord_socket.clone(), cache.clone());
        let mock = Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        *mock.fail_create.lock().unwrap() = true;
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(mock.clone()),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await
        .with_volume_leases(manager);
        rec.reconcile_vms().await.unwrap();

        assert!(mock.vms.lock().unwrap().is_empty());
        let mut detached = opens.detaches.lock().unwrap().clone();
        detached.sort();
        assert_eq!(
            detached,
            vec![
                ("vol-direct".to_string(), "vm-1".to_string()),
                ("vol-static".to_string(), "vm-1".to_string()),
            ],
            "both attached volumes must be detached"
        );
        assert_eq!(
            nwd_calls.detached_nics.lock().unwrap().as_slice(),
            ["vm-1-net-1::net-1".to_string()],
            "the attached NIC must be detached"
        );
        assert_eq!(
            lease_log.cp_releases.lock().unwrap().len(),
            2,
            "both committed leases must be released after their close"
        );
        let cache = cache.lock().await;
        assert!(cache.volume_handles.is_empty());
        assert!(
            cache.vm_attachment_state("vm-1").is_none(),
            "the unwound attachment record must not claim the volumes/NIC"
        );
    }

    /// #1036/#1015: a legacy reconcile create whose VM was materialised but
    /// whose boot failed must record the typed `BOOT_DID_NOT_EXECUTE`
    /// provenance, not the raw adapter error. The control plane's create
    /// correction keys its retention predicate on that exact code, so a raw
    /// string would detach a live boot volume. The materialised resources are
    /// retained here: the VM/attachments stay, nothing is detached/closed and
    /// no lease is released.
    #[tokio::test]
    async fn create_one_vm_boot_failure_records_typed_provenance_and_retains_resources() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = start_mock_stord(&stord_socket).await;
        let nwd_calls = start_mock_nwd(&nwd_socket).await;

        let mut raw_cache = direct_test_cache();
        let fragment = raw_cache.vm_fragments.get_mut("vm-1").expect("vm fragment");
        let mut spec: serde_json::Value =
            serde_json::from_slice(&fragment.spec_json).expect("parse spec");
        spec["desired_state"] = serde_json::json!("Running");
        fragment.spec_json = serde_json::to_vec(&spec).expect("encode spec");
        let spec_raw = fragment.spec_json.clone();
        let cache = Arc::new(tokio::sync::Mutex::new(raw_cache));

        let (manager, lease_log) =
            test_volume_leases_recording(stord_socket.clone(), cache.clone());
        let mock = Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        *mock.fail_start.lock().unwrap() = true;
        let vm_runtime = VmRuntime::new(mock.clone());
        create_one_vm(
            CreateInput {
                vm_id: "vm-1".to_string(),
                generation: "1".to_string(),
                spec_raw,
            },
            cache.clone(),
            vm_runtime.clone(),
            Arc::new(stord_socket),
            Arc::new(nwd_socket),
            Arc::new(dir.path().to_path_buf()),
            1,
            Arc::new(crate::stord_backend::StordBackendInfo::default()),
            Some(manager),
            crate::lifecycle_locks::VmLifecycleLocks::new(),
        )
        .await;

        assert_eq!(
            mock.start_calls.lock().unwrap().as_slice(),
            ["vm-1"],
            "the create must have attempted the boot"
        );
        assert!(
            mock.vms.lock().unwrap().contains_key("vm-1"),
            "the materialised VMM is retained for delete"
        );
        let record = vm_runtime.get("vm-1").await.expect("runtime record");
        assert_eq!(record.runtime_status, "Failed");
        assert_eq!(
            record.last_error.as_deref(),
            Some(RuntimeFailure::BootDidNotExecute.code()),
            "the recorded provenance must be the CP retention code, not the raw adapter error"
        );

        assert!(
            opens.detaches.lock().unwrap().is_empty(),
            "a materialised VM's disks must not be detached on a boot failure"
        );
        assert!(
            opens.closes.lock().unwrap().is_empty(),
            "its stord sessions must stay open for the retained VM"
        );
        assert!(
            nwd_calls.detached_nics.lock().unwrap().is_empty(),
            "its NICs must stay attached for the retained VM"
        );
        assert!(
            lease_log.cp_releases.lock().unwrap().is_empty(),
            "its volume leases must stay held for the retained VM"
        );
        let cache = cache.lock().await;
        assert!(
            !cache.volume_handles.is_empty(),
            "the retained attachment keeps its handles"
        );
        assert!(
            cache.vm_attachment_state("vm-1").is_some(),
            "the retained VM attachment stays visible for delete"
        );
    }

    /// Finding 3: a reconcile re-attach releases authority only after a
    /// confirmed close. A failed close keeps the lease hint so another node
    /// cannot write the export while the old session may still hold it.
    #[tokio::test]
    async fn reconcile_reattach_keeps_the_lease_when_the_close_fails() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;
        opens
            .fail_attach
            .store(true, std::sync::atomic::Ordering::SeqCst);
        opens
            .fail_close
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let cache = Arc::new(tokio::sync::Mutex::new(direct_test_cache()));
        {
            let mut cache = cache.lock().await;
            cache
                .volume_handles
                .insert("vol-direct".to_string(), "handle-vol-direct".to_string());
            cache
                .volume_handles
                .insert("vol-static".to_string(), "handle-vol-static".to_string());
        }
        let (manager, lease_log) =
            test_volume_leases_recording(stord_socket.clone(), cache.clone());
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await
        .with_volume_leases(manager);
        rec.reconcile_volumes().await.unwrap();

        assert!(
            lease_log.cp_releases.lock().unwrap().is_empty(),
            "an unconfirmed close must not release authority"
        );
        let cache = cache.lock().await;
        assert_eq!(
            cache.volume_handles.len(),
            2,
            "the pre-existing cached handles stay so the next tick retries"
        );
        assert_eq!(
            cache.volume_leases.get("vol-direct").map(|hint| hint.epoch),
            Some(1),
            "the lease hint survives a failed close"
        );
    }

    /// Finding 3: the confirmed-close path still releases authority, matching
    /// the create paths.
    #[tokio::test]
    async fn reconcile_reattach_releases_the_lease_after_a_confirmed_close() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;
        opens
            .fail_attach
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let cache = Arc::new(tokio::sync::Mutex::new(direct_test_cache()));
        {
            let mut cache = cache.lock().await;
            cache
                .volume_handles
                .insert("vol-direct".to_string(), "handle-vol-direct".to_string());
            cache
                .volume_handles
                .insert("vol-static".to_string(), "handle-vol-static".to_string());
        }
        let (manager, lease_log) =
            test_volume_leases_recording(stord_socket.clone(), cache.clone());
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await
        .with_volume_leases(manager);
        rec.reconcile_volumes().await.unwrap();

        let released = {
            let releases = lease_log.cp_releases.lock().unwrap();
            let mut released = releases
                .iter()
                .map(|(volume_id, epoch, _)| (volume_id.clone(), *epoch))
                .collect::<Vec<_>>();
            released.sort();
            released
        };
        assert_eq!(
            released,
            [("vol-direct".to_string(), 1), ("vol-static".to_string(), 1)],
            "each confirmed close releases the lease it opened"
        );
        assert!(cache.lock().await.volume_leases.is_empty());
    }

    #[tokio::test]
    async fn reconcile_volumes_reattach_threads_backend_class_from_spec() {
        // #379 PR 1 pin (A2): the re-attach loop's open resolves the class
        // from the volume's desired-state spec instead of the "local"
        // literal (absent → local). Both volumes carry cached handles, so
        // the loop re-opens exactly them. Red/green: reverting the A2 site
        // to the literal fails the vol-1 assertion.
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let mut cache = class_test_cache();
        cache
            .volume_handles
            .insert("vol-1".to_string(), "handle-vol-1".to_string());
        cache
            .volume_handles
            .insert("vol-2".to_string(), "handle-vol-2".to_string());
        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.reconcile_volumes().await.unwrap();

        let mut recorded = opens.opens.lock().unwrap().clone();
        recorded.sort();
        assert_eq!(
            recorded,
            vec![
                (
                    "vol-1".to_string(),
                    "lvm".to_string(),
                    "/dev/mapper/chv-vg-vol-1".to_string(),
                ),
                (
                    "vol-2".to_string(),
                    "local".to_string(),
                    // #533: the A2 re-attach (an agent restart with
                    // cached handles) already opens the RELATIVE
                    // `{volume_id}.img` — the carrier shape the
                    // standalone-attach fix aligns the A4 path with, so
                    // every open site now names the same file.
                    "vol-2.img".to_string(),
                ),
            ],
            "A2 must thread the disk spec's backend_class (defaulting to local when absent) and keep the relative `{{volume_id}}.img` re-attach locator"
        );
    }

    #[test]
    fn reattach_disk_refuses_to_guess_an_absent_desired_state_spec() {
        // The pair set and the disk-spec map come from the same cache, so an
        // absent entry is a bug. Defaulting it to `local` would silently
        // re-attach a fresh file under runtime_dir (ADR-031 §2), so the
        // resolution fails closed instead.
        let specs: std::collections::HashMap<(String, String), crate::spec::DiskSpec> =
            std::collections::HashMap::new();
        let error = Reconciler::reattach_disk("vm-1", "vol-1", &specs)
            .expect_err("an absent spec must fail the pass");
        let message = error.to_string();
        assert!(message.contains("vm-1"), "{message}");
        assert!(message.contains("vol-1"), "{message}");
        assert!(
            message.contains("refusing to guess its backend class"),
            "{message}"
        );
    }

    #[tokio::test]
    async fn reconcile_volumes_fails_the_pass_on_invalid_locator_options() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let mut cache = class_test_cache();
        cache
            .vm_fragments
            .get_mut("vm-1")
            .expect("vm-1 fragment")
            .spec_json = br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-bad","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"vmdk","migratable":true}}],"nics":[]}"#.to_vec();
        cache
            .volume_handles
            .insert("vol-bad".to_string(), "handle-vol-bad".to_string());
        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;

        let error = rec
            .reconcile_volumes()
            .await
            .expect_err("invalid locator options must fail the pass");
        let message = error.to_string();
        assert!(message.contains("vol-bad"), "{message}");
        assert!(message.contains("nfs.image_type"), "{message}");
        assert!(message.contains("vmdk"), "{message}");
        assert!(
            opens.opens.lock().unwrap().is_empty(),
            "no open may be attempted for a disk with invalid locator options"
        );
    }

    #[tokio::test]
    async fn reconcile_volumes_fails_the_pass_when_nfs_identity_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let mut cache = class_test_cache();
        cache
            .vm_fragments
            .get_mut("vm-1")
            .expect("vm-1 fragment")
            .spec_json = br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-nfs","backend_class":"nfs"}],"nics":[]}"#.to_vec();
        cache
            .volume_handles
            .insert("vol-nfs".to_string(), "handle-vol-nfs".to_string());
        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;

        let error = rec
            .reconcile_volumes()
            .await
            .expect_err("a class-nfs disk without its export identity must fail the pass");
        let message = error.to_string();
        assert!(message.contains("vol-nfs"), "{message}");
        assert!(
            message.contains("class nfs requires the export identity"),
            "{message}"
        );
        assert!(
            opens.opens.lock().unwrap().is_empty(),
            "no open may be attempted without the export identity"
        );
    }

    #[tokio::test]
    async fn reconcile_volumes_fails_the_pass_on_an_unsafe_nfs_volume_id() {
        // The reconcile path parses a desired-state spec without running
        // VmSpec::validate, so the nfs locator seam is the load-bearing
        // guard against joining `../x` into the export mount.
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let mut cache = class_test_cache();
        cache
            .vm_fragments
            .get_mut("vm-1")
            .expect("vm-1 fragment")
            .spec_json = br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"../escape","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}],"nics":[]}"#.to_vec();
        cache
            .volume_handles
            .insert("../escape".to_string(), "handle-escape".to_string());
        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;

        let error = rec
            .reconcile_volumes()
            .await
            .expect_err("an unsafe volume id must fail the pass");
        assert!(error.to_string().contains("not a safe id"), "{error}");
        assert!(
            opens.opens.lock().unwrap().is_empty(),
            "no open may be attempted for an unsafe volume id"
        );
    }

    #[tokio::test]
    async fn reconcile_volumes_reattach_forwards_the_nfs_export_identity() {
        // E07.2b: a restart with an `nfs` disk must re-open it with the
        // full export identity, not guess it from the class alone.
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let mut cache = class_test_cache();
        cache
            .vm_fragments
            .get_mut("vm-1")
            .expect("vm-1 fragment")
            .spec_json = br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-nfs","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}],"nics":[]}"#.to_vec();
        cache
            .volume_handles
            .insert("vol-nfs".to_string(), "handle-vol-nfs".to_string());
        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            stord_socket.clone(),
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await
        .with_volume_leases(test_volume_leases(stord_socket));
        rec.reconcile_volumes().await.unwrap();

        assert_eq!(
            opens.opens.lock().unwrap().as_slice(),
            [(
                "vol-nfs".to_string(),
                "nfs".to_string(),
                "/mnt/chv-shared/vol-nfs.img".to_string(),
            )]
        );
        let options = opens.open_options.lock().unwrap();
        let options = options.first().expect("one re-attach open");
        assert_eq!(
            options.get("nfs_mount_path").map(String::as_str),
            Some("/mnt/chv-shared")
        );
        assert_eq!(
            options.get("nfs_fsid").map(String::as_str),
            Some("00000000000000ab")
        );
        assert_eq!(options.get("image_type").map(String::as_str), Some("raw"));
        assert_eq!(options.get("migratable").map(String::as_str), Some("true"));
    }

    /// E07 review finding 2: a second reconcile pass over an already-live
    /// `nfs` open must not re-enter the grant. Same-epoch re-entry is
    /// idempotent at the CP but increments the local `live_opens`; repeated
    /// passes would leave phantom opens that a single confirmed close cannot
    /// release. The first pass still opens exactly once.
    #[tokio::test]
    async fn reconcile_reattach_skips_a_volume_with_a_live_open() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let mut cache = class_test_cache();
        cache
            .vm_fragments
            .get_mut("vm-1")
            .expect("vm-1 fragment")
            .spec_json = br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-nfs","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}],"nics":[]}"#.to_vec();
        cache
            .volume_handles
            .insert("vol-nfs".to_string(), "handle-vol-nfs".to_string());
        let cache = Arc::new(tokio::sync::Mutex::new(cache));
        let (manager, lease_log) =
            test_volume_leases_recording(stord_socket.clone(), cache.clone());
        let lease_manager = manager.clone();
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await
        .with_volume_leases(manager);

        rec.reconcile_volumes().await.unwrap();
        rec.reconcile_volumes().await.unwrap();

        assert_eq!(
            opens.opens.lock().unwrap().len(),
            1,
            "the second pass must not re-open or re-enter the same live grant"
        );
        assert!(
            lease_manager.has_live_open("vol-nfs"),
            "the first pass left one confirmed live open"
        );
        assert_eq!(
            cache
                .lock()
                .await
                .volume_leases
                .get("vol-nfs")
                .map(|hint| hint.epoch),
            Some(1),
            "the hint still names the live epoch"
        );

        // One confirmed close must now release the single grant; an inflated
        // live-open count would keep it held.
        lease_manager
            .release("vol-nfs", REASON_VM_DELETE)
            .await
            .expect("confirmed close releases the lease");
        assert_eq!(
            lease_log.cp_releases.lock().unwrap().as_slice(),
            [("vol-nfs".to_string(), 1, REASON_VM_DELETE.to_string())],
            "exactly one release is required for the one live open"
        );
        assert!(!lease_manager.has_live_open("vol-nfs"));
        assert!(!cache.lock().await.volume_leases.contains_key("vol-nfs"));
    }

    /// #711 review: the A2 re-attach loop must unwind the session its own
    /// open just created when the in-band attach fails, matching the create
    /// paths; otherwise a stray `open` row can outlive the retry.
    #[tokio::test]
    async fn reconcile_volumes_closes_sessions_when_reattach_fails_in_band() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;
        opens
            .fail_attach
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let mut cache = class_test_cache();
        cache
            .volume_handles
            .insert("vol-1".to_string(), "handle-vol-1".to_string());
        cache
            .volume_handles
            .insert("vol-2".to_string(), "handle-vol-2".to_string());
        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.reconcile_volumes().await.unwrap();

        let mut closed = opens.closes.lock().unwrap().clone();
        closed.sort();
        assert_eq!(
            closed,
            vec![
                ("vol-1".to_string(), "handle-vol-1".to_string()),
                ("vol-2".to_string(), "handle-vol-2".to_string()),
            ],
            "each failed re-attach must close the session it opened"
        );
    }

    struct ReattachFixture {
        opens: StordOpenLog,
        cache: Arc<tokio::sync::Mutex<NodeCache>>,
        manager: VolumeLeaseManager,
        lease_log: Arc<TestLeaseLog>,
        rec: Reconciler,
    }

    /// A legacy reconciler over an `nfs` volume pair (`vm-1`, `vol-nfs`) with
    /// a pre-existing cached handle, plus a mock stord that records opens,
    /// attaches, and closes. Models a restart where the handle survived but
    /// the per-process live-open accounting has to be rebuilt.
    async fn nfs_reattach_fixture() -> (tempfile::TempDir, ReattachFixture) {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let mut cache = class_test_cache();
        cache
            .vm_fragments
            .get_mut("vm-1")
            .expect("vm-1 fragment")
            .spec_json = br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-nfs","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}],"nics":[]}"#.to_vec();
        cache
            .volume_handles
            .insert("vol-nfs".to_string(), "handle-vol-nfs".to_string());
        let cache = Arc::new(tokio::sync::Mutex::new(cache));
        let (manager, lease_log) =
            test_volume_leases_recording(stord_socket.clone(), cache.clone());
        let rec = Reconciler::new_legacy(
            cache.clone(),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await
        .with_volume_leases(manager.clone());
        (
            dir,
            ReattachFixture {
                opens,
                cache,
                manager,
                lease_log,
                rec,
            },
        )
    }

    /// E07 review finding 2: an open that succeeded followed by a failed
    /// attach whose unwind could not close the session used to be skipped
    /// forever (`has_live_open` alone). The next pass must repair the
    /// attachment on the **cached** session — no second open, no second grant
    /// — and only then become a steady-state skip.
    #[tokio::test]
    async fn reconcile_repairs_a_failed_attach_that_could_not_close() {
        let (_dir, mut fx) = nfs_reattach_fixture().await;
        fx.opens
            .fail_attach
            .store(true, std::sync::atomic::Ordering::SeqCst);
        fx.opens
            .fail_close
            .store(true, std::sync::atomic::Ordering::SeqCst);

        fx.rec.reconcile_volumes().await.unwrap();

        assert_eq!(fx.opens.opens.lock().unwrap().len(), 1, "one open");
        assert_eq!(
            fx.opens.attaches.lock().unwrap().len(),
            1,
            "the first attach failed"
        );
        assert_eq!(fx.opens.closes.lock().unwrap().len(), 1, "one close");
        assert!(fx.manager.has_live_open("vol-nfs"));
        assert!(
            !fx.manager.is_attached("vol-nfs", "vm-1"),
            "a failed attach must not be recorded as attached"
        );
        assert_eq!(fx.lease_log.cp_acquires.lock().unwrap().len(), 1);

        // Recovery pass: the cached session accepts the attach.
        fx.opens
            .fail_attach
            .store(false, std::sync::atomic::Ordering::SeqCst);
        fx.opens
            .fail_close
            .store(false, std::sync::atomic::Ordering::SeqCst);
        fx.rec.reconcile_volumes().await.unwrap();

        assert_eq!(
            fx.opens.opens.lock().unwrap().len(),
            1,
            "repair must reuse the cached session, not open a second one"
        );
        assert_eq!(
            fx.lease_log.cp_acquires.lock().unwrap().len(),
            1,
            "repair must not acquire a second grant"
        );
        assert_eq!(
            fx.opens.attaches.lock().unwrap().as_slice(),
            [
                (
                    "vol-nfs".to_string(),
                    "vm-1".to_string(),
                    "handle-vol-nfs".to_string()
                ),
                (
                    "vol-nfs".to_string(),
                    "vm-1".to_string(),
                    "handle-vol-nfs".to_string()
                ),
            ],
            "the repair attaches through the cached handle"
        );
        assert!(fx.manager.is_attached("vol-nfs", "vm-1"));
        assert_eq!(
            fx.cache
                .lock()
                .await
                .volume_handles
                .get("vol-nfs")
                .map(String::as_str),
            Some("handle-vol-nfs"),
            "the confirmed handle stays cached"
        );

        // Steady state: the confirmed pair is skipped, exactly like the
        // pre-existing two-pass idempotence test.
        fx.rec.reconcile_volumes().await.unwrap();
        assert_eq!(fx.opens.opens.lock().unwrap().len(), 1);
        assert_eq!(fx.opens.attaches.lock().unwrap().len(), 2);

        // One confirmed close releases the single underlying grant.
        fx.manager
            .release("vol-nfs", REASON_VM_DELETE)
            .await
            .expect("confirmed close releases the lease");
        assert_eq!(
            fx.lease_log.cp_releases.lock().unwrap().len(),
            1,
            "repair did not inflate the live-open count"
        );
    }

    /// A stale cached session (`NOT_FOUND`) cannot be repaired in place: it
    /// must be closed and released through the normal confirmed path, then the
    /// same pass falls through to a full open + attach.
    #[tokio::test]
    async fn reconcile_closes_a_stale_session_and_falls_through_to_a_full_open() {
        let (_dir, mut fx) = nfs_reattach_fixture().await;
        fx.opens
            .fail_attach
            .store(true, std::sync::atomic::Ordering::SeqCst);
        fx.opens
            .fail_close
            .store(true, std::sync::atomic::Ordering::SeqCst);
        fx.rec.reconcile_volumes().await.unwrap();
        assert!(fx.manager.has_live_open("vol-nfs"));
        assert_eq!(fx.opens.opens.lock().unwrap().len(), 1);

        // The cached handle is now gone at stord; repair answers NOT_FOUND.
        // Consuming the marker models a fresh handle from the re-open.
        fx.opens
            .fail_attach
            .store(false, std::sync::atomic::Ordering::SeqCst);
        fx.opens
            .fail_close
            .store(false, std::sync::atomic::Ordering::SeqCst);
        fx.opens
            .stale_handles
            .lock()
            .unwrap()
            .insert("handle-vol-nfs".to_string());
        fx.rec.reconcile_volumes().await.unwrap();

        assert!(
            fx.opens
                .closes
                .lock()
                .unwrap()
                .contains(&("vol-nfs".to_string(), "handle-vol-nfs".to_string())),
            "the stale session is closed through the confirmed path"
        );
        assert_eq!(
            fx.lease_log.cp_releases.lock().unwrap().len(),
            1,
            "authority is released only after the stale close is confirmed"
        );
        assert_eq!(
            fx.opens.opens.lock().unwrap().len(),
            2,
            "the fall-through opens a fresh session"
        );
        assert_eq!(
            fx.lease_log.cp_acquires.lock().unwrap().len(),
            2,
            "the fresh session takes a new grant"
        );
        assert!(fx.manager.is_attached("vol-nfs", "vm-1"));
    }

    /// A confirmed detach clears the per-pair attachment proof, so the next
    /// pass re-attaches instead of assuming the pair is still served.
    #[tokio::test]
    async fn confirmed_detach_lets_the_next_pass_reattach() {
        let (_dir, mut fx) = nfs_reattach_fixture().await;
        fx.rec.reconcile_volumes().await.unwrap();
        assert!(fx.manager.is_attached("vol-nfs", "vm-1"));
        assert_eq!(fx.opens.opens.lock().unwrap().len(), 1);

        // This is exactly what the detach/cleanup/unwind paths call after a
        // confirmed `detach_volume_from_vm`.
        fx.manager.mark_detached("vol-nfs", "vm-1");
        assert!(!fx.manager.is_attached("vol-nfs", "vm-1"));

        fx.rec.reconcile_volumes().await.unwrap();

        assert_eq!(
            fx.opens.opens.lock().unwrap().len(),
            1,
            "the session is still live, so the re-attach reuses it"
        );
        assert_eq!(
            fx.opens.attaches.lock().unwrap().len(),
            2,
            "the next pass re-attaches after the confirmed detach"
        );
        assert!(fx.manager.is_attached("vol-nfs", "vm-1"));
    }

    fn network_fragment_cache(firewall_rules: &str) -> NodeCache {
        use crate::cache::DesiredStateFragment;
        NodeCache {
            node_state: "TenantReady".to_string(),
            network_fragments: {
                let mut m = HashMap::new();
                m.insert(
                    "net-1".to_string(),
                    DesiredStateFragment {
                        id: "net-1".to_string(),
                        kind: "network".to_string(),
                        generation: "1".to_string(),
                        spec_json: format!(
                            r#"{{"cidr":"10.0.0.0/24","firewall_rules":{firewall_rules}}}"#
                        )
                        .into_bytes(),
                        policy_json: vec![],
                        updated_at: "2024-01-01T00:00:00Z".to_string(),
                        updated_by: "cp".to_string(),
                    },
                );
                m
            },
            ..Default::default()
        }
    }

    async fn reconcile_network_with_spec_json_result(
        spec_json: &str,
    ) -> (NwdCallLog, Result<(), ChvError>) {
        use crate::cache::DesiredStateFragment;
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        let calls = start_mock_nwd(&nwd_socket).await;
        let cache = NodeCache {
            node_state: "TenantReady".to_string(),
            network_fragments: {
                let mut m = HashMap::new();
                m.insert(
                    "net-1".to_string(),
                    DesiredStateFragment {
                        id: "net-1".to_string(),
                        kind: "network".to_string(),
                        generation: "1".to_string(),
                        spec_json: spec_json.as_bytes().to_vec(),
                        policy_json: vec![],
                        updated_at: "2024-01-01T00:00:00Z".to_string(),
                        updated_by: "cp".to_string(),
                    },
                );
                m
            },
            ..Default::default()
        };
        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        let result = rec.reconcile_networks().await;
        (calls, result)
    }

    async fn reconcile_network_with_spec_json(spec_json: &str) -> NwdCallLog {
        let (calls, result) = reconcile_network_with_spec_json_result(spec_json).await;
        result.unwrap();
        calls
    }

    #[tokio::test]
    async fn reconcile_networks_propagates_fragment_mtu_to_topology_and_dhcp() {
        let calls = reconcile_network_with_spec_json(
            r#"{"cidr":"10.0.0.0/24","mtu":1400,"dhcp_enabled":true,"dhcp_scope":{"range_start":"10.0.0.50","range_end":"10.0.0.100","dns_servers":["1.1.1.1"]}}"#,
        )
        .await;
        assert_eq!(
            calls.topology_mtus.lock().unwrap().as_slice(),
            [("net-1".to_string(), 1400)]
        );
        assert_eq!(
            calls.dhcp_mtus.lock().unwrap().as_slice(),
            [("net-1".to_string(), 1400)],
            "reconcile DHCP scope must use the fragment effective MTU, not 0"
        );

        let calls = reconcile_network_with_spec_json(
            r#"{"cidr":"10.0.0.0/24","dhcp_enabled":true,"dhcp_scope":{"range_start":"10.0.0.50","range_end":"10.0.0.100","dns_servers":["1.1.1.1"]}}"#,
        )
        .await;
        assert_eq!(
            calls.topology_mtus.lock().unwrap().as_slice(),
            [("net-1".to_string(), 0)]
        );
        assert_eq!(
            calls.dhcp_mtus.lock().unwrap().as_slice(),
            [("net-1".to_string(), 0)],
            "unspecified fragment MTU must let nwd resolve the effective MTU"
        );
    }

    #[tokio::test]
    async fn reconcile_networks_rejects_malformed_fragment_mtu_before_nwd() {
        for raw_mtu in ["4294968696", "\"1400\""] {
            let spec = format!(
                r#"{{"cidr":"10.0.0.0/24","mtu":{raw_mtu},"dhcp_enabled":true,"dhcp_scope":{{"range_start":"10.0.0.50","range_end":"10.0.0.100","dns_servers":["1.1.1.1"]}}}}"#
            );
            let (calls, result) = reconcile_network_with_spec_json_result(&spec).await;
            let error = result.expect_err("malformed fragment MTU must fail closed");
            let ChvError::InvalidArgument { field, .. } = &error else {
                panic!("expected InvalidArgument, got {error:?}");
            };
            assert_eq!(field, "network.mtu");
            assert!(calls.ensured_networks.lock().unwrap().is_empty());
            assert!(calls.topology_mtus.lock().unwrap().is_empty());
            assert!(calls.dhcp_mtus.lock().unwrap().is_empty());
            assert!(calls.firewall_calls.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn reconcile_networks_does_not_dispatch_empty_firewall_ruleset() {
        // #360 pin: a semantically empty firewall_rules in a network
        // fragment must NOT reach nwd's set_firewall_policy — nwd's engine
        // engages default-deny even for an empty ruleset, which would cut
        // the network's guests off entirely (including DHCP). The topology
        // ensure is asserted alongside so the skip can never pass vacuously
        // (e.g. because the loop exited before reaching nwd).
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        let calls = start_mock_nwd(&nwd_socket).await;

        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(network_fragment_cache("[]"))),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.reconcile_networks().await.unwrap();

        // The loop reached nwd and ensured net-1's topology...
        assert_eq!(calls.ensured_networks.lock().unwrap().as_slice(), ["net-1"]);
        // ...but no firewall policy was dispatched for it.
        assert!(
            calls.firewall_calls.lock().unwrap().is_empty(),
            "an empty ruleset must never be dispatched to nwd's set_firewall_policy"
        );
    }

    #[tokio::test]
    async fn reconcile_networks_still_dispatches_non_empty_firewall_ruleset() {
        // The #360 guard must not over-fire: a real ruleset keeps flowing to
        // nwd byte-identically (same network, same serialized policy).
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        let calls = start_mock_nwd(&nwd_socket).await;

        let rules = r#"[{"direction":"ingress","action":"accept","protocol":"icmp"}]"#;
        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(network_fragment_cache(rules))),
            VmRuntime::new(std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            )),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.reconcile_networks().await.unwrap();

        assert_eq!(calls.ensured_networks.lock().unwrap().as_slice(), ["net-1"]);
        let firewall_calls = calls.firewall_calls.lock().unwrap();
        assert_eq!(
            firewall_calls.len(),
            1,
            "a non-empty ruleset must still be dispatched exactly once"
        );
        assert_eq!(firewall_calls[0].0, "net-1");
        assert_eq!(
            firewall_calls[0].1,
            serde_json::to_vec(&serde_json::json!([{
                "direction": "ingress",
                "action": "accept",
                "protocol": "icmp"
            }]))
            .unwrap()
        );
    }

    #[tokio::test]
    async fn reconciler_deletes_orphan_vm() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let runtime = VmRuntime::new(mock.clone());
        let config = VmConfig {
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            balloon: None,
            vm_id: "vm-orphan".to_string(),
            cpus: 1,
            memory_bytes: 512,
            topology: None,
            core_scheduling: None,
            kernel_path: PathBuf::from("/dev/null"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: dir.path().join("vms/vm-orphan/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform_identity: None,

            boot_mode: None,
            initramfs_path: None,
            cmdline: None,
            boot_identity: None,
        };
        runtime
            .create_vm("vm-orphan", "1", &config, None)
            .await
            .unwrap();

        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(empty_cache())),
            runtime,
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.reconcile_vms().await.unwrap();

        assert!(mock.vms.lock().unwrap().get("vm-orphan").is_none());
    }

    #[tokio::test]
    async fn draining_with_running_vms_requests_migrations() {
        let dir = tempfile::tempdir().unwrap();
        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let runtime = VmRuntime::new(mock.clone());

        // Create two VMs in "Running" and "Created" states
        let config1 = VmConfig {
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            balloon: None,
            vm_id: "vm-drain-1".to_string(),
            cpus: 1,
            memory_bytes: 512,
            topology: None,
            core_scheduling: None,
            kernel_path: PathBuf::from("/dev/null"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: dir.path().join("vms/vm-drain-1/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform_identity: None,

            boot_mode: None,
            initramfs_path: None,
            cmdline: None,
            boot_identity: None,
        };
        runtime
            .create_vm("vm-drain-1", "1", &config1, None)
            .await
            .unwrap();
        runtime.start_vm("vm-drain-1", None).await.unwrap();

        let config2 = VmConfig {
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            balloon: None,
            vm_id: "vm-drain-2".to_string(),
            cpus: 1,
            memory_bytes: 512,
            topology: None,
            core_scheduling: None,
            kernel_path: PathBuf::from("/dev/null"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: dir.path().join("vms/vm-drain-2/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform_identity: None,

            boot_mode: None,
            initramfs_path: None,
            cmdline: None,
            boot_identity: None,
        };
        runtime
            .create_vm("vm-drain-2", "1", &config2, None)
            .await
            .unwrap();
        // vm-drain-2 stays in "Created" status (also eligible for drain)

        let mut cache = NodeCache {
            node_state: "Draining".to_string(),
            node_id: "test-node".to_string(),
            ..Default::default()
        };
        // Transition to Draining via valid path
        cache.node_state = NodeState::Draining.as_str().to_string();

        let cache = Arc::new(tokio::sync::Mutex::new(cache));
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            runtime,
            PathBuf::from("/tmp/fake-stord.sock"),
            PathBuf::from("/tmp/fake-nwd.sock"),
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;

        rec.run_once().await.unwrap();

        // Both VMs should be in drain_requested_vms
        assert!(rec.drain_requested_vms.contains("vm-drain-1"));
        assert!(rec.drain_requested_vms.contains("vm-drain-2"));

        // Pending messages should have been enqueued for both VMs
        let c = cache.lock().await;
        let pending = c.pending_control_plane_messages();
        assert!(
            pending.len() >= 2,
            "expected at least 2 pending messages, got {}",
            pending.len()
        );
    }

    #[tokio::test]
    async fn draining_with_no_vms_transitions_to_maintenance() {
        let dir = tempfile::tempdir().unwrap();
        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let runtime = VmRuntime::new(mock.clone());

        // No VMs in the runtime

        let cache = NodeCache {
            node_state: NodeState::Draining.as_str().to_string(),
            node_id: "test-node".to_string(),
            ..Default::default()
        };

        let cache = Arc::new(tokio::sync::Mutex::new(cache));
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            runtime,
            PathBuf::from("/tmp/fake-stord.sock"),
            PathBuf::from("/tmp/fake-nwd.sock"),
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;

        rec.run_once().await.unwrap();

        // Should transition to Maintenance
        assert_eq!(rec.current_state().await, NodeState::Maintenance);
        // drain_requested_vms should be cleared
        assert!(rec.drain_requested_vms.is_empty());
    }

    #[tokio::test]
    async fn draining_skips_already_requested_vms() {
        let dir = tempfile::tempdir().unwrap();
        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let runtime = VmRuntime::new(mock.clone());

        // Create a running VM
        let config = VmConfig {
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            balloon: None,
            vm_id: "vm-already".to_string(),
            cpus: 1,
            memory_bytes: 512,
            topology: None,
            core_scheduling: None,
            kernel_path: PathBuf::from("/dev/null"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: dir.path().join("vms/vm-already/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform_identity: None,

            boot_mode: None,
            initramfs_path: None,
            cmdline: None,
            boot_identity: None,
        };
        runtime
            .create_vm("vm-already", "1", &config, None)
            .await
            .unwrap();
        runtime.start_vm("vm-already", None).await.unwrap();

        let cache = NodeCache {
            node_state: NodeState::Draining.as_str().to_string(),
            node_id: "test-node".to_string(),
            ..Default::default()
        };

        let cache = Arc::new(tokio::sync::Mutex::new(cache));
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            runtime,
            PathBuf::from("/tmp/fake-stord.sock"),
            PathBuf::from("/tmp/fake-nwd.sock"),
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;

        // Pre-populate drain_requested_vms — as if we already requested this VM
        rec.drain_requested_vms.insert("vm-already".to_string());

        rec.run_once().await.unwrap();

        // Should still contain the VM (not removed)
        assert!(rec.drain_requested_vms.contains("vm-already"));

        // No NEW pending messages should be enqueued (since it was already requested)
        let c = cache.lock().await;
        let pending = c.pending_control_plane_messages();
        assert_eq!(
            pending.len(),
            0,
            "expected 0 pending messages for already-requested VM, got {}",
            pending.len()
        );
    }

    #[tokio::test]
    async fn reconciler_starts_stopped_vm() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let runtime = VmRuntime::new(mock.clone());
        let config = VmConfig {
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            balloon: None,
            vm_id: "vm-1".to_string(),
            cpus: 1,
            memory_bytes: 1024,
            topology: None,
            core_scheduling: None,
            kernel_path: PathBuf::from("/dev/null"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: dir.path().join("vms/vm-1/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform_identity: None,

            boot_mode: None,
            initramfs_path: None,
            cmdline: None,
            boot_identity: None,
        };
        runtime.create_vm("vm-1", "1", &config, None).await.unwrap();
        runtime.stop_vm("vm-1", false, None).await.unwrap();
        assert_eq!(runtime.get("vm-1").await.unwrap().runtime_status, "Stopped");

        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(test_cache())),
            runtime,
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.reconcile_vms().await.unwrap();

        assert_eq!(
            rec.vm_runtime().get("vm-1").await.unwrap().runtime_status,
            "Running"
        );
    }

    /// #1032: an automatic desired-Running reconcile whose boot liveness times
    /// out records the exact typed code (no Display prefix) so the control
    /// plane's retention predicate still matches; unrelated start errors keep
    /// their existing text.
    #[tokio::test]
    async fn reconcile_vms_records_exact_boot_liveness_code() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let runtime = VmRuntime::new(mock.clone());
        let config = VmConfig {
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            balloon: None,
            vm_id: "vm-1".to_string(),
            cpus: 1,
            memory_bytes: 1024,
            topology: None,
            core_scheduling: None,
            kernel_path: PathBuf::from("/dev/null"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: dir.path().join("vms/vm-1/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform_identity: None,

            boot_mode: None,
            initramfs_path: None,
            cmdline: None,
            boot_identity: None,
        };
        runtime.create_vm("vm-1", "1", &config, None).await.unwrap();
        runtime.stop_vm("vm-1", false, None).await.unwrap();
        *mock.boot_did_not_execute.lock().unwrap() = true;

        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(test_cache())),
            runtime.clone(),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.reconcile_vms().await.unwrap();

        let record = runtime.get("vm-1").await.expect("runtime record");
        assert_eq!(record.runtime_status, "Failed");
        assert_eq!(record.health_status, "Unhealthy");
        assert_eq!(
            record.last_error.as_deref(),
            Some(RuntimeFailure::BootDidNotExecute.code()),
            "reconcile must store the exact BOOT_DID_NOT_EXECUTE code, never the Display text"
        );
    }

    /// E07 D-CL1 rule 3: legacy reconcile must never start or re-create a VM
    /// that lease-loss enforcement fenced, whatever the fence action. This is
    /// the "no auto-resume" half of the enforcement ladder; the fence is only
    /// lifted by an explicit successful StartVm/RebootVm or a delete.
    #[tokio::test]
    async fn lease_fenced_vm_is_neither_started_nor_recreated() {
        use crate::cache::{LeaseFence, LeaseFenceAction};

        for action in [
            LeaseFenceAction::Paused,
            LeaseFenceAction::Stopped,
            LeaseFenceAction::Unfenced,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let stord_socket = dir.path().join("stord.sock");
            let nwd_socket = dir.path().join("nwd.sock");
            start_mock_stord(&stord_socket).await;
            start_mock_nwd(&nwd_socket).await;

            // Branch 1: a Stopped VM that desired-state Running would
            // normally be started.
            let mock = std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            );
            let runtime = VmRuntime::new(mock);
            let config = VmConfig {
                max_vcpus: None,
                max_memory_bytes: None,
                memory_hotplug_method: None,
                balloon: None,
                vm_id: "vm-1".to_string(),
                cpus: 1,
                memory_bytes: 1024,
                topology: None,
                core_scheduling: None,
                kernel_path: PathBuf::from("/dev/null"),
                firmware_path: None,
                disks: vec![],
                nics: vec![],
                api_socket_path: dir.path().join("vms/vm-1/vm.sock"),
                cloud_init_userdata: None,
                hypervisor_overrides: None,
                vsock: None,
                platform_identity: None,

                boot_mode: None,
                initramfs_path: None,
                cmdline: None,
                boot_identity: None,
            };
            runtime.create_vm("vm-1", "1", &config, None).await.unwrap();
            runtime.stop_vm("vm-1", false, None).await.unwrap();

            let mut cache = test_cache();
            cache.record_lease_fence(
                "vm-1",
                LeaseFence {
                    volume_id: "vol-1".to_string(),
                    epoch: 7,
                    action,
                    at_unix_ms: 1_700_000_000_000,
                    authorized_operation_id: None,
                    resume_authorized_operation_id: None,
                },
            );
            let mut rec = Reconciler::new_legacy(
                Arc::new(tokio::sync::Mutex::new(cache)),
                runtime,
                stord_socket.clone(),
                nwd_socket.clone(),
                dir.path().to_path_buf(),
                Arc::new(MigrationTaskRegistry::new()),
            )
            .await;
            rec.reconcile_vms().await.unwrap();
            assert_eq!(
                rec.vm_runtime().get("vm-1").await.unwrap().runtime_status,
                "Stopped",
                "{action:?}: a fenced VM must not be started"
            );

            // Branch 2: a Failed VM that the recovery branch would normally
            // delete, re-create, and start.
            let mock = std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            );
            let runtime = VmRuntime::new(mock);
            runtime.create_vm("vm-1", "1", &config, None).await.unwrap();
            runtime
                .record_failure("vm-1", "1", "injected create failure")
                .await;
            assert_eq!(runtime.get("vm-1").await.unwrap().runtime_status, "Failed");

            let mut cache = test_cache();
            cache.record_lease_fence(
                "vm-1",
                LeaseFence {
                    volume_id: "vol-1".to_string(),
                    epoch: 7,
                    action,
                    at_unix_ms: 1_700_000_000_000,
                    authorized_operation_id: None,
                    resume_authorized_operation_id: None,
                },
            );
            let mut rec = Reconciler::new_legacy(
                Arc::new(tokio::sync::Mutex::new(cache)),
                runtime,
                stord_socket.clone(),
                nwd_socket.clone(),
                dir.path().to_path_buf(),
                Arc::new(MigrationTaskRegistry::new()),
            )
            .await;
            rec.reconcile_vms().await.unwrap();
            assert_eq!(
                rec.vm_runtime().get("vm-1").await.unwrap().runtime_status,
                "Failed",
                "{action:?}: the Failed-recovery branch must not re-create a fenced VM"
            );

            // Branch 3: the desired VM is absent from the runtime, so the
            // CREATE pass (which has no runtime record to consult) would
            // normally provision and boot it from the fragment.
            let mock = std::sync::Arc::new(
                chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
            );
            let runtime = VmRuntime::new(mock.clone());
            let mut cache = test_cache();
            cache.record_lease_fence(
                "vm-1",
                LeaseFence {
                    volume_id: "vol-1".to_string(),
                    epoch: 7,
                    action,
                    at_unix_ms: 1_700_000_000_000,
                    authorized_operation_id: None,
                    resume_authorized_operation_id: None,
                },
            );
            let mut rec = Reconciler::new_legacy(
                Arc::new(tokio::sync::Mutex::new(cache)),
                runtime,
                stord_socket,
                nwd_socket,
                dir.path().to_path_buf(),
                Arc::new(MigrationTaskRegistry::new()),
            )
            .await;
            rec.reconcile_vms().await.unwrap();
            assert!(
                mock.vms.lock().unwrap().get("vm-1").is_none(),
                "{action:?}: the create pass must not provision or boot a fenced VM"
            );
        }
    }

    /// Build the E09 standby fragment: every disk is `nfs` and carries
    /// `lease_purpose = "handoff_prepare"`, exactly what the CP writes for a
    /// migration destination.
    fn standby_fragment_spec() -> Vec<u8> {
        br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-nfs","backend_class":"nfs","lease_purpose":"handoff_prepare","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}],"nics":[]}"#.to_vec()
    }

    /// E09 §5.6: a destination standby is created (it must exist before
    /// `receive-migration`) but never booted. The prepared `handoff_prepare`
    /// hint gates the automatic start in the CREATE pass *and* on the next
    /// tick's existing-VM path; neither skip may record a failure.
    #[tokio::test]
    async fn prepared_handoff_standby_is_created_but_not_started() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let mut cache = test_cache();
        cache
            .vm_fragments
            .get_mut("vm-1")
            .expect("vm-1 fragment")
            .spec_json = standby_fragment_spec();
        let cache = Arc::new(tokio::sync::Mutex::new(cache));
        let (manager, _lease_log) =
            test_volume_leases_recording(stord_socket.clone(), cache.clone());

        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let runtime = VmRuntime::new(mock.clone());
        let mut rec = Reconciler::new_legacy(
            cache.clone(),
            runtime,
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await
        .with_volume_leases(manager);

        rec.reconcile_vms().await.unwrap();

        assert!(
            mock.vms.lock().unwrap().contains_key("vm-1"),
            "the create pass must still create the standby destination"
        );
        let prepared_hint = cache.lock().await.vm_has_prepared_hint("vm-1");
        assert!(
            prepared_hint.is_some(),
            "the standby open must leave a prepared handoff hint"
        );
        assert_eq!(
            rec.vm_runtime().get("vm-1").await.unwrap().runtime_status,
            "Created",
            "the automatic create pass must not boot a prepared standby"
        );
        assert_eq!(
            rec.vm_runtime().consecutive_failures("vm-1").await,
            0,
            "skipping the start is not a failure"
        );

        // Next tick takes the existing-VM desired-Running path; it must skip
        // for the same reason and leave the record/failure count untouched.
        rec.reconcile_vms().await.unwrap();
        assert_eq!(
            rec.vm_runtime().get("vm-1").await.unwrap().runtime_status,
            "Created",
            "the desired-Running path must not boot a prepared standby"
        );
        assert_eq!(rec.vm_runtime().consecutive_failures("vm-1").await, 0);
    }

    /// E09: once the source has handed the VM off, reconcile must never start
    /// it again on the source. It is not a failure and the VM is not deleted.
    #[tokio::test]
    async fn handed_off_vm_is_not_started() {
        use crate::cache::LeaseRecordHint;

        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let runtime = VmRuntime::new(mock);
        let config = VmConfig {
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            balloon: None,
            vm_id: "vm-1".to_string(),
            cpus: 1,
            memory_bytes: 1024,
            topology: None,
            core_scheduling: None,
            kernel_path: PathBuf::from("/dev/null"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: dir.path().join("vms/vm-1/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform_identity: None,

            boot_mode: None,
            initramfs_path: None,
            cmdline: None,
            boot_identity: None,
        };
        runtime.create_vm("vm-1", "1", &config, None).await.unwrap();
        runtime.stop_vm("vm-1", false, None).await.unwrap();

        let mut cache = test_cache();
        cache.observe_vm_attachment("vm-1", &["vol-1".to_string()], &[]);
        cache.volume_leases.insert(
            "vol-1".to_string(),
            LeaseRecordHint {
                node_id: "node-1".to_string(),
                epoch: 7,
                operation_id: "op-send".to_string(),
                expires_unix_ms: 1_700_000_030_000,
                backend_class: "nfs".to_string(),
                locator: "/mnt/chv-shared/vol-1.img".to_string(),
                options: Default::default(),
                purpose: String::new(),
                handed_off: true,
                attachment_id: None,
            },
        );

        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(cache)),
            runtime,
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;

        rec.reconcile_vms().await.unwrap();

        assert_eq!(
            rec.vm_runtime().get("vm-1").await.unwrap().runtime_status,
            "Stopped",
            "a handed-off source must not be started by reconcile"
        );
        assert_eq!(
            rec.vm_runtime().consecutive_failures("vm-1").await,
            0,
            "skipping the start is not a failure"
        );
    }

    /// Adapter wrapper that forwards every call to an inner mock but injects a
    /// fixed sleep into `create_vm`. Used to make per-VM-create latency
    /// dominate the reconcile-tick wall-clock so parallelism is observable.
    struct DelayingMockAdapter {
        inner: chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter,
        create_delay: Duration,
        create_calls: std::sync::atomic::AtomicUsize,
    }

    impl DelayingMockAdapter {
        fn new(create_delay: Duration) -> Self {
            Self {
                inner: chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
                create_delay,
                create_calls: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn create_call_count(&self) -> usize {
            self.create_calls.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[tonic::async_trait]
    impl chv_agent_runtime_ch::adapter::CloudHypervisorAdapter for DelayingMockAdapter {
        async fn create_vm(
            &self,
            config: &chv_agent_runtime_ch::adapter::VmConfig,
            operation_id: Option<&str>,
        ) -> Result<String, ChvError> {
            // The sleep MUST happen before we record the call so that all N
            // sleeps overlap rather than executing serially.
            tokio::time::sleep(self.create_delay).await;
            self.create_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.create_vm(config, operation_id).await
        }

        async fn start_vm(
            &self,
            vm_id: &str,
            operation_id: Option<&str>,
        ) -> Result<chv_agent_runtime_ch::adapter::BootObservation, ChvError> {
            self.inner.start_vm(vm_id, operation_id).await
        }

        async fn stop_vm(
            &self,
            vm_id: &str,
            force: bool,
            operation_id: Option<&str>,
        ) -> Result<(), ChvError> {
            self.inner.stop_vm(vm_id, force, operation_id).await
        }

        async fn delete_vm(&self, vm_id: &str, operation_id: Option<&str>) -> Result<(), ChvError> {
            self.inner.delete_vm(vm_id, operation_id).await
        }

        async fn reboot_vm(
            &self,
            vm_id: &str,
            operation_id: Option<&str>,
        ) -> Result<chv_agent_runtime_ch::adapter::BootObservation, ChvError> {
            self.inner.reboot_vm(vm_id, operation_id).await
        }

        async fn pause_vm(&self, vm_id: &str, operation_id: Option<&str>) -> Result<(), ChvError> {
            self.inner.pause_vm(vm_id, operation_id).await
        }

        async fn resume_vm(&self, vm_id: &str, operation_id: Option<&str>) -> Result<(), ChvError> {
            self.inner.resume_vm(vm_id, operation_id).await
        }

        async fn power_button(
            &self,
            vm_id: &str,
            operation_id: Option<&str>,
        ) -> Result<(), ChvError> {
            self.inner.power_button(vm_id, operation_id).await
        }

        async fn resize_vm(
            &self,
            vm_id: &str,
            cpus: Option<u32>,
            memory_bytes: Option<u64>,
            operation_id: Option<&str>,
        ) -> Result<(), ChvError> {
            self.inner
                .resize_vm(vm_id, cpus, memory_bytes, operation_id)
                .await
        }

        async fn add_disk(
            &self,
            vm_id: &str,
            params: &chv_agent_runtime_ch::adapter::AddDiskParams,
            operation_id: Option<&str>,
        ) -> Result<String, ChvError> {
            self.inner.add_disk(vm_id, params, operation_id).await
        }

        async fn remove_device(
            &self,
            vm_id: &str,
            device_id: &str,
            operation_id: Option<&str>,
        ) -> Result<(), ChvError> {
            self.inner
                .remove_device(vm_id, device_id, operation_id)
                .await
        }

        async fn add_net(
            &self,
            vm_id: &str,
            params: &chv_agent_runtime_ch::adapter::AddNetParams,
            operation_id: Option<&str>,
        ) -> Result<String, ChvError> {
            self.inner.add_net(vm_id, params, operation_id).await
        }

        async fn resize_disk(
            &self,
            vm_id: &str,
            disk_id: &str,
            new_size_bytes: u64,
            operation_id: Option<&str>,
        ) -> Result<(), ChvError> {
            self.inner
                .resize_disk(vm_id, disk_id, new_size_bytes, operation_id)
                .await
        }

        async fn vm_info(
            &self,
            vm_id: &str,
        ) -> Result<chv_agent_runtime_ch::adapter::VmInfo, ChvError> {
            self.inner.vm_info(vm_id).await
        }

        async fn vm_counters(
            &self,
            vm_id: &str,
        ) -> Result<chv_agent_runtime_ch::adapter::VmCounters, ChvError> {
            self.inner.vm_counters(vm_id).await
        }

        async fn ping(&self, vm_id: &str) -> Result<bool, ChvError> {
            self.inner.ping(vm_id).await
        }

        async fn snapshot_vm(
            &self,
            vm_id: &str,
            destination: &str,
            operation_id: Option<&str>,
        ) -> Result<(), ChvError> {
            self.inner
                .snapshot_vm(vm_id, destination, operation_id)
                .await
        }

        async fn restore_snapshot(
            &self,
            vm_id: &str,
            source: &str,
            operation_id: Option<&str>,
        ) -> Result<(), ChvError> {
            self.inner
                .restore_snapshot(vm_id, source, operation_id)
                .await
        }

        async fn send_migration(
            &self,
            vm_id: &str,
            destination_url: &str,
            options: &chv_common::migration_tuning::MigrationSendOptions,
            tls_dir: Option<&str>,
            operation_id: Option<&str>,
            migration_id: Option<&str>,
        ) -> Result<(), ChvError> {
            self.inner
                .send_migration(
                    vm_id,
                    destination_url,
                    options,
                    tls_dir,
                    operation_id,
                    migration_id,
                )
                .await
        }

        async fn receive_migration(
            &self,
            vm_id: &str,
            receiver_url: &str,
            tls_dir: Option<&str>,
            operation_id: Option<&str>,
            migration_id: Option<&str>,
        ) -> Result<(), ChvError> {
            self.inner
                .receive_migration(vm_id, receiver_url, tls_dir, operation_id, migration_id)
                .await
        }

        async fn get_vm_state(&self, vm_id: &str) -> Result<String, ChvError> {
            self.inner.get_vm_state(vm_id).await
        }

        async fn coredump(
            &self,
            vm_id: &str,
            destination: &str,
            operation_id: Option<&str>,
        ) -> Result<(), ChvError> {
            self.inner.coredump(vm_id, destination, operation_id).await
        }
    }

    /// Verifies that `reconcile_vms` runs per-VM CREATE work in parallel.
    ///
    /// We populate the cache with N=20 desired VMs, each having no disks and
    /// no nics so `prepare_vm_resources` is fast. The adapter's `create_vm`
    /// sleeps for `delay` per call. With `VM_RECONCILE_CONCURRENCY = 8`,
    /// fully sequential execution would take `N * delay`, fully parallel
    /// would take `ceil(N / 8) * delay`. We assert the elapsed wall-clock
    /// is comfortably below the sequential bound.
    #[tokio::test]
    async fn reconcile_vms_creates_in_parallel() {
        const N: usize = 20;
        const DELAY: Duration = Duration::from_millis(100);
        // Sequential lower bound: N * DELAY = 2000ms.
        // Parallel upper bound (8 slots, 20 items, 3 batches): ~3 * DELAY = 300ms.
        // We allow generous slack for connection probes and runtime overhead.
        const PARALLEL_BUDGET: Duration = Duration::from_millis(1200);

        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let adapter = std::sync::Arc::new(DelayingMockAdapter::new(DELAY));

        let mut cache = empty_cache();
        for i in 0..N {
            let vm_id = format!("vm-par-{:02}", i);
            let spec_json = format!(
                r#"{{"name":"{}","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[],"desired_state":"Stopped"}}"#,
                vm_id
            )
            .into_bytes();
            cache.vm_fragments.insert(
                vm_id.clone(),
                crate::cache::DesiredStateFragment {
                    id: vm_id,
                    kind: "vm".to_string(),
                    generation: "1".to_string(),
                    spec_json,
                    policy_json: vec![],
                    updated_at: "2024-01-01T00:00:00Z".to_string(),
                    updated_by: "cp".to_string(),
                },
            );
        }

        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(adapter.clone()),
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;

        let started = std::time::Instant::now();
        rec.reconcile_vms().await.unwrap();
        let elapsed = started.elapsed();

        assert_eq!(
            adapter.create_call_count(),
            N,
            "expected create_vm called N={} times, got {}",
            N,
            adapter.create_call_count()
        );
        assert!(
            elapsed < PARALLEL_BUDGET,
            "reconcile_vms took {:?} for {} VMs at {:?}/each; expected < {:?} (sequential would be {:?})",
            elapsed,
            N,
            DELAY,
            PARALLEL_BUDGET,
            DELAY * N as u32
        );
    }

    // ------------------------------------------------------------------
    // Backoff predicate (pure unit tests, no I/O)
    // ------------------------------------------------------------------

    // Tick 0 and 1 must always run regardless of failure count: this is the
    // "boot window" where we have not yet observed enough failures to back
    // off, and missing the first tick would delay every freshly-scheduled VM.
    #[test]
    fn should_skip_vm_for_tick_runs_first_two_ticks() {
        assert!(!should_skip_vm_for_tick(0, 0));
        assert!(!should_skip_vm_for_tick(0, 100));
        assert!(!should_skip_vm_for_tick(1, 0));
        assert!(!should_skip_vm_for_tick(1, 100));
    }

    // Below 3 failures the predicate must never gate. This guards the "no
    // backoff for healthy VMs" invariant that lives in the same body as the
    // tier thresholds and is easy to break.
    #[test]
    fn should_skip_vm_for_tick_no_skip_below_three_failures() {
        for tick in 2u64..=120 {
            for failures in 0u32..3 {
                assert!(
                    !should_skip_vm_for_tick(tick, failures),
                    "tick={} failures={} must not be skipped",
                    tick,
                    failures
                );
            }
        }
    }

    // Mid-tier (3..10 failures): retry every 6th tick.
    #[test]
    fn should_skip_vm_for_tick_mid_tier_runs_every_six_ticks() {
        for tick in 2u64..=120 {
            let expected_skip = !tick.is_multiple_of(6);
            assert_eq!(
                should_skip_vm_for_tick(tick, 5),
                expected_skip,
                "tick={} mid-tier should skip={}",
                tick,
                expected_skip
            );
        }
    }

    // Persistent-failure tier (>=10 failures): retry every 60th tick.
    #[test]
    fn should_skip_vm_for_tick_persistent_tier_runs_every_sixty_ticks() {
        for tick in 2u64..=240 {
            let expected_skip = !tick.is_multiple_of(60);
            assert_eq!(
                should_skip_vm_for_tick(tick, 25),
                expected_skip,
                "tick={} persistent-tier should skip={}",
                tick,
                expected_skip
            );
        }
    }

    // ------------------------------------------------------------------
    // VmRuntime failure-tracking API (used by per-VM reconcile workers)
    // ------------------------------------------------------------------

    // record_failure on a VM that was never created must still bump the
    // failure_counts map so future ticks can back off. Crucially it must NOT
    // create a phantom VmRecord — that regression caused the reconciler to
    // skip create and try start/stop on a non-existent VM.
    #[tokio::test]
    async fn record_failure_without_record_increments_counter_only() {
        let runtime = VmRuntime::new(std::sync::Arc::new(
            chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
        ));
        runtime.record_failure("vm-ghost", "1", "boom").await;
        runtime.record_failure("vm-ghost", "1", "boom again").await;
        assert_eq!(runtime.consecutive_failures("vm-ghost").await, 2);
        assert_eq!(
            runtime
                .consecutive_failures_for_generation("vm-ghost", "1")
                .await,
            2
        );
        assert!(
            runtime.get("vm-ghost").await.is_none(),
            "record_failure must not synthesise a VmRecord for a never-created VM"
        );
    }

    // clear_failure_count zeroes the counter so the per-generation lookup
    // also returns 0. This is the success path called after a successful
    // create/start/delete and is what stops the backoff once a VM recovers.
    #[tokio::test]
    async fn clear_failure_count_resets_counter() {
        let runtime = VmRuntime::new(std::sync::Arc::new(
            chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
        ));
        runtime.record_failure("vm-x", "1", "err").await;
        runtime.record_failure("vm-x", "1", "err").await;
        runtime.record_failure("vm-x", "1", "err").await;
        assert_eq!(runtime.consecutive_failures("vm-x").await, 3);
        runtime.clear_failure_count("vm-x").await;
        assert_eq!(runtime.consecutive_failures("vm-x").await, 0);
        assert_eq!(
            runtime
                .consecutive_failures_for_generation("vm-x", "1")
                .await,
            0
        );
    }

    // Failures are tracked per-generation: a stale failure from generation
    // "1" must NOT cause generation "2" to back off when looked up by gen.
    // The implementation keys the counter map by vm_id and stores a single
    // (count, latest_generation) pair: the per-generation lookup matches
    // strictly, so once gen "2" overwrites the stored gen, gen "1" reads 0.
    // This is what lets a CP operator unstick a VM by bumping its generation.
    #[tokio::test]
    async fn record_failure_isolates_generations() {
        let runtime = VmRuntime::new(std::sync::Arc::new(
            chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default(),
        ));
        runtime.record_failure("vm-y", "1", "old gen failed").await;
        runtime.record_failure("vm-y", "1", "old gen failed").await;
        // Generation "1" has 2 failures; gen "2" lookup must return 0.
        assert_eq!(
            runtime
                .consecutive_failures_for_generation("vm-y", "1")
                .await,
            2
        );
        assert_eq!(
            runtime
                .consecutive_failures_for_generation("vm-y", "2")
                .await,
            0,
            "stale gen-1 failures must not gate gen-2"
        );
        // After recording under "2", the stored generation flips to "2", so
        // gen "1" lookups return 0 — this is what lets the CP unstick a VM
        // by bumping its generation.
        runtime.record_failure("vm-y", "2", "new gen failed").await;
        assert_eq!(
            runtime
                .consecutive_failures_for_generation("vm-y", "1")
                .await,
            0,
            "after gen rollover, gen-1 lookups must read zero"
        );
        assert!(
            runtime
                .consecutive_failures_for_generation("vm-y", "2")
                .await
                >= 1,
            "gen-2 must have at least one tracked failure"
        );
    }

    // record_failure on an existing VmRecord must flip status to Failed and
    // populate last_error, so the reconciler's recovery path can detect it.
    #[tokio::test]
    async fn record_failure_marks_existing_record_failed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let runtime = VmRuntime::new(mock);
        let config = VmConfig {
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            balloon: None,
            vm_id: "vm-flip".to_string(),
            cpus: 1,
            memory_bytes: 512,
            topology: None,
            core_scheduling: None,
            kernel_path: PathBuf::from("/dev/null"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: dir.path().join("vms/vm-flip/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform_identity: None,

            boot_mode: None,
            initramfs_path: None,
            cmdline: None,
            boot_identity: None,
        };
        runtime
            .create_vm("vm-flip", "1", &config, None)
            .await
            .expect("create_vm");
        runtime.record_failure("vm-flip", "1", "explosion").await;

        let rec = runtime.get("vm-flip").await.expect("record present");
        assert_eq!(rec.runtime_status, "Failed");
        assert_eq!(rec.last_error.as_deref(), Some("explosion"));
        assert_eq!(rec.consecutive_failures, 1);
        assert_eq!(
            runtime
                .consecutive_failures_for_generation("vm-flip", "1")
                .await,
            1
        );
    }

    // ------------------------------------------------------------------
    // Reconcile invariants
    // ------------------------------------------------------------------

    // When desired matches observed (Running == Running, same cpus/mem),
    // reconcile_vms must not delete the VM nor toggle its state. This guards
    // the "steady state is idempotent" property that the FSM depends on.
    #[tokio::test]
    async fn reconcile_vms_is_noop_when_running_vm_matches_desired() {
        let dir = tempfile::tempdir().expect("tempdir");
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let runtime = VmRuntime::new(mock.clone());
        // Pre-create and start a VM whose cpus/memory match the test_cache spec.
        let config = VmConfig {
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            balloon: None,
            vm_id: "vm-1".to_string(),
            cpus: 1,
            memory_bytes: 1024,
            topology: None,
            core_scheduling: None,
            kernel_path: PathBuf::from("/dev/null"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: dir.path().join("vms/vm-1/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform_identity: None,

            boot_mode: None,
            initramfs_path: None,
            cmdline: None,
            boot_identity: None,
        };
        runtime
            .create_vm("vm-1", "1", &config, None)
            .await
            .expect("create_vm");
        runtime.start_vm("vm-1", None).await.expect("start_vm");
        assert_eq!(
            runtime.get("vm-1").await.expect("record").runtime_status,
            "Running"
        );

        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(test_cache())),
            runtime,
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;
        rec.reconcile_vms().await.expect("reconcile_vms");

        // VM must still be present in the runtime map (not deleted).
        assert!(mock.vms.lock().expect("mock lock").contains_key("vm-1"));
        // VmRecord must still be Running with the same cpus/mem.
        let final_rec = rec
            .vm_runtime
            .get("vm-1")
            .await
            .expect("record present after reconcile");
        assert_eq!(final_rec.runtime_status, "Running");
        assert_eq!(final_rec.cpus, 1);
        assert_eq!(final_rec.memory_bytes, 1024);
        assert_eq!(final_rec.consecutive_failures, 0);
    }

    // Bootstrapping is a node-level state that gates all VM operations. Even
    // if the cache somehow contains a VM fragment, run_once must NOT call
    // reconcile_vms at all — the agent has not yet been told it can host
    // tenant workloads. Regression class: a refactor that pulls VM ops above
    // the node-state guard.
    #[tokio::test]
    async fn run_once_in_bootstrapping_does_not_create_vms() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());

        // Cache has a VM fragment AND a non-tenant-ready node_state.
        let mut cache = test_cache();
        cache.node_state = NodeState::Bootstrapping.as_str().to_string();

        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(mock.clone()),
            // Use bogus sockets — we expect reconcile_vms NOT to be called,
            // so no probe should ever happen. If the guard is broken, the
            // probe would fail-soft (warn + return), not panic, but the
            // post-condition below would still catch it: no VM created.
            PathBuf::from("/tmp/chv-test-fake-stord-bootstrap.sock"),
            PathBuf::from("/tmp/chv-test-fake-nwd-bootstrap.sock"),
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;

        rec.run_once().await.expect("run_once");

        // No VM was created — the bootstrapping guard held.
        assert!(
            mock.vms.lock().expect("mock lock").is_empty(),
            "Bootstrapping node must not run VM reconcile"
        );
    }

    // Malformed spec_json (invalid UTF-8) on an existing VM must record a
    // failure and never panic. Guards against `from_utf8` being upgraded to
    // a panicking variant during a refactor.
    #[tokio::test]
    async fn reconcile_vms_records_failure_on_malformed_spec_json() {
        let dir = tempfile::tempdir().expect("tempdir");
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());
        let runtime = VmRuntime::new(mock.clone());
        // Pre-create a VM in the runtime so the existing-VM reconcile path is
        // hit (rather than the create path, which uses a different decoder).
        let config = VmConfig {
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            balloon: None,
            vm_id: "vm-bad".to_string(),
            cpus: 1,
            memory_bytes: 512,
            topology: None,
            core_scheduling: None,
            kernel_path: PathBuf::from("/dev/null"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: dir.path().join("vms/vm-bad/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform_identity: None,

            boot_mode: None,
            initramfs_path: None,
            cmdline: None,
            boot_identity: None,
        };
        runtime
            .create_vm("vm-bad", "1", &config, None)
            .await
            .expect("create_vm");

        // Cache fragment with invalid UTF-8 bytes (0xFF 0xFE is not valid UTF-8).
        let mut cache = empty_cache();
        cache.vm_fragments.insert(
            "vm-bad".to_string(),
            crate::cache::DesiredStateFragment {
                id: "vm-bad".to_string(),
                kind: "vm".to_string(),
                generation: "1".to_string(),
                spec_json: vec![0xFF, 0xFE, 0xFD],
                policy_json: vec![],
                updated_at: "2024-01-01T00:00:00Z".to_string(),
                updated_by: "cp".to_string(),
            },
        );

        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(cache)),
            runtime,
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;

        // Must not panic — that is the regression we are guarding against.
        rec.reconcile_vms().await.expect("reconcile_vms");

        // A failure should have been recorded for this generation.
        let count = rec
            .vm_runtime
            .consecutive_failures_for_generation("vm-bad", "1")
            .await;
        assert!(
            count >= 1,
            "expected at least one recorded failure, got {}",
            count
        );
    }

    // Same as above but with structurally-valid UTF-8 that fails JSON parse.
    // Exercises the second decoder branch (VmSpec::from_json) which is a
    // separate code path from the UTF-8 check.
    #[tokio::test]
    async fn reconcile_vms_records_failure_on_invalid_json() {
        let dir = tempfile::tempdir().expect("tempdir");
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        start_mock_stord(&stord_socket).await;
        start_mock_nwd(&nwd_socket).await;

        let mock =
            std::sync::Arc::new(chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter::default());

        let mut cache = empty_cache();
        cache.vm_fragments.insert(
            "vm-junk".to_string(),
            crate::cache::DesiredStateFragment {
                id: "vm-junk".to_string(),
                kind: "vm".to_string(),
                generation: "1".to_string(),
                // Valid UTF-8 but not valid JSON for VmSpec.
                spec_json: b"not-a-json-document".to_vec(),
                policy_json: vec![],
                updated_at: "2024-01-01T00:00:00Z".to_string(),
                updated_by: "cp".to_string(),
            },
        );

        let runtime = VmRuntime::new(mock.clone());
        let mut rec = Reconciler::new_legacy(
            Arc::new(tokio::sync::Mutex::new(cache)),
            runtime,
            stord_socket,
            nwd_socket,
            dir.path().to_path_buf(),
            Arc::new(MigrationTaskRegistry::new()),
        )
        .await;

        rec.reconcile_vms().await.expect("reconcile_vms");

        // No phantom record should have been created — record_failure on a
        // non-existent VM must only bump the counter map.
        assert!(rec.vm_runtime().get("vm-junk").await.is_none());
        let count = rec
            .vm_runtime
            .consecutive_failures_for_generation("vm-junk", "1")
            .await;
        assert!(
            count >= 1,
            "expected at least one recorded failure for junk JSON, got {}",
            count
        );
        // And no real VM landed in the adapter.
        assert!(!mock.vms.lock().expect("mock lock").contains_key("vm-junk"));
    }

    /// E09 B1 (contract §4 rule 7): an unresolved source intent outranks every
    /// other hint and blocks the automatic start/restart path. The source may
    /// already have entered `send_migration`, so booting the guest here would
    /// create a second divergent copy after cutover.
    #[tokio::test]
    async fn unresolved_migration_intent_blocks_automatic_start() {
        let cache = Arc::new(tokio::sync::Mutex::new(test_cache()));
        assert!(
            !log_lease_hold_skip(&cache, "vm-1").await,
            "a VM with no migration hint is not skipped"
        );

        cache
            .lock()
            .await
            .record_migration_intent("vm-1", "op-mig", "node-b", 1_000);
        assert!(
            log_lease_hold_skip(&cache, "vm-1").await,
            "an unresolved intent must refuse the start"
        );

        // A newer destination dispatch or a delete clears the intent and
        // restores the normal path.
        assert!(cache.lock().await.clear_migration_intent("vm-1").is_some());
        assert!(!log_lease_hold_skip(&cache, "vm-1").await);
    }

    /// Contract test: the Draining → Maintenance gate must also wait for
    /// `migration_registry` to be empty. A VM handed off to chv-stord for disk
    /// migration leaves `vm_runtime.list()` but the transfer is still in
    /// progress. This test documents that invariant independently of the full
    /// reconcile loop.
    #[tokio::test]
    async fn drain_gate_requires_empty_migration_registry() {
        use crate::migration_registry::MigrationTaskRegistry;
        use tokio_util::sync::CancellationToken;

        let registry = Arc::new(MigrationTaskRegistry::new());
        // Simulate an in-flight migration.
        let handle =
            tokio::spawn(async { tokio::time::sleep(std::time::Duration::from_secs(60)).await });
        registry.insert(
            "drain-test-op".to_string(),
            handle.abort_handle(),
            CancellationToken::new(),
        );

        assert!(
            !registry.is_empty(),
            "drain must not complete with in-flight migrations"
        );

        handle.abort();
        registry.remove("drain-test-op");
        assert!(
            registry.is_empty(),
            "drain may complete when registry is empty"
        );
    }

    // ------------------------------------------------------------------
    // Core create-state merge (pure unit tests, no I/O)
    // ------------------------------------------------------------------

    fn fragment_report(vm_id: &str) -> crate::vm_runtime::VmRecord {
        // The shape `Reconciler::reported_vms` produces in observe-only
        // (core-managed) mode: the desired-state phantom for a fragment.
        crate::vm_runtime::VmRecord {
            vm_id: vm_id.to_owned(),
            observed_generation: "1".to_owned(),
            runtime_status: "Running".to_owned(),
            health_status: "Unknown".to_owned(),
            last_error: None,
            consecutive_failures: 0,
            cpus: 1,
            memory_bytes: 1024,
            balloon: None,
            balloon_target_verified: false,
        }
    }

    fn latest_create(
        vm_id: &str,
        status: cellhv_core_types::OperationStatus,
        error_code: Option<&str>,
    ) -> (
        cellhv_core_types::VmId,
        Option<cellhv_core_operations::LatestCreateState>,
    ) {
        (
            cellhv_core_types::VmId::new(vm_id).unwrap(),
            Some(cellhv_core_operations::LatestCreateState {
                operation_id: cellhv_core_types::OperationId::new("op-latest").unwrap(),
                status,
                error_code: error_code.map(str::to_owned),
            }),
        )
    }

    // A terminally-failed create must surface as runtime_status="Failed"
    // with the journal's public-safe failure code as last_error. This is
    // exactly the signal the control plane's #368 re-drive pass keys on:
    // a regression here makes the phantom VM invisible again and silently
    // kills re-drive.
    #[test]
    fn apply_core_create_states_marks_failed_create_failed_with_error_code() {
        let merged = apply_core_create_states(
            vec![fragment_report("vm-failed")],
            vec![latest_create(
                "vm-failed",
                cellhv_core_types::OperationStatus::Failed,
                Some("RUNTIME_UNAVAILABLE"),
            )],
        );
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].vm_id, "vm-failed");
        assert_eq!(merged[0].runtime_status, "Failed");
        assert_eq!(merged[0].last_error.as_deref(), Some("RUNTIME_UNAVAILABLE"));
    }

    // Unsupported is the other terminal-failure shape and reports the same
    // Failed render; a missing error_code falls back to CREATE_FAILED so
    // the re-drive loop always has a reason to key on.
    #[test]
    fn apply_core_create_states_unsupported_without_code_falls_back_to_create_failed() {
        let merged = apply_core_create_states(
            vec![fragment_report("vm-unsup")],
            vec![latest_create(
                "vm-unsup",
                cellhv_core_types::OperationStatus::Unsupported,
                None,
            )],
        );
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].runtime_status, "Failed");
        assert_eq!(merged[0].last_error.as_deref(), Some("CREATE_FAILED"));
    }

    // Accepted/Running (in flight, or inspect-required after a crash) must
    // report Pending, never Failed — the control plane gates further
    // re-drives on the create being terminally failed, and a false
    // "Failed" here would re-drive under a live create.
    #[test]
    fn apply_core_create_states_inflight_creates_report_pending_not_failed() {
        for status in [
            cellhv_core_types::OperationStatus::Accepted,
            cellhv_core_types::OperationStatus::Running,
        ] {
            let merged = apply_core_create_states(
                vec![fragment_report("vm-inflight")],
                vec![latest_create("vm-inflight", status, None)],
            );
            assert_eq!(merged.len(), 1, "for {status:?}");
            assert_eq!(merged[0].runtime_status, "Pending", "for {status:?}");
            assert!(merged[0].last_error.is_none(), "for {status:?}");
        }
    }

    // The common failed-create shape: NO fragment (the Core projection
    // only follows Succeeded outcomes), so the merge must APPEND a
    // synthetic observed-state row — observed generation "0" (nothing
    // converged), Failed, with the journal's failure code. Without the
    // append the phantom stays invisible to the CP re-drive loop.
    #[test]
    fn apply_core_create_states_appends_synthetic_row_for_fragmentless_failed_create() {
        let merged = apply_core_create_states(
            vec![],
            vec![latest_create(
                "vm-phantom",
                cellhv_core_types::OperationStatus::Failed,
                Some("STORD_UNAVAILABLE"),
            )],
        );
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].vm_id, "vm-phantom");
        assert_eq!(merged[0].observed_generation, "0");
        assert_eq!(merged[0].runtime_status, "Failed");
        assert_eq!(merged[0].last_error.as_deref(), Some("STORD_UNAVAILABLE"));
    }

    // Healthy paths must not be marked Failed (no false positives the
    // re-drive loop would act on): a Succeeded create keeps the
    // fragment-derived report byte-identical, a VM with no journaled
    // create (None) is untouched, and a non-terminal fragment-less create
    // is NOT appended as a synthetic row.
    #[test]
    fn apply_core_create_states_succeeded_creates_do_not_report_failed() {
        let merged = apply_core_create_states(
            vec![fragment_report("vm-ok"), fragment_report("vm-nojournal")],
            vec![
                latest_create("vm-ok", cellhv_core_types::OperationStatus::Succeeded, None),
                (cellhv_core_types::VmId::new("vm-nojournal").unwrap(), None),
                latest_create(
                    "vm-phantom-ok",
                    cellhv_core_types::OperationStatus::Accepted,
                    None,
                ),
            ],
        );
        assert_eq!(
            merged.len(),
            2,
            "no synthetic row for a non-terminal create"
        );
        for record in &merged {
            assert_eq!(record.runtime_status, "Running");
            assert!(record.last_error.is_none());
        }
    }
}
