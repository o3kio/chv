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
use crate::migration_boot_identity::{
    load_required_boot_architecture, BootArchitectureRequirement,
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
/// l2_segment_id, vlan_id, uplink_iface, role)`.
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
    String,
);

/// A volume the shared path will hand off.
#[derive(Debug, Clone)]
pub(crate) struct PlannedVolume {
    pub(crate) volume_id: ResourceId,
}

/// Everything preflight proved and the transfer needs.
#[derive(Debug)]
pub(crate) struct SharedPlan {
    pub(crate) volumes: Vec<PlannedVolume>,
    /// The destination's advertised migration address (inside the CP's
    /// `[migration] network_cidr`).
    pub(crate) dest_address: Ipv4Addr,
    pub(crate) generation: String,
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

/// Map a destination node/Core admission refusal onto the shared-migration
/// contract vocabulary; other dispatch errors stay `MIGRATION_DEST_UNREACHABLE`.
fn destination_dispatch_error(error: &ChvError, context: &str) -> ChvError {
    if let ChvError::Precondition { code, reason } = error {
        if let Some(mapped) = crate::hugepage::map_node_hugepage_refusal_code(code) {
            return refusal(mapped, reason.clone());
        }
    }
    ChvError::BackendUnavailable {
        backend: "agent".to_string(),
        reason: format!("MIGRATION_DEST_UNREACHABLE: {context}: {error}"),
    }
}

fn destination_ack_refusal_code(raw_code: &str) -> String {
    let token = raw_code.split_whitespace().next().unwrap_or("");
    crate::hugepage::map_node_hugepage_refusal_code(token)
        .map(str::to_owned)
        .or_else(|| {
            (token.starts_with("MIGRATION_") && token.len() > "MIGRATION_".len())
                .then(|| token.to_owned())
        })
        .unwrap_or_else(|| "MIGRATION_DEST_UNREACHABLE".to_owned())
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
    match dest_client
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
        Ok(ack) => {
            if let Some(meta) = ack.result.as_ref() {
                if meta
                    .status
                    .eq_ignore_ascii_case(chv_common::ACK_STATUS_FAILED)
                {
                    let code = destination_ack_refusal_code(&meta.error_code);
                    let reason = format!(
                        "destination standby create refused: {} {}",
                        meta.error_code, meta.human_summary
                    );
                    rollback_before_send(
                        orchestrator,
                        state,
                        &prepared,
                        Some(&mut dest_client),
                        &reason,
                    )
                    .await;
                    return Err(refusal(&code, reason));
                }
            }
        }
        Err(e) => {
            let mapped = destination_dispatch_error(&e, "standby create failed");
            rollback_before_send(
                orchestrator,
                state,
                &prepared,
                Some(&mut dest_client),
                &format!("destination standby create dispatch failed: {e}"),
            )
            .await;
            return Err(mapped);
        }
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
    if let Err(e) = orchestrator
        .migration_tls_policy()
        .apply_tcp_tls_config(&mut dest_dispatch_config)
    {
        rollback_before_send(
            orchestrator,
            state,
            &prepared,
            Some(&mut dest_client),
            &format!("migration TLS dispatch config refused: {e}"),
        )
        .await;
        return Err(e);
    }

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
            let mapped =
                destination_dispatch_error(&e, "destination receive-migration dispatch failed");
            rollback_before_send(
                orchestrator,
                state,
                &prepared,
                Some(&mut dest_client),
                &format!("destination receive-migration dispatch failed: {e}"),
            )
            .await;
            return Err(mapped);
        }
    };
    if let Some(meta) = dest_ack.result.as_ref() {
        if meta
            .status
            .eq_ignore_ascii_case(chv_common::ACK_STATUS_FAILED)
        {
            let code = destination_ack_refusal_code(&meta.error_code);
            let reason = format!(
                "destination receive-migration refused: {} {}",
                meta.error_code, meta.human_summary
            );
            rollback_before_send(
                orchestrator,
                state,
                &prepared,
                Some(&mut dest_client),
                &reason,
            )
            .await;
            return Err(refusal(&code, reason));
        }
    }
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

    let mut source_dispatch_config = state.config.to_proto();
    source_dispatch_config.pause_first = false;
    source_dispatch_config.volume_authorizations = Vec::new();
    source_dispatch_config.allow_insecure_unauthenticated = false;
    source_dispatch_config.receiver_url = receiver_url.clone();
    if let Err(e) = orchestrator
        .migration_tls_policy()
        .apply_dispatch_config(&mut source_dispatch_config, &receiver_url)
    {
        rollback_before_send(
            orchestrator,
            state,
            &prepared,
            Some(&mut dest_client),
            &format!("migration TLS dispatch config refused: {e}"),
        )
        .await;
        return Err(e);
    }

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
    if let Err(e) = wait_for_destination_promotion(pool, None, &dest_node, &prepared).await {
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
    let mut uniform_epoch: Option<u64> = None;
    let mut invalid_reason: Option<String> = None;
    for lease in leases {
        let Some(handoff_epoch) = lease.handoff_epoch.filter(|epoch| *epoch > 0) else {
            invalid_reason = Some(format!(
                "volume {} prepared without a positive handoff epoch",
                lease.volume_id
            ));
            break;
        };
        if lease.state != chv_controlplane_store::LeaseState::HandoffPrepared
            || lease.handoff_operation_id.as_deref() != Some(state.operation_id.as_str())
        {
            invalid_reason = Some(format!(
                "volume {} ticket is not owned by operation {}",
                lease.volume_id, state.operation_id
            ));
            break;
        }
        match uniform_epoch {
            Some(expected) if expected != handoff_epoch => {
                invalid_reason = Some(format!(
                    "mixed handoff epochs (expected {expected}, volume {} prepared at {handoff_epoch})",
                    lease.volume_id
                ));
                break;
            }
            Some(_) => {}
            None => uniform_epoch = Some(handoff_epoch),
        }
        prepared.push(PreparedTicket {
            volume_id: lease.volume_id,
            handoff_epoch,
        });
    }
    if let Some(reason) = invalid_reason {
        // Defensive post-commit check: the store enforces one uniform epoch
        // transactionally, but if a future drift ever violates it no ticket
        // may leak past this point. Release only this operation's tickets.
        let _ = repo
            .release_prepared_handoffs(&state.operation_id, now_ms(), "mixed handoff epoch")
            .await;
        return Err(refusal(
            "MIGRATION_LEASE_CONFLICT",
            format!("cannot commit one uniform E+1 for every volume: {reason}"),
        ));
    }
    Ok(prepared)
}

/// `(vms.node_id, hv_memory_shared, hv_memory_hugepages,
/// hv_memory_hugepage_size_bytes, desired_power_state)`.
type VmMigrationSettings = (
    Option<String>,
    Option<bool>,
    Option<bool>,
    Option<i64>,
    Option<String>,
);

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
    let deadline_ms = orchestrator
        .migration_tls_policy()
        .transfer_deadline_unix_ms(now_ms(), state.config.total_timeout_seconds);
    shared_preflight_for(
        orchestrator.store_pool(),
        orchestrator.migration_network_cidr(),
        orchestrator.migration_tls_policy(),
        &PreflightTarget {
            vm_id: state.vm_id.clone(),
            source_node_id: state.source_node_id.clone(),
            dest_node_id: state.dest_node_id.clone(),
        },
        deadline_ms,
    )
    .await
}

/// Preflight shared-storage migration from the request identifiers alone.
///
/// `migrate_vm` calls this before it journals an operation, so a refusal is
/// `FAILED_PRECONDITION`/409 on the request instead of a failed operation the
/// caller must poll for (`chv-live-migration-v1` §3.3, §5.2). The dispatch
/// path repeats it as a fenced recheck; it is idempotent and read-only.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn preflight_shared_request(
    pool: &chv_controlplane_store::StorePool,
    cidr: Option<chv_config::Ipv4Cidr>,
    policy: &crate::migration_tls::MigrationTlsPolicy,
    vm_id: &str,
    source_node_id: &str,
    dest_node_id: &str,
    deadline_unix_ms: i64,
) -> Result<(), ChvError> {
    shared_preflight_for(
        pool,
        cidr,
        policy,
        &PreflightTarget {
            vm_id: vm_id.to_string(),
            source_node_id: source_node_id.to_string(),
            dest_node_id: dest_node_id.to_string(),
        },
        deadline_unix_ms,
    )
    .await
    .map(|_| ())
}

/// Read-only admission/dispatch preflight for the legacy `local_precopy` TCP
/// path. Enforces the same D-CL7 migration-network proof and ADR-056 TLS
/// material/capability/trust matrix as shared-storage migration before any
/// operation or migration row is journaled or dispatched.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn preflight_local_precopy_request(
    pool: &chv_controlplane_store::StorePool,
    cidr: Option<chv_config::Ipv4Cidr>,
    policy: &crate::migration_tls::MigrationTlsPolicy,
    vm_id: &str,
    source_node_id: &str,
    dest_node_id: &str,
    deadline_unix_ms: i64,
) -> Result<(), ChvError> {
    crate::hugepage::refuse_local_precopy_hugepages(pool, vm_id).await?;
    let Some(cidr) = cidr else {
        return Err(refusal(
            "MIGRATION_NETWORK_UNISOLATED",
            "control plane has no [migration] network_cidr; TCP migration is refused",
        ));
    };
    let now = now_ms();
    let source_address = migration_address(pool, source_node_id, cidr, now).await?;
    let dest_address = migration_address(pool, dest_node_id, cidr, now).await?;
    if source_address == dest_address {
        return Err(refusal(
            "MIGRATION_NETWORK_UNISOLATED",
            format!(
                "source and destination both advertise {source_address}; each node needs its \
                 own migration address"
            ),
        ));
    }
    preflight_local_precopy_vlan_capabilities(pool, vm_id, source_node_id, dest_node_id).await?;
    crate::migration_tls::preflight_migration_tls(
        pool,
        policy,
        source_node_id,
        dest_node_id,
        source_address,
        dest_address,
        deadline_unix_ms,
    )
    .await
}

pub(crate) async fn shared_preflight_for(
    pool: &chv_controlplane_store::StorePool,
    cidr: Option<chv_config::Ipv4Cidr>,
    policy: &crate::migration_tls::MigrationTlsPolicy,
    target: &PreflightTarget,
    deadline_unix_ms: i64,
) -> Result<SharedPlan, ChvError> {
    let vm_row: Option<VmMigrationSettings> = sqlx::query_as(
        r#"SELECT v.node_id, v.hv_memory_shared, v.hv_memory_hugepages,
                  v.hv_memory_hugepage_size_bytes, vds.desired_power_state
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
    let (
        vm_node_id,
        vm_memory_shared,
        vm_memory_hugepages,
        vm_memory_hugepage_size_bytes,
        desired_power_state,
    ) = vm_row.ok_or_else(|| ChvError::NotFound {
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
    let memory_hugepage_size_bytes = match vm_memory_hugepage_size_bytes {
        Some(size) if size > 0 => Some(size as u64),
        Some(size) => {
            return Err(ChvError::InvalidArgument {
                field: "memory_hugepage_size_bytes".to_string(),
                reason: format!(
                    "vm {} persisted hugepage size {size} must be positive",
                    target.vm_id
                ),
            })
        }
        None => None,
    };
    if memory_hugepage_size_bytes.is_some() && !memory_hugepages {
        return Err(ChvError::InvalidArgument {
            field: "memory_hugepage_size_bytes".to_string(),
            reason: format!(
                "vm {} persisted memory_hugepage_size_bytes requires effective memory_hugepages=true",
                target.vm_id
            ),
        });
    }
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

    if memory_hugepages {
        crate::hugepage::preflight_migration_hugepages(
            pool,
            &target.vm_id,
            &target.source_node_id,
            &target.dest_node_id,
        )
        .await?;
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

    let dest_inventory_at: Option<(String, String)> = sqlx::query_as(
        "SELECT last_reported_at, architecture FROM node_inventory WHERE node_id = ?",
    )
    .bind(&target.dest_node_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to read destination inventory timestamp: {e}"),
    })?;
    let dest_inventory_age = dest_inventory_at
        .as_ref()
        .and_then(|(value, _)| chv_common::datetime::parse_rfc3339(value).ok())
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

    // Boot-contract v1 requires the destination to be able to resolve and
    // execute the VM's exact firmware/kernel artifact identity. Enforce the
    // durable boot identity and architecture at shared migration admission as
    // well as at create/placement so ordinary migrations cannot be journaled
    // toward a malformed identity or wrong-architecture destination.
    let dest_architecture = dest_inventory_at
        .as_ref()
        .map(|(_, architecture)| architecture.trim())
        .unwrap_or("");
    match load_required_boot_architecture(pool, &target.vm_id).await? {
        BootArchitectureRequirement::NotRequired => {}
        BootArchitectureRequirement::Refused { code, message } => {
            return Err(refusal(code, message));
        }
        BootArchitectureRequirement::Required(required_architecture) => {
            if dest_architecture.is_empty()
                || !dest_architecture.eq_ignore_ascii_case(&required_architecture)
            {
                return Err(refusal(
                    "MIGRATION_ARCHITECTURE_MISMATCH",
                    format!(
                        "vm {} requires boot architecture {required_architecture:?} but destination node {} reports architecture {dest_architecture:?}",
                        target.vm_id, target.dest_node_id
                    ),
                ));
            }
        }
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

    preflight_shared_storage_networks(
        pool,
        &target.vm_id,
        &target.source_node_id,
        &target.dest_node_id,
    )
    .await?;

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

    // ADR-056 §5: every TCP memory-stream migration requires both nodes to
    // advertise native TLS support and fresh, trustworthy, unexpired migration
    // identity material bound to their migration addresses. Read-only, before
    // journaling or any side effect.
    crate::migration_tls::preflight_migration_tls(
        pool,
        policy,
        &target.source_node_id,
        &target.dest_node_id,
        source_address,
        dest_address,
        deadline_unix_ms,
    )
    .await?;

    let generation = get_vm_generation(pool, &target.vm_id).await?;
    Ok(SharedPlan {
        volumes,
        dest_address,
        generation,
    })
}

/// Read-only shared-storage migration-network preflight. Refuses overlay/NAT/
/// CHV-DHCP and non-migratable networks and requires complete access-mode L2
/// identity. Access-mode VLAN/uplinked networks additionally require both hosts
/// to advertise `vlan-access` plus matching, sufficient declared uplink MTUs
/// before any operation, migration, or staging side effect.
async fn preflight_shared_storage_networks(
    pool: &chv_controlplane_store::StorePool,
    vm_id: &str,
    source_node_id: &str,
    dest_node_id: &str,
) -> Result<(), ChvError> {
    let nic_rows = read_migration_nic_rows(pool, vm_id).await?;
    // Networks: access-mode/bridged only. Overlay, NAT, CHV DHCP and
    // non-migratable networks are refused, and a tagged network's L2 identity
    // must be complete (ADR-032 §3-§7).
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
        _role,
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

    preflight_vlan_access_and_uplink_mtus(pool, vm_id, source_node_id, dest_node_id, &nic_rows)
        .await
}

/// Legacy pause-first (`local_precopy`) network preflight. It deliberately
/// does not apply shared-storage-only migratability/NAT/overlay/CHV-DHCP
/// restrictions: the contract keeps pause-first as the fallback for
/// local-disk, NAT, overlay, passthrough, and non-shared-memory VMs. Only a
/// NIC whose network is access-mode/VLAN needs host 8021q capability proof and
/// matching, sufficient declared uplink MTUs on both migration endpoints.
async fn preflight_local_precopy_vlan_capabilities(
    pool: &chv_controlplane_store::StorePool,
    vm_id: &str,
    source_node_id: &str,
    dest_node_id: &str,
) -> Result<(), ChvError> {
    let nic_rows = read_migration_nic_rows(pool, vm_id).await?;
    let access_mode_rows: Vec<MigrationNicRow> = nic_rows
        .into_iter()
        .filter(migration_nic_requires_vlan_access)
        .collect();
    preflight_vlan_access_and_uplink_mtus(
        pool,
        vm_id,
        source_node_id,
        dest_node_id,
        &access_mode_rows,
    )
    .await
}

/// A network is access-mode when any definition-time field asserts that its L2
/// is carried by a host NIC (ADR-032 §1-§2). A legacy host-local bridge/NAT/
/// overlay network has every one of these at its migration default.
fn migration_nic_requires_vlan_access(row: &MigrationNicRow) -> bool {
    let (
        _network_id,
        class,
        _nat_enabled,
        _vni,
        migratable,
        _dhcp_mode,
        _mtu,
        l2_segment_id,
        vlan_id,
        uplink_iface,
        role,
    ) = row;
    class
        .as_deref()
        .map(str::trim)
        .is_some_and(|class| class.eq_ignore_ascii_case("vlan-access"))
        || vlan_id.is_some()
        || uplink_iface
            .as_deref()
            .map(str::trim)
            .is_some_and(|uplink| !uplink.is_empty())
        || l2_segment_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|segment| !segment.is_empty())
        || *migratable != 0
        || (!role.trim().is_empty() && !role.eq_ignore_ascii_case("tenant"))
}

async fn read_migration_nic_rows(
    pool: &chv_controlplane_store::StorePool,
    vm_id: &str,
) -> Result<Vec<MigrationNicRow>, ChvError> {
    sqlx::query_as(
        r#"SELECT vn.network_id, n.network_class,
                  COALESCE(nds.nat_enabled, 0) != 0,
                  COALESCE(n.vni, 0),
                  COALESCE(n.migratable, 0),
                  COALESCE(n.dhcp_mode, 'chv'),
                  COALESCE(n.mtu, 1500),
                  n.l2_segment_id, n.vlan_id, n.uplink_iface,
                  COALESCE(n.role, 'tenant')
           FROM vm_nic_desired_state vn
           JOIN networks n ON n.network_id = vn.network_id
           LEFT JOIN network_desired_state nds ON nds.network_id = vn.network_id
           WHERE vn.vm_id = ?"#,
    )
    .bind(vm_id)
    .fetch_all(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to read VM NICs: {e}"),
    })
}

/// Access-mode VLAN/uplinked networks can be realized only when both hosts
/// affirmatively advertise `vlan-access`. A host whose kernel lacks 8021q
/// withholds that token (#1398); refuse before any destination dispatch or
/// staging instead of letting nwd fail `ip link add ... type vlan`.
async fn preflight_vlan_access_and_uplink_mtus(
    pool: &chv_controlplane_store::StorePool,
    vm_id: &str,
    source_node_id: &str,
    dest_node_id: &str,
    nic_rows: &[MigrationNicRow],
) -> Result<(), ChvError> {
    if nic_rows.is_empty() {
        return Ok(());
    }
    let source_caps = advertised_network_capabilities(pool, source_node_id).await?;
    let dest_caps = advertised_network_capabilities(pool, dest_node_id).await?;
    for (role, node_id, capabilities) in [
        ("source", source_node_id, &source_caps),
        ("destination", dest_node_id, &dest_caps),
    ] {
        let offers_vlan_access = capabilities
            .iter()
            .any(|cap| cap.trim().eq_ignore_ascii_case("vlan-access"));
        if !offers_vlan_access {
            return Err(refusal(
                "MIGRATION_UNSUPPORTED_NETWORK",
                format!(
                    "{role} node {node_id} does not advertise vlan-access; its host \
                     cannot realize the access-mode VLAN/uplinked networks required by \
                     vm {}",
                    vm_id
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
    let source_uplinks = uplink_mtus_from_capabilities(&source_caps);
    let dest_uplinks = uplink_mtus_from_capabilities(&dest_caps);
    for (network_id, _class, _nat, _vni, _migratable, _dhcp, mtu, _segment, _vlan, uplink, _role) in
        nic_rows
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
    Ok(())
}

/// Read one node's advertised inventory `network_capabilities`. A missing row
/// or malformed JSON is an empty list; callers fail closed when a required
/// capability is missing.
async fn advertised_network_capabilities(
    pool: &chv_controlplane_store::StorePool,
    node_id: &str,
) -> Result<Vec<String>, ChvError> {
    let raw: Option<String> =
        sqlx::query_scalar("SELECT network_capabilities FROM node_inventory WHERE node_id = ?")
            .bind(node_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to read network capabilities for {node_id}: {e}"),
            })?;
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    Ok(serde_json::from_str(&raw).unwrap_or_default())
}

/// Resolve a node's advertised per-uplink MTUs from its inventory
/// `network_capabilities` (`vlan-uplink:<name>:mtu=<n>`, E03/ADR-032 §7).
/// An unrecognized entry is simply not a fact; callers fail closed when a
/// required uplink is missing.
fn uplink_mtus_from_capabilities(
    capabilities: &[String],
) -> std::collections::HashMap<String, u32> {
    let mut result = std::collections::HashMap::new();
    for cap in capabilities {
        if let Some(rest) = cap.strip_prefix("vlan-uplink:") {
            if let Some((name, mtu)) = rest.rsplit_once(":mtu=") {
                if let Ok(mtu) = mtu.parse::<u32>() {
                    result.insert(name.trim().to_string(), mtu);
                }
            }
        }
    }
    result
}

/// Resolve and validate one node's advertised migration address.
pub(crate) async fn migration_address(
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

/// Refresh a Core row's liveness while its owning executor is blocked in a
/// bounded observation/promotion wait. Best-effort: a terminal or missing row
/// is not resurrected, and a database error is logged so the executor still
/// reaches its own bounded failure/park path instead of looping forever.
async fn core_touch_wait_progress(pool: &chv_controlplane_store::StorePool, migration_id: &str) {
    match MigrationRepository::new(pool.clone())
        .touch_core_migration_progress(migration_id)
        .await
    {
        Ok(_) => {}
        Err(error) => warn!(
            migration_id = %migration_id,
            error = %error,
            "Core executor failed to refresh migration liveness during bounded wait"
        ),
    }
}

/// Wait for the destination to promote every activated ticket to `held`.
async fn wait_for_destination_promotion(
    pool: &chv_controlplane_store::StorePool,
    progress_migration_id: Option<&str>,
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
        if let Some(migration_id) = progress_migration_id {
            core_touch_wait_progress(pool, migration_id).await;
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
        // A Core wait refreshes liveness on every poll, so its poll cadence
        // must stay below the reaper's minimum stall threshold (1s). Legacy
        // callers keep their historical two-second cadence.
        let poll = if progress_migration_id.is_some() {
            CORE_OBSERVATION_POLL
        } else {
            ACTIVATION_POLL
        };
        tokio::time::sleep(poll).await;
    }
}

// ---------------------------------------------------------------------------
// P7-5 Core-managed shared-storage migration executor.
//
// Drives the persisted Core lane row from synchronous preflight to atomic
// placement completion. Every fence, definition, and durable proof is read
// from the immutable persisted row/report or strict `GetOperationStatus`
// migration observations; this lane never calls legacy desired-state helpers,
// never deletes/recreates Core rows, and never re-reads live VM versions.
// ---------------------------------------------------------------------------

/// Poll cadence for durable Core migration observations.
const CORE_OBSERVATION_POLL: Duration = Duration::from_millis(200);
/// Default bounded wait for destination receiver readiness.
const CORE_RECEIVER_READY_TIMEOUT: Duration = Duration::from_secs(90);
/// Default bounded wait for cutover proof after source dispatch.
const CORE_CUTOVER_TIMEOUT: Duration = Duration::from_secs(300);
/// Default bounded wait for destination activation proof.
const CORE_ACTIVATION_PROOF_TIMEOUT: Duration = Duration::from_secs(60);

fn core_wait_timeout(config: &crate::migration::MigrationConfig, default: Duration) -> Duration {
    if config.total_timeout_seconds > 0 {
        Duration::from_secs(u64::from(config.total_timeout_seconds))
    } else {
        default
    }
}

fn core_migrate_config(
    receiver_url: String,
    options: &chv_common::migration_tuning::MigrationSendOptions,
) -> control_plane_node_api::control_plane_node_api::MigrationConfig {
    use control_plane_node_api::control_plane_node_api as proto;
    proto::MigrationConfig {
        dirty_threshold_blocks: 0,
        max_convergence_rounds: 0,
        block_size_bytes: 0,
        total_timeout_seconds: 0,
        pause_first: false,
        volume_authorizations: Vec::new(),
        allow_insecure_unauthenticated: false,
        mode: proto::MigrationMode::SharedStorageMemory as i32,
        receiver_url,
        // Issue #1247: dispatch the resolved/frozen CHV v53 send tuning from
        // the durable correlation_id carrier; both roles carry the same
        // frozen policy so replay cannot drift.
        downtime_ms: Some(options.downtime_ms),
        timeout_s: Some(options.timeout_s),
        timeout_strategy: Some(match options.timeout_strategy {
            chv_common::migration_tuning::MigrationTimeoutStrategy::Cancel => {
                proto::MigrationTimeoutStrategy::Cancel as i32
            }
            chv_common::migration_tuning::MigrationTimeoutStrategy::Ignore => {
                proto::MigrationTimeoutStrategy::Ignore as i32
            }
        }),
        connections: Some(options.connections),
        stream_security: 0,
        migration_tls_ca_sha256: String::new(),
    }
}

fn core_dispatch_config(
    orchestrator: &Orchestrator,
    receiver_url: &str,
    options: &chv_common::migration_tuning::MigrationSendOptions,
) -> Result<control_plane_node_api::control_plane_node_api::MigrationConfig, ChvError> {
    let mut config = core_migrate_config(receiver_url.to_string(), options);
    if receiver_url.is_empty() {
        orchestrator
            .migration_tls_policy()
            .apply_tcp_tls_config(&mut config)?;
    } else {
        orchestrator
            .migration_tls_policy()
            .apply_dispatch_config(&mut config, receiver_url)?;
    }
    Ok(config)
}

fn core_ms_to_rfc3339(observed_at_ms: i64) -> Result<String, ChvError> {
    let nanos = i128::from(observed_at_ms)
        .checked_mul(1_000_000)
        .ok_or_else(|| ChvError::Internal {
            reason: format!("Core observation timestamp {observed_at_ms} overflows"),
        })?;
    let instant =
        time::OffsetDateTime::from_unix_timestamp_nanos(nanos).map_err(|e| ChvError::Internal {
            reason: format!("Core observation timestamp {observed_at_ms} is invalid: {e}"),
        })?;
    Ok(chv_common::datetime::format_rfc3339(instant))
}

pub(crate) fn core_row_terminal_error(row: &chv_controlplane_store::MigrationRecord) -> ChvError {
    let message = row
        .error_message
        .clone()
        .unwrap_or_else(|| format!("Core migration {} ended in {}", row.migration_id, row.phase));
    let code = message
        .split(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
        .find(|token| {
            (token.starts_with("MIGRATION_") && token.len() > "MIGRATION_".len())
                || *token == "INVALID_ARGUMENT"
        })
        .unwrap_or("MIGRATION_FAILED")
        .to_string();
    // `Precondition` renders as `{code}: {reason}`. Persisted row messages
    // already carry the leading code; strip it so round-tripping a terminal
    // Core row does not duplicate the prefix (e.g. `INVALID_ARGUMENT:
    // INVALID_ARGUMENT: ...`).
    let prefix = format!("{code}: ");
    let reason = message
        .strip_prefix(&prefix)
        .unwrap_or(&message)
        .to_string();
    ChvError::Precondition { code, reason }
}

async fn core_refresh_row(
    orchestrator: &Orchestrator,
    migration_id: &str,
) -> Result<chv_controlplane_store::MigrationRecord, ChvError> {
    chv_controlplane_store::MigrationRepository::new(orchestrator.store_pool().clone())
        .get(migration_id)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to read Core migration {migration_id}: {e}"),
        })?
        .ok_or_else(|| ChvError::Internal {
            reason: format!("Core migration {migration_id} disappeared"),
        })
}

async fn core_transition_phase(
    pool: &chv_controlplane_store::StorePool,
    migration_id: &str,
    from_phase: &str,
    to_phase: &str,
    error_message: Option<&str>,
) -> Result<bool, ChvError> {
    let terminal = matches!(
        to_phase,
        "Completed" | "Failed" | "RolledBack" | "NeedsAttention"
    );
    let sql = if terminal {
        r#"UPDATE migrations
              SET phase = ?,
                  error_message = COALESCE(?, error_message),
                  completed_at = COALESCE(completed_at, strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
                  updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                  agent_cancel_pending = 0
            WHERE migration_id = ?
              AND migration_lane = 'core'
              AND phase = ?
              AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')"#
            .to_string()
    } else {
        r#"UPDATE migrations
              SET phase = ?,
                  updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
            WHERE migration_id = ?
              AND migration_lane = 'core'
              AND phase = ?
              AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')"#
            .to_string()
    };
    let result = if terminal {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(to_phase)
            .bind(error_message)
            .bind(migration_id)
            .bind(from_phase)
            .execute(pool)
            .await
    } else {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(to_phase)
            .bind(migration_id)
            .bind(from_phase)
            .execute(pool)
            .await
    }
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to transition Core migration {migration_id} to {to_phase}: {e}"),
    })?;
    Ok(result.rows_affected() == 1)
}

async fn core_transition_cutover_to_activating(
    pool: &chv_controlplane_store::StorePool,
    row: &chv_controlplane_store::MigrationRecord,
    validated: &crate::migration_core::ValidatedCoreMigrationRow,
) -> Result<bool, ChvError> {
    let result = sqlx::query(
        r#"UPDATE migrations
              SET phase = 'Activating',
                  updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
            WHERE migration_id = ?
              AND migration_lane = 'core'
              AND mode = 'shared_storage_memory'
              AND phase = 'Cutover'
              AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
              AND send_invoked_at IS NOT NULL
              AND destination_receiver_ready_at IS NOT NULL
              AND cutover_at IS NOT NULL
              AND source_expected_vm_version = ?
              AND destination_expected_vm_version = ?
              AND core_placement_generation = ?
              AND core_handoff_epoch = ?"#,
    )
    .bind(&row.migration_id)
    .bind(validated.source_expected_vm_version as i64)
    .bind(validated.destination_expected_vm_version as i64)
    .bind(validated.placement_generation as i64)
    .bind(validated.handoff_epoch as i64)
    .execute(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!(
            "failed to enter Activating for Core migration {}: {e}",
            row.migration_id
        ),
    })?;
    Ok(result.rows_affected() == 1)
}

async fn core_park_needs_attention(
    pool: &chv_controlplane_store::StorePool,
    migration_id: &str,
    reason: &str,
    cancel_state: Option<&str>,
) -> Result<bool, ChvError> {
    let updated = sqlx::query(
        r#"UPDATE migrations
              SET phase = 'NeedsAttention',
                  error_message = COALESCE(error_message, ?),
                  completed_at = COALESCE(completed_at, strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
                  updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                  agent_cancel_pending = 0
            WHERE migration_id = ?
              AND migration_lane = 'core'
              AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')"#,
    )
    .bind(reason)
    .bind(migration_id)
    .execute(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to park Core migration {migration_id} NeedsAttention: {e}"),
    })?;
    if let Some(state) = cancel_state {
        let repo = chv_controlplane_store::MigrationRepository::new(pool.clone());
        if let Err(e) = repo.set_core_cancel_state(migration_id, state).await {
            warn!(
                migration_id = %migration_id,
                error = %e,
                "failed to persist Core cancel state while parking NeedsAttention"
            );
        }
    }
    Ok(updated.rows_affected() == 1)
}

/// P7-5: park a non-terminal Core row after an unexpected executor/dispatch
/// failure. The repository atomically re-reads and classifies the fresh row
/// with the same post-send boundary rule as the reaper. Pre-send rows get the
/// cleanup-pending marker so the reaper's owner-scoped cleanup can prove
/// ticket/staging absence before rollback; post-send rows are parked
/// `NeedsAttention` with `core_cancel_state='needs_attention'`, no cleanup
/// marker, and no source resume. Terminal rows are never overwritten.
pub(crate) async fn park_core_dispatch_failure(
    pool: &chv_controlplane_store::StorePool,
    migration_id: &str,
    reason: &str,
) -> Result<chv_controlplane_store::CoreDispatchParkOutcome, ChvError> {
    let repo = chv_controlplane_store::MigrationRepository::new(pool.clone());
    repo.park_core_dispatch_failure(migration_id, reason, reason)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to park Core migration {migration_id}: {e}"),
        })
}

async fn core_connect_node(
    orchestrator: &Orchestrator,
    node_id: &str,
) -> Result<crate::node_client::NodeClient, ChvError> {
    let endpoint = resolve_endpoint(
        orchestrator.store_pool(),
        orchestrator.agent_transport_config(),
        node_id,
    )
    .await?;
    orchestrator
        .node_clients()
        .get_or_connect(node_id, &endpoint)
        .await
}

async fn core_observe_role(
    orchestrator: &Orchestrator,
    row: &chv_controlplane_store::MigrationRecord,
    validated: &crate::migration_core::ValidatedCoreMigrationRow,
    role: control_plane_node_api::control_plane_node_api::MigrationRole,
) -> Result<crate::migration_core::ValidatedMigrationObservation, ChvError> {
    orchestrator
        .observe_core_migration_role(row, validated, role)
        .await
}

async fn core_observe_vm(
    orchestrator: &Orchestrator,
    row: &chv_controlplane_store::MigrationRecord,
    node_id: &str,
    staging_scope: Option<(&str, &str)>,
) -> Result<control_plane_node_api::control_plane_node_api::ObserveVmCoreStateResponse, ChvError> {
    let mut client = core_connect_node(orchestrator, node_id).await?;
    match staging_scope {
        Some((migration_id, destination_operation_id)) => {
            client
                .observe_vm_core_state_for_destination_migration(
                    node_id,
                    &row.vm_id,
                    &row.operation_id,
                    Some("control-plane"),
                    migration_id,
                    destination_operation_id,
                )
                .await
        }
        None => {
            client
                .observe_vm_core_state(
                    node_id,
                    &row.vm_id,
                    &row.operation_id,
                    Some("control-plane"),
                )
                .await
        }
    }
}

fn core_observation_is_failure(obs: &crate::migration_core::ValidatedMigrationObservation) -> bool {
    use cellhv_core_types::MigrationPhase;
    use control_plane_node_api::control_plane_node_api as proto;
    matches!(
        obs.operation_state,
        proto::CoreOperationState::Failed | proto::CoreOperationState::Unsupported
    ) || matches!(
        obs.local_phase,
        MigrationPhase::Refused | MigrationPhase::RolledBack | MigrationPhase::NeedsAttention
    )
}

fn core_observation_has_receiver_ready(
    obs: &crate::migration_core::ValidatedMigrationObservation,
) -> bool {
    !obs.observation.receiver_ready_at.is_empty()
}

fn core_observation_has_cutover(
    obs: &crate::migration_core::ValidatedMigrationObservation,
) -> bool {
    !obs.observation.cutover_observed_at.is_empty()
}

fn core_observation_has_activation(
    obs: &crate::migration_core::ValidatedMigrationObservation,
) -> bool {
    !obs.observation.activation_observed_at.is_empty()
}

/// Park a failed post-send / receiver-ready Core attempt. No rollback, no
/// cleanup, no ticket release, no source resume. Post-send ambiguity always
/// surfaces `MIGRATION_CUTOVER_UNKNOWN` while the persisted error/reason keeps
/// the specific underlying failure diagnosis.
async fn core_park_post_send_failure(
    pool: &chv_controlplane_store::StorePool,
    migration_id: &str,
    reason: impl std::fmt::Display,
) -> ChvError {
    let reason = reason.to_string();
    let reason = if reason.starts_with("MIGRATION_CUTOVER_UNKNOWN") {
        reason
    } else {
        format!("MIGRATION_CUTOVER_UNKNOWN: {reason}")
    };
    let _ = core_park_needs_attention(pool, migration_id, &reason, Some("needs_attention")).await;
    ChvError::Precondition {
        code: "MIGRATION_CUTOVER_UNKNOWN".to_string(),
        reason,
    }
}

/// Verify no live prepared handoff ticket remains for a Core migration's
/// cleanup. Releases are always canonical-owner scoped; a pre-fix Core row may
/// still own a ticket under the control-plane operation id. That legacy owner
/// is never auto-adopted or retargeted: fail closed so canonical-only absence
/// cannot mask the leftover ticket and instead park for bounded manual
/// disposition.
pub(crate) async fn verify_core_cleanup_handoff_ticket_absence(
    pool: &chv_controlplane_store::StorePool,
    canonical_owner: &str,
    cp_operation_id: &str,
    destination_node_id: &str,
    handoff_epoch: u64,
) -> Result<(), String> {
    let live_tickets: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*)
             FROM volume_lease
            WHERE released_unix_ms IS NULL
              AND state = 'handoff_prepared'
              AND handoff_released_unix_ms IS NULL
              AND handoff_operation_id = ?"#,
    )
    .bind(canonical_owner)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("verifying prepared handoff ticket absence failed: {e}"))?;
    if live_tickets != 0 {
        return Err(format!(
            "{live_tickets} live prepared handoff ticket(s) remain owned by operation {canonical_owner}"
        ));
    }
    if cp_operation_id != canonical_owner {
        let prior_owner_tickets: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*)
                 FROM volume_lease
                WHERE released_unix_ms IS NULL
                  AND state = 'handoff_prepared'
                  AND handoff_released_unix_ms IS NULL
                  AND handoff_operation_id = ?"#,
        )
        .bind(cp_operation_id)
        .fetch_one(pool)
        .await
        .map_err(|e| format!("verifying pre-fix handoff ticket absence failed: {e}"))?;
        if prior_owner_tickets != 0 {
            return Err(format!(
                "{prior_owner_tickets} live prepared handoff ticket(s) remain owned by pre-fix Core operation {cp_operation_id} instead of canonical owner {canonical_owner}; manual disposition required (expected destination {destination_node_id} at epoch {handoff_epoch})"
            ));
        }
    }
    Ok(())
}

/// Abort a provably pre-send/pre-receiver-ready Core attempt with owner-scoped
/// cleanup. On cleanup success the row transitions to `terminal_phase`
/// (`RolledBack` for cancel, `Failed` for deterministic failure) and Core
/// cancellation is confirmed only from the fresh destination observation when
/// a cancel was requested. On cleanup failure the row is parked
/// `NeedsAttention` with `core_cleanup_pending=1` and never claims
/// cancellation confirmation.
async fn core_abort_pre_send(
    orchestrator: &Orchestrator,
    row: &chv_controlplane_store::MigrationRecord,
    validated: &crate::migration_core::ValidatedCoreMigrationRow,
    reason: String,
    terminal_phase: &str,
    cancel_requested: bool,
) -> ChvError {
    use control_plane_node_api::control_plane_node_api as proto;
    let pool = orchestrator.store_pool();
    let repo = chv_controlplane_store::MigrationRepository::new(pool.clone());
    let fresh = match core_refresh_row(orchestrator, &row.migration_id).await {
        Ok(fresh) => fresh,
        Err(e) => return e,
    };
    let migration_generation = match validated.require_migration_generation() {
        Ok(generation) => generation,
        Err(error) => return error,
    };
    if matches!(
        fresh.phase.as_str(),
        "Completed" | "Failed" | "RolledBack" | "NeedsAttention"
    ) {
        return core_row_terminal_error(&fresh);
    }
    if fresh.send_invoked_at.is_some()
        || fresh.destination_receiver_ready_at.is_some()
        || fresh.phase == "Cutover"
        || fresh.phase == "Activating"
    {
        return core_park_post_send_failure(pool, &fresh.migration_id, reason).await;
    }
    if cancel_requested {
        let _ = repo
            .set_core_cancel_state(&fresh.migration_id, "requested")
            .await;
    }
    let cleanup_result: Result<String, String> = async {
        let mut source_client = core_connect_node(orchestrator, &fresh.source_node_id)
            .await
            .map_err(|e| format!("source connect failed: {e}"))?;
        let mut dest_client = core_connect_node(orchestrator, &fresh.destination_node_id)
            .await
            .map_err(|e| format!("destination connect failed: {e}"))?;
        for (client, role, node_id, expected_version) in [
            (
                &mut source_client,
                proto::MigrationRole::Source,
                fresh.source_node_id.as_str(),
                validated.source_expected_vm_version,
            ),
            (
                &mut dest_client,
                proto::MigrationRole::Destination,
                fresh.destination_node_id.as_str(),
                validated.destination_expected_vm_version,
            ),
        ] {
            let response = client
                .cancel_migration_core(
                    node_id,
                    &fresh.operation_id,
                    &fresh.migration_id,
                    &fresh.vm_id,
                    role,
                    validated.placement_generation,
                    migration_generation,
                    validated.handoff_epoch,
                    expected_version,
                )
                .await
                .map_err(|e| format!("cancel role {role:?} on {node_id} failed: {e}"))?;
            match (response.cancelled, response.outcome.as_str()) {
                (true, "cancelled") | (false, "not_tracked") => {}
                (cancelled, outcome) => {
                    return Err(format!(
                        "cancel role {role:?} on {node_id} returned inconsistent outcome \
                         cancelled={cancelled} outcome={outcome:?}"
                    ))
                }
            }
        }
        let handoff_owner = &validated.operation_ids.destination;
        let lease_repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
        lease_repo
            .release_prepared_handoffs(handoff_owner, now_ms(), "core migration pre-send cleanup")
            .await
            .map_err(|e| format!("releasing prepared handoff tickets failed: {e}"))?;
        verify_core_cleanup_handoff_ticket_absence(
            pool,
            handoff_owner,
            &fresh.operation_id,
            &fresh.destination_node_id,
            validated.handoff_epoch,
        )
        .await?;
        let dest_observation = core_observe_vm(
            orchestrator,
            &fresh,
            &fresh.destination_node_id,
            Some((&fresh.migration_id, handoff_owner.as_str())),
        )
        .await
        .map_err(|e| format!("destination Core VM observation failed: {e}"))?;
        let dest_version = crate::migration_core::validate_destination_core_observation(
            &dest_observation,
            &fresh.operation_id,
            &fresh.destination_node_id,
            &fresh.vm_id,
            &fresh.migration_id,
            now_ms(),
        )
        .map_err(|e| format!("destination staging/tombstone observation rejected: {e}"))?;
        let source_observation = core_observe_vm(orchestrator, &fresh, &fresh.source_node_id, None)
            .await
            .map_err(|e| format!("source Core VM observation failed: {e}"))?;
        crate::migration_core::validate_source_core_observation(
            &source_observation,
            &fresh.operation_id,
            &fresh.source_node_id,
            &fresh.vm_id,
            now_ms(),
        )
        .map_err(|e| format!("source Core VM observation rejected: {e}"))?;
        core_ms_to_rfc3339(dest_version.observed_at_ms).map_err(|e| e.to_string())
    }
    .await;

    match cleanup_result {
        Ok(observed_at) => {
            let final_phase = if cancel_requested {
                "RolledBack"
            } else {
                terminal_phase
            };
            let transitioned = core_transition_phase(
                pool,
                &fresh.migration_id,
                &fresh.phase,
                final_phase,
                Some(&reason),
            )
            .await
            .unwrap_or(false);
            if transitioned {
                let _ = repo.clear_core_cleanup_pending(&fresh.migration_id).await;
                if cancel_requested {
                    if let Err(e) = repo
                        .confirm_core_cancel_from_observation(&fresh.migration_id, &observed_at)
                        .await
                    {
                        warn!(
                            migration_id = %fresh.migration_id,
                            error = %e,
                            "failed to confirm Core cancellation from observation"
                        );
                    }
                }
            }
            if cancel_requested {
                refusal("MIGRATION_CANCELLED", reason)
            } else if let Some(code) = reason
                .split(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
                .find(|token| token.starts_with("MIGRATION_") && token.len() > "MIGRATION_".len())
            {
                ChvError::Precondition {
                    code: code.to_string(),
                    reason,
                }
            } else {
                ChvError::Precondition {
                    code: "MIGRATION_FAILED".to_string(),
                    reason,
                }
            }
        }
        Err(cleanup_error) => {
            let error_message = format!(
                "{reason}; pre-send cleanup failed: {cleanup_error}; parked NeedsAttention \
                 with core_cleanup_pending without confirming cancellation"
            );
            let _ = repo
                .mark_core_cleanup_pending(&fresh.migration_id, &cleanup_error)
                .await;
            let cancel_state = if cancel_requested {
                "blocked"
            } else {
                "needs_attention"
            };
            let _ = core_park_needs_attention(
                pool,
                &fresh.migration_id,
                &error_message,
                Some(cancel_state),
            )
            .await;
            ChvError::Precondition {
                code: "MIGRATION_CLEANUP_PENDING".to_string(),
                reason: error_message,
            }
        }
    }
}

/// HIGH 1 dispatch-time revalidation for a re-home-bound Core migration.
///
/// Ordinary P7-5 migrations have no bound `node_rehome_plan_entries` row and
/// return `Ok(())` without evaluating re-home preflight. A bound migration must
/// still be authorized by its exact Active plan + Migrating entry and the
/// persisted source/destination/VM/operation/fence binding; then strict
/// re-home preflight is re-run pinned to the entry's destination. Any refusal
/// or mismatch fails closed before ticket preparation/send via
/// `core_abort_pre_send` (which preserves the durable pre-/post-send boundary)
/// and updates the bound entry from the resulting migration truth.
async fn core_rehome_dispatch_gate(
    orchestrator: &Orchestrator,
    row: &chv_controlplane_store::MigrationRecord,
    validated: &crate::migration_core::ValidatedCoreMigrationRow,
    stage: &str,
) -> Result<(), ChvError> {
    let pool = orchestrator.store_pool();
    let repo = chv_controlplane_store::NodeRehomeRepository::new(pool.clone());
    let binding = match repo.find_bound_entry_for_migration(&row.migration_id).await {
        Ok(Some(binding)) => binding,
        Ok(None) => return Ok(()),
        Err(error) => {
            return core_refuse_rehome_dispatch_lookup_error(
                orchestrator,
                row,
                validated,
                stage,
                &error.to_string(),
            )
            .await;
        }
    };
    let (plan, entry) = binding;
    if let Err(error) = authorize_rehome_dispatch(row, validated, &plan, &entry) {
        return core_refuse_rehome_dispatch(
            orchestrator,
            row,
            validated,
            &plan,
            &entry,
            stage,
            error,
        )
        .await;
    }

    let expected_destination = entry
        .destination_node_id
        .as_deref()
        .unwrap_or(row.destination_node_id.as_str())
        .to_string();
    let preflight = crate::node_rehome_preflight::revalidate_rehome_preflight_excluding_migration(
        pool,
        orchestrator.migration_network_cidr(),
        orchestrator.migration_tls_policy(),
        &crate::node_rehome_preflight::RehomePreflightInput {
            vm_id: row.vm_id.clone(),
            source_node_id: row.source_node_id.clone(),
            explicit_target_node_id: Some(expected_destination.clone()),
            now_ms: now_ms(),
        },
        &expected_destination,
        Some(&row.migration_id),
        Some(validated.operation_ids.destination.as_str()),
    )
    .await;
    let decision = match preflight {
        Ok(decision) => decision,
        Err(error) => {
            return core_refuse_rehome_dispatch(
                orchestrator,
                row,
                validated,
                &plan,
                &entry,
                stage,
                error,
            )
            .await;
        }
    };
    if !decision.eligible {
        let code = decision
            .refusal_code
            .unwrap_or_else(|| "MIGRATION_PRECONDITION_FAILED".to_string());
        let reason = decision
            .refusal_message
            .unwrap_or_else(|| "strict re-home dispatch revalidation refused".to_string());
        let error = ChvError::Precondition {
            code,
            reason: format!(
                "dispatch-time re-home revalidation {stage} refused migration {} to pinned \
                 destination {expected_destination}: {reason}",
                row.migration_id
            ),
        };
        return core_refuse_rehome_dispatch(
            orchestrator,
            row,
            validated,
            &plan,
            &entry,
            stage,
            error,
        )
        .await;
    }
    if decision.destination_node_id.as_deref() != Some(expected_destination.as_str()) {
        let error = ChvError::Precondition {
            code: "MIGRATION_PRECONDITION_FAILED".to_string(),
            reason: format!(
                "dispatch-time re-home revalidation {stage} for migration {} returned destination \
                 {:?} instead of pinned {expected_destination}",
                row.migration_id, decision.destination_node_id
            ),
        };
        return core_refuse_rehome_dispatch(
            orchestrator,
            row,
            validated,
            &plan,
            &entry,
            stage,
            error,
        )
        .await;
    }
    Ok(())
}

fn authorize_rehome_dispatch(
    row: &chv_controlplane_store::MigrationRecord,
    validated: &crate::migration_core::ValidatedCoreMigrationRow,
    plan: &chv_controlplane_store::NodeRehomePlanRow,
    entry: &chv_controlplane_store::NodeRehomePlanEntryRow,
) -> Result<(), ChvError> {
    let plan_state = plan.state_enum().map_err(|error| ChvError::Precondition {
        code: "MIGRATION_PRECONDITION_FAILED".to_string(),
        reason: format!(
            "re-home plan {} has an invalid state for migration {}: {error}",
            plan.plan_id, row.migration_id
        ),
    })?;
    if plan_state != chv_controlplane_store::NodeRehomePlanState::Active
        || plan.cancel_requested_at.is_some()
    {
        return Err(ChvError::Precondition {
            code: "DRAIN_BLOCKED".to_string(),
            reason: format!(
                "re-home plan {} (state {}) no longer authorizes dispatch of migration {}",
                plan.plan_id, plan.state, row.migration_id
            ),
        });
    }
    if entry.state != "Migrating" {
        return Err(ChvError::Precondition {
            code: "MIGRATION_PRECONDITION_FAILED".to_string(),
            reason: format!(
                "re-home entry {}/{} is in state {}, not Migrating, for migration {}",
                entry.plan_id, entry.vm_id, entry.state, row.migration_id
            ),
        });
    }
    let mismatch = plan.plan_id != entry.plan_id
        || plan.node_id != row.source_node_id
        || plan
            .target_node_id
            .as_deref()
            .is_some_and(|target| target != row.destination_node_id)
        || entry.vm_id != row.vm_id
        || entry.migration_id.as_deref() != Some(row.migration_id.as_str())
        || entry.operation_id.as_deref() != Some(row.operation_id.as_str())
        || entry.destination_node_id.as_deref() != Some(row.destination_node_id.as_str())
        || entry.placement_generation != Some(validated.placement_generation as i64)
        || entry.source_expected_vm_version != Some(validated.source_expected_vm_version as i64)
        || entry.destination_expected_vm_version
            != Some(validated.destination_expected_vm_version as i64)
        || entry.handoff_epoch != Some(validated.handoff_epoch as i64);
    if mismatch {
        return Err(ChvError::Precondition {
            code: "MIGRATION_PRECONDITION_FAILED".to_string(),
            reason: format!(
                "re-home plan/entry binding for migration {} does not match the exact persisted \
                 source/destination/VM/operation/fence identity",
                row.migration_id
            ),
        });
    }
    Ok(())
}

async fn core_refuse_rehome_dispatch(
    orchestrator: &Orchestrator,
    row: &chv_controlplane_store::MigrationRecord,
    validated: &crate::migration_core::ValidatedCoreMigrationRow,
    plan: &chv_controlplane_store::NodeRehomePlanRow,
    entry: &chv_controlplane_store::NodeRehomePlanEntryRow,
    stage: &str,
    error: ChvError,
) -> Result<(), ChvError> {
    let code = match &error {
        ChvError::Precondition { code, .. } => code.clone(),
        _ => "MIGRATION_PRECONDITION_FAILED".to_string(),
    };
    let reason = error.to_string();
    warn!(
        node_id = %plan.node_id,
        plan_id = %plan.plan_id,
        operation_id = %row.operation_id,
        vm_id = %row.vm_id,
        migration_id = %row.migration_id,
        destination = %row.destination_node_id,
        refusal_code = %code,
        stage,
        generation = entry.generation,
        "dispatch-time re-home revalidation refused; failing closed before ticket/send"
    );
    let abort_error = core_abort_pre_send(
        orchestrator,
        row,
        validated,
        reason.clone(),
        "Failed",
        false,
    )
    .await;
    let repo = chv_controlplane_store::NodeRehomeRepository::new(orchestrator.store_pool().clone());
    core_sync_rehome_entry_after_refusal(&repo, &row.migration_id, &code, &reason).await;
    // Pre-send cleanup reports a generic MIGRATION_FAILED when the reason has
    // no MIGRATION_* token; preserve the dispatcher's typed authorization
    // refusal (for example DRAIN_BLOCKED) for callers. Cleanup-pending and
    // post-send ambiguity codes are never overwritten.
    match abort_error {
        ChvError::Precondition {
            code: abort_code,
            reason: abort_reason,
        } if abort_code == "MIGRATION_FAILED" && code != "MIGRATION_FAILED" => {
            Err(ChvError::Precondition {
                code,
                reason: abort_reason,
            })
        }
        other => Err(other),
    }
}

async fn core_refuse_rehome_dispatch_lookup_error(
    orchestrator: &Orchestrator,
    row: &chv_controlplane_store::MigrationRecord,
    validated: &crate::migration_core::ValidatedCoreMigrationRow,
    stage: &str,
    lookup_error: &str,
) -> Result<(), ChvError> {
    let code = "MIGRATION_PRECONDITION_FAILED".to_string();
    let reason = format!(
        "dispatch-time re-home binding lookup {stage} refused migration {}: failed to read \
         re-home binding: {lookup_error}; failing closed before ticket/send",
        row.migration_id
    );
    warn!(
        operation_id = %row.operation_id,
        vm_id = %row.vm_id,
        migration_id = %row.migration_id,
        destination = %row.destination_node_id,
        refusal_code = %code,
        stage,
        error = %lookup_error,
        "dispatch-time re-home binding lookup failed; failing closed before ticket/send"
    );
    let abort_error = core_abort_pre_send(
        orchestrator,
        row,
        validated,
        reason.clone(),
        "Failed",
        false,
    )
    .await;
    let repo = chv_controlplane_store::NodeRehomeRepository::new(orchestrator.store_pool().clone());
    core_sync_rehome_entry_after_refusal(&repo, &row.migration_id, &code, &reason).await;
    match abort_error {
        ChvError::Precondition {
            code: abort_code,
            reason: abort_reason,
        } if abort_code == "MIGRATION_FAILED" => Err(ChvError::Precondition {
            code,
            reason: abort_reason,
        }),
        other => Err(other),
    }
}

async fn core_sync_rehome_entry_after_refusal(
    repo: &chv_controlplane_store::NodeRehomeRepository,
    migration_id: &str,
    refusal_code: &str,
    refusal_reason: &str,
) {
    for attempt in 1..=3 {
        let binding = match repo.find_bound_entry_for_migration(migration_id).await {
            Ok(Some(binding)) => binding,
            Ok(None) => return,
            Err(error) => {
                warn!(
                    migration_id = %migration_id,
                    error = %error,
                    "failed to reload re-home binding after dispatch refusal"
                );
                return;
            }
        };
        let (plan, entry) = binding;
        if !matches!(entry.state.as_str(), "Migrating" | "NeedsAttention") {
            return;
        }
        let audit = crate::node_rehome::rehome_audit(
            "node_rehome.dispatch_revalidation_refused",
            &plan.plan_id,
            entry.operation_id.as_deref(),
            Some(serde_json::json!({
                "node_id": plan.node_id,
                "plan_id": plan.plan_id,
                "operation_id": entry.operation_id,
                "vm_id": entry.vm_id,
                "migration_id": migration_id,
                "destination_node_id": entry.destination_node_id,
                "refusal_code": refusal_code,
                "reason": refusal_reason,
                "generation": entry.generation,
            })),
            chv_controlplane_store::AUDIT_OUTCOME_FAILED,
        );
        let outcome = repo
            .converge_entry_from_migration(
                &chv_controlplane_store::ConvergeNodeRehomeEntryInput {
                    plan_id: plan.plan_id.clone(),
                    vm_id: entry.vm_id.clone(),
                    expected_entry_generation: entry.generation,
                    expected_plan_generation: plan.generation,
                    actor: Some("dispatch_revalidation".to_string()),
                },
                Some(&audit),
            )
            .await;
        match outcome {
            Ok(outcome) => {
                info!(
                    plan_id = %plan.plan_id,
                    vm_id = %entry.vm_id,
                    migration_id = %migration_id,
                    entry_state = %outcome.entry.state,
                    refusal_code = %refusal_code,
                    generation = outcome.entry.generation,
                    "re-home entry updated after dispatch-time refusal"
                );
                return;
            }
            Err(chv_controlplane_store::StoreError::StaleVersion { .. }) if attempt < 3 => {
                continue;
            }
            Err(error) => {
                // A binding mismatch cannot be converged through the migration
                // link (the store validates exact fences there). Still fail
                // closed by moving the in-flight entry and plan to
                // NeedsAttention so an operator sees the refused binding.
                warn!(
                    plan_id = %plan.plan_id,
                    vm_id = %entry.vm_id,
                    migration_id = %migration_id,
                    error = %error,
                    "failed to converge re-home entry after dispatch-time refusal; marking attention"
                );
                match repo
                    .mark_entry_needs_attention(
                        &chv_controlplane_store::MarkNodeRehomeEntryNeedsAttentionInput {
                            plan_id: plan.plan_id.clone(),
                            vm_id: entry.vm_id.clone(),
                            expected_entry_generation: entry.generation,
                            expected_plan_generation: plan.generation,
                            refusal_code: Some(refusal_code.to_string()),
                            refusal_reason: refusal_reason.to_string(),
                            actor: Some("dispatch_revalidation".to_string()),
                        },
                        Some(&audit),
                    )
                    .await
                {
                    Ok(_) => info!(
                        plan_id = %plan.plan_id,
                        vm_id = %entry.vm_id,
                        migration_id = %migration_id,
                        refusal_code = %refusal_code,
                        "re-home entry and plan marked NeedsAttention after dispatch-time refusal"
                    ),
                    Err(mark_error) => warn!(
                        plan_id = %plan.plan_id,
                        vm_id = %entry.vm_id,
                        migration_id = %migration_id,
                        error = %mark_error,
                        "failed to mark re-home entry NeedsAttention after dispatch-time refusal"
                    ),
                }
                return;
            }
        }
    }
}

/// Validate, prepare, and verify the owner-scoped uniform persisted handoff
/// epoch for a Core row. Any mismatch releases only this operation's tickets
/// and fails closed.
async fn core_prepare_handoff_tickets(
    orchestrator: &Orchestrator,
    row: &chv_controlplane_store::MigrationRecord,
    validated: &crate::migration_core::ValidatedCoreMigrationRow,
) -> Result<Vec<PreparedTicket>, ChvError> {
    let pool = orchestrator.store_pool();
    let dest_node = NodeId::new(&row.destination_node_id).map_err(|e| ChvError::Internal {
        reason: format!("invalid Core destination node id: {e}"),
    })?;
    let mut volume_ids = Vec::with_capacity(validated.definition.storage.len());
    for storage in &validated.definition.storage {
        let volume_id = ResourceId::new(storage.storage_ref.clone()).map_err(|e| {
            refusal(
                "MIGRATION_PRECONDITION_FAILED",
                format!(
                    "persisted destination definition has invalid volume id {:?}: {e}",
                    storage.storage_ref
                ),
            )
        })?;
        volume_ids.push(volume_id);
    }
    let handoff_owner = &validated.operation_ids.destination;
    let repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
    let leases = match repo
        .prepare_handoff_batch(&volume_ids, &dest_node, handoff_owner, now_ms())
        .await
    {
        Ok(leases) => leases,
        Err(chv_controlplane_store::VolumeLeaseError::Database(e)) => {
            return Err(ChvError::BackendUnavailable {
                backend: "controlplane-store".to_string(),
                reason: format!("Core volume lease batch commit failed: {e}"),
            })
        }
        Err(e) => {
            return Err(refusal(
                "MIGRATION_LEASE_CONFLICT",
                format!("cannot commit Core E+1 for every volume: {e}"),
            ))
        }
    };
    let mut tickets = Vec::with_capacity(leases.len());
    let mut invalid_reason = None;
    for lease in leases {
        if lease.handoff_epoch != Some(validated.handoff_epoch)
            || lease.state != chv_controlplane_store::LeaseState::HandoffPrepared
            || lease.handoff_operation_id.as_deref() != Some(handoff_owner.as_str())
        {
            invalid_reason = Some(format!(
                "volume {} ticket does not match persisted Core epoch {} / owner {}",
                lease.volume_id, validated.handoff_epoch, handoff_owner
            ));
            break;
        }
        tickets.push(PreparedTicket {
            volume_id: lease.volume_id,
            handoff_epoch: validated.handoff_epoch,
        });
    }
    if let Some(reason) = invalid_reason {
        let _ = repo
            .release_prepared_handoffs(handoff_owner, now_ms(), "Core handoff epoch mismatch")
            .await;
        return Err(refusal(
            "MIGRATION_LEASE_CONFLICT",
            format!("cannot commit one uniform persisted E+1 for every Core volume: {reason}"),
        ));
    }
    Ok(tickets)
}

fn core_tickets_from_definition(
    validated: &crate::migration_core::ValidatedCoreMigrationRow,
) -> Result<Vec<PreparedTicket>, ChvError> {
    validated
        .definition
        .storage
        .iter()
        .map(|storage| {
            ResourceId::new(storage.storage_ref.clone())
                .map(|volume_id| PreparedTicket {
                    volume_id,
                    handoff_epoch: validated.handoff_epoch,
                })
                .map_err(|e| {
                    refusal(
                        "MIGRATION_PRECONDITION_FAILED",
                        format!(
                            "persisted destination definition has invalid volume id {:?}: {e}",
                            storage.storage_ref
                        ),
                    )
                })
        })
        .collect()
}

async fn core_dispatch_destination(
    orchestrator: &Orchestrator,
    row: &chv_controlplane_store::MigrationRecord,
    validated: &crate::migration_core::ValidatedCoreMigrationRow,
    options: &chv_common::migration_tuning::MigrationSendOptions,
) -> Result<control_plane_node_api::control_plane_node_api::AckResponse, ChvError> {
    use control_plane_node_api::control_plane_node_api as proto;
    let mut client = core_connect_node(orchestrator, &row.destination_node_id).await?;
    let migration_generation = validated.require_migration_generation()?;
    let generation = migration_generation.to_string();
    let config = core_dispatch_config(orchestrator, "", options)?;
    client
        .migrate_vm_core(
            &row.destination_node_id,
            &row.vm_id,
            &generation,
            &row.source_node_id,
            &row.destination_node_id,
            config,
            &row.operation_id,
            Some("control-plane"),
            &row.migration_id,
            validated.placement_generation,
            validated.handoff_epoch,
            validated.destination_expected_vm_version,
            proto::MigrationRole::Destination,
            validated
                .report
                .destination_vm_definition_json
                .as_bytes()
                .to_vec(),
        )
        .await
        .map_err(|error| {
            if let ChvError::Precondition { code, reason } = &error {
                if let Some(mapped) = crate::hugepage::map_node_hugepage_refusal_code(code) {
                    return refusal(mapped, reason.clone());
                }
            }
            refusal(
                "MIGRATION_DEST_UNREACHABLE",
                format!("destination Core migrate dispatch failed: {error}"),
            )
        })
}

async fn core_dispatch_source(
    orchestrator: &Orchestrator,
    row: &chv_controlplane_store::MigrationRecord,
    validated: &crate::migration_core::ValidatedCoreMigrationRow,
    receiver_url: &str,
    options: &chv_common::migration_tuning::MigrationSendOptions,
) -> Result<control_plane_node_api::control_plane_node_api::AckResponse, ChvError> {
    use control_plane_node_api::control_plane_node_api as proto;
    let mut client = core_connect_node(orchestrator, &row.source_node_id).await?;
    let migration_generation = validated.require_migration_generation()?;
    let generation = migration_generation.to_string();
    let config = core_dispatch_config(orchestrator, receiver_url, options)?;
    client
        .migrate_vm_core(
            &row.source_node_id,
            &row.vm_id,
            &generation,
            &row.source_node_id,
            &row.destination_node_id,
            config,
            &row.operation_id,
            Some("control-plane"),
            &row.migration_id,
            validated.placement_generation,
            validated.handoff_epoch,
            validated.source_expected_vm_version,
            proto::MigrationRole::Source,
            Vec::new(),
        )
        .await
}

/// Poll a strict Core role observation until `predicate` holds. Fail-closed:
/// any transport/validation error or terminal/refused observation returns
/// immediately; only a valid AVAILABLE non-terminal observation keeps the
/// wait alive until the bounded deadline.
async fn core_wait_for_observation<F>(
    orchestrator: &Orchestrator,
    row: &chv_controlplane_store::MigrationRecord,
    validated: &crate::migration_core::ValidatedCoreMigrationRow,
    role: control_plane_node_api::control_plane_node_api::MigrationRole,
    timeout: Duration,
    what: &str,
    predicate: F,
) -> Result<crate::migration_core::ValidatedMigrationObservation, ChvError>
where
    F: Fn(&crate::migration_core::ValidatedMigrationObservation) -> bool,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let observation = core_observe_role(orchestrator, row, validated, role).await?;
        if predicate(&observation) {
            return Ok(observation);
        }
        if core_observation_is_failure(&observation) {
            return Err(refusal(
                "MIGRATION_CUTOVER_UNKNOWN",
                format!(
                    "{what} observed failure/refusal: operation_state={:?} local_phase={:?} code={:?} reason={:?}",
                    observation.operation_state,
                    observation.local_phase,
                    observation.operation_error_code,
                    observation.operation_error_message
                ),
            ));
        }
        // The executor still owns the row and is actively polling a valid
        // non-terminal Core operation. Refresh only freshness so a configured
        // stall timeout shorter than the bounded observation wait cannot let
        // the reaper terminalize a live Core execution; a dead executor stops
        // refreshing and is still reaped normally.
        core_touch_wait_progress(orchestrator.store_pool(), &row.migration_id).await;
        if tokio::time::Instant::now() >= deadline {
            return Err(refusal(
                "MIGRATION_CUTOVER_UNKNOWN",
                format!(
                    "{what} was not proven within {} ms (operation_state={:?} local_phase={:?})",
                    timeout.as_millis(),
                    observation.operation_state,
                    observation.local_phase
                ),
            ));
        }
        tokio::time::sleep(CORE_OBSERVATION_POLL).await;
    }
}

async fn core_wait_for_receiver_ready(
    orchestrator: &Orchestrator,
    row: &chv_controlplane_store::MigrationRecord,
    validated: &crate::migration_core::ValidatedCoreMigrationRow,
    timeout: Duration,
) -> Result<crate::migration_core::ValidatedMigrationObservation, ChvError> {
    core_wait_for_observation(
        orchestrator,
        row,
        validated,
        control_plane_node_api::control_plane_node_api::MigrationRole::Destination,
        timeout,
        "destination receiver readiness",
        core_observation_has_receiver_ready,
    )
    .await
}

async fn core_wait_for_cutover_proof(
    orchestrator: &Orchestrator,
    row: &chv_controlplane_store::MigrationRecord,
    validated: &crate::migration_core::ValidatedCoreMigrationRow,
    timeout: Duration,
) -> Result<crate::migration_core::ValidatedMigrationObservation, ChvError> {
    core_wait_for_observation(
        orchestrator,
        row,
        validated,
        control_plane_node_api::control_plane_node_api::MigrationRole::Source,
        timeout,
        "source cutover observation",
        core_observation_has_cutover,
    )
    .await
}

async fn core_wait_for_activation_proof(
    orchestrator: &Orchestrator,
    row: &chv_controlplane_store::MigrationRecord,
    validated: &crate::migration_core::ValidatedCoreMigrationRow,
    timeout: Duration,
) -> Result<crate::migration_core::ValidatedMigrationObservation, ChvError> {
    core_wait_for_observation(
        orchestrator,
        row,
        validated,
        control_plane_node_api::control_plane_node_api::MigrationRole::Destination,
        timeout,
        "destination activation observation",
        core_observation_has_activation,
    )
    .await
}

async fn core_activate_tickets(
    orchestrator: &Orchestrator,
    row: &chv_controlplane_store::MigrationRecord,
    validated: &crate::migration_core::ValidatedCoreMigrationRow,
) -> Result<(), ChvError> {
    let pool = orchestrator.store_pool();
    let dest_node = NodeId::new(&row.destination_node_id).map_err(|e| ChvError::Internal {
        reason: format!("invalid Core destination node id: {e}"),
    })?;
    let repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
    for ticket in core_tickets_from_definition(validated)? {
        let lease = repo
            .get(&ticket.volume_id)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!(
                    "failed to read Core lease for volume {}: {e}",
                    ticket.volume_id
                ),
            })?;
        match lease {
            Some(lease)
                if matches!(
                    lease.state,
                    chv_controlplane_store::LeaseState::Held
                        | chv_controlplane_store::LeaseState::HandoffActive
                ) && lease.owner_node_id == dest_node
                    && lease.epoch == validated.handoff_epoch =>
            {
                continue;
            }
            Some(lease)
                if lease.state == chv_controlplane_store::LeaseState::HandoffPrepared
                    && lease.handoff_operation_id.as_deref()
                        == Some(validated.operation_ids.destination.as_str())
                    && lease.handoff_epoch == Some(validated.handoff_epoch) => {}
            other => {
                return Err(refusal(
                    "MIGRATION_ACTIVATION_FAILED",
                    format!(
                        "Core handoff ticket for volume {} is not activatable at persisted epoch \
                         {} (found {:?})",
                        ticket.volume_id,
                        validated.handoff_epoch,
                        other.map(|lease| (lease.state, lease.epoch, lease.owner_node_id))
                    ),
                ));
            }
        }
        repo.activate(
            &ticket.volume_id,
            &dest_node,
            validated.handoff_epoch,
            true,
            now_ms(),
        )
        .await
        .map_err(|e| {
            refusal(
                "MIGRATION_ACTIVATION_FAILED",
                format!(
                    "volume {} at persisted Core epoch {}: {e}",
                    ticket.volume_id, validated.handoff_epoch
                ),
            )
        })?;
    }
    Ok(())
}

/// Execute the explicit Core-managed shared-storage migration lane from the
/// persisted Core row and its immutable fences. Idempotent across CP restart
/// at any phase: the row is re-read, durable markers decide what remains, and
/// the source send is never dispatched twice.
pub(crate) async fn execute_core_migration(
    orchestrator: &Orchestrator,
    row: &chv_controlplane_store::MigrationRecord,
    config: &crate::migration::MigrationConfig,
) -> Result<(), ChvError> {
    let pool = orchestrator.store_pool();
    let validated = match crate::migration_core::load_validated_core_migration_row(pool, row).await
    {
        Ok(validated) => validated,
        Err(error) => {
            let reason = format!(
                "MIGRATION_PRECONDITION_FAILED: persisted Core migration fence validation failed: \
                 {error}; parked NeedsAttention without cleanup or source resume"
            );
            let _ = core_park_needs_attention(
                pool,
                &row.migration_id,
                &reason,
                Some("needs_attention"),
            )
            .await;
            return Err(ChvError::Precondition {
                code: match error {
                    ChvError::Precondition { code, .. } => code,
                    _ => "MIGRATION_PRECONDITION_FAILED".to_string(),
                },
                reason,
            });
        }
    };
    let cidr = match orchestrator.migration_network_cidr() {
        Some(cidr) => cidr,
        None => {
            return Err(core_abort_pre_send(
                orchestrator,
                row,
                &validated,
                refusal(
                    "MIGRATION_NETWORK_UNISOLATED",
                    "control plane has no [migration] network_cidr; Core migration is refused",
                )
                .to_string(),
                "Failed",
                false,
            )
            .await)
        }
    };
    let dest_address = match migration_address(pool, &row.destination_node_id, cidr, now_ms()).await
    {
        Ok(address) => address,
        Err(error) => {
            return Err(core_abort_pre_send(
                orchestrator,
                row,
                &validated,
                error.to_string(),
                "Failed",
                false,
            )
            .await)
        }
    };
    let source_address = match migration_address(pool, &row.source_node_id, cidr, now_ms()).await {
        Ok(address) => address,
        Err(error) => {
            return Err(core_abort_pre_send(
                orchestrator,
                row,
                &validated,
                error.to_string(),
                "Failed",
                false,
            )
            .await)
        }
    };
    if source_address == dest_address {
        return Err(core_abort_pre_send(
            orchestrator,
            row,
            &validated,
            refusal(
                "MIGRATION_NETWORK_UNISOLATED",
                format!(
                    "source and destination both advertise {source_address}; each node needs its own migration address"
                ),
            )
            .to_string(),
            "Failed",
            false,
        )
        .await);
    }
    let deadline_unix_ms = orchestrator
        .migration_tls_policy()
        .transfer_deadline_unix_ms(now_ms(), config.total_timeout_seconds);
    if let Err(error) = crate::migration_tls::preflight_migration_tls(
        pool,
        orchestrator.migration_tls_policy(),
        &row.source_node_id,
        &row.destination_node_id,
        source_address,
        dest_address,
        deadline_unix_ms,
    )
    .await
    {
        return Err(core_abort_pre_send(
            orchestrator,
            row,
            &validated,
            error.to_string(),
            "Failed",
            false,
        )
        .await);
    }
    let migration_generation = validated.require_migration_generation()?;
    let plan = SharedPlan {
        volumes: validated
            .definition
            .storage
            .iter()
            .filter_map(|storage| ResourceId::new(storage.storage_ref.clone()).ok())
            .map(|volume_id| PlannedVolume { volume_id })
            .collect(),
        dest_address,
        generation: migration_generation.to_string(),
    };
    let receiver_ready_timeout = core_wait_timeout(config, CORE_RECEIVER_READY_TIMEOUT);
    let cutover_timeout = core_wait_timeout(config, CORE_CUTOVER_TIMEOUT);
    let activation_timeout = core_wait_timeout(config, CORE_ACTIVATION_PROOF_TIMEOUT);
    let repo = chv_controlplane_store::MigrationRepository::new(pool.clone());
    let mut row = core_refresh_row(orchestrator, &row.migration_id).await?;

    loop {
        match row.phase.as_str() {
            "Completed" => return Ok(()),
            "Failed" | "RolledBack" | "NeedsAttention" => {
                return Err(core_row_terminal_error(&row));
            }
            "Pending" | "PreflightPassed" => {
                let cancel = row.cancel_requested_at.is_some()
                    || matches!(row.core_cancel_state.as_str(), "requested" | "blocked");
                if cancel {
                    let error = core_abort_pre_send(
                        orchestrator,
                        &row,
                        &validated,
                        format!(
                            "Core migration {} cancelled before prepare",
                            row.migration_id
                        ),
                        "RolledBack",
                        true,
                    )
                    .await;
                    return Err(error);
                }
                core_rehome_dispatch_gate(
                    orchestrator,
                    &row,
                    &validated,
                    "before handoff ticket preparation",
                )
                .await?;
                let _tickets =
                    match core_prepare_handoff_tickets(orchestrator, &row, &validated).await {
                        Ok(tickets) => tickets,
                        Err(error) => {
                            return Err(core_abort_pre_send(
                                orchestrator,
                                &row,
                                &validated,
                                error.to_string(),
                                "Failed",
                                false,
                            )
                            .await)
                        }
                    };
                if row.phase == "Pending" {
                    let _ = core_transition_phase(
                        pool,
                        &row.migration_id,
                        "Pending",
                        "PreflightPassed",
                        None,
                    )
                    .await;
                }
                let transitioned = core_transition_phase(
                    pool,
                    &row.migration_id,
                    "PreflightPassed",
                    "Prepared",
                    None,
                )
                .await?;
                if !transitioned {
                    row = core_refresh_row(orchestrator, &row.migration_id).await?;
                    continue;
                }
                row = core_refresh_row(orchestrator, &row.migration_id).await?;
            }
            "Prepared" => {
                let receiver_ready = row.destination_receiver_ready_at.is_some();
                if !receiver_ready {
                    let cancel = row.cancel_requested_at.is_some()
                        || matches!(row.core_cancel_state.as_str(), "requested" | "blocked");
                    if cancel {
                        return Err(core_abort_pre_send(
                            orchestrator,
                            &row,
                            &validated,
                            format!(
                                "Core migration {} cancelled before receiver ready",
                                row.migration_id
                            ),
                            "RolledBack",
                            true,
                        )
                        .await);
                    }
                    core_rehome_dispatch_gate(
                        orchestrator,
                        &row,
                        &validated,
                        "before destination ticket preparation",
                    )
                    .await?;
                    // Guarantee replay owns the persisted uniform tickets before destination dispatch.
                    if let Err(error) =
                        core_prepare_handoff_tickets(orchestrator, &row, &validated).await
                    {
                        return Err(core_abort_pre_send(
                            orchestrator,
                            &row,
                            &validated,
                            error.to_string(),
                            "Failed",
                            false,
                        )
                        .await);
                    }
                    let mut dispatch_error = None;
                    match core_dispatch_destination(
                        orchestrator,
                        &row,
                        &validated,
                        &config.migration_options,
                    )
                    .await
                    {
                        Ok(ack) => {
                            if let Some(meta) = ack.result.as_ref() {
                                if meta
                                    .status
                                    .eq_ignore_ascii_case(chv_common::ACK_STATUS_FAILED)
                                {
                                    let raw_code =
                                        meta.error_code.split_whitespace().next().unwrap_or("");
                                    let code =
                                        crate::hugepage::map_node_hugepage_refusal_code(raw_code)
                                            .map(str::to_owned)
                                            .or_else(|| {
                                                (raw_code.starts_with("MIGRATION_")
                                                    && raw_code.len() > "MIGRATION_".len())
                                                .then(|| raw_code.to_owned())
                                            })
                                            .unwrap_or_else(|| {
                                                "MIGRATION_DEST_UNREACHABLE".to_owned()
                                            });
                                    let error = refusal(
                                        &code,
                                        format!(
                                            "destination Core migrate refused: {} {}",
                                            meta.error_code, meta.human_summary
                                        ),
                                    );
                                    return Err(core_abort_pre_send(
                                        orchestrator,
                                        &row,
                                        &validated,
                                        error.to_string(),
                                        "Failed",
                                        false,
                                    )
                                    .await);
                                }
                            }
                        }
                        Err(error) => {
                            // An UNAVAILABLE/timeout ack does not prove the
                            // destination failed: the operation may be
                            // journaled and still becoming ready. Observe
                            // durable role state before any pre-send cleanup;
                            // any refusal/timeout still checks the durable
                            // boundary in abort_pre_send and fails closed.
                            dispatch_error = Some(error);
                        }
                    }
                    let observation = match core_wait_for_receiver_ready(
                        orchestrator,
                        &row,
                        &validated,
                        receiver_ready_timeout,
                    )
                    .await
                    {
                        Ok(observation) => observation,
                        Err(error) => {
                            let reason = match dispatch_error {
                                Some(dispatch_error) => {
                                    format!("{dispatch_error}; {error}")
                                }
                                None => error.to_string(),
                            };
                            return Err(core_abort_pre_send(
                                orchestrator,
                                &row,
                                &validated,
                                reason,
                                "Failed",
                                false,
                            )
                            .await);
                        }
                    };
                    if observation.observation.receiver_ready_at.is_empty() {
                        return Err(core_abort_pre_send(
                            orchestrator,
                            &row,
                            &validated,
                            "destination receiver-ready observation omitted marker".to_string(),
                            "Failed",
                            false,
                        )
                        .await);
                    }
                    let marked = repo
                        .mark_core_destination_receiver_ready(&row.migration_id)
                        .await
                        .map_err(|e| ChvError::Internal {
                            reason: format!(
                                "failed to persist Core destination receiver-ready proof: {e}"
                            ),
                        })?;
                    if !marked {
                        row = core_refresh_row(orchestrator, &row.migration_id).await?;
                        if row.destination_receiver_ready_at.is_none() {
                            return Err(core_abort_pre_send(
                                orchestrator,
                                &row,
                                &validated,
                                "failed to durably record Core destination receiver-ready proof"
                                    .to_string(),
                                "Failed",
                                false,
                            )
                            .await);
                        }
                    } else {
                        row = core_refresh_row(orchestrator, &row.migration_id).await?;
                    }
                }
                // Recover the receiver URL. The ack from the original dispatch
                // may be gone after restart, so an idempotent destination
                // dispatch replay recovers the durable URL once receiver-ready.
                let mut receiver_url = String::new();
                if row.destination_receiver_ready_at.is_some() {
                    let replay = core_dispatch_destination(
                        orchestrator,
                        &row,
                        &validated,
                        &config.migration_options,
                    )
                    .await;
                    match replay {
                        Ok(ack) => {
                            if let Some(meta) = ack.result.as_ref() {
                                if meta
                                    .status
                                    .eq_ignore_ascii_case(chv_common::ACK_STATUS_FAILED)
                                {
                                    return Err(core_park_post_send_failure(
                                        pool,
                                        &row.migration_id,
                                        format!(
                                            "destination receiver replay refused after receiver-ready: {} {}",
                                            meta.error_code, meta.human_summary
                                        ),
                                    )
                                    .await);
                                }
                                receiver_url = meta.receiver_url.clone();
                            }
                        }
                        Err(error) => {
                            return Err(core_park_post_send_failure(
                                pool,
                                &row.migration_id,
                                format!(
                                    "destination receiver URL replay failed after durable \
                                     receiver-ready: {error}"
                                ),
                            )
                            .await)
                        }
                    }
                }
                if receiver_url.is_empty() {
                    return Err(core_park_post_send_failure(
                        pool,
                        &row.migration_id,
                        "MIGRATION_DEST_UNREACHABLE: destination replay carried no receiver_url",
                    )
                    .await);
                }
                if let Err(error) = validate_receiver_url(&plan, &receiver_url) {
                    return Err(core_park_post_send_failure(
                        pool,
                        &row.migration_id,
                        format!("destination receiver_url failed validation: {error}"),
                    )
                    .await);
                }
                let transitioned = core_transition_phase(
                    pool,
                    &row.migration_id,
                    "Prepared",
                    "Transferring",
                    None,
                )
                .await?;
                if !transitioned {
                    row = core_refresh_row(orchestrator, &row.migration_id).await?;
                    continue;
                }
                row = core_refresh_row(orchestrator, &row.migration_id).await?;
            }
            "Transferring" => {
                if row.send_invoked_at.is_some() {
                    if row.cancel_requested_at.is_some()
                        || matches!(row.core_cancel_state.as_str(), "requested" | "blocked")
                    {
                        return Err(core_park_post_send_failure(
                            pool,
                            &row.migration_id,
                            "MIGRATION_CUTOVER_UNKNOWN: Core migration cancel requested after \
                             durable send-invoked marker; no cleanup or rollback is permitted",
                        )
                        .await);
                    }
                    // Post-send restart: never dispatch source a second time.
                    // Poll strict source observation for durable cutover proof.
                    if row.destination_receiver_ready_at.is_none() {
                        return Err(core_park_post_send_failure(
                            pool,
                            &row.migration_id,
                            "MIGRATION_CUTOVER_UNKNOWN: send marker set without receiver-ready proof",
                        )
                        .await);
                    }
                    match core_wait_for_cutover_proof(
                        orchestrator,
                        &row,
                        &validated,
                        cutover_timeout,
                    )
                    .await
                    {
                        Ok(_) => {}
                        Err(error) => {
                            return Err(core_park_post_send_failure(
                                pool,
                                &row.migration_id,
                                error.to_string(),
                            )
                            .await)
                        }
                    }
                    let recorded =
                        repo.record_core_cutover(&row.migration_id)
                            .await
                            .map_err(|e| ChvError::Internal {
                                reason: format!("failed to record Core cutover proof: {e}"),
                            })?;
                    if !recorded {
                        row = core_refresh_row(orchestrator, &row.migration_id).await?;
                        if !matches!(row.phase.as_str(), "Cutover" | "Activating" | "Completed") {
                            return Err(core_park_post_send_failure(
                                pool,
                                &row.migration_id,
                                "failed to persist Core cutover proof",
                            )
                            .await);
                        }
                    }
                    if row.phase == "Transferring" {
                        let transitioned = core_transition_phase(
                            pool,
                            &row.migration_id,
                            "Transferring",
                            "Cutover",
                            None,
                        )
                        .await?;
                        if !transitioned {
                            row = core_refresh_row(orchestrator, &row.migration_id).await?;
                            continue;
                        }
                    }
                    row = core_refresh_row(orchestrator, &row.migration_id).await?;
                    continue;
                }
                if row.destination_receiver_ready_at.is_none() {
                    // Should not happen (Prepared records receiver-ready first);
                    // fail closed rather than dispatching the source without proof.
                    return Err(core_abort_pre_send(
                        orchestrator,
                        &row,
                        &validated,
                        "Core Transferring reached without durable destination receiver-ready proof"
                            .to_string(),
                        "Failed",
                        false,
                    )
                    .await);
                }
                let cancel = row.cancel_requested_at.is_some()
                    || matches!(row.core_cancel_state.as_str(), "requested" | "blocked");
                if cancel {
                    // Receiver is durably ready: pre-send cleanup/staging
                    // tombstone is forbidden; cancel cannot be confirmed from
                    // ack and must park NeedsAttention.
                    let reason = format!(
                        "MIGRATION_CUTOVER_UNKNOWN: Core migration {} cancel requested after \
                         durable destination receiver-ready; no cleanup or rollback is permitted",
                        row.migration_id
                    );
                    let _ = repo
                        .mark_core_cancel_needs_attention(&row.migration_id)
                        .await;
                    return Err(core_park_post_send_failure(pool, &row.migration_id, reason).await);
                }
                // Recover receiver URL from durable destination record via idempotent replay.
                let receiver_url = match core_dispatch_destination(
                    orchestrator,
                    &row,
                    &validated,
                    &config.migration_options,
                )
                .await
                {
                    Ok(ack) => ack
                        .result
                        .as_ref()
                        .map(|meta| meta.receiver_url.clone())
                        .unwrap_or_default(),
                    Err(error) => {
                        return Err(core_park_post_send_failure(
                            pool,
                            &row.migration_id,
                            format!(
                                "destination receiver URL replay failed before source send: {error}"
                            ),
                        )
                        .await)
                    }
                };
                if let Err(error) = validate_receiver_url(&plan, &receiver_url) {
                    return Err(core_park_post_send_failure(
                        pool,
                        &row.migration_id,
                        format!("destination receiver_url failed validation: {error}"),
                    )
                    .await);
                }
                core_rehome_dispatch_gate(orchestrator, &row, &validated, "before source send")
                    .await?;
                // Point of no return: durable send marker before source RPC.
                match repo.mark_core_send_invoked(&row.migration_id).await {
                    Ok(chv_controlplane_store::SendInvocation::Marked) => {}
                    Ok(chv_controlplane_store::SendInvocation::AlreadyMarked) => {
                        return Err(core_park_post_send_failure(
                            pool,
                            &row.migration_id,
                            "MIGRATION_CUTOVER_UNKNOWN: send-invoked marker was already set; \
                             refusing a second source dispatch",
                        )
                        .await);
                    }
                    Ok(chv_controlplane_store::SendInvocation::TerminalOrMissing) => {
                        return Err(core_park_post_send_failure(
                            pool,
                            &row.migration_id,
                            "Core migration row ended before source dispatch; refusing to send",
                        )
                        .await);
                    }
                    Err(error) => {
                        return Err(core_park_post_send_failure(
                            pool,
                            &row.migration_id,
                            format!("failed to persist Core send-invoked marker: {error}"),
                        )
                        .await);
                    }
                }
                row = core_refresh_row(orchestrator, &row.migration_id).await?;
                let source_result = core_dispatch_source(
                    orchestrator,
                    &row,
                    &validated,
                    &receiver_url,
                    &config.migration_options,
                )
                .await;
                match source_result {
                    Ok(ack) => {
                        if let Some(meta) = ack.result.as_ref() {
                            if meta
                                .status
                                .eq_ignore_ascii_case(chv_common::ACK_STATUS_FAILED)
                            {
                                return Err(core_park_post_send_failure(
                                    pool,
                                    &row.migration_id,
                                    format!(
                                        "MIGRATION_CUTOVER_UNKNOWN: source Core send failed after \
                                         send-invoked marker: {} {}",
                                        meta.error_code, meta.human_summary
                                    ),
                                )
                                .await);
                            }
                        }
                    }
                    Err(error) => {
                        return Err(core_park_post_send_failure(
                            pool,
                            &row.migration_id,
                            format!(
                                "MIGRATION_CUTOVER_UNKNOWN: source Core send dispatch unknown/failed \
                                 after send-invoked marker: {error}"
                            ),
                        )
                        .await);
                    }
                }
                match core_wait_for_cutover_proof(orchestrator, &row, &validated, cutover_timeout)
                    .await
                {
                    Ok(_) => {}
                    Err(error) => {
                        return Err(core_park_post_send_failure(
                            pool,
                            &row.migration_id,
                            error.to_string(),
                        )
                        .await)
                    }
                }
                let recorded = repo
                    .record_core_cutover(&row.migration_id)
                    .await
                    .map_err(|e| ChvError::Internal {
                        reason: format!("failed to record Core cutover proof: {e}"),
                    })?;
                if !recorded {
                    row = core_refresh_row(orchestrator, &row.migration_id).await?;
                    if !matches!(row.phase.as_str(), "Cutover" | "Activating" | "Completed") {
                        return Err(core_park_post_send_failure(
                            pool,
                            &row.migration_id,
                            "failed to persist Core cutover proof after source dispatch",
                        )
                        .await);
                    }
                }
                let transitioned =
                    core_transition_phase(pool, &row.migration_id, "Transferring", "Cutover", None)
                        .await?;
                if !transitioned {
                    row = core_refresh_row(orchestrator, &row.migration_id).await?;
                    if !matches!(row.phase.as_str(), "Cutover" | "Activating" | "Completed") {
                        return Err(core_park_post_send_failure(
                            pool,
                            &row.migration_id,
                            "Core migration left Transferring before Cutover could be recorded",
                        )
                        .await);
                    }
                    continue;
                }
                row = core_refresh_row(orchestrator, &row.migration_id).await?;
            }
            "Cutover" => {
                if row.cancel_requested_at.is_some()
                    || matches!(row.core_cancel_state.as_str(), "requested" | "blocked")
                {
                    return Err(core_park_post_send_failure(
                        pool,
                        &row.migration_id,
                        "MIGRATION_CUTOVER_UNKNOWN: Core migration cancel requested after \
                         durable cutover admission; no cleanup or rollback is permitted",
                    )
                    .await);
                }
                if row.cutover_at.is_none() {
                    let observation = match core_wait_for_cutover_proof(
                        orchestrator,
                        &row,
                        &validated,
                        cutover_timeout,
                    )
                    .await
                    {
                        Ok(observation) => observation,
                        Err(error) => {
                            return Err(core_park_post_send_failure(
                                pool,
                                &row.migration_id,
                                error.to_string(),
                            )
                            .await)
                        }
                    };
                    let _ = observation;
                    let recorded =
                        repo.record_core_cutover(&row.migration_id)
                            .await
                            .map_err(|e| ChvError::Internal {
                                reason: format!("failed to record Core cutover proof: {e}"),
                            })?;
                    if !recorded {
                        row = core_refresh_row(orchestrator, &row.migration_id).await?;
                        if row.cutover_at.is_none() {
                            return Err(core_park_post_send_failure(
                                pool,
                                &row.migration_id,
                                "failed to record Core cutover marker",
                            )
                            .await);
                        }
                    } else {
                        row = core_refresh_row(orchestrator, &row.migration_id).await?;
                    }
                }
                let transitioned =
                    core_transition_cutover_to_activating(pool, &row, &validated).await?;
                if !transitioned {
                    row = core_refresh_row(orchestrator, &row.migration_id).await?;
                    if !matches!(row.phase.as_str(), "Activating" | "Completed") {
                        return Err(core_park_post_send_failure(
                            pool,
                            &row.migration_id,
                            "MIGRATION_CUTOVER_UNKNOWN: Core migration left Cutover before guarded \
                             Activating transition; no volume was activated",
                        )
                        .await);
                    }
                    continue;
                }
                row = core_refresh_row(orchestrator, &row.migration_id).await?;
            }
            "Activating" => {
                if row.cancel_requested_at.is_some()
                    || matches!(row.core_cancel_state.as_str(), "requested" | "blocked")
                {
                    return Err(core_park_post_send_failure(
                        pool,
                        &row.migration_id,
                        "MIGRATION_CUTOVER_UNKNOWN: Core migration cancel requested after \
                         guarded Cutover->Activating transition; no cleanup or rollback is \
                         permitted",
                    )
                    .await);
                }
                if row.send_invoked_at.is_none()
                    || row.destination_receiver_ready_at.is_none()
                    || row.cutover_at.is_none()
                {
                    return Err(core_park_post_send_failure(
                        pool,
                        &row.migration_id,
                        "Core Activating entered without durable send/receiver/cutover proof",
                    )
                    .await);
                }
                if let Err(error) = core_activate_tickets(orchestrator, &row, &validated).await {
                    return Err(core_park_post_send_failure(
                        pool,
                        &row.migration_id,
                        error.to_string(),
                    )
                    .await);
                }
                if row.destination_activation_observed_at.is_none() {
                    match core_wait_for_activation_proof(
                        orchestrator,
                        &row,
                        &validated,
                        activation_timeout,
                    )
                    .await
                    {
                        Ok(_) => {}
                        Err(error) => {
                            return Err(core_park_post_send_failure(
                                pool,
                                &row.migration_id,
                                error.to_string(),
                            )
                            .await)
                        }
                    }
                    let marked = repo
                        .mark_core_destination_activation_observed(&row.migration_id)
                        .await
                        .map_err(|e| ChvError::Internal {
                            reason: format!(
                                "failed to record Core destination activation proof: {e}"
                            ),
                        })?;
                    if !marked {
                        row = core_refresh_row(orchestrator, &row.migration_id).await?;
                        if row.destination_activation_observed_at.is_none() {
                            return Err(core_park_post_send_failure(
                                pool,
                                &row.migration_id,
                                "failed to persist Core destination activation proof",
                            )
                            .await);
                        }
                    } else {
                        row = core_refresh_row(orchestrator, &row.migration_id).await?;
                    }
                }
                if row.destination_promoted_at.is_none() {
                    let dest_node =
                        NodeId::new(&row.destination_node_id).map_err(|e| ChvError::Internal {
                            reason: format!("invalid Core destination node id: {e}"),
                        })?;
                    let tickets = core_tickets_from_definition(&validated).map_err(|e| {
                        ChvError::Precondition {
                            code: "MIGRATION_ACTIVATION_FAILED".to_string(),
                            reason: e.to_string(),
                        }
                    })?;
                    if let Err(error) = wait_for_destination_promotion(
                        pool,
                        Some(&row.migration_id),
                        &dest_node,
                        &tickets,
                    )
                    .await
                    {
                        return Err(core_park_post_send_failure(
                            pool,
                            &row.migration_id,
                            error.to_string(),
                        )
                        .await);
                    }
                    let marked = repo
                        .mark_core_destination_promoted(&row.migration_id)
                        .await
                        .map_err(|e| ChvError::Internal {
                            reason: format!("failed to record Core destination promotion: {e}"),
                        })?;
                    if !marked {
                        row = core_refresh_row(orchestrator, &row.migration_id).await?;
                        if row.destination_promoted_at.is_none() {
                            return Err(core_park_post_send_failure(
                                pool,
                                &row.migration_id,
                                "failed to persist Core destination promotion proof",
                            )
                            .await);
                        }
                    } else {
                        row = core_refresh_row(orchestrator, &row.migration_id).await?;
                    }
                }
                let mut state = MigrationState {
                    migration_id: row.migration_id.clone(),
                    operation_id: row.operation_id.clone(),
                    vm_id: row.vm_id.clone(),
                    source_node_id: row.source_node_id.clone(),
                    dest_node_id: row.destination_node_id.clone(),
                    phase: crate::migration::MigrationPhase::Activating,
                    config: config.clone(),
                    bytes_transferred: 0,
                    total_bytes: 0,
                    convergence_round: 0,
                    dirty_blocks_remaining: 0,
                    expected_placement_generation: validated.placement_generation,
                };
                match complete_migration_atomically(pool, &mut state).await {
                    Ok(()) => {
                        notify_overlay_after_migration(
                            pool,
                            orchestrator.node_clients(),
                            orchestrator.agent_transport_config(),
                            &state,
                        )
                        .await;
                        return Ok(());
                    }
                    Err(error) => {
                        return Err(core_park_post_send_failure(
                            pool,
                            &row.migration_id,
                            format!("Core placement completion refused/failed: {error}"),
                        )
                        .await);
                    }
                }
            }
            other => {
                let reason = format!(
                    "MIGRATION_PRECONDITION_FAILED: Core migration {} has unsupported phase {other:?}",
                    row.migration_id
                );
                let _ = core_park_needs_attention(
                    pool,
                    &row.migration_id,
                    &reason,
                    Some("needs_attention"),
                )
                .await;
                return Err(ChvError::Precondition {
                    code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                    reason,
                });
            }
        }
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
    let handoff_owner = if row.migration_lane == crate::migration_core::MIGRATION_LANE_CORE {
        crate::migration_core::core_operation_ids(&row.migration_id)?.destination
    } else {
        row.operation_id.clone()
    };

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
        .bind(&handoff_owner)
        .fetch_optional(pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to read ticket for volume {volume_id}: {e}"),
        })?;
        let Some((ticket_destination, ticket_epoch, state, owner, live_epoch)) = grant else {
            return Ok(ForwardRecovery::Refused(format!(
                "MIGRATION_ACTIVATION_FAILED: volume {volume_id} has no live handoff grant \
                 owned by operation {handoff_owner}"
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

    if let Err(e) = wait_for_destination_promotion(pool, None, &dest_node, &tickets).await {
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
                     WHERE (m.destination_core_operation_id = l.handoff_operation_id
                            OR (m.operation_id = l.handoff_operation_id
                                AND (m.phase NOT IN
                                         ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
                                     OR COALESCE(m.migration_lane, 'legacy') != 'legacy')))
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
    use chv_controlplane_store::{LeasePurpose, NodeRepository, StorePool, VolumeLeaseRepository};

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
        .with_migration_tls_policy(crate::migration_tls::test_support::test_policy())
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

    #[test]
    fn core_migrate_config_carries_receiver_url_and_all_four_tuning_fields() {
        use chv_common::migration_tuning::{MigrationSendOptions, MigrationTimeoutStrategy};
        use control_plane_node_api::control_plane_node_api as proto;

        let defaults = MigrationSendOptions::default();
        let config = core_migrate_config("tcp://10.0.0.2:49152".to_string(), &defaults);
        assert_eq!(config.receiver_url, "tcp://10.0.0.2:49152");
        assert_eq!(
            config.mode,
            proto::MigrationMode::SharedStorageMemory as i32
        );
        assert_eq!(config.downtime_ms, Some(300));
        assert_eq!(config.timeout_s, Some(3600));
        assert_eq!(
            config.timeout_strategy,
            Some(proto::MigrationTimeoutStrategy::Cancel as i32)
        );
        assert_eq!(config.connections, Some(1));

        let overridden = MigrationSendOptions {
            downtime_ms: 750,
            timeout_s: 120,
            timeout_strategy: MigrationTimeoutStrategy::Ignore,
            connections: 4,
        };
        let config = core_migrate_config(String::new(), &overridden);
        assert_eq!(config.receiver_url, "");
        assert_eq!(config.downtime_ms, Some(750));
        assert_eq!(config.timeout_s, Some(120));
        assert_eq!(
            config.timeout_strategy,
            Some(proto::MigrationTimeoutStrategy::Ignore as i32)
        );
        assert_eq!(config.connections, Some(4));
    }

    #[tokio::test]
    async fn core_dispatch_config_injects_mandatory_tls_for_tcp_and_leaves_unix_unchanged() {
        use chv_common::migration_tuning::MigrationSendOptions;
        use control_plane_node_api::control_plane_node_api as proto;

        let pool = create_test_pool().await;
        let orchestrator =
            test_orchestrator(&pool, Some("10.44.0.0/24".parse().expect("valid cidr")));
        let options = MigrationSendOptions::default();
        let tcp = core_dispatch_config(&orchestrator, "tcp://10.44.0.12:49152", &options)
            .expect("TCP dispatch config gets mandatory TLS fields");
        assert_eq!(
            tcp.stream_security,
            proto::MigrationStreamSecurity::TlsRequired as i32
        );
        assert_eq!(
            tcp.migration_tls_ca_sha256,
            crate::migration_tls::test_support::TEST_CA_FINGERPRINT
        );
        assert_eq!(tcp.receiver_url, "tcp://10.44.0.12:49152");

        let unix = core_dispatch_config(&orchestrator, "unix:///tmp/chv-mig.sock", &options)
            .expect("unix stays unchanged");
        assert_eq!(
            unix.stream_security,
            proto::MigrationStreamSecurity::Unspecified as i32
        );
        assert!(unix.migration_tls_ca_sha256.is_empty());
        assert_eq!(unix.receiver_url, "unix:///tmp/chv-mig.sock");

        // Empty receiver_url is the destination role: tcp TLS is mandatory.
        let dest = core_dispatch_config(&orchestrator, "", &options)
            .expect("destination role gets mandatory TCP TLS fields");
        assert_eq!(
            dest.stream_security,
            proto::MigrationStreamSecurity::TlsRequired as i32
        );
        assert_eq!(
            dest.migration_tls_ca_sha256,
            crate::migration_tls::test_support::TEST_CA_FINGERPRINT
        );
    }

    #[tokio::test]
    async fn core_dispatch_config_refuses_tcp_without_configured_migration_ca() {
        use chv_common::migration_tuning::MigrationSendOptions;

        let pool = create_test_pool().await;
        let orchestrator = Orchestrator::new(
            pool.clone(),
            chv_controlplane_store::OperationRepository::new(pool.clone()),
            String::new(),
            "/kernel".to_string(),
            String::new(),
            crate::node_client_pool::NodeClientPool::new(),
            crate::convergence_metrics::new_shared(),
        )
        .with_migration_network_cidr(Some("10.44.0.0/24".parse().expect("valid cidr")));
        match core_dispatch_config(
            &orchestrator,
            "tcp://10.44.0.12:49152",
            &MigrationSendOptions::default(),
        ) {
            Err(ChvError::Precondition { code, .. }) => {
                assert_eq!(code, "MIGRATION_TLS_MATERIAL_MISSING")
            }
            other => panic!("expected MIGRATION_TLS_MATERIAL_MISSING, got {other:?}"),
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
        crate::migration_tls::test_support::seed_node_migration_tls(
            pool,
            node_id,
            advertise,
            chv_common::now_unix_ms(),
        )
        .await;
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
    async fn shared_preflight_refuses_missing_unsupported_expired_and_mismatched_tls() {
        use chv_common::migration_tls::MigrationTlsMetadata;

        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;
        let orchestrator = test_orchestrator(&pool, Some(cidr()));
        let dest = NodeId::new("node-b").unwrap();
        let now = chv_common::now_unix_ms();
        let metadata_repo =
            chv_controlplane_store::MigrationTlsMetadataRepository::new(pool.clone());
        let node_repo = NodeRepository::new(pool.clone());
        let original = metadata_repo
            .get(&dest)
            .await
            .unwrap()
            .expect("fixture metadata");

        let assert_refusal = |error: ChvError, expected: &str| match error {
            ChvError::Precondition { code, .. } => assert_eq!(code, expected),
            other => panic!("expected {expected}, got {other:?}"),
        };

        metadata_repo.delete(&dest).await.unwrap();
        assert_refusal(
            shared_preflight(&orchestrator, &state)
                .await
                .expect_err("missing metadata must refuse"),
            "MIGRATION_TLS_MATERIAL_MISSING",
        );

        metadata_repo
            .upsert(&dest, &original.metadata_json)
            .await
            .unwrap();
        node_repo
            .set_feature_capabilities(&dest, &[], now)
            .await
            .unwrap();
        assert_refusal(
            shared_preflight(&orchestrator, &state)
                .await
                .expect_err("missing capability must refuse"),
            "MIGRATION_TLS_UNSUPPORTED",
        );
        crate::migration_tls::test_support::seed_node_migration_tls(
            &pool,
            "node-b",
            "10.44.0.12",
            now,
        )
        .await;

        let mut expired: MigrationTlsMetadata =
            serde_json::from_str(&original.metadata_json).unwrap();
        expired.server_not_after_unix_ms = now - 1_000;
        metadata_repo
            .upsert(&dest, &serde_json::to_string(&expired).unwrap())
            .await
            .unwrap();
        assert_refusal(
            shared_preflight(&orchestrator, &state)
                .await
                .expect_err("expired material must refuse"),
            "MIGRATION_TLS_MATERIAL_EXPIRED",
        );

        let mut mismatched: MigrationTlsMetadata =
            serde_json::from_str(&original.metadata_json).unwrap();
        mismatched.ca_certificate_sha256 = "00".repeat(32);
        metadata_repo
            .upsert(&dest, &serde_json::to_string(&mismatched).unwrap())
            .await
            .unwrap();
        assert_refusal(
            shared_preflight(&orchestrator, &state)
                .await
                .expect_err("mismatched CA fingerprint must refuse"),
            "MIGRATION_TLS_TRUST_MISMATCH",
        );
    }

    #[tokio::test]
    async fn local_precopy_preflight_requires_tls_material_before_dispatch() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a", "10.44.0.11", "192.0.2.11").await;
        seed_node(&pool, "node-b", "10.44.0.12", "192.0.2.12").await;
        let policy = crate::migration_tls::test_support::test_policy();
        let deadline = chv_common::now_unix_ms() + 60_000;

        preflight_local_precopy_request(
            &pool,
            Some(cidr()),
            &policy,
            "vm-preflight",
            "node-a",
            "node-b",
            deadline,
        )
        .await
        .expect("valid local_precopy TLS metadata passes preflight");

        let dest = NodeId::new("node-b").unwrap();
        chv_controlplane_store::MigrationTlsMetadataRepository::new(pool.clone())
            .delete(&dest)
            .await
            .unwrap();
        match preflight_local_precopy_request(
            &pool,
            Some(cidr()),
            &policy,
            "vm-preflight",
            "node-a",
            "node-b",
            deadline,
        )
        .await
        {
            Err(ChvError::Precondition { code, .. }) => {
                assert_eq!(code, "MIGRATION_TLS_MATERIAL_MISSING")
            }
            other => panic!("expected MIGRATION_TLS_MATERIAL_MISSING, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn local_precopy_preserves_legacy_nat_and_overlay_pause_first_fallback() {
        let pool = create_test_pool().await;
        let _state = seed_valid_migration(&pool).await;
        sqlx::query(
            "INSERT INTO vm_nic_desired_state (nic_id, vm_id, network_id, mac_address, ip_address) \
             VALUES ('nic-a', 'vm-a', 'net-a', '02:00:00:00:00:01', '10.0.0.5')",
        )
        .execute(&pool)
        .await
        .expect("attach legacy NIC");
        let policy = crate::migration_tls::test_support::test_policy();
        let deadline = chv_common::now_unix_ms() + 60_000;

        // Legacy host-local bridge defaults (migratable=0, chv DHCP, no VLAN):
        // pause-first remains the documented fallback even though neither host
        // advertises vlan-access.
        preflight_local_precopy_request(
            &pool,
            Some(cidr()),
            &policy,
            "vm-a",
            "node-a",
            "node-b",
            deadline,
        )
        .await
        .expect("legacy bridge must remain admissible for local_precopy");

        // NAT is refused by shared-storage live migration, but pause-first is
        // the contract fallback and must not be newly rejected here.
        sqlx::query(
            "INSERT INTO network_desired_state (network_id, desired_generation, nat_enabled) \
             VALUES ('net-a', 1, 1)",
        )
        .execute(&pool)
        .await
        .expect("enable NAT");
        preflight_local_precopy_request(
            &pool,
            Some(cidr()),
            &policy,
            "vm-a",
            "node-a",
            "node-b",
            deadline,
        )
        .await
        .expect("NAT network must remain admissible for local_precopy");

        // Overlay/VXLAN likewise stays on the pause-first fallback path.
        sqlx::query("UPDATE network_desired_state SET nat_enabled = 0 WHERE network_id = 'net-a'")
            .execute(&pool)
            .await
            .expect("disable NAT");
        sqlx::query("UPDATE networks SET vni = 42 WHERE network_id = 'net-a'")
            .execute(&pool)
            .await
            .expect("make overlay");
        preflight_local_precopy_request(
            &pool,
            Some(cidr()),
            &policy,
            "vm-a",
            "node-a",
            "node-b",
            deadline,
        )
        .await
        .expect("overlay network must remain admissible for local_precopy");
    }

    #[tokio::test]
    async fn local_precopy_preflight_requires_vlan_access_on_source_and_destination() {
        let pool = create_test_pool().await;
        let _state = seed_valid_migration(&pool).await;
        seed_access_mode_network(&pool, true).await;
        let policy = crate::migration_tls::test_support::test_policy();
        let deadline = chv_common::now_unix_ms() + 60_000;

        // Source lacks vlan-access.
        set_uplink_capabilities(&pool, "node-a", &["bridge"]).await;
        set_uplink_capabilities(
            &pool,
            "node-b",
            &["bridge", "vlan-access", "vlan-uplink:eno1:mtu=9000"],
        )
        .await;
        let err = preflight_local_precopy_request(
            &pool,
            Some(cidr()),
            &policy,
            "vm-a",
            "node-a",
            "node-b",
            deadline,
        )
        .await
        .expect_err("local_precopy must refuse a source without vlan-access");
        let text = err.to_string();
        assert!(text.contains("MIGRATION_UNSUPPORTED_NETWORK"), "{text}");
        assert!(
            text.contains("source node node-a does not advertise vlan-access"),
            "{text}"
        );

        // Destination lacks vlan-access.
        set_uplink_capabilities(
            &pool,
            "node-a",
            &["bridge", "vlan-access", "vlan-uplink:eno1:mtu=9000"],
        )
        .await;
        set_uplink_capabilities(&pool, "node-b", &["bridge"]).await;
        let err = preflight_local_precopy_request(
            &pool,
            Some(cidr()),
            &policy,
            "vm-a",
            "node-a",
            "node-b",
            deadline,
        )
        .await
        .expect_err("local_precopy must refuse a destination without vlan-access");
        let text = err.to_string();
        assert!(text.contains("MIGRATION_UNSUPPORTED_NETWORK"), "{text}");
        assert!(
            text.contains("destination node node-b does not advertise vlan-access"),
            "{text}"
        );

        // Both advertise it with matching, sufficient uplink MTU: admissible.
        set_uplink_capabilities(
            &pool,
            "node-a",
            &["bridge", "vlan-access", "vlan-uplink:eno1:mtu=9000"],
        )
        .await;
        set_uplink_capabilities(
            &pool,
            "node-b",
            &["bridge", "vlan-access", "vlan-uplink:eno1:mtu=9000"],
        )
        .await;
        preflight_local_precopy_request(
            &pool,
            Some(cidr()),
            &policy,
            "vm-a",
            "node-a",
            "node-b",
            deadline,
        )
        .await
        .expect("both hosts with vlan-access and matching MTU pass local_precopy preflight");
    }

    #[tokio::test]
    async fn shared_preflight_refuses_v1_boot_architecture_mismatch() {
        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;
        let orchestrator = test_orchestrator(&pool, Some(cidr()));
        let digest = format!("sha256:{}", "d".repeat(64));

        sqlx::query("INSERT INTO images (image_id, display_name) VALUES ('img-arch', 'img-arch')")
            .execute(&pool)
            .await
            .expect("seed image");
        sqlx::query(
            "INSERT INTO image_boot_sets \
             (image_id, boot_set_digest, architecture, kernel_release, source_image_digest, \
              kernel_digest) \
             VALUES ('img-arch', ?, 'aarch64', '6.8', 'src', 'kern')",
        )
        .bind(&digest)
        .execute(&pool)
        .await
        .expect("seed boot set");

        // Direct-kernel v1 identity resolves the boot set architecture
        // (aarch64) and refuses destination node-b (x86_64) before journaling.
        sqlx::query(
            "UPDATE vm_desired_state SET boot_contract_version = 1, \
             boot_v1_mode = 'direct_kernel', boot_ref_digest = ?, \
             boot_cmdline = 'console=hvc0 root=/dev/vda1 rw' WHERE vm_id = 'vm-a'",
        )
        .bind(&digest)
        .execute(&pool)
        .await
        .expect("set direct-kernel identity");
        let error = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("wrong-architecture destination must refuse");
        match error {
            ChvError::Precondition { code, reason } => {
                assert_eq!(code, "MIGRATION_ARCHITECTURE_MISMATCH");
                assert!(reason.contains("aarch64"), "{reason}");
                assert!(reason.contains("x86_64"), "{reason}");
            }
            other => panic!("unexpected error: {other:?}"),
        }

        // Matching architecture (trimmed, case-insensitive) is allowed.
        sqlx::query(
            "UPDATE image_boot_sets SET architecture = '  X86_64 ' \
             WHERE image_id = 'img-arch' AND boot_set_digest = ?",
        )
        .bind(&digest)
        .execute(&pool)
        .await
        .expect("update boot set architecture");
        shared_preflight(&orchestrator, &state)
            .await
            .expect("matching direct-kernel architecture passes");

        // Firmware v1 identity uses boot_ref_architecture directly.
        sqlx::query(
            "UPDATE vm_desired_state SET boot_v1_mode = 'firmware', boot_cmdline = NULL, \
             boot_kernel_release = NULL, boot_ref_size_bytes = 4194304, \
             boot_ref_media_type = 'application/vnd.chv.boot.firmware', \
             boot_ref_architecture = 'AARCH64' WHERE vm_id = 'vm-a'",
        )
        .execute(&pool)
        .await
        .expect("set firmware identity");
        let error = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("wrong-architecture firmware destination must refuse");
        match error {
            ChvError::Precondition { code, reason } => {
                assert_eq!(code, "MIGRATION_ARCHITECTURE_MISMATCH");
                assert!(reason.contains("aarch64"), "{reason}");
            }
            other => panic!("unexpected error: {other:?}"),
        }

        sqlx::query(
            "UPDATE vm_desired_state SET boot_ref_architecture = ' x86_64 ' WHERE vm_id = 'vm-a'",
        )
        .execute(&pool)
        .await
        .expect("set matching firmware architecture");
        shared_preflight(&orchestrator, &state)
            .await
            .expect("matching firmware architecture passes");

        // Missing/blank destination architecture fails closed.
        sqlx::query("UPDATE node_inventory SET architecture = '   ' WHERE node_id = 'node-b'")
            .execute(&pool)
            .await
            .expect("blank destination architecture");
        let error = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("blank destination architecture must refuse");
        assert!(
            matches!(
                error,
                ChvError::Precondition { ref code, .. }
                    if code == "MIGRATION_ARCHITECTURE_MISMATCH"
            ),
            "{error:?}"
        );

        // Malformed/incomplete v1 rows and unresolved direct-kernel boot sets
        // fail closed with their own typed codes instead of waiving the
        // architecture gate or falling back to legacy dispatch.
        sqlx::query("UPDATE node_inventory SET architecture = 'x86_64' WHERE node_id = 'node-b'")
            .execute(&pool)
            .await
            .expect("restore destination architecture");
        sqlx::query(
            "UPDATE vm_desired_state SET boot_contract_version = 1, \
             boot_v1_mode = 'firmware', boot_ref_digest = NULL, \
             boot_cmdline = NULL, boot_kernel_release = NULL, \
             boot_ref_size_bytes = 4194304, \
             boot_ref_media_type = 'application/vnd.chv.boot.firmware', \
             boot_ref_architecture = NULL WHERE vm_id = 'vm-a'",
        )
        .execute(&pool)
        .await
        .expect("set incomplete firmware identity");
        let error = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("incomplete v1 identity must refuse");
        assert!(
            matches!(
                error,
                ChvError::Precondition { ref code, .. }
                    if code == "MIGRATION_BOOT_IDENTITY_INVALID"
            ),
            "{error:?}"
        );

        sqlx::query(
            "UPDATE vm_desired_state SET boot_contract_version = 1, \
             boot_v1_mode = 'direct_kernel', boot_ref_digest = ?, \
             boot_cmdline = 'console=hvc0 root=/dev/vda1 rw', \
             boot_kernel_release = NULL, boot_ref_size_bytes = NULL, \
             boot_ref_media_type = NULL, boot_ref_architecture = NULL \
             WHERE vm_id = 'vm-a'",
        )
        .bind(format!("sha256:{}", "e".repeat(64)))
        .execute(&pool)
        .await
        .expect("set unresolved direct-kernel identity");
        let error = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("unresolved direct-kernel boot set must refuse");
        assert!(
            matches!(
                error,
                ChvError::Precondition { ref code, .. }
                    if code == "MIGRATION_BOOT_ARCHITECTURE_UNRESOLVED"
            ),
            "{error:?}"
        );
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

        // #1398: a destination whose kernel lacks 8021q stops advertising
        // vlan-access (and its uplink caps). Preflight must refuse with the
        // typed network refusal before any destination dispatch/staging.
        set_uplink_capabilities(
            &pool,
            "node-a",
            &["bridge", "vlan-access", "vlan-uplink:eno1:mtu=9000"],
        )
        .await;
        set_uplink_capabilities(&pool, "node-b", &["bridge"]).await;
        let err = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("a destination without vlan-access must refuse");
        let text = err.to_string();
        assert!(text.contains("MIGRATION_UNSUPPORTED_NETWORK"), "{text}");
        assert!(
            text.contains("destination node node-b does not advertise vlan-access"),
            "{text}"
        );

        // The source must advertise it too.
        set_uplink_capabilities(&pool, "node-a", &["bridge"]).await;
        set_uplink_capabilities(
            &pool,
            "node-b",
            &["bridge", "vlan-access", "vlan-uplink:eno1:mtu=9000"],
        )
        .await;
        let err = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("a source without vlan-access must refuse");
        assert!(
            err.to_string()
                .contains("source node node-a does not advertise vlan-access"),
            "{err}"
        );

        // Both advertise vlan-access but no uplink MTU: never guessed.
        set_uplink_capabilities(&pool, "node-a", &["bridge", "vlan-access"]).await;
        set_uplink_capabilities(&pool, "node-b", &["bridge", "vlan-access"]).await;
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
        set_uplink_capabilities(
            &pool,
            "node-a",
            &["vlan-access", "vlan-uplink:eno1:mtu=1500"],
        )
        .await;
        let err = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("a network MTU larger than the uplink must refuse");
        assert!(err.to_string().contains("exceeds uplink"), "{err}");

        // Both 9000: the migration is admissible.
        set_uplink_capabilities(
            &pool,
            "node-a",
            &["vlan-access", "vlan-uplink:eno1:mtu=9000"],
        )
        .await;
        set_uplink_capabilities(
            &pool,
            "node-b",
            &["vlan-access", "vlan-uplink:eno1:mtu=9000"],
        )
        .await;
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

    #[tokio::test]
    async fn forward_recovery_core_finds_canonical_destination_handoff_owner() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a", "10.44.0.11", "192.0.2.11").await;
        seed_node(&pool, "node-b", "10.44.0.12", "192.0.2.12").await;
        seed_vm(&pool, "vm-core-fwd", "node-a", true, "Running").await;
        seed_volume(&pool, "vol-core-fwd", "vm-core-fwd", "nfs", "raw", true).await;

        let operation_id = "op-core-fwd";
        let migration_id = "mig-core-fwd";
        let ids = crate::migration_core::core_operation_ids(migration_id).unwrap();
        let source = NodeId::new("node-a").unwrap();
        let dest = NodeId::new("node-b").unwrap();
        let volume = ResourceId::new("vol-core-fwd").unwrap();
        let repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
        repo.acquire(
            &volume,
            &source,
            "source-core-fwd",
            LeasePurpose::Write,
            chv_common::now_unix_ms(),
        )
        .await
        .expect("source lease");
        let tickets = repo
            .prepare_handoff_batch(
                std::slice::from_ref(&volume),
                &dest,
                &ids.destination,
                chv_common::now_unix_ms(),
            )
            .await
            .expect("canonical Core ticket");
        let epoch = tickets[0].handoff_epoch.expect("handoff epoch");

        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_at)
               VALUES (?, 'idem-core-fwd', 'vm', 'vm-core-fwd', 'MigrateVm', 'Running',
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .bind(operation_id)
        .execute(&pool)
        .await
        .expect("insert operation");
        sqlx::query(
            r#"INSERT INTO migrations
                   (migration_id, operation_id, vm_id, source_node_id,
                    destination_node_id, phase, mode, migration_lane,
                    source_expected_vm_version, destination_expected_vm_version,
                    core_placement_generation, core_handoff_epoch,
                    source_core_operation_id, destination_core_operation_id,
                    started_at, updated_at, send_invoked_at, cutover_at)
               VALUES (?, ?, 'vm-core-fwd', 'node-a', 'node-b', 'Cutover',
                       'shared_storage_memory', 'core', 11, 1, 7, 8, ?, ?,
                       strftime('%Y-%m-%dT%H:%M:%SZ','now','-60 seconds'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .bind(migration_id)
        .bind(operation_id)
        .bind(&ids.source)
        .bind(&ids.destination)
        .execute(&pool)
        .await
        .expect("insert Core migration row");

        let promotion = {
            let pool = pool.clone();
            let volume = volume.clone();
            let dest = dest.clone();
            tokio::spawn(async move {
                let repo = chv_controlplane_store::VolumeLeaseRepository::new(pool);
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
                                    "op-dest-alive-core-fwd",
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
            .expect("read Core migration row")
            .expect("Core migration row exists");
        match forward_recover_post_cutover(&pool, &row)
            .await
            .expect("Core forward recovery runs")
        {
            ForwardRecovery::Refused(reason) => {
                assert!(
                    reason.contains("completing placement failed"),
                    "canonical ticket must be found and activated before Core completion guards: {reason}"
                );
                assert!(
                    !reason.contains("no live handoff grant"),
                    "canonical owner lookup must not miss the ticket: {reason}"
                );
            }
            ForwardRecovery::Completed => {
                panic!("Core forward recovery test omits durable completion markers")
            }
        }
        promotion.abort();
        let lease = repo.get(&volume).await.unwrap().unwrap();
        assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
        assert_eq!(lease.owner_node_id, dest);
        assert_eq!(lease.epoch, epoch);
        assert_eq!(
            lease.handoff_operation_id.as_deref(),
            Some(ids.destination.as_str())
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

    #[tokio::test]
    async fn orphan_sweep_never_releases_live_or_terminal_core_canonical_tickets() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a", "10.44.0.11", "192.0.2.11").await;
        seed_node(&pool, "node-b", "10.44.0.12", "192.0.2.12").await;
        seed_vm(&pool, "vm-a", "node-a", true, "Running").await;
        seed_volume(&pool, "vol-core-active", "vm-a", "nfs", "raw", true).await;
        seed_volume(&pool, "vol-core-terminal", "vm-a", "nfs", "raw", true).await;
        let source = NodeId::new("node-a").unwrap();
        let dest = NodeId::new("node-b").unwrap();
        let repo = chv_controlplane_store::VolumeLeaseRepository::new(pool.clone());
        for (migration_id, volume_id, phase) in [
            ("mig-core-active", "vol-core-active", "Prepared"),
            ("mig-core-terminal", "vol-core-terminal", "RolledBack"),
        ] {
            let volume = ResourceId::new(volume_id).unwrap();
            let owner = crate::migration_core::core_operation_ids(migration_id)
                .expect("Core operation ids")
                .destination;
            repo.acquire(
                &volume,
                &source,
                &format!("source-{migration_id}"),
                LeasePurpose::Write,
                chv_common::now_unix_ms(),
            )
            .await
            .expect("source lease");
            repo.prepare_handoff_batch(
                std::slice::from_ref(&volume),
                &dest,
                &owner,
                chv_common::now_unix_ms(),
            )
            .await
            .expect("Core canonical ticket");
            let cp_operation = format!("op-{migration_id}");
            sqlx::query(
                r#"INSERT INTO operations
                       (operation_id, idempotency_key, resource_kind, resource_id,
                        operation_type, status, requested_at)
                   VALUES (?, ?, 'vm', 'vm-a', 'MigrateVm', 'Running',
                           strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
            )
            .bind(&cp_operation)
            .bind(format!("idem-{migration_id}"))
            .execute(&pool)
            .await
            .expect("insert operation");
            let ids = crate::migration_core::core_operation_ids(migration_id).unwrap();
            sqlx::query(
                r#"INSERT INTO migrations
                       (migration_id, operation_id, vm_id, source_node_id,
                        destination_node_id, phase, mode, migration_lane,
                        source_expected_vm_version, destination_expected_vm_version,
                        core_placement_generation, core_handoff_epoch,
                        source_core_operation_id, destination_core_operation_id)
                   VALUES (?, ?, 'vm-a', 'node-a', 'node-b', ?,
                           'shared_storage_memory', 'core', 11, 1, 7, 8, ?, ?)"#,
            )
            .bind(migration_id)
            .bind(&cp_operation)
            .bind(phase)
            .bind(&ids.source)
            .bind(&ids.destination)
            .execute(&pool)
            .await
            .expect("insert Core migration");
        }

        assert_eq!(
            release_orphaned_handoff_tickets(&pool).await,
            0,
            "startup orphan sweep must never release Core canonical tickets"
        );
        const TERMINAL: [&str; 4] = ["Completed", "Failed", "RolledBack", "NeedsAttention"];
        for (migration_id, volume_id) in [
            ("mig-core-active", "vol-core-active"),
            ("mig-core-terminal", "vol-core-terminal"),
        ] {
            let owner = crate::migration_core::core_operation_ids(migration_id)
                .unwrap()
                .destination;
            assert_eq!(
                repo.release_prepared_handoffs_if_orphaned(
                    &owner,
                    &TERMINAL,
                    chv_common::now_unix_ms(),
                    "legacy orphan sweep",
                )
                .await
                .expect("guarded sweep"),
                0,
                "{migration_id} must be excluded from the legacy orphan sweep"
            );
            let lease = repo
                .get(&ResourceId::new(volume_id).unwrap())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                lease.state,
                chv_controlplane_store::LeaseState::HandoffPrepared
            );
            assert_eq!(lease.handoff_operation_id.as_deref(), Some(owner.as_str()));
            assert_eq!(lease.handoff_released_unix_ms, None);
        }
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

    // ---------------------------------------------------------------------
    // P7-5: Core-lane executor / orchestrator tests
    // ---------------------------------------------------------------------

    use control_plane_node_api::control_plane_node_api as proto;
    use std::sync::{Arc, Mutex};
    use tokio_stream::wrappers::UnixListenerStream;

    #[derive(Clone)]
    struct FakeCoreMigrationObservation {
        local_phase: String,
        active: bool,
        terminal: bool,
        send_invoked_at: String,
        receiver_ready_at: String,
        receive_started_at: String,
        receive_completed_at: String,
        cutover_observed_at: String,
        activation_observed_at: String,
        activated_at: String,
        refusal_code: String,
        refusal_reason: String,
        operation_state: i32,
        operation_error_code: String,
        operation_error_message: String,
    }

    impl FakeCoreMigrationObservation {
        fn source_default() -> Self {
            Self {
                local_phase: "transferring".to_string(),
                active: true,
                terminal: false,
                send_invoked_at: "2026-12-25T00:00:02Z".to_string(),
                receiver_ready_at: String::new(),
                receive_started_at: String::new(),
                receive_completed_at: String::new(),
                cutover_observed_at: "2026-12-25T00:00:03Z".to_string(),
                activation_observed_at: String::new(),
                activated_at: String::new(),
                refusal_code: String::new(),
                refusal_reason: String::new(),
                operation_state: proto::CoreOperationState::Succeeded as i32,
                operation_error_code: String::new(),
                operation_error_message: String::new(),
            }
        }

        fn destination_default() -> Self {
            Self {
                local_phase: "prepared".to_string(),
                active: true,
                terminal: false,
                send_invoked_at: String::new(),
                receiver_ready_at: "2026-12-25T00:00:01Z".to_string(),
                receive_started_at: "2026-12-25T00:00:02Z".to_string(),
                receive_completed_at: "2026-12-25T00:00:03Z".to_string(),
                cutover_observed_at: "2026-12-25T00:00:03Z".to_string(),
                activation_observed_at: "2026-12-25T00:00:04Z".to_string(),
                activated_at: "2026-12-25T00:00:04Z".to_string(),
                refusal_code: String::new(),
                refusal_reason: String::new(),
                operation_state: proto::CoreOperationState::Succeeded as i32,
                operation_error_code: String::new(),
                operation_error_message: String::new(),
            }
        }
    }

    struct FakeMigrateOutcome {
        failed: bool,
        failure_code: String,
        failure_summary: String,
        grpc_error: bool,
    }

    struct FakeCoreExecState {
        node_id: String,
        peer_node_id: String,
        placement_generation: u64,
        handoff_epoch: u64,
        observed_at_ms: i64,
        observe_status: i32,
        observe_version: u64,
        observe_power: String,
        receiver_url: String,
        migrate_outcome: Mutex<FakeMigrateOutcome>,
        cancel_cancelled: Mutex<bool>,
        cancel_outcome: Mutex<String>,
        cancel_grpc_error: bool,
        observation: Mutex<FakeCoreMigrationObservation>,
        migrate_requests: Mutex<Vec<proto::MigrateVmRequest>>,
        cancel_requests: Mutex<Vec<proto::CancelMigrationRequest>>,
        observe_requests: Mutex<Vec<proto::ObserveVmCoreStateRequest>>,
        status_requests: Mutex<Vec<proto::GetOperationStatusRequest>>,
        resume_requests: Mutex<Vec<proto::ResumeVmRequest>>,
    }

    impl FakeCoreExecState {
        fn source(observed_at_ms: i64) -> Arc<Self> {
            Arc::new(Self {
                node_id: "node-a".to_string(),
                peer_node_id: "node-b".to_string(),
                placement_generation: 7,
                handoff_epoch: 8,
                observed_at_ms,
                observe_status: proto::ObserveVmCoreStateStatus::Found as i32,
                observe_version: 11,
                observe_power: "running".to_string(),
                receiver_url: String::new(),
                migrate_outcome: Mutex::new(FakeMigrateOutcome {
                    failed: false,
                    failure_code: String::new(),
                    failure_summary: String::new(),
                    grpc_error: false,
                }),
                cancel_cancelled: Mutex::new(true),
                cancel_outcome: Mutex::new("cancelled".to_string()),
                cancel_grpc_error: false,
                observation: Mutex::new(FakeCoreMigrationObservation::source_default()),
                migrate_requests: Mutex::new(Vec::new()),
                cancel_requests: Mutex::new(Vec::new()),
                observe_requests: Mutex::new(Vec::new()),
                status_requests: Mutex::new(Vec::new()),
                resume_requests: Mutex::new(Vec::new()),
            })
        }

        fn destination(observed_at_ms: i64) -> Arc<Self> {
            Arc::new(Self {
                node_id: "node-b".to_string(),
                peer_node_id: "node-a".to_string(),
                placement_generation: 7,
                handoff_epoch: 8,
                observed_at_ms,
                observe_status: proto::ObserveVmCoreStateStatus::Absent as i32,
                observe_version: 0,
                observe_power: String::new(),
                receiver_url: "tcp://10.44.0.12:49152".to_string(),
                migrate_outcome: Mutex::new(FakeMigrateOutcome {
                    failed: false,
                    failure_code: String::new(),
                    failure_summary: String::new(),
                    grpc_error: false,
                }),
                cancel_cancelled: Mutex::new(true),
                cancel_outcome: Mutex::new("cancelled".to_string()),
                cancel_grpc_error: false,
                observation: Mutex::new(FakeCoreMigrationObservation::destination_default()),
                migrate_requests: Mutex::new(Vec::new()),
                cancel_requests: Mutex::new(Vec::new()),
                observe_requests: Mutex::new(Vec::new()),
                status_requests: Mutex::new(Vec::new()),
                resume_requests: Mutex::new(Vec::new()),
            })
        }

        fn set_migrate_failure(&self, code: &str, summary: &str) {
            let mut outcome = self
                .migrate_outcome
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            outcome.failed = true;
            outcome.failure_code = code.to_string();
            outcome.failure_summary = summary.to_string();
        }

        fn set_migrate_grpc_error(&self) {
            self.migrate_outcome
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .grpc_error = true;
        }

        fn set_observation(&self, observation: FakeCoreMigrationObservation) {
            *self.observation.lock().unwrap_or_else(|e| e.into_inner()) = observation;
        }

        fn set_cancel_outcome(&self, cancelled: bool, outcome: &str) {
            *self
                .cancel_cancelled
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = cancelled;
            *self
                .cancel_outcome
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = outcome.to_string();
        }

        fn migrate_requests(&self) -> Vec<proto::MigrateVmRequest> {
            self.migrate_requests
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        }

        fn cancel_requests(&self) -> Vec<proto::CancelMigrationRequest> {
            self.cancel_requests
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        }

        fn observe_requests(&self) -> Vec<proto::ObserveVmCoreStateRequest> {
            self.observe_requests
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        }

        fn status_requests(&self) -> Vec<proto::GetOperationStatusRequest> {
            self.status_requests
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        }

        fn resume_requests(&self) -> Vec<proto::ResumeVmRequest> {
            self.resume_requests
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        }
    }

    struct FakeCoreExecAgent {
        state: Arc<FakeCoreExecState>,
    }

    #[tonic::async_trait]
    impl proto::migration_control_service_server::MigrationControlService for FakeCoreExecAgent {
        async fn cancel_migration(
            &self,
            req: tonic::Request<proto::CancelMigrationRequest>,
        ) -> Result<tonic::Response<proto::CancelMigrationResponse>, tonic::Status> {
            let inner = req.into_inner();
            self.state
                .cancel_requests
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(inner);
            if self.state.cancel_grpc_error {
                return Err(tonic::Status::unavailable(
                    "fake Core cancel transport unavailable",
                ));
            }
            Ok(tonic::Response::new(proto::CancelMigrationResponse {
                cancelled: *self
                    .state
                    .cancel_cancelled
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()),
                outcome: self
                    .state
                    .cancel_outcome
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone(),
            }))
        }
    }

    macro_rules! mock_core_exec_agent_impl {
        ($($stub:ident($request:ty)),* $(,)?) => {
            #[tonic::async_trait]
            impl proto::lifecycle_service_server::LifecycleService for FakeCoreExecAgent {
                async fn snapshot_volume(
                    &self,
                    _request: tonic::Request<proto::SnapshotVolumeRequest>,
                ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn restore_volume(
                    &self,
                    _request: tonic::Request<proto::RestoreVolumeRequest>,
                ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn clone_volume(
                    &self,
                    _request: tonic::Request<proto::CloneVolumeRequest>,
                ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn ping_vmm(
                    &self,
                    _request: tonic::Request<proto::PingVmmRequest>,
                ) -> Result<tonic::Response<proto::PingVmmResponse>, tonic::Status> {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn migrate_vm(
                    &self,
                    request: tonic::Request<proto::MigrateVmRequest>,
                ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                    let inner = request.into_inner();
                    self.state
                        .migrate_requests
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(inner.clone());
                    let outcome = self
                        .state
                        .migrate_outcome
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if outcome.grpc_error {
                        return Err(tonic::Status::unavailable(
                            "fake Core migrate transport unavailable",
                        ));
                    }
                    let operation_id = inner
                        .meta
                        .as_ref()
                        .map(|meta| meta.operation_id.clone())
                        .unwrap_or_default();
                    let meta = if outcome.failed {
                        proto::ResultMeta {
                            operation_id,
                            status: chv_common::ACK_STATUS_FAILED.to_string(),
                            node_observed_generation: self
                                .state
                                .placement_generation
                                .to_string(),
                            error_code: outcome.failure_code.clone(),
                            human_summary: outcome.failure_summary.clone(),
                            receiver_url: String::new(),
                        }
                    } else {
                        proto::ResultMeta {
                            operation_id,
                            status: chv_common::ACK_STATUS_OK.to_string(),
                            node_observed_generation: self
                                .state
                                .placement_generation
                                .to_string(),
                            error_code: String::new(),
                            human_summary: "Core migrate accepted".to_string(),
                            receiver_url: self.state.receiver_url.clone(),
                        }
                    };
                    Ok(tonic::Response::new(proto::AckResponse { result: Some(meta) }))
                }

                async fn get_operation_status(
                    &self,
                    request: tonic::Request<proto::GetOperationStatusRequest>,
                ) -> Result<tonic::Response<proto::GetOperationStatusResponse>, tonic::Status>
                {
                    let inner = request.into_inner();
                    self.state
                        .status_requests
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(inner.clone());
                    let external_operation_id = inner
                        .meta
                        .as_ref()
                        .map(|meta| meta.operation_id.clone())
                        .unwrap_or_default();
                    let ids = crate::migration_core::core_operation_ids(&inner.migration_id)
                        .map_err(|e| tonic::Status::failed_precondition(e.to_string()))?;
                    let role_op_id = match proto::MigrationRole::try_from(inner.role) {
                        Ok(proto::MigrationRole::Source) => ids.source.clone(),
                        Ok(proto::MigrationRole::Destination) => ids.destination.clone(),
                        _ => {
                            return Err(tonic::Status::failed_precondition(
                                "fake Core status request has no role",
                            ))
                        }
                    };
                    let observation = self
                        .state
                        .observation
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    let migration = proto::MigrationObservation {
                        state: proto::MigrationObservationState::Available as i32,
                        migration_id: inner.migration_id.clone(),
                        role: inner.role,
                        core_operation_id: role_op_id.clone(),
                        vm_id: inner.subject_id.clone(),
                        peer_node_id: self.state.peer_node_id.clone(),
                        placement_generation: self.state.placement_generation,
                        handoff_epoch: self.state.handoff_epoch,
                        local_phase: observation.local_phase,
                        active: observation.active,
                        terminal: observation.terminal,
                        send_invoked_at: observation.send_invoked_at,
                        receiver_ready_at: observation.receiver_ready_at,
                        receive_started_at: observation.receive_started_at,
                        receive_completed_at: observation.receive_completed_at,
                        cutover_observed_at: observation.cutover_observed_at,
                        activation_observed_at: observation.activation_observed_at,
                        activated_at: observation.activated_at,
                        refusal_code: observation.refusal_code,
                        refusal_reason: observation.refusal_reason,
                        ..Default::default()
                    };
                    Ok(tonic::Response::new(proto::GetOperationStatusResponse {
                        result: Some(proto::ResultMeta {
                            operation_id: external_operation_id.clone(),
                            status: chv_common::ACK_STATUS_OK.to_string(),
                            node_observed_generation: self
                                .state
                                .placement_generation
                                .to_string(),
                            error_code: String::new(),
                            human_summary: "observed".to_string(),
                            receiver_url: String::new(),
                        }),
                        node_id: self.state.node_id.clone(),
                        operation: Some(proto::CoreOperationObservation {
                            state: observation.operation_state,
                            core_operation_id: role_op_id,
                            external_operation_id,
                            kind: inner.kind,
                            subject_id: inner.subject_id.clone(),
                            generation: inner.generation,
                            error_code: observation.operation_error_code,
                            error_message: observation.operation_error_message,
                            ..Default::default()
                        }),
                        migration: Some(migration),
                    }))
                }

                async fn observe_vm_core_state(
                    &self,
                    request: tonic::Request<proto::ObserveVmCoreStateRequest>,
                ) -> Result<tonic::Response<proto::ObserveVmCoreStateResponse>, tonic::Status>
                {
                    let inner = request.into_inner();
                    self.state
                        .observe_requests
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(inner.clone());
                    let operation_id = inner
                        .meta
                        .as_ref()
                        .map(|meta| meta.operation_id.clone())
                        .unwrap_or_default();
                    Ok(tonic::Response::new(proto::ObserveVmCoreStateResponse {
                        meta: Some(proto::ResultMeta {
                            operation_id,
                            status: chv_common::ACK_STATUS_OK.to_string(),
                            node_observed_generation: self.state.observe_version.to_string(),
                            error_code: String::new(),
                            human_summary: "observed".to_string(),
                            receiver_url: String::new(),
                        }),
                        node_id: self.state.node_id.clone(),
                        vm_id: inner.vm_id,
                        status: self.state.observe_status,
                        resource_version: self.state.observe_version,
                        requested_power_state: self.state.observe_power.clone(),
                        observed_power_state: self.state.observe_power.clone(),
                        observed_at_ms: self.state.observed_at_ms,
                        staging_migration_id: inner.staging_migration_id,
                        staging_operation_id: inner.staging_operation_id,
                        staging_role: inner.staging_role,
                        source_migration_id: String::new(),
                        source_operation_id: String::new(),
                        source_role: proto::MigrationRole::Unspecified as i32,
                    }))
                }

                async fn resume_vm(
                    &self,
                    request: tonic::Request<proto::ResumeVmRequest>,
                ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                    self.state
                        .resume_requests
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(request.into_inner());
                    Err(tonic::Status::failed_precondition(
                        "legacy resume_vm must never be called for a Core migration",
                    ))
                }

                async fn probe_volume_artifact(
                    &self,
                    _request: tonic::Request<proto::ProbeVolumeArtifactRequest>,
                ) -> Result<tonic::Response<proto::ProbeVolumeArtifactResponse>, tonic::Status>
                {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn stat_volume_snapshot(
                    &self,
                    _request: tonic::Request<proto::StatVolumeSnapshotRequest>,
                ) -> Result<tonic::Response<proto::StatVolumeSnapshotResponse>, tonic::Status>
                {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn get_volume_migration_status(
                    &self,
                    _request: tonic::Request<proto::GetVolumeMigrationStatusRequest>,
                ) -> Result<
                    tonic::Response<proto::VolumeMigrationStatusResponse>,
                    tonic::Status,
                > {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn commit_volume_migration(
                    &self,
                    _request: tonic::Request<proto::CommitVolumeMigrationRequest>,
                ) -> Result<
                    tonic::Response<proto::CommitVolumeMigrationResponse>,
                    tonic::Status,
                > {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn cancel_volume_migration(
                    &self,
                    _request: tonic::Request<proto::CancelVolumeMigrationRequest>,
                ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn close_volume_migration(
                    &self,
                    _request: tonic::Request<proto::CloseVolumeMigrationRequest>,
                ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                async fn destroy_volume_migration(
                    &self,
                    _request: tonic::Request<proto::DestroyVolumeMigrationRequest>,
                ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                    Err(tonic::Status::unimplemented("not exercised by this test"))
                }

                $(
                    async fn $stub(
                        &self,
                        _request: tonic::Request<$request>,
                    ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                        Err(tonic::Status::unimplemented("not exercised by this test"))
                    }
                )*
            }
        };
    }

    mock_core_exec_agent_impl!(
        create_vm(proto::CreateVmRequest),
        create_volume(proto::CreateVolumeRequest),
        delete_volume(proto::DeleteVolumeRequest),
        apply_network_policy(proto::ApplyNetworkPolicyRequest),
        start_vm(proto::StartVmRequest),
        stop_vm(proto::StopVmRequest),
        reboot_vm(proto::RebootVmRequest),
        delete_vm(proto::DeleteVmRequest),
        resize_vm(proto::ResizeVmRequest),
        pause_vm(proto::PauseVmRequest),
        power_button_vm(proto::PowerButtonVmRequest),
        inject_nmi_vm(proto::InjectNmiVmRequest),
        attach_volume(proto::AttachVolumeRequest),
        detach_volume(proto::DetachVolumeRequest),
        resize_volume(proto::ResizeVolumeRequest),
        delete_volume_snapshot(proto::DeleteVolumeSnapshotRequest),
        add_disk(proto::AddDiskRequest),
        remove_device(proto::RemoveDeviceRequest),
        add_net(proto::AddNetRequest),
        attach_network(proto::AttachNetworkRequest),
        detach_network(proto::DetachNetworkRequest),
        replace_network_attachment(proto::ReplaceNetworkAttachmentRequest),
        attach_iso_media(proto::AttachIsoMediaRequest),
        detach_iso_media(proto::DetachIsoMediaRequest),
        update_boot_order(proto::UpdateBootOrderRequest),
        resize_disk(proto::ResizeDiskRequest),
        snapshot_vm(proto::SnapshotVmRequest),
        restore_snapshot(proto::RestoreSnapshotRequest),
        coredump_vm(proto::CoredumpVmRequest),
        pause_node_scheduling(proto::PauseNodeSchedulingRequest),
        resume_node_scheduling(proto::ResumeNodeSchedulingRequest),
        drain_node(proto::DrainNodeRequest),
        enter_maintenance(proto::EnterMaintenanceRequest),
        exit_maintenance(proto::ExitMaintenanceRequest),
        remove_node(proto::RemoveNodeRequest),
        start_network(proto::StartNetworkRequest),
        stop_network(proto::StopNetworkRequest),
        restart_network(proto::RestartNetworkRequest),
        update_overlay(proto::UpdateOverlayRequest),
        send_gratuitous_arp(proto::SendGratuitousArpRequest),
        resolve_inspect_required_operation(proto::ResolveInspectRequiredOperationRequest),
        migrate_volume(proto::MigrateVolumeRequest),
    );

    fn spawn_core_exec_agent(
        socket: &std::path::Path,
        state: Arc<FakeCoreExecState>,
    ) -> tokio::task::JoinHandle<()> {
        let listener = tokio::net::UnixListener::bind(socket).expect("bind fake Core agent");
        let incoming = UnixListenerStream::new(listener);
        tokio::spawn(async move {
            let _ = tonic::transport::Server::builder()
                .add_service(
                    proto::lifecycle_service_server::LifecycleServiceServer::new(
                        FakeCoreExecAgent {
                            state: state.clone(),
                        },
                    ),
                )
                .add_service(
                    proto::migration_control_service_server::MigrationControlServiceServer::new(
                        FakeCoreExecAgent { state },
                    ),
                )
                .serve_with_incoming(incoming)
                .await;
        })
    }

    struct CoreExecHarness {
        _dir: tempfile::TempDir,
        pool: StorePool,
        orchestrator: Orchestrator,
        pattern: String,
        vm_id: String,
        operation_id: String,
        migration_id: String,
        report_definition_json: String,
        source_state: Arc<FakeCoreExecState>,
        dest_state: Arc<FakeCoreExecState>,
        source_server: tokio::task::JoinHandle<()>,
        dest_server: tokio::task::JoinHandle<()>,
    }

    impl Drop for CoreExecHarness {
        fn drop(&mut self) {
            self.source_server.abort();
            self.dest_server.abort();
        }
    }

    impl CoreExecHarness {
        fn config(&self, timeout_seconds: u32) -> crate::migration::MigrationConfig {
            crate::migration::MigrationConfig {
                mode: crate::migration::MigrationMode::SharedStorageMemory,
                total_timeout_seconds: timeout_seconds,
                ..Default::default()
            }
        }

        fn reaper(&self, stall_timeout_secs: i64) -> crate::migration_reaper::MigrationReaper {
            crate::migration_reaper::MigrationReaper::new(
                self.pool.clone(),
                crate::node_client_pool::NodeClientPool::new(),
                self.pattern.clone(),
            )
            .with_timeout_secs(stall_timeout_secs)
        }

        async fn age_row(&self, offset_secs: i64) {
            sqlx::query(
                "UPDATE migrations SET updated_at = \
                 strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ?) WHERE migration_id = ?",
            )
            .bind(format!("{offset_secs} seconds"))
            .bind(&self.migration_id)
            .execute(&self.pool)
            .await
            .expect("age Core migration row");
        }

        async fn row(&self) -> chv_controlplane_store::MigrationRecord {
            chv_controlplane_store::MigrationRepository::new(self.pool.clone())
                .get(&self.migration_id)
                .await
                .expect("read Core migration row")
                .expect("Core migration row exists")
        }

        async fn mark(&self, marker: &str) {
            let sql = match marker {
                "receiver_ready" => {
                    "UPDATE migrations SET destination_receiver_ready_at = \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE migration_id = ?"
                }
                "send_invoked" => {
                    "UPDATE migrations SET send_invoked_at = \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE migration_id = ?"
                }
                "cutover" => {
                    "UPDATE migrations SET cutover_at = \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE migration_id = ?"
                }
                "activation_observed" => {
                    "UPDATE migrations SET destination_activation_observed_at = \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE migration_id = ?"
                }
                "promoted" => {
                    "UPDATE migrations SET destination_promoted_at = \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE migration_id = ?"
                }
                other => panic!("unknown Core marker {other}"),
            };
            sqlx::query(sql)
                .bind(&self.migration_id)
                .execute(&self.pool)
                .await
                .expect("set Core migration marker");
        }

        async fn request_cancel(&self) {
            sqlx::query(
                "UPDATE migrations SET cancel_requested_at = \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'), core_cancel_state = 'requested' \
                 WHERE migration_id = ?",
            )
            .bind(&self.migration_id)
            .execute(&self.pool)
            .await
            .expect("request Core cancel");
        }

        fn destination_handoff_owner(&self) -> String {
            crate::migration_core::core_operation_ids(&self.migration_id)
                .expect("derive Core operation ids")
                .destination
        }

        async fn prepare_ticket(&self) {
            let repo = VolumeLeaseRepository::new(self.pool.clone());
            let volume = ResourceId::new("vol-1").expect("volume id");
            let dest = NodeId::new("node-b").expect("node id");
            repo.prepare_handoff_batch(
                std::slice::from_ref(&volume),
                &dest,
                &self.destination_handoff_owner(),
                now_ms(),
            )
            .await
            .expect("prepare Core handoff ticket");
        }

        async fn lease(&self) -> chv_controlplane_store::Lease {
            VolumeLeaseRepository::new(self.pool.clone())
                .get(&ResourceId::new("vol-1").expect("volume id"))
                .await
                .expect("read lease")
                .expect("lease exists")
        }

        fn spawn_promoter(&self) -> tokio::task::JoinHandle<()> {
            let pool = self.pool.clone();
            let valid_volume = ResourceId::new("vol-1").expect("volume id");
            let dest = NodeId::new("node-b").expect("node id");
            tokio::spawn(async move {
                let repo = VolumeLeaseRepository::new(pool);
                let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
                loop {
                    if let Ok(Some(lease)) = repo.get(&valid_volume).await {
                        if lease.state == chv_controlplane_store::LeaseState::HandoffActive
                            && lease.owner_node_id == dest
                            && lease.epoch == 8
                        {
                            let _ = repo
                                .acquire(
                                    &valid_volume,
                                    &dest,
                                    "core-exec-test-promote",
                                    LeasePurpose::Write,
                                    now_ms(),
                                )
                                .await;
                            break;
                        }
                    }
                    if tokio::time::Instant::now() >= deadline {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
        }
    }

    async fn new_core_exec_harness(vm_id: &str, phase: &str) -> CoreExecHarness {
        let pool = create_test_pool().await;
        let operation_id = format!("MigrateVm-{vm_id}");
        let migration_id = format!("mig-{operation_id}");
        seed_node(&pool, "node-a", "10.44.0.11", "192.0.2.11").await;
        seed_node(&pool, "node-b", "10.44.0.12", "192.0.2.12").await;
        seed_vm(&pool, vm_id, "node-a", true, "Running").await;
        sqlx::query("UPDATE vms SET placement_generation = 7 WHERE vm_id = ?")
            .bind(vm_id)
            .execute(&pool)
            .await
            .expect("set placement generation 7");
        seed_volume(&pool, "vol-1", vm_id, "nfs", "raw", true).await;
        let lease_repo = VolumeLeaseRepository::new(pool.clone());
        let volume = ResourceId::new("vol-1").expect("volume id");
        let source = NodeId::new("node-a").expect("node id");
        for epoch in 1..=7u64 {
            let lease = lease_repo
                .acquire(
                    &volume,
                    &source,
                    &format!("seed-core-source-{epoch}"),
                    LeasePurpose::Write,
                    now_ms(),
                )
                .await
                .expect("seed source lease");
            assert_eq!(lease.epoch, epoch);
            if epoch < 7 {
                lease_repo
                    .release(
                        &volume,
                        &source,
                        epoch,
                        now_ms(),
                        "advance Core test source epoch",
                    )
                    .await
                    .expect("release seed source lease");
            }
        }

        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, desired_generation, correlation_id,
                    requested_at, updated_at)
               VALUES (?, ?, 'vm', ?, 'MigrateVm', 'Running', 9000,
                       'source=node-a:dest=node-b:mode=shared_storage_memory:timeout=2',
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .bind(&operation_id)
        .bind(format!("request:{operation_id}"))
        .bind(vm_id)
        .execute(&pool)
        .await
        .expect("insert Core migration operation");

        let definition = crate::migration_core::tests::core_migration_test_definition(vm_id);
        let report_definition_json = serde_json::to_string(&definition).expect("definition json");
        let report_json = crate::migration_core::CoreMigrationPreflightReport::new(
            report_definition_json.clone(),
            7,
            11,
            1,
            8,
        )
        .to_json()
        .expect("preflight report json");
        let ids = crate::migration_core::core_operation_ids(&migration_id).expect("Core ids");
        let observed_at_ms = now_ms();
        chv_controlplane_store::MigrationRepository::new(pool.clone())
            .create_core_migration(&chv_controlplane_store::NewCoreMigration {
                migration_id: &migration_id,
                operation_id: &operation_id,
                vm_id,
                source_node_id: "node-a",
                destination_node_id: "node-b",
                source_expected_vm_version: 11,
                destination_expected_vm_version: 1,
                placement_generation: 7,
                handoff_epoch: 8,
                source_core_operation_id: &ids.source,
                destination_core_operation_id: &ids.destination,
                cancel_source_core_operation_id: &ids.cancel_source,
                cancel_destination_core_operation_id: &ids.cancel_destination,
                source_observed_at_ms: observed_at_ms,
                destination_observed_at_ms: observed_at_ms,
                preflight_report_json: Some(&report_json),
            })
            .await
            .expect("create Core migration row");
        sqlx::query("UPDATE migrations SET phase = ? WHERE migration_id = ?")
            .bind(phase)
            .bind(&migration_id)
            .execute(&pool)
            .await
            .expect("set initial Core phase");

        let dir = tempfile::tempdir().expect("tempdir");
        let pattern = dir
            .path()
            .join("{node_id}.sock")
            .to_string_lossy()
            .into_owned();
        let source_state = FakeCoreExecState::source(observed_at_ms);
        let dest_state = FakeCoreExecState::destination(observed_at_ms);
        let source_server =
            spawn_core_exec_agent(&dir.path().join("node-a.sock"), source_state.clone());
        let dest_server =
            spawn_core_exec_agent(&dir.path().join("node-b.sock"), dest_state.clone());
        let orchestrator = Orchestrator::new(
            pool.clone(),
            chv_controlplane_store::OperationRepository::new(pool.clone()),
            pattern.clone(),
            "/kernel".to_string(),
            String::new(),
            crate::node_client_pool::NodeClientPool::new(),
            crate::convergence_metrics::new_shared(),
        )
        .with_migration_network_cidr(Some(cidr()))
        .with_migration_tls_policy(crate::migration_tls::test_support::test_policy());

        CoreExecHarness {
            _dir: dir,
            pool,
            orchestrator,
            pattern,
            vm_id: vm_id.to_string(),
            operation_id,
            migration_id,
            report_definition_json,
            source_state,
            dest_state,
            source_server,
            dest_server,
        }
    }

    async fn seed_strict_rehome_node_facts(pool: &StorePool, source_desired_state: &str) {
        for (node_id, desired_state) in
            [("node-a", source_desired_state), ("node-b", "TenantReady")]
        {
            sqlx::query(
                "UPDATE nodes SET membership_state = 'active', removed_at = NULL \
                 WHERE node_id = ?",
            )
            .bind(node_id)
            .execute(pool)
            .await
            .expect("activate re-home node membership");
            sqlx::query(
                "INSERT INTO node_desired_state \
                 (node_id, desired_generation, desired_state, scheduling_paused) \
                 VALUES (?, 1, ?, 0) \
                 ON CONFLICT(node_id) DO UPDATE SET \
                     desired_generation = excluded.desired_generation, \
                     desired_state = excluded.desired_state, \
                     scheduling_paused = 0",
            )
            .bind(node_id)
            .bind(desired_state)
            .execute(pool)
            .await
            .expect("seed re-home desired state");
            sqlx::query(
                "UPDATE node_observed_state \
                    SET observed_state = 'TenantReady', health_status = 'healthy', \
                        last_seen_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                        observed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
                  WHERE node_id = ?",
            )
            .bind(node_id)
            .execute(pool)
            .await
            .expect("refresh re-home observed state");
            sqlx::query(
                "UPDATE node_inventory \
                    SET storage_classes = '[\"nfs\"]', \
                        network_capabilities = \
                            '[\"bridge\",\"vlan-access\",\"vlan-uplink:eno1:mtu=1500\"]', \
                        labels = '{\"cpu_baseline\":\"x86-64-v2\"}', \
                        authority_mode = 'core-managed', \
                        last_reported_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
                  WHERE node_id = ?",
            )
            .bind(node_id)
            .execute(pool)
            .await
            .expect("refresh re-home inventory facts");
        }
    }

    async fn new_bound_rehome_core_exec_harness(vm_id: &str, phase: &str) -> CoreExecHarness {
        use chv_controlplane_store::{
            AddNodeRehomePlanEntryInput, BindNodeRehomeMigrationInput, CreateNodeRehomePlanInput,
            NodeRehomeRepository, StartNodeRehomeEntryPreflightInput,
        };

        let harness = new_core_exec_harness(vm_id, phase).await;
        seed_strict_rehome_node_facts(&harness.pool, "Draining").await;
        let repo = NodeRehomeRepository::new(harness.pool.clone());
        let plan_id = format!("plan-rehome-{vm_id}");
        repo.create_or_reuse_plan(
            &CreateNodeRehomePlanInput {
                plan_id: plan_id.clone(),
                node_id: "node-a".to_string(),
                target_node_id: Some("node-b".to_string()),
                allow_workload_stop: false,
                requested_by: Some("operator".to_string()),
                reason: Some("strict re-home dispatch test".to_string()),
                operation_id: Some(harness.operation_id.clone()),
            },
            None,
        )
        .await
        .expect("create re-home plan");
        repo.add_entry(
            &AddNodeRehomePlanEntryInput {
                plan_id: plan_id.clone(),
                vm_id: vm_id.to_string(),
                requested_by: Some("operator".to_string()),
            },
            None,
        )
        .await
        .expect("add re-home entry");
        let pending = repo
            .get_entry(&plan_id, vm_id)
            .await
            .expect("read pending entry")
            .expect("pending entry exists");
        let preflighting = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: plan_id.clone(),
                    vm_id: vm_id.to_string(),
                    expected_generation: pending.generation,
                    actor: Some("test".to_string()),
                },
                None,
            )
            .await
            .expect("start re-home preflight");
        let bound = repo
            .bind_entry_migration(
                &BindNodeRehomeMigrationInput {
                    plan_id,
                    vm_id: vm_id.to_string(),
                    expected_generation: preflighting.generation,
                    destination_node_id: "node-b".to_string(),
                    migration_id: harness.migration_id.clone(),
                    operation_id: harness.operation_id.clone(),
                    placement_generation: 7,
                    source_expected_vm_version: 11,
                    destination_expected_vm_version: 1,
                    handoff_epoch: 8,
                    preflight_report_json: None,
                    actor: Some("test".to_string()),
                },
                None,
            )
            .await
            .expect("bind re-home entry to Core migration");
        assert_eq!(bound.state, "Migrating");
        harness
    }

    #[derive(Clone, Copy, Debug)]
    enum RehomeDispatchMutation {
        DestinationCapacity,
        CpuBaseline,
        DestinationHealth,
        AntiAffinity,
        DestinationConflict,
    }

    async fn apply_rehome_dispatch_mutation(
        harness: &CoreExecHarness,
        mutation: RehomeDispatchMutation,
    ) {
        match mutation {
            RehomeDispatchMutation::DestinationCapacity => {
                sqlx::query("UPDATE node_inventory SET cpu_count = 0 WHERE node_id = 'node-b'")
                    .execute(&harness.pool)
                    .await
                    .expect("starve destination capacity");
            }
            RehomeDispatchMutation::CpuBaseline => {
                sqlx::query(
                    "UPDATE node_inventory SET labels = '{\"cpu_baseline\":\"x86-64-v3\"}' \
                     WHERE node_id = 'node-b'",
                )
                .execute(&harness.pool)
                .await
                .expect("change destination CPU baseline");
            }
            RehomeDispatchMutation::DestinationHealth => {
                sqlx::query(
                    "UPDATE node_observed_state SET health_status = 'unhealthy' \
                     WHERE node_id = 'node-b'",
                )
                .execute(&harness.pool)
                .await
                .expect("make destination unhealthy");
            }
            RehomeDispatchMutation::AntiAffinity => {
                seed_vm(&harness.pool, "vm-aa-neighbor", "node-b", true, "Running").await;
                sqlx::query(
                    "INSERT INTO anti_affinity_groups (group_id, name, enforcement) \
                     VALUES ('aa-rehome-dispatch', 'rehome dispatch', 'hard')",
                )
                .execute(&harness.pool)
                .await
                .expect("seed anti-affinity group");
                sqlx::query(
                    "INSERT INTO anti_affinity_members (vm_id, group_id) \
                     VALUES (?, 'aa-rehome-dispatch')",
                )
                .bind(&harness.vm_id)
                .execute(&harness.pool)
                .await
                .expect("add migrating VM to anti-affinity group");
                sqlx::query(
                    "INSERT INTO anti_affinity_members (vm_id, group_id) \
                     VALUES ('vm-aa-neighbor', 'aa-rehome-dispatch')",
                )
                .execute(&harness.pool)
                .await
                .expect("add destination neighbor to anti-affinity group");
            }
            RehomeDispatchMutation::DestinationConflict => {
                sqlx::query("UPDATE vm_observed_state SET node_id = 'node-b' WHERE vm_id = ?")
                    .bind(&harness.vm_id)
                    .execute(&harness.pool)
                    .await
                    .expect("inject same-VM destination evidence");
            }
        }
    }

    async fn rehome_dispatch_audit_refusal_codes(pool: &StorePool) -> Vec<String> {
        let payloads: Vec<String> = sqlx::query_scalar("SELECT payload FROM audit_outbox")
            .fetch_all(pool)
            .await
            .expect("read audit outbox payloads");
        payloads
            .into_iter()
            .filter_map(|payload| {
                let payload: serde_json::Value =
                    serde_json::from_str(&payload).expect("audit payload JSON");
                if payload["action"].as_str() != Some("node_rehome.dispatch_revalidation_refused") {
                    return None;
                }
                let metadata_raw = payload["metadata"].as_str()?;
                let metadata: serde_json::Value =
                    serde_json::from_str(metadata_raw).expect("audit metadata JSON");
                metadata["refusal_code"].as_str().map(str::to_string)
            })
            .collect()
    }

    fn expect_precondition_code(err: ChvError, expected: &str) {
        match err {
            ChvError::Precondition { code, .. } => assert_eq!(code, expected),
            other => panic!("expected precondition {expected}, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn core_executor_happy_path_dispatches_once_and_completes_placement() {
        let harness = new_core_exec_harness("vm-core-happy", "PreflightPassed").await;
        let row = harness.row().await;
        let promoter = harness.spawn_promoter();
        let result = execute_core_migration(&harness.orchestrator, &row, &harness.config(5)).await;
        promoter.abort();
        result.expect("Core migration happy path completes");

        let row = harness.row().await;
        assert_eq!(row.phase, "Completed");
        assert_eq!(row.migration_lane, "core");
        assert_eq!(row.error_message, None);
        assert_eq!(row.core_cleanup_pending, 0);
        assert_eq!(row.core_cancel_state, "none");
        assert!(row.send_invoked_at.is_some());
        assert!(row.destination_receiver_ready_at.is_some());
        assert!(row.cutover_at.is_some());
        assert!(row.destination_activation_observed_at.is_some());
        assert!(row.destination_promoted_at.is_some());

        let (node_id, placement_generation): (String, i64) =
            sqlx::query_as("SELECT node_id, placement_generation FROM vms WHERE vm_id = ?")
                .bind(&harness.vm_id)
                .fetch_one(&harness.pool)
                .await
                .expect("read VM placement");
        assert_eq!(node_id, "node-b");
        assert_eq!(placement_generation, 8);
        let target_node_id: String =
            sqlx::query_scalar("SELECT target_node_id FROM vm_desired_state WHERE vm_id = ?")
                .bind(&harness.vm_id)
                .fetch_one(&harness.pool)
                .await
                .expect("read desired target");
        assert_eq!(target_node_id, "node-b");

        let lease = harness.lease().await;
        assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
        assert_eq!(lease.owner_node_id.as_str(), "node-b");
        assert_eq!(lease.epoch, 8);

        let destination_requests = harness.dest_state.migrate_requests();
        assert!(!destination_requests.is_empty());
        let destination_request = destination_requests.last().expect("destination request");
        assert_eq!(
            destination_request
                .meta
                .as_ref()
                .map(|meta| meta.operation_id.as_str()),
            Some(harness.operation_id.as_str())
        );
        assert_eq!(
            destination_request
                .meta
                .as_ref()
                .map(|meta| meta.desired_state_version.as_str()),
            Some("9000"),
            "Core dispatch carries the global migration generation, not placement generation"
        );
        assert_eq!(destination_request.migration_id, harness.migration_id);
        assert_eq!(destination_request.vm_id, harness.vm_id);
        assert_eq!(destination_request.source_node_id, "node-a");
        assert_eq!(destination_request.destination_node_id, "node-b");
        assert_eq!(destination_request.expected_placement_generation, 7);
        assert_eq!(destination_request.handoff_epoch, 8);
        assert_eq!(destination_request.expected_vm_version, 1);
        assert_eq!(
            destination_request.role,
            proto::MigrationRole::Destination as i32
        );
        let destination_config = destination_request.config.as_ref().expect("config");
        assert_eq!(
            destination_config.mode,
            proto::MigrationMode::SharedStorageMemory as i32
        );
        assert!(destination_config.receiver_url.is_empty());
        assert!(!destination_config.pause_first);
        assert!(destination_config.volume_authorizations.is_empty());
        assert_eq!(
            serde_json::from_slice::<cellhv_core_types::VmDefinition>(
                &destination_request.destination_vm_definition_json
            )
            .expect("canonical destination definition"),
            serde_json::from_str::<cellhv_core_types::VmDefinition>(
                &harness.report_definition_json
            )
            .expect("expected definition")
        );

        let source_requests = harness.source_state.migrate_requests();
        assert_eq!(
            source_requests.len(),
            1,
            "source send is dispatched exactly once"
        );
        let source_request = &source_requests[0];
        assert_eq!(
            source_request
                .meta
                .as_ref()
                .map(|meta| meta.operation_id.as_str()),
            Some(harness.operation_id.as_str())
        );
        assert_eq!(
            source_request
                .meta
                .as_ref()
                .map(|meta| meta.desired_state_version.as_str()),
            Some("9000"),
            "Core source dispatch carries the same global migration generation"
        );
        assert_eq!(source_request.expected_vm_version, 11);
        assert_eq!(source_request.role, proto::MigrationRole::Source as i32);
        assert!(source_request.destination_vm_definition_json.is_empty());
        let source_config = source_request.config.as_ref().expect("config");
        assert_eq!(source_config.receiver_url, "tcp://10.44.0.12:49152");
        assert_eq!(
            source_config.mode,
            proto::MigrationMode::SharedStorageMemory as i32
        );
        assert!(!source_config.pause_first);
        assert!(source_config.volume_authorizations.is_empty());

        assert!(harness.source_state.resume_requests().is_empty());
        assert!(harness.dest_state.resume_requests().is_empty());
        let status_requests = harness.source_state.status_requests();
        assert!(!status_requests.is_empty());
        assert!(status_requests.iter().all(|req| {
            req.migration_id == harness.migration_id
                && req.role == proto::MigrationRole::Source as i32
                && req.generation == 9000
                && req.kind == proto::CoreOperationKind::MigrateVmSource as i32
        }));
    }

    #[tokio::test]
    async fn core_dispatch_revalidation_refuses_bound_rehome_on_destination_changes() {
        let cases = [
            (
                RehomeDispatchMutation::DestinationCapacity,
                "MIGRATION_DEST_CAPACITY",
                "vm-core-rehome-capacity",
            ),
            (
                RehomeDispatchMutation::CpuBaseline,
                "MIGRATION_CPU_INCOMPATIBLE",
                "vm-core-rehome-cpu",
            ),
            (
                RehomeDispatchMutation::DestinationHealth,
                "MIGRATION_DEST_UNREACHABLE",
                "vm-core-rehome-health",
            ),
            (
                RehomeDispatchMutation::AntiAffinity,
                "MIGRATION_ANTI_AFFINITY",
                "vm-core-rehome-anti-affinity",
            ),
            (
                RehomeDispatchMutation::DestinationConflict,
                "MIGRATION_DEST_CONFLICT",
                "vm-core-rehome-conflict",
            ),
        ];
        for (mutation, expected_code, vm_id) in cases {
            let harness = new_bound_rehome_core_exec_harness(vm_id, "PreflightPassed").await;
            apply_rehome_dispatch_mutation(&harness, mutation).await;
            let row = harness.row().await;
            let err = execute_core_migration(&harness.orchestrator, &row, &harness.config(2))
                .await
                .expect_err("strict re-home dispatch revalidation must refuse");
            expect_precondition_code(err, expected_code);

            let row = harness.row().await;
            assert_eq!(row.phase, "Failed", "{mutation:?}");
            assert_eq!(row.send_invoked_at, None, "{mutation:?}");
            assert_eq!(row.destination_receiver_ready_at, None, "{mutation:?}");
            assert_eq!(row.core_cleanup_pending, 0, "{mutation:?}");
            assert_eq!(row.core_cancel_state, "none", "{mutation:?}");
            assert!(
                row.error_message
                    .as_deref()
                    .is_some_and(|message| message.contains(expected_code)),
                "{mutation:?}: {:?}",
                row.error_message
            );
            assert!(
                harness.source_state.migrate_requests().is_empty(),
                "{mutation:?}: refused dispatch must never send source"
            );
            assert!(
                harness.dest_state.migrate_requests().is_empty(),
                "{mutation:?}: refused dispatch must never prepare destination"
            );
            let lease = harness.lease().await;
            assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
            assert_eq!(lease.owner_node_id.as_str(), "node-a");
            assert_eq!(lease.epoch, 7);
            assert_eq!(lease.handoff_destination_node_id, None);
            assert_eq!(lease.handoff_released_unix_ms, None);

            let plan_id = format!("plan-rehome-{vm_id}");
            let repo = chv_controlplane_store::NodeRehomeRepository::new(harness.pool.clone());
            let entry = repo
                .get_entry(&plan_id, vm_id)
                .await
                .expect("read bound entry")
                .expect("bound entry exists");
            assert_eq!(entry.state, "RolledBack", "{mutation:?}: {entry:?}");
            assert_eq!(
                entry.migration_id.as_deref(),
                Some(harness.migration_id.as_str())
            );
            assert!(
                entry
                    .error_message
                    .as_deref()
                    .is_some_and(|message| message.contains(expected_code)),
                "{mutation:?}: refused entry must retain truthful reason: {:?}",
                entry.error_message
            );
            let plan = repo
                .get_plan(&plan_id)
                .await
                .expect("read plan")
                .expect("plan exists");
            assert_eq!(
                plan.state, "Active",
                "{mutation:?}: non-terminal refusal keeps plan Active"
            );
            assert_eq!(
                rehome_dispatch_audit_refusal_codes(&harness.pool).await,
                vec![expected_code.to_string()],
                "{mutation:?}: dispatch refusal audit must carry typed code"
            );
            assert_ne!(
                operation_outcome(&harness.pool, &harness.operation_id)
                    .await
                    .0,
                "Succeeded",
                "{mutation:?}: refused migration operation must not be Succeeded"
            );
        }
    }

    #[tokio::test]
    async fn core_dispatch_revalidation_refuses_prepared_ticket_and_releases_it() {
        let harness =
            new_bound_rehome_core_exec_harness("vm-core-rehome-prepared", "Prepared").await;
        harness.prepare_ticket().await;
        assert_eq!(
            harness.lease().await.state,
            chv_controlplane_store::LeaseState::HandoffPrepared
        );
        apply_rehome_dispatch_mutation(&harness, RehomeDispatchMutation::DestinationCapacity).await;
        let row = harness.row().await;
        let err = execute_core_migration(&harness.orchestrator, &row, &harness.config(2))
            .await
            .expect_err("prepared re-home migration must revalidate before dispatch");
        expect_precondition_code(err, "MIGRATION_DEST_CAPACITY");
        let row = harness.row().await;
        assert_eq!(row.phase, "Failed");
        assert_eq!(row.send_invoked_at, None);
        assert_eq!(row.destination_receiver_ready_at, None);
        assert_eq!(row.core_cleanup_pending, 0);
        assert!(harness.source_state.migrate_requests().is_empty());
        assert!(harness.dest_state.migrate_requests().is_empty());
        let lease = harness.lease().await;
        assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
        assert_eq!(lease.owner_node_id.as_str(), "node-a");
        assert_eq!(lease.epoch, 7);
        assert_eq!(lease.handoff_destination_node_id, None);
        assert!(lease.handoff_released_unix_ms.is_some());
        let repo = chv_controlplane_store::NodeRehomeRepository::new(harness.pool.clone());
        let entry = repo
            .get_entry(
                "plan-rehome-vm-core-rehome-prepared",
                "vm-core-rehome-prepared",
            )
            .await
            .expect("read entry")
            .expect("entry exists");
        assert_eq!(entry.state, "RolledBack");
        assert_eq!(
            rehome_dispatch_audit_refusal_codes(&harness.pool).await,
            vec!["MIGRATION_DEST_CAPACITY".to_string()]
        );
    }

    #[tokio::test]
    async fn core_dispatch_revalidation_before_source_send_fails_closed_without_send() {
        let harness =
            new_bound_rehome_core_exec_harness("vm-core-rehome-before-send", "Transferring").await;
        harness.prepare_ticket().await;
        harness.mark("receiver_ready").await;
        apply_rehome_dispatch_mutation(&harness, RehomeDispatchMutation::DestinationConflict).await;
        let row = harness.row().await;
        let err = execute_core_migration(&harness.orchestrator, &row, &harness.config(2))
            .await
            .expect_err("receiver-ready pre-send revalidation must fail closed");
        expect_precondition_code(err, "MIGRATION_CUTOVER_UNKNOWN");
        let row = harness.row().await;
        assert_eq!(row.phase, "NeedsAttention");
        assert_eq!(row.core_cancel_state, "needs_attention");
        assert_eq!(
            row.send_invoked_at, None,
            "source send marker must stay unset"
        );
        assert!(row.destination_receiver_ready_at.is_some());
        assert_eq!(row.core_cleanup_pending, 0);
        assert_eq!(row.core_cleanup_error, None);
        assert!(
            row.error_message.as_deref().is_some_and(|message| {
                message.contains("MIGRATION_CUTOVER_UNKNOWN")
                    && message.contains("MIGRATION_DEST_CONFLICT")
                    && message.contains("dispatch-time re-home revalidation")
            }),
            "receiver-ready refusal must preserve the underlying preflight diagnosis: {:?}",
            row.error_message
        );
        assert!(
            harness.source_state.migrate_requests().is_empty(),
            "refusal before the send transition must never dispatch the source"
        );
        assert!(
            harness.source_state.cancel_requests().is_empty(),
            "receiver-ready pre-send refusal must not rollback/cancel the source"
        );
        assert!(
            harness.dest_state.cancel_requests().is_empty(),
            "receiver-ready pre-send refusal must not rollback/cancel the destination"
        );
        assert!(harness.source_state.resume_requests().is_empty());
        assert!(harness.dest_state.resume_requests().is_empty());
        let lease = harness.lease().await;
        assert_eq!(
            lease.state,
            chv_controlplane_store::LeaseState::HandoffPrepared
        );
        assert_eq!(lease.handoff_released_unix_ms, None);
        let stop_rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE operation_type = 'StopVm'")
                .fetch_one(&harness.pool)
                .await
                .expect("count StopVm operations");
        assert_eq!(stop_rows, 0, "rehome refusal must never stop the VM");
        let repo = chv_controlplane_store::NodeRehomeRepository::new(harness.pool.clone());
        let entry = repo
            .get_entry(
                "plan-rehome-vm-core-rehome-before-send",
                "vm-core-rehome-before-send",
            )
            .await
            .expect("read entry")
            .expect("entry exists");
        assert_eq!(entry.state, "NeedsAttention");
        assert_eq!(
            entry.refusal_code.as_deref(),
            Some("MIGRATION_NEEDS_ATTENTION")
        );
        assert!(
            entry
                .refusal_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("MIGRATION_DEST_CONFLICT")),
            "entry must retain the underlying preflight refusal: {:?}",
            entry.refusal_reason
        );
        let plan = repo
            .get_plan("plan-rehome-vm-core-rehome-before-send")
            .await
            .expect("read plan")
            .expect("plan exists");
        assert_eq!(plan.state, "NeedsAttention");
        assert!(
            plan.refusal_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("MIGRATION_DEST_CONFLICT")),
            "plan must retain the underlying preflight refusal: {:?}",
            plan.refusal_reason
        );
        assert_eq!(
            rehome_dispatch_audit_refusal_codes(&harness.pool).await,
            vec!["MIGRATION_DEST_CONFLICT".to_string()],
            "audit must retain the specific underlying preflight refusal code"
        );

        // Replaying the terminal NeedsAttention row must not redispatch the
        // source or convert the ambiguity into rollback/cleanup.
        let err = execute_core_migration(&harness.orchestrator, &row, &harness.config(2))
            .await
            .expect_err("NeedsAttention row is terminal");
        expect_precondition_code(err, "MIGRATION_CUTOVER_UNKNOWN");
        assert!(harness.source_state.migrate_requests().is_empty());
        assert!(harness.source_state.cancel_requests().is_empty());
    }

    #[tokio::test]
    async fn core_rehome_dispatch_gate_requires_exact_active_plan_and_binding() {
        let harness =
            new_bound_rehome_core_exec_harness("vm-core-rehome-cancelled", "PreflightPassed").await;
        let plan_id = "plan-rehome-vm-core-rehome-cancelled";
        sqlx::query(
            "UPDATE node_rehome_plans SET cancel_requested_at = \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), cancel_requested_by = 'operator', \
                 cancel_reason = 'operator cancelled' \
             WHERE plan_id = ?",
        )
        .bind(plan_id)
        .execute(&harness.pool)
        .await
        .expect("mark plan cancel requested");
        let row = harness.row().await;
        let err = execute_core_migration(&harness.orchestrator, &row, &harness.config(2))
            .await
            .expect_err("cancelled plan must not authorize migration dispatch");
        expect_precondition_code(err, "DRAIN_BLOCKED");
        let row = harness.row().await;
        assert_eq!(row.phase, "Failed");
        assert_eq!(row.send_invoked_at, None);
        assert!(harness.source_state.migrate_requests().is_empty());
        assert!(harness.dest_state.migrate_requests().is_empty());
        let lease = harness.lease().await;
        assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
        assert_eq!(lease.owner_node_id.as_str(), "node-a");
        let repo = chv_controlplane_store::NodeRehomeRepository::new(harness.pool.clone());
        let entry = repo
            .get_entry(plan_id, "vm-core-rehome-cancelled")
            .await
            .expect("read entry")
            .expect("entry exists");
        assert_eq!(entry.state, "RolledBack");
        assert_eq!(
            rehome_dispatch_audit_refusal_codes(&harness.pool).await,
            vec!["DRAIN_BLOCKED".to_string()]
        );

        // A corrupted/mismatched entry fence can no longer converge through
        // the migration link; dispatch still fails closed and marks both the
        // entry and plan NeedsAttention for an operator.
        let harness =
            new_bound_rehome_core_exec_harness("vm-core-rehome-fence", "PreflightPassed").await;
        let plan_id = "plan-rehome-vm-core-rehome-fence";
        sqlx::query("DROP TRIGGER trg_node_rehome_plan_entries_binding_immutable")
            .execute(&harness.pool)
            .await
            .expect("drop test binding immutability trigger");
        sqlx::query(
            "UPDATE node_rehome_plan_entries SET handoff_epoch = 99 \
             WHERE plan_id = ? AND vm_id = 'vm-core-rehome-fence'",
        )
        .bind(plan_id)
        .execute(&harness.pool)
        .await
        .expect("corrupt bound entry fence");
        let row = harness.row().await;
        let err = execute_core_migration(&harness.orchestrator, &row, &harness.config(2))
            .await
            .expect_err("mismatched binding must not authorize migration dispatch");
        expect_precondition_code(err, "MIGRATION_PRECONDITION_FAILED");
        let row = harness.row().await;
        assert_eq!(row.phase, "Failed");
        assert_eq!(row.send_invoked_at, None);
        assert!(harness.source_state.migrate_requests().is_empty());
        assert!(harness.dest_state.migrate_requests().is_empty());
        let lease = harness.lease().await;
        assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
        assert_eq!(lease.owner_node_id.as_str(), "node-a");
        let repo = chv_controlplane_store::NodeRehomeRepository::new(harness.pool.clone());
        let entry = repo
            .get_entry(plan_id, "vm-core-rehome-fence")
            .await
            .expect("read entry")
            .expect("entry exists");
        assert_eq!(entry.state, "NeedsAttention");
        assert_eq!(
            entry.refusal_code.as_deref(),
            Some("MIGRATION_PRECONDITION_FAILED")
        );
        let plan = repo
            .get_plan(plan_id)
            .await
            .expect("read plan")
            .expect("plan exists");
        assert_eq!(plan.state, "NeedsAttention");
        assert_eq!(
            rehome_dispatch_audit_refusal_codes(&harness.pool).await,
            vec!["MIGRATION_PRECONDITION_FAILED".to_string()]
        );
    }

    #[tokio::test]
    async fn bound_rehome_post_send_ambiguity_parks_needs_attention_without_rollback_or_stop() {
        let harness =
            new_bound_rehome_core_exec_harness("vm-core-rehome-post-send", "Prepared").await;
        harness.source_state.set_migrate_grpc_error();
        let row = harness.row().await;
        let err = execute_core_migration(&harness.orchestrator, &row, &harness.config(2))
            .await
            .expect_err("source send transport error after send marker is ambiguous");
        expect_precondition_code(err, "MIGRATION_CUTOVER_UNKNOWN");
        let row = harness.row().await;
        assert_eq!(row.phase, "NeedsAttention");
        assert_eq!(row.core_cancel_state, "needs_attention");
        assert_eq!(row.core_cleanup_pending, 0);
        assert_eq!(row.core_cleanup_error, None);
        assert!(row.send_invoked_at.is_some());
        assert!(row.destination_receiver_ready_at.is_some());
        assert_eq!(row.cutover_at, None);
        assert_eq!(harness.source_state.migrate_requests().len(), 1);
        assert!(harness.source_state.cancel_requests().is_empty());
        assert!(harness.dest_state.cancel_requests().is_empty());
        assert!(harness.source_state.resume_requests().is_empty());
        assert!(harness.dest_state.resume_requests().is_empty());
        let lease = harness.lease().await;
        assert_eq!(
            lease.state,
            chv_controlplane_store::LeaseState::HandoffPrepared
        );
        assert_eq!(
            lease.handoff_operation_id.as_deref(),
            Some(harness.destination_handoff_owner().as_str())
        );
        assert_eq!(lease.handoff_released_unix_ms, None);
        let stop_rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE operation_type = 'StopVm'")
                .fetch_one(&harness.pool)
                .await
                .expect("count StopVm operations");
        assert_eq!(stop_rows, 0);

        let lifecycle = crate::LifecycleServiceImplementation::new(
            chv_controlplane_store::NodeRepository::new(harness.pool.clone()),
            chv_controlplane_store::OperationRepository::new(harness.pool.clone()),
            chv_controlplane_store::EventRepository::new(harness.pool.clone()),
            chv_controlplane_store::DesiredStateRepository::new(harness.pool.clone()),
        )
        .with_migration_network_cidr(Some(cidr()))
        .with_migration_tls_policy(crate::migration_tls::test_support::test_policy());
        let report = crate::NodeRehomeService::new(lifecycle)
            .observe_outcomes(chv_common::now_unix_ms())
            .await
            .expect("observe converges post-send ambiguity");
        assert!(report.converged_entries >= 1, "{report:?}");
        let repo = chv_controlplane_store::NodeRehomeRepository::new(harness.pool.clone());
        let entry = repo
            .get_entry(
                "plan-rehome-vm-core-rehome-post-send",
                "vm-core-rehome-post-send",
            )
            .await
            .expect("read entry")
            .expect("entry exists");
        assert_eq!(entry.state, "NeedsAttention");
        assert_eq!(
            entry.refusal_code.as_deref(),
            Some("MIGRATION_NEEDS_ATTENTION")
        );
        let plan = repo
            .get_plan("plan-rehome-vm-core-rehome-post-send")
            .await
            .expect("read plan")
            .expect("plan exists");
        assert_eq!(plan.state, "NeedsAttention");
        assert!(plan.node_empty_proof_observed_at_ms.is_none());
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM operations WHERE operation_type = 'StopVm'",
            )
            .fetch_one(&harness.pool)
            .await
            .expect("count StopVm operations after observe"),
            0
        );
    }

    #[tokio::test]
    async fn ordinary_p7_5_migration_is_not_gated_by_rehome_preflight() {
        let harness = new_core_exec_harness("vm-core-ordinary-ungated", "PreflightPassed").await;
        // Make the destination fail strict re-home health/authority semantics;
        // an ordinary P7-5 migration has no bound re-home entry and must not
        // evaluate re-home preflight at all.
        sqlx::query(
            "UPDATE node_observed_state SET health_status = 'unhealthy' WHERE node_id = 'node-b'",
        )
        .execute(&harness.pool)
        .await
        .expect("make destination unhealthy");
        let row = harness.row().await;
        let promoter = harness.spawn_promoter();
        let result = execute_core_migration(&harness.orchestrator, &row, &harness.config(5)).await;
        promoter.abort();
        result.expect("ordinary P7-5 Core migration remains ungated by re-home preflight");
        assert_eq!(harness.row().await.phase, "Completed");
        assert_eq!(harness.source_state.migrate_requests().len(), 1);
    }

    #[tokio::test]
    async fn core_dispatch_revalidation_lookup_error_fails_closed_before_ticket_or_send() {
        let harness =
            new_bound_rehome_core_exec_harness("vm-core-rehome-lookup-error", "PreflightPassed")
                .await;
        sqlx::query("DROP TABLE node_rehome_plan_entries")
            .execute(&harness.pool)
            .await
            .expect("drop rehome entries to force lookup failure");
        let row = harness.row().await;
        let err = execute_core_migration(&harness.orchestrator, &row, &harness.config(2))
            .await
            .expect_err("binding lookup failure must fail closed");
        expect_precondition_code(err, "MIGRATION_PRECONDITION_FAILED");
        let row = harness.row().await;
        assert_eq!(row.phase, "Failed");
        assert_eq!(row.send_invoked_at, None);
        assert_eq!(row.destination_receiver_ready_at, None);
        assert_eq!(row.core_cleanup_pending, 0);
        assert!(harness.source_state.migrate_requests().is_empty());
        assert!(harness.dest_state.migrate_requests().is_empty());
        let lease = harness.lease().await;
        assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
        assert_eq!(lease.owner_node_id.as_str(), "node-a");
        assert_eq!(lease.epoch, 7);
    }

    #[tokio::test]
    async fn core_executor_restart_reuses_persisted_fences_markers_and_never_redispatches_source() {
        // Restart at Prepared: the persisted row/ticket is reused, never recreated.
        let harness = new_core_exec_harness("vm-core-restart-prepared", "Prepared").await;
        harness.prepare_ticket().await;
        let lease_id_before: i64 = sqlx::query_scalar(
            "SELECT lease_id FROM volume_lease WHERE volume_id = 'vol-1' AND released_unix_ms IS NULL",
        )
        .fetch_one(&harness.pool)
        .await
        .expect("read lease id");
        let row = harness.row().await;
        let promoter = harness.spawn_promoter();
        execute_core_migration(&harness.orchestrator, &row, &harness.config(5))
            .await
            .expect("restart at Prepared completes");
        promoter.abort();
        let lease_id_after: i64 = sqlx::query_scalar(
            "SELECT lease_id FROM volume_lease WHERE volume_id = 'vol-1' AND released_unix_ms IS NULL",
        )
        .fetch_one(&harness.pool)
        .await
        .expect("read lease id");
        assert_eq!(
            lease_id_before, lease_id_after,
            "restart at Prepared reuses the persisted handoff ticket"
        );
        assert_eq!(harness.source_state.migrate_requests().len(), 1);
        assert_eq!(harness.row().await.phase, "Completed");

        // Restart post-send at Transferring: durable send marker forbids a
        // second source send; strict observation supplies cutover proof.
        let harness = new_core_exec_harness("vm-core-restart-post-send", "Transferring").await;
        harness.prepare_ticket().await;
        harness.mark("receiver_ready").await;
        harness.mark("send_invoked").await;
        let row = harness.row().await;
        let promoter = harness.spawn_promoter();
        execute_core_migration(&harness.orchestrator, &row, &harness.config(5))
            .await
            .expect("post-send restart completes forward");
        promoter.abort();
        assert!(
            harness.source_state.migrate_requests().is_empty(),
            "post-send restart must never dispatch the source again"
        );
        assert!(harness.dest_state.migrate_requests().is_empty());
        let row = harness.row().await;
        assert_eq!(row.phase, "Completed");
        assert!(row.cutover_at.is_some());
        assert!(row.destination_promoted_at.is_some());

        // Restart at Activating: activation/promotion/atomic completion only,
        // with no role migrate rerun.
        let harness = new_core_exec_harness("vm-core-restart-activating", "Activating").await;
        harness.prepare_ticket().await;
        harness.mark("receiver_ready").await;
        harness.mark("send_invoked").await;
        harness.mark("cutover").await;
        let row = harness.row().await;
        let promoter = harness.spawn_promoter();
        execute_core_migration(&harness.orchestrator, &row, &harness.config(5))
            .await
            .expect("restart at Activating completes forward");
        promoter.abort();
        assert!(harness.source_state.migrate_requests().is_empty());
        assert!(harness.dest_state.migrate_requests().is_empty());
        let row = harness.row().await;
        assert_eq!(row.phase, "Completed");
        assert!(row.destination_activation_observed_at.is_some());
        assert!(row.destination_promoted_at.is_some());
        assert_eq!(
            harness.lease().await.state,
            chv_controlplane_store::LeaseState::Held
        );

        // Restart at placement commit: every proof is already durable and the
        // destination holds the promoted grant; only atomic placement remains.
        let harness = new_core_exec_harness("vm-core-restart-placement", "Activating").await;
        harness.prepare_ticket().await;
        harness.mark("receiver_ready").await;
        harness.mark("send_invoked").await;
        harness.mark("cutover").await;
        harness.mark("activation_observed").await;
        harness.mark("promoted").await;
        let lease_repo = VolumeLeaseRepository::new(harness.pool.clone());
        let volume = ResourceId::new("vol-1").expect("volume id");
        let dest = NodeId::new("node-b").expect("node id");
        lease_repo
            .activate(&volume, &dest, 8, true, now_ms())
            .await
            .expect("activate seeded ticket");
        lease_repo
            .acquire(
                &volume,
                &dest,
                "promote-seed",
                LeasePurpose::Write,
                now_ms(),
            )
            .await
            .expect("promote seeded ticket");
        let row = harness.row().await;
        execute_core_migration(&harness.orchestrator, &row, &harness.config(5))
            .await
            .expect("restart at placement commit completes");
        assert!(harness.source_state.migrate_requests().is_empty());
        assert!(harness.dest_state.migrate_requests().is_empty());
        assert!(harness.source_state.status_requests().is_empty());
        assert!(harness.dest_state.status_requests().is_empty());
        assert_eq!(harness.row().await.phase, "Completed");
        let (node_id, generation): (String, i64) =
            sqlx::query_as("SELECT node_id, placement_generation FROM vms WHERE vm_id = ?")
                .bind(&harness.vm_id)
                .fetch_one(&harness.pool)
                .await
                .expect("read placement");
        assert_eq!(node_id, "node-b");
        assert_eq!(generation, 8);
    }

    async fn recover_core_restart_and_tick(
        harness: &CoreExecHarness,
    ) -> crate::migration::MigrationRecoveryReport {
        let report = crate::migration::MigrationRegistry::new(harness.pool.clone())
            .recover_after_restart()
            .await
            .expect("restart recovery");
        assert_eq!(
            report.requeued_core, 1,
            "the Core parent operation must be requeued for the orchestrator"
        );
        let (status, updated_by, retry_count, next_retry_at): (
            String,
            Option<String>,
            i64,
            Option<String>,
        ) = sqlx::query_as(
            "SELECT status, updated_by, retry_count, next_retry_at \
             FROM operations WHERE operation_id = ?",
        )
        .bind(&harness.operation_id)
        .fetch_one(&harness.pool)
        .await
        .expect("read requeued Core operation");
        assert_eq!(status, "Accepted");
        assert_eq!(updated_by.as_deref(), Some("migration_registry"));
        assert_eq!(retry_count, 0);
        assert_eq!(next_retry_at, None);
        Box::pin(harness.orchestrator.tick())
            .await
            .expect("orchestrator claims and drives the requeued Core operation");
        report
    }

    async fn operation_outcome(
        pool: &StorePool,
        operation_id: &str,
    ) -> (
        String,
        Option<String>,
        Option<String>,
        i64,
        Option<String>,
        Option<String>,
    ) {
        sqlx::query_as(
            "SELECT status, error_code, error_message, retry_count, next_retry_at, \
                    completed_at \
             FROM operations WHERE operation_id = ?",
        )
        .bind(operation_id)
        .fetch_one(pool)
        .await
        .expect("read operation outcome")
    }

    async fn operation_full_state(
        pool: &StorePool,
        operation_id: &str,
    ) -> (
        String,
        Option<String>,
        Option<String>,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ) {
        sqlx::query_as(
            "SELECT status, error_code, error_message, retry_count, next_retry_at, \
                    updated_by, updated_at, completed_at \
             FROM operations WHERE operation_id = ?",
        )
        .bind(operation_id)
        .fetch_one(pool)
        .await
        .expect("read full operation state")
    }

    fn assert_core_fences_preserved(
        before: &chv_controlplane_store::MigrationRecord,
        after: &chv_controlplane_store::MigrationRecord,
    ) {
        assert_eq!(after.migration_id, before.migration_id);
        assert_eq!(after.operation_id, before.operation_id);
        assert_eq!(after.migration_lane, "core");
        assert_eq!(after.source_node_id, before.source_node_id);
        assert_eq!(after.destination_node_id, before.destination_node_id);
        assert_eq!(
            after.source_expected_vm_version,
            before.source_expected_vm_version
        );
        assert_eq!(
            after.destination_expected_vm_version,
            before.destination_expected_vm_version
        );
        assert_eq!(
            after.core_placement_generation,
            before.core_placement_generation
        );
        assert_eq!(after.core_handoff_epoch, before.core_handoff_epoch);
        assert_eq!(
            after.source_core_operation_id,
            before.source_core_operation_id
        );
        assert_eq!(
            after.destination_core_operation_id,
            before.destination_core_operation_id
        );
        assert_eq!(
            after.cancel_source_core_operation_id,
            before.cancel_source_core_operation_id
        );
        assert_eq!(
            after.cancel_destination_core_operation_id,
            before.cancel_destination_core_operation_id
        );
        assert_eq!(after.preflight_report_json, before.preflight_report_json);
        assert_eq!(after.started_at, before.started_at);
        assert_eq!(after.source_observed_at_ms, before.source_observed_at_ms);
        assert_eq!(
            after.destination_observed_at_ms,
            before.destination_observed_at_ms
        );
    }

    fn assert_no_mutating_core_agent_calls(harness: &CoreExecHarness) {
        assert!(harness.source_state.migrate_requests().is_empty());
        assert!(harness.dest_state.migrate_requests().is_empty());
        assert!(harness.source_state.cancel_requests().is_empty());
        assert!(harness.dest_state.cancel_requests().is_empty());
        assert!(harness.source_state.resume_requests().is_empty());
        assert!(harness.dest_state.resume_requests().is_empty());
    }

    fn run_core_recovery_test<F>(future: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        // The Core forward executor and the full orchestrator tick are deeply
        // nested async state machines in unoptimised test builds; give the
        // recovery tests enough thread stack to exercise the real production
        // tick path without an artificial stack overflow.
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("core recovery test runtime")
                    .block_on(future);
            })
            .expect("spawn core recovery test thread")
            .join()
            .expect("core recovery test thread panicked");
    }

    #[test]
    fn core_restart_recovery_drives_prepared_transferring_once() {
        run_core_recovery_test(async {
            Box::pin(async {

        // Prepared crash point: recovery requeues, the orchestrator claims, and
        // the idempotent executor reuses the persisted ticket to completion.
        let harness = new_core_exec_harness("vm-core-recover-prepared", "Prepared").await;
        harness.prepare_ticket().await;
        let row_before = harness.row().await;
        let lease_id_before: i64 = sqlx::query_scalar(
            "SELECT lease_id FROM volume_lease WHERE volume_id = 'vol-1' AND released_unix_ms IS NULL",
        )
        .fetch_one(&harness.pool)
        .await
        .expect("read lease id");
        let promoter = harness.spawn_promoter();
        let report = Box::pin(recover_core_restart_and_tick(&harness)).await;
        promoter.abort();
        assert_eq!(report.deferred_core, 1);
        let (status, error_code, _, retry_count, next_retry_at, completed_at) =
            operation_outcome(&harness.pool, &harness.operation_id).await;
        assert_eq!(status, "Succeeded");
        assert_eq!(error_code, None);
        assert_eq!(retry_count, 0);
        assert_eq!(next_retry_at, None);
        assert!(completed_at.is_some());
        let row_after = harness.row().await;
        assert_eq!(row_after.phase, "Completed");
        assert_core_fences_preserved(&row_before, &row_after);
        assert_eq!(harness.source_state.migrate_requests().len(), 1);
        assert!(harness.source_state.cancel_requests().is_empty());
        assert!(harness.dest_state.cancel_requests().is_empty());
        assert!(harness.source_state.resume_requests().is_empty());
        assert!(harness.dest_state.resume_requests().is_empty());
        let lease_id_after: i64 = sqlx::query_scalar(
            "SELECT lease_id FROM volume_lease WHERE volume_id = 'vol-1' AND released_unix_ms IS NULL",
        )
        .fetch_one(&harness.pool)
        .await
        .expect("read lease id after");
        assert_eq!(
            lease_id_before, lease_id_after,
            "recovery must reuse the persisted handoff ticket"
        );
        let lease = harness.lease().await;
        assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
        assert_eq!(lease.owner_node_id.as_str(), "node-b");
        assert_eq!(lease.epoch, 8);
        Box::pin(harness.orchestrator.tick())
            .await
            .expect("post-completion tick");
        assert_eq!(
            harness.source_state.migrate_requests().len(),
            1,
            "a later tick must not dispatch the source again"
        );
        assert_eq!(harness.row().await.phase, "Completed");
        })
        .await;
        });
    }

    #[test]
    fn core_restart_recovery_drives_presend_transferring_once() {
        run_core_recovery_test(async {
            // Transferring pre-send crash point: receiver-ready is durable but the
            // send marker is absent, so the source is dispatched exactly once and
            // then the migration converges forward.
            let harness = new_core_exec_harness("vm-core-recover-presend", "Transferring").await;
            harness.prepare_ticket().await;
            harness.mark("receiver_ready").await;
            let row_before = harness.row().await;
            let promoter = harness.spawn_promoter();
            Box::pin(recover_core_restart_and_tick(&harness)).await;
            promoter.abort();
            let (status, error_code, _, _, _, completed_at) =
                operation_outcome(&harness.pool, &harness.operation_id).await;
            assert_eq!(status, "Succeeded");
            assert_eq!(error_code, None);
            assert!(completed_at.is_some());
            let row_after = harness.row().await;
            assert_eq!(row_after.phase, "Completed");
            assert!(row_after.send_invoked_at.is_some());
            assert_core_fences_preserved(&row_before, &row_after);
            assert_eq!(
                harness.source_state.migrate_requests().len(),
                1,
                "pre-send recovery dispatches the source exactly once"
            );
            assert!(harness.source_state.cancel_requests().is_empty());
            assert!(harness.dest_state.cancel_requests().is_empty());
            assert!(harness.source_state.resume_requests().is_empty());
            assert!(harness.dest_state.resume_requests().is_empty());
            let lease = harness.lease().await;
            assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
            assert_eq!(lease.owner_node_id.as_str(), "node-b");
            assert_eq!(lease.epoch, 8);
        });
    }

    #[test]
    fn core_restart_recovery_drives_post_send_transferring_forward_without_redispatch() {
        run_core_recovery_test(async {
            // Post-send Transferring crash point: the durable send marker forbids a
            // second source send; strict observations complete the migration.
            let harness = new_core_exec_harness("vm-core-recover-post-send", "Transferring").await;
            harness.prepare_ticket().await;
            harness.mark("receiver_ready").await;
            harness.mark("send_invoked").await;
            let row_before = harness.row().await;
            let promoter = harness.spawn_promoter();
            Box::pin(recover_core_restart_and_tick(&harness)).await;
            promoter.abort();
            let (status, error_code, _, _, _, completed_at) =
                operation_outcome(&harness.pool, &harness.operation_id).await;
            assert_eq!(status, "Succeeded");
            assert_eq!(error_code, None);
            assert!(completed_at.is_some());
            let row_after = harness.row().await;
            assert_eq!(row_after.phase, "Completed");
            assert!(row_after.cutover_at.is_some());
            assert!(row_after.destination_promoted_at.is_some());
            assert_core_fences_preserved(&row_before, &row_after);
            assert_no_mutating_core_agent_calls(&harness);
            let lease = harness.lease().await;
            assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
            assert_eq!(lease.owner_node_id.as_str(), "node-b");
            assert_eq!(lease.epoch, 8);
        });
    }

    #[test]
    fn core_restart_recovery_drives_cutover_forward_without_redispatch() {
        run_core_recovery_test(async {
            // Cutover crash point before the cutover marker was persisted.
            let harness = new_core_exec_harness("vm-core-recover-cutover", "Cutover").await;
            harness.prepare_ticket().await;
            harness.mark("receiver_ready").await;
            harness.mark("send_invoked").await;
            let row_before = harness.row().await;
            assert!(row_before.cutover_at.is_none());
            let promoter = harness.spawn_promoter();
            Box::pin(recover_core_restart_and_tick(&harness)).await;
            promoter.abort();
            let (status, error_code, _, _, _, completed_at) =
                operation_outcome(&harness.pool, &harness.operation_id).await;
            assert_eq!(status, "Succeeded");
            assert_eq!(error_code, None);
            assert!(completed_at.is_some());
            let row_after = harness.row().await;
            assert_eq!(row_after.phase, "Completed");
            assert!(row_after.cutover_at.is_some());
            assert_core_fences_preserved(&row_before, &row_after);
            assert_no_mutating_core_agent_calls(&harness);
            let lease = harness.lease().await;
            assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
            assert_eq!(lease.owner_node_id.as_str(), "node-b");
            assert_eq!(lease.epoch, 8);
        });
    }

    #[test]
    fn core_restart_recovery_drives_activating_forward_without_redispatch() {
        run_core_recovery_test(async {
            // Activating crash point: activation/promotion/atomic completion only.
            let harness = new_core_exec_harness("vm-core-recover-activating", "Activating").await;
            harness.prepare_ticket().await;
            harness.mark("receiver_ready").await;
            harness.mark("send_invoked").await;
            harness.mark("cutover").await;
            let row_before = harness.row().await;
            let promoter = harness.spawn_promoter();
            Box::pin(recover_core_restart_and_tick(&harness)).await;
            promoter.abort();
            let (status, error_code, _, _, _, completed_at) =
                operation_outcome(&harness.pool, &harness.operation_id).await;
            assert_eq!(status, "Succeeded");
            assert_eq!(error_code, None);
            assert!(completed_at.is_some());
            let row_after = harness.row().await;
            assert_eq!(row_after.phase, "Completed");
            assert!(row_after.destination_activation_observed_at.is_some());
            assert!(row_after.destination_promoted_at.is_some());
            assert_core_fences_preserved(&row_before, &row_after);
            assert_no_mutating_core_agent_calls(&harness);
            let lease = harness.lease().await;
            assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
            assert_eq!(lease.owner_node_id.as_str(), "node-b");
            assert_eq!(lease.epoch, 8);
        });
    }

    #[test]
    fn core_restart_recovery_completes_completed_row_truthfully() {
        run_core_recovery_test(async {
            // Crash after the migration row became Completed but before the parent
            // operation was finalized: recovery converges the operation Succeeded.
            let harness = new_core_exec_harness("vm-core-recover-completed-row", "Completed").await;
            let row_before = harness.row().await;
            let report = Box::pin(recover_core_restart_and_tick(&harness)).await;
            assert_eq!(report.deferred_core, 0);
            let (status, error_code, _, retry_count, next_retry_at, completed_at) =
                operation_outcome(&harness.pool, &harness.operation_id).await;
            assert_eq!(status, "Succeeded");
            assert_eq!(error_code, None);
            assert_eq!(retry_count, 0);
            assert_eq!(next_retry_at, None);
            assert!(completed_at.is_some());
            let row_after = harness.row().await;
            let mut expected = row_before.clone();
            expected.updated_at = row_after.updated_at.clone();
            assert_eq!(
                row_after, expected,
                "Completed Core row must remain untouched apart from recovery liveness refresh"
            );
            assert_no_mutating_core_agent_calls(&harness);
            assert!(harness.source_state.observe_requests().is_empty());
            assert!(harness.dest_state.observe_requests().is_empty());
            assert!(harness.source_state.status_requests().is_empty());
            assert!(harness.dest_state.status_requests().is_empty());
        });
    }

    #[test]
    fn core_restart_recovery_fails_terminal_row_truthfully_without_cleanup() {
        run_core_recovery_test(async {
            // Terminal non-completed Core row (post-send NeedsAttention) with a
            // Running parent: recovery requeues the operation, the executor returns
            // the persisted terminal error, and the operation fails truthfully with
            // no cleanup, rollback, source dispatch, or source resume.
            let harness =
                new_core_exec_harness("vm-core-recover-terminal-row", "NeedsAttention").await;
            harness.prepare_ticket().await;
            harness.mark("receiver_ready").await;
            harness.mark("send_invoked").await;
            sqlx::query(
                "UPDATE migrations SET error_message = ?, \
             completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), \
             core_cancel_state = 'needs_attention' \
             WHERE migration_id = ?",
            )
            .bind("MIGRATION_CUTOVER_UNKNOWN: post-send terminal row awaiting operator")
            .bind(&harness.migration_id)
            .execute(&harness.pool)
            .await
            .expect("mark terminal Core row");
            let row_before = harness.row().await;
            let lease_before = harness.lease().await;
            let report = Box::pin(recover_core_restart_and_tick(&harness)).await;
            assert_eq!(report.deferred_core, 0);
            let (status, error_code, error_message, retry_count, next_retry_at, completed_at) =
                operation_outcome(&harness.pool, &harness.operation_id).await;
            assert_eq!(status, "Failed");
            assert_eq!(error_code.as_deref(), Some("MIGRATION_CUTOVER_UNKNOWN"));
            assert!(error_message
                .as_deref()
                .unwrap_or_default()
                .contains("MIGRATION_CUTOVER_UNKNOWN"));
            assert_eq!(retry_count, 0);
            assert_eq!(next_retry_at, None);
            assert!(completed_at.is_some());
            let row_after = harness.row().await;
            let mut expected = row_before.clone();
            expected.updated_at = row_after.updated_at.clone();
            assert_eq!(
                row_after, expected,
                "terminal Core row must not be cleaned up, rolled back, or rewritten apart from recovery liveness refresh"
            );
            assert_eq!(
                harness.lease().await,
                lease_before,
                "post-send terminal recovery must not release handoff tickets"
            );
            assert_no_mutating_core_agent_calls(&harness);
            assert!(harness.source_state.observe_requests().is_empty());
            assert!(harness.dest_state.observe_requests().is_empty());
            assert!(harness.source_state.status_requests().is_empty());
            assert!(harness.dest_state.status_requests().is_empty());
        });
    }

    #[test]
    fn core_restart_recovery_refreshes_stale_rows_before_reaper_and_converges() {
        run_core_recovery_test(async {
            Box::pin(async {
                for (
                    label,
                    vm_id,
                    phase,
                    receiver_ready,
                    send_invoked,
                    cutover,
                    expect_source_send,
                ) in [
                    (
                        "prepared",
                        "vm-core-stale-prepared",
                        "Prepared",
                        false,
                        false,
                        false,
                        true,
                    ),
                    (
                        "presend-transferring",
                        "vm-core-stale-presend",
                        "Transferring",
                        true,
                        false,
                        false,
                        true,
                    ),
                    (
                        "postsend-transferring",
                        "vm-core-stale-postsend",
                        "Transferring",
                        true,
                        true,
                        false,
                        false,
                    ),
                    (
                        "activating",
                        "vm-core-stale-activating",
                        "Activating",
                        true,
                        true,
                        true,
                        false,
                    ),
                ] {
                    let harness = new_core_exec_harness(vm_id, phase).await;
                    harness.prepare_ticket().await;
                    if receiver_ready {
                        harness.mark("receiver_ready").await;
                    }
                    if send_invoked {
                        harness.mark("send_invoked").await;
                    }
                    if cutover {
                        harness.mark("cutover").await;
                    }
                    // Seed a row older than the stall timeout so the pre-fix
                    // recovery requeue left it immediately eligible for reaping.
                    harness.age_row(-3600).await;
                    let stale_before = harness.row().await;

                    let report = crate::migration::MigrationRegistry::new(harness.pool.clone())
                        .recover_after_restart()
                        .await
                        .expect("restart recovery");
                    assert_eq!(report.requeued_core, 1, "{label}");
                    let recovered = harness.row().await;
                    let mut expected = stale_before.clone();
                    expected.updated_at = recovered.updated_at.clone();
                    assert_eq!(
                        recovered, expected,
                        "{label}: recovery must preserve Core fences/report/markers"
                    );
                    assert!(
                        recovered.updated_at > stale_before.updated_at,
                        "{label}: recovery must refresh stale Core freshness ({} -> {})",
                        stale_before.updated_at,
                        recovered.updated_at
                    );
                    let (status,): (String,) =
                        sqlx::query_as("SELECT status FROM operations WHERE operation_id = ?")
                            .bind(&harness.operation_id)
                            .fetch_one(&harness.pool)
                            .await
                            .expect("read requeued Core operation");
                    assert_eq!(status, "Accepted", "{label}");

                    // Immediate reaper scan/cleanup after recovery must be a
                    // no-op: no rollback, park, terminalization, cleanup,
                    // cancel, ticket release, source send, or source resume.
                    let reaper = harness.reaper(60);
                    reaper
                        .reap_stuck_migrations_for_test()
                        .await
                        .expect("immediate reaper scan after recovery");
                    assert_eq!(
                        harness.row().await,
                        recovered,
                        "{label}: recovered Core row must not be reaped"
                    );
                    let (status,): (String,) =
                        sqlx::query_as("SELECT status FROM operations WHERE operation_id = ?")
                            .bind(&harness.operation_id)
                            .fetch_one(&harness.pool)
                            .await
                            .expect("read Core operation after reaper scan");
                    assert_eq!(
                        status, "Accepted",
                        "{label}: reaper must not fail operation"
                    );
                    assert_eq!(
                        harness.lease().await.state,
                        chv_controlplane_store::LeaseState::HandoffPrepared,
                        "{label}: reaper must not release the prepared ticket"
                    );
                    assert_no_mutating_core_agent_calls(&harness);

                    // The normal orchestrator/executor path converges the
                    // recovered Core migration without redispatching a
                    // post-send source or invoking legacy cleanup.
                    let promoter = harness.spawn_promoter();
                    Box::pin(harness.orchestrator.tick())
                        .await
                        .expect("orchestrator drives recovered Core operation");
                    promoter.abort();
                    let (status, error_code, _, retry_count, next_retry_at, completed_at) =
                        operation_outcome(&harness.pool, &harness.operation_id).await;
                    assert_eq!(status, "Succeeded", "{label}");
                    assert_eq!(error_code, None, "{label}");
                    assert_eq!(retry_count, 0, "{label}");
                    assert_eq!(next_retry_at, None, "{label}");
                    assert!(completed_at.is_some(), "{label}");
                    let completed = harness.row().await;
                    assert_eq!(completed.phase, "Completed", "{label}");
                    assert_core_fences_preserved(&stale_before, &completed);
                    if expect_source_send {
                        assert_eq!(
                            harness.source_state.migrate_requests().len(),
                            1,
                            "{label}: source send happens exactly once during recovery"
                        );
                    } else {
                        assert_no_mutating_core_agent_calls(&harness);
                    }
                    assert!(harness.source_state.cancel_requests().is_empty());
                    assert!(harness.dest_state.cancel_requests().is_empty());
                    assert!(harness.source_state.resume_requests().is_empty());
                    assert!(harness.dest_state.resume_requests().is_empty());
                    let lease = harness.lease().await;
                    assert_eq!(
                        lease.state,
                        chv_controlplane_store::LeaseState::Held,
                        "{label}"
                    );
                    assert_eq!(lease.owner_node_id.as_str(), "node-b", "{label}");
                    assert_eq!(lease.epoch, 8, "{label}");

                    // A later reaper tick leaves the terminal row untouched.
                    reaper
                        .reap_stuck_migrations_for_test()
                        .await
                        .expect("reaper scan after Core convergence");
                    assert_eq!(harness.row().await, completed, "{label}");
                }
            })
            .await;
        });
    }

    #[test]
    fn core_restart_recovery_refreshes_accepted_stale_rows_before_reaper_and_converges() {
        run_core_recovery_test(async {
            Box::pin(async {
                for (
                    label,
                    vm_id,
                    phase,
                    receiver_ready,
                    send_invoked,
                    cutover,
                    expect_source_send,
                ) in [
                    (
                        "accepted-prepared",
                        "vm-core-accepted-stale-prepared",
                        "Prepared",
                        false,
                        false,
                        false,
                        true,
                    ),
                    (
                        "accepted-presend-transferring",
                        "vm-core-accepted-stale-presend",
                        "Transferring",
                        true,
                        false,
                        false,
                        true,
                    ),
                    (
                        "accepted-postsend-transferring",
                        "vm-core-accepted-stale-postsend",
                        "Transferring",
                        true,
                        true,
                        false,
                        false,
                    ),
                    (
                        "accepted-activating",
                        "vm-core-accepted-stale-activating",
                        "Activating",
                        true,
                        true,
                        true,
                        false,
                    ),
                ] {
                    let harness = new_core_exec_harness(vm_id, phase).await;
                    harness.prepare_ticket().await;
                    if receiver_ready {
                        harness.mark("receiver_ready").await;
                    }
                    if send_invoked {
                        harness.mark("send_invoked").await;
                    }
                    if cutover {
                        harness.mark("cutover").await;
                    }
                    // Admission creates the operation directly as `Accepted`;
                    // simulate a crash before the first claim plus downtime
                    // beyond the stall timeout.
                    sqlx::query("UPDATE operations SET status = 'Accepted' WHERE operation_id = ?")
                        .bind(&harness.operation_id)
                        .execute(&harness.pool)
                        .await
                        .expect("mark Core operation Accepted before recovery");
                    harness.age_row(-3600).await;
                    let stale_before = harness.row().await;
                    let operation_before =
                        operation_full_state(&harness.pool, &harness.operation_id).await;

                    let report = crate::migration::MigrationRegistry::new(harness.pool.clone())
                        .recover_after_restart()
                        .await
                        .expect("restart recovery");
                    assert_eq!(
                        report.requeued_core, 0,
                        "{label}: an Accepted operation must not be requeued again"
                    );
                    assert_eq!(report.deferred_core, 1, "{label}");
                    let recovered = harness.row().await;
                    let mut expected = stale_before.clone();
                    expected.updated_at = recovered.updated_at.clone();
                    assert_eq!(
                        recovered, expected,
                        "{label}: recovery must preserve Core fences/report/markers"
                    );
                    assert!(
                        recovered.updated_at > stale_before.updated_at,
                        "{label}: recovery must refresh stale Accepted Core freshness ({} -> {})",
                        stale_before.updated_at,
                        recovered.updated_at
                    );
                    assert_eq!(
                        operation_full_state(&harness.pool, &harness.operation_id).await,
                        operation_before,
                        "{label}: freshness refresh must not rewrite the Accepted operation row"
                    );

                    // Immediate reaper scan/cleanup after recovery must be a
                    // no-op for the still-Accepted operation.
                    let reaper = harness.reaper(60);
                    reaper
                        .reap_stuck_migrations_for_test()
                        .await
                        .expect("immediate reaper scan after recovery");
                    assert_eq!(
                        harness.row().await,
                        recovered,
                        "{label}: recovered Accepted Core row must not be reaped"
                    );
                    assert_eq!(
                        operation_full_state(&harness.pool, &harness.operation_id).await,
                        operation_before,
                        "{label}: reaper must not fail or rewrite the Accepted operation"
                    );
                    assert_eq!(
                        harness.lease().await.state,
                        chv_controlplane_store::LeaseState::HandoffPrepared,
                        "{label}: reaper must not release the prepared ticket"
                    );
                    assert_no_mutating_core_agent_calls(&harness);

                    // The normal orchestrator/executor path converges the
                    // recovered Accepted Core migration.
                    let promoter = harness.spawn_promoter();
                    Box::pin(harness.orchestrator.tick())
                        .await
                        .expect("orchestrator claims and drives Accepted Core operation");
                    promoter.abort();
                    let (status, error_code, _, retry_count, next_retry_at, completed_at) =
                        operation_outcome(&harness.pool, &harness.operation_id).await;
                    assert_eq!(status, "Succeeded", "{label}");
                    assert_eq!(error_code, None, "{label}");
                    assert_eq!(retry_count, 0, "{label}");
                    assert_eq!(next_retry_at, None, "{label}");
                    assert!(completed_at.is_some(), "{label}");
                    let completed = harness.row().await;
                    assert_eq!(completed.phase, "Completed", "{label}");
                    assert_core_fences_preserved(&stale_before, &completed);
                    if expect_source_send {
                        assert_eq!(
                            harness.source_state.migrate_requests().len(),
                            1,
                            "{label}: source send happens exactly once"
                        );
                    } else {
                        assert_no_mutating_core_agent_calls(&harness);
                    }
                    assert!(harness.source_state.cancel_requests().is_empty());
                    assert!(harness.dest_state.cancel_requests().is_empty());
                    assert!(harness.source_state.resume_requests().is_empty());
                    assert!(harness.dest_state.resume_requests().is_empty());
                    let lease = harness.lease().await;
                    assert_eq!(
                        lease.state,
                        chv_controlplane_store::LeaseState::Held,
                        "{label}"
                    );
                    assert_eq!(lease.owner_node_id.as_str(), "node-b", "{label}");
                    assert_eq!(lease.epoch, 8, "{label}");

                    reaper
                        .reap_stuck_migrations_for_test()
                        .await
                        .expect("reaper scan after Core convergence");
                    assert_eq!(harness.row().await, completed, "{label}");
                }
            })
            .await;
        });
    }

    #[test]
    fn core_restart_recovery_repeated_crash_before_claim_refreshes_accepted_rows_and_converges() {
        run_core_recovery_test(async {
            Box::pin(async {
                for (
                    label,
                    vm_id,
                    phase,
                    receiver_ready,
                    send_invoked,
                    cutover,
                    expect_source_send,
                ) in [
                    (
                        "double-crash-prepared",
                        "vm-core-double-crash-prepared",
                        "Prepared",
                        false,
                        false,
                        false,
                        true,
                    ),
                    (
                        "double-crash-postsend-transferring",
                        "vm-core-double-crash-postsend",
                        "Transferring",
                        true,
                        true,
                        false,
                        false,
                    ),
                    (
                        "double-crash-activating",
                        "vm-core-double-crash-activating",
                        "Activating",
                        true,
                        true,
                        true,
                        false,
                    ),
                ] {
                    let harness = new_core_exec_harness(vm_id, phase).await;
                    harness.prepare_ticket().await;
                    if receiver_ready {
                        harness.mark("receiver_ready").await;
                    }
                    if send_invoked {
                        harness.mark("send_invoked").await;
                    }
                    if cutover {
                        harness.mark("cutover").await;
                    }

                    // First crash: Running parent operation of a stale Core row
                    // is requeued to Accepted and the row freshness refreshes.
                    harness.age_row(-3600).await;
                    let first_stale = harness.row().await;
                    let first_report =
                        crate::migration::MigrationRegistry::new(harness.pool.clone())
                            .recover_after_restart()
                            .await
                            .expect("first restart recovery");
                    assert_eq!(first_report.requeued_core, 1, "{label}");
                    let after_first = harness.row().await;
                    assert!(
                        after_first.updated_at > first_stale.updated_at,
                        "{label}: first recovery must refresh stale freshness"
                    );
                    let mut expected = first_stale.clone();
                    expected.updated_at = after_first.updated_at.clone();
                    assert_eq!(
                        after_first, expected,
                        "{label}: first recovery must preserve fences/report/markers"
                    );
                    assert_core_fences_preserved(&first_stale, &after_first);
                    let (status,): (String,) =
                        sqlx::query_as("SELECT status FROM operations WHERE operation_id = ?")
                            .bind(&harness.operation_id)
                            .fetch_one(&harness.pool)
                            .await
                            .expect("read operation after first recovery");
                    assert_eq!(status, "Accepted", "{label}");

                    // Second crash after requeue but before the orchestrator
                    // claimed the operation, plus downtime beyond the stall
                    // timeout. Recovery must refresh the already-Accepted Core
                    // row without rewriting the operation row.
                    harness.age_row(-3600).await;
                    let second_stale = harness.row().await;
                    assert!(
                        second_stale.updated_at < after_first.updated_at,
                        "{label}: simulated downtime must age the row again"
                    );
                    let operation_before_second =
                        operation_full_state(&harness.pool, &harness.operation_id).await;
                    let second_report =
                        crate::migration::MigrationRegistry::new(harness.pool.clone())
                            .recover_after_restart()
                            .await
                            .expect("second restart recovery");
                    assert_eq!(
                        second_report.requeued_core, 0,
                        "{label}: an already-Accepted operation must not be requeued again"
                    );
                    assert_eq!(second_report.deferred_core, 1, "{label}");
                    let after_second = harness.row().await;
                    assert!(
                        after_second.updated_at > second_stale.updated_at,
                        "{label}: repeated restart before claim must refresh freshness ({} -> {})",
                        second_stale.updated_at,
                        after_second.updated_at
                    );
                    let mut expected_second = second_stale.clone();
                    expected_second.updated_at = after_second.updated_at.clone();
                    assert_eq!(
                        after_second, expected_second,
                        "{label}: second recovery must preserve fences/report/markers"
                    );
                    assert_core_fences_preserved(&first_stale, &after_second);
                    assert_eq!(
                        operation_full_state(&harness.pool, &harness.operation_id).await,
                        operation_before_second,
                        "{label}: second recovery must not rewrite the Accepted operation row"
                    );

                    // Immediate reaper after the second restart is a no-op.
                    let reaper = harness.reaper(60);
                    reaper
                        .reap_stuck_migrations_for_test()
                        .await
                        .expect("reaper scan after repeated restart recovery");
                    assert_eq!(harness.row().await, after_second, "{label}");
                    assert_eq!(
                        operation_full_state(&harness.pool, &harness.operation_id).await,
                        operation_before_second,
                        "{label}: reaper must leave the Accepted operation untouched"
                    );
                    assert_eq!(
                        harness.lease().await.state,
                        chv_controlplane_store::LeaseState::HandoffPrepared,
                        "{label}"
                    );
                    assert_no_mutating_core_agent_calls(&harness);

                    let promoter = harness.spawn_promoter();
                    Box::pin(harness.orchestrator.tick())
                        .await
                        .expect("orchestrator drives operation after double crash");
                    promoter.abort();
                    let (status, error_code, _, retry_count, next_retry_at, completed_at) =
                        operation_outcome(&harness.pool, &harness.operation_id).await;
                    assert_eq!(status, "Succeeded", "{label}");
                    assert_eq!(error_code, None, "{label}");
                    assert_eq!(retry_count, 0, "{label}");
                    assert_eq!(next_retry_at, None, "{label}");
                    assert!(completed_at.is_some(), "{label}");
                    let completed = harness.row().await;
                    assert_eq!(completed.phase, "Completed", "{label}");
                    assert_core_fences_preserved(&first_stale, &completed);
                    if expect_source_send {
                        assert_eq!(
                            harness.source_state.migrate_requests().len(),
                            1,
                            "{label}: source send happens exactly once"
                        );
                    } else {
                        assert_no_mutating_core_agent_calls(&harness);
                    }
                    assert!(harness.source_state.cancel_requests().is_empty());
                    assert!(harness.dest_state.cancel_requests().is_empty());
                    assert!(harness.source_state.resume_requests().is_empty());
                    assert!(harness.dest_state.resume_requests().is_empty());
                    let lease = harness.lease().await;
                    assert_eq!(
                        lease.state,
                        chv_controlplane_store::LeaseState::Held,
                        "{label}"
                    );
                    assert_eq!(lease.owner_node_id.as_str(), "node-b", "{label}");
                    assert_eq!(lease.epoch, 8, "{label}");

                    reaper
                        .reap_stuck_migrations_for_test()
                        .await
                        .expect("reaper scan after convergence");
                    assert_eq!(harness.row().await, completed, "{label}");
                }
            })
            .await;
        });
    }

    #[test]
    fn core_restart_recovery_refreshes_retry_pending_claimable_rows_without_rewriting_retry_state()
    {
        run_core_recovery_test(async {
            Box::pin(async {
                for (
                    label,
                    vm_id,
                    phase,
                    receiver_ready,
                    send_invoked,
                    expect_source_send,
                ) in [
                    (
                        "retry-prepared",
                        "vm-core-retry-stale-prepared",
                        "Prepared",
                        false,
                        false,
                        true,
                    ),
                    (
                        "retry-postsend-transferring",
                        "vm-core-retry-stale-postsend",
                        "Transferring",
                        true,
                        true,
                        false,
                    ),
                ] {
                    let harness = new_core_exec_harness(vm_id, phase).await;
                    harness.prepare_ticket().await;
                    if receiver_ready {
                        harness.mark("receiver_ready").await;
                    }
                    if send_invoked {
                        harness.mark("send_invoked").await;
                    }
                    // Core dispatch currently fails truthfully instead of
                    // scheduling RetryPending, but RetryPending is a
                    // claimable operation state; seed it defensively and
                    // require freshness refresh without rewriting status or
                    // retry accounting.
                    sqlx::query(
                        "UPDATE operations
                            SET status = 'RetryPending',
                                retry_count = 2,
                                next_retry_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-60 seconds'),
                                updated_by = 'orchestrator'
                          WHERE operation_id = ?",
                    )
                    .bind(&harness.operation_id)
                    .execute(&harness.pool)
                    .await
                    .expect("seed RetryPending Core operation");
                    harness.age_row(-3600).await;
                    let stale_before = harness.row().await;
                    let operation_before =
                        operation_full_state(&harness.pool, &harness.operation_id).await;

                    let report = crate::migration::MigrationRegistry::new(harness.pool.clone())
                        .recover_after_restart()
                        .await
                        .expect("restart recovery");
                    assert_eq!(report.requeued_core, 0, "{label}");
                    assert_eq!(report.deferred_core, 1, "{label}");
                    let recovered = harness.row().await;
                    assert!(
                        recovered.updated_at > stale_before.updated_at,
                        "{label}: recovery must refresh stale RetryPending Core freshness"
                    );
                    let mut expected = stale_before.clone();
                    expected.updated_at = recovered.updated_at.clone();
                    assert_eq!(recovered, expected, "{label}: fences/markers preserved");
                    assert_eq!(
                        operation_full_state(&harness.pool, &harness.operation_id).await,
                        operation_before,
                        "{label}: RetryPending status and retry accounting must stay unchanged"
                    );

                    let reaper = harness.reaper(60);
                    reaper
                        .reap_stuck_migrations_for_test()
                        .await
                        .expect("immediate reaper scan after recovery");
                    assert_eq!(harness.row().await, recovered, "{label}");
                    assert_eq!(
                        operation_full_state(&harness.pool, &harness.operation_id).await,
                        operation_before,
                        "{label}"
                    );
                    assert_eq!(
                        harness.lease().await.state,
                        chv_controlplane_store::LeaseState::HandoffPrepared,
                        "{label}"
                    );
                    assert_no_mutating_core_agent_calls(&harness);

                    let promoter = harness.spawn_promoter();
                    Box::pin(harness.orchestrator.tick())
                        .await
                        .expect("orchestrator claims due RetryPending Core operation");
                    promoter.abort();
                    let (status, error_code, _, _, _, completed_at) =
                        operation_outcome(&harness.pool, &harness.operation_id).await;
                    assert_eq!(status, "Succeeded", "{label}");
                    assert_eq!(error_code, None, "{label}");
                    assert!(completed_at.is_some(), "{label}");
                    let completed = harness.row().await;
                    assert_eq!(completed.phase, "Completed", "{label}");
                    assert_core_fences_preserved(&stale_before, &completed);
                    if expect_source_send {
                        assert_eq!(harness.source_state.migrate_requests().len(), 1);
                    } else {
                        assert_no_mutating_core_agent_calls(&harness);
                    }
                    assert!(harness.source_state.cancel_requests().is_empty());
                    assert!(harness.dest_state.cancel_requests().is_empty());
                    assert!(harness.source_state.resume_requests().is_empty());
                    assert!(harness.dest_state.resume_requests().is_empty());
                    let lease = harness.lease().await;
                    assert_eq!(
                        lease.state,
                        chv_controlplane_store::LeaseState::Held,
                        "{label}"
                    );
                    assert_eq!(lease.owner_node_id.as_str(), "node-b", "{label}");
                    assert_eq!(lease.epoch, 8, "{label}");

                    reaper
                        .reap_stuck_migrations_for_test()
                        .await
                        .expect("reaper scan after convergence");
                    assert_eq!(harness.row().await, completed, "{label}");
                }
            })
            .await;
        });
    }

    #[test]
    fn core_executor_wait_liveness_prevents_reaper_race_under_short_stall_timeout() {
        run_core_recovery_test(async {
            Box::pin(async {
                let harness = new_core_exec_harness("vm-core-wait-liveness", "Prepared").await;
                // Keep the executor's own bounded observation timeout longer
                // than the reaper's one-second stall threshold so this test
                // isolates liveness refresh rather than executor timeout.
                sqlx::query(
                    "UPDATE operations SET correlation_id = \
                     'source=node-a:dest=node-b:mode=shared_storage_memory:timeout=10' \
                     WHERE operation_id = ?",
                )
                .bind(&harness.operation_id)
                .execute(&harness.pool)
                .await
                .expect("extend Core executor timeout");
                harness.prepare_ticket().await;
                harness.age_row(-3600).await;
                let stale_before = harness.row().await;
                let report = crate::migration::MigrationRegistry::new(harness.pool.clone())
                    .recover_after_restart()
                    .await
                    .expect("restart recovery");
                assert_eq!(report.requeued_core, 1);

                // Force the destination receiver-ready proof to arrive only
                // after the reaper's configured one-second stall threshold
                // while the Core executor is actively polling the observation.
                let mut waiting = FakeCoreMigrationObservation::destination_default();
                waiting.receiver_ready_at.clear();
                harness.dest_state.set_observation(waiting);
                let reaper = harness.reaper(1);

                let promoter = harness.spawn_promoter();
                let tick = Box::pin(harness.orchestrator.tick());
                let driver = async {
                    let wait_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
                    while harness.dest_state.status_requests().is_empty() {
                        assert!(
                            tokio::time::Instant::now() < wait_deadline,
                            "Core executor did not enter the observation wait"
                        );
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    tokio::time::sleep(Duration::from_millis(2200)).await;
                    reaper
                        .reap_stuck_migrations_for_test()
                        .await
                        .expect("reaper scan during live Core wait");
                    let row = harness.row().await;
                    assert_eq!(
                        row.phase, "Prepared",
                        "live Core executor wait must not be reaped under a short stall timeout"
                    );
                    assert!(row.error_message.is_none());
                    let (status,): (String,) =
                        sqlx::query_as("SELECT status FROM operations WHERE operation_id = ?")
                            .bind(&harness.operation_id)
                            .fetch_one(&harness.pool)
                            .await
                            .expect("read Core operation during wait");
                    assert_ne!(status, "Failed");
                    // The executor legitimately dispatched the destination to
                    // wait for receiver readiness; the reaper must not have
                    // sent the source, rolled back, cancelled, or resumed.
                    assert!(
                        harness.source_state.migrate_requests().is_empty(),
                        "reaper must not dispatch source before receiver-ready"
                    );
                    assert!(harness.source_state.cancel_requests().is_empty());
                    assert!(harness.dest_state.cancel_requests().is_empty());
                    assert!(harness.source_state.resume_requests().is_empty());
                    assert!(harness.dest_state.resume_requests().is_empty());
                    assert_eq!(
                        harness.lease().await.state,
                        chv_controlplane_store::LeaseState::HandoffPrepared
                    );
                    harness
                        .dest_state
                        .set_observation(FakeCoreMigrationObservation::destination_default());
                };
                let (tick_result, ()) = tokio::join!(tick, driver);
                promoter.abort();
                tick_result.expect("Core executor converges once receiver-ready is observed");

                let completed = harness.row().await;
                assert_eq!(completed.phase, "Completed");
                assert_core_fences_preserved(&stale_before, &completed);
                let (status, error_code, _, _, _, completed_at) =
                    operation_outcome(&harness.pool, &harness.operation_id).await;
                assert_eq!(status, "Succeeded");
                assert_eq!(error_code, None);
                assert!(completed_at.is_some());
                assert_eq!(harness.source_state.migrate_requests().len(), 1);

                reaper
                    .reap_stuck_migrations_for_test()
                    .await
                    .expect("reaper scan after convergence");
                assert_eq!(harness.row().await, completed);
            })
            .await;
        });
    }

    #[test]
    fn restart_recovery_keeps_legacy_and_unknown_lane_fail_closed_through_orchestrator() {
        run_core_recovery_test(async {
            let pool = create_test_pool().await;
            seed_node(&pool, "node-a", "10.44.0.11", "192.0.2.11").await;
            seed_node(&pool, "node-b", "10.44.0.12", "192.0.2.12").await;
            async fn seed_vm_operation_migration(
                pool: &StorePool,
                vm_id: &str,
                operation_status: &str,
                phase: &str,
                raw_lane: Option<&str>,
            ) -> String {
                let operation_id = format!("MigrateVm-{vm_id}");
                let migration_id = format!("mig-{operation_id}");
                seed_vm(pool, vm_id, "node-a", true, "Running").await;
                sqlx::query(
                    "INSERT INTO operations (operation_id, idempotency_key, resource_kind, \
                 resource_id, operation_type, status, desired_generation, correlation_id, \
                 requested_at, updated_at) \
                 VALUES (?, ?, 'vm', ?, 'MigrateVm', ?, 7, ?, \
                         strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                         strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
                )
                .bind(&operation_id)
                .bind(format!("request:{operation_id}"))
                .bind(vm_id)
                .bind(operation_status)
                .bind("source=node-a:dest=node-b:mode=shared_storage_memory")
                .execute(pool)
                .await
                .expect("insert operation");
                match raw_lane {
                    Some(lane) => {
                        // The Core fence trigger and CHECK constraint forbid
                        // turning a persisted row into an unknown lane; seed
                        // the corrupt raw row directly on this connection.
                        let mut conn = pool.acquire().await.expect("acquire SQLite connection");
                        sqlx::query("PRAGMA ignore_check_constraints = ON")
                            .execute(&mut *conn)
                            .await
                            .expect("disable CHECK constraints for unknown-lane row");
                        sqlx::query(
                            "INSERT INTO migrations (migration_id, operation_id, vm_id, \
                         source_node_id, destination_node_id, phase, started_at, updated_at, \
                         migration_lane) \
                         VALUES (?, ?, ?, 'node-a', 'node-b', ?, \
                                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-60 seconds'), \
                                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), ?)",
                        )
                        .bind(&migration_id)
                        .bind(&operation_id)
                        .bind(vm_id)
                        .bind(phase)
                        .bind(lane)
                        .execute(&mut *conn)
                        .await
                        .expect("insert raw unknown-lane migration");
                        sqlx::query("PRAGMA ignore_check_constraints = OFF")
                            .execute(&mut *conn)
                            .await
                            .expect("restore CHECK constraints after unknown-lane row");
                    }
                    None => {
                        sqlx::query(
                            "INSERT INTO migrations (migration_id, operation_id, vm_id, \
                         source_node_id, destination_node_id, phase, started_at, updated_at) \
                         VALUES (?, ?, ?, 'node-a', 'node-b', ?, \
                                 strftime('%Y-%m-%dT%H:%M:%SZ','now','-60 seconds'), \
                                 strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
                        )
                        .bind(&migration_id)
                        .bind(&operation_id)
                        .bind(vm_id)
                        .bind(phase)
                        .execute(pool)
                        .await
                        .expect("insert migration");
                    }
                }
                migration_id
            }

            // Legacy non-terminal row: normal legacy restart reconciliation still
            // terminalizes it and fails its operation; Core requeue never selects it.
            let legacy_active =
                seed_vm_operation_migration(&pool, "legacy-active", "Running", "Prepared", None)
                    .await;
            // Legacy terminal row with Running parent: untouched, never requeued.
            let legacy_done =
                seed_vm_operation_migration(&pool, "legacy-done", "Running", "Completed", None)
                    .await;
            // Unknown-lane rows: one Running parent must not be requeued; one
            // Accepted parent is claimed and must fail closed with no row mutation.
            let unknown_running = seed_vm_operation_migration(
                &pool,
                "unknown-running",
                "Running",
                "Transferring",
                Some("mystery"),
            )
            .await;
            let unknown_accepted = seed_vm_operation_migration(
                &pool,
                "unknown-accepted",
                "Accepted",
                "Transferring",
                Some("mystery"),
            )
            .await;
            // Age the legacy/unknown rows so the assertion below proves the
            // Core freshness refresh is lane-gated, including for an already-
            // Accepted unknown-lane parent.
            for migration_id in [&legacy_done, &unknown_running, &unknown_accepted] {
                sqlx::query(
                    "UPDATE migrations SET updated_at = \
                     strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-3600 seconds') \
                     WHERE migration_id = ?",
                )
                .bind(migration_id)
                .execute(&pool)
                .await
                .expect("age legacy/unknown migration row");
            }

            let repo = chv_controlplane_store::MigrationRepository::new(pool.clone());
            let legacy_active_before = repo.get(&legacy_active).await.unwrap().unwrap();
            let legacy_done_before = repo.get(&legacy_done).await.unwrap().unwrap();
            let unknown_running_before = repo.get(&unknown_running).await.unwrap().unwrap();
            let unknown_accepted_before = repo.get(&unknown_accepted).await.unwrap().unwrap();

            let orchestrator = Orchestrator::new(
                pool.clone(),
                chv_controlplane_store::OperationRepository::new(pool.clone()),
                "/tmp/unused-recovery-{node_id}.sock".to_string(),
                "/kernel".to_string(),
                String::new(),
                crate::node_client_pool::NodeClientPool::new(),
                crate::convergence_metrics::new_shared(),
            )
            .with_migration_network_cidr(Some(cidr()));

            let report = crate::migration::MigrationRegistry::new(pool.clone())
                .recover_after_restart()
                .await
                .expect("restart recovery");
            assert_eq!(report.requeued_core, 0);
            assert_eq!(report.reconciled.len(), 1);
            assert_eq!(report.reconciled[0].migration_id, legacy_active);
            assert_eq!(
                report.reconciled[0].recovered_phase,
                crate::migration::MigrationPhase::RolledBack
            );
            assert_eq!(report.unresolved, 2);

            let legacy_active_after = repo.get(&legacy_active).await.unwrap().unwrap();
            assert_eq!(legacy_active_after.phase, "RolledBack");
            assert_eq!(
                legacy_active_before.migration_lane,
                legacy_active_after.migration_lane
            );
            assert_ne!(legacy_active_after, legacy_active_before);
            let (status, error_code): (String, Option<String>) =
                sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                    .bind(format!("MigrateVm-{}", "legacy-active"))
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(status, "Failed");
            assert_eq!(error_code.as_deref(), Some("MIGRATION_INTERRUPTED"));

            for (migration_id, operation_id, before, expected_phase, expected_op_status) in [
                (
                    &legacy_done,
                    "MigrateVm-legacy-done",
                    &legacy_done_before,
                    "Completed",
                    "Running",
                ),
                (
                    &unknown_running,
                    "MigrateVm-unknown-running",
                    &unknown_running_before,
                    "Transferring",
                    "Running",
                ),
                (
                    &unknown_accepted,
                    "MigrateVm-unknown-accepted",
                    &unknown_accepted_before,
                    "Transferring",
                    "Accepted",
                ),
            ] {
                assert_eq!(repo.get(migration_id).await.unwrap().unwrap(), *before);
                let (status,): (String,) =
                    sqlx::query_as("SELECT status FROM operations WHERE operation_id = ?")
                        .bind(operation_id)
                        .fetch_one(&pool)
                        .await
                        .unwrap();
                assert_eq!(status, expected_op_status);
                assert_eq!(
                    repo.get(migration_id).await.unwrap().unwrap().phase,
                    expected_phase
                );
            }

            Box::pin(orchestrator.tick())
                .await
                .expect("orchestrator tick");

            // Unknown-lane operation failed closed with durable evidence and zero
            // migration-row mutation; the Running unknown/legacy rows stay untouched.
            let (status, error_code, error_message): (String, Option<String>, Option<String>) =
            sqlx::query_as(
                "SELECT status, error_code, error_message FROM operations WHERE operation_id = ?",
            )
            .bind("MigrateVm-unknown-accepted")
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(status, "Failed");
            assert_eq!(error_code.as_deref(), Some("MIGRATION_LANE_UNKNOWN"));
            assert!(error_message
                .as_deref()
                .unwrap_or_default()
                .contains("refusing execution or legacy fallback"));
            assert_eq!(
                repo.get(&unknown_accepted).await.unwrap().unwrap(),
                unknown_accepted_before
            );
            for (operation_id, expected_status) in [
                ("MigrateVm-legacy-done", "Running"),
                ("MigrateVm-unknown-running", "Running"),
            ] {
                let (status,): (String,) =
                    sqlx::query_as("SELECT status FROM operations WHERE operation_id = ?")
                        .bind(operation_id)
                        .fetch_one(&pool)
                        .await
                        .unwrap();
                assert_eq!(status, expected_status);
            }
            assert_eq!(
                repo.get(&legacy_done).await.unwrap().unwrap(),
                legacy_done_before
            );
            assert_eq!(
                repo.get(&unknown_running).await.unwrap().unwrap(),
                unknown_running_before
            );
        });
    }

    #[tokio::test]
    async fn core_executor_destination_failure_pre_cutover_releases_tickets_and_confirms_cleanup() {
        let harness = new_core_exec_harness("vm-core-dest-fail", "Prepared").await;
        harness.prepare_ticket().await;
        harness
            .dest_state
            .set_migrate_failure("MIGRATION_DEST_CONFLICT", "destination staging refused");
        let row = harness.row().await;
        let err = execute_core_migration(&harness.orchestrator, &row, &harness.config(2))
            .await
            .expect_err("destination ack refusal aborts pre-cutover");
        expect_precondition_code(err, "MIGRATION_DEST_CONFLICT");

        let row = harness.row().await;
        assert_eq!(row.phase, "Failed");
        assert_eq!(row.core_cleanup_pending, 0);
        assert_eq!(row.core_cleanup_error, None);
        assert_eq!(row.core_cancel_state, "none");
        assert_eq!(row.send_invoked_at, None);
        assert_eq!(row.destination_receiver_ready_at, None);
        assert!(row.completed_at.is_some());
        assert!(row
            .error_message
            .as_deref()
            .is_some_and(|message| message.contains("MIGRATION_DEST_CONFLICT")));

        assert!(harness.source_state.migrate_requests().is_empty());
        assert_eq!(harness.dest_state.migrate_requests().len(), 1);
        for (state, role, expected_version) in [
            (&harness.source_state, proto::MigrationRole::Source, 11),
            (&harness.dest_state, proto::MigrationRole::Destination, 1),
        ] {
            let cancels = state.cancel_requests();
            assert_eq!(cancels.len(), 1, "{role:?}");
            let cancel = &cancels[0];
            assert_eq!(cancel.node_id, state.node_id);
            assert_eq!(cancel.operation_id, harness.operation_id);
            assert_eq!(
                cancel.meta.as_ref().map(|meta| meta.operation_id.as_str()),
                Some(harness.operation_id.as_str())
            );
            assert_eq!(cancel.migration_id, harness.migration_id);
            assert_eq!(cancel.vm_id, harness.vm_id);
            assert_eq!(cancel.target_role, role as i32);
            assert_eq!(cancel.expected_placement_generation, 7);
            assert_eq!(
                cancel
                    .meta
                    .as_ref()
                    .map(|meta| meta.desired_state_version.as_str()),
                Some("9000"),
                "Core cancel metadata carries the migration global generation, not placement generation"
            );
            assert_eq!(cancel.handoff_epoch, 8);
            assert_eq!(cancel.expected_vm_version, expected_version);
            assert_eq!(state.observe_requests().len(), 1);
            assert!(state.resume_requests().is_empty());
        }

        let lease = harness.lease().await;
        assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
        assert_eq!(lease.owner_node_id.as_str(), "node-a");
        assert_eq!(lease.epoch, 7);
        assert_eq!(lease.handoff_destination_node_id, None);
        assert!(lease.handoff_released_unix_ms.is_some());

        // A terminal failed Core row is never re-dispatched.
        let source_calls = harness.source_state.migrate_requests().len();
        let dest_calls = harness.dest_state.migrate_requests().len();
        let err = execute_core_migration(&harness.orchestrator, &row, &harness.config(2))
            .await
            .expect_err("terminal Core row refuses replay");
        expect_precondition_code(err, "MIGRATION_DEST_CONFLICT");
        assert_eq!(harness.source_state.migrate_requests().len(), source_calls);
        assert_eq!(harness.dest_state.migrate_requests().len(), dest_calls);

        // Destination observation failure (no durable receiver-ready proof)
        // also aborts pre-cutover with owner-scoped cleanup.
        let harness = new_core_exec_harness("vm-core-dest-observe-fail", "Prepared").await;
        harness.prepare_ticket().await;
        harness
            .dest_state
            .set_observation(FakeCoreMigrationObservation {
                local_phase: "refused".to_string(),
                active: false,
                terminal: false,
                receiver_ready_at: String::new(),
                activation_observed_at: String::new(),
                activated_at: String::new(),
                receive_started_at: String::new(),
                receive_completed_at: String::new(),
                cutover_observed_at: String::new(),
                refusal_code: "MIGRATION_DEST_CONFLICT".to_string(),
                refusal_reason: "destination staging conflict".to_string(),
                operation_state: proto::CoreOperationState::Failed as i32,
                operation_error_code: "MIGRATION_DEST_CONFLICT".to_string(),
                operation_error_message: "destination staging conflict".to_string(),
                ..FakeCoreMigrationObservation::destination_default()
            });
        let row = harness.row().await;
        let err = execute_core_migration(&harness.orchestrator, &row, &harness.config(2))
            .await
            .expect_err("destination refused observation aborts pre-cutover");
        expect_precondition_code(err, "MIGRATION_CUTOVER_UNKNOWN");
        let row = harness.row().await;
        assert_eq!(row.phase, "Failed");
        assert_eq!(row.core_cleanup_pending, 0);
        assert_eq!(row.destination_receiver_ready_at, None);
        assert!(harness.source_state.migrate_requests().is_empty());
        assert_eq!(harness.source_state.cancel_requests().len(), 1);
        assert_eq!(harness.dest_state.cancel_requests().len(), 1);
        let lease = harness.lease().await;
        assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
        assert_eq!(lease.handoff_destination_node_id, None);
    }

    #[tokio::test]
    async fn core_executor_pre_send_cleanup_accepts_destination_not_tracked_outcome() {
        let harness = new_core_exec_harness("vm-core-not-tracked-cleanup", "Prepared").await;
        harness.prepare_ticket().await;
        harness.dest_state.set_cancel_outcome(false, "not_tracked");
        harness.request_cancel().await;
        let row = harness.row().await;
        let err = execute_core_migration(&harness.orchestrator, &row, &harness.config(2))
            .await
            .expect_err("pre-send cancel rolls back with not_tracked destination");
        expect_precondition_code(err, "MIGRATION_CANCELLED");
        let row = harness.row().await;
        assert_eq!(row.phase, "RolledBack");
        assert_eq!(row.core_cancel_state, "confirmed");
        assert_eq!(row.core_cleanup_pending, 0);
        assert_eq!(row.core_cleanup_error, None);
        let expected_observed = core_ms_to_rfc3339(harness.dest_state.observed_at_ms)
            .expect("format observed timestamp");
        assert_eq!(
            row.core_cancel_observed_at.as_deref(),
            Some(expected_observed.as_str())
        );
        assert_eq!(harness.source_state.cancel_requests().len(), 1);
        assert_eq!(harness.dest_state.cancel_requests().len(), 1);
        assert_eq!(harness.source_state.observe_requests().len(), 1);
        assert_eq!(harness.dest_state.observe_requests().len(), 1);
        let lease = harness.lease().await;
        assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
        assert_eq!(lease.owner_node_id.as_str(), "node-a");
        assert_eq!(lease.epoch, 7);
        assert_eq!(lease.handoff_destination_node_id, None);
        assert!(lease.handoff_released_unix_ms.is_some());

        // Terminal retry after convergence cannot reissue cleanup RPCs.
        let err = execute_core_migration(&harness.orchestrator, &row, &harness.config(2))
            .await
            .expect_err("terminal cancelled Core row refuses replay");
        assert!(
            matches!(err, ChvError::Precondition { .. }),
            "terminal replay remains a precondition refusal: {err:?}"
        );
        let row_after = harness.row().await;
        assert_eq!(row_after.phase, "RolledBack");
        assert_eq!(row_after.core_cancel_state, "confirmed");
        assert_eq!(
            row_after.core_cancel_observed_at,
            row.core_cancel_observed_at
        );
        assert_eq!(harness.source_state.cancel_requests().len(), 1);
        assert_eq!(harness.dest_state.cancel_requests().len(), 1);
        assert_eq!(harness.source_state.observe_requests().len(), 1);
        assert_eq!(harness.dest_state.observe_requests().len(), 1);
    }

    #[tokio::test]
    async fn core_executor_pre_send_cancel_refusal_parks_without_confirming_cancellation() {
        let harness = new_core_exec_harness("vm-core-cancel-refusal", "Prepared").await;
        harness.prepare_ticket().await;
        harness.dest_state.set_cancel_outcome(false, "failed");
        harness.request_cancel().await;
        let row = harness.row().await;
        let err = execute_core_migration(&harness.orchestrator, &row, &harness.config(2))
            .await
            .expect_err("destination cancel refusal must fail pre-send cleanup closed");
        expect_precondition_code(err, "MIGRATION_CLEANUP_PENDING");
        let row = harness.row().await;
        assert_eq!(row.phase, "NeedsAttention");
        assert_eq!(row.core_cleanup_pending, 1);
        assert_eq!(row.core_cancel_state, "blocked");
        assert_eq!(row.core_cancel_observed_at, None);
        let cleanup_error = row
            .core_cleanup_error
            .as_deref()
            .expect("cleanup refusal detail");
        assert!(
            cleanup_error.contains("inconsistent outcome") && cleanup_error.contains("Destination"),
            "{cleanup_error}"
        );
        assert!(row
            .error_message
            .as_deref()
            .is_some_and(|message| message.contains("without confirming cancellation")));
        let lease = harness.lease().await;
        assert_eq!(
            lease.state,
            chv_controlplane_store::LeaseState::HandoffPrepared
        );
        assert_eq!(lease.handoff_released_unix_ms, None);
        let source_cancels = harness.source_state.cancel_requests();
        let dest_cancels = harness.dest_state.cancel_requests();
        assert_eq!(source_cancels.len(), 1);
        assert_eq!(dest_cancels.len(), 1);
        assert_eq!(source_cancels[0].expected_vm_version, 11);
        assert_eq!(dest_cancels[0].expected_vm_version, 1);
        assert!(harness.source_state.observe_requests().is_empty());
        assert!(harness.dest_state.observe_requests().is_empty());
    }

    #[tokio::test]
    async fn core_executor_cleanup_detects_pre_fix_cp_owned_ticket_and_parks_manual_disposition() {
        let harness = new_core_exec_harness("vm-core-pre-fix-cleanup", "Prepared").await;
        // Simulate a row prepared before the ownership fix: the ticket names
        // the CP operation id, not the canonical Core destination owner.
        let repo = chv_controlplane_store::VolumeLeaseRepository::new(harness.pool.clone());
        let volume = ResourceId::new("vol-1").expect("volume id");
        let dest = NodeId::new("node-b").expect("node id");
        repo.prepare_handoff_batch(
            std::slice::from_ref(&volume),
            &dest,
            &harness.operation_id,
            now_ms(),
        )
        .await
        .expect("prepare pre-fix ticket");
        harness
            .dest_state
            .set_migrate_failure("MIGRATION_DEST_CONFLICT", "destination staging refused");
        let row = harness.row().await;
        let err = execute_core_migration(&harness.orchestrator, &row, &harness.config(2))
            .await
            .expect_err("pre-fix CP-owned ticket fails cleanup closed");
        expect_precondition_code(err, "MIGRATION_CLEANUP_PENDING");
        let row = harness.row().await;
        assert_eq!(row.phase, "NeedsAttention");
        assert_eq!(row.core_cleanup_pending, 1);
        assert_eq!(row.core_cancel_state, "needs_attention");
        assert_eq!(row.core_cancel_observed_at, None);
        let cleanup_error = row
            .core_cleanup_error
            .as_deref()
            .expect("manual-disposition cleanup error");
        assert!(
            cleanup_error.contains("manual disposition required")
                && cleanup_error.contains(&harness.operation_id),
            "{cleanup_error}"
        );
        let lease = harness.lease().await;
        assert_eq!(
            lease.state,
            chv_controlplane_store::LeaseState::HandoffPrepared,
            "pre-fix CP-owned ticket must remain untouched"
        );
        assert_eq!(
            lease.handoff_operation_id.as_deref(),
            Some(harness.operation_id.as_str())
        );
        assert_eq!(lease.handoff_released_unix_ms, None);
        let source_cancels = harness.source_state.cancel_requests();
        let dest_cancels = harness.dest_state.cancel_requests();
        assert_eq!(source_cancels.len(), 1);
        assert_eq!(dest_cancels.len(), 1);
        assert_eq!(source_cancels[0].expected_vm_version, 11);
        assert_eq!(dest_cancels[0].expected_vm_version, 1);
        assert!(harness.source_state.observe_requests().is_empty());
        assert!(harness.dest_state.observe_requests().is_empty());
    }

    #[tokio::test]
    async fn core_executor_cleanup_detects_pre_fix_ticket_with_mismatched_destination_and_epoch() {
        let harness = new_core_exec_harness("vm-core-pre-fix-mismatch", "Prepared").await;
        let repo = chv_controlplane_store::VolumeLeaseRepository::new(harness.pool.clone());
        let volume = ResourceId::new("vol-1").expect("volume id");
        let dest = NodeId::new("node-b").expect("node id");
        repo.prepare_handoff_batch(
            std::slice::from_ref(&volume),
            &dest,
            &harness.operation_id,
            now_ms(),
        )
        .await
        .expect("prepare pre-fix ticket");
        // Pre-fix ticket metadata may carry a stale destination or epoch. The
        // CP operation id alone must still make absence verification fail
        // closed and never report the canonical owner as absent.
        sqlx::query(
            "UPDATE volume_lease SET handoff_destination_node_id = 'node-a', \
             handoff_epoch = 999 WHERE volume_id = 'vol-1'",
        )
        .execute(&harness.pool)
        .await
        .expect("corrupt pre-fix ticket destination/epoch metadata");
        harness
            .dest_state
            .set_migrate_failure("MIGRATION_DEST_CONFLICT", "destination staging refused");
        let row = harness.row().await;
        let err = execute_core_migration(&harness.orchestrator, &row, &harness.config(2))
            .await
            .expect_err("mismatched pre-fix CP-owned ticket still fails cleanup closed");
        expect_precondition_code(err, "MIGRATION_CLEANUP_PENDING");
        let row = harness.row().await;
        assert_eq!(row.phase, "NeedsAttention");
        assert_eq!(row.core_cleanup_pending, 1);
        assert_eq!(row.core_cancel_state, "needs_attention");
        assert_eq!(row.core_cancel_observed_at, None);
        let cleanup_error = row
            .core_cleanup_error
            .as_deref()
            .expect("manual-disposition cleanup error");
        assert!(
            cleanup_error.contains("manual disposition required")
                && cleanup_error.contains(&harness.operation_id),
            "{cleanup_error}"
        );
        let lease = harness.lease().await;
        assert_eq!(
            lease.state,
            chv_controlplane_store::LeaseState::HandoffPrepared,
            "mismatched pre-fix CP-owned ticket must remain untouched"
        );
        assert_eq!(
            lease.handoff_operation_id.as_deref(),
            Some(harness.operation_id.as_str())
        );
        assert_eq!(
            lease
                .handoff_destination_node_id
                .as_ref()
                .map(|node| node.as_str()),
            Some("node-a")
        );
        assert_eq!(lease.handoff_epoch, Some(999));
        assert_eq!(lease.handoff_released_unix_ms, None);
        assert!(harness.source_state.observe_requests().is_empty());
        assert!(harness.dest_state.observe_requests().is_empty());
    }

    #[tokio::test]
    async fn core_executor_source_send_failure_and_unknown_park_needs_attention_without_cleanup() {
        for grpc_error in [false, true] {
            let vm_id = if grpc_error {
                "vm-core-source-unknown"
            } else {
                "vm-core-source-failed"
            };
            let harness = new_core_exec_harness(vm_id, "Prepared").await;
            harness.prepare_ticket().await;
            if grpc_error {
                harness.source_state.set_migrate_grpc_error();
            } else {
                harness
                    .source_state
                    .set_migrate_failure("MIGRATION_SOURCE_UNREACHABLE", "source send refused");
            }
            let row = harness.row().await;
            let err = execute_core_migration(&harness.orchestrator, &row, &harness.config(2))
                .await
                .expect_err("source send failure after send marker is ambiguous");
            expect_precondition_code(err, "MIGRATION_CUTOVER_UNKNOWN");

            let row = harness.row().await;
            assert_eq!(row.phase, "NeedsAttention");
            assert_eq!(row.core_cancel_state, "needs_attention");
            assert_eq!(row.core_cleanup_pending, 0);
            assert_eq!(row.core_cleanup_error, None);
            assert!(row.send_invoked_at.is_some());
            assert!(row.destination_receiver_ready_at.is_some());
            assert_eq!(row.cutover_at, None);
            assert!(row.core_cancel_observed_at.is_none());

            assert_eq!(harness.source_state.migrate_requests().len(), 1);
            assert!(harness.source_state.cancel_requests().is_empty());
            assert!(harness.dest_state.cancel_requests().is_empty());
            assert!(harness.source_state.observe_requests().is_empty());
            assert!(harness.dest_state.observe_requests().is_empty());
            assert!(harness.source_state.resume_requests().is_empty());
            assert!(harness.dest_state.resume_requests().is_empty());
            let lease = harness.lease().await;
            assert_eq!(
                lease.state,
                chv_controlplane_store::LeaseState::HandoffPrepared
            );
            assert_eq!(
                lease.handoff_operation_id.as_deref(),
                Some(harness.destination_handoff_owner().as_str())
            );
            assert_eq!(lease.handoff_released_unix_ms, None);

            // Re-running is terminal: no second source dispatch, no cleanup.
            let err = execute_core_migration(&harness.orchestrator, &row, &harness.config(2))
                .await
                .expect_err("NeedsAttention Core row is terminal");
            expect_precondition_code(err, "MIGRATION_CUTOVER_UNKNOWN");
            assert_eq!(harness.source_state.migrate_requests().len(), 1);
            assert!(harness.source_state.cancel_requests().is_empty());
        }
    }

    #[tokio::test]
    async fn core_executor_cancel_respects_durable_pre_send_and_post_boundary_proof() {
        // Cancel before receiver-ready/send: provably pre-send, owner-scoped
        // cleanup runs and cancellation is confirmed only from observation.
        let harness = new_core_exec_harness("vm-core-cancel-presend", "Prepared").await;
        harness.prepare_ticket().await;
        harness.request_cancel().await;
        let row = harness.row().await;
        let err = execute_core_migration(&harness.orchestrator, &row, &harness.config(2))
            .await
            .expect_err("pre-send cancel rolls back");
        expect_precondition_code(err, "MIGRATION_CANCELLED");
        let row = harness.row().await;
        assert_eq!(row.phase, "RolledBack");
        assert_eq!(row.core_cancel_state, "confirmed");
        assert!(row.cancel_requested_at.is_some());
        assert_eq!(row.core_cleanup_pending, 0);
        assert_eq!(row.core_cleanup_error, None);
        let expected_observed = core_ms_to_rfc3339(harness.dest_state.observed_at_ms)
            .expect("format observed timestamp");
        assert_eq!(
            row.core_cancel_observed_at.as_deref(),
            Some(expected_observed.as_str())
        );
        assert!(harness.source_state.migrate_requests().is_empty());
        assert!(harness.dest_state.migrate_requests().is_empty());
        assert_eq!(harness.source_state.cancel_requests().len(), 1);
        assert_eq!(harness.dest_state.cancel_requests().len(), 1);
        let source_cancel = &harness.source_state.cancel_requests()[0];
        assert_eq!(source_cancel.operation_id, harness.operation_id);
        assert_eq!(
            source_cancel
                .meta
                .as_ref()
                .map(|meta| meta.operation_id.as_str()),
            Some(harness.operation_id.as_str())
        );
        assert_eq!(source_cancel.expected_vm_version, 11);
        for cancel in [source_cancel, &harness.dest_state.cancel_requests()[0]] {
            assert_eq!(cancel.expected_placement_generation, 7);
            assert_eq!(
                cancel
                    .meta
                    .as_ref()
                    .map(|meta| meta.desired_state_version.as_str()),
                Some("9000"),
                "pre-send cleanup cancel metadata must carry migration generation 9000"
            );
        }
        let dest_cancel = &harness.dest_state.cancel_requests()[0];
        assert_eq!(dest_cancel.operation_id, harness.operation_id);
        assert_eq!(dest_cancel.expected_vm_version, 1);
        let lease = harness.lease().await;
        assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
        assert_eq!(lease.handoff_destination_node_id, None);
        assert!(lease.handoff_released_unix_ms.is_some());

        // Cancel after durable receiver-ready: cleanup/tombstone is forbidden;
        // the row parks NeedsAttention without confirming cancellation.
        for (vm_id, after_send) in [
            ("vm-core-cancel-receiver-ready", false),
            ("vm-core-cancel-post-send", true),
        ] {
            let harness = new_core_exec_harness(vm_id, "Transferring").await;
            harness.prepare_ticket().await;
            harness.mark("receiver_ready").await;
            if after_send {
                harness.mark("send_invoked").await;
            }
            harness.request_cancel().await;
            let row = harness.row().await;
            let err = execute_core_migration(&harness.orchestrator, &row, &harness.config(2))
                .await
                .expect_err("post-boundary cancel parks NeedsAttention");
            expect_precondition_code(err, "MIGRATION_CUTOVER_UNKNOWN");
            let row = harness.row().await;
            assert_eq!(row.phase, "NeedsAttention", "{vm_id}");
            assert_eq!(row.core_cancel_state, "needs_attention", "{vm_id}");
            assert!(row.cancel_requested_at.is_some(), "{vm_id}");
            assert!(row.core_cancel_observed_at.is_none(), "{vm_id}");
            assert_eq!(row.core_cleanup_pending, 0, "{vm_id}");
            assert!(
                harness.source_state.migrate_requests().is_empty(),
                "{vm_id}"
            );
            assert!(harness.dest_state.migrate_requests().is_empty(), "{vm_id}");
            assert!(harness.source_state.cancel_requests().is_empty(), "{vm_id}");
            assert!(harness.dest_state.cancel_requests().is_empty(), "{vm_id}");
            assert!(
                harness.source_state.observe_requests().is_empty(),
                "{vm_id}"
            );
            assert!(harness.dest_state.observe_requests().is_empty(), "{vm_id}");
            let lease = harness.lease().await;
            assert_eq!(
                lease.state,
                chv_controlplane_store::LeaseState::HandoffPrepared,
                "{vm_id}"
            );
            assert_eq!(lease.handoff_released_unix_ms, None, "{vm_id}");
        }
    }

    #[tokio::test]
    async fn core_executor_placement_conflict_stale_generation_parks_without_overwriting_placement()
    {
        let harness = new_core_exec_harness("vm-core-stale-placement", "Prepared").await;
        harness.prepare_ticket().await;
        sqlx::query("UPDATE vms SET placement_generation = 8 WHERE vm_id = ?")
            .bind(&harness.vm_id)
            .execute(&harness.pool)
            .await
            .expect("simulate concurrent placement mutation");
        let row = harness.row().await;
        let promoter = harness.spawn_promoter();
        let err = execute_core_migration(&harness.orchestrator, &row, &harness.config(5))
            .await
            .expect_err("stale placement generation refuses completion");
        promoter.abort();
        expect_precondition_code(err, "MIGRATION_CUTOVER_UNKNOWN");
        let row = harness.row().await;
        assert_eq!(row.phase, "NeedsAttention");
        assert!(row.destination_promoted_at.is_some());
        assert!(row
            .error_message
            .as_deref()
            .is_some_and(|message| message.contains("Core placement completion refused")));
        assert_eq!(row.core_cancel_state, "needs_attention");
        let (node_id, placement_generation): (String, i64) =
            sqlx::query_as("SELECT node_id, placement_generation FROM vms WHERE vm_id = ?")
                .bind(&harness.vm_id)
                .fetch_one(&harness.pool)
                .await
                .expect("read placement");
        assert_eq!(node_id, "node-a");
        assert_eq!(placement_generation, 8);
        let target_node_id: String =
            sqlx::query_scalar("SELECT target_node_id FROM vm_desired_state WHERE vm_id = ?")
                .bind(&harness.vm_id)
                .fetch_one(&harness.pool)
                .await
                .expect("read desired target");
        assert_eq!(target_node_id, "node-a");
        // Post-send ambiguity is never rolled back; the destination remains
        // the activated lease holder at the persisted epoch.
        let lease = harness.lease().await;
        assert_eq!(lease.state, chv_controlplane_store::LeaseState::Held);
        assert_eq!(lease.owner_node_id.as_str(), "node-b");
        assert_eq!(lease.epoch, 8);
    }

    #[tokio::test]
    async fn shared_preflight_hugepage_token_inventory_and_capacity_fail_before_journal() {
        use chv_common::hypervisor::HUGE_PAGE_ACCOUNTING_CAPABILITY;
        use chv_controlplane_store::{
            HugepageInventoryInput, HugepageInventoryRepository, HugepagePoolInput,
            HugepageProbeStatus,
        };

        let pool = create_test_pool().await;
        let state = seed_valid_migration(&pool).await;
        let orchestrator = test_orchestrator(&pool, Some(cidr()));
        sqlx::query(
            "UPDATE vms SET hv_memory_hugepages = 1, hv_memory_hugepage_size_bytes = 2097152 WHERE vm_id = 'vm-a'",
        )
        .execute(&pool)
        .await
        .expect("mark vm hugepage");

        let err = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("token absence refuses hugepage migration");
        match err {
            ChvError::Precondition { code, .. } => {
                assert_eq!(code, "MIGRATION_HUGE_PAGE_UNSUPPORTED")
            }
            other => panic!("unexpected error: {other:?}"),
        }

        let node_repo = NodeRepository::new(pool.clone());
        let now = chv_common::now_unix_ms();
        for node_id in ["node-a", "node-b"] {
            let node = NodeId::new(node_id).expect("node id");
            let mut capabilities = node_repo
                .get_feature_capabilities(&node)
                .await
                .expect("read capabilities");
            capabilities.push(HUGE_PAGE_ACCOUNTING_CAPABILITY.to_string());
            node_repo
                .set_feature_capabilities(&node, &capabilities, now)
                .await
                .expect("seed capability");
        }
        let inventory = HugepageInventoryRepository::new(pool.clone());
        let input = |node_id: &str, total: i64, free: i64, probed: i64| HugepageInventoryInput {
            node_id: NodeId::new(node_id).expect("node id"),
            default_page_size_bytes: 2_097_152,
            probed_unix_ms: probed,
            status: HugepageProbeStatus::Ok,
            detail: None,
            pools: vec![HugepagePoolInput {
                page_size_bytes: 2_097_152,
                total_pages: total,
                free_pages: free,
                reserved_pages: 0,
                surplus_pages: 0,
            }],
        };
        inventory
            .replace(&input("node-a", 2048, 2048, now))
            .await
            .expect("source inventory");
        inventory
            .replace(&input("node-b", 1024, 256, now))
            .await
            .expect("destination inventory");
        let err = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("insufficient destination inventory fast-fails");
        match err {
            ChvError::Precondition { code, .. } => {
                assert_eq!(code, "MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED")
            }
            other => panic!("unexpected error: {other:?}"),
        }

        inventory
            .replace(&input("node-b", 4096, 2048, now))
            .await
            .expect("destination inventory with capacity");
        shared_preflight(&orchestrator, &state)
            .await
            .expect("valid hugepage migration preflight");

        let stale = now - chv_controlplane_store::HUGEPAGE_INVENTORY_STALE_AFTER_MS - 1;
        inventory
            .replace(&input("node-b", 4096, 2048, stale))
            .await
            .expect("stale destination inventory");
        let err = shared_preflight(&orchestrator, &state)
            .await
            .expect_err("stale inventory fails closed");
        match err {
            ChvError::Precondition { code, .. } => {
                assert_eq!(code, "MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE")
            }
            other => panic!("unexpected error: {other:?}"),
        }

        let journaled: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM migrations")
            .fetch_one(&pool)
            .await
            .expect("count migrations");
        assert_eq!(
            journaled, 0,
            "preflight refusals must leave no migration journal row"
        );
    }
}
