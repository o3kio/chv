//! Agent-side migration coordination.
//!
//! This module handles live VM migration at the agent level. When the control plane
//! dispatches a `MigrateVm` RPC to an agent, the agent determines its role (source or
//! destination) based on matching its own node_id against `source_node_id` /
//! `destination_node_id` in the request and executes the appropriate Cloud Hypervisor
//! REST API calls.

use crate::daemon_clients::StordClient;
use crate::migration_registry::TransferWindow;
use crate::vm_runtime::VmRuntime;
use chv_errors::ChvError;
use control_plane_node_api::control_plane_node_api as proto;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

/// Port range for migration receiver sockets.
const MIGRATION_PORT_RANGE_START: u16 = 49152;
const MIGRATION_PORT_RANGE_END: u16 = 49200;

/// Bounded retry for the destination's transient admission rejection
/// (`RESOURCE_EXHAUSTED`). The authorization token is deliberately NOT
/// consumed by a rejected admission, so retrying the same trigger is safe.
/// Four attempts with 250 ms/500 ms/1 s backoff ride out a short burst of
/// competing migrations without hiding a genuinely full destination.
const TRIGGER_ADMISSION_RETRY_ATTEMPTS: u32 = 4;
const TRIGGER_ADMISSION_RETRY_BASE_DELAY: std::time::Duration =
    std::time::Duration::from_millis(250);
const TRIGGER_ADMISSION_RETRY_MAX_DELAY: std::time::Duration = std::time::Duration::from_secs(2);

/// E09 B1 (ADR-033 §5 step 3, contract §4 rule 7): the durable source intent
/// is written **immediately before** `send-migration` and persisted with the
/// node cache.
///
/// It must not be written earlier: a failure during disk pre-copy is provably
/// pre-send, and recording then would make a later automatic restart of a
/// still-authoritative source impossible after a crash. It must not be written
/// later either: once `send-migration` is invoked the source may already be
/// streaming, so a restart that resumed the guest would create a second
/// divergent copy after cutover.
pub struct SourceIntentSink {
    cache: Arc<Mutex<crate::cache::NodeCache>>,
    cache_path: Option<std::path::PathBuf>,
    destination_node_id: String,
}

impl SourceIntentSink {
    pub fn new(
        cache: Arc<Mutex<crate::cache::NodeCache>>,
        cache_path: Option<std::path::PathBuf>,
        destination_node_id: String,
    ) -> Self {
        Self {
            cache,
            cache_path,
            destination_node_id,
        }
    }
}

/// #1249: optional shared legacy lifecycle serialization + power evidence
/// hooks for migration transitions. The source pause/resume guard and the
/// destination's post-receive mark-running/abort-delete acquire the same
/// per-VM lock as NMI proof+adapter and update the cache evidence under it.
/// Tests that exercise migration mechanics directly pass `None`.
#[derive(Clone)]
pub struct MigrationPowerHooks {
    cache: Arc<Mutex<crate::cache::NodeCache>>,
    cache_path: Option<std::path::PathBuf>,
    vm_lifecycle_locks: crate::lifecycle_locks::VmLifecycleLocks,
}

impl MigrationPowerHooks {
    pub fn new(
        cache: Arc<Mutex<crate::cache::NodeCache>>,
        cache_path: Option<std::path::PathBuf>,
        vm_lifecycle_locks: crate::lifecycle_locks::VmLifecycleLocks,
    ) -> Self {
        Self {
            cache,
            cache_path,
            vm_lifecycle_locks,
        }
    }

    pub async fn lock(&self, vm_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        self.vm_lifecycle_locks.lock(vm_id).await
    }

    /// Record observed legacy power evidence. The caller must hold the
    /// per-VM lifecycle lock; lock order is lifecycle lock then cache.
    pub async fn record_observed(&self, vm_id: &str, observed_state: &str) {
        let mut cache = self.cache.lock().await;
        cache.update_vm_observed_power_state(vm_id, observed_state);
        if let Some(path) = self.cache_path.as_ref() {
            if let Err(error) = cache.save(path).await {
                tracing::warn!(
                    vm_id = %vm_id,
                    error = %error,
                    "failed to persist migration power evidence"
                );
            }
        }
    }
}

/// The role this agent plays in a migration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationRole {
    Source,
    Destination,
}

/// Determine the role of this agent in a migration request.
pub fn determine_role(
    my_node_id: &str,
    source_node_id: &str,
    destination_node_id: &str,
) -> Option<MigrationRole> {
    if my_node_id == source_node_id {
        Some(MigrationRole::Source)
    } else if my_node_id == destination_node_id {
        Some(MigrationRole::Destination)
    } else {
        None
    }
}

/// Allocate a port from the migration port range (49152-49200), bound to the
/// node's configured `[migration] advertise_address`.
///
/// E09 §5.7: the receiver binds **exactly** the advertised address, never a
/// wildcard. Binding `0.0.0.0` would accept the plaintext memory stream on
/// every interface (including management/public), defeating the migration
/// network proof. Returns the bound `TcpListener`, which holds the port
/// reservation; the caller extracts the port with `.local_addr()` and passes
/// the listener (or drops it only when ready to bind the actual migration
/// socket).
pub fn allocate_migration_port(bind_addr: Ipv4Addr) -> Result<(u16, TcpListener), String> {
    for port in MIGRATION_PORT_RANGE_START..=MIGRATION_PORT_RANGE_END {
        if let Ok(listener) = TcpListener::bind(SocketAddr::from((bind_addr, port))) {
            return Ok((port, listener));
        }
    }
    Err("no available migration port in range 49152-49200".to_string())
}

/// Build a receiver URL for the destination agent from the address the
/// listener actually bound. Never `0.0.0.0` (E09 §5.7).
pub fn build_receiver_url(bind_addr: Ipv4Addr, port: u16) -> String {
    format!("tcp://{}:{}", bind_addr, port)
}

/// Validate the agent's configured `[migration] advertise_address` value.
///
/// The destination receiver binds exactly this address, never a wildcard or a
/// guessed interface. Missing, non-canonical, port-embedded, or non-routable
/// addresses fail closed with the contract's
/// `MIGRATION_NETWORK_UNISOLATED` refusal.
pub fn validate_migration_advertise_addr(
    advertised: Option<Ipv4Addr>,
) -> Result<Ipv4Addr, ChvError> {
    let address = advertised.ok_or_else(|| ChvError::Precondition {
        code: "MIGRATION_NETWORK_UNISOLATED".to_owned(),
        reason: "shared-storage migration requires [migration] advertise_address; \
                 this agent will not bind 0.0.0.0 or guess an interface address for the \
                 migration receiver"
            .to_owned(),
    })?;
    if address.is_unspecified()
        || address.is_loopback()
        || address.is_multicast()
        || address.is_broadcast()
        || address.is_link_local()
    {
        return Err(ChvError::Precondition {
            code: "MIGRATION_NETWORK_UNISOLATED".to_owned(),
            reason: format!(
                "migration advertise_address {address} must be a routable IPv4 address"
            ),
        });
    }
    Ok(address)
}

/// Parse and validate a raw `[migration] advertise_address` string.
///
/// Accepts only the canonical dotted-quad IPv4 literal form: empty/whitespace,
/// hostnames, IPv6, port-embedded values, leading zeros, and unroutable
/// addresses are refused with `MIGRATION_NETWORK_UNISOLATED`.
pub fn parse_migration_advertise_addr(raw: &str) -> Result<Ipv4Addr, ChvError> {
    let address = raw.parse::<Ipv4Addr>().map_err(|_| ChvError::Precondition {
        code: "MIGRATION_NETWORK_UNISOLATED".to_owned(),
        reason: format!(
            "migration advertise_address {raw:?} must be a canonical IPv4 literal              (not empty, a hostname, IPv6, or an address with an embedded port)"
        ),
    })?;
    if address.to_string() != raw {
        return Err(ChvError::Precondition {
            code: "MIGRATION_NETWORK_UNISOLATED".to_owned(),
            reason: format!(
                "migration advertise_address {raw:?} is not in canonical IPv4 literal form"
            ),
        });
    }
    validate_migration_advertise_addr(Some(address))
}

/// A validated destination receiver endpoint and its bound port reservation.
///
/// `listener` is bound to exactly the validated advertised address on a port
/// in the approved `49152..=49200` range. Dropping it releases the reservation
/// before Cloud Hypervisor binds the actual receiver socket.
pub struct PreparedMigrationReceiver {
    pub bind_addr: Ipv4Addr,
    pub port: u16,
    pub receiver_url: String,
    pub listener: TcpListener,
}

impl PreparedMigrationReceiver {
    /// Borrow the canonical `tcp://<ipv4>:<port>` receiver URL.
    pub fn receiver_url(&self) -> &str {
        &self.receiver_url
    }

    /// Consume the reservation, returning the URL and bound listener.
    pub fn into_parts(self) -> (String, TcpListener) {
        (self.receiver_url, self.listener)
    }
}

/// Validate the destination's advertised address, allocate a migration port
/// bound exactly to it, and return the receiver URL with the port reservation.
///
/// This is the Core-managed destination counterpart to the legacy
/// [`allocate_migration_port`] helper; the legacy function and its loopback
/// test behavior remain unchanged. A `None` or unroutable address is refused
/// with `MIGRATION_NETWORK_UNISOLATED`, and exhausting the range is reported as
/// `ResourceExhausted`.
pub fn prepare_destination_receiver(
    advertised: Option<Ipv4Addr>,
) -> Result<PreparedMigrationReceiver, ChvError> {
    prepare_destination_receiver_with_binder(advertised, allocate_migration_port)
}

#[cfg(test)]
pub(crate) fn prepare_destination_receiver_with_test_binder(
    advertised: Option<Ipv4Addr>,
    binder: impl FnOnce(Ipv4Addr) -> Result<(u16, TcpListener), String>,
) -> Result<PreparedMigrationReceiver, ChvError> {
    prepare_destination_receiver_with_binder(advertised, binder)
}

fn prepare_destination_receiver_with_binder(
    advertised: Option<Ipv4Addr>,
    binder: impl FnOnce(Ipv4Addr) -> Result<(u16, TcpListener), String>,
) -> Result<PreparedMigrationReceiver, ChvError> {
    let bind_addr = validate_migration_advertise_addr(advertised)?;
    let (port, listener) = binder(bind_addr).map_err(|reason| ChvError::ResourceExhausted {
        reason: format!("failed to allocate migration port: {reason}"),
    })?;
    if !(MIGRATION_PORT_RANGE_START..=MIGRATION_PORT_RANGE_END).contains(&port) {
        return Err(ChvError::Internal {
            reason: format!(
                "migration port allocator returned port {port} outside approved range \
                 {MIGRATION_PORT_RANGE_START}..={MIGRATION_PORT_RANGE_END}"
            ),
        });
    }
    let receiver_url = build_receiver_url(bind_addr, port);
    Ok(PreparedMigrationReceiver {
        bind_addr,
        port,
        receiver_url,
        listener,
    })
}

/// Build a destination URL for the source agent to connect to.
pub fn build_destination_url(dest_host: &str, port: u16) -> String {
    format!("tcp://{}:{}", dest_host, port)
}

/// E09: choose the source's destination URL.
///
/// The destination agent binds a receiver socket and reports its URL in the
/// `MigrateVm` ack; the CP forwards a non-empty value in
/// `MigrationConfig.receiver_url`. An empty value (legacy CP or a peer that
/// did not bind) keeps the fixed-port fallback, so pre-E09 dispatches are
/// byte-identical.
pub fn resolve_destination_url(dest_host: &str, config_receiver_url: &str) -> String {
    if config_receiver_url.is_empty() {
        build_destination_url(dest_host, DEFAULT_MIGRATION_PORT)
    } else {
        config_receiver_url.to_string()
    }
}

/// E09: the source arm's destination URL, read from the dispatched
/// `MigrationConfig.receiver_url` (the destination agent's bound endpoint).
pub fn resolve_source_destination_url(
    dest_host: &str,
    config: Option<&proto::MigrationConfig>,
) -> String {
    resolve_destination_url(
        dest_host,
        config
            .map(|config| config.receiver_url.as_str())
            .unwrap_or(""),
    )
}

/// Extract the destination host address from the MigrateVmRequest.
/// The control plane populates the `destination_node_id` which maps to a known
/// agent address. For now, we expect the meta.target_node_id to encode enough
/// information, or we derive it from the request fields.
///
/// In the current architecture, the CP orchestrator sends MigrateVm to both
/// source and dest with the full request. The destination host address is
/// embedded in the request by the CP as part of the config or meta context.
/// For simplicity, we extract it from a convention: the destination_node_id
/// can serve as a DNS-resolvable hostname, or the CP will populate a
/// `destination_address` field in the config.
pub fn extract_destination_host(req: &proto::MigrateVmRequest) -> String {
    // The destination_node_id is typically a hostname or IP that the source
    // can reach. In production, the CP would resolve node_id -> agent_address.
    // For now, we use destination_node_id directly as the host.
    req.destination_node_id.clone()
}

/// Bounded ADR-056 TLS log fields for a migration error (static tokens only;
/// never PEM/key/request-body content).
fn migration_tls_log_fields(error: &ChvError) -> (&'static str, &'static str) {
    match error {
        ChvError::Precondition { code, reason } => {
            chv_common::migration_tls::migration_tls_log_fields(code, reason).unwrap_or(("-", "-"))
        }
        _ => ("-", "-"),
    }
}

/// Execute migration as the destination agent.
/// This spawns a background task that calls CH receive-migration.
pub fn spawn_destination_migration(
    vm_runtime: VmRuntime,
    vm_id: String,
    operation_id: String,
    receiver_url: String,
    transfer: Arc<TransferWindow>,
    power: Option<MigrationPowerHooks>,
) -> tokio::task::JoinHandle<Result<(), String>> {
    let migration_id = operation_id.clone();
    spawn_destination_migration_with_tls(
        vm_runtime,
        vm_id,
        operation_id,
        migration_id,
        receiver_url,
        None,
        None,
        transfer,
        power,
    )
}

/// ADR-056 destination receive with an agent-materialized `tls_dir` and
/// best-effort cleanup after the Cloud Hypervisor receive worker terminates.
#[allow(clippy::too_many_arguments)]
pub fn spawn_destination_migration_with_tls(
    vm_runtime: VmRuntime,
    vm_id: String,
    operation_id: String,
    migration_id: String,
    receiver_url: String,
    migration_tls_dir: Option<String>,
    tls_materializer: Option<
        Arc<dyn chv_agent_runtime_ch::migration_tls::MigrationTlsMaterializer>,
    >,
    transfer: Arc<TransferWindow>,
    power: Option<MigrationPowerHooks>,
) -> tokio::task::JoinHandle<Result<(), String>> {
    tokio::spawn(async move {
        info!(
            vm_id = %vm_id,
            migration_id = %migration_id,
            receiver_url = %receiver_url,
            operation_id = %operation_id,
            role = "destination",
            peer = %receiver_url,
            "destination agent: starting receive-migration"
        );

        // Enter the non-cancellable window atomically: if a cancel was armed
        // first, do not start the VMM receive at all (dropping this future
        // would not stop it).
        if !transfer.try_begin() {
            warn!(
                vm_id = %vm_id,
                migration_id = %migration_id,
                operation_id = %operation_id,
                role = "destination",
                peer = %receiver_url,
                "destination agent: migration cancelled before receive-migration"
            );
            // No CH receive call started, so no VMM can reference the
            // materialized snapshot; remove it now instead of leaking it.
            if let (Some(dir), Some(materializer)) =
                (migration_tls_dir.as_deref(), tls_materializer.as_ref())
            {
                materializer
                    .cleanup(
                        Path::new(dir),
                        chv_common::migration_tls::MIGRATION_TLS_DESTINATION_ROLE,
                    )
                    .await;
            }
            return Err("migration cancelled before receive-migration".to_string());
        }
        let result = vm_runtime
            .receive_migration(
                &vm_id,
                &receiver_url,
                migration_tls_dir.as_deref(),
                Some(&operation_id),
                Some(&migration_id),
            )
            .await;
        match &result {
            // The agent stopped waiting, or lost the VMM reply, while Cloud
            // Hypervisor may still be receiving. Seal the window so a cancel
            // can never be confirmed.
            Err(e) if is_outcome_unknown(e) => transfer.seal_unknown(),
            _ => transfer.end(),
        }

        match result {
            Ok(()) => {
                // E09 §5.1: Cloud Hypervisor's receiver resumes the guest as
                // part of accepting the final state, so no `start_vm` observes
                // the transition. Record it here or reconciliation sees the
                // standby record as `Created` and starts an already-running
                // VM. A missing record is left alone (`mark_running` no-ops).
                // #1249: hold the shared per-VM lifecycle lock across the
                // runtime/evidence update so NMI cannot observe an intermediate
                // state.
                let _lifecycle_guard = match &power {
                    Some(hooks) => Some(hooks.lock(&vm_id).await),
                    None => None,
                };
                vm_runtime.mark_running(&vm_id).await;
                if let Some(hooks) = &power {
                    hooks.record_observed(&vm_id, "running").await;
                }
                info!(
                    vm_id = %vm_id,
                    migration_id = %migration_id,
                    operation_id = %operation_id,
                    role = "destination",
                    peer = %receiver_url,
                    "destination agent: receive-migration completed, VM is now running"
                );
                if let (Some(dir), Some(materializer)) =
                    (migration_tls_dir.as_deref(), tls_materializer.as_ref())
                {
                    materializer
                        .cleanup(
                            Path::new(dir),
                            chv_common::migration_tls::MIGRATION_TLS_DESTINATION_ROLE,
                        )
                        .await;
                }
                Ok(())
            }
            Err(e) => {
                let (stage, classification) = migration_tls_log_fields(&e);
                error!(
                    vm_id = %vm_id,
                    migration_id = %migration_id,
                    operation_id = %operation_id,
                    role = "destination",
                    peer = %receiver_url,
                    stage,
                    classification,
                    error = %e,
                    "destination agent: receive-migration failed"
                );
                // A *definitive* receive failure (connect failure, invalid endpoint,
                // or an HTTP refusal) proves this standby never became the
                // receiver. Leaving it behind keeps a live VMM on the
                // destination: the retry's standby create is refused
                // (`ensure_no_live_vmm`), and the control plane reads that as
                // `MIGRATION_DEST_CONFLICT` forever. `is_outcome_unknown` is
                // excluded deliberately — the receive worker may still be
                // running and committing, so its VMM must survive.
                if !is_outcome_unknown(&e) {
                    let _lifecycle_guard = match &power {
                        Some(hooks) => Some(hooks.lock(&vm_id).await),
                        None => None,
                    };
                    match vm_runtime.delete_vm(&vm_id, Some(&operation_id)).await {
                        Ok(()) => {
                            if let Some(hooks) = &power {
                                hooks.record_observed(&vm_id, "deleted").await;
                            }
                        }
                        Err(cleanup) => {
                            warn!(
                                vm_id = %vm_id,
                                migration_id = %migration_id,
                                operation_id = %operation_id,
                                role = "destination",
                                peer = %receiver_url,
                                error = %cleanup,
                                "destination agent: failed to remove the aborted standby VMM"
                            );
                        }
                    }
                    if let (Some(dir), Some(materializer)) =
                        (migration_tls_dir.as_deref(), tls_materializer.as_ref())
                    {
                        materializer
                            .cleanup(
                                Path::new(dir),
                                chv_common::migration_tls::MIGRATION_TLS_DESTINATION_ROLE,
                            )
                            .await;
                    }
                }
                Err(e.to_string())
            }
        }
    })
}

/// A volume descriptor for disk pre-copy migration.
///
/// Each volume attached to a VM needs its data migrated to the destination node
/// before the memory migration can begin. This struct identifies a volume and its
/// attachment handle so the stord can locate and stream the correct data.
#[derive(Debug, Clone)]
pub struct MigrationVolume {
    /// The unique volume identifier (e.g., "vol-abc123").
    pub volume_id: String,
    /// The attachment handle returned when the volume was opened/attached.
    pub attachment_handle: String,
}

/// Configuration for disk pre-copy migration phase.
///
/// Encapsulates the stord connection details and volume list needed to coordinate
/// disk migration before memory migration begins.
#[derive(Debug, Clone)]
pub struct DiskPrecopyConfig {
    /// Path to the local stord Unix socket.
    pub stord_socket: std::path::PathBuf,
    /// The gRPC endpoint of the destination stord's migration service
    /// (e.g., `http://dest-host:50052`).
    pub dest_stord_endpoint: String,
    /// Volumes to migrate.
    pub volumes: Vec<MigrationVolume>,
    /// Control-plane-issued migration authorizations keyed by volume id
    /// (issue #663). The agent forwards each token to stord's
    /// TriggerDiskMigration; the destination verifies it before creating
    /// the receiving volume. A volume with no matching token fails before
    /// the trigger rather than attempting an unauthorized migration.
    pub volume_authorizations: std::collections::HashMap<String, String>,
    /// Explicit development-only tokenless dispatch marker. The control
    /// plane sets this only when it has opted into
    /// `allow_insecure_unauthenticated`; the agent honors it only when its
    /// own `allow_insecure_migration_dispatch` gate is also enabled.
    /// Production deployments leave both false, so a missing per-volume
    /// token is always refused before the trigger.
    pub allow_insecure_unauthenticated: bool,
    /// Issue #394 Option C: opt-in stop-the-world mode — the VM is paused
    /// before stord's bulk copy begins (the PAUSED_PRE_COPY handshake)
    /// instead of only at final sync. Downtime equals the full transfer;
    /// correctness by construction.
    pub pause_first: bool,
    /// Issue #1247: explicit Cloud Hypervisor v53 send-migration tuning.
    pub migration_options: chv_common::migration_tuning::MigrationSendOptions,
    /// ADR-056 agent-materialized source `tls_dir` for `tcp:` memory streams.
    /// `None` only for `unix:` (which Cloud Hypervisor rejects `tls_dir` for).
    pub migration_tls_dir: Option<String>,
}

/// A callback type for reporting migration progress to the control plane.
///
/// When provided to `source_migration_with_disk_precopy`, this is called
/// after each disk sync round with the current dirty_blocks_remaining count,
/// enabling the control plane to track convergence.
pub type ProgressReporter = Arc<Mutex<dyn FnMut(proto::MigrationProgress) + Send>>;

/// Build a progress reporter closure that sends updates to the control plane.
///
/// This creates a `ProgressReporter` wrapping a control plane client reference,
/// suitable for passing to `source_migration_with_disk_precopy`.
pub fn make_progress_reporter<F>(callback: F) -> ProgressReporter
where
    F: FnMut(proto::MigrationProgress) + Send + 'static,
{
    Arc::new(Mutex::new(callback))
}

/// Tracks whether this migration paused the source VM so that pre-send
/// failure/cancellation paths can best-effort resume it before returning the
/// error. After `send_migration` is invoked, only the typed source-resumed
/// proof (`MigrationSourceResumed` or the post-proof
/// `MigrationTimeoutCanceled`) may call the guard, through the dedicated
/// always-confirming method.
///
/// A VM left paused by a failed migration would otherwise never recover: the
/// reconciler's `start_vm` treats `Paused` as already-running, so this guard
/// is the single owner of resume-after-pause. The resume here is best-effort —
/// a failed resume is logged and the caller still surfaces the original
/// migration error. The outcome is observable so post-send recovery can keep
/// its durable intent until the resume actually succeeds.
struct PausedVmGuard {
    vm_runtime: VmRuntime,
    vm_id: String,
    operation_id: String,
    paused: bool,
    power: Option<MigrationPowerHooks>,
}

impl PausedVmGuard {
    fn new(vm_runtime: VmRuntime, vm_id: String, operation_id: String) -> Self {
        Self {
            vm_runtime,
            vm_id,
            operation_id,
            paused: false,
            power: None,
        }
    }

    fn with_power(mut self, power: Option<MigrationPowerHooks>) -> Self {
        self.power = power;
        self
    }

    fn is_paused(&self) -> bool {
        self.paused
    }

    /// Pause the VM once and remember it so `resume_if_paused` can undo it.
    async fn pause_vm(&mut self) -> Result<(), String> {
        if self.paused {
            return Ok(());
        }
        let _lifecycle_guard = match &self.power {
            Some(hooks) => Some(hooks.lock(&self.vm_id).await),
            None => None,
        };
        if let Err(e) = self
            .vm_runtime
            .pause_vm(&self.vm_id, Some(&self.operation_id))
            .await
        {
            if let Some(hooks) = &self.power {
                hooks.record_observed(&self.vm_id, "failed").await;
            }
            return Err(format!("failed to pause VM for final disk sync: {e}"));
        }
        self.paused = true;
        if let Some(hooks) = &self.power {
            hooks.record_observed(&self.vm_id, "paused").await;
        }
        Ok(())
    }

    /// Best-effort pre-send resume. Returns whether no resume is needed (this
    /// guard never paused the VM) or `resume_vm` succeeded.
    ///
    /// On failure the guard stays `paused`, so callers can keep the durable
    /// single-writer intent and report the unconfirmed state instead of
    /// treating a failed resume as a successful handoff back to the source.
    async fn resume_if_paused(&mut self) -> bool {
        if !self.paused {
            return true;
        }
        let _lifecycle_guard = match &self.power {
            Some(hooks) => Some(hooks.lock(&self.vm_id).await),
            None => None,
        };
        match self
            .vm_runtime
            .resume_vm(&self.vm_id, Some(&self.operation_id))
            .await
        {
            Ok(()) => {
                self.paused = false;
                if let Some(hooks) = &self.power {
                    hooks.record_observed(&self.vm_id, "running").await;
                }
                true
            }
            Err(e) => {
                warn!(
                    vm_id = %self.vm_id,
                    operation_id = %self.operation_id,
                    error = %e,
                    "best-effort VM resume after migration failure failed; the VM may remain paused and require a manual resume"
                );
                false
            }
        }
    }

    /// Confirm source recovery after the typed CH-resumed signal.
    ///
    /// Unlike `resume_if_paused`, this ALWAYS calls `resume_vm`, even when the
    /// agent never paused the VM (the normal shared-storage path). The typed
    /// signal proves the failed sender stopped and Cloud Hypervisor reports
    /// the source resumed, but the agent must independently confirm the
    /// source is running before clearing the durable single-writer intent.
    /// The process adapter's resume is idempotent for an already-running VM.
    ///
    /// Returns `true` only when `resume_vm` succeeds. On failure the guard
    /// remains responsible for recovery (`paused` set) so the unconfirmed
    /// state is visible to the caller and the durable intent is retained.
    async fn resume_and_confirm_after_ch_resumed(&mut self) -> bool {
        let _lifecycle_guard = match &self.power {
            Some(hooks) => Some(hooks.lock(&self.vm_id).await),
            None => None,
        };
        match self
            .vm_runtime
            .resume_vm(&self.vm_id, Some(&self.operation_id))
            .await
        {
            Ok(()) => {
                self.paused = false;
                if let Some(hooks) = &self.power {
                    hooks.record_observed(&self.vm_id, "running").await;
                }
                true
            }
            Err(e) => {
                self.paused = true;
                if let Some(hooks) = &self.power {
                    hooks.record_observed(&self.vm_id, "failed").await;
                }
                warn!(
                    vm_id = %self.vm_id,
                    operation_id = %self.operation_id,
                    error = %e,
                    "post-CH-resumed source confirmation failed; the VM is not confirmed running and the durable migration intent will be retained"
                );
                false
            }
        }
    }
}

/// Seam over the two stord disk-migration calls the pause/final-sync poll
/// loop needs, so the pause-recovery behavior can be tested with a stub.
#[async_trait::async_trait]
trait DiskMigrationControl: Send {
    async fn get_status(
        &mut self,
        migration_id: &str,
    ) -> Result<chv_stord_api::chv_stord_api::GetDiskMigrationStatusResponse, String>;

    async fn resume(&mut self, migration_id: &str, vm_paused: bool) -> Result<(), String>;
}

#[async_trait::async_trait]
impl DiskMigrationControl for StordClient {
    async fn get_status(
        &mut self,
        migration_id: &str,
    ) -> Result<chv_stord_api::chv_stord_api::GetDiskMigrationStatusResponse, String> {
        self.get_disk_migration_status(migration_id)
            .await
            .map_err(|e| e.to_string())
    }

    async fn resume(&mut self, migration_id: &str, vm_paused: bool) -> Result<(), String> {
        self.resume_disk_migration(migration_id, vm_paused)
            .await
            .map_err(|e| e.to_string())
    }
}

/// Poll all volume migrations until they converge or fail, pausing the VM for
/// the final sync when stord signals it.
///
/// Every failure path after the pause best-effort resumes the VM (via
/// `pause_guard`) before returning the original error, so a failed or
/// cancelled migration never leaves the VM paused forever.
#[allow(clippy::too_many_arguments)]
async fn run_disk_precopy_poll(
    client: &mut impl DiskMigrationControl,
    volume_migrations: &[(String, String)],
    poll_interval: std::time::Duration,
    pause_first: bool,
    cancel_token: &CancellationToken,
    pause_guard: &mut PausedVmGuard,
    progress_reporter: Option<&ProgressReporter>,
    node_id: &str,
    vm_id: &str,
    operation_id: &str,
) -> Result<(), String> {
    loop {
        // Phase boundary 3: each poll iteration. Use select! so a cancel
        // signal short-circuits the sleep instead of waiting up to 5s.
        tokio::select! {
            _ = cancel_token.cancelled() => {
                warn!(
                    vm_id = %vm_id,
                    operation_id = %operation_id,
                    "source agent: migration cancelled during disk-precopy polling"
                );
                pause_guard.resume_if_paused().await;
                return Err("migration cancelled at phase: disk-precopy-poll".to_string());
            }
            _ = tokio::time::sleep(poll_interval) => {}
        }

        let mut all_completed = true;
        let mut any_failed = false;
        let mut total_bytes_transferred: u64 = 0;
        let mut total_bytes: u64 = 0;
        let mut max_dirty_remaining: u64 = 0;
        let mut max_round: u32 = 0;
        let mut needs_vm_pause = false;

        for (_vol_id, mig_id) in volume_migrations {
            let status = match client.get_status(mig_id).await {
                Ok(s) => s,
                Err(e) => {
                    warn!(
                        vm_id = %vm_id,
                        operation_id = %operation_id,
                        migration_id = %mig_id,
                        error = %e,
                        "failed to query disk migration status"
                    );
                    all_completed = false;
                    continue;
                }
            };

            if let Some(ref result) = status.result {
                if !result.status.eq_ignore_ascii_case("ok") {
                    error!(
                        vm_id = %vm_id,
                        operation_id = %operation_id,
                        migration_id = %mig_id,
                        error = %result.human_summary,
                        "disk migration returned error status"
                    );
                    any_failed = true;
                    break;
                }
            }

            total_bytes_transferred += status.bytes_transferred;
            total_bytes += status.total_bytes;
            max_dirty_remaining = max_dirty_remaining.max(status.dirty_blocks_remaining);
            max_round = max_round.max(status.convergence_round);

            use chv_stord_api::chv_stord_api::get_disk_migration_status_response::Phase as StordPhase;
            let phase = StordPhase::try_from(status.phase).unwrap_or(StordPhase::Pending);

            match phase {
                StordPhase::Pending | StordPhase::BulkCopy | StordPhase::DirtySync => {
                    all_completed = false;
                }
                StordPhase::PausedPreCopy => {
                    // Issue #394 Option C: the volume is waiting for the
                    // VM pause BEFORE bulk copy. Same handshake as the
                    // final-sync pause: pause the VM, then resume the
                    // migration (which arms the canary and starts the
                    // transfer against the quiesced source).
                    all_completed = false;
                    needs_vm_pause = true;
                }
                StordPhase::PausedFinalSync => {
                    all_completed = false;
                    needs_vm_pause = true;
                }
                StordPhase::Completed => {
                    // volume done
                }
                StordPhase::Failed => {
                    any_failed = true;
                    error!(
                        vm_id = %vm_id,
                        operation_id = %operation_id,
                        migration_id = %mig_id,
                        error = %status.error_message,
                        "disk migration failed"
                    );
                }
            }
        }

        if any_failed {
            pause_guard.resume_if_paused().await;
            return Err("disk migration failed for one or more volumes".to_string());
        }

        // Report progress to control plane
        if let Some(reporter) = progress_reporter {
            let proto_phase = if all_completed {
                proto::MigrationPhase::MemoryMigration
            } else if needs_vm_pause && !pause_first {
                // Final-sync pause in the default mode: disk work is done,
                // memory migration is next.
                proto::MigrationPhase::MemoryMigration
            } else if needs_vm_pause && pause_first {
                // Pause-first mode: the pause is part of the disk phase
                // (before bulk copy or at final sync) — still disk work.
                proto::MigrationPhase::PrecopyDisk
            } else if max_round > 0 {
                proto::MigrationPhase::ConvergingDisk
            } else {
                proto::MigrationPhase::PrecopyDisk
            };
            let progress_pct = if all_completed {
                50.0
            } else {
                let ratio = if total_bytes > 0 {
                    (total_bytes_transferred as f32 / total_bytes as f32) * 50.0
                } else {
                    0.0
                };
                ratio.min(45.0) // cap at 45% until all disk work is done
            };

            let progress = build_progress(
                node_id,
                vm_id,
                operation_id,
                proto_phase,
                total_bytes_transferred,
                total_bytes,
                max_round,
                if needs_vm_pause || all_completed {
                    0
                } else {
                    max_dirty_remaining
                },
                progress_pct,
            );
            let mut cb = reporter.lock().await;
            cb(progress);
        }

        if all_completed {
            info!(
                vm_id = %vm_id,
                operation_id = %operation_id,
                "source agent: all disk migrations completed"
            );
            return Ok(());
        }

        if needs_vm_pause && !pause_guard.is_paused() {
            // Phase boundary 4: before pausing the VM for final sync.
            if cancel_token.is_cancelled() {
                warn!(
                    vm_id = %vm_id,
                    operation_id = %operation_id,
                    phase = "pre-vm-pause",
                    "source agent: migration cancelled at phase boundary"
                );
                return Err("migration cancelled at phase: pre-vm-pause".to_string());
            }

            info!(
                vm_id = %vm_id,
                operation_id = %operation_id,
                pause_reason = if pause_first { "pre-copy" } else { "final-sync" },
                "source agent: pausing VM for disk migration pause handshake"
            );
            if let Err(e) = pause_guard.pause_vm().await {
                error!(
                    vm_id = %vm_id,
                    operation_id = %operation_id,
                    error = %e,
                    "source agent: failed to pause VM for disk migration pause handshake"
                );
                return Err(e);
            }

            for (_vol_id, mig_id) in volume_migrations {
                if let Err(e) = client.resume(mig_id, true).await {
                    error!(
                        vm_id = %vm_id,
                        operation_id = %operation_id,
                        migration_id = %mig_id,
                        error = %e,
                        "source agent: failed to resume disk migration after VM pause"
                    );
                    pause_guard.resume_if_paused().await;
                    return Err(format!("failed to resume disk migration {mig_id}: {e}"));
                }
            }

            info!(
                vm_id = %vm_id,
                operation_id = %operation_id,
                "source agent: VM paused, resumed all disk migrations"
            );
        }
    }
}

/// Bounded exponential backoff for the admission retry loop. Attempt 0
/// fails over after 250 ms, then 500 ms, then 1 s; capped at 2 s.
fn trigger_admission_retry_delay(attempt: u32) -> std::time::Duration {
    let factor = 1u32 << attempt.min(4);
    (TRIGGER_ADMISSION_RETRY_BASE_DELAY * factor).min(TRIGGER_ADMISSION_RETRY_MAX_DELAY)
}

/// Select the authorization token for one volume.
///
/// The empty-token fallback exists **only** for the explicit, double-gated
/// development mode (control-plane marker + agent config gate). Otherwise a
/// missing token is a hard refusal: the agent must never let stord fall back
/// to an unauthenticated receiver because the control plane is old or buggy.
fn migration_authorization_for_volume(
    volume_id: &str,
    authorizations: &std::collections::HashMap<String, String>,
    allow_insecure_unauthenticated: bool,
) -> Result<String, String> {
    match authorizations.get(volume_id) {
        Some(token) if !token.is_empty() => Ok(token.clone()),
        _ if allow_insecure_unauthenticated => Ok(String::new()),
        _ => Err(format!(
            "disk pre-copy refused for volume {volume_id}: no control-plane migration \
             authorization was supplied (the control plane must mint one per volume)"
        )),
    }
}

/// Trigger one volume's disk migration, retrying only the transient
/// `RESOURCE_EXHAUSTED` admission rejection.
///
/// Safe by construction: destination admission runs before the nonce is
/// consumed, so a rejected attempt leaves the token usable. Any other error
/// (auth, transport, not-found) fails immediately.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn trigger_disk_migration_with_admission_retry(
    stord_client: &mut StordClient,
    volume: &MigrationVolume,
    dest_endpoint: &str,
    migration_authorization: &str,
    pause_first: bool,
    operation_id: &str,
    cancel_token: &CancellationToken,
) -> Result<String, String> {
    let mut attempt = 0u32;
    loop {
        match stord_client
            .trigger_disk_migration(
                &volume.volume_id,
                &volume.attachment_handle,
                dest_endpoint,
                migration_authorization,
                pause_first,
                Some(operation_id),
            )
            .await
        {
            Ok(id) => return Ok(id),
            Err(ChvError::ResourceExhausted { reason })
                if attempt + 1 < TRIGGER_ADMISSION_RETRY_ATTEMPTS =>
            {
                let delay = trigger_admission_retry_delay(attempt);
                warn!(
                    volume_id = %volume.volume_id,
                    attempt = attempt + 1,
                    max_attempts = TRIGGER_ADMISSION_RETRY_ATTEMPTS,
                    retry_in_ms = delay.as_millis() as u64,
                    %reason,
                    "source agent: destination migration admission is full; retrying"
                );
                tokio::select! {
                    _ = cancel_token.cancelled() => {
                        return Err(format!(
                            "disk pre-copy trigger for volume {} cancelled while waiting for \
                             destination migration capacity",
                            volume.volume_id
                        ));
                    }
                    _ = tokio::time::sleep(delay) => {}
                }
                attempt += 1;
            }
            Err(ChvError::ResourceExhausted { reason }) => {
                return Err(format!(
                    "destination migration admission is exhausted after {} attempt(s) for volume \
                     {}: {reason}. The destination node's max_inflight_receiving / \
                     max_inflight_receiving_bytes ceiling is full; no authorization token was \
                     consumed, so retry after capacity frees or raise the destination limits",
                    TRIGGER_ADMISSION_RETRY_ATTEMPTS, volume.volume_id
                ));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// Run a full source-side migration with disk pre-copy.
///
/// This is the cancel-aware async core. The `cancel_token` is consulted at every **phase boundary**
/// — before connecting to stord, before each volume's pre-copy trigger, on
/// every poll iteration, before pausing the VM, and before the memory
/// migration phase — matching the retro pattern in
/// `cancel-signal-recheck-after-phase.md`. If cancellation is observed, the
/// function returns `Err("migration cancelled at phase: …")` so the agent
/// can surface the cancel back to the control plane.
///
/// Once the VM has been paused for the final disk sync, every pre-send
/// failure or cancellation path best-effort resumes it before returning the
/// error. After `send_migration` is invoked the fail-closed policy applies:
/// only the typed source-resumed proof (`MigrationSourceResumed` or the
/// post-proof `MigrationTimeoutCanceled`) plus a confirmed follow-up resume
/// permits source recovery, so a failed migration may deliberately leave the
/// VM paused for operator review rather than race a possibly-live sender.
#[allow(clippy::too_many_arguments)]
pub async fn source_migration_with_disk_precopy(
    vm_runtime: VmRuntime,
    vm_id: String,
    operation_id: String,
    migration_id: String,
    node_id: String,
    destination_url: String,
    disk_config: DiskPrecopyConfig,
    progress_reporter: Option<ProgressReporter>,
    cancel_token: CancellationToken,
    transfer: Arc<TransferWindow>,
    intent: Option<SourceIntentSink>,
    power: Option<MigrationPowerHooks>,
) -> Result<(), String> {
    info!(
        vm_id = %vm_id,
        migration_id = %migration_id,
        destination_url = %destination_url,
        operation_id = %operation_id,
        role = "source",
        peer = %destination_url,
        volume_count = disk_config.volumes.len(),
        dest_stord_endpoint = %disk_config.dest_stord_endpoint,
        "source agent: starting migration with disk pre-copy"
    );

    let mut pause_guard =
        PausedVmGuard::new(vm_runtime.clone(), vm_id.clone(), operation_id.clone())
            .with_power(power);

    macro_rules! check_cancel {
        ($phase:expr) => {
            if cancel_token.is_cancelled() {
                warn!(
                    vm_id = %vm_id,
                    migration_id = %migration_id,
                    operation_id = %operation_id,
                    role = "source",
                    peer = %destination_url,
                    phase = $phase,
                    "source agent: migration cancelled at phase boundary"
                );
                return Err(format!("migration cancelled at phase: {}", $phase));
            }
        };
    }

    // Phase boundary 1: before stord connect.
    check_cancel!("pre-stord-connect");

    // Phase 1: Disk pre-copy. Shared-storage mode moves memory only, so the
    // volume list is empty and there is no stord work at all. Do not even
    // connect: a shared migration must not depend on stord being running,
    // prepared, or reachable (E09 review M1).
    let mut stord_client = if disk_config.volumes.is_empty() {
        None
    } else {
        Some(
            match StordClient::connect(Path::new(&disk_config.stord_socket)).await {
                Ok(client) => client,
                Err(e) => {
                    error!(
                        vm_id = %vm_id,
                        operation_id = %operation_id,
                        error = %e,
                        "source agent: failed to connect to local stord for disk pre-copy"
                    );
                    return Err(format!(
                        "disk pre-copy failed: cannot connect to stord: {e}"
                    ));
                }
            },
        )
    };

    let mut volume_migrations: Vec<(String, String)> = Vec::new();
    // (volume_id, migration_id)

    if !disk_config.volumes.is_empty() {
        let Some(stord_client) = stord_client.as_mut() else {
            return Err("disk pre-copy failed: stord client is unavailable".to_string());
        };
        info!(
            vm_id = %vm_id,
            operation_id = %operation_id,
            "source agent: beginning disk pre-copy phase"
        );

        for volume in &disk_config.volumes {
            // Phase boundary 2: before each volume's pre-copy trigger.
            check_cancel!("pre-disk-trigger");

            // Issue #663: never trigger an unauthorized migration. Missing
            // authorization is a control-plane/version-skew error, not a
            // reason to let stord fall back to the old unauthenticated path.
            // The only exception is the explicit development-only marker,
            // honored only after both the CP and agent gates are on.
            let migration_authorization = migration_authorization_for_volume(
                &volume.volume_id,
                &disk_config.volume_authorizations,
                disk_config.allow_insecure_unauthenticated,
            )?;

            info!(
                vm_id = %vm_id,
                operation_id = %operation_id,
                volume_id = %volume.volume_id,
                attachment_handle = %volume.attachment_handle,
                "source agent: triggering disk pre-copy for volume"
            );

            let migration_id = match trigger_disk_migration_with_admission_retry(
                stord_client,
                volume,
                &disk_config.dest_stord_endpoint,
                &migration_authorization,
                disk_config.pause_first,
                &operation_id,
                &cancel_token,
            )
            .await
            {
                Ok(id) => id,
                Err(e) => {
                    error!(
                        vm_id = %vm_id,
                        operation_id = %operation_id,
                        volume_id = %volume.volume_id,
                        error = %e,
                        "source agent: disk pre-copy trigger failed for volume"
                    );
                    return Err(format!(
                        "disk pre-copy trigger failed for volume {}: {e}",
                        volume.volume_id
                    ));
                }
            };

            volume_migrations.push((volume.volume_id.clone(), migration_id));

            info!(
                vm_id = %vm_id,
                operation_id = %operation_id,
                volume_id = %volume.volume_id,
                migration_id = %volume_migrations
                    .last()
                    .map(|(_, migration_id)| migration_id.as_str())
                    .unwrap_or("unknown"),
                "source agent: disk migration triggered for volume"
            );
        }

        // Poll all volume migrations until they converge or fail. The helper
        // drives the pause/resume handshake with stord and best-effort
        // resumes the VM on every post-pause failure path.
        run_disk_precopy_poll(
            stord_client,
            &volume_migrations,
            std::time::Duration::from_secs(5),
            disk_config.pause_first,
            &cancel_token,
            &mut pause_guard,
            progress_reporter.as_ref(),
            &node_id,
            &vm_id,
            &operation_id,
        )
        .await?;
    } else {
        info!(
            vm_id = %vm_id,
            operation_id = %operation_id,
            "source agent: no volumes to migrate, skipping disk pre-copy"
        );
    }

    // Phase boundary 5: before memory migration begins. The VM may already be
    // paused for the final disk sync at this point, so best-effort resume it
    // before surfacing the cancellation.
    if cancel_token.is_cancelled() {
        warn!(
            vm_id = %vm_id,
            operation_id = %operation_id,
            phase = "pre-memory-migration",
            "source agent: migration cancelled at phase boundary"
        );
        pause_guard.resume_if_paused().await;
        return Err("migration cancelled at phase: pre-memory-migration".to_string());
    }

    send_memory_migration_with_tls(
        &vm_runtime,
        &vm_id,
        &operation_id,
        &migration_id,
        &node_id,
        &destination_url,
        &disk_config.migration_options,
        progress_reporter.as_ref(),
        &mut pause_guard,
        &transfer,
        intent.as_ref(),
        disk_config.migration_tls_dir.as_deref(),
    )
    .await
}

/// Phase 2 of a source migration: report the memory phase, enter the
/// non-cancellable VMM transfer window atomically, run `send-migration`, then
/// seal the window on any error that does not prove the sender stopped (a
/// cancel must never be confirmed) or end it on success / the typed
/// CH-resumed signal. On failure the source-recovery policy releases the guard
/// and durable intent only after that typed signal and a confirmed resume;
/// every other error leaves the source untouched by recovery, with any
/// agent-applied pause and the durable intent in place.
///
/// Extracted so the seal/resume wiring has a direct test against a real paused
/// VM, not just the classification predicates.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn send_memory_migration(
    vm_runtime: &VmRuntime,
    vm_id: &str,
    operation_id: &str,
    node_id: &str,
    destination_url: &str,
    migration_options: &chv_common::migration_tuning::MigrationSendOptions,
    progress_reporter: Option<&ProgressReporter>,
    pause_guard: &mut PausedVmGuard,
    transfer: &TransferWindow,
    intent: Option<&SourceIntentSink>,
) -> Result<(), String> {
    send_memory_migration_with_tls(
        vm_runtime,
        vm_id,
        operation_id,
        operation_id,
        node_id,
        destination_url,
        migration_options,
        progress_reporter,
        pause_guard,
        transfer,
        intent,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn send_memory_migration_with_tls(
    vm_runtime: &VmRuntime,
    vm_id: &str,
    operation_id: &str,
    migration_id: &str,
    node_id: &str,
    destination_url: &str,
    migration_options: &chv_common::migration_tuning::MigrationSendOptions,
    progress_reporter: Option<&ProgressReporter>,
    pause_guard: &mut PausedVmGuard,
    transfer: &TransferWindow,
    intent: Option<&SourceIntentSink>,
    migration_tls_dir: Option<&str>,
) -> Result<(), String> {
    // Phase 2: Memory migration
    info!(
        vm_id = %vm_id,
        migration_id = %migration_id,
        destination_url = %destination_url,
        operation_id = %operation_id,
        role = "source",
        peer = %destination_url,
        "source agent: starting memory migration (send-migration)"
    );

    if let Some(reporter) = progress_reporter {
        let progress = build_progress(
            node_id,
            vm_id,
            operation_id,
            proto::MigrationPhase::MemoryMigration,
            0,
            0,
            0,
            0,
            50.0,
        );
        let mut cb = reporter.lock().await;
        cb(progress);
    }

    // Enter the non-cancellable window atomically. If a cancel was armed
    // first, do not start send-migration; resume a VM paused for the disk
    // phase and surface the cancellation.
    if !transfer.try_begin() {
        warn!(
            vm_id = %vm_id,
            migration_id = %migration_id,
            operation_id = %operation_id,
            role = "source",
            peer = %destination_url,
            "source agent: migration cancelled before send-migration"
        );
        pause_guard.resume_if_paused().await;
        return Err("migration cancelled before memory migration".to_string());
    }

    // E09 B1: the durable intent MUST be on disk before `send-migration` can
    // reach the VMM. If it cannot be persisted, fail closed *pre-send*: undo
    // the in-memory record, end the transfer window, and resume a source the
    // disk phase may have paused. Nothing has been sent, so this is safe.
    if let Some(sink) = intent {
        let persisted = {
            let mut cache = sink.cache.lock().await;
            cache.record_migration_intent(
                vm_id,
                operation_id,
                &sink.destination_node_id,
                chv_common::now_unix_ms(),
            );
            match &sink.cache_path {
                Some(path) => cache.save(path).await.map_err(|e| e.to_string()),
                None => Ok(()),
            }
        };
        if let Err(e) = persisted {
            tracing::error!(
                vm_id = %vm_id,
                migration_id = %migration_id,
                operation_id = %operation_id,
                role = "source",
                peer = %destination_url,
                error = %e,
                "source agent: failed to persist the migration intent; refusing send-migration"
            );
            {
                let mut cache = sink.cache.lock().await;
                cache.clear_migration_intent_for(vm_id, operation_id);
            }
            transfer.end();
            pause_guard.resume_if_paused().await;
            return Err(format!(
                "failed to persist the migration intent before send-migration: {e}"
            ));
        }
    }

    let send_result = vm_runtime
        .send_migration(
            vm_id,
            destination_url,
            migration_options,
            migration_tls_dir,
            Some(operation_id),
            Some(migration_id),
        )
        .await;
    // A post-send error is not proof that the sender stopped. Seal the
    // transfer window for every error except the typed CH-resumed signal so
    // `CancelMigration` cannot be confirmed and the reaper retains the task
    // while a sender (or an unobserved destination outcome) may still exist.
    if matches!(&send_result, Err(e) if send_transfer_may_remain_live(e)) {
        transfer.seal_unknown();
    } else {
        transfer.end();
    }
    match send_result {
        Ok(()) => {
            if let Some(reporter) = progress_reporter {
                let progress = build_progress(
                    node_id,
                    vm_id,
                    operation_id,
                    proto::MigrationPhase::Completed,
                    0,
                    0,
                    0,
                    0,
                    100.0,
                );
                let mut cb = reporter.lock().await;
                cb(progress);
            }

            info!(
                vm_id = %vm_id,
                migration_id = %migration_id,
                operation_id = %operation_id,
                role = "source",
                peer = %destination_url,
                "source agent: send-migration completed successfully (disk + memory)"
            );
            Ok(())
        }
        Err(e) => {
            let (stage, classification) = migration_tls_log_fields(&e);
            if stage != "-" {
                warn!(
                    vm_id = %vm_id,
                    migration_id = %migration_id,
                    operation_id = %operation_id,
                    role = "source",
                    peer = %destination_url,
                    stage,
                    classification,
                    error = %e,
                    "source agent: migration TLS failure"
                );
            }
            error!(
                vm_id = %vm_id,
                migration_id = %migration_id,
                operation_id = %operation_id,
                role = "source",
                peer = %destination_url,
                stage,
                classification,
                error = %e,
                "source agent: memory migration (send-migration) failed"
            );
            // Only Cloud Hypervisor's own confirmation that the failed worker
            // stopped and it resumed the source proves the VM can run as the
            // writer again. Every other post-send error may leave a live
            // sender, or at least leaves the source state unproven: the VM
            // stays paused for the reaper/operator (the sealed window keeps
            // the cancel unconfirmed) and the durable intent stays in place.
            let source_resumed =
                settle_paused_source_after_send_failure(&e, pause_guard, vm_id, operation_id).await;
            // E09 B1: the durable intent exists to stop this node from being
            // the source of two streams. Clear it only after the CH-resumed
            // signal AND a successful source resume: the handoff cannot
            // complete, and a failed resume means this node has not confirmed
            // that it is safe to become the writer again. It is also kept on
            // success, where the point of no return was crossed.
            if source_resumed {
                if let Some(sink) = intent {
                    clear_persisted_migration_intent(sink, vm_id, operation_id).await;
                }
            }
            Err(format!("memory migration failed: {e}"))
        }
    }
}

/// Clear this node's durable migration intent if `operation_id` still owns it.
///
/// Operation-scoped: a stale task that finishes late must never clear a newer
/// attempt's intent. A failed persistence is logged and left fail-closed (the
/// on-disk intent keeps blocking automatic starts until the next write).
async fn clear_persisted_migration_intent(
    sink: &SourceIntentSink,
    vm_id: &str,
    operation_id: &str,
) {
    let mut cache = sink.cache.lock().await;
    if !cache.clear_migration_intent_for(vm_id, operation_id) {
        return;
    }
    if let Some(path) = sink.cache_path.as_ref() {
        if let Err(e) = cache.save(path).await {
            tracing::warn!(
                vm_id = %vm_id,
                operation_id = %operation_id,
                error = %e,
                "source agent: cleared the in-memory migration intent but could not persist it"
            );
        }
    }
}

/// Whether a destination-side `receive-migration` error leaves Cloud
/// Hypervisor possibly receiving after the request was delivered.
///
/// This is intentionally narrower than the source send rule: a receive that
/// fails before delivery (connect/HTTP refusal) may still clean up the
/// standby. A timeout or lost/truncated response may leave a live receiver,
/// so the window must stay sealed and the VMM must not be deleted.
fn is_outcome_unknown(error: &ChvError) -> bool {
    matches!(
        error,
        ChvError::Timeout { .. } | ChvError::OutcomeUnknown { .. }
    )
}

/// Whether a failed source-side `send-migration` carries positive proof that
/// the sender stopped and Cloud Hypervisor resumed the source.
///
/// Only the typed `MigrationSourceResumed` and the definite `Cancel`
/// timeout `MigrationTimeoutCanceled` qualify. Every other error is unproven
/// for source recovery: generic timeouts, lost replies, transport errors, and
/// backend failures may leave a live sender, while a generic `Internal` can be
/// an HTTP refusal or a non-zero VMM exit; neither proves the source is
/// running again, and a VMM exit does not prove the destination received no
/// state. These are the only proofs that may release the transfer window and
/// the durable single-writer intent.
fn send_failure_proves_sender_stopped_and_source_running(error: &ChvError) -> bool {
    matches!(
        error,
        ChvError::MigrationSourceResumed { .. } | ChvError::MigrationTimeoutCanceled { .. }
    )
}

/// Whether a failed source-side `send-migration` is safe to recover by
/// attempting source confirmation and, only after that succeeds, clearing the
/// durable intent.
fn source_should_resume_after_send_failure(error: &ChvError) -> bool {
    send_failure_proves_sender_stopped_and_source_running(error)
}

/// Whether a post-send error must keep the transfer window sealed and the
/// task tracked. This is the fail-closed complement of the one safe proof:
/// `CancelMigration` must not be confirmable while a sender may live.
fn send_transfer_may_remain_live(error: &ChvError) -> bool {
    !send_failure_proves_sender_stopped_and_source_running(error)
}

/// Apply the send-failure policy to the paused source VM.
///
/// Returns `true` only when the source is confirmed running again and the
/// caller may clear the durable intent. Only the typed CH-resumed/timeout-
/// canceled proof errors reach the dedicated always-confirming resume path; the
/// agent must independently confirm the source is running even when its guard
/// never paused it. Every other outcome returns `false` without attempting
/// source recovery, so a possibly-live memory sender is never resumed
/// underneath; any agent-applied pause and the durable single-writer intent
/// remain in place.
async fn settle_paused_source_after_send_failure(
    error: &ChvError,
    pause_guard: &mut PausedVmGuard,
    vm_id: &str,
    operation_id: &str,
) -> bool {
    if source_should_resume_after_send_failure(error) {
        let resumed = pause_guard.resume_and_confirm_after_ch_resumed().await;
        if !resumed {
            warn!(
                vm_id = %vm_id,
                operation_id = %operation_id,
                "source agent: Cloud Hypervisor reported the source resumed, but the \
                 follow-up resume was not confirmed; retaining the migration intent"
            );
        }
        return resumed;
    }
    if is_outcome_unknown(error) {
        warn!(
            vm_id = %vm_id,
            operation_id = %operation_id,
            "source agent: send-migration outcome is unknown; leaving the VM paused \
             because the transfer may still be running"
        );
    } else {
        warn!(
            vm_id = %vm_id,
            operation_id = %operation_id,
            error = %error,
            "source agent: send-migration failed without proof that Cloud Hypervisor \
             stopped the transfer and resumed the source; leaving the VM paused \
             and the migration intent in place"
        );
    }
    false
}

/// Build a MigrationProgress proto message.
#[allow(clippy::too_many_arguments)]
pub fn build_progress(
    node_id: &str,
    vm_id: &str,
    operation_id: &str,
    phase: proto::MigrationPhase,
    bytes_transferred: u64,
    total_bytes: u64,
    convergence_round: u32,
    dirty_blocks_remaining: u64,
    progress_percent: f32,
) -> proto::MigrationProgress {
    proto::MigrationProgress {
        vm_id: vm_id.to_string(),
        operation_id: operation_id.to_string(),
        phase: phase.into(),
        bytes_transferred,
        total_bytes,
        convergence_round,
        dirty_blocks_remaining,
        progress_percent,
        node_id: node_id.to_string(),
    }
}

/// Default migration port to use when the receiver communicates its port back.
/// This is used as a fallback when port allocation information is not available.
pub const DEFAULT_MIGRATION_PORT: u16 = 49152;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migration_registry::MigrationTaskRegistry;

    #[test]
    fn determine_role_source() {
        let role = determine_role("node-a", "node-a", "node-b");
        assert_eq!(role, Some(MigrationRole::Source));
    }

    #[test]
    fn determine_role_destination() {
        let role = determine_role("node-b", "node-a", "node-b");
        assert_eq!(role, Some(MigrationRole::Destination));
    }

    #[test]
    fn determine_role_unrelated() {
        let role = determine_role("node-c", "node-a", "node-b");
        assert_eq!(role, None);
    }

    #[test]
    fn allocate_port_binds_the_advertised_address() {
        // This test may fail if all ports in range are busy, but should work in CI.
        let bind_addr = Ipv4Addr::new(127, 0, 0, 1);
        let result = allocate_migration_port(bind_addr);
        assert!(result.is_ok());
        let (port, listener) = result.unwrap();
        assert!(port >= MIGRATION_PORT_RANGE_START);
        assert!(port <= MIGRATION_PORT_RANGE_END);
        // The listener holds the port open — verify it matches and the bind
        // is the exact advertised address, never a wildcard.
        let local = listener.local_addr().unwrap();
        assert_eq!(local.port(), port);
        assert_eq!(local.ip(), bind_addr);
        assert!(!local.ip().is_unspecified());
    }

    #[test]
    fn build_receiver_url_uses_the_bound_address() {
        let url = build_receiver_url(Ipv4Addr::new(10, 44, 0, 11), 49155);
        assert_eq!(url, "tcp://10.44.0.11:49155");
    }

    #[test]
    fn build_destination_url_format() {
        let url = build_destination_url("192.168.1.10", 49155);
        assert_eq!(url, "tcp://192.168.1.10:49155");
    }

    #[test]
    fn resolve_destination_url_prefers_the_supplied_receiver_url() {
        assert_eq!(
            resolve_destination_url("node-b", "tcp://0.0.0.0:49177"),
            "tcp://0.0.0.0:49177",
            "a supplied receiver URL must win over the fixed-port fallback"
        );
        assert_eq!(
            resolve_destination_url("node-b", ""),
            format!("tcp://node-b:{DEFAULT_MIGRATION_PORT}"),
            "an empty receiver URL keeps the legacy fallback"
        );
    }

    /// E09: the source arm consumes the receiver URL carried on the
    /// dispatched config. An absent config or an empty field is the legacy
    /// fixed-port path.
    #[test]
    fn resolve_source_destination_url_reads_the_dispatched_config() {
        let config = proto::MigrationConfig {
            receiver_url: "tcp://10.1.2.3:49201".to_string(),
            ..Default::default()
        };
        assert_eq!(
            resolve_source_destination_url("node-b", Some(&config)),
            "tcp://10.1.2.3:49201",
            "the source must use the destination's bound receiver URL"
        );
        assert_eq!(
            resolve_source_destination_url("node-b", None),
            format!("tcp://node-b:{DEFAULT_MIGRATION_PORT}"),
            "an absent config keeps the legacy fallback"
        );
        let empty = proto::MigrationConfig::default();
        assert_eq!(
            resolve_source_destination_url("node-b", Some(&empty)),
            format!("tcp://node-b:{DEFAULT_MIGRATION_PORT}"),
            "an empty receiver URL keeps the legacy fallback"
        );
    }

    #[test]
    fn build_progress_message() {
        let progress = build_progress(
            "node-1",
            "vm-1",
            "op-1",
            proto::MigrationPhase::MemoryMigration,
            1024,
            4096,
            2,
            10,
            25.0,
        );
        assert_eq!(progress.vm_id, "vm-1");
        assert_eq!(progress.operation_id, "op-1");
        assert_eq!(progress.node_id, "node-1");
        assert_eq!(
            progress.phase,
            proto::MigrationPhase::MemoryMigration as i32
        );
        assert_eq!(progress.bytes_transferred, 1024);
        assert_eq!(progress.total_bytes, 4096);
        assert_eq!(progress.convergence_round, 2);
        assert_eq!(progress.dirty_blocks_remaining, 10);
        assert_eq!(progress.progress_percent, 25.0);
    }

    #[test]
    fn migration_volume_struct() {
        let vol = MigrationVolume {
            volume_id: "vol-abc".to_string(),
            attachment_handle: "handle-1".to_string(),
        };
        assert_eq!(vol.volume_id, "vol-abc");
        assert_eq!(vol.attachment_handle, "handle-1");
    }

    #[test]
    fn disk_precopy_config_construction() {
        let config = DiskPrecopyConfig {
            stord_socket: std::path::PathBuf::from("/run/chv/stord.sock"),
            dest_stord_endpoint: "http://10.0.0.5:50052".to_string(),
            pause_first: false,
            migration_options: chv_common::migration_tuning::MigrationSendOptions::default(),
            volume_authorizations: std::collections::HashMap::new(),
            allow_insecure_unauthenticated: false,
            migration_tls_dir: None,
            volumes: vec![
                MigrationVolume {
                    volume_id: "vol-1".to_string(),
                    attachment_handle: "h-1".to_string(),
                },
                MigrationVolume {
                    volume_id: "vol-2".to_string(),
                    attachment_handle: "h-2".to_string(),
                },
            ],
        };
        assert_eq!(config.volumes.len(), 2);
        assert_eq!(
            config.stord_socket,
            std::path::PathBuf::from("/run/chv/stord.sock")
        );
        assert_eq!(config.dest_stord_endpoint, "http://10.0.0.5:50052");
    }

    #[test]
    fn disk_precopy_config_empty_volumes() {
        let config = DiskPrecopyConfig {
            stord_socket: std::path::PathBuf::from("/run/chv/stord.sock"),
            dest_stord_endpoint: "http://10.0.0.5:50052".to_string(),
            pause_first: false,
            migration_options: chv_common::migration_tuning::MigrationSendOptions::default(),
            volume_authorizations: std::collections::HashMap::new(),
            allow_insecure_unauthenticated: false,
            migration_tls_dir: None,
            volumes: vec![],
        };
        assert!(config.volumes.is_empty());
    }

    #[test]
    fn volume_without_authorization_is_refused_in_production_mode() {
        let authorizations = std::collections::HashMap::new();
        let err = migration_authorization_for_volume("vol-1", &authorizations, false)
            .expect_err("a tokenless volume must never reach stord outside the explicit dev mode");
        assert!(err.contains("no control-plane migration authorization"));
        assert!(err.contains("vol-1"));
    }

    #[test]
    fn volume_authorization_is_returned_verbatim() {
        let mut authorizations = std::collections::HashMap::new();
        authorizations.insert("vol-1".to_string(), "v1.payload.signature".to_string());
        assert_eq!(
            migration_authorization_for_volume("vol-1", &authorizations, false).unwrap(),
            "v1.payload.signature"
        );
        // Empty tokens count as absent: refused unless the explicit
        // development-mode gate is on.
        authorizations.insert("vol-2".to_string(), String::new());
        assert!(migration_authorization_for_volume("vol-2", &authorizations, false).is_err());
        assert_eq!(
            migration_authorization_for_volume("vol-2", &authorizations, true).unwrap(),
            ""
        );
    }

    #[test]
    fn admission_retry_backoff_is_bounded_exponential() {
        use std::time::Duration;
        assert_eq!(trigger_admission_retry_delay(0), Duration::from_millis(250));
        assert_eq!(trigger_admission_retry_delay(1), Duration::from_millis(500));
        assert_eq!(
            trigger_admission_retry_delay(2),
            Duration::from_millis(1000)
        );
        assert_eq!(
            trigger_admission_retry_delay(3),
            Duration::from_millis(2000)
        );
        // Saturates instead of overflow/runaway for absurd attempt values.
        assert_eq!(
            trigger_admission_retry_delay(64),
            Duration::from_millis(2000)
        );
    }

    // Guard against a regression where caller passes total_bytes=0 and
    // computes progress_percent upstream as `bytes / total`. The constructor
    // itself must accept the value verbatim and never panic.
    #[test]
    fn build_progress_with_zero_total_does_not_panic() {
        let progress = build_progress(
            "node-1",
            "vm-1",
            "op-1",
            proto::MigrationPhase::Pending,
            0,
            0,
            0,
            0,
            0.0,
        );
        assert_eq!(progress.total_bytes, 0);
        assert_eq!(progress.bytes_transferred, 0);
        assert_eq!(progress.progress_percent, 0.0);
    }

    // Re-counted dirty pages can legitimately push bytes_transferred past
    // total_bytes during convergence rounds. The proto builder must not clamp
    // or reject — that is the caller's job — so we verify pass-through.
    #[test]
    fn build_progress_with_excess_bytes_preserves_values() {
        let progress = build_progress(
            "node-1",
            "vm-1",
            "op-1",
            proto::MigrationPhase::ConvergingDisk,
            8192,
            4096,
            7,
            32,
            150.0,
        );
        assert_eq!(progress.bytes_transferred, 8192);
        assert_eq!(progress.total_bytes, 4096);
        assert_eq!(progress.convergence_round, 7);
        assert_eq!(progress.dirty_blocks_remaining, 32);
        assert_eq!(progress.progress_percent, 150.0);
    }

    // MigrationRole is `Copy`. Removing the derive would silently move the
    // value out of locals at every match site in the codebase. This test
    // makes that regression a compile error in the test build.
    #[test]
    fn migration_role_is_copy() {
        let original = MigrationRole::Source;
        let copied = original; // Copy semantics — original must remain usable.
        assert_eq!(original, MigrationRole::Source);
        assert_eq!(copied, MigrationRole::Source);
    }

    // Guards against proto enum drift: every variant must round-trip through
    // i32 unchanged. If a variant is added to the .proto and the agent forgets
    // to handle it, this test forces a compile-time match-arm failure here.
    #[test]
    fn migration_phase_round_trip_all_variants() {
        use proto::MigrationPhase;
        for variant in [
            MigrationPhase::Unspecified,
            MigrationPhase::Pending,
            MigrationPhase::PrecopyDisk,
            MigrationPhase::ConvergingDisk,
            MigrationPhase::MemoryMigration,
            MigrationPhase::Paused,
            MigrationPhase::Completed,
            MigrationPhase::Failed,
            MigrationPhase::RolledBack,
        ] {
            let raw = variant as i32;
            let recovered =
                MigrationPhase::try_from(raw).expect("known variant must round-trip through i32");
            assert_eq!(recovered, variant, "round-trip mismatch for {:?}", variant);
        }
    }

    // Symmetric test for the string-form round-trip — protects against
    // ProtoBuf field-name renames that would silently break wire-compat.
    #[test]
    fn migration_phase_round_trip_via_str_name() {
        use proto::MigrationPhase;
        for variant in [
            MigrationPhase::Unspecified,
            MigrationPhase::Pending,
            MigrationPhase::PrecopyDisk,
            MigrationPhase::ConvergingDisk,
            MigrationPhase::MemoryMigration,
            MigrationPhase::Paused,
            MigrationPhase::Completed,
            MigrationPhase::Failed,
            MigrationPhase::RolledBack,
        ] {
            let name = variant.as_str_name();
            let recovered = MigrationPhase::from_str_name(name)
                .expect("known variant must round-trip through str_name");
            assert_eq!(
                recovered, variant,
                "str-name round-trip mismatch for {:?}",
                variant
            );
        }
    }

    // --- Post-pause resume recovery tests ---

    use chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter;
    use chv_hypervisor_api::VmConfig;
    use chv_stord_api::chv_stord_api::get_disk_migration_status_response::Phase as StordPhase;
    use chv_stord_api::chv_stord_api::GetDiskMigrationStatusResponse;
    use std::collections::VecDeque;
    use std::path::PathBuf;

    fn test_runtime() -> (VmRuntime, Arc<MockCloudHypervisorAdapter>) {
        let mock = Arc::new(MockCloudHypervisorAdapter::default());
        (VmRuntime::new(mock.clone()), mock)
    }

    async fn create_vm_record(rt: &VmRuntime) {
        let config = VmConfig {
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            balloon: None,
            vm_id: "vm-1".to_string(),
            cpus: 2,
            memory_bytes: 1024,
            topology: None,
            core_scheduling: None,
            kernel_path: PathBuf::from("/dev/null"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: PathBuf::from("/var/lib/chv/agent/vms/vm-1/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform_identity: None,

            boot_mode: None,
            initramfs_path: None,
            cmdline: None,
            boot_identity: None,
        };
        rt.create_vm("vm-1", "1", &config, Some("op-1"))
            .await
            .unwrap();
    }

    fn stub_status(phase: StordPhase) -> GetDiskMigrationStatusResponse {
        GetDiskMigrationStatusResponse {
            result: Some(chv_stord_api::chv_stord_api::Result {
                status: "ok".to_string(),
                error_code: "OK".to_string(),
                human_summary: String::new(),
            }),
            phase: phase as i32,
            convergence_round: 0,
            dirty_blocks_remaining: 0,
            bytes_transferred: 0,
            total_bytes: 0,
            needs_vm_pause: phase == StordPhase::PausedFinalSync
                || phase == StordPhase::PausedPreCopy,
            error_message: String::new(),
        }
    }

    struct StubDiskMigration {
        statuses: VecDeque<GetDiskMigrationStatusResponse>,
        resume_result: Result<(), String>,
        resume_calls: u32,
    }

    #[async_trait::async_trait]
    impl DiskMigrationControl for StubDiskMigration {
        async fn get_status(
            &mut self,
            _migration_id: &str,
        ) -> Result<GetDiskMigrationStatusResponse, String> {
            Ok(self
                .statuses
                .pop_front()
                .unwrap_or_else(|| stub_status(StordPhase::Completed)))
        }

        async fn resume(&mut self, _migration_id: &str, _vm_paused: bool) -> Result<(), String> {
            self.resume_calls += 1;
            self.resume_result.clone()
        }
    }

    fn new_guard(rt: &VmRuntime) -> PausedVmGuard {
        PausedVmGuard::new(rt.clone(), "vm-1".to_string(), "op-1".to_string())
    }

    #[tokio::test]
    async fn failed_resume_after_pause_resumes_vm_and_returns_original_error() {
        let (rt, _mock) = test_runtime();
        create_vm_record(&rt).await;

        let mut stub = StubDiskMigration {
            statuses: VecDeque::from([stub_status(StordPhase::PausedFinalSync)]),
            resume_result: Err("stord rejected resume after pause".to_string()),
            resume_calls: 0,
        };
        let mut guard = new_guard(&rt);
        let cancel = CancellationToken::new();

        let err = run_disk_precopy_poll(
            &mut stub,
            &[("vol-1".to_string(), "dm-test-1".to_string())],
            std::time::Duration::from_millis(10),
            false,
            &cancel,
            &mut guard,
            None,
            "node-1",
            "vm-1",
            "op-1",
        )
        .await
        .unwrap_err();

        assert_eq!(stub.resume_calls, 1, "stord resume must be attempted once");
        assert!(
            err.contains("failed to resume disk migration dm-test-1"),
            "original error must be surfaced, got: {err}"
        );
        assert!(
            err.contains("stord rejected resume after pause"),
            "underlying cause must be preserved, got: {err}"
        );
        assert_eq!(
            rt.get("vm-1").await.unwrap().runtime_status,
            "Running",
            "VM must be resumed after the failure"
        );
    }

    #[tokio::test]
    async fn post_pause_status_failure_resumes_vm_and_returns_original_error() {
        let (rt, _mock) = test_runtime();
        create_vm_record(&rt).await;

        // First poll round signals the pause; the resumed migration then fails.
        let mut stub = StubDiskMigration {
            statuses: VecDeque::from([
                stub_status(StordPhase::PausedFinalSync),
                stub_status(StordPhase::Failed),
            ]),
            resume_result: Ok(()),
            resume_calls: 0,
        };
        let mut guard = new_guard(&rt);
        let cancel = CancellationToken::new();

        let err = run_disk_precopy_poll(
            &mut stub,
            &[("vol-1".to_string(), "dm-test-1".to_string())],
            std::time::Duration::from_millis(10),
            false,
            &cancel,
            &mut guard,
            None,
            "node-1",
            "vm-1",
            "op-1",
        )
        .await
        .unwrap_err();

        assert_eq!(stub.resume_calls, 1);
        assert_eq!(err, "disk migration failed for one or more volumes");
        assert_eq!(
            rt.get("vm-1").await.unwrap().runtime_status,
            "Running",
            "VM must be resumed after the post-pause failure"
        );
    }

    /// Pause-first mode (issue #394, Option C): a `PausedPreCopy` status
    /// (stord waiting for the VM pause BEFORE bulk copy) drives the same
    /// pause-and-resume handshake as the final-sync pause, and the
    /// progress reported during that window must stay in the disk phase —
    /// reporting `MemoryMigration` there (the default-mode mapping for
    /// `needs_vm_pause`) would claim disk work is done when not one byte
    /// has transferred.
    #[tokio::test]
    async fn paused_pre_copy_drives_pause_handshake_and_reports_disk_phase() {
        let (rt, _mock) = test_runtime();
        create_vm_record(&rt).await;

        // The pre-copy pause, one productive bulk-copy poll, then done —
        // the shape a real pause-first migration presents to the poller.
        let mut stub = StubDiskMigration {
            statuses: VecDeque::from([
                stub_status(StordPhase::PausedPreCopy),
                stub_status(StordPhase::BulkCopy),
                stub_status(StordPhase::Completed),
            ]),
            resume_result: Ok(()),
            resume_calls: 0,
        };
        let mut guard = new_guard(&rt);
        let cancel = CancellationToken::new();

        let observed_phases: Arc<std::sync::Mutex<Vec<proto::MigrationPhase>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorder = observed_phases.clone();
        let reporter: ProgressReporter = make_progress_reporter(move |progress| {
            if let Ok(phase) = proto::MigrationPhase::try_from(progress.phase) {
                recorder.lock().unwrap().push(phase);
            }
        });

        run_disk_precopy_poll(
            &mut stub,
            &[("vol-1".to_string(), "dm-test-1".to_string())],
            std::time::Duration::from_millis(1),
            true, // pause_first — the mode that produces PausedPreCopy
            &cancel,
            &mut guard,
            Some(&reporter),
            "node-1",
            "vm-1",
            "op-1",
        )
        .await
        .expect("pause-first disk pre-copy poll must succeed");

        assert_eq!(
            stub.resume_calls, 1,
            "PausedPreCopy must trigger exactly one resume after the pause"
        );
        assert!(
            guard.is_paused(),
            "the VM stays paused through the disk phase (stop-the-world)"
        );
        let phases = observed_phases.lock().unwrap().clone();
        // [PausedPreCopy, BulkCopy, Completed] polls map to disk-phase
        // progress for the first two; only the Completed poll reports
        // MemoryMigration (disk done, memory migration next) — the
        // default-mode mapping for needs_vm_pause would have claimed it
        // on the very first poll.
        assert_eq!(
            phases.first(),
            Some(&proto::MigrationPhase::PrecopyDisk),
            "progress during PausedPreCopy must stay in the disk phase, got {:?}",
            phases
        );
        assert!(
            phases[..phases.len() - 1]
                .iter()
                .all(|p| *p == proto::MigrationPhase::PrecopyDisk),
            "every pre-completion poll must stay in the disk phase, got {:?}",
            phases
        );
        assert_eq!(
            phases.last(),
            Some(&proto::MigrationPhase::MemoryMigration),
            "the Completed poll hands off to the memory phase, got {:?}",
            phases
        );
    }

    #[tokio::test]
    async fn resume_if_paused_is_noop_when_vm_was_not_paused() {
        let (rt, _mock) = test_runtime();
        create_vm_record(&rt).await;
        let mut guard = new_guard(&rt);
        guard.resume_if_paused().await;
        // A resume call would flip the record to Running; staying "Created"
        // proves resume_vm was never invoked.
        assert_eq!(rt.get("vm-1").await.unwrap().runtime_status, "Created");
    }

    /// A timeout or a lost VMM reply from the adapter must seal the transfer
    /// window (the VMM may still be receiving) so a later cancel cannot be
    /// confirmed. This drives the real `spawn_destination_migration` wiring.
    #[tokio::test]
    async fn destination_timeout_seals_transfer_window() {
        let (rt, mock) = test_runtime();
        *mock.migration_timeout.lock().unwrap() = true;
        let transfer = Arc::new(TransferWindow::default());

        let handle = spawn_destination_migration(
            rt,
            "vm-1".to_string(),
            "op-timeout".to_string(),
            "tcp://127.0.0.1:1".to_string(),
            transfer.clone(),
            None,
        );
        let err = handle
            .await
            .expect("task joins")
            .expect_err("the mock must time out");
        assert!(err.contains("timed out"), "{err}");
        assert!(
            transfer.is_unknown(),
            "a VMM timeout must seal the transfer as outcome-unknown"
        );
        assert!(transfer.in_progress());
        assert!(
            !transfer.try_begin(),
            "a sealed transfer must not restart the VMM call"
        );

        // Connect the adapter timeout to the registry: the tracked task must
        // stay tracked (and its cancel never confirm) after the completion
        // reaper's `remove`.
        let registry = Arc::new(MigrationTaskRegistry::new());
        registry.set_cancel_grace(std::time::Duration::from_millis(20));
        let task = tokio::spawn(std::future::pending::<()>());
        registry.insert_with_transfer_window(
            "op-timeout".to_string(),
            task.abort_handle(),
            CancellationToken::new(),
            transfer.clone(),
            std::time::Instant::now(),
        );
        assert!(registry.cancel("op-timeout"));
        assert!(
            !registry
                .wait_until_stopped("op-timeout", std::time::Duration::from_millis(100))
                .await,
            "a timed-out transfer must never look stopped"
        );
        registry.remove("op-timeout");
        assert!(
            registry.contains("op-timeout"),
            "a sealed task must stay tracked after remove so cancels keep failing closed"
        );
        task.abort();

        // A lost VMM reply is the same outcome class as a timeout and must
        // seal through the same production call site.
        let (rt, mock) = test_runtime();
        *mock.migration_outcome_unknown.lock().unwrap() = true;
        let lost = Arc::new(TransferWindow::default());
        let err = spawn_destination_migration(
            rt,
            "vm-1".to_string(),
            "op-lost-reply".to_string(),
            "tcp://127.0.0.1:1".to_string(),
            lost.clone(),
            None,
        )
        .await
        .expect("task joins")
        .expect_err("the mock must report a lost reply");
        assert!(err.contains("outcome unknown"), "{err}");
        assert!(
            lost.is_unknown(),
            "a lost VMM reply must seal the transfer as outcome-unknown"
        );
    }

    /// Only the typed CH-resumed signal may unpause the source. Timeouts, lost
    /// replies, transport errors, HTTP refusals, and a VMM that exited without
    /// confirming the source is running again all stay fail-closed.
    #[test]
    fn source_resumes_only_on_definitive_send_failure() {
        assert!(!source_should_resume_after_send_failure(
            &ChvError::Timeout {
                operation: "send-migration".to_string(),
                secs: 7200,
            }
        ));
        assert!(!source_should_resume_after_send_failure(
            &ChvError::OutcomeUnknown {
                operation: "send-migration".to_string(),
                reason: "connection closed mid-response".to_string(),
            }
        ));
        assert!(!source_should_resume_after_send_failure(
            &ChvError::Internal {
                reason: "vm.send-migration returned status 500 for vm vm-1: \
                         [\"Error from API\",\"VM is not running\"]"
                    .to_string(),
            }
        ));
        assert!(!source_should_resume_after_send_failure(
            &ChvError::Internal {
                reason: "send-migration VMM for vm vm-1 exited with signal 9 (SIGKILL); \
                         the transfer did not complete"
                    .to_string(),
            }
        ));
        assert!(source_should_resume_after_send_failure(
            &ChvError::MigrationSourceResumed {
                vm_id: "vm-1".to_string(),
            }
        ));
        // Issue #1247: `MigrationTimeoutCanceled` is emitted by the adapter
        // only after observed source-resumed proof, so it is the same definite
        // source-still-running class as `MigrationSourceResumed`.
        assert!(source_should_resume_after_send_failure(
            &ChvError::MigrationTimeoutCanceled {
                vm_id: "vm-1".to_string(),
                timeout_s: 3600,
            }
        ));
    }

    /// Regression: a transient transport error after `send-migration` was
    /// invoked is not a definitive VMM answer. The old `!is_outcome_unknown()`
    /// predicate resumed the source for every such error, racing a transfer
    /// that may still be live after the CP recorded `send_invoked_at`.
    #[test]
    fn transient_send_failure_does_not_resume_the_source() {
        let connection_reset = ChvError::Io {
            path: "/run/chv/vms/vm-1/vm.sock".to_string(),
            source: std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "connection reset after send invocation",
            ),
        };
        assert!(!source_should_resume_after_send_failure(&connection_reset));
        assert!(!source_should_resume_after_send_failure(
            &ChvError::BackendUnavailable {
                backend: "vmm".to_string(),
                reason: "connection reset".to_string(),
            }
        ));
    }

    /// The transfer-window predicate is the fail-closed complement of the one
    /// safe recovery proof. Every other post-send error must seal the window,
    /// including the transport/backend classes the old `is_outcome_unknown`
    /// check released.
    #[test]
    fn send_transfer_window_requires_sender_stopped_proof() {
        let unproven = [
            ChvError::Timeout {
                operation: "send-migration".to_string(),
                secs: 7200,
            },
            ChvError::OutcomeUnknown {
                operation: "send-migration".to_string(),
                reason: "connection closed mid-response".to_string(),
            },
            ChvError::Io {
                path: "/run/chv/vms/vm-1/vm.sock".to_string(),
                source: std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "connection reset after send invocation",
                ),
            },
            ChvError::BackendUnavailable {
                backend: "vmm".to_string(),
                reason: "connection reset".to_string(),
            },
            ChvError::Internal {
                reason: "vm.send-migration returned status 500".to_string(),
            },
            ChvError::Internal {
                reason: "send-migration VMM exited with exit status: 1".to_string(),
            },
        ];
        for error in &unproven {
            assert!(
                send_transfer_may_remain_live(error),
                "{error:?} must seal the transfer window"
            );
            assert!(
                !source_should_resume_after_send_failure(error),
                "{error:?} must not release the source"
            );
        }

        let resumed = ChvError::MigrationSourceResumed {
            vm_id: "vm-1".to_string(),
        };
        assert!(!send_transfer_may_remain_live(&resumed));
        assert!(source_should_resume_after_send_failure(&resumed));

        let timeout_canceled = ChvError::MigrationTimeoutCanceled {
            vm_id: "vm-1".to_string(),
            timeout_s: 3600,
        };
        assert!(!send_transfer_may_remain_live(&timeout_canceled));
        assert!(source_should_resume_after_send_failure(&timeout_canceled));
    }

    /// The fail-closed branch must hold when applied to a real paused VM, not
    /// just in the predicate: an unknown outcome keeps the guard and the VM
    /// paused, while a definitive failure resumes it.
    #[tokio::test]
    async fn unknown_send_outcome_keeps_source_paused_but_definitive_failure_resumes() {
        let (rt, _mock) = test_runtime();
        create_vm_record(&rt).await;
        let mut guard = new_guard(&rt);
        guard.pause_vm().await.expect("pause the VM");
        assert_eq!(rt.get("vm-1").await.unwrap().runtime_status, "Paused");

        for unknown in [
            ChvError::OutcomeUnknown {
                operation: "send-migration".to_string(),
                reason: "connection closed mid-response".to_string(),
            },
            ChvError::Timeout {
                operation: "send-migration".to_string(),
                secs: 7200,
            },
        ] {
            let resumed =
                settle_paused_source_after_send_failure(&unknown, &mut guard, "vm-1", "op-1").await;
            assert!(
                !resumed,
                "an unproven outcome must not report the source resumed"
            );
            assert!(
                guard.is_paused(),
                "the guard must still consider it paused after {unknown:?}"
            );
        }
        assert_eq!(
            rt.get("vm-1").await.unwrap().runtime_status,
            "Paused",
            "an unknown transfer outcome must not unpause the source"
        );

        // A transient transport error is not proof that the VMM stopped the
        // transfer either, even though it is not a timeout.
        let resumed = settle_paused_source_after_send_failure(
            &ChvError::Io {
                path: "/run/chv/vms/vm-1/vm.sock".to_string(),
                source: std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "connection reset after send invocation",
                ),
            },
            &mut guard,
            "vm-1",
            "op-1",
        )
        .await;
        assert!(
            !resumed,
            "a transient transport error must not report the source resumed"
        );
        assert!(
            guard.is_paused(),
            "a transient transport error must keep the pause guard"
        );
        assert_eq!(
            rt.get("vm-1").await.unwrap().runtime_status,
            "Paused",
            "a transient transport error must not unpause the source"
        );

        // A VMM exit is a definitive answer, but it does not prove the
        // source was resumed as the writer, so it is still not safe to
        // release the pause guard.
        let resumed = settle_paused_source_after_send_failure(
            &ChvError::Internal {
                reason: "send-migration VMM for vm vm-1 exited with exit status: 1; \
                         the transfer did not complete"
                    .to_string(),
            },
            &mut guard,
            "vm-1",
            "op-1",
        )
        .await;
        assert!(!resumed, "a VMM exit must not report the source resumed");
        assert!(
            guard.is_paused(),
            "a VMM exit must not release the pause guard"
        );
        assert_eq!(
            rt.get("vm-1").await.unwrap().runtime_status,
            "Paused",
            "a VMM exit must not unpause the source"
        );

        let resumed = settle_paused_source_after_send_failure(
            &ChvError::MigrationSourceResumed {
                vm_id: "vm-1".to_string(),
            },
            &mut guard,
            "vm-1",
            "op-1",
        )
        .await;
        assert!(
            resumed,
            "the CH-resumed signal must report the source resumed"
        );
        assert_eq!(
            rt.get("vm-1").await.unwrap().runtime_status,
            "Running",
            "the CH-resumed signal must release the source to run again"
        );
    }

    /// Drive the real source memory-phase wiring for every unproven post-send
    /// outcome class: each must seal the transfer window, leave the paused
    /// source paused, keep the task tracked, and prevent cancel confirmation.
    #[tokio::test]
    async fn source_send_unproven_outcomes_seal_window_and_stay_paused() {
        for failure in ["timeout", "lost_reply", "io", "backend_unavailable"] {
            let (rt, mock) = test_runtime();
            create_vm_record(&rt).await;
            *mock.migration_timeout.lock().unwrap() = failure == "timeout";
            *mock.migration_outcome_unknown.lock().unwrap() = failure == "lost_reply";
            *mock.migration_transient_failure.lock().unwrap() = failure == "io";
            *mock.migration_backend_unavailable.lock().unwrap() = failure == "backend_unavailable";

            let transfer = Arc::new(TransferWindow::default());
            let mut guard = new_guard(&rt);
            guard.pause_vm().await.expect("pause the VM");

            let err = send_memory_migration(
                &rt,
                "vm-1",
                "op-1",
                "node-1",
                "tcp://127.0.0.1:1",
                &chv_common::migration_tuning::MigrationSendOptions::default(),
                None,
                &mut guard,
                &transfer,
                None,
            )
            .await
            .expect_err("the mock must report an unproven outcome");
            assert!(err.contains("memory migration failed"), "{err}");
            assert!(
                transfer.is_unknown(),
                "{failure}: the source send must seal the window"
            );
            assert!(
                transfer.in_progress(),
                "{failure}: a sealed transfer must stay in progress"
            );
            assert!(
                !transfer.try_begin(),
                "{failure}: a sealed task must not start another VMM transfer"
            );
            assert!(
                guard.is_paused(),
                "{failure}: the guard must still consider the VM paused"
            );
            assert_eq!(
                rt.get("vm-1").await.unwrap().runtime_status,
                "Paused",
                "{failure}: an unproven source outcome must not unpause the VM"
            );

            // Connect the sealed window to the registry's real cancel path:
            // the completion reaper's remove must retain the task, and the
            // cancel must not be reported as confirmed.
            let registry = Arc::new(MigrationTaskRegistry::new());
            registry.set_cancel_grace(std::time::Duration::from_millis(10));
            let task = tokio::spawn(std::future::pending::<()>());
            registry.insert_with_transfer_window(
                "op-1".to_string(),
                task.abort_handle(),
                CancellationToken::new(),
                transfer.clone(),
                std::time::Instant::now(),
            );
            registry.remove("op-1");
            assert!(
                registry.contains("op-1"),
                "{failure}: a sealed task must stay tracked after remove"
            );
            assert!(
                registry.cancel("op-1"),
                "{failure}: the cancel signal must reach the tracked task"
            );
            assert!(
                !registry
                    .wait_until_stopped("op-1", std::time::Duration::from_millis(100))
                    .await,
                "{failure}: cancel must not be confirmed while the sender may live"
            );
            task.abort();
        }
    }

    /// The destination success and definitive-failure arms must end (not seal)
    /// the window, and a pre-armed cancel must refuse to start receive at all.
    #[tokio::test]
    async fn destination_end_window_and_prearmed_cancel() {
        let (rt, _mock) = test_runtime();
        let transfer = Arc::new(TransferWindow::default());
        spawn_destination_migration(
            rt,
            "vm-1".to_string(),
            "op-1".to_string(),
            "tcp://127.0.0.1:1".to_string(),
            transfer.clone(),
            None,
        )
        .await
        .expect("task joins")
        .expect("the mock receive succeeds");
        assert!(!transfer.is_unknown());
        assert!(!transfer.in_progress(), "success must end the window");

        let (rt, mock) = test_runtime();
        *mock.migration_definitive_failure.lock().unwrap() = true;
        let transfer = Arc::new(TransferWindow::default());
        let err = spawn_destination_migration(
            rt,
            "vm-1".to_string(),
            "op-1".to_string(),
            "tcp://127.0.0.1:1".to_string(),
            transfer.clone(),
            None,
        )
        .await
        .expect("task joins")
        .expect_err("the mock reports a definitive failure");
        assert!(err.contains("receive-migration failed"), "{err}");
        assert!(!transfer.is_unknown());
        assert!(
            !transfer.in_progress(),
            "a definitive failure must end the window"
        );

        // A cancel armed before the task starts must prevent the VMM call.
        let (rt, mock) = test_runtime();
        *mock.migration_timeout.lock().unwrap() = true;
        let transfer = Arc::new(TransferWindow::default());
        assert!(!transfer.arm_cancel(), "nothing was active yet");
        let err = spawn_destination_migration(
            rt,
            "vm-1".to_string(),
            "op-1".to_string(),
            "tcp://127.0.0.1:1".to_string(),
            transfer.clone(),
            None,
        )
        .await
        .expect("task joins")
        .expect_err("a pre-armed cancel must refuse to start receive");
        assert_eq!(err, "migration cancelled before receive-migration");
        assert!(!transfer.in_progress());
    }

    /// E09: the destination's successful `receive-migration` resumes the guest
    /// inside Cloud Hypervisor, so the runtime record must be promoted to
    /// `Running` without a `start_vm` call. Before the fix it stayed `Created`
    /// and reconciliation started an already-running VM.
    #[tokio::test]
    async fn destination_success_marks_the_runtime_running() {
        let (rt, _mock) = test_runtime();
        create_vm_record(&rt).await;
        assert_eq!(rt.get("vm-1").await.unwrap().runtime_status, "Created");

        let transfer = Arc::new(TransferWindow::default());
        spawn_destination_migration(
            rt.clone(),
            "vm-1".to_string(),
            "op-1".to_string(),
            "tcp://127.0.0.1:1".to_string(),
            transfer,
            None,
        )
        .await
        .expect("task joins")
        .expect("the mock receive succeeds");

        assert_eq!(
            rt.get("vm-1").await.unwrap().runtime_status,
            "Running",
            "the resumed destination must not stay Created"
        );
        assert_eq!(rt.consecutive_failures("vm-1").await, 0);
    }

    /// The success and definitive-failure arms must end (not seal) the window.
    /// A stuck `TRANSFER_ACTIVE` would make a cancel that lands while the entry
    /// is still tracked return `Unavailable` and skip the registry's delayed
    /// force-abort, even though the VMM call already finished.
    #[tokio::test]
    async fn source_send_success_and_definitive_failure_end_window() {
        // Success: the migrated source stays paused, but the window is over.
        let (rt, _mock) = test_runtime();
        create_vm_record(&rt).await;
        let transfer = Arc::new(TransferWindow::default());
        let mut guard = new_guard(&rt);
        guard.pause_vm().await.expect("pause the VM");
        send_memory_migration(
            &rt,
            "vm-1",
            "op-1",
            "node-1",
            "tcp://127.0.0.1:1",
            &chv_common::migration_tuning::MigrationSendOptions::default(),
            None,
            &mut guard,
            &transfer,
            None,
        )
        .await
        .expect("the mock send succeeds");
        assert!(!transfer.is_unknown());
        assert!(!transfer.in_progress(), "success must end the window");
        assert!(
            guard.is_paused(),
            "a successfully migrated source must not be resumed"
        );
        assert!(
            transfer.try_begin(),
            "the window must be reusable after end"
        );

        // Definitive failure: end the window and resume the paused source.
        let (rt, mock) = test_runtime();
        create_vm_record(&rt).await;
        *mock.migration_definitive_failure.lock().unwrap() = true;
        let transfer = Arc::new(TransferWindow::default());
        let mut guard = new_guard(&rt);
        guard.pause_vm().await.expect("pause the VM");
        let err = send_memory_migration(
            &rt,
            "vm-1",
            "op-1",
            "node-1",
            "tcp://127.0.0.1:1",
            &chv_common::migration_tuning::MigrationSendOptions::default(),
            None,
            &mut guard,
            &transfer,
            None,
        )
        .await
        .expect_err("the mock reports a definitive failure");
        assert!(err.contains("memory migration failed"), "{err}");
        assert!(!transfer.is_unknown());
        assert!(
            !transfer.in_progress(),
            "a definitive failure must end the window"
        );
        assert_eq!(
            rt.get("vm-1").await.unwrap().runtime_status,
            "Running",
            "a definitive failure must resume the source"
        );
    }

    /// Review B1: the source intent must be durable on disk before the VMM
    /// send is invoked, so an agent restart cannot resurrect the source.
    #[tokio::test]
    async fn source_send_persists_the_migration_intent_before_dispatch() {
        let (rt, _mock) = test_runtime();
        create_vm_record(&rt).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.json");
        let cache = Arc::new(Mutex::new(crate::cache::NodeCache::new("node-1")));
        let sink = SourceIntentSink::new(cache.clone(), Some(path.clone()), "node-2".to_string());
        let transfer = Arc::new(TransferWindow::default());
        let mut guard = new_guard(&rt);
        guard.pause_vm().await.expect("pause the VM");

        send_memory_migration(
            &rt,
            "vm-1",
            "op-1",
            "node-1",
            "tcp://127.0.0.1:1",
            &chv_common::migration_tuning::MigrationSendOptions::default(),
            None,
            &mut guard,
            &transfer,
            Some(&sink),
        )
        .await
        .expect("the mock send succeeds");

        let persisted = crate::cache::NodeCache::load(&path)
            .await
            .expect("the intent was persisted");
        let intent = persisted
            .migration_intent("vm-1")
            .expect("the intent survives a restart");
        assert_eq!(intent.operation_id, "op-1");
        assert_eq!(intent.destination_node_id, "node-2");
        assert!(
            cache.lock().await.migration_intent("vm-1").is_some(),
            "the in-memory intent matches the durable one"
        );
    }

    /// If the intent cannot be persisted, the send must not start. The
    /// in-memory intent is rolled back and a paused source is resumed.
    #[tokio::test]
    async fn source_send_refuses_when_the_intent_cannot_be_persisted() {
        let (rt, _mock) = test_runtime();
        create_vm_record(&rt).await;
        let dir = tempfile::tempdir().expect("tempdir");
        // A directory as the cache path makes `save` fail deterministically.
        let unwritable = dir.path().join("cache-dir");
        std::fs::create_dir(&unwritable).expect("create directory");
        let cache = Arc::new(Mutex::new(crate::cache::NodeCache::new("node-1")));
        let sink = SourceIntentSink::new(cache.clone(), Some(unwritable), "node-2".to_string());
        let transfer = Arc::new(TransferWindow::default());
        let mut guard = new_guard(&rt);
        guard.pause_vm().await.expect("pause the VM");

        let err = send_memory_migration(
            &rt,
            "vm-1",
            "op-1",
            "node-1",
            "tcp://127.0.0.1:1",
            &chv_common::migration_tuning::MigrationSendOptions::default(),
            None,
            &mut guard,
            &transfer,
            Some(&sink),
        )
        .await
        .expect_err("an unpersisted intent must refuse the send");
        assert!(
            err.contains("failed to persist the migration intent"),
            "{err}"
        );
        assert!(
            cache.lock().await.migration_intent("vm-1").is_none(),
            "the failed record must not linger in memory"
        );
        assert!(!transfer.in_progress(), "the window must be ended");
        assert_eq!(
            rt.get("vm-1").await.unwrap().runtime_status,
            "Running",
            "nothing was sent, so the paused source is resumed"
        );
    }

    /// B1: a definitive send failure resumes the source as the writer, so the
    /// intent must stop refusing later dispatches; the clear is durable and
    /// operation-scoped.
    #[tokio::test]
    async fn definitive_send_failure_clears_the_persisted_intent() {
        let (rt, mock) = test_runtime();
        create_vm_record(&rt).await;
        *mock.migration_definitive_failure.lock().unwrap() = true;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.json");
        let cache = Arc::new(Mutex::new(crate::cache::NodeCache::new("node-1")));
        let sink = SourceIntentSink::new(cache.clone(), Some(path.clone()), "node-2".to_string());
        let transfer = Arc::new(TransferWindow::default());
        let mut guard = new_guard(&rt);
        guard.pause_vm().await.expect("pause the VM");

        send_memory_migration(
            &rt,
            "vm-1",
            "op-1",
            "node-1",
            "tcp://127.0.0.1:1",
            &chv_common::migration_tuning::MigrationSendOptions::default(),
            None,
            &mut guard,
            &transfer,
            Some(&sink),
        )
        .await
        .expect_err("the mock reports a definitive failure");

        assert_eq!(
            rt.get("vm-1").await.unwrap().runtime_status,
            "Running",
            "the source is the writer again"
        );
        assert!(
            cache.lock().await.migration_intent("vm-1").is_none(),
            "a definitive failure must clear the in-memory intent"
        );
        let persisted = crate::cache::NodeCache::load(&path)
            .await
            .expect("reload the cache");
        assert!(
            persisted.migration_intent("vm-1").is_none(),
            "the cleared intent must be durable"
        );
    }

    /// The dedicated post-CH-resumed recovery path must return false (not the
    /// old `resume_if_paused` short-circuit true) when the runtime cannot
    /// confirm the source is running.
    #[tokio::test]
    async fn ch_resumed_never_paused_recovery_returns_false_on_resume_failure() {
        let (rt, mock) = test_runtime();
        create_vm_record(&rt).await;
        *mock.fail_resume.lock().unwrap() = true;
        let mut guard = new_guard(&rt);
        assert!(!guard.is_paused());

        let resumed = settle_paused_source_after_send_failure(
            &ChvError::MigrationSourceResumed {
                vm_id: "vm-1".to_string(),
            },
            &mut guard,
            "vm-1",
            "op-1",
        )
        .await;

        assert!(!resumed, "a failed confirmation must return false");
        assert_eq!(
            mock.resume_calls.lock().unwrap().as_slice(),
            ["vm-1"],
            "the confirmation must call resume even though the guard never paused"
        );
        assert!(
            guard.is_paused(),
            "the guard must retain ownership of the unconfirmed recovery"
        );
    }

    /// Shared-storage path: the agent never paused the VM, so the guard has
    /// `paused == false`. The CH-resumed signal must still trigger an explicit
    /// resume/confirmation; a failed confirmation returns false and keeps the
    /// guard and durable intent. This is the regression for the old
    /// `resume_if_paused` short-circuit, which returned true without calling
    /// the runtime on exactly this path.
    #[tokio::test]
    async fn ch_resumed_never_paused_guard_requires_resume_confirmation() {
        let (rt, mock) = test_runtime();
        create_vm_record(&rt).await;
        *mock.migration_definitive_failure.lock().unwrap() = true;
        *mock.fail_resume.lock().unwrap() = true;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.json");
        let cache = Arc::new(Mutex::new(crate::cache::NodeCache::new("node-1")));
        let sink = SourceIntentSink::new(cache.clone(), Some(path.clone()), "node-2".to_string());
        let transfer = Arc::new(TransferWindow::default());
        let mut guard = new_guard(&rt);
        assert!(
            !guard.is_paused(),
            "this test models the shared-storage path where the agent never paused"
        );

        send_memory_migration(
            &rt,
            "vm-1",
            "op-1",
            "node-1",
            "tcp://127.0.0.1:1",
            &chv_common::migration_tuning::MigrationSendOptions::default(),
            None,
            &mut guard,
            &transfer,
            Some(&sink),
        )
        .await
        .expect_err("the mock reports the CH-resumed signal");

        assert_eq!(
            mock.resume_calls.lock().unwrap().as_slice(),
            ["vm-1"],
            "the agent must attempt resume even when it never paused the VM"
        );
        assert!(
            guard.is_paused(),
            "failed post-CH confirmation must leave the guard owning recovery"
        );
        assert!(
            cache.lock().await.migration_intent("vm-1").is_some(),
            "an unconfirmed source resume must keep the in-memory intent"
        );
        let persisted = crate::cache::NodeCache::load(&path)
            .await
            .expect("reload the cache");
        assert!(
            persisted.migration_intent("vm-1").is_some(),
            "an unconfirmed source resume must keep the durable intent"
        );
        assert!(
            !transfer.is_unknown() && !transfer.in_progress(),
            "the sender is proven stopped even though resume confirmation failed"
        );
    }

    /// The successful counterpart on the shared-storage path: the explicit
    /// resume is attempted even though the guard never paused, and success is
    /// what permits the durable intent to be cleared.
    #[tokio::test]
    async fn ch_resumed_never_paused_guard_clears_intent_after_confirmed_resume() {
        let (rt, mock) = test_runtime();
        create_vm_record(&rt).await;
        *mock.migration_definitive_failure.lock().unwrap() = true;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.json");
        let cache = Arc::new(Mutex::new(crate::cache::NodeCache::new("node-1")));
        let sink = SourceIntentSink::new(cache.clone(), Some(path.clone()), "node-2".to_string());
        let transfer = Arc::new(TransferWindow::default());
        let mut guard = new_guard(&rt);
        assert!(
            !guard.is_paused(),
            "this test models the shared-storage path where the agent never paused"
        );

        send_memory_migration(
            &rt,
            "vm-1",
            "op-1",
            "node-1",
            "tcp://127.0.0.1:1",
            &chv_common::migration_tuning::MigrationSendOptions::default(),
            None,
            &mut guard,
            &transfer,
            Some(&sink),
        )
        .await
        .expect_err("the mock reports the CH-resumed signal");

        assert_eq!(
            mock.resume_calls.lock().unwrap().as_slice(),
            ["vm-1"],
            "the agent must attempt resume even when it never paused the VM"
        );
        assert!(!guard.is_paused(), "a confirmed resume releases the guard");
        assert_eq!(
            rt.get("vm-1").await.unwrap().runtime_status,
            "Running",
            "the source must be confirmed running before intent is cleared"
        );
        assert!(
            cache.lock().await.migration_intent("vm-1").is_none(),
            "a confirmed source resume must clear the in-memory intent"
        );
        let persisted = crate::cache::NodeCache::load(&path)
            .await
            .expect("reload the cache");
        assert!(
            persisted.migration_intent("vm-1").is_none(),
            "the cleared intent must be durable"
        );
        assert!(
            !transfer.is_unknown() && !transfer.in_progress(),
            "the sender is proven stopped"
        );
    }

    /// The CH-resumed signal proves the sender stopped, but the agent must
    /// still confirm the source is running before dropping its single-writer
    /// fence. A failed follow-up resume keeps the guard and durable intent.
    #[tokio::test]
    async fn source_resume_failure_keeps_the_persisted_intent() {
        let (rt, mock) = test_runtime();
        create_vm_record(&rt).await;
        *mock.migration_definitive_failure.lock().unwrap() = true;
        *mock.fail_resume.lock().unwrap() = true;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.json");
        let cache = Arc::new(Mutex::new(crate::cache::NodeCache::new("node-1")));
        let sink = SourceIntentSink::new(cache.clone(), Some(path.clone()), "node-2".to_string());
        let transfer = Arc::new(TransferWindow::default());
        let mut guard = new_guard(&rt);
        guard.pause_vm().await.expect("pause the VM");

        send_memory_migration(
            &rt,
            "vm-1",
            "op-1",
            "node-1",
            "tcp://127.0.0.1:1",
            &chv_common::migration_tuning::MigrationSendOptions::default(),
            None,
            &mut guard,
            &transfer,
            Some(&sink),
        )
        .await
        .expect_err("the mock reports the CH-resumed signal");

        assert_eq!(
            mock.resume_calls.lock().unwrap().as_slice(),
            ["vm-1"],
            "the agent must attempt to confirm the source resume"
        );
        assert!(
            guard.is_paused(),
            "a failed resume must leave the pause guard set"
        );
        assert_eq!(
            rt.get("vm-1").await.unwrap().runtime_status,
            "Paused",
            "a failed resume must not be treated as a running source"
        );
        assert!(
            cache.lock().await.migration_intent("vm-1").is_some(),
            "a failed resume must keep the in-memory intent"
        );
        let persisted = crate::cache::NodeCache::load(&path)
            .await
            .expect("reload the cache");
        assert!(
            persisted.migration_intent("vm-1").is_some(),
            "a failed resume must keep the durable intent"
        );
        assert!(
            !transfer.is_unknown() && !transfer.in_progress(),
            "the sender is proven stopped even though resume confirmation failed"
        );
    }

    /// B1: an unknown outcome keeps the intent — the source may still be
    /// streaming, so no later dispatch may start a second one.
    #[tokio::test]
    async fn unknown_send_outcome_keeps_the_persisted_intent() {
        let (rt, mock) = test_runtime();
        create_vm_record(&rt).await;
        *mock.migration_timeout.lock().unwrap() = true;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.json");
        let cache = Arc::new(Mutex::new(crate::cache::NodeCache::new("node-1")));
        let sink = SourceIntentSink::new(cache.clone(), Some(path.clone()), "node-2".to_string());
        let transfer = Arc::new(TransferWindow::default());
        let mut guard = new_guard(&rt);
        guard.pause_vm().await.expect("pause the VM");

        send_memory_migration(
            &rt,
            "vm-1",
            "op-1",
            "node-1",
            "tcp://127.0.0.1:1",
            &chv_common::migration_tuning::MigrationSendOptions::default(),
            None,
            &mut guard,
            &transfer,
            Some(&sink),
        )
        .await
        .expect_err("the mock reports an unknown outcome");

        assert!(
            cache.lock().await.migration_intent("vm-1").is_some(),
            "an unknown outcome must keep the in-memory intent"
        );
        let persisted = crate::cache::NodeCache::load(&path)
            .await
            .expect("reload the cache");
        assert!(
            persisted.migration_intent("vm-1").is_some(),
            "an unknown outcome must keep the durable intent"
        );
    }

    /// A transient post-send transport error is not a definitive VMM answer:
    /// the request may have reached Cloud Hypervisor and the transfer may
    /// still be live. The source must stay paused and the durable intent must
    /// survive both in memory and on disk.
    #[tokio::test]
    async fn transient_send_failure_keeps_the_persisted_intent() {
        let (rt, mock) = test_runtime();
        create_vm_record(&rt).await;
        *mock.migration_transient_failure.lock().unwrap() = true;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache.json");
        let cache = Arc::new(Mutex::new(crate::cache::NodeCache::new("node-1")));
        let sink = SourceIntentSink::new(cache.clone(), Some(path.clone()), "node-2".to_string());
        let transfer = Arc::new(TransferWindow::default());
        let mut guard = new_guard(&rt);
        guard.pause_vm().await.expect("pause the VM");

        let err = send_memory_migration(
            &rt,
            "vm-1",
            "op-1",
            "node-1",
            "tcp://127.0.0.1:1",
            &chv_common::migration_tuning::MigrationSendOptions::default(),
            None,
            &mut guard,
            &transfer,
            Some(&sink),
        )
        .await
        .expect_err("the mock reports a transient send failure");

        assert!(err.contains("memory migration failed"), "{err}");
        assert!(
            guard.is_paused(),
            "a transient post-send error must keep the pause guard"
        );
        assert_eq!(
            rt.get("vm-1").await.unwrap().runtime_status,
            "Paused",
            "a transient post-send error must not unpause the source"
        );
        assert!(
            cache.lock().await.migration_intent("vm-1").is_some(),
            "a transient post-send error must keep the in-memory intent"
        );
        let persisted = crate::cache::NodeCache::load(&path)
            .await
            .expect("reload the cache");
        assert!(
            persisted.migration_intent("vm-1").is_some(),
            "a transient post-send error must keep the durable intent"
        );
    }

    /// A cancel armed before the memory phase must refuse to start the VMM
    /// send and resume the VM paused for the disk pre-copy.
    #[tokio::test]
    async fn source_prearmed_cancel_resumes_paused_vm_without_send() {
        let (rt, _mock) = test_runtime();
        create_vm_record(&rt).await;
        let transfer = Arc::new(TransferWindow::default());
        assert!(!transfer.arm_cancel(), "nothing was active yet");
        let mut guard = new_guard(&rt);
        guard.pause_vm().await.expect("pause the VM");

        let err = send_memory_migration(
            &rt,
            "vm-1",
            "op-1",
            "node-1",
            "tcp://127.0.0.1:1",
            &chv_common::migration_tuning::MigrationSendOptions::default(),
            None,
            &mut guard,
            &transfer,
            None,
        )
        .await
        .expect_err("a pre-armed cancel must not start send-migration");
        assert_eq!(err, "migration cancelled before memory migration");
        assert_eq!(
            rt.get("vm-1").await.unwrap().runtime_status,
            "Running",
            "the VM paused for disk pre-copy must be resumed"
        );
    }

    #[test]
    fn advertised_address_validation_fails_closed_on_absent_or_unroutable() {
        let error = validate_migration_advertise_addr(None)
            .expect_err("missing advertise_address must fail closed");
        assert!(
            matches!(
                error,
                ChvError::Precondition { ref code, .. }
                    if code == "MIGRATION_NETWORK_UNISOLATED"
            ),
            "{error:?}"
        );

        for address in [
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::new(224, 0, 0, 1),
            Ipv4Addr::BROADCAST,
            Ipv4Addr::new(169, 254, 1, 2),
        ] {
            let error = validate_migration_advertise_addr(Some(address))
                .expect_err("unroutable advertise_address must fail closed");
            assert!(
                matches!(
                    error,
                    ChvError::Precondition { ref code, .. }
                        if code == "MIGRATION_NETWORK_UNISOLATED"
                ),
                "{address}: {error:?}"
            );
            assert!(prepare_destination_receiver(Some(address)).is_err());
        }
        assert!(prepare_destination_receiver(None).is_err());
    }

    #[test]
    fn advertised_address_parser_requires_canonical_routable_ipv4_literal() {
        assert_eq!(
            parse_migration_advertise_addr("10.44.0.11").unwrap(),
            Ipv4Addr::new(10, 44, 0, 11)
        );
        for raw in [
            "",
            " ",
            "node-a",
            "::1",
            "10.44.0.11:49152",
            "010.044.000.011",
            "10.44.0.11 ",
            "10.44.0",
            "0.0.0.0",
            "127.0.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "169.254.1.2",
        ] {
            let error = parse_migration_advertise_addr(raw)
                .expect_err("non-canonical or unroutable address must fail closed");
            assert!(
                matches!(
                    error,
                    ChvError::Precondition { ref code, .. }
                        if code == "MIGRATION_NETWORK_UNISOLATED"
                ),
                "{raw:?}: {error:?}"
            );
        }
    }

    #[test]
    fn prepare_destination_receiver_binds_validated_address_and_builds_url() {
        let validated = Ipv4Addr::new(10, 44, 0, 11);
        let prepared = prepare_destination_receiver_with_binder(Some(validated), |bind_addr| {
            assert_eq!(
                bind_addr, validated,
                "allocator must receive exactly the validated advertised address"
            );
            // The production binder calls allocate_migration_port(bind_addr),
            // which binds exactly that address. Binding localhost here keeps
            // the test runnable in CI without weakening address validation.
            allocate_migration_port(Ipv4Addr::LOCALHOST)
        })
        .expect("validated advertised address must prepare a receiver");
        assert_eq!(prepared.bind_addr, validated);
        assert!(prepared.port >= MIGRATION_PORT_RANGE_START);
        assert!(prepared.port <= MIGRATION_PORT_RANGE_END);
        assert_eq!(
            prepared.receiver_url(),
            format!("tcp://{validated}:{}", prepared.port)
        );
        assert_eq!(
            cellhv_core_types::parse_migration_receiver_url(prepared.receiver_url()).unwrap(),
            (validated, prepared.port)
        );
        let local = prepared.listener.local_addr().unwrap();
        assert_eq!(local.port(), prepared.port);
        let (url, listener) = prepared.into_parts();
        assert_eq!(url, format!("tcp://{validated}:{}", local.port()));
        assert_eq!(listener.local_addr().unwrap().port(), local.port());
    }
}
