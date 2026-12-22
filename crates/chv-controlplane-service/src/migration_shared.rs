//! E09 shared-storage live-migration state machine.
//!
//! Shared-storage migration moves **memory only** (ADR-033 / D-CL2): the
//! guest disks live on an `nfs` export both hosts mount, so there is no disk
//! pre-copy, no dirty tracking, and no pause-first handshake. The phases are
//! `Pending → PreflightPassed → Prepared → Transferring → Cutover →
//! Activating → Completed`, with `Failed`, `RolledBack`, and `NeedsAttention`
//! terminal.
//!
//! The ordering below is normative (`live-migration-cluster-spec` §5.1 and
//! `chv-live-migration-v1` §4 rules 3/5/6/7/8):
//!
//! 1. preflight (shared export, raw, migratable, O_DIRECT, shared memory,
//!    isolated migration network, destination schedulable, no in-flight
//!    migration);
//! 2. commit a CP `handoff_prepared(E+1)` ticket per volume (the source keeps
//!    write authority at `E`; the ticket is never write authority);
//! 3. create the destination standby definition (`lease_purpose =
//!    handoff_prepare`, never booted) and wait until the VMM exists;
//! 4. dispatch the destination `receive-migration` and use its advertised
//!    receiver URL;
//! 5. durably mark `send_invoked_at`, then dispatch the source `send-migration`;
//! 6. wait for the source agent's successful-send report (`Cutover`);
//! 7. activate every ticket at `E+1` only after the source is confirmed
//!    stopped, wait for the destination to promote the grant to `held`;
//! 8. commit placement atomically with the terminal `Completed`.
//!
//! After step 5 the source may own no VM state; every failure resolves to
//! `NeedsAttention` — never a rollback, never a source resume, never an
//! automatic retry.

use std::net::Ipv4Addr;
use std::time::Duration;

use chv_controlplane_store::{
    HypervisorSettingsRepository, MigrationEndpointRepository, MigrationRepository,
    MIGRATION_ENDPOINT_STALE_AFTER_MS,
};
use chv_controlplane_types::domain::{NodeId, ResourceId};
use chv_errors::ChvError;
use tracing::{error, info, warn};

use crate::migration::{
    complete_migration_atomically, get_vm_generation, get_vm_sizes, is_cancel_requested,
    notify_overlay_after_migration, transition_phase, validate_preconditions, MigrationPhase,
    MigrationState, PhaseTimeouts,
};
use crate::orchestrator::Orchestrator;

/// How long the destination standby definition may take to appear after the
/// desired-state fragment is stored (the legacy reconciler is asynchronous).
const DEST_CREATE_TIMEOUT: Duration = Duration::from_secs(120);
/// Pause between destination VMM existence probes.
const DEST_CREATE_POLL: Duration = Duration::from_secs(2);
/// Contract §5.2: the destination must activate `E+1` within 60 s of cutover.
const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(60);
/// Pause between lease-promotion probes.
const ACTIVATION_POLL: Duration = Duration::from_secs(2);
/// Pause between migration-row phase probes while the memory stream runs.
const SEND_REPORT_POLL: Duration = Duration::from_secs(2);

/// The raw `volume_desired_state`/`volumes` projection preflight validates.
/// `(volume_id, storage_class, image_type, migratable, read_only, snapshot_op)`
type PlannedVolumeRow = (
    String,
    Option<String>,
    String,
    Option<bool>,
    Option<bool>,
    Option<String>,
);

/// The raw NIC/network projection preflight validates against ADR-032:
/// `(network_id, class, nat_enabled, vni, migratable, dhcp_mode, mtu,
/// l2_segment_id, vlan_id, uplink_iface)`.
type MigrationNicRow = (
    String,
    Option<String>,
    bool,
    i64,
    i64,
    String,
    i64,
    Option<String>,
    Option<i64>,
    Option<String>,
);

/// A volume the shared path will hand off.
#[derive(Debug, Clone)]
struct PlannedVolume {
    volume_id: ResourceId,
}

/// Everything preflight proved and the transfer needs.
#[derive(Debug)]
struct SharedPlan {
    volumes: Vec<PlannedVolume>,
    /// The destination's advertised migration address (inside the CP's
    /// `[migration] network_cidr`).
    dest_address: Ipv4Addr,
    generation: String,
}

/// Ports the destination agent may bind for the shared-storage receiver
/// (contract §5.6 / E09 §5.7). The CP validates the destination's ack
/// against this range so a bad or compromised agent cannot redirect the
/// source's memory stream to an arbitrary service port.
const MIGRATION_RECEIVER_PORTS: std::ops::RangeInclusive<u16> = 49152..=49200;

/// The destination's `receiver_url` is attacker-controlled input from the
/// agent hop (review H2). Accept only the exact, preflight-validated
/// migration address and a receiver port, never a host name, userinfo,
/// path, query, fragment, or `0.0.0.0`.
fn validate_receiver_url(plan: &SharedPlan, receiver_url: &str) -> Result<(), ChvError> {
    let address = receiver_url.strip_prefix("tcp://").ok_or_else(|| {
        refusal(
            "MIGRATION_NETWORK_UNISOLATED",
            "receiver_url must use tcp://<ip>:<port>",
        )
    })?;
    // `rsplit_once` also rejects an empty host or port.
    let (host, port) = address.rsplit_once(':').ok_or_else(|| {
        refusal(
            "MIGRATION_NETWORK_UNISOLATED",
            format!("receiver_url {receiver_url:?} has no <ip>:<port> endpoint"),
        )
    })?;
    let host: Ipv4Addr = host.parse().map_err(|_| {
        refusal(
            "MIGRATION_NETWORK_UNISOLATED",
            format!("receiver_url {receiver_url:?} must name an IPv4 address"),
        )
    })?;
    if host.is_unspecified()
        || host.is_loopback()
        || host.is_multicast()
        || host.is_broadcast()
        || host.is_link_local()
    {
        return Err(refusal(
            "MIGRATION_NETWORK_UNISOLATED",
            format!("receiver_url {receiver_url:?} must name a routable migration address"),
        ));
    }
    let port_text = port;
    let port: u16 = port.parse().map_err(|_| {
        refusal(
            "MIGRATION_NETWORK_UNISOLATED",
            format!("receiver_url {receiver_url:?} has an invalid port"),
        )
    })?;
    if port.to_string() != port_text {
        return Err(refusal(
            "MIGRATION_NETWORK_UNISOLATED",
            format!("receiver_url {receiver_url:?} has a non-canonical port"),
        ));
    }
    if host != plan.dest_address {
        return Err(refusal(
            "MIGRATION_NETWORK_UNISOLATED",
            format!(
                "destination ack named {host}, but the preflight-approved migration address is {}",
                plan.dest_address
            ),
        ));
    }
    if !MIGRATION_RECEIVER_PORTS.contains(&port) {
        return Err(refusal(
            "MIGRATION_NETWORK_UNISOLATED",
            format!(
                "receiver_url {receiver_url:?} uses port {port}, outside the approved migration \
                 receiver range {}..={}",
                MIGRATION_RECEIVER_PORTS.start(),
                MIGRATION_RECEIVER_PORTS.end()
            ),
        ));
    }
    Ok(())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// A deterministic preflight/protocol refusal.
///
/// The contract (`chv-live-migration-v1` §5.2) maps every preflight refusal to
/// `FAILED_PRECONDITION` (HTTP 409), which is [`ChvError::Precondition`], not
/// `InvalidArgument` and not `Conflict` (gRPC `ALREADY_EXISTS`). The stable
/// `MIGRATION_*` code stays the leading token of the rendered message, which
/// the orchestrator lifts into the operation's `error_code`.
pub(crate) fn refusal(code: &str, reason: impl std::fmt::Display) -> ChvError {
    metrics::counter!(
        "chv_migration_preflight_refusal_total",
        "code" => code.to_string()
    )
    .increment(1);
    ChvError::Precondition {
        code: code.to_string(),
        reason: reason.to_string(),
    }
}

/// Execute the shared-storage live-migration state machine.
///
/// The caller has already journaled the `MigrateVm` row (`phase = Pending`,
/// `mode = shared_storage_memory`) and captured `expected_placement_generation`.
pub(crate) async fn execute_shared_storage_migration(
    orchestrator: &Orchestrator,
    state: &mut MigrationState,
) -> Result<(), ChvError> {
    info!(
        migration_id = %state.migration_id,
        vm_id = %state.vm_id,
        source = %state.source_node_id,
        dest = %state.dest_node_id,
        "starting shared-storage live migration"
    );
    metrics::counter!("chv_migration_started_total", "mode" => "shared_storage_memory")
        .increment(1);

    let pool = orchestrator.store_pool();
    let node_pool = orchestrator.node_clients();
    let transport = orchestrator.agent_transport_config();

    // Admission ordering (review M2 / ADR-033 §4 check 14): the journal insert
    // that owns this attempt already ran in the orchestrator and is itself the
    // atomic admission decision (`create_migration_record` +
    // `ux_migrations_one_active_per_vm`). Everything from here on is either a
    // read-only preflight or a side effect that only runs after preflight has
    // passed; no volume, ticket, agent, or VM is touched before `shared_preflight`
    // and `validate_preconditions` both succeed.
    if let Err(e) = validate_preconditions(pool, state).await {
        // The row is journaled and this task owns it; a preflight refusal is
        // deterministic, so leave a terminal RolledBack row rather than one
        // the reaper must later reclassify.
        let _ = transition_phase(pool, state, MigrationPhase::RolledBack).await;
        return Err(e);
    }
    let plan = match shared_preflight(orchestrator, state).await {
        Ok(plan) => plan,
        Err(e) => {
            let _ = transition_phase(pool, state, MigrationPhase::RolledBack).await;
            return Err(e);
        }
    };

    let (_, memory_size_gb) = get_vm_sizes(pool, &state.vm_id).await?;
    let timeouts = PhaseTimeouts::calculate(0, memory_size_gb, state.config.timeout_multiplier);
    // Memory-only: the disk and final-sync budgets do not apply. Leave a
    // bounded activation window on top of the transfer budget.
    let total_timeout = if state.config.total_timeout_seconds > 0 {
        Duration::from_secs(u64::from(state.config.total_timeout_seconds))
    } else {
        Duration::from_secs(
            timeouts
                .memory_migration_secs
                .saturating_add(ACTIVATION_TIMEOUT.as_secs())
                .saturating_add(60),
        )
    };

    let migration_result = tokio::time::timeout(total_timeout, async {
        run_shared_state_machine(orchestrator, state, &plan, node_pool, transport, &timeouts).await
    })
    .await;

    match migration_result {
        Ok(Ok(())) => {
            metrics::counter!("chv_migration_completed_total", "mode" => "shared_storage_memory")
                .increment(1);
            info!(
                migration_id = %state.migration_id,
                "shared-storage migration completed"
            );
            Ok(())
        }
        Ok(Err(e)) => {
            metrics::counter!("chv_migration_failed_total", "mode" => "shared_storage_memory")
                .increment(1);
            Err(e)
        }
        Err(_) => {
            metrics::counter!("chv_migration_failed_total", "mode" => "shared_storage_memory")
                .increment(1);
            // The durable `send_invoked_at` marker decides the terminal
            // phase. Before it, the source is still authoritative; after it,
            // the outcome is ambiguous and must be inspected.
            resolve_failed_after_timeout(pool, state).await?;
            Err(ChvError::Internal {
                reason: format!(
                    "migration {} exceeded total timeout of {}s",
                    state.migration_id,
                    total_timeout.as_secs()
                ),
            })
        }
    }
}

async fn run_shared_state_machine(
    orchestrator: &Orchestrator,
    state: &mut MigrationState,
    plan: &SharedPlan,
    node_pool: &crate::node_client_pool::NodeClientPool,
    transport: &chv_config::AgentTransportConfig,
    timeouts: &PhaseTimeouts,
) -> Result<(), ChvError> {
    let pool = orchestrator.store_pool();

    // Phase: PreflightPassed — no side effect yet.
    transition_phase(pool, state, MigrationPhase::PreflightPassed).await?;

    if is_cancel_requested(pool, &state.migration_id).await? {
        transition_phase(pool, state, MigrationPhase::RolledBack).await?;
        return Err(ChvError::Internal {
            reason: format!("migration {} cancelled before prepare", state.migration_id),
        });
    }

    // Phase: Prepared — commit the non-writable destination tickets. The
    // source keeps write authority at E; a second destination is refused.
    let prepared = match prepare_handoff_tickets(orchestrator, state, &plan.volumes).await {
        Ok(prepared) => prepared,
        Err(e) => {
            let _ = transition_phase(pool, state, MigrationPhase::RolledBack).await;
            return Err(e);
        }
    };
    info!(
        migration_id = %state.migration_id,
        dest_address = %plan.dest_address,
        volumes = prepared.len(),
        "handoff tickets committed; source keeps write authority until cutover"
    );
    if let Err(e) = transition_phase(pool, state, MigrationPhase::Prepared).await {
        // H3: a journal write failure after the ticket commit must not leak
        // live `handoff_prepared` rows until the reaper notices.
        rollback_before_send(
            orchestrator,
            state,
            &prepared,
            None,
            &format!("failed to record Prepared after committing tickets: {e}"),
        )
        .await;
        return Err(e);
    }

    let dest_node = NodeId::new(&state.dest_node_id).map_err(|e| ChvError::Internal {
        reason: format!("invalid destination node id: {e}"),
    })?;
    let dest_endpoint = match resolve_endpoint(pool, transport, &state.dest_node_id).await {
        Ok(endpoint) => endpoint,
        Err(e) => {
            rollback_before_send(orchestrator, state, &prepared, None, &e.to_string()).await;
            return Err(ChvError::BackendUnavailable {
                backend: "agent".to_string(),
                reason: format!("MIGRATION_DEST_UNREACHABLE: {e}"),
            });
        }
    };
    let mut dest_client = match node_pool
        .get_or_connect(&state.dest_node_id, &dest_endpoint)
        .await
    {
        Ok(client) => client,
        Err(e) => {
            rollback_before_send(orchestrator, state, &prepared, None, &e.to_string()).await;
            return Err(ChvError::BackendUnavailable {
                backend: "agent".to_string(),
                reason: format!("MIGRATION_DEST_UNREACHABLE: {e}"),
            });
        }
    };

    // Check 15: no *live* VM with this id already exists on the destination.
    // A standby create over a live VM would hand the receiver a second writer.
    //
    // `alive` is the answer, not the RPC status: an agent that adopted a
    // dead definition still answers `ping_vmm` successfully with
    // `alive = false`. Treating transport success as a conflict wedged the
    // lab (the destination refused every retry until the stale directory
    // was removed by hand) and `create_vm` legitimately replaces dead
    // definitions after cleaning their stale sockets.
    let destination_has_live_vm = matches!(
        dest_client
            .ping_vmm(
                &state.dest_node_id,
                &state.vm_id,
                &format!("{}-dest-conflict", state.operation_id),
            )
            .await,
        Ok(response) if response.alive
    );
    if destination_has_live_vm {
        // Never delete the conflicting definition: this migration did not
        // create it, and it may be a live VM.
        rollback_before_send(
            orchestrator,
            state,
            &prepared,
            None,
            "MIGRATION_DEST_CONFLICT: destination already has a VM definition with this id",
        )
        .await;
        return Err(refusal(
            "MIGRATION_DEST_CONFLICT",
            format!(
                "destination node {} already runs or holds VM {}",
                state.dest_node_id, state.vm_id
            ),
        ));
    }

    // Destination standby definition. Failure here is rollback-safe: no
    // source send has been dispatched.
    let spec_json = match orchestrator
        .build_destination_standby_spec(&state.vm_id, &state.dest_node_id)
        .await
    {
        Ok(spec) => spec,
        Err(e) => {
            rollback_before_send(
                orchestrator,
                state,
                &prepared,
                Some(&mut dest_client),
                &format!("destination standby spec refused: {e}"),
            )
            .await;
            return Err(e);
        }
    };
    let create_op_id = format!("{}-dest-standby", state.operation_id);
    if let Err(e) = dest_client
        .apply_vm_desired_state(
            &state.dest_node_id,
            &state.vm_id,
            &plan.generation,
            spec_json.into_bytes(),
            &create_op_id,
            Some("control-plane"),
        )
        .await
    {
        rollback_before_send(
            orchestrator,
            state,
            &prepared,
            Some(&mut dest_client),
            &format!("destination standby create dispatch failed: {e}"),
        )
        .await;
        return Err(ChvError::BackendUnavailable {
            backend: "agent".to_string(),
            reason: format!("MIGRATION_DEST_UNREACHABLE: standby create failed: {e}"),
        });
    }
    if let Err(e) = wait_for_destination_vm(&mut dest_client, state).await {
        rollback_before_send(
            orchestrator,
            state,
            &prepared,
            Some(&mut dest_client),
            &format!("destination standby never appeared: {e}"),
        )
        .await;
        return Err(e);
    }

    // Destination receiver first: its ack carries the URL the source dials.
    let mut dest_dispatch_config = state.config.to_proto();
    dest_dispatch_config.pause_first = false;
    dest_dispatch_config.volume_authorizations = Vec::new();
    dest_dispatch_config.allow_insecure_unauthenticated = false;
    dest_dispatch_config.receiver_url = String::new();

    let dest_ack = match dest_client
        .migrate_vm(
            &state.dest_node_id,
            &state.vm_id,
            &plan.generation,
            &state.source_node_id,
            &state.dest_node_id,
            dest_dispatch_config,
            &state.operation_id,
            Some("control-plane"),
        )
        .await
    {
        Ok(ack) => ack,
        Err(e) => {
            rollback_before_send(
                orchestrator,
                state,
                &prepared,
                Some(&mut dest_client),
                &format!("destination receive-migration dispatch failed: {e}"),
            )
            .await;
            return Err(ChvError::BackendUnavailable {
                backend: "agent".to_string(),
                reason: format!("MIGRATION_DEST_UNREACHABLE: {e}"),
            });
        }
    };
    let receiver_url = dest_ack
        .result
        .as_ref()
        .map(|meta| meta.receiver_url.clone())
        .unwrap_or_default();
    if receiver_url.is_empty() {
        rollback_before_send(
            orchestrator,
            state,
            &prepared,
            Some(&mut dest_client),
            "destination ack carried no receiver_url",
        )
        .await;
        return Err(ChvError::Internal {
            reason: "MIGRATION_DEST_UNREACHABLE: destination receiver ack carried no receiver_url"
                .to_string(),
        });
    }
    // Review H2: the ack is agent-controlled. Only the preflight-validated
    // migration address and a permitted receiver port may reach the source.
    if let Err(e) = validate_receiver_url(plan, &receiver_url) {
        rollback_before_send(
            orchestrator,
            state,
            &prepared,
            Some(&mut dest_client),
            &format!("destination ack failed receiver validation: {e}"),
        )
        .await;
        return Err(e);
    }
    info!(
        migration_id = %state.migration_id,
        receiver_url = %receiver_url,
        "destination receiver listening"
    );

    if let Err(e) = transition_phase(pool, state, MigrationPhase::Transferring).await {
        rollback_before_send(
            orchestrator,
            state,
            &prepared,
            Some(&mut dest_client),
            &format!("failed to record Transferring before the source dispatch: {e}"),
        )
        .await;
        return Err(e);
    }

    // Last rollback-safe cancel point: the source has not been dispatched.
    if is_cancel_requested(pool, &state.migration_id).await? {
        rollback_before_send(
            orchestrator,
            state,
            &prepared,
            Some(&mut dest_client),
            "cancelled before source dispatch",
        )
        .await;
        return Err(ChvError::Internal {
            reason: format!(
                "migration {} cancelled before the source send dispatch",
                state.migration_id
            ),
        });
    }

    let source_endpoint = match resolve_endpoint(pool, transport, &state.source_node_id).await {
        Ok(endpoint) => endpoint,
        Err(e) => {
            rollback_before_send(
                orchestrator,
                state,
                &prepared,
                Some(&mut dest_client),
                &e.to_string(),
            )
            .await;
            return Err(ChvError::BackendUnavailable {
                backend: "agent".to_string(),
                reason: format!("MIGRATION_SOURCE_UNREACHABLE: {e}"),
            });
        }
    };
    let mut source_client = match node_pool
        .get_or_connect(&state.source_node_id, &source_endpoint)
        .await
    {
        Ok(client) => client,
        Err(e) => {
            rollback_before_send(
                orchestrator,
                state,
                &prepared,
                Some(&mut dest_client),
                &e.to_string(),
            )
            .await;
            return Err(ChvError::BackendUnavailable {
                backend: "agent".to_string(),
                reason: format!("MIGRATION_SOURCE_UNREACHABLE: {e}"),
            });
        }
    };

    // Point of no return: the durable marker MUST exist before the RPC can
    // reach the agent. If the write fails, nothing has been sent and rollback
    // remains sound. A marker that already exists (another writer or an
    // earlier incarnation of this task) is NOT permission to send again:
    // fail closed to NeedsAttention.
    let repo = MigrationRepository::new(pool.clone());
    match repo.mark_send_invoked(&state.migration_id).await {
        Ok(chv_controlplane_store::SendInvocation::Marked) => {}
        Ok(chv_controlplane_store::SendInvocation::AlreadyMarked) => {
            let reason = "MIGRATION_CUTOVER_UNKNOWN: the send-invoked marker was already set; \
                          refusing a second source dispatch";
            mark_needs_attention(pool, state, reason).await?;
            return Err(ChvError::Conflict {
                resource: "migration".to_string(),
                id: format!(
                    "MIGRATION_CUTOVER_UNKNOWN: {} is already in the send path; \
                     source dispatch refused",
                    state.migration_id
                ),
            });
        }
        Ok(chv_controlplane_store::SendInvocation::TerminalOrMissing) => {
            rollback_before_send(
                orchestrator,
                state,
                &prepared,
                Some(&mut dest_client),
                "migration row ended before the source dispatch",
            )
            .await;
            return Err(ChvError::Conflict {
                resource: "migration".to_string(),
                id: format!(
                    "MIGRATION_PRECONDITION_FAILED: {} is no longer owned by this task; \
                     source dispatch refused",
                    state.migration_id
                ),
            });
        }
        Err(e) => {
            // Nothing was dispatched yet, so rollback is still sound. Do not
            // leak the prepared tickets to expiry on a store hiccup.
            rollback_before_send(
                orchestrator,
                state,
                &prepared,
                Some(&mut dest_client),
                &format!("failed to record the send-invoked marker: {e}"),
            )
            .await;
            return Err(ChvError::Internal {
                reason: format!("failed to record the send-invoked marker: {e}"),
            });
        }
    }

    let mut source_dispatch_config = state.config.to_proto();
    source_dispatch_config.pause_first = false;
    source_dispatch_config.volume_authorizations = Vec::new();
    source_dispatch_config.allow_insecure_unauthenticated = false;
    source_dispatch_config.receiver_url = receiver_url;

    if let Err(e) = source_client
        .migrate_vm(
            &state.source_node_id,
            &state.vm_id,
            &plan.generation,
            &state.source_node_id,
            &state.dest_node_id,
            source_dispatch_config,
            &state.operation_id,
            Some("control-plane"),
        )
        .await
    {
        // The marker is set, so the CP cannot prove the send path was never
        // entered. Fail closed to NeedsAttention: never resume the source.
        mark_needs_attention(
            pool,
            state,
            &format!("source MigrateVm dispatch failed: {e}"),
        )
        .await?;
        return Err(ChvError::BackendUnavailable {
            backend: "agent".to_string(),
            reason: format!(
                "MIGRATION_CUTOVER_UNKNOWN: source MigrateVm dispatch failed after the \
                 send-invoked marker was written: {e}"
            ),
        });
    }

    // Wait for the source agent's successful-send report. `update_migration_
    // progress` maps a shared-mode `Completed` report to `Cutover`; it never
    // terminalizes the row (activation has not happened yet).
    match wait_for_cutover(pool, state, timeouts.memory_migration_secs).await? {
        CutoverOutcome::Cutover => {}
        CutoverOutcome::AlreadyComplete => {
            // A concurrent writer already completed the row (and therefore
            // already activated and promoted the grants). Nothing left to do;
            // re-activating would be a replay.
            return Ok(());
        }
        CutoverOutcome::Terminal(phase) => {
            return Err(ChvError::Internal {
                reason: format!(
                    "migration {} ended in {phase} while waiting for the cutover report",
                    state.migration_id
                ),
            });
        }
    }
    repo.record_cutover(&state.migration_id)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to record cutover_at: {e}"),
        })?;

    // Close the race between the cutover report and activation: a late
    // post-send failure report terminalises the row as `NeedsAttention`, and
    // activation without positive stop evidence would be a split-brain grant.
    // The guarded transition is the last word on whether activation may run.
    if !transition_from(
        pool,
        state,
        MigrationPhase::Cutover,
        MigrationPhase::Activating,
    )
    .await?
    {
        let phase: Option<String> =
            sqlx::query_scalar("SELECT phase FROM migrations WHERE migration_id = ?")
                .bind(&state.migration_id)
                .fetch_optional(pool)
                .await
                .map_err(|e| ChvError::Internal {
                    reason: format!("failed to re-read the migration phase: {e}"),
                })?;
        return Err(ChvError::Conflict {
            resource: "migration".to_string(),
            id: format!(
                "MIGRATION_CUTOVER_UNKNOWN: migration {} left Cutover for {:?} before \
                 activation; no volume was activated",
                state.migration_id, phase
            ),
        });
    }

    // Activate every ticket at E+1. The source reported a successful send,
    // which is the positive stop evidence `activate` requires.
    for volume in &prepared {
        let lease_repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
        match lease_repo
            .activate(
                &volume.volume_id,
                &dest_node,
                volume.handoff_epoch,
                true,
                now_ms(),
            )
            .await
        {
            Ok(_) => {
                info!(
                    migration_id = %state.migration_id,
                    volume_id = %volume.volume_id,
                    epoch = volume.handoff_epoch,
                    "handoff ticket activated at the destination"
                );
            }
            Err(e) => {
                let reason = format!(
                    "MIGRATION_ACTIVATION_FAILED: volume {} at epoch {}: {e}",
                    volume.volume_id, volume.handoff_epoch
                );
                mark_needs_attention(pool, state, &reason).await?;
                return Err(ChvError::Internal { reason });
            }
        }
    }

    // The destination promotes the row to `held` on its next write acquire or
    // renewal. The CP must not mark Completed before that promotion.
    if let Err(e) = wait_for_destination_promotion(pool, &dest_node, &prepared).await {
        mark_needs_attention(pool, state, &e.to_string()).await?;
        return Err(e);
    }

    complete_migration_atomically(pool, state).await?;
    notify_overlay_after_migration(pool, node_pool, transport, state).await;

    Ok(())
}

/// A committed destination ticket plus the epoch it grants after cutover.
#[derive(Debug, Clone)]
struct PreparedTicket {
    volume_id: ResourceId,
    handoff_epoch: u64,
}

async fn prepare_handoff_tickets(
    orchestrator: &Orchestrator,
    state: &MigrationState,
    volumes: &[PlannedVolume],
) -> Result<Vec<PreparedTicket>, ChvError> {
    let pool = orchestrator.store_pool();
    let dest_node = NodeId::new(&state.dest_node_id).map_err(|e| ChvError::Internal {
        reason: format!("invalid destination node id: {e}"),
    })?;
    let repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
    let volume_ids: Vec<ResourceId> = volumes.iter().map(|v| v.volume_id.clone()).collect();
    // ADR-033 §5 step 2: one transaction commits every ticket or none. A
    // partial commit would block the retry and, before ticket ownership, was
    // indistinguishable from another attempt's ticket to the same
    // destination.
    let leases = match repo
        .prepare_handoff_batch(&volume_ids, &dest_node, &state.operation_id, now_ms())
        .await
    {
        Ok(leases) => leases,
        Err(chv_controlplane_store::VolumeLeaseError::Database(e)) => {
            return Err(ChvError::BackendUnavailable {
                backend: "controlplane-store".to_string(),
                reason: format!("volume lease batch commit failed: {e}"),
            });
        }
        Err(e) => {
            return Err(refusal(
                "MIGRATION_LEASE_CONFLICT",
                format!("cannot commit E+1 for every volume: {e}"),
            ));
        }
    };
    let mut prepared = Vec::with_capacity(leases.len());
    for lease in leases {
        let handoff_epoch = lease.handoff_epoch.ok_or_else(|| ChvError::Internal {
            reason: format!(
                "MIGRATION_LEASE_CONFLICT: volume {} prepared without a handoff epoch",
                lease.volume_id
            ),
        })?;
        prepared.push(PreparedTicket {
            volume_id: lease.volume_id,
            handoff_epoch,
        });
    }
    Ok(prepared)
}

/// `(vms.node_id, hv_memory_shared, hv_memory_hugepages, desired_power_state)`.
type VmMigrationSettings = (Option<String>, Option<bool>, Option<bool>, Option<String>);

/// The three identifiers a read-only shared-storage preflight needs.
///
/// Deliberately narrower than [`MigrationState`]: the same checks run twice —
/// synchronously before the migration is journaled (`migrate_vm` gate) and
/// again at dispatch as the TOCTOU recheck — and the synchronous call has no
/// migration row or operation id yet.
pub(crate) struct PreflightTarget {
    pub vm_id: String,
    pub source_node_id: String,
    pub dest_node_id: String,
}

async fn shared_preflight(
    orchestrator: &Orchestrator,
    state: &MigrationState,
) -> Result<SharedPlan, ChvError> {
    shared_preflight_for(
        orchestrator.store_pool(),
        orchestrator.migration_network_cidr(),
        &PreflightTarget {
            vm_id: state.vm_id.clone(),
            source_node_id: state.source_node_id.clone(),
            dest_node_id: state.dest_node_id.clone(),
        },
    )
    .await
}

/// Preflight shared-storage migration from the request identifiers alone.
///
/// `migrate_vm` calls this before it journals an operation, so a refusal is
/// `FAILED_PRECONDITION`/409 on the request instead of a failed operation the
/// caller must poll for (`chv-live-migration-v1` §3.3, §5.2). The dispatch
/// path repeats it as a fenced recheck; it is idempotent and read-only.
pub(crate) async fn preflight_shared_request(
    pool: &chv_controlplane_store::StorePool,
    cidr: Option<chv_config::Ipv4Cidr>,
    vm_id: &str,
    source_node_id: &str,
    dest_node_id: &str,
) -> Result<(), ChvError> {
    shared_preflight_for(
        pool,
        cidr,
        &PreflightTarget {
            vm_id: vm_id.to_string(),
            source_node_id: source_node_id.to_string(),
            dest_node_id: dest_node_id.to_string(),
        },
    )
    .await
    .map(|_| ())
}

async fn shared_preflight_for(
    pool: &chv_controlplane_store::StorePool,
    cidr: Option<chv_config::Ipv4Cidr>,
    target: &PreflightTarget,
) -> Result<SharedPlan, ChvError> {
    let vm_row: Option<VmMigrationSettings> = sqlx::query_as(
        r#"SELECT v.node_id, v.hv_memory_shared, v.hv_memory_hugepages, vds.desired_power_state
           FROM vms v
           JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
           WHERE v.vm_id = ?"#,
    )
    .bind(&target.vm_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to read VM hypervisor settings: {e}"),
    })?;
    let (vm_node_id, vm_memory_shared, vm_memory_hugepages, desired_power_state) = vm_row
        .ok_or_else(|| ChvError::NotFound {
            resource: "vm".to_string(),
            id: target.vm_id.clone(),
        })?;

    // The request's `source` must be the VM's durable placement. Migrating
    // from a node that does not hold the VM would dispatch `send-migration`
    // to an agent that owns nothing, after committing handoff tickets.
    if let Some(node_id) = vm_node_id.as_deref() {
        if node_id != target.source_node_id {
            return Err(refusal(
                "MIGRATION_PRECONDITION_FAILED",
                format!(
                    "vm {} is placed on node {node_id}, not the requested source {}",
                    target.vm_id, target.source_node_id
                ),
            ));
        }
    }

    let global = HypervisorSettingsRepository::new(pool.clone())
        .get_settings()
        .await
        .map_err(|e| ChvError::BackendUnavailable {
            backend: "controlplane-store".to_string(),
            reason: format!("failed to read hypervisor settings: {e}"),
        })?;
    let memory_shared = vm_memory_shared.unwrap_or(global.memory_shared);
    let memory_hugepages = vm_memory_hugepages.unwrap_or(global.memory_hugepages);
    if !memory_shared && !memory_hugepages {
        return Err(refusal(
            "MIGRATION_MEMORY_NOT_SHARED",
            format!(
                "vm {} must be created with memory_shared=true (or hugepages) \
                 for live migration",
                target.vm_id
            ),
        ));
    }

    if !desired_power_state
        .as_deref()
        .is_some_and(|power| power.eq_ignore_ascii_case("Running"))
    {
        return Err(refusal(
            "MIGRATION_VM_UNHEALTHY",
            format!(
                "vm {} desired power state is {:?}, not Running",
                target.vm_id, desired_power_state
            ),
        ));
    }

    // Preflight check 12: the source agent's own report must say Running. A
    // desired state of Running is not evidence the guest is up, a report from
    // a third node is not evidence about this source, and a stale report is
    // not evidence about now (D-CL3: inventory is stale after 45 s).
    let observed: Option<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT runtime_status, observed_at, node_id FROM vm_observed_state WHERE vm_id = ?",
    )
    .bind(&target.vm_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to read VM observed state: {e}"),
    })?;
    match observed {
        None => {
            return Err(refusal(
                "MIGRATION_VM_UNHEALTHY",
                format!("vm {} has never reported an observed state", target.vm_id),
            ));
        }
        Some((runtime_status, _observed_at, _))
            if !runtime_status.eq_ignore_ascii_case("Running") =>
        {
            return Err(refusal(
                "MIGRATION_VM_UNHEALTHY",
                format!(
                    "vm {} observed runtime state is {runtime_status:?}, not Running",
                    target.vm_id
                ),
            ));
        }
        Some((_runtime_status, _observed_at, None)) => {
            // No node attribution: the report cannot prove *which* host the
            // guest is running on, so it cannot authorize this source.
            return Err(refusal(
                "MIGRATION_VM_UNHEALTHY",
                format!(
                    "vm {} has a Running observation with no node attribution",
                    target.vm_id
                ),
            ));
        }
        Some((_runtime_status, _observed_at, Some(observed_node)))
            if observed_node != target.source_node_id =>
        {
            return Err(refusal(
                "MIGRATION_VM_UNHEALTHY",
                format!(
                    "vm {} last observed on node {observed_node}, not the source {}",
                    target.vm_id, target.source_node_id
                ),
            ));
        }
        Some((_runtime_status, observed_at, Some(_))) => {
            let fresh = chv_common::datetime::parse_rfc3339(&observed_at)
                .map(|at| (time::OffsetDateTime::now_utc() - at).whole_seconds())
                .map(|age| age <= chv_controlplane_types::cluster::INVENTORY_STALE_AFTER_SECONDS)
                .unwrap_or(false);
            if !fresh {
                return Err(refusal(
                    "MIGRATION_VM_UNHEALTHY",
                    format!(
                        "vm {} observed state from {observed_at} is stale or unparseable \
                         (max {}s)",
                        target.vm_id,
                        chv_controlplane_types::cluster::INVENTORY_STALE_AFTER_SECONDS
                    ),
                ));
            }
        }
    }

    // Preflight check 2: the destination's inventory view must be fresh
    // enough to trust its capability/capacity facts.
    let dest_seen: Option<(Option<String>,)> =
        sqlx::query_as("SELECT last_seen_at FROM node_observed_state WHERE node_id = ?")
            .bind(&target.dest_node_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to query destination heartbeat: {e}"),
            })?;
    let dest_last_seen = match dest_seen {
        Some((Some(last_seen),)) => Some(last_seen),
        _ => None,
    };
    let now = time::OffsetDateTime::now_utc();
    let dest_heartbeat_age = dest_last_seen
        .as_deref()
        .and_then(|value| chv_common::datetime::parse_rfc3339(value).ok())
        .map(|seen| (now - seen).whole_seconds())
        .ok_or_else(|| {
            refusal(
                "MIGRATION_DEST_UNREACHABLE",
                format!(
                    "destination node {} has no usable heartbeat record",
                    target.dest_node_id
                ),
            )
        })?;
    if dest_heartbeat_age > crate::migration::SOURCE_NODE_HEARTBEAT_MAX_AGE_SECS {
        return Err(refusal(
            "MIGRATION_DEST_UNREACHABLE",
            format!(
                "destination node {} last heartbeat was {}s ago (max {}s)",
                target.dest_node_id,
                dest_heartbeat_age,
                crate::migration::SOURCE_NODE_HEARTBEAT_MAX_AGE_SECS
            ),
        ));
    }

    let dest_inventory_at: Option<(String,)> =
        sqlx::query_as("SELECT last_reported_at FROM node_inventory WHERE node_id = ?")
            .bind(&target.dest_node_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to read destination inventory timestamp: {e}"),
            })?;
    let dest_inventory_age = dest_inventory_at
        .as_ref()
        .and_then(|(value,)| chv_common::datetime::parse_rfc3339(value).ok())
        .map(|reported| (now - reported).whole_seconds())
        .ok_or_else(|| {
            refusal(
                "MIGRATION_DEST_UNREACHABLE",
                format!(
                    "destination node {} has not reported inventory",
                    target.dest_node_id
                ),
            )
        })?;
    if dest_inventory_age > chv_controlplane_types::cluster::INVENTORY_STALE_AFTER_SECONDS {
        return Err(refusal(
            "MIGRATION_DEST_UNREACHABLE",
            format!(
                "destination node {} inventory is {}s old (max {}s)",
                target.dest_node_id,
                dest_inventory_age,
                chv_controlplane_types::cluster::INVENTORY_STALE_AFTER_SECONDS
            ),
        ));
    }

    // Every disk must be migratable raw on the shared `nfs` class.
    let volume_rows: Vec<PlannedVolumeRow> = sqlx::query_as(
        r#"SELECT vds.volume_id, v.storage_class, v.image_type, v.migratable, vds.read_only,
                  vds.snapshot_op
               FROM volume_desired_state vds
               JOIN volumes v ON v.volume_id = vds.volume_id
               WHERE vds.attached_vm_id = ?
               ORDER BY vds.volume_id"#,
    )
    .bind(&target.vm_id)
    .fetch_all(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to read attached volumes: {e}"),
    })?;

    let mut volumes = Vec::with_capacity(volume_rows.len());
    for (volume_id, storage_class, image_type, migratable, read_only, snapshot_op) in volume_rows {
        // Preflight check 12: a pending/completed snapshot intent means the
        // volume's backing state is not the quiescent disk a migration expects.
        if snapshot_op.is_some() {
            return Err(refusal(
                "MIGRATION_VM_UNHEALTHY",
                format!(
                    "volume {volume_id} has a snapshot operation in progress ({:?})",
                    snapshot_op
                ),
            ));
        }
        if storage_class.as_deref() != Some("nfs") {
            return Err(refusal(
                "MIGRATION_UNSUPPORTED_LOCAL_STORAGE",
                format!(
                    "volume {volume_id} is class {:?}; shared-storage migration needs every \
                     disk on the nfs class",
                    storage_class
                ),
            ));
        }
        if !migratable.unwrap_or(false) {
            return Err(refusal(
                "MIGRATION_UNSUPPORTED_LOCAL_STORAGE",
                format!("volume {volume_id} is not migratable"),
            ));
        }
        if image_type != "raw" {
            return Err(refusal(
                "MIGRATION_UNSUPPORTED_QCOW2",
                format!("volume {volume_id} is {image_type}; a migratable volume must be raw"),
            ));
        }
        if read_only.unwrap_or(false) {
            return Err(refusal(
                "MIGRATION_VOLUME_READ_ONLY",
                format!("volume {volume_id} is read_only; v1 has no shared read-only nfs mode"),
            ));
        }
        let volume_id = ResourceId::new(volume_id).map_err(|e| ChvError::Internal {
            reason: format!("invalid volume id: {e}"),
        })?;
        volumes.push(PlannedVolume { volume_id });
    }

    // Contract §3.3/§4.5: the destination must reach the *same export* through
    // the *same absolute path* for every volume. Without this the destination
    // standby can pass every other check and then resume against a different
    // backing file whose bytes happen to match today (`MIGRATION_DEST_PATH_
    // MISMATCH`). The fresh-facts gate is the same one the volume create/delete
    // arms use, so a stale or ineligible mount fails closed here too.
    let source_mount =
        crate::orchestrator::resolve_nfs_mount_record(pool, &target.source_node_id, "migration")
            .await
            .map_err(|e| {
                refusal(
                    "MIGRATION_DEST_PATH_MISMATCH",
                    format!("source nfs export identity is unusable: {e}"),
                )
            })?;
    let dest_mount =
        crate::orchestrator::resolve_nfs_mount_record(pool, &target.dest_node_id, "migration")
            .await
            .map_err(|e| {
                refusal(
                    "MIGRATION_DEST_PATH_MISMATCH",
                    format!("destination nfs export identity is unusable: {e}"),
                )
            })?;
    for (field, source_value, dest_value) in [
        (
            "mount_path",
            &source_mount.mount_path,
            &dest_mount.mount_path,
        ),
        (
            "export_source",
            &source_mount.export_source,
            &dest_mount.export_source,
        ),
        ("fsid", &source_mount.fsid, &dest_mount.fsid),
    ] {
        if source_value != dest_value {
            return Err(refusal(
                "MIGRATION_DEST_PATH_MISMATCH",
                format!(
                    "volume export {field} differs: source {} has {source_value:?}, \
                     destination {} has {dest_value:?}; a migratable VM needs identical \
                     absolute paths and export identity on both hosts",
                    target.source_node_id, target.dest_node_id
                ),
            ));
        }
    }

    // Networks: access-mode/bridged only. Overlay, NAT, CHV DHCP and
    // non-migratable networks are refused, and a tagged network's L2 identity
    // must be complete (ADR-032 §3-§7).
    let nic_rows: Vec<MigrationNicRow> = sqlx::query_as(
        r#"SELECT vn.network_id, n.network_class,
                  COALESCE(nds.nat_enabled, 0) != 0,
                  COALESCE(n.vni, 0),
                  COALESCE(n.migratable, 0),
                  COALESCE(n.dhcp_mode, 'chv'),
                  COALESCE(n.mtu, 1500),
                  n.l2_segment_id, n.vlan_id, n.uplink_iface
           FROM vm_nic_desired_state vn
           JOIN networks n ON n.network_id = vn.network_id
           LEFT JOIN network_desired_state nds ON nds.network_id = vn.network_id
           WHERE vn.vm_id = ?"#,
    )
    .bind(&target.vm_id)
    .fetch_all(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to read VM NICs: {e}"),
    })?;
    for (
        network_id,
        _class,
        nat_enabled,
        vni,
        migratable,
        dhcp_mode,
        mtu,
        l2_segment_id,
        vlan_id,
        uplink_iface,
    ) in &nic_rows
    {
        if *nat_enabled {
            return Err(refusal(
                "MIGRATION_UNSUPPORTED_NAT",
                format!("network {network_id} is NAT-backed; NAT cannot migrate"),
            ));
        }
        if *vni > 0 {
            return Err(refusal(
                "MIGRATION_UNSUPPORTED_NETWORK",
                format!("network {network_id} is overlay/VXLAN; overlay cannot migrate"),
            ));
        }
        if *migratable == 0 {
            return Err(refusal(
                "MIGRATION_UNSUPPORTED_NETWORK",
                format!(
                    "network {network_id} is not migratable; a VM on a host-local bridge \
                     cannot be live-migrated. To make it migratable, declare the network's \
                     access-mode L2 identity (uplink_iface + l2_segment_id), set \
                     migratable=true, and use external or none DHCP (ADR-032 §3-§7). A \
                     network created before E03 keeps the safe host-local defaults until \
                     an operator reconfigures it."
                ),
            ));
        }
        if dhcp_mode == "chv" {
            return Err(refusal(
                "MIGRATION_UNSUPPORTED_NETWORK",
                format!(
                    "network {network_id} uses CHV DHCP; two hosts on one L2 would run \
                     duplicate DHCP servers (ADR-032 §5)"
                ),
            ));
        }
        if *mtu < 1280 || *mtu > 9000 {
            return Err(refusal(
                "MIGRATION_UNSUPPORTED_NETWORK",
                format!("network {network_id} has invalid MTU {mtu}"),
            ));
        }
        let tagged = vlan_id.is_some();
        if l2_segment_id.as_deref().unwrap_or("").trim().is_empty() {
            return Err(refusal(
                "MIGRATION_UNSUPPORTED_NETWORK",
                format!(
                    "network {network_id} declares no l2_segment_id; the broadcast domain \
                     cannot be proven identical on both hosts{}",
                    if tagged { " (tagged network)" } else { "" }
                ),
            ));
        }
        if uplink_iface.as_deref().unwrap_or("").trim().is_empty() {
            return Err(refusal(
                "MIGRATION_UNSUPPORTED_NETWORK",
                format!(
                    "network {network_id} declares no uplink_iface; a migratable L2 \
                     network needs an access-mode uplink"
                ),
            ));
        }
    }

    // ADR-032 §7: every migratable NIC network must fit the uplink MTU on
    // both hosts, and the two hosts must agree on that MTU. The facts come
    // from each node's `network_capabilities` (`vlan-uplink:<name>:mtu=<n>`).
    // Those values are DECLARED operator intent (`[network.uplinks].mtu`),
    // not a live measurement: nwd checks the measured link MTU against the
    // network MTU at realize time and refuses a too-small uplink. An
    // undeclared MTU is never guessed; the migration fails closed.
    if !nic_rows.is_empty() {
        let source_uplinks = advertised_uplink_mtus(pool, &target.source_node_id).await?;
        let dest_uplinks = advertised_uplink_mtus(pool, &target.dest_node_id).await?;
        for (network_id, _class, _nat, _vni, _migratable, _dhcp, mtu, _segment, _vlan, uplink) in
            &nic_rows
        {
            let Some(uplink) = uplink.as_deref().map(str::trim).filter(|v| !v.is_empty()) else {
                continue;
            };
            let source_mtu = source_uplinks.get(uplink).copied();
            let dest_mtu = dest_uplinks.get(uplink).copied();
            let (Some(source_mtu), Some(dest_mtu)) = (source_mtu, dest_mtu) else {
                return Err(refusal(
                    "MIGRATION_UNSUPPORTED_NETWORK",
                    format!(
                        "network {network_id} uplink {uplink:?} has no declared MTU on the \
                         source and destination; declare [network.uplinks].mtu on both hosts"
                    ),
                ));
            };
            if source_mtu != dest_mtu {
                return Err(refusal(
                    "MIGRATION_UNSUPPORTED_NETWORK",
                    format!(
                        "network {network_id} uplink {uplink:?} MTU differs between hosts: \
                         source {source_mtu}, destination {dest_mtu}"
                    ),
                ));
            }
            if i64::from(source_mtu) < *mtu {
                return Err(refusal(
                    "MIGRATION_UNSUPPORTED_NETWORK",
                    format!(
                        "network {network_id} MTU {mtu} exceeds uplink {uplink:?} MTU \
                         {source_mtu}; large frames would blackhole after migration"
                    ),
                ));
            }
        }
    }

    // Migration network proof (D-CL7): both nodes must advertise a fresh
    // address inside the operator-declared exclusive segment. No toggle.
    let Some(cidr) = cidr else {
        return Err(refusal(
            "MIGRATION_NETWORK_UNISOLATED",
            "control plane has no [migration] network_cidr; shared-storage migration is refused",
        ));
    };
    let now = now_ms();
    let source_address = migration_address(pool, &target.source_node_id, cidr, now).await?;
    let dest_address = migration_address(pool, &target.dest_node_id, cidr, now).await?;
    if source_address == dest_address {
        return Err(refusal(
            "MIGRATION_NETWORK_UNISOLATED",
            format!(
                "source and destination both advertise {source_address}; each node needs its \
                 own migration address"
            ),
        ));
    }

    let generation = get_vm_generation(pool, &target.vm_id).await?;
    Ok(SharedPlan {
        volumes,
        dest_address,
        generation,
    })
}

/// Resolve one node's advertised per-uplink MTUs from its inventory
/// `network_capabilities` (`vlan-uplink:<name>:mtu=<n>`, E03/ADR-032 §7).
/// An absent row or an unrecognized entry is simply not a fact; callers fail
/// closed when a required uplink is missing.
async fn advertised_uplink_mtus(
    pool: &chv_controlplane_store::StorePool,
    node_id: &str,
) -> Result<std::collections::HashMap<String, u32>, ChvError> {
    let raw: Option<String> =
        sqlx::query_scalar("SELECT network_capabilities FROM node_inventory WHERE node_id = ?")
            .bind(node_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to read network capabilities for {node_id}: {e}"),
            })?;
    let mut result = std::collections::HashMap::new();
    let Some(raw) = raw else {
        return Ok(result);
    };
    let caps: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
    for cap in caps {
        if let Some(rest) = cap.strip_prefix("vlan-uplink:") {
            if let Some((name, mtu)) = rest.rsplit_once(":mtu=") {
                if let Ok(mtu) = mtu.parse::<u32>() {
                    result.insert(name.trim().to_string(), mtu);
                }
            }
        }
    }
    Ok(result)
}

/// Resolve and validate one node's advertised migration address.
async fn migration_address(
    pool: &chv_controlplane_store::StorePool,
    node_id: &str,
    cidr: chv_config::Ipv4Cidr,
    now_ms: i64,
) -> Result<Ipv4Addr, ChvError> {
    let node = NodeId::new(node_id).map_err(|e| ChvError::Internal {
        reason: format!("invalid node id '{node_id}': {e}"),
    })?;
    let record = MigrationEndpointRepository::new(pool.clone())
        .get(&node)
        .await
        .map_err(|e| ChvError::BackendUnavailable {
            backend: "controlplane-store".to_string(),
            reason: format!("failed to read migration endpoint for {node_id}: {e}"),
        })?
        .ok_or_else(|| {
            refusal(
                "MIGRATION_NETWORK_UNISOLATED",
                format!("node {node_id} has not reported [migration] advertise_address"),
            )
        })?;
    if !record.is_fresh(now_ms, MIGRATION_ENDPOINT_STALE_AFTER_MS) {
        return Err(refusal(
            "MIGRATION_NETWORK_UNISOLATED",
            format!(
                "node {node_id} migration endpoint is stale (validated {} ms)",
                record.validated_unix_ms
            ),
        ));
    }
    let address = record.address().ok_or_else(|| {
        refusal(
            "MIGRATION_NETWORK_UNISOLATED",
            format!("node {node_id} reported an unparseable migration address"),
        )
    })?;
    if !cidr.contains(address) {
        return Err(refusal(
            "MIGRATION_NETWORK_UNISOLATED",
            format!(
                "node {node_id} migration address {address} is outside the declared \
                 [migration] network_cidr {cidr}"
            ),
        ));
    }
    // The advertised address must not double as a management endpoint: the
    // memory stream would then share the control path's segment.
    let management: Option<(Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT agent_advertise_addr, agent_grpc_address FROM nodes WHERE node_id = ?",
    )
    .bind(node_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to read management endpoint for {node_id}: {e}"),
    })?;
    if let Some((advertise, grpc)) = management {
        let same = |value: &str| value.parse::<Ipv4Addr>().ok() == Some(address);
        if advertise.as_deref().is_some_and(same) || grpc.as_deref().is_some_and(same) {
            return Err(refusal(
                "MIGRATION_NETWORK_UNISOLATED",
                format!(
                    "node {node_id} migration address {address} equals its management \
                     endpoint; the migration segment must be dedicated"
                ),
            ));
        }
    }
    Ok(address)
}

/// Wait until the destination agent reports that the VMM exists. The legacy
/// `ApplyVmDesiredState` ack only stores the fragment; the reconciler creates
/// asynchronously. `PingVmm` is authoritative on the agent and does not depend
/// on the shared (single-row) observed-state table, which the still-running
/// source agent keeps overwriting.
async fn wait_for_destination_vm(
    dest_client: &mut crate::node_client::NodeClient,
    state: &MigrationState,
) -> Result<(), ChvError> {
    let deadline = tokio::time::Instant::now() + DEST_CREATE_TIMEOUT;
    loop {
        if let Ok(response) = dest_client
            .ping_vmm(
                &state.dest_node_id,
                &state.vm_id,
                &format!("{}-dest-wait", state.operation_id),
            )
            .await
        {
            if response.alive {
                info!(
                    migration_id = %state.migration_id,
                    vm_id = %state.vm_id,
                    "destination standby VMM is present"
                );
                return Ok(());
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(ChvError::Internal {
                reason: format!(
                    "MIGRATION_DEST_UNREACHABLE: destination VM {} was not created within {}s",
                    state.vm_id,
                    DEST_CREATE_TIMEOUT.as_secs()
                ),
            });
        }
        tokio::time::sleep(DEST_CREATE_POLL).await;
    }
}

enum CutoverOutcome {
    Cutover,
    /// The row was already terminal `Completed` when observed. The activation
    /// and promotion obligations were satisfied by whoever completed it.
    AlreadyComplete,
    Terminal(&'static str),
}

/// Poll the migration row until the source agent reports that the memory
/// stream completed. `update_migration_progress` maps the shared-mode
/// `Completed` report to `Cutover` and never terminalizes the row.
async fn wait_for_cutover(
    pool: &chv_controlplane_store::StorePool,
    state: &mut MigrationState,
    memory_migration_secs: u64,
) -> Result<CutoverOutcome, ChvError> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(memory_migration_secs.max(60));
    loop {
        let phase: Option<String> =
            sqlx::query_scalar("SELECT phase FROM migrations WHERE migration_id = ?")
                .bind(&state.migration_id)
                .fetch_optional(pool)
                .await
                .map_err(|e| ChvError::Internal {
                    reason: format!("failed to poll the migration phase: {e}"),
                })?;
        match phase.as_deref() {
            Some("Cutover") => return Ok(CutoverOutcome::Cutover),
            Some("Completed") => {
                // A concurrent writer marked it complete (for example a
                // duplicate orchestrator task); the activation obligation is
                // already met.
                return Ok(CutoverOutcome::AlreadyComplete);
            }
            Some("Failed") => return Ok(CutoverOutcome::Terminal("Failed")),
            Some("RolledBack") => return Ok(CutoverOutcome::Terminal("RolledBack")),
            Some("NeedsAttention") => return Ok(CutoverOutcome::Terminal("NeedsAttention")),
            Some(_) => {}
            None => {
                return Err(ChvError::Internal {
                    reason: format!(
                        "migration {} disappeared while waiting for cutover",
                        state.migration_id
                    ),
                })
            }
        }
        if tokio::time::Instant::now() >= deadline {
            let reason = format!(
                "MIGRATION_CUTOVER_UNKNOWN: no successful-send report within {}s",
                memory_migration_secs.max(60)
            );
            mark_needs_attention(pool, state, &reason).await?;
            return Err(ChvError::Conflict {
                resource: "migration".to_string(),
                id: reason,
            });
        }
        tokio::time::sleep(SEND_REPORT_POLL).await;
    }
}

/// Wait for the destination to promote every activated ticket to `held`.
async fn wait_for_destination_promotion(
    pool: &chv_controlplane_store::StorePool,
    dest_node: &NodeId,
    prepared: &[PreparedTicket],
) -> Result<(), ChvError> {
    let deadline = tokio::time::Instant::now() + ACTIVATION_TIMEOUT;
    let repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
    loop {
        let mut pending = Vec::new();
        for ticket in prepared {
            match repo.get(&ticket.volume_id).await {
                Ok(Some(lease))
                    if lease.owner_node_id == *dest_node
                        && lease.epoch == ticket.handoff_epoch
                        && lease.state == chv_controlplane_store::LeaseState::Held => {}
                Ok(other) => pending.push(format!(
                    "{}: {:?}",
                    ticket.volume_id,
                    other.map(|l| l.state)
                )),
                Err(e) => pending.push(format!("{}: get failed: {e}", ticket.volume_id)),
            }
        }
        if pending.is_empty() {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(ChvError::Internal {
                reason: format!(
                    "MIGRATION_ACTIVATION_FAILED: destination did not promote E+1 within {}s \
                     (pending: {})",
                    ACTIVATION_TIMEOUT.as_secs(),
                    pending.join(", ")
                ),
            });
        }
        tokio::time::sleep(ACTIVATION_POLL).await;
    }
}

/// Outcome of a post-cutover forward-recovery attempt.
pub(crate) enum ForwardRecovery {
    /// Activation, promotion, and the atomic completion all succeeded.
    Completed,
    /// Forward recovery cannot be completed from durable state. The caller
    /// must terminalise the row as `NeedsAttention` (never roll it back).
    Refused(String),
}

/// D-CL2 hard rule 7: when the control plane dies after cutover, the
/// destination may already be the only writer. Recovery must therefore
/// complete activation and placement forward instead of rolling back or
/// parking the row.
///
/// Every step is idempotent:
/// - `activate` is a guarded CAS on the `handoff_prepared` row. A ticket the
///   destination already activated and promoted is tolerated only when the
///   live row names the same destination at the same epoch and is `held` or
///   `handoff_active`.
/// - `wait_for_destination_promotion` only reads the durable leases.
/// - `complete_migration_atomically` fences on the current
///   `vms.placement_generation` and refuses a row another actor terminalised.
///
/// A refusal (missing ticket, fenced/suspect lease, promotion timeout) is
/// returned for the caller to record as `NeedsAttention`; this function never
/// guesses a rollback and never resumes the source.
/// `(handoff_destination_node_id, handoff_epoch, state, owner_node_id, epoch)`
/// for the live grant linked to the recovering operation.
type HandoffGrantRow = (Option<String>, Option<i64>, String, String, i64);

pub(crate) async fn forward_recover_post_cutover(
    pool: &chv_controlplane_store::StorePool,
    row: &chv_controlplane_store::MigrationRecord,
) -> Result<ForwardRecovery, ChvError> {
    let dest_node = NodeId::new(&row.destination_node_id).map_err(|e| ChvError::Internal {
        reason: format!("invalid destination node id during forward recovery: {e}"),
    })?;

    // Every volume still attached to the VM must have a live grant owned by
    // this operation. A missing grant means the control plane cannot prove the
    // destination holds the disk; completing placement would split-brain the
    // guest.
    //
    // Two durable shapes count, because the crash can land on either side of
    // `activate`:
    // - `handoff_prepared` (activation had not run): destination + epoch name
    //   the grant to activate now.
    // - `handoff_active`/`held` owned by the destination (activation committed
    //   before the crash): the row is already the destination's write grant and
    //   its live epoch is the epoch to prove. `handoff_operation_id` is
    //   retained across activation for exactly this lookup.
    let attached: Vec<(String,)> = sqlx::query_as(
        "SELECT volume_id FROM volume_desired_state WHERE attached_vm_id = ? ORDER BY volume_id",
    )
    .bind(&row.vm_id)
    .fetch_all(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to list volumes during forward recovery: {e}"),
    })?;
    let mut tickets = Vec::with_capacity(attached.len());
    for (volume_id,) in attached {
        let grant: Option<HandoffGrantRow> = sqlx::query_as(
            r#"SELECT handoff_destination_node_id, handoff_epoch, state,
                      owner_node_id, epoch
                 FROM volume_lease
                WHERE volume_id = ?
                  AND released_unix_ms IS NULL
                  AND handoff_released_unix_ms IS NULL
                  AND handoff_operation_id = ?"#,
        )
        .bind(&volume_id)
        .bind(&row.operation_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to read ticket for volume {volume_id}: {e}"),
        })?;
        let Some((ticket_destination, ticket_epoch, state, owner, live_epoch)) = grant else {
            return Ok(ForwardRecovery::Refused(format!(
                "MIGRATION_ACTIVATION_FAILED: volume {volume_id} has no live handoff grant \
                 owned by operation {}",
                row.operation_id
            )));
        };
        let epoch = if state == "handoff_prepared" {
            let Some(ticket_destination) = ticket_destination else {
                return Ok(ForwardRecovery::Refused(format!(
                    "MIGRATION_ACTIVATION_FAILED: volume {volume_id} is a prepared ticket \
                     with no destination"
                )));
            };
            if ticket_destination != row.destination_node_id {
                return Ok(ForwardRecovery::Refused(format!(
                    "MIGRATION_ACTIVATION_FAILED: volume {volume_id} is ticketed to \
                     {ticket_destination}, not destination {}",
                    row.destination_node_id
                )));
            }
            match ticket_epoch.and_then(|epoch| u64::try_from(epoch).ok()) {
                Some(epoch) => epoch,
                None => {
                    let reason = format!(
                        "MIGRATION_ACTIVATION_FAILED: volume {volume_id} has a corrupt handoff epoch"
                    );
                    return Ok(ForwardRecovery::Refused(reason));
                }
            }
        } else if matches!(state.as_str(), "handoff_active" | "held")
            && owner == row.destination_node_id
        {
            // Activation committed before the crash: the ticket fields were
            // consumed, so the destination's live epoch is the activated one.
            match u64::try_from(live_epoch) {
                Ok(epoch) if epoch >= 1 => epoch,
                _ => {
                    return Ok(ForwardRecovery::Refused(format!(
                        "MIGRATION_ACTIVATION_FAILED: volume {volume_id} has a corrupt live epoch"
                    )))
                }
            }
        } else {
            return Ok(ForwardRecovery::Refused(format!(
                "MIGRATION_ACTIVATION_FAILED: volume {volume_id} is {state} owned by {owner}, \
                 not an activation at destination {}",
                row.destination_node_id
            )));
        };
        let Ok(volume_id) = ResourceId::new(volume_id) else {
            return Ok(ForwardRecovery::Refused(
                "MIGRATION_ACTIVATION_FAILED: corrupt volume id during forward recovery"
                    .to_string(),
            ));
        };
        tickets.push(PreparedTicket {
            volume_id,
            handoff_epoch: epoch,
        });
    }
    if tickets.is_empty() {
        return Ok(ForwardRecovery::Refused(
            "MIGRATION_ACTIVATION_FAILED: the VM has no attached volumes to activate".to_string(),
        ));
    }

    let repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
    for ticket in &tickets {
        match repo
            .activate(
                &ticket.volume_id,
                &dest_node,
                ticket.handoff_epoch,
                true,
                now_ms(),
            )
            .await
        {
            Ok(_) => {}
            Err(chv_controlplane_store::VolumeLeaseError::NotPrepared { .. }) => {
                // Only "already activated and promoted by the destination" is
                // idempotent success. Any other state means the ticket moved
                // under us and forward recovery cannot prove ownership.
                let promoted = match repo.get(&ticket.volume_id).await {
                    Ok(Some(lease)) => {
                        lease.owner_node_id == dest_node
                            && lease.epoch == ticket.handoff_epoch
                            && matches!(
                                lease.state,
                                chv_controlplane_store::LeaseState::Held
                                    | chv_controlplane_store::LeaseState::HandoffActive
                            )
                    }
                    _ => false,
                };
                if !promoted {
                    return Ok(ForwardRecovery::Refused(format!(
                        "MIGRATION_ACTIVATION_FAILED: volume {} is no longer a prepared ticket at \
                         destination {} epoch {}",
                        ticket.volume_id, row.destination_node_id, ticket.handoff_epoch
                    )));
                }
            }
            Err(e) => {
                return Ok(ForwardRecovery::Refused(format!(
                    "MIGRATION_ACTIVATION_FAILED: volume {} at epoch {}: {e}",
                    ticket.volume_id, ticket.handoff_epoch
                )));
            }
        }
    }

    if let Err(e) = wait_for_destination_promotion(pool, &dest_node, &tickets).await {
        return Ok(ForwardRecovery::Refused(e.to_string()));
    }

    // The current durable generation is the fence: there is no pre-crash
    // snapshot to preserve, and a concurrent placement mutation between this
    // read and the CAS still wins.
    let generation: Option<i64> =
        sqlx::query_scalar("SELECT placement_generation FROM vms WHERE vm_id = ?")
            .bind(&row.vm_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to read placement generation during recovery: {e}"),
            })?;
    let Some(generation) = generation else {
        return Ok(ForwardRecovery::Refused(format!(
            "MIGRATION_ACTIVATION_FAILED: vm {} disappeared during forward recovery",
            row.vm_id
        )));
    };
    let Ok(expected_placement_generation) = u64::try_from(generation) else {
        return Ok(ForwardRecovery::Refused(
            "MIGRATION_ACTIVATION_FAILED: corrupt placement generation".to_string(),
        ));
    };
    let mut state = MigrationState {
        migration_id: row.migration_id.clone(),
        operation_id: row.operation_id.clone(),
        vm_id: row.vm_id.clone(),
        source_node_id: row.source_node_id.clone(),
        dest_node_id: row.destination_node_id.clone(),
        phase: MigrationPhase::Activating,
        config: crate::migration::MigrationConfig {
            mode: crate::migration::MigrationMode::SharedStorageMemory,
            ..Default::default()
        },
        bytes_transferred: 0,
        total_bytes: 0,
        convergence_round: 0,
        dirty_blocks_remaining: 0,
        expected_placement_generation,
    };
    match complete_migration_atomically(pool, &mut state).await {
        Ok(()) => {
            // The state-machine dispatch path marks the operation terminal
            // after `execute_shared_storage_migration` returns; recovery has no
            // such caller, so it must complete the operation itself or the row
            // stays `Running` forever.
            let operation_id = match chv_controlplane_types::domain::OperationId::new(
                row.operation_id.clone(),
            ) {
                Ok(id) => id,
                Err(e) => {
                    warn!(
                        operation_id = %row.operation_id,
                        error = %e,
                        "forward recovery completed placement but could not parse the operation id"
                    );
                    return Ok(ForwardRecovery::Completed);
                }
            };
            if let Err(e) = chv_controlplane_store::OperationRepository::new(pool.clone())
                .update_status(&chv_controlplane_store::OperationStatusUpdateInput {
                    operation_id,
                    status: chv_controlplane_types::domain::OperationStatus::Succeeded,
                    error_code: None,
                    error_message: None,
                    observed_generation: None,
                    updated_by: Some("migration-recovery".into()),
                    updated_unix_ms: now_ms(),
                })
                .await
            {
                warn!(
                    migration_id = %row.migration_id,
                    operation_id = %row.operation_id,
                    error = %e,
                    "forward recovery completed placement but failed to mark the operation Succeeded"
                );
            }
            Ok(ForwardRecovery::Completed)
        }
        Err(e) => Ok(ForwardRecovery::Refused(format!(
            "MIGRATION_ACTIVATION_FAILED: completing placement failed: {e}"
        ))),
    }
}

/// Best-effort deletion of a destination standby definition left by a
/// shared-storage attempt that never entered the send path.
///
/// A stale (`Created`, never booted) definition is not a second writer, but it
/// pins the VM id on the destination and makes the next attempt's standby
/// create collide. A reachable destination is cleaned up; an unreachable one
/// is left for the next attempt/operator (the row is already terminal).
pub(crate) async fn delete_pre_send_standby(
    pool: &chv_controlplane_store::StorePool,
    node_pool: &crate::node_client_pool::NodeClientPool,
    transport: &chv_config::AgentTransportConfig,
    vm_id: &str,
    dest_node_id: &str,
    operation_id: &str,
) {
    let endpoint = match resolve_endpoint(pool, transport, dest_node_id).await {
        Ok(endpoint) => endpoint,
        Err(e) => {
            warn!(
                vm_id = %vm_id,
                destination = %dest_node_id,
                error = %e,
                "cannot reach the destination to delete a pre-send standby definition"
            );
            return;
        }
    };
    let mut client = match node_pool.get_or_connect(dest_node_id, &endpoint).await {
        Ok(client) => client,
        Err(e) => {
            warn!(
                vm_id = %vm_id,
                destination = %dest_node_id,
                error = %e,
                "cannot connect to the destination to delete a pre-send standby definition"
            );
            return;
        }
    };
    let generation = match get_vm_generation(pool, vm_id).await {
        Ok(generation) => generation,
        Err(e) => {
            warn!(vm_id = %vm_id, error = %e, "failed to read the VM generation for standby cleanup");
            return;
        }
    };
    if let Err(e) = client
        .delete_vm(
            dest_node_id,
            vm_id,
            &generation,
            false,
            &format!("{operation_id}-reap-standby"),
            Some("control-plane"),
        )
        .await
    {
        warn!(
            vm_id = %vm_id,
            destination = %dest_node_id,
            error = %e,
            "failed to delete a pre-send standby definition during reap"
        );
    }
}

/// Best-effort release of handoff tickets abandoned by a control-plane crash
/// or a pre-send reap.
///
/// The source keeps renewing its own live row, so an abandoned
/// `handoff_prepared` ticket never expires on its own and would refuse every
/// later migration (`MIGRATION_LEASE_CONFLICT`) until the source VM stops.
///
/// H4: only a ticket that names this migration's operation (or a pre-0087
/// ticket, which cannot name any) is released. Matching on the destination
/// node alone let a reaper for attempt N release the live ticket of attempt
/// N+1 to the same destination, which surfaced as `NFS_LEASE_INVALID` at
/// activation.
pub(crate) async fn release_stale_handoff_tickets(
    pool: &chv_controlplane_store::StorePool,
    vm_id: &str,
    dest_node_id: &str,
    operation_id: &str,
) {
    let Ok(dest_node) = NodeId::new(dest_node_id) else {
        return;
    };
    let volume_ids: Vec<(String,)> = match sqlx::query_as(
        "SELECT volume_id FROM volume_desired_state WHERE attached_vm_id = ? ORDER BY volume_id",
    )
    .bind(vm_id)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            warn!(
                vm_id = %vm_id,
                error = %e,
                "failed to list volumes for abandoned handoff-ticket cleanup"
            );
            return;
        }
    };
    let repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
    for (volume_id,) in volume_ids {
        let Ok(volume_id) = ResourceId::new(volume_id) else {
            continue;
        };
        let lease = match repo.get(&volume_id).await {
            Ok(Some(lease)) => lease,
            Ok(None) => continue,
            Err(e) => {
                warn!(
                    volume_id = %volume_id,
                    error = %e,
                    "failed to read a volume lease during abandoned ticket cleanup"
                );
                continue;
            }
        };
        if lease.state != chv_controlplane_store::LeaseState::HandoffPrepared
            || lease.handoff_destination_node_id.as_ref() != Some(&dest_node)
        {
            continue;
        }
        // A different migration's live ticket is never touched.
        if lease
            .handoff_operation_id
            .as_deref()
            .is_some_and(|owner| owner != operation_id)
        {
            continue;
        }
        let Some(epoch) = lease.handoff_epoch else {
            continue;
        };
        if let Err(e) = repo
            .release(
                &volume_id,
                &dest_node,
                epoch,
                now_ms(),
                "abandoned migration ticket cleanup",
            )
            .await
        {
            warn!(
                volume_id = %volume_id,
                epoch,
                error = %e,
                "failed to release an abandoned handoff ticket"
            );
        } else {
            info!(
                volume_id = %volume_id,
                epoch,
                dest = %dest_node_id,
                "released an abandoned handoff ticket"
            );
        }
    }
}

/// Release `handoff_prepared` tickets whose owning migration is already
/// terminal (or gone).
///
/// Review follow-up: a terminal transition must not fail because one release
/// call failed. A ticket left behind is never reclaimed by the owner (the row
/// is terminal and never rescanned again) and never expires (the source keeps
/// renewing its own `held` row), so every later migration of that volume would
/// fail `MIGRATION_LEASE_CONFLICT` until an operator intervened. This sweep is
/// idempotent and safe to run on every reaper tick and at startup: it only
/// touches tickets named by a *terminal* migration and reuses the owner-scoped
/// release, so a live attempt's ticket is never released.
pub(crate) async fn release_orphaned_handoff_tickets(
    pool: &chv_controlplane_store::StorePool,
) -> usize {
    // The candidate list is only a filter; the release repeats the orphan
    // predicate inside one `BEGIN IMMEDIATE` transaction, so a retry that
    // reuses the operation id and prepares its ticket between the two steps
    // cannot lose that ticket.
    const TERMINAL_PHASES: [&str; 4] = ["Completed", "Failed", "RolledBack", "NeedsAttention"];
    let operations: Vec<(String,)> = match sqlx::query_as(
        r#"SELECT DISTINCT l.handoff_operation_id
             FROM volume_lease l
            WHERE l.released_unix_ms IS NULL
              AND l.state = 'handoff_prepared'
              AND l.handoff_released_unix_ms IS NULL
              AND l.handoff_operation_id IS NOT NULL
              AND NOT EXISTS (
                    SELECT 1 FROM migrations m
                     WHERE m.operation_id = l.handoff_operation_id
                       AND m.phase NOT IN
                           ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
              )"#,
    )
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            warn!(
                error = %e,
                "failed to list orphaned handoff tickets for cleanup"
            );
            return 0;
        }
    };
    let repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
    let mut released = 0;
    for (operation_id,) in operations {
        match repo
            .release_prepared_handoffs_if_orphaned(
                &operation_id,
                &TERMINAL_PHASES,
                now_ms(),
                "orphaned handoff ticket sweep",
            )
            .await
        {
            Ok(count) => {
                if count > 0 {
                    info!(
                        operation_id = %operation_id,
                        released = count,
                        "released handoff tickets left by a terminal migration"
                    );
                }
                released += count;
            }
            Err(e) => warn!(
                operation_id = %operation_id,
                error = %e,
                "failed to release an orphaned handoff ticket; retrying next sweep"
            ),
        }
    }
    released
}

/// Move the row only when it is still in `from`, and never out of a terminal
/// phase. Returns `false` when another writer won the row.
async fn transition_from(
    pool: &chv_controlplane_store::StorePool,
    state: &mut MigrationState,
    from: MigrationPhase,
    to: MigrationPhase,
) -> Result<bool, ChvError> {
    let affected = sqlx::query(
        r#"UPDATE migrations
              SET phase = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
            WHERE migration_id = ?
              AND phase = ?
              AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')"#,
    )
    .bind(to.as_str())
    .bind(&state.migration_id)
    .bind(from.as_str())
    .execute(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to transition the migration phase: {e}"),
    })?
    .rows_affected();
    if affected == 1 {
        state.phase = to;
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Resolve a failure that happened before the send marker: release the
/// tickets, best-effort delete the destination standby definition, and mark
/// the row `RolledBack` (the source still owns VM state).
async fn rollback_before_send(
    orchestrator: &Orchestrator,
    state: &mut MigrationState,
    prepared: &[PreparedTicket],
    dest_client: Option<&mut crate::node_client::NodeClient>,
    reason: &str,
) {
    let pool = orchestrator.store_pool();
    warn!(
        migration_id = %state.migration_id,
        reason, "shared migration rollback before the source send"
    );
    let dest_node = NodeId::new(&state.dest_node_id).ok();
    let repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
    // H3/H4: release by ticket owner, not by a local `prepared` list. This is
    // idempotent and also cleans a ticket committed by an earlier incarnation
    // of this task that this process cannot see. A failed single release must
    // not stop the remaining ones; the reaper repeats the same scoped sweep.
    match repo
        .release_prepared_handoffs(
            &state.operation_id,
            now_ms(),
            "migration rollback before send",
        )
        .await
    {
        Ok(0) => {}
        Ok(released) => info!(
            migration_id = %state.migration_id,
            released,
            "released prepared handoff tickets during rollback"
        ),
        Err(e) => warn!(
            migration_id = %state.migration_id,
            error = %e,
            "failed to release prepared handoff tickets during rollback"
        ),
    }
    // Belt and braces for a pre-0087 NULL-owner ticket: release the exact
    // epochs this task prepared. Only a ticket the scoped sweep could not
    // match (it names no owner) is touched, so this never fights the sweep.
    if let Some(node) = dest_node.as_ref() {
        for ticket in prepared {
            let live = match repo.get(&ticket.volume_id).await {
                Ok(Some(live)) => live,
                _ => continue,
            };
            if live.state != chv_controlplane_store::LeaseState::HandoffPrepared
                || live.handoff_destination_node_id.as_ref() != Some(node)
                || live.handoff_epoch != Some(ticket.handoff_epoch)
                || live.handoff_operation_id.is_some()
            {
                continue;
            }
            if let Err(e) = repo
                .release(
                    &ticket.volume_id,
                    node,
                    ticket.handoff_epoch,
                    now_ms(),
                    "migration rollback before send",
                )
                .await
            {
                warn!(
                    migration_id = %state.migration_id,
                    volume_id = %ticket.volume_id,
                    error = %e,
                    "failed to release a prepared handoff ticket during rollback"
                );
            }
        }
    }

    if let Some(client) = dest_client {
        if let Ok(generation) = get_vm_generation(pool, &state.vm_id).await {
            if let Err(e) = client
                .delete_vm(
                    &state.dest_node_id,
                    &state.vm_id,
                    &generation,
                    false,
                    &format!("{}-dest-rollback", state.operation_id),
                    Some("control-plane"),
                )
                .await
            {
                warn!(
                    migration_id = %state.migration_id,
                    error = %e,
                    "failed to delete the destination standby during rollback"
                );
            }
        }
    }

    if let Err(e) = transition_phase(pool, state, MigrationPhase::RolledBack).await {
        warn!(
            migration_id = %state.migration_id,
            error = %e,
            "failed to mark the rolled-back migration row"
        );
    }
}

/// Resolve a timeout without a live task. The durable send marker decides:
/// set → `NeedsAttention` (never resume the source), unset → `RolledBack`.
async fn resolve_failed_after_timeout(
    pool: &chv_controlplane_store::StorePool,
    state: &mut MigrationState,
) -> Result<(), ChvError> {
    let post_send: Option<Option<String>> =
        sqlx::query_scalar("SELECT send_invoked_at FROM migrations WHERE migration_id = ?")
            .bind(&state.migration_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to read the send marker after timeout: {e}"),
            })?;
    let phase = if matches!(post_send, Some(Some(_))) {
        MigrationPhase::NeedsAttention
    } else {
        // H3: a timeout before the send marker leaves this task with no live
        // owner. Release the tickets it committed by operation ownership;
        // the reaper performs the same scoped sweep if this write races a
        // crash. The destination standby definition is left to the retry's
        // `create_vm` replacement path (it is not a live VM, so check 15
        // does not treat it as a conflict).
        let repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
        if let Err(e) = repo
            .release_prepared_handoffs(
                &state.operation_id,
                now_ms(),
                "migration total-timeout before send",
            )
            .await
        {
            warn!(
                migration_id = %state.migration_id,
                error = %e,
                "failed to release handoff tickets after a pre-send timeout"
            );
        }
        MigrationPhase::RolledBack
    };
    transition_phase(pool, state, phase).await
}

/// Mark a post-send failure `NeedsAttention`. Never queues an agent cancel:
/// the destination receiver may be live.
async fn mark_needs_attention(
    pool: &chv_controlplane_store::StorePool,
    state: &mut MigrationState,
    reason: &str,
) -> Result<(), ChvError> {
    error!(
        migration_id = %state.migration_id,
        vm_id = %state.vm_id,
        reason,
        "shared migration needs operator attention; source resume is forbidden"
    );
    sqlx::query(
        "UPDATE migrations SET error_message = COALESCE(error_message, ?) \
         WHERE migration_id = ? AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')",
    )
    .bind(reason)
    .bind(&state.migration_id)
    .execute(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to record the needs-attention reason: {e}"),
    })?;
    transition_phase(pool, state, MigrationPhase::NeedsAttention).await
}

async fn resolve_endpoint(
    pool: &chv_controlplane_store::StorePool,
    transport: &chv_config::AgentTransportConfig,
    node_id: &str,
) -> Result<crate::node_endpoint::ResolvedNodeEndpoint, ChvError> {
    let node_repo = chv_controlplane_store::NodeRepository::new(pool.clone());
    crate::node_endpoint::resolve_node_endpoint(&node_repo, transport, node_id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use chv_controlplane_store::test_util::create_test_pool;
    use chv_controlplane_store::{LeasePurpose, StorePool, VolumeLeaseRepository};

    fn test_orchestrator(pool: &StorePool, cidr: Option<chv_config::Ipv4Cidr>) -> Orchestrator {
        Orchestrator::new(
            pool.clone(),
            chv_controlplane_store::OperationRepository::new(pool.clone()),
            String::new(),
            "/kernel".to_string(),
            String::new(),
            crate::node_client_pool::NodeClientPool::new(),
            crate::convergence_metrics::new_shared(),
        )
        .with_migration_network_cidr(cidr)
    }

    fn migration_state(vm_id: &str) -> MigrationState {
        MigrationState {
            migration_id: "mig-shared-test".to_string(),
            operation_id: "op-shared-test".to_string(),
            vm_id: vm_id.to_string(),
            source_node_id: "node-a".to_string(),
            dest_node_id: "node-b".to_string(),
            phase: MigrationPhase::Pending,
            config: crate::migration::MigrationConfig {
                mode: crate::migration::MigrationMode::SharedStorageMemory,
                ..Default::default()
            },
            bytes_transferred: 0,
            total_bytes: 0,
            convergence_round: 0,
            dirty_blocks_remaining: 0,
            expected_placement_generation: 0,
        }
    }

    async fn seed_node(pool: &StorePool, node_id: &str, advertise: &str, management: &str) {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name, agent_advertise_addr, \
             agent_grpc_address) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(node_id)
        .bind(format!("host-{node_id}"))
        .bind(format!("Node {node_id}"))
        .bind(management)
        .bind(management)
        .execute(pool)
        .await
        .expect("insert node");
        sqlx::query(
            "INSERT INTO node_observed_state \
             (node_id, observed_generation, observed_state, health_status, last_seen_at) \
             VALUES (?, 1, 'TenantReady', 'healthy', strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(node_id)
        .execute(pool)
        .await
        .expect("insert node observed state");
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, storage_classes, \
              last_reported_at) \
             VALUES (?, 'x86_64', 8, 8589934592, '[\"nfs\"]', \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(node_id)
        .execute(pool)
        .await
        .expect("insert node inventory");
        // Contract §3.3/§4.5: both hosts must report the same export identity.
        chv_controlplane_store::NfsMountRepository::new(pool.clone())
            .upsert(&chv_controlplane_store::NfsMountInput {
                node_id: NodeId::new(node_id).expect("valid node id"),
                mount_path: "/mnt/chv-shared".into(),
                export_source: "10.0.0.5:/export/chv".into(),
                fsid: "00000000000000ab".into(),
                fstype: "nfs4".into(),
                version: "4.2".into(),
                options: Some("rw,vers=4.2,hard,proto=tcp".into()),
                writable: true,
                sparse_capable: true,
                uid: Some(9_001),
                gid: Some(9_002),
                capacity_bytes: 1_099_511_627_776,
                available_bytes: 824_633_720_832,
                validated_unix_ms: chv_common::now_unix_ms(),
                status: chv_controlplane_store::NfsMountStatus::Ok,
                detail: None,
            })
            .await
            .expect("seed nfs facts");
        chv_controlplane_store::MigrationEndpointRepository::new(pool.clone())
            .upsert(&chv_controlplane_store::MigrationEndpointInput {
                node_id: NodeId::new(node_id).expect("valid node id"),
                advertise_address: advertise.parse().expect("valid IPv4 literal"),
                validated_unix_ms: chv_common::now_unix_ms(),
            })
            .await
            .expect("seed migration endpoint");
    }

    async fn seed_vm(
        pool: &StorePool,
        vm_id: &str,
        source_node: &str,
        memory_shared: bool,
        observed_status: &str,
    ) {
        sqlx::query(
            "INSERT INTO vms (vm_id, node_id, display_name, hv_memory_shared, placement_generation) \
             VALUES (?, ?, ?, ?, 1)",
        )
        .bind(vm_id)
        .bind(source_node)
        .bind(vm_id)
        .bind(memory_shared)
        .execute(pool)
        .await
        .expect("insert vm");
        sqlx::query(
            "INSERT INTO vm_desired_state \
             (vm_id, desired_generation, target_node_id, cpu_count, memory_bytes, \
              desired_power_state) VALUES (?, 1, ?, 1, 1073741824, 'Running')",
        )
        .bind(vm_id)
        .bind(source_node)
        .execute(pool)
        .await
        .expect("insert vm desired state");
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, node_id) VALUES (?, 1, ?, ?)",
        )
        .bind(vm_id)
        .bind(observed_status)
        .bind(source_node)
        .execute(pool)
        .await
        .expect("insert vm observed state");
    }

    async fn seed_volume(
        pool: &StorePool,
        volume_id: &str,
        vm_id: &str,
        storage_class: &str,
        image_type: &str,
        migratable: bool,
    ) {
        sqlx::query(
            "INSERT INTO volumes \
             (volume_id, display_name, capacity_bytes, storage_class, image_type, migratable) \
             VALUES (?, ?, 1073741824, ?, ?, ?)",
        )
        .bind(volume_id)
        .bind(volume_id)
        .bind(storage_class)
        .bind(image_type)
        .bind(migratable)
        .execute(pool)
        .await
        .expect("insert volume");
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, attached_vm_id) VALUES (?, 1, ?)",
        )
        .bind(volume_id)
        .bind(vm_id)
        .execute(pool)
        .await
        .expect("attach volume");
    }

    fn cidr() -> chv_config::Ipv4Cidr {
        "10.44.0.0/24".parse().expect("valid cidr")
    }

    async fn seed_valid_migration(pool: &StorePool) -> MigrationState {
        seed_node(pool, "node-a", "10.44.0.11", "192.0.2.11").await;
        seed_node(pool, "node-b", "10.44.0.12", "192.0.2.12").await;
        seed_vm(pool, "vm-a", "node-a", true, "Running").await;
        seed_volume(pool, "vol-a", "vm-a", "nfs", "raw", true).await;
        sqlx::query("INSERT INTO networks (network_id, display_name) VALUES ('net-a', 'net-a')")
            .execute(pool)
            .await
            .expect("insert network");
        migration_state("vm-a")
    }

    /// Contract §5.2: a preflight refusal maps to `FAILED_PRECONDITION`
    /// (HTTP 409), never to `InvalidArgument` (400) or `Conflict`
    /// (`ALREADY_EXISTS`).
    #[test]
    fn refusal_prefixes_the_contract_code_and_is_a_409_precondition() {
        let error = refusal("MIGRATION_LEASE_CONFLICT", "volume v is held");
        match &error {
            ChvError::Precondition { code, reason } => {
                assert_eq!(code, "MIGRATION_LEASE_CONFLICT");
                assert_eq!(reason, "volume v is held");
            }
            other => panic!("unexpected error {other:?}"),
        }
        assert_eq!(
            tonic::Status::from(error).code(),
            tonic::Code::FailedPrecondition
        );
    }

    #[test]
    fn cutover_plan_keeps_volumes_and_destination_address() {
        let plan = SharedPlan {
            volumes: vec![PlannedVolume {
                volume_id: ResourceId::new("vol-1").unwrap(),
            }],
            dest_address: "10.44.0.12".parse().unwrap(),
            generation: "7".to_string(),
        };
        assert_eq!(plan.volumes.len(), 1);
        assert_eq!(plan.dest_address, "10.44.0.12".parse::<Ipv4Addr>().unwrap());
        assert_eq!(plan.generation, "7");
    }
    #[tokio::test]
    async fn shared_preflight_accepts_a_valid_nfs_migration() {
        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;
        let orchestrator = test_orchestrator(&pool, Some(cidr()));

        let plan = shared_preflight(&orchestrator, &state)
            .await
            .expect("valid shared migration passes preflight");
        assert_eq!(plan.volumes.len(), 1);
        assert_eq!(plan.dest_address, "10.44.0.12".parse::<Ipv4Addr>().unwrap());
    }

    #[tokio::test]
    async fn shared_preflight_requires_a_declared_migration_network() {
        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;
        let orchestrator = test_orchestrator(&pool, None);

        let error = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("no network_cidr must refuse");
        assert!(
            error.to_string().contains("MIGRATION_NETWORK_UNISOLATED"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn shared_preflight_refuses_non_shared_memory() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a", "10.44.0.11", "192.0.2.11").await;
        seed_node(&pool, "node-b", "10.44.0.12", "192.0.2.12").await;
        seed_vm(&pool, "vm-a", "node-a", false, "Running").await;
        seed_volume(&pool, "vol-a", "vm-a", "nfs", "raw", true).await;
        let orchestrator = test_orchestrator(&pool, Some(cidr()));
        let state = migration_state("vm-a");

        let error = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("memory_shared=false must refuse");
        assert!(
            error.to_string().contains("MIGRATION_MEMORY_NOT_SHARED"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn shared_preflight_refuses_local_storage_and_qcow2() {
        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;
        let orchestrator = test_orchestrator(&pool, Some(cidr()));

        sqlx::query("UPDATE volumes SET storage_class = 'local' WHERE volume_id = 'vol-a'")
            .execute(&pool)
            .await
            .expect("degrade class");
        let error = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("local disk must refuse");
        assert!(
            error
                .to_string()
                .contains("MIGRATION_UNSUPPORTED_LOCAL_STORAGE"),
            "{error}"
        );

        sqlx::query(
            "UPDATE volumes SET storage_class = 'nfs', image_type = 'qcow2' WHERE volume_id = 'vol-a'",
        )
        .execute(&pool)
        .await
        .expect("degrade image type");
        let error = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("qcow2 must refuse");
        assert!(
            error.to_string().contains("MIGRATION_UNSUPPORTED_QCOW2"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn shared_preflight_refuses_an_unobserved_or_not_running_vm() {
        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;
        let orchestrator = test_orchestrator(&pool, Some(cidr()));

        sqlx::query("UPDATE vm_observed_state SET runtime_status = 'Paused' WHERE vm_id = 'vm-a'")
            .execute(&pool)
            .await
            .expect("degrade observed state");
        let error = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("a paused VM must refuse");
        assert!(
            error.to_string().contains("MIGRATION_VM_UNHEALTHY"),
            "{error}"
        );

        sqlx::query("DELETE FROM vm_observed_state WHERE vm_id = 'vm-a'")
            .execute(&pool)
            .await
            .expect("remove observed state");
        let error = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("a never-observed VM must refuse");
        assert!(
            error.to_string().contains("MIGRATION_VM_UNHEALTHY"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn shared_preflight_refuses_a_stale_or_missing_destination_endpoint() {
        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;
        let orchestrator = test_orchestrator(&pool, Some(cidr()));

        sqlx::query(
            "UPDATE node_migration_endpoints SET validated_unix_ms = ? WHERE node_id = 'node-b'",
        )
        .bind(chv_common::now_unix_ms() - (MIGRATION_ENDPOINT_STALE_AFTER_MS + 60_000))
        .execute(&pool)
        .await
        .expect("age the endpoint");
        let error = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("a stale endpoint must refuse");
        assert!(
            error.to_string().contains("MIGRATION_NETWORK_UNISOLATED"),
            "{error}"
        );

        sqlx::query("DELETE FROM node_migration_endpoints WHERE node_id = 'node-b'")
            .execute(&pool)
            .await
            .expect("remove endpoint");
        let error = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("a missing endpoint must refuse");
        assert!(
            error.to_string().contains("MIGRATION_NETWORK_UNISOLATED"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn shared_preflight_refuses_an_address_outside_the_cidr() {
        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;
        let orchestrator = test_orchestrator(&pool, Some("10.44.1.0/24".parse().unwrap()));

        let error = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("an address outside the declared segment must refuse");
        assert!(
            error.to_string().contains("MIGRATION_NETWORK_UNISOLATED"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn shared_preflight_refuses_a_management_address_as_the_migration_address() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a", "10.44.0.11", "192.0.2.11").await;
        // Destination advertises its own management address.
        seed_node(&pool, "node-b", "10.44.0.12", "10.44.0.12").await;
        seed_vm(&pool, "vm-a", "node-a", true, "Running").await;
        seed_volume(&pool, "vol-a", "vm-a", "nfs", "raw", true).await;
        let orchestrator = test_orchestrator(&pool, Some(cidr()));
        let state = migration_state("vm-a");

        let error = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("a shared management address must refuse");
        assert!(
            error.to_string().contains("MIGRATION_NETWORK_UNISOLATED"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn shared_preflight_refuses_nat_and_overlay_nics() {
        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;
        let orchestrator = test_orchestrator(&pool, Some(cidr()));
        sqlx::query(
            "INSERT INTO vm_nic_desired_state (nic_id, vm_id, network_id, mac_address, ip_address) \
             VALUES ('nic-a', 'vm-a', 'net-a', '02:00:00:00:00:01', '10.0.0.5')",
        )
        .execute(&pool)
        .await
        .expect("attach nic");
        sqlx::query(
            "INSERT INTO network_desired_state (network_id, desired_generation, nat_enabled) \
             VALUES ('net-a', 1, 1)",
        )
        .execute(&pool)
        .await
        .expect("enable nat");
        let error = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("NAT must refuse");
        assert!(
            error.to_string().contains("MIGRATION_UNSUPPORTED_NAT"),
            "{error}"
        );

        sqlx::query("UPDATE network_desired_state SET nat_enabled = 0 WHERE network_id = 'net-a'")
            .execute(&pool)
            .await
            .expect("disable nat");
        sqlx::query("UPDATE networks SET vni = 42 WHERE network_id = 'net-a'")
            .execute(&pool)
            .await
            .expect("make overlay");
        let error = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("overlay must refuse");
        assert!(
            error.to_string().contains("MIGRATION_UNSUPPORTED_NETWORK"),
            "{error}"
        );
    }

    /// Attach a NIC to `net-a` and declare it an access-mode L2 network.
    async fn seed_access_mode_network(pool: &StorePool, migratable: bool) {
        sqlx::query(
            "INSERT INTO vm_nic_desired_state (nic_id, vm_id, network_id, mac_address, ip_address) \
             VALUES ('nic-a', 'vm-a', 'net-a', '02:00:00:00:00:01', '10.30.0.5')",
        )
        .execute(pool)
        .await
        .expect("attach nic");
        sqlx::query(
            "UPDATE networks SET migratable = ?, vlan_id = 100, uplink_iface = 'eno1', \
             l2_segment_id = 'rack-a/leaf1', mtu = 9000, dhcp_mode = 'external', role = 'tenant' \
             WHERE network_id = 'net-a'",
        )
        .bind(migratable)
        .execute(pool)
        .await
        .expect("declare access-mode network");
    }

    async fn set_uplink_capabilities(pool: &StorePool, node_id: &str, caps: &[&str]) {
        let json = serde_json::to_string(caps).expect("serialize caps");
        sqlx::query("UPDATE node_inventory SET network_capabilities = ? WHERE node_id = ?")
            .bind(json)
            .bind(node_id)
            .execute(pool)
            .await
            .expect("set network capabilities");
    }

    /// ADR-032 §3-§7: a live-migrated VM's NICs must sit on a migratable L2
    /// network whose identity is complete and whose uplink MTU fits on both
    /// hosts. Every missing/wrong fact is a deterministic refusal.
    #[tokio::test]
    async fn a_pre_e03_default_network_refusal_is_actionable() {
        // Upgrade pin (E03 review M4): 0089 gives pre-E03 rows the safe
        // host-local defaults (migratable=0, dhcp_mode='chv'). A VM on such a
        // network could migrate before E03 and cannot after — fail closed, but
        // the refusal must tell the operator how to regain eligibility.
        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;
        let orchestrator = test_orchestrator(&pool, Some(cidr()));
        sqlx::query(
            "INSERT INTO vm_nic_desired_state (nic_id, vm_id, network_id, mac_address, ip_address) \
             VALUES ('nic-a', 'vm-a', 'net-a', '02:00:00:00:00:01', '10.0.0.5')",
        )
        .execute(&pool)
        .await
        .expect("attach nic");

        let err = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("a pre-E03 host-local network must refuse migration");
        let text = err.to_string();
        assert!(text.contains("MIGRATION_UNSUPPORTED_NETWORK"), "{text}");
        assert!(text.contains("not migratable"), "{text}");
        assert!(
            text.contains("uplink_iface") && text.contains("l2_segment_id"),
            "the refusal must name the fields that make the network migratable: {text}"
        );
        assert!(
            text.contains("before E03") || text.contains("host-local"),
            "the refusal must explain the upgrade behavior: {text}"
        );
    }

    #[tokio::test]
    async fn shared_preflight_refuses_incomplete_or_non_migratable_access_networks() {
        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;
        let orchestrator = test_orchestrator(&pool, Some(cidr()));
        seed_access_mode_network(&pool, false).await;

        let err = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("a non-migratable network must refuse");
        assert!(
            err.to_string().contains("MIGRATION_UNSUPPORTED_NETWORK"),
            "{err}"
        );

        sqlx::query("UPDATE networks SET migratable = 1 WHERE network_id = 'net-a'")
            .execute(&pool)
            .await
            .expect("mark migratable");

        // The 0089 triggers make the remaining states unwritable, which is
        // the point: preflight must still refuse them independently. Drop the
        // specific trigger to simulate a legacy/pre-trigger row (or a writer
        // that bypassed the API) and prove defense in depth.
        sqlx::query("DROP TRIGGER IF EXISTS networks_migratable_forbids_chv_dhcp_update")
            .execute(&pool)
            .await
            .expect("drop chv-dhcp trigger for the defense-in-depth case");
        sqlx::query("DROP TRIGGER IF EXISTS networks_segment_forbids_chv_dhcp_update")
            .execute(&pool)
            .await
            .expect("drop segment chv-dhcp trigger for the defense-in-depth case");
        sqlx::query("DROP TRIGGER IF EXISTS networks_migratable_requires_l2_update")
            .execute(&pool)
            .await
            .expect("drop l2-segment trigger for the defense-in-depth case");
        sqlx::query("DROP TRIGGER IF EXISTS networks_vlan_requires_uplink_update")
            .execute(&pool)
            .await
            .expect("drop uplink trigger for the defense-in-depth case");
        // The 0089 identity-immutability trigger is the database backstop the
        // API/nwd boundary normally relies on; this test deliberately mutates
        // identity to prove preflight refuses independently of it.
        sqlx::query("DROP TRIGGER IF EXISTS networks_l2_identity_immutable_update")
            .execute(&pool)
            .await
            .expect("drop identity trigger for the defense-in-depth case");

        // CHV DHCP on a migratable network is a duplicate-server failure.
        sqlx::query("UPDATE networks SET dhcp_mode = 'chv' WHERE network_id = 'net-a'")
            .execute(&pool)
            .await
            .expect("chv dhcp");
        let err = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("CHV DHCP must refuse");
        assert!(err.to_string().contains("duplicate DHCP"), "{err}");
        sqlx::query("UPDATE networks SET dhcp_mode = 'external' WHERE network_id = 'net-a'")
            .execute(&pool)
            .await
            .expect("restore dhcp");

        // A tagged network without an L2 segment cannot prove it is the same
        // broadcast domain on both hosts.
        sqlx::query("UPDATE networks SET l2_segment_id = NULL WHERE network_id = 'net-a'")
            .execute(&pool)
            .await
            .expect("drop segment");
        let err = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("a tagged network with no segment must refuse");
        assert!(err.to_string().contains("l2_segment_id"), "{err}");
        sqlx::query(
            "UPDATE networks SET l2_segment_id = 'rack-a/leaf1' WHERE network_id = 'net-a'",
        )
        .execute(&pool)
        .await
        .expect("restore segment");

        // No uplink means no proven access-mode datapath.
        sqlx::query("UPDATE networks SET uplink_iface = NULL WHERE network_id = 'net-a'")
            .execute(&pool)
            .await
            .expect("drop uplink");
        let err = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("a network with no uplink must refuse");
        assert!(err.to_string().contains("uplink_iface"), "{err}");
        sqlx::query("UPDATE networks SET uplink_iface = 'eno1' WHERE network_id = 'net-a'")
            .execute(&pool)
            .await
            .expect("restore uplink");
    }

    #[tokio::test]
    async fn shared_preflight_requires_matching_declared_uplink_mtus() {
        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;
        let orchestrator = test_orchestrator(&pool, Some(cidr()));
        seed_access_mode_network(&pool, true).await;

        // No advertised MTU on either host: never guessed.
        let err = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("an undeclared uplink MTU must refuse");
        assert!(err.to_string().contains("no declared MTU"), "{err}");

        // Source advertises 9000, destination only 1500.
        set_uplink_capabilities(
            &pool,
            "node-a",
            &["vlan-access", "vlan-uplink:eno1:mtu=9000"],
        )
        .await;
        set_uplink_capabilities(
            &pool,
            "node-b",
            &["vlan-access", "vlan-uplink:eno1:mtu=1500"],
        )
        .await;
        let err = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("differing uplink MTUs must refuse");
        assert!(err.to_string().contains("MTU differs"), "{err}");

        // Both 1500 but the network needs 9000.
        set_uplink_capabilities(&pool, "node-a", &["vlan-uplink:eno1:mtu=1500"]).await;
        let err = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("a network MTU larger than the uplink must refuse");
        assert!(err.to_string().contains("exceeds uplink"), "{err}");

        // Both 9000: the migration is admissible.
        set_uplink_capabilities(&pool, "node-a", &["vlan-uplink:eno1:mtu=9000"]).await;
        set_uplink_capabilities(&pool, "node-b", &["vlan-uplink:eno1:mtu=9000"]).await;
        shared_preflight(&orchestrator, &state)
            .await
            .expect("matching, sufficient uplink MTUs pass preflight");
    }

    #[tokio::test]
    async fn shared_preflight_refuses_a_vm_not_placed_on_the_requested_source() {
        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;
        let orchestrator = test_orchestrator(&pool, Some(cidr()));

        sqlx::query("UPDATE vms SET node_id = 'node-b' WHERE vm_id = 'vm-a'")
            .execute(&pool)
            .await
            .expect("move placement");
        let error = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("a source mismatch must refuse");
        assert!(
            error.to_string().contains("MIGRATION_PRECONDITION_FAILED"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn shared_preflight_refuses_an_attached_volume_with_a_snapshot_in_progress() {
        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;
        let orchestrator = test_orchestrator(&pool, Some(cidr()));

        sqlx::query(
            "UPDATE volume_desired_state SET snapshot_op = 'create' WHERE volume_id = 'vol-a'",
        )
        .execute(&pool)
        .await
        .expect("mark snapshot");
        let error = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("a snapshot in progress must refuse");
        assert!(
            error.to_string().contains("MIGRATION_VM_UNHEALTHY"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn shared_preflight_accepts_a_volume_after_its_snapshot_marker_is_cleared() {
        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;
        let orchestrator = test_orchestrator(&pool, Some(cidr()));

        sqlx::query(
            "UPDATE volume_desired_state \
             SET snapshot_op = 'restore', snapshot_name = 'snap-a', \
                 snapshot_operation_id = 'op-restore-a' \
             WHERE volume_id = 'vol-a'",
        )
        .execute(&pool)
        .await
        .expect("mark an in-flight restore");
        shared_preflight(&orchestrator, &state)
            .await
            .expect_err("a non-NULL snapshot marker still refuses preflight");

        // The exact store clear the orchestrator's terminal arms call (#988):
        // fenced on the owning operation id (#993/#996).
        let cleared = chv_controlplane_store::OperationRepository::new(pool.clone())
            .clear_volume_snapshot_intent("RestoreVolume", "vol-a", "op-restore-a", Some("snap-a"))
            .await
            .expect("clear the restore marker");
        assert!(cleared, "the operation-owned marker must be cleared");

        shared_preflight(&orchestrator, &state)
            .await
            .expect("a terminal restore's cleared marker must allow the migration");
    }

    #[tokio::test]
    async fn handoff_tickets_are_committed_once_and_released_on_abandonment() {
        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;
        let orchestrator = test_orchestrator(&pool, Some(cidr()));
        let plan = shared_preflight(&orchestrator, &state)
            .await
            .expect("preflight");
        let lease_repo = VolumeLeaseRepository::new(pool.clone());
        let source = NodeId::new("node-a").unwrap();
        let _dest = NodeId::new("node-b").unwrap();
        let volume = ResourceId::new("vol-a").unwrap();

        let source_lease = lease_repo
            .acquire(
                &volume,
                &source,
                &state.operation_id,
                LeasePurpose::Write,
                chv_common::now_unix_ms(),
            )
            .await
            .expect("source write lease");
        assert_eq!(source_lease.owner_node_id, source);

        let prepared = prepare_handoff_tickets(&orchestrator, &state, &plan.volumes)
            .await
            .expect("ticket commit");
        assert_eq!(prepared.len(), 1);
        assert_eq!(
            prepared[0].handoff_epoch,
            source_lease.epoch + 1,
            "the ticket grants exactly E+1"
        );
        let live = lease_repo.get(&volume).await.unwrap().unwrap();
        assert_eq!(
            live.state,
            chv_controlplane_store::LeaseState::HandoffPrepared
        );
        assert_eq!(
            live.owner_node_id, source,
            "the source keeps authority at E"
        );

        // A second destination cannot win the same ticket.
        let other = NodeId::new("node-c").unwrap();
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-c', 'c', 'c')",
        )
        .execute(&pool)
        .await
        .expect("insert third node");
        let refused = lease_repo
            .acquire(
                &volume,
                &other,
                "op-other",
                LeasePurpose::HandoffPrepare,
                chv_common::now_unix_ms(),
            )
            .await;
        assert!(
            matches!(
                refused,
                Err(chv_controlplane_store::VolumeLeaseError::Held { .. })
            ),
            "a third node must not get a prepared ticket: {refused:?}"
        );

        // Review H4: a reap belonging to another attempt to the same
        // destination must never release this live ticket.
        release_stale_handoff_tickets(&pool, &state.vm_id, "node-b", "op-other-attempt").await;
        let live = lease_repo.get(&volume).await.unwrap().unwrap();
        assert_eq!(
            live.state,
            chv_controlplane_store::LeaseState::HandoffPrepared,
            "a different operation's cleanup must not release a live ticket"
        );

        // Crash/reap cleanup releases exactly the abandoned ticket.
        release_stale_handoff_tickets(&pool, &state.vm_id, "node-b", &state.operation_id).await;
        let live = lease_repo.get(&volume).await.unwrap().unwrap();
        assert_eq!(
            live.state,
            chv_controlplane_store::LeaseState::Held,
            "the source remains the writer"
        );
        assert!(
            live.handoff_destination_node_id.is_none(),
            "the abandoned ticket is no longer live"
        );
        assert_eq!(live.owner_node_id, source);
        assert_eq!(live.epoch, source_lease.epoch);
    }

    /// D-CL2 hard rule 7: a control plane that dies after cutover must finish
    /// activation and placement forward. The destination already holds the
    /// writer role, so rolling back or parking the row would strand it.
    #[tokio::test]
    async fn forward_recovery_completes_a_post_cutover_shared_migration() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a", "10.44.0.11", "192.0.2.11").await;
        seed_node(&pool, "node-b", "10.44.0.12", "192.0.2.12").await;
        seed_vm(&pool, "vm-a", "node-a", true, "Running").await;
        seed_volume(&pool, "vol-a", "vm-a", "nfs", "raw", true).await;

        let operation_id = "op-fwd";
        let migration_id = "mig-fwd";
        let source = NodeId::new("node-a").unwrap();
        let dest = NodeId::new("node-b").unwrap();
        let volume = ResourceId::new("vol-a").unwrap();
        let repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
        repo.acquire(
            &volume,
            &source,
            operation_id,
            LeasePurpose::Write,
            chv_common::now_unix_ms(),
        )
        .await
        .expect("source lease");
        let tickets = repo
            .prepare_handoff_batch(
                std::slice::from_ref(&volume),
                &dest,
                operation_id,
                chv_common::now_unix_ms(),
            )
            .await
            .expect("prepare handoff tickets");
        let epoch = tickets[0].handoff_epoch.expect("handoff epoch");

        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_at)
               VALUES (?, 'idem-fwd', 'vm', 'vm-a', 'MigrateVm', 'Running',
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .bind(operation_id)
        .execute(&pool)
        .await
        .expect("insert operation");
        sqlx::query(
            r#"INSERT INTO migrations
                   (migration_id, operation_id, vm_id, source_node_id,
                    destination_node_id, phase, mode, started_at, updated_at,
                    send_invoked_at, cutover_at)
               VALUES (?, ?, 'vm-a', 'node-a', 'node-b', 'Cutover',
                       'shared_storage_memory',
                       strftime('%Y-%m-%dT%H:%M:%SZ','now','-60 seconds'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .bind(migration_id)
        .bind(operation_id)
        .execute(&pool)
        .await
        .expect("insert migration row");

        // The destination is alive: it promotes the activated grant to `held`
        // on its next write acquire, exactly as the agent does in production.
        let promotion = {
            let repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
            let volume = volume.clone();
            let dest = dest.clone();
            tokio::spawn(async move {
                for _ in 0..2_000 {
                    if let Ok(Some(lease)) = repo.get(&volume).await {
                        if lease.owner_node_id == dest
                            && lease.epoch == epoch
                            && lease.state == chv_controlplane_store::LeaseState::HandoffActive
                        {
                            let _ = repo
                                .acquire(
                                    &volume,
                                    &dest,
                                    "op-dest-alive",
                                    LeasePurpose::Write,
                                    chv_common::now_unix_ms(),
                                )
                                .await;
                            return;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
        };

        let row = MigrationRepository::new(pool.clone())
            .get(migration_id)
            .await
            .expect("read migration row")
            .expect("migration row exists");
        let outcome = forward_recover_post_cutover(&pool, &row)
            .await
            .expect("forward recovery runs");
        match outcome {
            ForwardRecovery::Completed => {}
            ForwardRecovery::Refused(reason) => panic!("forward recovery refused: {reason}"),
        }
        promotion.abort();

        let lease = repo.get(&volume).await.unwrap().unwrap();
        assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
        assert_eq!(lease.owner_node_id, dest);
        assert_eq!(lease.epoch, epoch);

        let phase: String =
            sqlx::query_scalar("SELECT phase FROM migrations WHERE migration_id = ?")
                .bind(migration_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(phase, "Completed");

        let (vm_node, target_node): (String, String) = sqlx::query_as(
            "SELECT v.node_id, vds.target_node_id FROM vms v \
             JOIN vm_desired_state vds ON vds.vm_id = v.vm_id WHERE v.vm_id = 'vm-a'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(vm_node, "node-b");
        assert_eq!(target_node, "node-b");

        let status: String =
            sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
                .bind(operation_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "Succeeded");
    }

    /// Forward recovery never guesses: without a live ticket owned by the
    /// interrupted operation it refuses so the caller records
    /// `NeedsAttention` instead of completing placement.
    #[tokio::test]
    async fn forward_recovery_refuses_without_a_live_ticket() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a", "10.44.0.11", "192.0.2.11").await;
        seed_node(&pool, "node-b", "10.44.0.12", "192.0.2.12").await;
        seed_vm(&pool, "vm-a", "node-a", true, "Running").await;
        seed_volume(&pool, "vol-a", "vm-a", "nfs", "raw", true).await;
        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_at)
               VALUES ('op-fwd', 'idem-fwd-refuse', 'vm', 'vm-a', 'MigrateVm',
                       'Running', strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .execute(&pool)
        .await
        .expect("insert operation");
        sqlx::query(
            r#"INSERT INTO migrations
                   (migration_id, operation_id, vm_id, source_node_id,
                    destination_node_id, phase, mode, send_invoked_at)
               VALUES ('mig-fwd', 'op-fwd', 'vm-a', 'node-a', 'node-b',
                       'Activating', 'shared_storage_memory',
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .execute(&pool)
        .await
        .expect("insert migration row");

        let row = MigrationRepository::new(pool.clone())
            .get("mig-fwd")
            .await
            .unwrap()
            .unwrap();
        match forward_recover_post_cutover(&pool, &row)
            .await
            .expect("forward recovery runs")
        {
            ForwardRecovery::Refused(reason) => {
                assert!(reason.contains("MIGRATION_ACTIVATION_FAILED"), "{reason}");
            }
            ForwardRecovery::Completed => panic!("must not complete without a ticket"),
        }
        let phase: String =
            sqlx::query_scalar("SELECT phase FROM migrations WHERE migration_id = 'mig-fwd'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            phase, "Activating",
            "forward recovery must not write a phase"
        );
    }

    /// Review follow-up: a ticket release that fails during a rollback leaves
    /// a `handoff_prepared` row whose owning migration is already terminal.
    /// Nothing rescans that migration, and the ticket never expires (the
    /// source keeps renewing), so the orphan sweep is the only reclaim path.
    /// It must never touch a live attempt's ticket.
    #[tokio::test]
    async fn orphan_sweep_releases_only_terminal_migrations_tickets() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a", "10.44.0.11", "192.0.2.11").await;
        seed_node(&pool, "node-b", "10.44.0.12", "192.0.2.12").await;
        seed_vm(&pool, "vm-a", "node-a", true, "Running").await;
        seed_volume(&pool, "vol-orphan", "vm-a", "nfs", "raw", true).await;
        seed_volume(&pool, "vol-live", "vm-a", "nfs", "raw", true).await;

        let source = NodeId::new("node-a").unwrap();
        let dest = NodeId::new("node-b").unwrap();
        let repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
        for (operation_id, volume_id) in [("op-orphan", "vol-orphan"), ("op-live", "vol-live")] {
            let volume = ResourceId::new(volume_id).unwrap();
            repo.acquire(
                &volume,
                &source,
                operation_id,
                LeasePurpose::Write,
                chv_common::now_unix_ms(),
            )
            .await
            .expect("source lease");
            repo.prepare_handoff_batch(&[volume], &dest, operation_id, chv_common::now_unix_ms())
                .await
                .expect("prepare ticket");
        }

        for (operation_id, phase) in [("op-orphan", "RolledBack"), ("op-live", "Prepared")] {
            sqlx::query(
                r#"INSERT INTO operations
                       (operation_id, idempotency_key, resource_kind, resource_id,
                        operation_type, status, requested_at)
                   VALUES (?, ?, 'vm', 'vm-a', 'MigrateVm', 'Running',
                           strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
            )
            .bind(operation_id)
            .bind(format!("idem-{operation_id}"))
            .execute(&pool)
            .await
            .expect("insert operation");
            sqlx::query(
                r#"INSERT INTO migrations
                       (migration_id, operation_id, vm_id, source_node_id,
                        destination_node_id, phase, mode)
                   VALUES (?, ?, 'vm-a', 'node-a', 'node-b', ?,
                           'shared_storage_memory')"#,
            )
            .bind(format!("mig-{operation_id}"))
            .bind(operation_id)
            .bind(phase)
            .execute(&pool)
            .await
            .expect("insert migration");
        }

        // A replay can leave a second migration row for the same operation id
        // (one terminal, one live). The live row must protect the ticket, so
        // the sweep asks "is any row for this operation non-terminal?" rather
        // than joining to a single row.
        sqlx::query(
            r#"INSERT INTO migrations
                   (migration_id, operation_id, vm_id, source_node_id,
                    destination_node_id, phase, mode)
               VALUES ('mig-op-live-earlier', 'op-live', 'vm-a', 'node-a',
                       'node-b', 'RolledBack', 'shared_storage_memory')"#,
        )
        .execute(&pool)
        .await
        .expect("insert terminal predecessor row");

        let released = release_orphaned_handoff_tickets(&pool).await;
        assert_eq!(released, 1, "exactly the orphaned ticket is released");
        let orphan = repo
            .get(&ResourceId::new("vol-orphan").unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(orphan.state, chv_controlplane_store::LeaseState::Held);
        assert!(orphan.handoff_destination_node_id.is_none());

        let live = repo
            .get(&ResourceId::new("vol-live").unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            live.state,
            chv_controlplane_store::LeaseState::HandoffPrepared,
            "a live attempt's ticket must never be swept"
        );
        assert_eq!(live.handoff_destination_node_id, Some(dest));
    }

    /// Review finding: activation commits `owner=destination` at `E+1` and
    /// consumes the ticket fields on the same row. If the CP dies right after
    /// that commit, restart recovery must still prove the grant: the retained
    /// `handoff_operation_id` links the row back to the operation, and the live
    /// owner/epoch are the activated epoch. Treating it as a missing ticket
    /// would terminalise a completed cutover as `NeedsAttention`.
    #[tokio::test]
    async fn forward_recovery_completes_when_activation_committed_before_the_crash() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a", "10.44.0.11", "192.0.2.11").await;
        seed_node(&pool, "node-b", "10.44.0.12", "192.0.2.12").await;
        seed_vm(&pool, "vm-a", "node-a", true, "Running").await;
        seed_volume(&pool, "vol-a", "vm-a", "nfs", "raw", true).await;

        let operation_id = "op-fwd-activated";
        let source = NodeId::new("node-a").unwrap();
        let dest = NodeId::new("node-b").unwrap();
        let volume = ResourceId::new("vol-a").unwrap();
        let repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
        repo.acquire(
            &volume,
            &source,
            operation_id,
            LeasePurpose::Write,
            chv_common::now_unix_ms(),
        )
        .await
        .expect("source lease");
        let tickets = repo
            .prepare_handoff_batch(
                std::slice::from_ref(&volume),
                &dest,
                operation_id,
                chv_common::now_unix_ms(),
            )
            .await
            .expect("prepare handoff ticket");
        let epoch = tickets[0].handoff_epoch.expect("handoff epoch");
        // The pre-crash state machine did exactly this, then died before
        // `complete_migration_atomically`.
        let activated = repo
            .activate(&volume, &dest, epoch, true, chv_common::now_unix_ms())
            .await
            .expect("activation commits");
        assert_eq!(
            activated.owner_node_id, dest,
            "activation names the destination"
        );
        assert_eq!(
            repo.get(&volume)
                .await
                .unwrap()
                .unwrap()
                .handoff_operation_id
                .as_deref(),
            Some(operation_id),
            "the provenance survives activation for restart recovery"
        );

        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_at)
               VALUES (?, 'idem-fwd-activated', 'vm', 'vm-a', 'MigrateVm', 'Running',
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .bind(operation_id)
        .execute(&pool)
        .await
        .expect("insert operation");
        sqlx::query(
            r#"INSERT INTO migrations
                   (migration_id, operation_id, vm_id, source_node_id,
                    destination_node_id, phase, mode, send_invoked_at, cutover_at)
               VALUES ('mig-fwd-activated', ?, 'vm-a', 'node-a', 'node-b',
                       'Activating', 'shared_storage_memory',
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .bind(operation_id)
        .execute(&pool)
        .await
        .expect("insert migration row");

        // The destination promotes the activated grant on its next write
        // acquire; forward recovery waits for that durable state.
        repo.acquire(
            &volume,
            &dest,
            "op-dest-alive",
            LeasePurpose::Write,
            chv_common::now_unix_ms(),
        )
        .await
        .expect("destination promotes the activated grant");

        let row = MigrationRepository::new(pool.clone())
            .get("mig-fwd-activated")
            .await
            .expect("read migration row")
            .expect("migration row exists");
        match forward_recover_post_cutover(&pool, &row)
            .await
            .expect("forward recovery runs")
        {
            ForwardRecovery::Completed => {}
            ForwardRecovery::Refused(reason) => panic!("forward recovery refused: {reason}"),
        }
        let lease = repo.get(&volume).await.unwrap().unwrap();
        assert_eq!(lease.owner_node_id, dest);
        assert_eq!(lease.epoch, epoch);
        assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
        let phase: String = sqlx::query_scalar(
            "SELECT phase FROM migrations WHERE migration_id = 'mig-fwd-activated'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(phase, "Completed");
    }

    /// E09-lab regression: enrollment does not write `node_desired_state`,
    /// and every read path renders the missing row as the implicit
    /// `TenantReady` default. Treating it as a refusal made a freshly
    /// enrolled destination permanently ineligible for migration while the
    /// UI said it was schedulable.
    /// Review H2: the destination's ack is agent-controlled input. It may
    /// name only the preflight-approved migration address and a receiver
    /// port from the contract range.
    #[test]
    fn receiver_url_must_match_the_approved_migration_endpoint() {
        let plan = SharedPlan {
            volumes: Vec::new(),
            dest_address: "10.44.0.12".parse().unwrap(),
            generation: "7".to_string(),
        };
        validate_receiver_url(&plan, "tcp://10.44.0.12:49152")
            .expect("the approved endpoint must be accepted");
        validate_receiver_url(&plan, "tcp://10.44.0.12:49200")
            .expect("the range end must be accepted");

        for bad in [
            "tcp://10.44.0.99:49152",      // different host
            "tcp://0.0.0.0:49152",         // wildcard
            "tcp://10.44.0.12:22",         // outside the receiver range
            "tcp://10.44.0.12:+49152",     // non-canonical port spelling
            "tcp://10.44.0.12:049152",     // leading-zero port spelling
            "tcp://10.44.0.12",            // no port
            "tcp://10.44.0.12:49152/x",    // path
            "tcp://user@10.44.0.12:49152", // userinfo
            "tcp:10.44.0.12:49152",        // not the canonical scheme
            "http://10.44.0.12:49152",     // wrong scheme
            "tcp://localhost:49152",       // host name
            "tcp://255.255.255.255:49152", // broadcast
            "tcp://169.254.44.12:49152",   // link-local
        ] {
            let err =
                validate_receiver_url(&plan, bad).expect_err(&format!("{bad} must be refused"));
            assert!(
                matches!(err, ChvError::Precondition { .. }),
                "{bad}: unexpected error {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn destination_without_desired_state_is_implicitly_tenant_ready() {
        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;

        let has_desired_state: Option<(String,)> =
            sqlx::query_as("SELECT node_id FROM node_desired_state WHERE node_id = 'node-b'")
                .fetch_optional(&pool)
                .await
                .expect("query node desired state");
        assert!(
            has_desired_state.is_none(),
            "the fixture must exercise the missing-row path"
        );

        crate::migration::validate_preconditions(&pool, &state)
            .await
            .expect("a missing desired-state row must default to TenantReady");
    }

    /// Contract §5.1 (`MIGRATION_ANTI_AFFINITY`, ADR-033 §4 check 14):
    /// migrating onto a node that already runs another member of the VM's
    /// anti-affinity group is refused before any side effect. The placement
    /// commit is atomic with `Completed` and does not re-check the group, so
    /// without this the violation would only surface after the guest moved.
    #[tokio::test]
    async fn preflight_refuses_an_anti_affinity_violation_on_the_destination() {
        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;
        crate::migration::validate_preconditions(&pool, &state)
            .await
            .expect("a VM in no group is admitted");

        sqlx::query("INSERT INTO anti_affinity_groups (group_id, name) VALUES ('web', 'web')")
            .execute(&pool)
            .await
            .expect("insert anti-affinity group");
        // The other member is already placed on the destination.
        seed_vm(&pool, "vm-b", "node-b", true, "Running").await;
        for vm in ["vm-a", "vm-b"] {
            sqlx::query("INSERT INTO anti_affinity_members (vm_id, group_id) VALUES (?, 'web')")
                .bind(vm)
                .execute(&pool)
                .await
                .expect("insert group member");
        }

        let error = crate::migration::validate_preconditions(&pool, &state)
            .await
            .expect_err("a same-group member on the destination must refuse");
        assert!(
            error.to_string().contains("MIGRATION_ANTI_AFFINITY"),
            "{error}"
        );
        assert!(
            matches!(error, ChvError::Precondition { .. }),
            "a preflight refusal is FAILED_PRECONDITION/409"
        );
    }

    /// The same-group member may still be at its source when both admissions
    /// run. A non-terminal migration *to* this destination reserves it, so the
    /// two cannot both cut over into a group violation.
    #[tokio::test]
    async fn preflight_refuses_an_anti_affinity_member_already_migrating_here() {
        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;
        sqlx::query("INSERT INTO anti_affinity_groups (group_id, name) VALUES ('web', 'web')")
            .execute(&pool)
            .await
            .expect("insert anti-affinity group");
        // `vm-b` is still placed on its own source node, not the destination.
        seed_node(&pool, "node-c", "10.44.0.13", "192.0.2.13").await;
        seed_vm(&pool, "vm-b", "node-c", true, "Running").await;
        for vm in ["vm-a", "vm-b"] {
            sqlx::query("INSERT INTO anti_affinity_members (vm_id, group_id) VALUES (?, 'web')")
                .bind(vm)
                .execute(&pool)
                .await
                .expect("insert group member");
        }
        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_at)
               VALUES ('op-vm-b', 'idem-op-vm-b', 'vm', 'vm-b',
                       'MigrateVm', 'Running', strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .execute(&pool)
        .await
        .expect("insert in-flight operation");
        sqlx::query(
            r#"INSERT INTO migrations
                   (migration_id, operation_id, vm_id, source_node_id,
                    destination_node_id, phase, started_at, updated_at)
               VALUES ('mig-vm-b', 'op-vm-b', 'vm-b', 'node-c', 'node-b',
                       'Prepared', strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .execute(&pool)
        .await
        .expect("insert in-flight migration");

        let error = crate::migration::validate_preconditions(&pool, &state)
            .await
            .expect_err("an in-flight same-group migration to the destination must refuse");
        assert!(
            error.to_string().contains("MIGRATION_ANTI_AFFINITY"),
            "{error}"
        );
    }

    /// Contract §3.3/§4.5: identical absolute paths and export identity on both
    /// hosts. A different export would let the destination resume against a
    /// different backing file.
    #[tokio::test]
    async fn shared_preflight_refuses_a_different_destination_export() {
        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;
        shared_preflight(&test_orchestrator(&pool, Some(cidr())), &state)
            .await
            .expect("matching exports are admitted");

        sqlx::query(
            "UPDATE node_nfs_mounts SET fsid = '00000000000000ff' WHERE node_id = 'node-b'",
        )
        .execute(&pool)
        .await
        .expect("diverge the destination export");
        let error = shared_preflight(&test_orchestrator(&pool, Some(cidr())), &state)
            .await
            .expect_err("a different export identity must refuse");
        assert!(
            error.to_string().contains("MIGRATION_DEST_PATH_MISMATCH"),
            "{error}"
        );

        sqlx::query(
            "UPDATE node_nfs_mounts SET fsid = '00000000000000ab', \
             mount_path = '/mnt/elsewhere' WHERE node_id = 'node-b'",
        )
        .execute(&pool)
        .await
        .expect("diverge the destination path");
        let error = shared_preflight(&test_orchestrator(&pool, Some(cidr())), &state)
            .await
            .expect_err("a different absolute path must refuse");
        assert!(
            error.to_string().contains("MIGRATION_DEST_PATH_MISMATCH"),
            "{error}"
        );
    }

    /// Check 12: a Running report is only evidence about *this* source while it
    /// is attributed and fresh (D-CL3: inventory is stale after 45 s).
    #[tokio::test]
    async fn shared_preflight_refuses_unattributed_or_stale_running_reports() {
        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;

        sqlx::query("UPDATE vm_observed_state SET node_id = NULL WHERE vm_id = 'vm-a'")
            .execute(&pool)
            .await
            .expect("drop node attribution");
        let error = shared_preflight(&test_orchestrator(&pool, Some(cidr())), &state)
            .await
            .expect_err("an unattributed Running report must refuse");
        assert!(
            error.to_string().contains("MIGRATION_VM_UNHEALTHY"),
            "{error}"
        );

        sqlx::query(
            "UPDATE vm_observed_state SET node_id = 'node-a', \
             observed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now','-10 minutes') \
             WHERE vm_id = 'vm-a'",
        )
        .execute(&pool)
        .await
        .expect("age the observation");
        let error = shared_preflight(&test_orchestrator(&pool, Some(cidr())), &state)
            .await
            .expect_err("a stale Running report must refuse");
        assert!(
            error.to_string().contains("MIGRATION_VM_UNHEALTHY"),
            "{error}"
        );
    }

    /// Contract §4 rule 3: at most one non-terminal migration per VM, enforced
    /// by the store rather than by a check-then-act handler query (review H5).
    #[tokio::test]
    async fn one_non_terminal_migration_per_vm_is_store_enforced() {
        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;
        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_at)
               VALUES ('op-shared-test', 'idem-op-shared-test', 'vm', 'vm-a',
                       'MigrateVm', 'Running', strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"#,
        )
        .execute(&pool)
        .await
        .expect("insert parent operation");

        crate::migration::create_migration_record(&pool, &state)
            .await
            .expect("first attempt is admitted");

        let mut second = state.clone();
        second.migration_id = "mig-second".to_string();
        let refused = crate::migration::create_migration_record(&pool, &second)
            .await
            .expect_err("a second non-terminal row must be refused");
        assert!(
            matches!(refused, ChvError::Conflict { .. }),
            "unexpected refusal {refused:?}"
        );
        assert!(
            refused.to_string().contains("MIGRATION_IN_PROGRESS"),
            "{refused}"
        );

        sqlx::query("UPDATE migrations SET phase = 'RolledBack' WHERE migration_id = ?")
            .bind(&state.migration_id)
            .execute(&pool)
            .await
            .expect("terminalise the first attempt");
        crate::migration::create_migration_record(&pool, &second)
            .await
            .expect("a terminal row no longer blocks admission");
    }

    /// A re-dispatched `MigrateVm` must never restart a migration that may
    /// already have invoked the source send. Only a rollback-terminalised
    /// pre-send row may be replaced by the retry.
    #[tokio::test]
    async fn migration_retry_disposition_separates_pre_send_from_post_send() {
        use crate::migration::{migration_retry_disposition, MigrationRetryDisposition};

        let pool = create_test_pool().await;
        let _ = seed_valid_migration(&pool).await;
        // `migrations.operation_id` is a foreign key; every seeded row shares
        // the fixture operation from `migration_state`.
        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_at)
               VALUES ('op-shared-test', 'idem-op-shared-test', 'vm', 'vm-a',
                       'MigrateVm', 'Running', strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"#,
        )
        .execute(&pool)
        .await
        .expect("insert parent operation");

        assert_eq!(
            migration_retry_disposition(&pool, "mig-absent")
                .await
                .unwrap(),
            MigrationRetryDisposition::RestartPreSend,
            "no row yet: a fresh attempt is safe"
        );

        async fn seed_row(
            pool: &chv_controlplane_store::StorePool,
            migration_id: &str,
            phase: &str,
            send_invoked_at: Option<&str>,
        ) {
            let mut state = migration_state("vm-a");
            state.migration_id = migration_id.to_string();
            crate::migration::create_migration_record(pool, &state)
                .await
                .expect("journal migration row");
            sqlx::query(
                "UPDATE migrations SET phase = ?, send_invoked_at = ? WHERE migration_id = ?",
            )
            .bind(phase)
            .bind(send_invoked_at)
            .bind(migration_id)
            .execute(pool)
            .await
            .expect("set migration row state");
        }

        seed_row(&pool, "mig-rolled-back", "RolledBack", None).await;
        assert_eq!(
            migration_retry_disposition(&pool, "mig-rolled-back")
                .await
                .unwrap(),
            MigrationRetryDisposition::RestartPreSend
        );

        seed_row(&pool, "mig-failed-pre-send", "Failed", None).await;
        assert_eq!(
            migration_retry_disposition(&pool, "mig-failed-pre-send")
                .await
                .unwrap(),
            MigrationRetryDisposition::RestartPreSend
        );

        // A deterministic admission refusal is terminal even without the send
        // marker: the same request cannot change the answer, so the dispatcher
        // must not retry it (contract §5.2/§6.4).
        sqlx::query(
            "UPDATE operations SET error_code = 'MIGRATION_ANTI_AFFINITY' \
             WHERE operation_id = 'op-shared-test'",
        )
        .execute(&pool)
        .await
        .expect("record the refusal code");
        assert_eq!(
            migration_retry_disposition(&pool, "mig-failed-pre-send")
                .await
                .unwrap(),
            MigrationRetryDisposition::Terminal
        );
        sqlx::query(
            "UPDATE operations SET error_code = NULL WHERE operation_id = 'op-shared-test'",
        )
        .execute(&pool)
        .await
        .expect("clear the refusal code");

        seed_row(&pool, "mig-needs-attention", "NeedsAttention", None).await;
        assert_eq!(
            migration_retry_disposition(&pool, "mig-needs-attention")
                .await
                .unwrap(),
            MigrationRetryDisposition::Terminal
        );

        seed_row(
            &pool,
            "mig-sent",
            "Transferring",
            Some("2026-01-01T00:00:00Z"),
        )
        .await;
        assert_eq!(
            migration_retry_disposition(&pool, "mig-sent")
                .await
                .unwrap(),
            MigrationRetryDisposition::Terminal,
            "the send marker alone makes the row terminal"
        );
        // H5: one non-terminal row per VM is a store invariant, so finish the
        // sent row before journaling another attempt for the same VM.
        sqlx::query("UPDATE migrations SET phase = 'Completed' WHERE migration_id = 'mig-sent'")
            .execute(&pool)
            .await
            .expect("terminalise the sent row");

        seed_row(&pool, "mig-in-flight", "Prepared", None).await;
        assert_eq!(
            migration_retry_disposition(&pool, "mig-in-flight")
                .await
                .unwrap(),
            MigrationRetryDisposition::InFlight,
            "recovery or the reaper owns a non-terminal pre-send row"
        );
    }
}
