use crate::convergence_metrics::SharedConvergenceMetrics;
use crate::fabric_planner::FabricPlanner;
use crate::node_client::NfsSpec as AgentNfsSpec;
use crate::node_client_pool::NodeClientPool;
use crate::node_endpoint::resolve_node_endpoint;
use crate::overlay::OverlayManager;
use chv_config::{AgentTransportConfig, LegacyCopyConfig};
use chv_controlplane_store::{
    destroy_lease_gate, snapshot_name_from_correlation, CloneRetentionReason, CloneTargetDiscard,
    DestroyLeaseClearance, DestroyLeaseRow, HypervisorSettingsRepository, HypervisorSettingsRow,
    NfsMountRecord, NfsMountRepository, NodeRepository, OperationCreateInput, OperationRepository,
    OperationStatusUpdateInput, SnapshotIntentClear, StorePool, TerminalStatusGuard,
    VolumeLeaseRepository, BOOT_DID_NOT_EXECUTE_ERROR_CODE,
};
use chv_controlplane_types::domain::{
    Generation, NodeId, OperationId, OperationStatus, ResourceId, ResourceKind,
};
use chv_errors::ChvError;
use chv_observability::{CHV_NODES_READY, CHV_OPERATION_DURATION_SECONDS, CHV_VMS_TOTAL};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{debug, error, info, warn};

use chv_common::hypervisor::HypervisorOverrides;

const MAX_DISPATCH_RETRIES: i32 = 3;

/// Short re-dispatch cadence for a core-managed async operation the agent
/// reported `in_progress` (#938). The tick claims `RetryPending` rows whose
/// `next_retry_at` has passed, so the same operation id is replayed until the
/// Core journal reaches `Succeeded`/`Failed`.
const CORE_OPERATION_POLL_INTERVAL_SECONDS: i64 = 2;

/// How long an execution observation may stay fresh before the poll switches
/// to a degraded cadence (#938). Elapsed time is measured from
/// `operations.started_at`, the first `in_progress` ack — never from queue or
/// retry-backoff age.
const CORE_OPERATION_POLL_WINDOW_SECONDS: i64 = 30 * 60;

/// Degraded re-dispatch cadence once an execution observation has outlived
/// [`CORE_OPERATION_POLL_WINDOW_SECONDS`] (#938).
const CORE_OPERATION_DEGRADED_POLL_INTERVAL_SECONDS: i64 = 60;

/// Short re-dispatch cadence after the agent reported a still-pending Core
/// topology operation (#951). The node and the Core journal are healthy — the
/// executor simply has not finished — so the row is re-driven without a
/// terminal `Failed` write and without consuming the dispatch-retry budget.
const CORE_OPERATION_PENDING_RETRY_INTERVAL_SECONDS: i64 = 5;

/// Public-safe operator-facing cause written while an execution observation
/// is long-running. This is deliberately NOT a terminal status: a CP timeout
/// is not an executor terminal state, so the row keeps polling and the
/// snapshot marker stays fail-closed.
const CORE_OPERATION_LONG_RUNNING_MESSAGE: &str =
    "the node has not reported a terminal outcome for this operation within the expected window; continuing to poll at a reduced cadence";

/// #947: public-safe poll cause when the node's Core journal reports the
/// operation restart-interrupted (`inspect_required`). This is an observation,
/// not a terminal state: only an explicit operator inspection may resolve the
/// journal row, so the CP keeps polling and the snapshot intent stays set.
const CORE_OPERATION_INSPECT_REQUIRED_MESSAGE: &str = "the node reports this operation requires operator inspection before it can complete; continuing to poll";

/// Error code written when a lifecycle operation is abandoned because a
/// newer mutation for the same VM was accepted while this one was still
/// undelivered. Distinct from `DISPATCH_FAILED` (retries exhausted): the
/// operation's intent was valid when accepted but has been overtaken, so
/// replaying it would apply an older desired state after a newer one.
const SUPERSEDED_ERROR_CODE: &str = "SUPERSEDED";

/// Terminal error code written when the agent's journaled-generation fence
/// refused a dispatched intent and no newer intent is on record in this
/// control plane (#801). Distinct from `SUPERSEDED` (a newer intent *is* on
/// record and is named in the message) and from `AGENT_REJECTED` (the agent
/// examined the request and refused it for any other reason): this code
/// names the fail-closed restore/lost-journal-intent condition, where the
/// intent can never apply but the evidence of what overtook it is missing.
const STALE_GENERATION_ERROR_CODE: &str = "STALE_GENERATION";

/// Failure codes the #368 create re-drive pass will retry (#969).
///
/// The pass exists for the transient backend/unavailable class the agent
/// reports as `RUNTIME_UNAVAILABLE` (`RuntimeFailure::RuntimeUnavailable`).
/// `OPERATOR_RESOLUTION` is included because resolving an inspect-required
/// re-drive as failed is designed to re-arm the bounded loop
/// (`redrive_rearms_after_operator_resolves_inspect_required`). Every other
/// reported code — `INVALID_REQUEST`, `UNSUPPORTED`, `STALE_GENERATION`,
/// `NOT_FOUND`, `CONFLICT`, `RESOURCE_EXHAUSTED`, `INTERNAL`, and unknowns —
/// is deterministic or too broad to prove another attempt is safe, so it is
/// terminal for this pass. A missing/empty code fails closed.
const RETRYABLE_CREATE_FAILURE_CODES: &[&str] = &["RUNTIME_UNAVAILABLE", "OPERATOR_RESOLUTION"];

/// Whether a terminally-failed create's reported code belongs to the #368
/// transient class this pass is allowed to re-drive (#969).
fn create_failure_is_retryable(reported_error: Option<&str>) -> bool {
    reported_error
        .map(str::trim)
        .is_some_and(|code| RETRYABLE_CREATE_FAILURE_CODES.contains(&code))
}

/// #979: clone refusal codes that a clone's FIRST dispatch can raise before
/// stord publishes `{target}.img` (copy_volume refuses NFS-source, qcow2 and
/// capacity before copy_to_part; the Core runtime refuses unsafe ids and
/// running attachments before prepare_volume_clone). This list alone is NOT
/// proof the artifact is absent: the legacy path re-dispatches the same
/// operation, and a later attempt can raise the same code after an earlier
/// attempt already published the artifact (#959). The store therefore also
/// requires `operations.dispatch_attempts = 1`; any re-dispatch retains the
/// target for operator repair.
const CLONE_REFUSAL_PRE_PUBLISH_CODES: &[&str] = &[
    // core-managed ack codes
    "UNSUPPORTED",
    "RESOURCE_EXHAUSTED",
    "SNAPSHOT_IN_USE",
    "INVALID_REQUEST",
    "NOT_FOUND",
    "CONFLICT",
    // legacy-agent ack codes (same refusals, ChvError spelling)
    "SNAPSHOT_UNSUPPORTED_BACKEND",
    "CLONE_CAPACITY",
    "INVALID_ARGUMENT",
    // dispatch-time deterministic refusal
    "UNSUPPORTED_BY_AGENT",
];

fn clone_refusal_code_is_pre_publish(reported_error: Option<&str>) -> bool {
    reported_error
        .map(str::trim)
        .is_some_and(|code| CLONE_REFUSAL_PRE_PUBLISH_CODES.contains(&code))
}

/// #979: build the discard descriptor for a refused clone. Returns `None`
/// when the row lacks the generation or the `source=` dispatch payload —
/// without both there is no structural proof of which target row a delete
/// would be removing, so the caller must fall back to the terminal write.
fn clone_target_discard(row: &AcceptedOperationRow) -> Option<CloneTargetDiscard<'_>> {
    let desired_generation = row.desired_generation?;
    let source = row.correlation_id.as_deref()?;
    let source_volume_id = source.strip_prefix("source=").unwrap_or(source);
    if source_volume_id.is_empty() {
        return None;
    }
    Some(CloneTargetDiscard {
        volume_id: &row.resource_id,
        source_volume_id,
        desired_generation,
    })
}

/// VM lifecycle operations whose intent is strictly ordered per VM. A
/// newer accepted mutation supersedes an older undelivered one, whichever
/// operation type either side is (#798).
///
/// Every member writes `vm_desired_state.desired_power_state` at acceptance
/// and is dispatched/retried through this pipeline: `StartVm`, `ResumeVm`
/// and `RebootVm` → `Running`; `StopVm`, `ForceStopVm` and `PowerButtonVm` →
/// `Stopped`; `PauseVm` → `Paused`; `DeleteVm` → `Deleted`. One list serves
/// both directions so a new verb can never be ordered in only one of them.
///
/// `DeleteVm` is included: an older delete replayed after a newer start
/// would destroy a VM whose desired state the newer start already rewrote to
/// `Running` — the same superseded-intent defect with a destructive outcome.
///
/// `CreateVm`, `RecreateVm`, and `MigrateVm` are deliberately out of scope:
/// `CreateVm` targets a VM that does not exist yet (nothing to order), and
/// `RecreateVm`/`MigrateVm` are convergent operations that either re-apply a
/// pinned generation or coordinate power inside their own state machine.
const VM_LIFECYCLE_OPS: &[&str] = &[
    "StartVm",
    "StopVm",
    "ForceStopVm",
    "RebootVm",
    "DeleteVm",
    "PauseVm",
    "ResumeVm",
    "PowerButtonVm",
];

/// Translate a dispatched agent ack into the operation's terminal status,
/// error code, and error message.
///
/// The agent's `error_code` is the executor's typed terminal code (e.g.
/// `ATTACH_DISK_BUFFERED_IO`); it must survive to the persisted operation row
/// instead of being replaced by a generic `INTERNAL`/`DISPATCH_FAILED`.
fn agent_ack_terminal(
    result: Option<&control_plane_node_api::control_plane_node_api::ResultMeta>,
) -> (OperationStatus, Option<String>, Option<String>) {
    let (status, agent_error_code, human_summary) = match result {
        Some(meta) => (
            meta.status.clone(),
            meta.error_code.clone(),
            meta.human_summary.clone(),
        ),
        None => (
            chv_common::ACK_STATUS_OK.to_string(),
            String::new(),
            String::new(),
        ),
    };
    let accepted = status.eq_ignore_ascii_case(chv_common::ACK_STATUS_OK);
    let final_status = if accepted {
        OperationStatus::Succeeded
    } else {
        OperationStatus::Failed
    };
    let error_code = (!accepted && !agent_error_code.is_empty()).then_some(agent_error_code);
    let error_message = if accepted { None } else { Some(human_summary) };
    (final_status, error_code, error_message)
}

/// #947: the outcome of a `GetOperationStatus` read, as the execution poll
/// may act on it.
enum CoreOperationObservation {
    /// A positively identified terminal journal row. The CP operation is
    /// terminalised with the same semantics as a terminal agent ack.
    Terminal {
        succeeded: bool,
        error_code: String,
        error_message: String,
    },
    /// The journal reports a restart-interrupted (`InspectRequired`)
    /// operation. Never terminal: only operator inspection resolves it.
    InspectRequired { assessment: String },
    /// Non-terminal, not found, identity mismatch, unsupported observation,
    /// old agent, timeout, transport failure, or an unbuildable identity.
    /// The existing fail-closed poll continues unchanged.
    NonTerminal,
}

/// #947: build the Core-journal read identity for a core-managed execution
/// operation from the same persisted row data the dispatch uses.
///
/// Returns `None` when the row cannot be bound (not one of the three
/// execution kinds, no positive desired generation, empty subject), in which
/// case the poll must not attempt a read.
///
/// The subject is exactly the dispatch's journal subject: the source volume
/// for `SnapshotVolume`, the TARGET volume for `CloneVolume` (the target is
/// `resource_id`; the source rides `correlation_id` and must never be the
/// read subject), and the VM for `SnapshotVm`. The agent derives the Core
/// operation id from this identity — the CP never sends it.
fn core_operation_status_identity(
    row: &AcceptedOperationRow,
) -> Option<(
    control_plane_node_api::control_plane_node_api::CoreOperationKind,
    &str,
    u64,
)> {
    use control_plane_node_api::control_plane_node_api::CoreOperationKind;
    let kind = match row.operation_type.as_str() {
        "SnapshotVolume" => CoreOperationKind::SnapshotVolume,
        "CloneVolume" => CoreOperationKind::CloneVolume,
        "SnapshotVm" => CoreOperationKind::SnapshotVm,
        _ => return None,
    };
    let generation = row
        .desired_generation
        .and_then(|generation| u64::try_from(generation).ok())
        .filter(|generation| *generation > 0)?;
    let subject_id = row.resource_id.as_str();
    if subject_id.is_empty() {
        return None;
    }
    Some((kind, subject_id, generation))
}

/// Returns the id of a newer accepted VM mutation that supersedes `row`,
/// or `None` when the row is still the newest intent (or is not a VM
/// power operation at all).
///
/// Ordering uses `operations.desired_generation`, the acceptance-time
/// generation reserved from the durable `generation_sequence` inside the
/// operation-insert transaction (#972), so a newer acceptance always has a
/// strictly greater generation. A newer row in `Accepted`, `Running`,
/// `RetryPending`, or `Succeeded` already wrote `vm_desired_state` when it
/// was accepted, so it defines the current desired state and must win. A
/// newer `Failed` row supersedes only when its intent write landed (the
/// desired generation reached its generation); a failure before the intent
/// write leaves the older row authoritative. A newer `Pending` row has not
/// been accepted yet (its intent write is still in flight) and a `Rejected`
/// row never wrote desired state, so neither supersedes.
async fn superseded_by(
    pool: &StorePool,
    row: &AcceptedOperationRow,
) -> Result<Option<String>, ChvError> {
    if !VM_LIFECYCLE_OPS.contains(&row.operation_type.as_str()) {
        return Ok(None);
    }
    let Some(generation) = row.desired_generation else {
        // Pre-generation rows cannot be ordered safely; leave them to the
        // agent's resource-version guard and the normal retry policy.
        return Ok(None);
    };
    let placeholders = VM_LIFECYCLE_OPS
        .iter()
        .map(|_| "?")
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        r#"SELECT operation_id FROM operations
           WHERE resource_kind = 'vm' AND resource_id = ?
             AND operation_id != ?
             AND desired_generation IS NOT NULL
             AND desired_generation > ?
             AND operation_type IN ({placeholders})
             AND (
                   status IN ('Accepted', 'Running', 'RetryPending', 'Succeeded')
                   -- A `Failed` row supersedes only when its intent write
                   -- landed. A failure *before* the desired-state write
                   -- (e.g. the intent UPSERT errored) leaves the older
                   -- generation authoritative, so that slower row must
                   -- still be allowed to run.
                   OR (
                        status = 'Failed'
                        AND desired_generation <= (
                            SELECT desired_generation FROM vm_desired_state
                             WHERE vm_id = operations.resource_id
                        )
                   )
             )
           ORDER BY desired_generation DESC, requested_at DESC
           LIMIT 1"#
    );
    let mut query = sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(sql))
        .bind(&row.resource_id)
        .bind(&row.operation_id)
        .bind(generation);
    for operation_type in VM_LIFECYCLE_OPS {
        query = query.bind(operation_type);
    }
    query
        .fetch_optional(pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!(
                "failed to resolve supersession for operation {}: {e}",
                row.operation_id
            ),
        })
}

/// Terminalises a superseded lifecycle operation as `Stale`. It is not a
/// failure: the newer intent wins and is (or has been) dispatched on its
/// own, so the row must leave the retry set without triggering one.
async fn mark_superseded(
    operation_repo: &OperationRepository,
    row: &AcceptedOperationRow,
    newer_operation_id: &str,
    updated_unix_ms: i64,
) -> Result<(), ChvError> {
    let operation_id =
        OperationId::new(row.operation_id.clone()).map_err(|e| ChvError::Internal {
            reason: format!("invalid operation id {}: {e}", row.operation_id),
        })?;
    operation_repo
        .update_status(&OperationStatusUpdateInput {
            operation_id,
            status: OperationStatus::Stale,
            error_code: Some(SUPERSEDED_ERROR_CODE.to_string()),
            error_message: Some(format!(
                "superseded by newer lifecycle operation {newer_operation_id}"
            )),
            observed_generation: None,
            updated_by: Some("orchestrator".to_string()),
            updated_unix_ms,
        })
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!(
                "failed to mark operation {} superseded: {e}",
                row.operation_id
            ),
        })?;
    metrics::counter!("orchestrator_operations_superseded_total").increment(1);
    Ok(())
}

/// Build the terminal status update for a row the agent's generation fence
/// refused when no newer intent is on record here (#801).
///
/// The refusal is deterministic: the agent's journal already holds a
/// generation above this row's offered intent, so re-dispatching the same
/// intent can never succeed. Writing the cause explicitly keeps the
/// fail-closed restore case visible in the operations journal instead of
/// leaving the row to exhaust its retry budget on a refusal.
fn stale_generation_status_update(
    row: &AcceptedOperationRow,
    reason: &str,
    updated_unix_ms: i64,
) -> Result<OperationStatusUpdateInput, ChvError> {
    let operation_id =
        OperationId::new(row.operation_id.clone()).map_err(|e| ChvError::Internal {
            reason: format!("invalid operation id {}: {e}", row.operation_id),
        })?;
    Ok(OperationStatusUpdateInput {
        operation_id,
        status: OperationStatus::Stale,
        error_code: Some(STALE_GENERATION_ERROR_CODE.to_string()),
        error_message: Some(format!("agent refused a stale generation: {reason}")),
        observed_generation: None,
        updated_by: Some("orchestrator".to_string()),
        updated_unix_ms,
    })
}

/// Terminal error code written when a dispatch fails because the agent
/// answered gRPC `UNIMPLEMENTED` for the dispatched RPC (#378 §7
/// fast-fail piece). Distinct from `AGENT_REJECTED` (the agent examined
/// and refused the request) and `DISPATCH_FAILED` (retries exhausted):
/// this code names a peer/method mismatch — the agent does not
/// implement the RPC (e.g. a legacy-only surface behind the Core
/// authority), so a verbatim retry can never succeed.
const UNSUPPORTED_BY_AGENT_ERROR_CODE: &str = "UNSUPPORTED_BY_AGENT";

/// Terminal error code written when a pre-fix operation carries no dispatch
/// payload at all (#935). Neither a NULL `correlation_id` nor the idempotency
/// key yields a parseable discriminator, so dispatching the historical
/// default (`size=0`, `force=false`, an empty destination) would apply a
/// different request than the one the caller made. Fail closed instead of
/// retrying a request that can never be reconstructed.
const DISPATCH_PAYLOAD_MISSING_ERROR_CODE: &str = "DISPATCH_PAYLOAD_MISSING";

/// #935: the payload-bearing value, payload-first.
///
/// A new row carries the request parameter in `correlation_id`. A genuine
/// pre-fix row has a NULL column and carries only the accept discriminator as
/// the idempotency key's last segment. A non-NULL column is never second-
/// guessed: a caller-supplied `meta.operation_id` is not a payload, so it
/// fails the prefix parse and the caller terminalises instead of falling back.
fn dispatch_payload_value<'a>(
    correlation_id: Option<&'a str>,
    idempotency_key: &'a str,
) -> &'a str {
    correlation_id
        .unwrap_or_else(|| crate::dispatch_payload::idempotency_discriminator(idempotency_key))
}

/// #935: `ResizeVolume` dispatches the requested size from
/// `operations.correlation_id` (`size=<bytes>`), falling back to the
/// pre-fix idempotency discriminator only when the column is NULL.
///
/// The value must fit `i64`: accept persists `resize_to_bytes` and success
/// persistence writes `volumes.capacity_bytes` as `i64`, so dispatching a
/// larger `u64` would apply a resize the control plane can never record.
fn resize_payload_bytes(correlation_id: Option<&str>, idempotency_key: &str) -> Option<i64> {
    let bytes = dispatch_payload_value(correlation_id, idempotency_key)
        .strip_prefix(crate::dispatch_payload::RESIZE_SIZE_PREFIX)?
        .parse::<u64>()
        .ok()?;
    i64::try_from(bytes).ok()
}

/// #935: `RebootVm` dispatches `force` from `operations.correlation_id`
/// (`force=<bool>`), falling back to the pre-fix idempotency discriminator
/// only when the column is NULL. The parse is exact: a token that merely
/// contains `force=true` is not a payload.
fn reboot_payload_force(correlation_id: Option<&str>, idempotency_key: &str) -> Option<bool> {
    match dispatch_payload_value(correlation_id, idempotency_key)
        .strip_prefix(crate::dispatch_payload::REBOOT_FORCE_PREFIX)?
    {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// #935: `CoredumpVm` dispatches the destination from
/// `operations.correlation_id` verbatim (the bare path, matching
/// `SnapshotVm`/`RestoreSnapshot`). Only a NULL column falls back to the
/// pre-fix `destination=` discriminator; a non-NULL payload is never stripped,
/// because a real path may legitimately start with `destination=`.
///
/// A pre-fix caller-id row has `idempotency_key = request:<correlation_id>`:
/// the old accept wrote `meta.operation_id` into the correlation column, so
/// the value is an operation id even when it happens to look like an absolute
/// path. A post-fix accept with a caller-supplied id has the same key shape
/// but its correlation is the destination payload, so only the equality test
/// distinguishes them. The accept rejects the genuinely ambiguous case where
/// the destination equals the caller id.
///
/// Otherwise the resolved value must be an absolute path, and a NULL column
/// may only be recovered from the exact generated coredump key prefix built
/// from this row's stable identity.
fn coredump_payload_destination(row: &AcceptedOperationRow) -> Option<&str> {
    if let Some(correlation_id) = row.correlation_id.as_deref() {
        if row.idempotency_key.strip_prefix("request:") == Some(correlation_id) {
            return None;
        }
        return crate::dispatch_payload::is_absolute_coredump_destination(correlation_id)
            .then_some(correlation_id);
    }
    let node_id = row.node_id.as_deref()?;
    let desired_generation = row.desired_generation?;
    crate::dispatch_payload::coredump_destination_from_key(
        &row.operation_type,
        node_id,
        &row.resource_id,
        desired_generation,
        &row.idempotency_key,
    )
    .filter(|destination| crate::dispatch_payload::is_absolute_coredump_destination(destination))
}

/// E07.5: refuse an `nfs` create whose requested capacity exceeds the node's
/// *fresh* `available_bytes`. The freshness bound is already enforced by the
/// dispatch gate before this runs, so this is the binding capacity check
/// (storage-profile contract §3.3), not a watermark: the export's
/// `min_free_bytes` margin belongs to the offline copy tool, not to create.
///
/// Returns `None` when the export has room (or exactly enough). The refusal is
/// `ResourceExhausted` with the contract's `NFS_CAPACITY_EXHAUSTED` prefix and
/// names the volume, the request, and the fresh availability so the operator
/// can act without inspecting the node.
fn nfs_capacity_refusal(
    volume_id: &str,
    requested_bytes: i64,
    available_bytes: i64,
) -> Option<ChvError> {
    if available_bytes >= requested_bytes {
        return None;
    }
    Some(ChvError::ResourceExhausted {
        reason: format!(
            "NFS_CAPACITY_EXHAUSTED: volume {volume_id} requests {requested_bytes} bytes but the \
             fresh export reports {available_bytes} bytes available; free space on the export or \
             request a smaller volume"
        ),
    })
}

/// E07.2b/E09: the single fresh `nfs`-facts resolver for a dispatch surface.
///
/// Runs the same fail-closed placement gate the volume create/delete arms
/// use (`NFS_FACTS_STALE` / `NFS_EXPORT_UNMOUNTED`) and then reads the
/// validated mount record. The CP `AttachVolume` carrier reuses this so an
/// `nfs` attach can never shape its export identity from a different (older
/// or laxer) facts read than the create path.
///
/// A refusal is returned as `InvalidArgument { field: "nfs" }`; the
/// create/delete callers re-map its reason through their own `refuse`
/// closure so their error class is preserved. Store failures stay
/// `Internal`.
pub(crate) async fn resolve_nfs_mount_record(
    pool: &StorePool,
    node_id: &str,
    surface: &str,
) -> Result<NfsMountRecord, ChvError> {
    let node = NodeId::new(node_id).map_err(|e| ChvError::Internal {
        reason: format!("invalid node id on {surface}: {e}"),
    })?;
    if let Some(reason) = NodeRepository::new(pool.clone())
        .node_nfs_placement_rejection(&node, surface)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to check nfs facts for node {node_id} on {surface}: {e}"),
        })?
    {
        if reason.trim_start().starts_with("NFS_UID_MISMATCH:") {
            return Err(ChvError::AccessDenied {
                resource: format!("nfs export for node {node_id}"),
                reason,
            });
        }
        return Err(ChvError::InvalidArgument {
            field: "nfs".to_string(),
            reason,
        });
    }
    NfsMountRepository::new(pool.clone())
        .get(&node)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to read nfs facts for node {node_id} on {surface}: {e}"),
        })?
        .ok_or_else(|| ChvError::InvalidArgument {
            field: "nfs".to_string(),
            reason: format!(
                "NFS_FACTS_STALE: node {node_id} has no NFS mount report for {surface}"
            ),
        })
}

/// How often a supervised legacy copy refreshes its operation row's
/// `updated_at` so the stuck-operation reaper's age predicates cannot reset a
/// healthy multi-hour copy (#959 PR 3).
const LEGACY_COPY_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(60);

/// Re-dispatch cadence while a supervised legacy copy is genuinely still
/// running (`in_progress` ack) or its post-send state is unknown. The tick
/// replays the same operation id; PR 2's agent fence turns that into an
/// observation rather than a second copy.
const LEGACY_COPY_OBSERVE_RETRY_SECONDS: i64 = 10;

/// Backoff before retrying a copy that was deferred because the lane was full
/// or its queue wait expired. No dispatch attempt was recorded, so this is a
/// scheduling deferral, not a dispatch failure.
const LEGACY_COPY_QUEUE_DEFER_SECONDS: i64 = 10;

/// Age at which a live supervised copy is logged/counted as long-running.
const LEGACY_COPY_LONG_RUNNING_SECONDS: u64 = 30 * 60;

/// Which dispatch lane produced an ack/error. The supervision lane changes
/// only the ambiguous-copy classification; terminal writes still go through
/// the same helpers as the inline path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DispatchLane {
    Inline,
    /// `send_started` distinguishes a pre-send failure (resolve/connect/
    /// attempt-record) from a post-send one whose copy may already be live.
    SupervisedLegacyCopy {
        send_started: bool,
    },
}

impl DispatchLane {
    fn is_supervised(self) -> bool {
        matches!(self, Self::SupervisedLegacyCopy { .. })
    }

    fn send_started(self) -> bool {
        matches!(self, Self::SupervisedLegacyCopy { send_started: true })
    }
}

/// Why applying an ack did not complete.
///
/// The agent's error is borrowed, not consumed, so a supervised copy can keep
/// its complete [`CopyOutcome`] for a retry when a lifecycle write fails; the
/// inline caller still owns the ack and can return the original error.
enum DispatchAckError<'a> {
    /// The peer refused or the call failed; the caller applies the shared
    /// dispatch-error policy.
    Agent(&'a ChvError),
    /// A lifecycle/store write failed. Re-applying the same outcome may
    /// succeed, so the caller must not discard it.
    Store(ChvError),
}

/// A claimed legacy copy waiting for a scheduler slot.
struct QueuedCopy {
    row: AcceptedOperationRow,
    node_id: String,
    enqueued_at: Instant,
    /// When the tick last refreshed this row's `updated_at`. A queued copy is
    /// owner-held (the registry protects it from the reaper), so its
    /// `queue_timeout` may exceed the reaper's 600 s copy grace.
    last_heartbeat: Instant,
    attempt_id: u64,
}

/// A legacy copy the tick has started. The join handle is kept only so
/// shutdown can abort it; the tick never awaits it.
///
/// The claimed row is retained so a task that ends without posting an
/// outcome (panic or unexpected abort) can still be routed through the
/// non-terminal observation path.
struct RunningCopy {
    attempt_id: u64,
    row: AcceptedOperationRow,
    node_id: String,
    started_at: Instant,
    last_heartbeat: Instant,
    join: JoinHandle<()>,
}

/// The result a supervised copy task sends back to the tick. The task writes
/// no lifecycle state; the tick owns every operation-row transition.
struct CopyOutcome {
    operation_id: String,
    attempt_id: u64,
    row: AcceptedOperationRow,
    node_id: String,
    outcome: Result<control_plane_node_api::control_plane_node_api::AckResponse, ChvError>,
    /// `true` once the task has invoked the RPC after recording the dispatch
    /// attempt. A `false`/`Err` pair is a pre-send failure (bounded retry); a
    /// `true`/`Err` pair is ambiguous (the copy may be live: observe, never
    /// terminalise).
    send_started: bool,
}

/// Disposition of a failed [`CopyOutcome`] that the tick tried to retain.
enum RequeueOutcome {
    /// Retained in `retry_outcomes` for a later tick.
    Queued,
    /// The bounded retry queue is full; the caller must observe the copy
    /// through the replay fence instead of holding its lane slot.
    Overflow(Box<CopyOutcome>),
    /// The `RunningCopy` that produced the outcome is already gone.
    /// Unreachable from the single-threaded tick (an application failure
    /// keeps the entry registered), but a vanished entry must be surfaced
    /// rather than silently dropping the outcome.
    Vanished,
}

/// Tick-owned scheduler state for legacy volume copies (#959 PR 3).
///
/// Deliberately a plain `std::sync::Mutex`: every critical section below is
/// synchronous (queue edits, metric reads, spawning a task); the lock is
/// never held across an `.await`.
struct LegacyCopyRegistry {
    queued: VecDeque<QueuedCopy>,
    running: HashMap<String, RunningCopy>,
    /// Outcomes whose lifecycle write failed. Bounded by `max_concurrent`
    /// because every entry still owns a running slot; retried on later ticks
    /// so a transient store failure cannot wedge the lane.
    retry_outcomes: VecDeque<CopyOutcome>,
    attempt_seq: u64,
    shutting_down: bool,
    config: LegacyCopyConfig,
    outcomes_tx: mpsc::UnboundedSender<CopyOutcome>,
    outcomes_rx: mpsc::UnboundedReceiver<CopyOutcome>,
}

impl LegacyCopyRegistry {
    fn new(config: LegacyCopyConfig) -> Self {
        let (outcomes_tx, outcomes_rx) = mpsc::unbounded_channel();
        Self {
            queued: VecDeque::new(),
            running: HashMap::new(),
            retry_outcomes: VecDeque::new(),
            attempt_seq: 0,
            shutting_down: false,
            config,
            outcomes_tx,
            outcomes_rx,
        }
    }

    fn next_attempt_id(&mut self) -> u64 {
        self.attempt_seq = self.attempt_seq.saturating_add(1);
        self.attempt_seq
    }

    fn node_running(&self, node_id: &str) -> usize {
        self.running
            .values()
            .filter(|copy| copy.node_id == node_id)
            .count()
    }

    fn has_node_slot(&self, node_id: &str) -> bool {
        self.running.len() < self.config.max_concurrent as usize
            && self.node_running(node_id) < self.config.max_concurrent_per_node as usize
    }

    fn has_global_slot(&self) -> bool {
        self.running.len() < self.config.max_concurrent as usize
    }
}

/// Everything a supervised copy task needs, cloned once when it starts so the
/// task never borrows the orchestrator.
#[derive(Clone)]
struct LegacyCopyTaskContext {
    pool: StorePool,
    operation_repo: OperationRepository,
    agent_transport: AgentTransportConfig,
    node_client_pool: NodeClientPool,
    config: LegacyCopyConfig,
}

/// What the scheduler decided for one claimed copy. Only `Queued`/`Started`
/// keep the row in the lane; every `Deferred*` hands it back to the ordinary
/// retry claim without recording a dispatch attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LegacyCopyAdmission {
    Started,
    Queued,
    DeferredQueueFull,
    DeferredShuttingDown,
}

impl LegacyCopyTaskContext {
    /// Resolve, connect, record the dispatch attempt and send the copy RPC.
    ///
    /// Returns `(result, send_started)`. `send_started` is `false` until the
    /// dispatch attempt is durably recorded, so the tick can treat a
    /// resolve/connect/attempt-record failure as a provably pre-send failure
    /// (bounded retry) rather than an ambiguous live copy. Once the attempt
    /// row exists, the RPC is attempted and every outcome — including a
    /// timeout or transport loss — is ambiguous: the copy may be live.
    ///
    /// The task performs no lifecycle write. It only increments the dispatch
    /// counter (immediately before the RPC) and reports the raw result.
    async fn dispatch(
        &self,
        row: &AcceptedOperationRow,
        node_id: &str,
    ) -> (
        Result<control_plane_node_api::control_plane_node_api::AckResponse, ChvError>,
        bool,
    ) {
        // Defense in depth: a node may be tombstoned between the claim and
        // this task. Never send a copy to a removed host. Returning an error
        // with `send_started = false` lets the tick's shared pre-send policy
        // terminalise a node-removal failure (it re-checks the tombstone).
        match sqlx::query_scalar::<_, Option<String>>(
            "SELECT removed_at FROM nodes WHERE node_id = ?",
        )
        .bind(node_id)
        .fetch_optional(&self.pool)
        .await
        {
            Ok(Some(Some(_))) => {
                return (
                    Err(ChvError::InvalidArgument {
                        field: "node_id".to_string(),
                        reason: format!("node {node_id} was removed"),
                    }),
                    false,
                );
            }
            Ok(_) => {}
            Err(error) => {
                return (
                    Err(ChvError::Internal {
                        reason: format!("failed to check node tombstone: {error}"),
                    }),
                    false,
                );
            }
        }

        let node_repo = NodeRepository::new(self.pool.clone());
        let resolved = match resolve_node_endpoint(&node_repo, &self.agent_transport, node_id).await
        {
            Ok(resolved) => resolved,
            Err(error) => return (Err(error), false),
        };
        let mut client = match self
            .node_client_pool
            .get_or_connect(node_id, &resolved)
            .await
        {
            Ok(client) => client,
            Err(error) => return (Err(error), false),
        };
        let generation = match Orchestrator::resolve_dispatch_generation(&self.pool, row).await {
            Ok(generation) => generation,
            Err(error) => return (Err(error), false),
        };
        let operation_id = match OperationId::new(row.operation_id.clone()) {
            Ok(operation_id) => operation_id,
            Err(error) => {
                return (
                    Err(ChvError::Internal {
                        reason: format!("invalid operation_id: {error}"),
                    }),
                    false,
                );
            }
        };
        // #979 round 2: record the dispatch attempt immediately before the
        // RPC. The increment is what distinguishes this operation's only
        // provably pre-publish refusal from a re-dispatch, so the clone
        // target may only be discarded on the former.
        if let Err(error) = self
            .operation_repo
            .record_dispatch_attempt(&operation_id)
            .await
        {
            return (
                Err(ChvError::Internal {
                    reason: format!(
                        "failed to record dispatch attempt for {}: {error}",
                        row.operation_id
                    ),
                }),
                false,
            );
        }

        let deadline = self.config.copy_deadline(row.volume_capacity_bytes);
        let result = Self::send_copy_rpc(&mut client, row, node_id, &generation, deadline).await;
        (result, true)
    }

    /// The copy RPC with the copy-scaled deadline and the PR 2 replay marker.
    /// The marker is what lets a re-dispatch observe the live copy instead of
    /// starting a second one (and, for restore, what keeps a duplicate from
    /// overwriting a volume mid-restore).
    async fn send_copy_rpc(
        client: &mut crate::node_client::NodeClient,
        row: &AcceptedOperationRow,
        node_id: &str,
        generation: &str,
        deadline: Duration,
    ) -> Result<control_plane_node_api::control_plane_node_api::AckResponse, ChvError> {
        match row.operation_type.as_str() {
            "SnapshotVolume" => {
                let snapshot_name = row.correlation_id.as_deref().unwrap_or("");
                client
                    .snapshot_volume_with_deadline_and_replay(
                        node_id,
                        &row.resource_id,
                        generation,
                        snapshot_name,
                        &row.operation_id,
                        None,
                        deadline,
                    )
                    .await
            }
            "RestoreVolume" => {
                let snapshot_name = row.correlation_id.as_deref().unwrap_or("");
                client
                    .restore_volume_with_deadline_and_replay(
                        node_id,
                        &row.resource_id,
                        generation,
                        snapshot_name,
                        &row.operation_id,
                        None,
                        deadline,
                    )
                    .await
            }
            "CloneVolume" => {
                let source = row.correlation_id.as_deref().unwrap_or("");
                let source_volume_id = source.strip_prefix("source=").unwrap_or(source);
                client
                    .clone_volume_with_deadline_and_replay(
                        node_id,
                        source_volume_id,
                        &row.resource_id,
                        generation,
                        &row.operation_id,
                        None,
                        deadline,
                    )
                    .await
            }
            other => Err(ChvError::Internal {
                reason: format!("supervised copy called for non-copy operation_type: {other}"),
            }),
        }
    }
}

/// Background task that polls for accepted operations and dispatches them to node agents.
pub struct Orchestrator {
    pool: StorePool,
    operation_repo: OperationRepository,
    agent_transport: AgentTransportConfig,
    kernel_path: String,
    firmware_path: String,
    tick_interval: Duration,
    node_client_pool: NodeClientPool,
    overlay_manager: Option<OverlayManager>,
    fabric_planner: FabricPlanner,
    convergence_metrics: SharedConvergenceMetrics,
    /// Cross-tick memory for retiring cluster metric label sets that
    /// disappeared. The recorder has no delete API, so a departed node or
    /// state/health pair must be explicitly re-written as zero.
    cluster_metric_tracker: crate::cluster_metrics::ClusterMetricTracker,
    /// Dedicated secret for minting short-lived migration authorizations
    /// (issue #663), plus its token lifetime. `None` means disk migrations
    /// fail closed at dispatch unless the explicit development-only
    /// insecure flag is set.
    migration_signing_secret: Option<Vec<u8>>,
    migration_token_ttl: Duration,
    allow_insecure_migration_authorization: bool,
    /// E09 (§5.7): the operator's exclusive migration segment. `None` means
    /// every shared-storage migration is refused with
    /// `MIGRATION_NETWORK_UNISOLATED` (fail closed, no default).
    migration_network_cidr: Option<chv_config::Ipv4Cidr>,
    /// #959 PR 3: the supervised legacy-copy lane's budget/deadline policy.
    legacy_copy: LegacyCopyConfig,
    /// #959 PR 3: tick-owned queue/running registry. The tick is the only
    /// lifecycle writer; tasks dispatch and return an outcome.
    legacy_copy_registry: Mutex<LegacyCopyRegistry>,
}

impl Orchestrator {
    pub fn new(
        pool: StorePool,
        operation_repo: OperationRepository,
        agent_transport: impl Into<AgentTransportConfig>,
        kernel_path: String,
        firmware_path: String,
        node_client_pool: NodeClientPool,
        convergence_metrics: SharedConvergenceMetrics,
    ) -> Self {
        let fabric_planner = FabricPlanner::new(pool.clone());
        let legacy_copy = LegacyCopyConfig::default();
        Self {
            pool,
            operation_repo,
            agent_transport: agent_transport.into(),
            kernel_path,
            firmware_path,
            tick_interval: Duration::from_secs(2),
            node_client_pool,
            overlay_manager: None,
            fabric_planner,
            convergence_metrics,
            cluster_metric_tracker: crate::cluster_metrics::ClusterMetricTracker::default(),
            migration_signing_secret: None,
            migration_token_ttl: chv_common::migration_auth::DEFAULT_MIGRATION_TOKEN_TTL,
            allow_insecure_migration_authorization: false,
            migration_network_cidr: None,
            legacy_copy: legacy_copy.clone(),
            legacy_copy_registry: Mutex::new(LegacyCopyRegistry::new(legacy_copy)),
        }
    }

    /// #959 PR 3: install the `[orchestrator.legacy_copy]` policy from the
    /// loaded control-plane config. Defaults (the `new` value) apply in every
    /// test harness that does not care about the lane.
    pub fn with_legacy_copy_config(mut self, config: LegacyCopyConfig) -> Self {
        self.legacy_copy = config.clone();
        if let Ok(registry) = self.legacy_copy_registry.get_mut() {
            registry.config = config;
        }
        self
    }

    /// Declare the E09 migration-network segment. Unset refuses every
    /// shared-storage migration at preflight (fail closed).
    pub fn with_migration_network_cidr(
        mut self,
        network_cidr: Option<chv_config::Ipv4Cidr>,
    ) -> Self {
        self.migration_network_cidr = network_cidr;
        self
    }

    pub(crate) fn store_pool(&self) -> &StorePool {
        &self.pool
    }

    pub(crate) fn node_clients(&self) -> &NodeClientPool {
        &self.node_client_pool
    }

    pub(crate) fn agent_transport_config(&self) -> &AgentTransportConfig {
        &self.agent_transport
    }

    pub(crate) fn migration_network_cidr(&self) -> Option<chv_config::Ipv4Cidr> {
        self.migration_network_cidr
    }

    /// Configure control-plane migration authorization minting (issue #663).
    /// The secret should be resolved once at startup from the dedicated
    /// `[migration]` config section.
    pub fn with_migration_authorization(
        mut self,
        signing_secret: Option<Vec<u8>>,
        token_ttl: Duration,
        allow_insecure_unauthenticated: bool,
    ) -> Self {
        self.migration_signing_secret = signing_secret;
        self.migration_token_ttl = token_ttl;
        self.allow_insecure_migration_authorization = allow_insecure_unauthenticated;
        self
    }

    /// Set the overlay manager for post-migration FDB updates and gratuitous ARP.
    pub fn with_overlay_manager(mut self, overlay_manager: OverlayManager) -> Self {
        self.overlay_manager = Some(overlay_manager);
        self
    }

    pub async fn run(self, mut shutdown_rx: tokio::sync::watch::Receiver<()>) {
        info!("orchestrator starting");
        let mut interval = tokio::time::interval(self.tick_interval);
        loop {
            tokio::select! {
                _ = interval.tick() => {}
                _ = shutdown_rx.changed() => {
                    info!("orchestrator shutting down");
                    // #959 PR 3: cancel queued copies without sending them and
                    // abort running tasks without writing terminal state. The
                    // claimed rows stay `Running` and recover through the
                    // reaper's orphan path (the existing 600 s grace).
                    self.shutdown_legacy_copy_lane();
                    break;
                }
            }
            if let Err(e) = self.tick().await {
                warn!(error = %e, "orchestrator tick failed");
            }
        }
    }

    pub(crate) async fn tick(&self) -> Result<(), ChvError> {
        let tick_start = std::time::Instant::now();

        // Record tick start in convergence metrics
        {
            let mut cm = self.convergence_metrics.write().await;
            cm.tick_start();
        }

        // Update ADR-009 gauges
        // #792: `live_vms` excludes VMs whose DeleteVm reached terminal
        // Succeeded (the retained `vms` row is an internal tombstone).
        let vm_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM live_vms")
            .fetch_one(&self.pool)
            .await
            .unwrap_or(0);
        metrics::gauge!(CHV_VMS_TOTAL).set(vm_count as f64);

        // Lifecycle lives in `node_observed_state`; `nodes` has no `status`
        // column. This query was silently returning 0 via `unwrap_or(0)`
        // before E06 fixed it.
        let node_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM node_observed_state nos \
             WHERE nos.observed_state = 'TenantReady' \
               AND NOT EXISTS (SELECT 1 FROM nodes n \
                               WHERE n.node_id = nos.node_id AND n.removed_at IS NOT NULL)",
        )
        .fetch_one(&self.pool)
        .await
        .unwrap_or(0);
        metrics::gauge!(CHV_NODES_READY).set(node_count as f64);

        // cluster-1.0 E06: node lifecycle/health, evidence age, and the
        // schedulability gate. Same rows as convergence; failures are logged
        // inside the emitter and never fail the tick.
        crate::cluster_metrics::emit_cluster_metrics(&self.pool, &self.cluster_metric_tracker)
            .await;

        // Compute drift: count resources where desired_generation != observed_generation
        //
        // #855: select through `live_vms`, the single source of truth for
        // the succeeded-delete predicate (migration 0072), instead of
        // counting every `vm_desired_state` row. The join is also what
        // protects rows tombstoned before this fix: their observed row may
        // still be stale and nothing will re-stamp them, so only live VMs
        // may contribute to the ADR-009 VM drift gauge.
        let vm_drift: i64 = sqlx::query_scalar(
            r#"
            SELECT COUNT(*) FROM vm_desired_state vds
            JOIN live_vms lv ON lv.vm_id = vds.vm_id
            LEFT JOIN vm_observed_state vos ON vds.vm_id = vos.vm_id
            WHERE vds.desired_generation != COALESCE(vos.observed_generation, -1)
            "#,
        )
        .fetch_one(&self.pool)
        .await
        .unwrap_or(0);

        // #887/#876 review: select through `live_volumes`, the single source
        // of truth for the succeeded-delete predicate, like `live_vms`. An
        // in-flight or terminally Failed delete stays visible and counts as
        // drift; only a succeeded-delete tombstone is excluded. Its observed
        // row is also converged at completion, so this join protects
        // pre-fix tombstones whose row can no longer be re-stamped.
        let volume_drift: i64 = sqlx::query_scalar(
            r#"
            SELECT COUNT(*) FROM volume_desired_state vds
            JOIN live_volumes lv ON lv.volume_id = vds.volume_id
            LEFT JOIN volume_observed_state vos ON vds.volume_id = vos.volume_id
            WHERE vds.desired_generation != COALESCE(vos.observed_generation, -1)
            "#,
        )
        .fetch_one(&self.pool)
        .await
        .unwrap_or(0);

        let network_drift: i64 = sqlx::query_scalar(
            r#"
            SELECT COUNT(*) FROM network_desired_state nds
            LEFT JOIN network_observed_state nos ON nds.network_id = nos.network_id
            WHERE nds.desired_generation != COALESCE(nos.observed_generation, -1)
              -- #499: a 'Deleting' tombstone never converges (network
              -- delete is BFF-direct with no agent dispatch, so no
              -- fragment ever reports the tombstone's generation) —
              -- without this exclusion every deleted network would
              -- count as permanent drift. The VM and volume cases are
              -- different after #855: VM tombstones are excluded by
              -- `live_vms` and stamped at delete completion, and volume
              -- tombstones are converged by their dispatch, so they
              -- need no equivalent clause here.
              AND (nds.desired_status IS NULL OR nds.desired_status != 'Deleting')
            "#,
        )
        .fetch_one(&self.pool)
        .await
        .unwrap_or(0);

        let total_drift = (vm_drift + volume_drift + network_drift) as u32;

        // Count pending operations (Accepted + RetryPending)
        let pending_ops: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE status IN ('Accepted', 'RetryPending')",
        )
        .fetch_one(&self.pool)
        .await
        .unwrap_or(0);

        // Update drift in convergence metrics
        {
            let mut cm = self.convergence_metrics.write().await;
            cm.record_drift(total_drift);
            cm.record_pending_operations(pending_ops as u32);
        }

        // #959 PR 3: apply results the supervised copy tasks posted since the
        // last tick, then heartbeat live copies before the reaper runs. Both
        // steps are tick-owned and bounded; neither awaits a copy, and an
        // outcome-application failure never aborts the tick.
        self.drain_legacy_copy_outcomes().await;
        self.heartbeat_legacy_copies().await;
        self.reap_stuck_operations().await?;
        self.check_node_liveness().await?;

        // Atomically claim operations by marking them Running and resolve node_id
        // in the same statement using correlated subqueries in the RETURNING clause.
        // This prevents double-dispatch if tick overlaps (takes longer than interval)
        // and eliminates an N+1 query (was: 2 + N round trips per tick; now: 2).
        // SQLite 3.35+ supports correlated subqueries in RETURNING (sqlx 0.8 bundles 3.46+).
        let claimed_rows = sqlx::query_as::<_, AcceptedOperationRow>(
            r#"
            UPDATE operations SET status = 'Running', updated_by = 'orchestrator'
            WHERE operation_id IN (
                SELECT o.operation_id
                FROM operations o
                WHERE o.status = 'Accepted'
                  AND NOT EXISTS (
                      SELECT 1 FROM nodes n
                      WHERE n.node_id = COALESCE(
                          (SELECT target_node_id FROM vm_desired_state WHERE vm_id = o.resource_id),
                          (SELECT node_id FROM volumes WHERE volume_id = o.resource_id),
                          (SELECT node_id FROM networks WHERE network_id = o.resource_id)
                      )
                        AND n.removed_at IS NOT NULL
                  )
                ORDER BY o.requested_at ASC
                LIMIT 10
            )
            RETURNING
                operation_id,
                idempotency_key,
                operation_type,
                resource_kind,
                resource_id,
                desired_generation,
                expected_generation,
                correlation_id,
                COALESCE(
                    (SELECT target_node_id FROM vm_desired_state WHERE vm_id = operations.resource_id),
                    (SELECT node_id FROM volumes WHERE volume_id = operations.resource_id),
                    (SELECT node_id FROM networks WHERE network_id = operations.resource_id)
                ) AS node_id,
                (SELECT storage_class FROM volumes WHERE volume_id = operations.resource_id) AS volume_storage_class,
                (SELECT capacity_bytes FROM volumes WHERE volume_id = operations.resource_id) AS volume_capacity_bytes,
                (SELECT image_type FROM volumes WHERE volume_id = operations.resource_id) AS volume_image_type,
                (SELECT migratable FROM volumes WHERE volume_id = operations.resource_id) AS volume_migratable,
                (SELECT volume_kind FROM volumes WHERE volume_id = operations.resource_id) AS volume_kind
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to claim accepted operations: {e}"),
        })?;

        // Also claim operations that are pending retry and whose next_retry_at has passed.
        // Same node_id resolution strategy as the Accepted-claim above.
        let retryable_rows = sqlx::query_as::<_, AcceptedOperationRow>(
            r#"
            UPDATE operations SET status = 'Running', updated_by = 'orchestrator'
            WHERE operation_id IN (
                SELECT o.operation_id
                FROM operations o
                WHERE o.status = 'RetryPending'
                  AND o.next_retry_at <= strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                  AND NOT EXISTS (
                      SELECT 1 FROM nodes n
                      WHERE n.node_id = COALESCE(
                          (SELECT target_node_id FROM vm_desired_state WHERE vm_id = o.resource_id),
                          (SELECT node_id FROM volumes WHERE volume_id = o.resource_id),
                          (SELECT node_id FROM networks WHERE network_id = o.resource_id)
                      )
                        AND n.removed_at IS NOT NULL
                  )
                ORDER BY o.next_retry_at ASC
                LIMIT 5
            )
            RETURNING
                operation_id,
                idempotency_key,
                operation_type,
                resource_kind,
                resource_id,
                desired_generation,
                expected_generation,
                correlation_id,
                COALESCE(
                    (SELECT target_node_id FROM vm_desired_state WHERE vm_id = operations.resource_id),
                    (SELECT node_id FROM volumes WHERE volume_id = operations.resource_id),
                    (SELECT node_id FROM networks WHERE network_id = operations.resource_id)
                ) AS node_id,
                (SELECT storage_class FROM volumes WHERE volume_id = operations.resource_id) AS volume_storage_class,
                (SELECT capacity_bytes FROM volumes WHERE volume_id = operations.resource_id) AS volume_capacity_bytes,
                (SELECT image_type FROM volumes WHERE volume_id = operations.resource_id) AS volume_image_type,
                (SELECT migratable FROM volumes WHERE volume_id = operations.resource_id) AS volume_migratable,
                (SELECT volume_kind FROM volumes WHERE volume_id = operations.resource_id) AS volume_kind
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to claim retryable operations: {e}"),
        })?;

        // Combine accepted + retryable claims, preserving order (accepted first, then retryable).
        let mut claimed = Vec::with_capacity(claimed_rows.len() + retryable_rows.len());
        claimed.extend(claimed_rows);
        claimed.extend(retryable_rows);

        // #798: never dispatch (or replay) a lifecycle intent that a newer
        // accepted mutation for the same VM has overtaken.
        let rows = self.discard_superseded_lifecycle_ops(claimed).await;

        // Reflect the dispatchable set, not the raw claim: rows removed as
        // superseded (#798) are already terminal `Stale` and are counted by
        // `orchestrator_operations_superseded_total` instead.
        metrics::gauge!("orchestrator_operations_accepted").set(rows.len() as f64);

        // #959 PR 3: split the claim into the supervised legacy-copy lane and
        // everything else. Eligibility is decided here, at claim time, from
        // one bounded capability lookup for the whole batch — never a
        // per-row query. Ineligible copies keep the inline dispatch path.
        let offloadable = self.legacy_copy_operation_ids(&rows).await;
        let mut inline_rows = Vec::with_capacity(rows.len());
        for row in rows {
            if offloadable.contains(&row.operation_id) {
                self.admit_legacy_copy(row).await?;
            } else {
                inline_rows.push(row);
            }
        }
        // Start as many admitted copies as the global/per-node budgets allow
        // before the inline join, so a busy lane never delays an
        // administrative dispatch on another node.
        self.pump_legacy_copy_lane().await?;
        let rows = inline_rows;

        type DispatchFut<'a> = std::pin::Pin<
            Box<dyn std::future::Future<Output = (usize, Result<(), ChvError>, f64)> + Send + 'a>,
        >;
        let mut futs: Vec<DispatchFut<'_>> = Vec::with_capacity(rows.len());

        for (idx, row) in rows.iter().enumerate() {
            futs.push(Box::pin(async move {
                let start = std::time::Instant::now();
                let result = self.dispatch_operation(row).await;
                let duration = start.elapsed().as_secs_f64();
                (idx, result, duration)
            }));
        }

        let dispatch_results = futures::future::join_all(futs).await;

        for (idx, dispatch_result, duration) in dispatch_results {
            let row = &rows[idx];
            let status_label = if dispatch_result.is_ok() {
                "success"
            } else {
                "failure"
            };
            metrics::counter!(
                "orchestrator_operations_dispatched_total",
                "type" => row.operation_type.clone(),
                "status" => status_label,
            )
            .increment(1);
            metrics::histogram!(
                "orchestrator_dispatch_duration_seconds",
                "type" => row.operation_type.clone(),
            )
            .record(duration);
            metrics::histogram!(
                CHV_OPERATION_DURATION_SECONDS,
                "operation" => row.operation_type.clone(),
            )
            .record(duration);

            if let Err(e) = dispatch_result {
                self.handle_dispatch_error(row, &e, DispatchLane::Inline)
                    .await?;
            }
        }

        // Record dispatch metrics and emit prometheus convergence gauges
        let dispatched_count = rows.len() as u64;
        let elapsed_ms = tick_start.elapsed().as_secs_f64() * 1000.0;
        {
            let mut cm = self.convergence_metrics.write().await;
            cm.record_dispatch(dispatched_count, elapsed_ms);
            cm.emit_prometheus();
        }

        // #368 P2: re-drive terminally-failed creates (bounded).
        self.redrive_failed_creates().await?;

        Ok(())
    }

    /// Shared dispatch-failure classification for the inline and supervised
    /// legacy-copy lanes (#959 PR 3). The body is the tick's historical
    /// post-dispatch error handling, moved here verbatim so a pre-send copy
    /// failure follows the ordinary bounded-retry/exhaustion policy instead of
    /// a second copy of it. `lane` only suppresses the core-managed execution
    /// observation for the legacy-copy lane: a pre-send copy failure was never
    /// journaled on a Core executor.
    async fn handle_dispatch_error(
        &self,
        row: &AcceptedOperationRow,
        e: &ChvError,
        lane: DispatchLane,
    ) -> Result<(), ChvError> {
        warn!(
            operation_id = %row.operation_id,
            operation_type = %row.operation_type,
            error = %e,
            "dispatch failed"
        );

        // #378 §7 fast-fail: gRPC UNIMPLEMENTED is terminal-class
        // for this method on this peer — a verbatim retry can never
        // succeed — so the operation must NOT enter the shared
        // retry arm. This bypass is load-bearing: the retry arm
        // below calls `mark_dispatch_failure_for_retry`, whose
        // predicate would RESURRECT the terminal `Failed` row
        // `dispatch_operation` writes for this class back to
        // `RetryPending`. The terminal row (Failed /
        // UNSUPPORTED_BY_AGENT, carrying the agent's refusal
        // message) is written in `dispatch_operation`'s error arm
        // before the error propagates here.
        if matches!(e, ChvError::Unimplemented { .. }) {
            info!(
                operation_id = %row.operation_id,
                operation_type = %row.operation_type,
                "dispatch refused with Unimplemented: operation failed terminally without retry"
            );
            // The terminal `Failed/UNSUPPORTED_BY_AGENT` status and the
            // snapshot-marker clear were committed together in
            // `dispatch_operation`'s non-retryable arm (#988 round 2).
            return Ok(());
        }

        // #801: a dispatch the agent refused because a newer
        // mutation already reached its journal must not consume the
        // retry budget either. Re-evaluate the ordering predicate
        // first: it is the same authoritative check the
        // pre-dispatch discard applies, so a row that a newer
        // accepted/succeeded lifecycle intent replaced is
        // terminalised as `Stale` now (naming that intent). Rows
        // that are still the newest intent (for example a
        // transient transport failure) fall through to the arm
        // below unchanged.
        if self.terminalise_if_superseded(row).await {
            return Ok(());
        }

        // #801: the agent's journaled-generation fence is
        // deterministic for the offered intent, and the agent
        // tags that refusal in status metadata (so this does not
        // depend on message text). If no newer intent is on
        // record here, this control plane's view is below the
        // agent's journal high-water — for example after a
        // database restore — and the row can never apply.
        // Terminalise it `Stale` with its own cause instead of
        // retrying a refused intent until the retry budget runs
        // out.
        if let ChvError::StaleGenerationRefused { reason } = e {
            info!(
                operation_id = %row.operation_id,
                operation_type = %row.operation_type,
                reason = %reason,
                "dispatch refused on the journaled-generation fence with no newer intent on record; marking Stale without retry"
            );
            if let Err(err) = self.mark_stale_generation(row, reason, now_unix_ms()).await {
                error!(
                    operation_id = %row.operation_id,
                    error = %err,
                    "failed to mark a fenced operation Stale after a dispatch failure"
                );
            }
            return Ok(());
        }

        // MigrateVm has its own durable retry classification. A
        // post-send row must not re-enter the retry arm (the generic
        // arm has no status guard and would resurrect the Failed
        // operation), and an in-flight row belongs to recovery or
        // the reaper, not to a second state machine.
        if row.operation_type == "MigrateVm" {
            let migration_id = format!("mig-{}", row.operation_id);
            match crate::migration::migration_retry_disposition(&self.pool, &migration_id).await {
                Ok(crate::migration::MigrationRetryDisposition::RestartPreSend) => {}
                Ok(disposition) => {
                    info!(
                        operation_id = %row.operation_id,
                        ?disposition,
                        "migration dispatch is not retryable; leaving the terminal operation"
                    );
                    return Ok(());
                }
                Err(err) => {
                    warn!(
                        operation_id = %row.operation_id,
                        error = %err,
                        "failed to classify migration retry; falling back to the generic arm"
                    );
                }
            }
        }

        // #938 review: a remaining dispatch error for a core-managed
        // async execution operation leaves its execution state
        // UNKNOWN (the agent may have journaled and started the copy
        // before the ack or connection was lost). Do not let the
        // generic arm consume the retry budget and then terminalise
        // Failed + clear the snapshot marker. Keep observing instead;
        // `poll_core_operation_execution` schedules normal backoff and
        // switches to the degraded cadence once the execution window
        // is exceeded. The deterministic arms above (Unimplemented,
        // StaleGenerationRefused, superseded intent) still terminalise.
        if !lane.is_supervised()
            && matches!(
                row.operation_type.as_str(),
                "SnapshotVolume" | "CloneVolume" | "SnapshotVm"
            )
        {
            if let Err(poll_err) = self
                .poll_core_operation_execution(
                    row,
                    "core-managed operation dispatch failed; execution state is unknown",
                )
                .await
            {
                error!(
                    operation_id = %row.operation_id,
                    operation_type = %row.operation_type,
                    error = %poll_err,
                    "failed to keep observing a core-managed operation after a dispatch error"
                );
            }
            return Ok(());
        }

        // Check current retry count
        let retry_count: i32 =
            sqlx::query_scalar("SELECT retry_count FROM operations WHERE operation_id = ?")
                .bind(&row.operation_id)
                .fetch_one(&self.pool)
                .await
                .unwrap_or(0);

        let new_retry_count = retry_count + 1;
        if new_retry_count <= MAX_DISPATCH_RETRIES {
            // Schedule retry with exponential backoff: 10s, 20s, 40s.
            // #988 round 2: this is the ONLY write for a retryable
            // dispatch failure — no intermediate terminal
            // `Failed/AGENT_REJECTED` row exists, so a crash cannot
            // strand a terminal row the claim predicates never select
            // again while its snapshot marker stays set.
            let backoff_secs = 10i64 * (1 << (new_retry_count - 1));
            let next_retry =
                time::OffsetDateTime::now_utc() + time::Duration::seconds(backoff_secs);
            let op_id =
                OperationId::new(row.operation_id.clone()).map_err(|e| ChvError::Internal {
                    reason: format!("invalid operation_id: {e}"),
                })?;
            let retry_error_code = if matches!(e, ChvError::Unimplemented { .. }) {
                UNSUPPORTED_BY_AGENT_ERROR_CODE
            } else {
                "AGENT_REJECTED"
            };
            match self
                .operation_repo
                .mark_dispatch_failure_for_retry(
                    &op_id,
                    new_retry_count,
                    &chv_common::datetime::format_rfc3339(next_retry),
                    retry_error_code,
                    &e.to_string(),
                    now_unix_ms(),
                )
                .await
            {
                Err(retry_err) => {
                    error!(
                        operation_id = %row.operation_id,
                        error = %retry_err,
                        "failed to mark operation for retry"
                    );
                }
                Ok(false) => {
                    // A concurrent writer terminalised the row (for
                    // example node removal). Its outcome and marker
                    // clear stand; do not resurrect it.
                    info!(
                        operation_id = %row.operation_id,
                        "operation is no longer retryable; leaving its terminal state"
                    );
                }
                Ok(true) => {
                    info!(
                        operation_id = %row.operation_id,
                        retry = new_retry_count,
                        next_retry_at = %chv_common::datetime::format_rfc3339(next_retry),
                        "operation scheduled for retry"
                    );
                }
            }
        } else {
            // Permanently failed after exhausting retries. #988 round
            // 2: the terminal status and the snapshot-marker clear
            // (plus the Attach/Detach topology revert, when present)
            // commit in one transaction, so no crash window can leave
            // a terminal row with a live marker.
            let status_update = OperationStatusUpdateInput {
                operation_id: OperationId::new(row.operation_id.clone()).map_err(|e| {
                    ChvError::Internal {
                        reason: format!("invalid operation_id: {e}"),
                    }
                })?,
                status: OperationStatus::Failed,
                error_code: Some("DISPATCH_FAILED".into()),
                error_message: Some(format!(
                    "permanently failed after {} retries: {}",
                    MAX_DISPATCH_RETRIES, e
                )),
                observed_generation: None,
                updated_by: Some("orchestrator".into()),
                updated_unix_ms: now_unix_ms(),
            };
            if let Err(update_err) = self
                .complete_terminal_and_clear_snapshot_intent(
                    row,
                    &status_update,
                    TerminalStatusGuard::Unconditional,
                )
                .await
            {
                error!(
                    operation_id = %row.operation_id,
                    error = %update_err,
                    "failed to update operation status after exhausting retries"
                );
            }
        }
        Ok(())
    }

    /// #959 PR 3: operation types the supervised legacy-copy lane may own.
    fn is_legacy_copy_operation(operation_type: &str) -> bool {
        matches!(
            operation_type,
            "SnapshotVolume" | "CloneVolume" | "RestoreVolume"
        )
    }

    /// #959 PR 3: one bounded capability lookup for the whole claim batch.
    ///
    /// Returns the operation ids that may be offloaded: a legacy-authority
    /// node that advertised the PR 2 replay fence. Everything else keeps the
    /// inline path. A lookup failure fails closed (inline dispatch), never
    /// guessed.
    async fn legacy_copy_operation_ids(&self, rows: &[AcceptedOperationRow]) -> HashSet<String> {
        let node_ids: Vec<String> = rows
            .iter()
            .filter(|row| {
                Self::is_legacy_copy_operation(&row.operation_type) && row.node_id.is_some()
            })
            .filter_map(|row| row.node_id.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        if node_ids.is_empty() {
            return HashSet::new();
        }
        let placeholders = std::iter::repeat_n("?", node_ids.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT node_id FROM node_inventory \
             WHERE node_id IN ({placeholders}) \
               AND authority_mode = ? \
               AND legacy_copy_replay_v1 <> 0"
        );
        let mut query = sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(sql));
        for node_id in &node_ids {
            query = query.bind(node_id);
        }
        let eligible_nodes: HashSet<String> = match query
            .bind(chv_controlplane_store::AUTHORITY_MODE_LEGACY)
            .fetch_all(&self.pool)
            .await
        {
            Ok(nodes) => nodes.into_iter().collect(),
            Err(error) => {
                warn!(
                    error = %error,
                    "failed to resolve legacy-copy capability for the claim batch; keeping every copy inline"
                );
                return HashSet::new();
            }
        };
        rows.iter()
            .filter(|row| {
                Self::is_legacy_copy_operation(&row.operation_type)
                    && row
                        .node_id
                        .as_ref()
                        .is_some_and(|node_id| eligible_nodes.contains(node_id))
            })
            .map(|row| row.operation_id.clone())
            .collect()
    }

    /// The copy-scaled deadline for a claimed row. Exposed to the crate so the
    /// supervision tests can pin target-capacity scaling and the unknown-size
    /// ceiling without sleeping for minutes.
    fn legacy_copy_deadline(&self, row: &AcceptedOperationRow) -> Duration {
        self.legacy_copy.copy_deadline(row.volume_capacity_bytes)
    }

    fn legacy_copy_task_context(&self) -> LegacyCopyTaskContext {
        LegacyCopyTaskContext {
            pool: self.pool.clone(),
            operation_repo: self.operation_repo.clone(),
            agent_transport: self.agent_transport.clone(),
            node_client_pool: self.node_client_pool.clone(),
            config: self.legacy_copy.clone(),
        }
    }

    fn set_legacy_copy_gauges(registry: &LegacyCopyRegistry) {
        metrics::gauge!("orchestrator_legacy_copy_queue_depth").set(registry.queued.len() as f64);
        metrics::gauge!("orchestrator_legacy_copy_running").set(registry.running.len() as f64);
    }

    /// Spawn one copy task and register it as running. The caller holds the
    /// registry lock; `tokio::spawn` and the map insert are synchronous, so no
    /// lock is held across an `.await`.
    fn spawn_legacy_copy_locked(
        registry: &mut LegacyCopyRegistry,
        context: &LegacyCopyTaskContext,
        row: AcceptedOperationRow,
        node_id: String,
        attempt_id: u64,
    ) {
        let started_at = Instant::now();
        let operation_id = row.operation_id.clone();
        let task_context = context.clone();
        let task_row = row.clone();
        let task_node_id = node_id.clone();
        let outcomes_tx = registry.outcomes_tx.clone();
        let join = tokio::spawn(async move {
            let (outcome, send_started) = task_context.dispatch(&task_row, &task_node_id).await;
            let _ = outcomes_tx.send(CopyOutcome {
                operation_id: task_row.operation_id.clone(),
                attempt_id,
                row: task_row,
                node_id: task_node_id,
                outcome,
                send_started,
            });
        });
        registry.running.insert(
            operation_id,
            RunningCopy {
                attempt_id,
                row: row.clone(),
                node_id,
                started_at,
                last_heartbeat: started_at,
                join,
            },
        );
    }

    /// Admit one claimed copy: start it now, queue it within `max_queued`, or
    /// defer the row without recording a dispatch attempt.
    async fn admit_legacy_copy(&self, row: AcceptedOperationRow) -> Result<(), ChvError> {
        let Some(node_id) = row.node_id.clone() else {
            return self
                .defer_legacy_copy(&row, "legacy copy has no target node", "deferred_no_node")
                .await;
        };
        let context = self.legacy_copy_task_context();
        let admission = {
            let mut registry = self
                .legacy_copy_registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if registry.shutting_down {
                LegacyCopyAdmission::DeferredShuttingDown
            } else if registry.has_node_slot(&node_id) {
                let attempt_id = registry.next_attempt_id();
                Self::spawn_legacy_copy_locked(
                    &mut registry,
                    &context,
                    row.clone(),
                    node_id,
                    attempt_id,
                );
                LegacyCopyAdmission::Started
            } else if registry.queued.len() < registry.config.max_queued as usize {
                let attempt_id = registry.next_attempt_id();
                let now = Instant::now();
                registry.queued.push_back(QueuedCopy {
                    row: row.clone(),
                    node_id,
                    enqueued_at: now,
                    last_heartbeat: now,
                    attempt_id,
                });
                LegacyCopyAdmission::Queued
            } else {
                LegacyCopyAdmission::DeferredQueueFull
            }
        };
        metrics::counter!(
            "orchestrator_legacy_copy_admissions_total",
            "result" => match admission {
                LegacyCopyAdmission::Started => "started",
                LegacyCopyAdmission::Queued => "queued",
                LegacyCopyAdmission::DeferredQueueFull => "deferred_queue_full",
                LegacyCopyAdmission::DeferredShuttingDown => "deferred_shutdown",
            },
        )
        .increment(1);
        match admission {
            LegacyCopyAdmission::Started | LegacyCopyAdmission::Queued => {
                let registry = self
                    .legacy_copy_registry
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                Self::set_legacy_copy_gauges(&registry);
                Ok(())
            }
            LegacyCopyAdmission::DeferredQueueFull => {
                self.defer_legacy_copy(
                    &row,
                    "legacy copy queue is full; deferring without dispatching",
                    "deferred_queue_full",
                )
                .await
            }
            LegacyCopyAdmission::DeferredShuttingDown => {
                self.defer_legacy_copy(
                    &row,
                    "orchestrator is shutting down; not admitting legacy copies",
                    "deferred_shutdown",
                )
                .await
            }
        }
    }

    /// Start queued copies while a global and that node's slot are free,
    /// scanning past a saturated node, and defer queue waits that expired.
    async fn pump_legacy_copy_lane(&self) -> Result<(), ChvError> {
        let context = self.legacy_copy_task_context();
        let mut deferrals: Vec<(AcceptedOperationRow, &'static str)> = Vec::new();
        {
            let mut registry = self
                .legacy_copy_registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let queue_timeout = Duration::from_secs(registry.config.queue_timeout_seconds);
            let mut index = 0;
            while index < registry.queued.len() {
                if !registry.has_global_slot() {
                    break;
                }
                if registry.queued[index].enqueued_at.elapsed() >= queue_timeout {
                    let queued = registry
                        .queued
                        .remove(index)
                        .expect("queue index is in bounds");
                    metrics::counter!(
                        "orchestrator_legacy_copy_admissions_total",
                        "result" => "deferred_queue_timeout",
                    )
                    .increment(1);
                    metrics::counter!("orchestrator_legacy_copy_queue_timeouts_total").increment(1);
                    deferrals.push((
                        queued.row,
                        "legacy copy queue wait expired; deferring without dispatching",
                    ));
                    continue;
                }
                let node_id = registry.queued[index].node_id.clone();
                if !registry.has_node_slot(&node_id) {
                    // This node is saturated; a later queued copy may belong
                    // to a node with a free slot.
                    index += 1;
                    continue;
                }
                let queued = registry
                    .queued
                    .remove(index)
                    .expect("queue index is in bounds");
                let queue_wait_seconds = queued.enqueued_at.elapsed().as_secs_f64();
                metrics::histogram!("orchestrator_legacy_copy_queue_wait_seconds")
                    .record(queue_wait_seconds);
                info!(
                    operation_id = %queued.row.operation_id,
                    operation_type = %queued.row.operation_type,
                    resource_id = %queued.row.resource_id,
                    node_id = %queued.node_id,
                    attempt_id = queued.attempt_id,
                    capacity_bytes = ?queued.row.volume_capacity_bytes,
                    queue_wait_seconds,
                    "supervised legacy copy left the queue for a free slot"
                );
                metrics::counter!(
                    "orchestrator_legacy_copy_admissions_total",
                    "result" => "started_from_queue",
                )
                .increment(1);
                Self::spawn_legacy_copy_locked(
                    &mut registry,
                    &context,
                    queued.row,
                    queued.node_id,
                    queued.attempt_id,
                );
            }
            Self::set_legacy_copy_gauges(&registry);
        }
        for (row, reason) in deferrals {
            self.defer_legacy_copy(&row, reason, "deferred_queue_timeout")
                .await?;
        }
        Ok(())
    }

    /// Hand a claimed copy row back to the retry claim with `retry_count`
    /// unchanged. No dispatch attempt was recorded: the RPC was never sent.
    async fn defer_legacy_copy(
        &self,
        row: &AcceptedOperationRow,
        reason: &str,
        result_label: &'static str,
    ) -> Result<(), ChvError> {
        let operation_id =
            OperationId::new(row.operation_id.clone()).map_err(|e| ChvError::Internal {
                reason: format!("invalid operation_id: {e}"),
            })?;
        let retry_count: i32 =
            sqlx::query_scalar("SELECT retry_count FROM operations WHERE operation_id = ?")
                .bind(&row.operation_id)
                .fetch_one(&self.pool)
                .await
                .unwrap_or(0);
        let next_retry_at = chv_common::datetime::format_rfc3339(
            time::OffsetDateTime::now_utc()
                + time::Duration::seconds(LEGACY_COPY_QUEUE_DEFER_SECONDS),
        );
        self.operation_repo
            .mark_for_retry(
                &operation_id,
                retry_count,
                &next_retry_at,
                reason,
                now_unix_ms(),
            )
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!(
                    "failed to defer legacy copy {} ({result_label}): {e}",
                    row.operation_id
                ),
            })?;
        info!(
            operation_id = %row.operation_id,
            operation_type = %row.operation_type,
            resource_id = %row.resource_id,
            node_id = ?row.node_id,
            retry_count,
            retry_count_preserved = true,
            dispatch_attempt_recorded = false,
            result = result_label,
            "{reason}"
        );
        Ok(())
    }

    /// #959 PR 3: leave a genuinely-executing copy non-terminal and schedule
    /// the same operation id for a re-dispatch. PR 2's fence turns that
    /// re-dispatch into an observation (or replays the cached terminal ack).
    /// `retry_count` is read and written back unchanged; the `snapshot_op`
    /// marker is never touched.
    async fn observe_legacy_copy(
        &self,
        row: &AcceptedOperationRow,
        observation_message: &str,
    ) -> Result<(), ChvError> {
        let operation_id =
            OperationId::new(row.operation_id.clone()).map_err(|e| ChvError::Internal {
                reason: format!("invalid operation_id: {e}"),
            })?;
        let retry_count: i32 =
            sqlx::query_scalar("SELECT retry_count FROM operations WHERE operation_id = ?")
                .bind(&row.operation_id)
                .fetch_one(&self.pool)
                .await
                .unwrap_or(0);
        let next_retry_at = chv_common::datetime::format_rfc3339(
            time::OffsetDateTime::now_utc()
                + time::Duration::seconds(LEGACY_COPY_OBSERVE_RETRY_SECONDS),
        );
        self.operation_repo
            .mark_for_retry(
                &operation_id,
                retry_count,
                &next_retry_at,
                observation_message,
                now_unix_ms(),
            )
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!(
                    "failed to schedule the legacy-copy observation for {}: {e}",
                    row.operation_id
                ),
            })?;
        metrics::counter!(
            "orchestrator_legacy_copy_observations_total",
            "operation" => row.operation_type.clone(),
        )
        .increment(1);
        info!(
            operation_id = %row.operation_id,
            operation_type = %row.operation_type,
            resource_id = %row.resource_id,
            node_id = ?row.node_id,
            retry_count,
            retry_count_preserved = true,
            next_retry_at = %next_retry_at,
            "{observation_message}"
        );
        Ok(())
    }

    /// Drain ready outcomes and apply each result individually. No failure
    /// escapes into the tick: an application failure is counted, logged and
    /// retained in `retry_outcomes` for a later tick. Afterwards, finished
    /// tasks that never posted an outcome are routed through the ambiguous
    /// observation path.
    async fn drain_legacy_copy_outcomes(&self) {
        // Retry older application failures first, then this tick's results.
        let retries = self.take_retry_outcomes();
        for outcome in retries {
            self.apply_legacy_copy_outcome_or_requeue(outcome).await;
        }
        let ready = self.take_ready_outcomes();
        for outcome in ready {
            self.apply_legacy_copy_outcome_or_requeue(outcome).await;
        }
        self.reap_abandoned_legacy_copy_tasks().await;
    }

    fn take_ready_outcomes(&self) -> Vec<CopyOutcome> {
        let mut registry = self
            .legacy_copy_registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut outcomes = Vec::new();
        while let Ok(outcome) = registry.outcomes_rx.try_recv() {
            outcomes.push(outcome);
        }
        outcomes
    }

    fn take_retry_outcomes(&self) -> Vec<CopyOutcome> {
        let mut registry = self
            .legacy_copy_registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        registry.retry_outcomes.drain(..).collect()
    }

    /// Apply one outcome; on failure keep it for the next tick. Retry-queue
    /// overflow is itself handled as an ambiguous copy rather than dropped,
    /// so no completed task can permanently hold a lane slot.
    async fn apply_legacy_copy_outcome_or_requeue(&self, outcome: CopyOutcome) {
        let operation_id = outcome.operation_id.clone();
        let attempt_id = outcome.attempt_id;
        let node_id = outcome.node_id.clone();
        match self.apply_legacy_copy_outcome(outcome).await {
            Ok(()) => {}
            Err(boxed) => {
                let (outcome, error) = *boxed;
                metrics::counter!("orchestrator_legacy_copy_outcome_apply_failures_total")
                    .increment(1);
                warn!(
                    operation_id = %operation_id,
                    attempt_id,
                    node_id = %node_id,
                    error = %error,
                    "failed to apply a supervised legacy-copy outcome; retaining it for the next tick"
                );
                match self.requeue_failed_outcome(outcome) {
                    RequeueOutcome::Queued => {}
                    RequeueOutcome::Vanished => {
                        metrics::counter!("orchestrator_legacy_copy_requeue_vanished_total")
                            .increment(1);
                        warn!(
                            operation_id = %operation_id,
                            attempt_id,
                            node_id = %node_id,
                            "failed to requeue a supervised legacy-copy outcome: its running entry vanished; dropping the outcome"
                        );
                    }
                    RequeueOutcome::Overflow(overflow) => {
                        let overflow = *overflow;
                        warn!(
                            operation_id = %operation_id,
                            attempt_id,
                            node_id = %node_id,
                            "legacy-copy outcome retry queue is full; observing the copy through the replay fence"
                        );
                        self.abandon_legacy_copy_outcome(
                            overflow,
                            "outcome application failed and the retry queue is full; observing the copy through the replay fence",
                        )
                        .await;
                    }
                }
            }
        }
    }

    /// Retain a failed outcome while its `RunningCopy` still owns the slot.
    /// The retry queue is bounded by the lane width; a full queue hands the
    /// outcome back so the caller can observe it, and a vanished owner is
    /// reported distinctly instead of being treated as a successful queue.
    fn requeue_failed_outcome(&self, outcome: CopyOutcome) -> RequeueOutcome {
        let mut registry = self
            .legacy_copy_registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let still_running = registry
            .running
            .get(&outcome.operation_id)
            .is_some_and(|running| {
                running.attempt_id == outcome.attempt_id && running.node_id == outcome.node_id
            });
        if !still_running {
            return RequeueOutcome::Vanished;
        }
        if registry.retry_outcomes.len() < registry.config.max_concurrent.max(1) as usize {
            registry.retry_outcomes.push_back(outcome);
            RequeueOutcome::Queued
        } else {
            RequeueOutcome::Overflow(Box::new(outcome))
        }
    }

    async fn abandon_legacy_copy_outcome(&self, outcome: CopyOutcome, reason: &str) {
        self.abandon_legacy_copy(&outcome.row, outcome.attempt_id, &outcome.node_id, reason)
            .await;
    }

    /// Release a registry-owned entry and route the row through the
    /// non-terminal observation path. Used for a task that ended without
    /// posting an outcome (panic/unexpected abort) and for retry-queue
    /// overflow: the copy may be live, so a later re-dispatch must be
    /// answered by the PR 2 replay fence, never by a terminal write.
    async fn abandon_legacy_copy(
        &self,
        row: &AcceptedOperationRow,
        attempt_id: u64,
        node_id: &str,
        reason: &str,
    ) {
        let removed = {
            let mut registry = self
                .legacy_copy_registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let matches = registry
                .running
                .get(&row.operation_id)
                .is_some_and(|running| {
                    running.attempt_id == attempt_id && running.node_id == node_id
                });
            let removed = matches.then(|| {
                registry
                    .running
                    .remove(&row.operation_id)
                    .expect("checked above")
            });
            Self::set_legacy_copy_gauges(&registry);
            removed
        };
        if removed.is_none() {
            return;
        }
        metrics::counter!("orchestrator_legacy_copy_abandoned_tasks_total").increment(1);
        warn!(
            operation_id = %row.operation_id,
            operation_type = %row.operation_type,
            node_id,
            attempt_id,
            "{reason}"
        );
        if let Err(error) = self.observe_legacy_copy(row, reason).await {
            error!(
                operation_id = %row.operation_id,
                node_id,
                attempt_id,
                error = %error,
                "failed to schedule observation for an abandoned legacy-copy task; the orphan reaper will recover the row"
            );
        }
    }

    /// A task sends its outcome before it returns, and the outcome channel is
    /// unbounded. Therefore a finished task that still has no outcome after
    /// the channel has been drained (again, after observing the finish) has
    /// panicked or aborted without reporting. Release its slot and observe
    /// the copy instead of letting the entry be protected forever.
    async fn reap_abandoned_legacy_copy_tasks(&self) {
        let candidates = {
            let registry = self
                .legacy_copy_registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if registry.shutting_down || registry.running.is_empty() {
                return;
            }
            let retry_ids: HashSet<&str> = registry
                .retry_outcomes
                .iter()
                .map(|outcome| outcome.operation_id.as_str())
                .collect();
            registry
                .running
                .iter()
                .filter(|(operation_id, running)| {
                    running.join.is_finished() && !retry_ids.contains(operation_id.as_str())
                })
                .map(|(operation_id, running)| {
                    (
                        operation_id.clone(),
                        running.attempt_id,
                        running.node_id.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        if candidates.is_empty() {
            return;
        }

        // A finished task has already sent by the time `is_finished()` is
        // true; take anything that raced the first drain before deciding it
        // never reported.
        let ready = self.take_ready_outcomes();
        for outcome in ready {
            self.apply_legacy_copy_outcome_or_requeue(outcome).await;
        }

        for (operation_id, attempt_id, node_id) in candidates {
            let running = {
                let mut registry = self
                    .legacy_copy_registry
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let retried = registry
                    .retry_outcomes
                    .iter()
                    .any(|outcome| outcome.operation_id == operation_id);
                let matches = !retried
                    && registry.running.get(&operation_id).is_some_and(|running| {
                        running.attempt_id == attempt_id
                            && running.node_id == node_id
                            && running.join.is_finished()
                    });
                let running = matches.then(|| {
                    registry
                        .running
                        .remove(&operation_id)
                        .expect("checked above")
                });
                Self::set_legacy_copy_gauges(&registry);
                running
            };
            let Some(running) = running else {
                continue;
            };
            metrics::counter!("orchestrator_legacy_copy_abandoned_tasks_total").increment(1);
            warn!(
                operation_id = %operation_id,
                operation_type = %running.row.operation_type,
                node_id = %node_id,
                attempt_id,
                "supervised legacy-copy task ended without reporting an outcome; observing the copy through the replay fence"
            );
            if let Err(error) = self
                .observe_legacy_copy(
                    &running.row,
                    "supervised legacy-copy task ended without reporting an outcome; observing the copy through the replay fence",
                )
                .await
            {
                error!(
                    operation_id = %operation_id,
                    node_id = %node_id,
                    attempt_id,
                    error = %error,
                    "failed to schedule observation for an abandoned legacy-copy task; the orphan reaper will recover the row"
                );
            }
        }
    }

    fn copy_outcome_label(
        outcome: &Result<control_plane_node_api::control_plane_node_api::AckResponse, ChvError>,
    ) -> &'static str {
        match outcome {
            Ok(ack) => match ack.result.as_ref().map(|meta| meta.status.as_str()) {
                Some(status) if status.eq_ignore_ascii_case(chv_common::ACK_STATUS_IN_PROGRESS) => {
                    "in_progress"
                }
                Some(status) if status.eq_ignore_ascii_case(chv_common::ACK_STATUS_OK) => "ok",
                _ => "failed",
            },
            Err(ChvError::Unimplemented { .. }) => "unimplemented",
            Err(ChvError::StaleGenerationRefused { .. }) => "stale_generation",
            Err(ChvError::InvalidArgument { .. }) => "invalid_argument",
            Err(ChvError::BackendUnavailable { .. }) => "ambiguous_transport",
            Err(_) => "error",
        }
    }

    /// Apply one task outcome. A result is accepted only if its `attempt_id`
    /// still matches the running entry; duplicates and results from a
    /// superseded attempt are counted and dropped.
    ///
    /// The running entry is removed only after the lifecycle write succeeds.
    /// On failure the complete outcome is handed back to the caller, which
    /// retains it for a later tick; keeping the entry registered (and
    /// heartbeating) is what stops the reaper from stealing the row while the
    /// application is retried.
    async fn apply_legacy_copy_outcome(
        &self,
        outcome: CopyOutcome,
    ) -> Result<(), Box<(CopyOutcome, ChvError)>> {
        let running = {
            let registry = self
                .legacy_copy_registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            registry
                .running
                .get(&outcome.operation_id)
                .filter(|running| {
                    running.attempt_id == outcome.attempt_id && running.node_id == outcome.node_id
                })
                .map(|running| (running.started_at, running.attempt_id))
        };
        let Some((started_at, _attempt_id)) = running else {
            metrics::counter!("orchestrator_legacy_copy_stale_results_total").increment(1);
            warn!(
                operation_id = %outcome.operation_id,
                attempt_id = outcome.attempt_id,
                node_id = %outcome.node_id,
                "dropping a stale or duplicate legacy-copy result"
            );
            return Ok(());
        };

        let operation_id = match OperationId::new(outcome.operation_id.clone()) {
            Ok(operation_id) => operation_id,
            Err(error) => {
                return Err(Box::new((
                    outcome,
                    ChvError::Internal {
                        reason: format!("invalid operation_id: {error}"),
                    },
                )));
            }
        };

        let mut ack_handled = false;
        if !outcome.send_started {
            if let Err(error) = &outcome.outcome {
                match self.node_is_removed(&outcome.node_id).await {
                    Ok(true) => {
                        let status_update = OperationStatusUpdateInput {
                            operation_id: operation_id.clone(),
                            status: OperationStatus::Failed,
                            error_code: Some("NODE_REMOVED".into()),
                            error_message: Some(format!("node {} was removed", outcome.node_id)),
                            observed_generation: None,
                            updated_by: Some("orchestrator".into()),
                            updated_unix_ms: now_unix_ms(),
                        };
                        if let Err(write_error) = self
                            .complete_terminal_and_clear_snapshot_intent(
                                &outcome.row,
                                &status_update,
                                TerminalStatusGuard::ActiveOnly,
                            )
                            .await
                        {
                            return Err(Box::new((outcome, write_error)));
                        }
                        warn!(
                            operation_id = %outcome.operation_id,
                            node_id = %outcome.node_id,
                            error = %error,
                            "supervised legacy copy failed pre-send because its node was removed"
                        );
                        ack_handled = true;
                    }
                    Ok(false) => {}
                    Err(error) => return Err(Box::new((outcome, error))),
                }
            }
        }

        if !ack_handled {
            let lane = DispatchLane::SupervisedLegacyCopy {
                send_started: outcome.send_started,
            };
            match self
                .apply_dispatch_ack(&outcome.row, &outcome.node_id, &outcome.outcome, lane)
                .await
            {
                Ok(()) => {}
                Err(DispatchAckError::Agent(error)) => {
                    if let Err(handler_error) =
                        self.handle_dispatch_error(&outcome.row, error, lane).await
                    {
                        return Err(Box::new((outcome, handler_error)));
                    }
                }
                Err(DispatchAckError::Store(error)) => {
                    return Err(Box::new((outcome, error)));
                }
            }
        }

        // The lifecycle write landed; only now release the lane slot.
        let removed = {
            let mut registry = self
                .legacy_copy_registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let matches = registry
                .running
                .get(&outcome.operation_id)
                .is_some_and(|running| {
                    running.attempt_id == outcome.attempt_id && running.node_id == outcome.node_id
                });
            let removed = matches.then(|| {
                registry
                    .running
                    .remove(&outcome.operation_id)
                    .expect("checked above")
            });
            Self::set_legacy_copy_gauges(&registry);
            removed
        };
        if removed.is_none() {
            warn!(
                operation_id = %outcome.operation_id,
                attempt_id = outcome.attempt_id,
                "legacy-copy running entry disappeared after its outcome applied"
            );
        }

        let elapsed = started_at.elapsed();
        let outcome_label = Self::copy_outcome_label(&outcome.outcome);
        metrics::histogram!(
            "orchestrator_legacy_copy_duration_seconds",
            "operation" => outcome.row.operation_type.clone(),
        )
        .record(elapsed.as_secs_f64());
        metrics::counter!(
            "orchestrator_legacy_copy_attempts_total",
            "operation" => outcome.row.operation_type.clone(),
            "outcome" => outcome_label,
        )
        .increment(1);
        if elapsed >= Duration::from_secs(LEGACY_COPY_LONG_RUNNING_SECONDS) {
            metrics::counter!("orchestrator_legacy_copy_long_running_total").increment(1);
            warn!(
                operation_id = %outcome.operation_id,
                operation_type = %outcome.row.operation_type,
                node_id = %outcome.node_id,
                attempt_id = outcome.attempt_id,
                elapsed_seconds = elapsed.as_secs(),
                "supervised legacy copy completed after a long run"
            );
        }
        info!(
            operation_id = %outcome.operation_id,
            operation_type = %outcome.row.operation_type,
            resource_id = %outcome.row.resource_id,
            node_id = %outcome.node_id,
            attempt_id = outcome.attempt_id,
            capacity_bytes = ?outcome.row.volume_capacity_bytes,
            deadline_seconds = self.legacy_copy_deadline(&outcome.row).as_secs(),
            elapsed_seconds = elapsed.as_secs_f64(),
            outcome = outcome_label,
            send_started = outcome.send_started,
            "supervised legacy-copy attempt completed"
        );
        Ok(())
    }

    /// Refresh `updated_at` for live copies at most once per minute so the
    /// reaper's 600 s age predicates never reset a healthy multi-hour copy.
    async fn heartbeat_legacy_copies(&self) {
        let due: Vec<String> = {
            let mut registry = self
                .legacy_copy_registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let now = Instant::now();
            let mut due: Vec<String> = registry
                .running
                .iter_mut()
                .filter_map(|(operation_id, running)| {
                    if now.duration_since(running.last_heartbeat) >= LEGACY_COPY_HEARTBEAT_INTERVAL
                    {
                        running.last_heartbeat = now;
                        Some(operation_id.clone())
                    } else {
                        None
                    }
                })
                .collect();
            for queued in &mut registry.queued {
                if now.duration_since(queued.last_heartbeat) >= LEGACY_COPY_HEARTBEAT_INTERVAL {
                    queued.last_heartbeat = now;
                    due.push(queued.row.operation_id.clone());
                }
            }
            due
        };
        for operation_id in due {
            if let Err(error) = sqlx::query(
                "UPDATE operations SET updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') \
                 WHERE operation_id = ? AND status = 'Running'",
            )
            .bind(&operation_id)
            .execute(&self.pool)
            .await
            {
                warn!(
                    operation_id = %operation_id,
                    error = %error,
                    "failed to heartbeat a live legacy copy"
                );
            }
        }
    }

    /// #959 PR 3 shutdown: stop admitting, drop queued rows without sending,
    /// and abort running tasks. No lifecycle state is written; the claimed
    /// rows stay `Running` and recover through the reaper's orphan path.
    fn shutdown_legacy_copy_lane(&self) {
        let (queued, running) = {
            let mut registry = self
                .legacy_copy_registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            registry.shutting_down = true;
            let queued = registry.queued.len();
            registry.queued.clear();
            let mut running = 0;
            for (_, copy) in registry.running.drain() {
                copy.join.abort();
                running += 1;
            }
            Self::set_legacy_copy_gauges(&registry);
            (queued, running)
        };
        if queued + running > 0 {
            warn!(
                queued,
                running,
                "cancelled supervised legacy copies without terminal writes; claimed rows recover through the orphan reaper path"
            );
        }
    }

    /// The generation a dispatch sends for a claimed row. Shared by the inline
    /// path and the supervised copy task so both resolve `NULL` the same way.
    async fn resolve_dispatch_generation(
        pool: &StorePool,
        row: &AcceptedOperationRow,
    ) -> Result<String, ChvError> {
        match row.desired_generation {
            Some(generation) => Ok(generation.to_string()),
            None => {
                // Fetch the node's current observed_generation from the DB
                // rather than defaulting to "1" which could cause stale
                // operations.
                let observed: Option<i64> = sqlx::query_scalar(
                    "SELECT observed_generation FROM vm_observed_state WHERE vm_id = ?",
                )
                .bind(&row.resource_id)
                .fetch_optional(pool)
                .await
                .map_err(|e| ChvError::Internal {
                    reason: format!(
                        "failed to fetch observed_generation for {}: {e}",
                        row.resource_id
                    ),
                })?
                .flatten();
                Ok(observed.unwrap_or(1).to_string())
            }
        }
    }

    /// #798: drop — and terminalise as `Stale` — every claimed lifecycle
    /// row that a newer accepted mutation for the same VM has overtaken.
    ///
    /// The retry path is where this is load-bearing: the first dispatch of
    /// a stop can lose the agent's resource-version race to a start accepted
    /// ~30 ms later, and the 10 s retry then re-applies the *stale* stop
    /// after the newer start already won — leaving desired `Running` with
    /// the guest stopped and both operations recorded `Succeeded`. Marking
    /// the overtaken row `Stale` (not `Failed`: its intent was valid when
    /// accepted) leaves the newer intent to stand on its own.
    ///
    /// Fails closed: a row whose ordering cannot be resolved, or that
    /// cannot be marked `Stale`, is not dispatched. It stays claimed
    /// (`Running`) and the stuck-operation reaper returns it to `Accepted`,
    /// where the next tick re-evaluates it.
    async fn discard_superseded_lifecycle_ops(
        &self,
        claimed: Vec<AcceptedOperationRow>,
    ) -> Vec<AcceptedOperationRow> {
        let mut rows = Vec::with_capacity(claimed.len());
        for row in claimed {
            match superseded_by(&self.pool, &row).await {
                Ok(Some(newer_operation_id)) => {
                    info!(
                        operation_id = %row.operation_id,
                        operation_type = %row.operation_type,
                        resource_id = %row.resource_id,
                        newer_operation_id = %newer_operation_id,
                        "lifecycle operation superseded by a newer accepted mutation; not dispatching"
                    );
                    if let Err(e) = mark_superseded(
                        &self.operation_repo,
                        &row,
                        &newer_operation_id,
                        now_unix_ms(),
                    )
                    .await
                    {
                        error!(
                            operation_id = %row.operation_id,
                            error = %e,
                            "failed to mark superseded lifecycle operation Stale"
                        );
                    }
                }
                Ok(None) => rows.push(row),
                Err(e) => {
                    error!(
                        operation_id = %row.operation_id,
                        error = %e,
                        "failed to resolve lifecycle supersession; not dispatching"
                    );
                }
            }
        }
        rows
    }

    /// #801: terminalise a row whose dispatch failed *after* a newer
    /// lifecycle intent for the same VM was accepted or already applied.
    ///
    /// The ordering predicate is authoritative here: a row that
    /// [`superseded_by`] already considers overtaken can never succeed on a
    /// verbatim retry, so it is written terminal `Stale` (not `Failed` —
    /// its intent was valid when accepted) with no retry re-armed. This
    /// runs for every dispatch failure, so it also covers refusals from
    /// peers that predate the machine-readable marker. The fence refusal
    /// itself is additionally typed (`StaleGenerationRefused`) and handled
    /// by the caller when no newer intent is on record.
    ///
    /// Returns `true` when the row was handled and must skip the retry arm.
    /// A row that is still the newest intent (a transient transport error,
    /// say) returns `false`. An unresolvable ordering also returns `false`:
    /// falling back to the normal retry policy is safer than dropping a
    /// possibly-current intent.
    async fn terminalise_if_superseded(&self, row: &AcceptedOperationRow) -> bool {
        match superseded_by(&self.pool, row).await {
            Ok(Some(newer_operation_id)) => {
                info!(
                    operation_id = %row.operation_id,
                    operation_type = %row.operation_type,
                    resource_id = %row.resource_id,
                    newer_operation_id = %newer_operation_id,
                    "dispatch failed after a newer lifecycle intent was accepted; marking Stale without retry"
                );
                if let Err(e) = mark_superseded(
                    &self.operation_repo,
                    row,
                    &newer_operation_id,
                    now_unix_ms(),
                )
                .await
                {
                    error!(
                        operation_id = %row.operation_id,
                        error = %e,
                        "failed to mark superseded operation Stale after a dispatch failure"
                    );
                }
                true
            }
            Ok(None) => false,
            Err(e) => {
                error!(
                    operation_id = %row.operation_id,
                    error = %e,
                    "failed to resolve supersession after a dispatch failure"
                );
                false
            }
        }
    }

    async fn reap_stuck_operations(&self) -> Result<u64, ChvError> {
        // #959 PR 3: the registry owns the queue/running rows in this
        // process. A queued copy may legitimately wait longer than the 600 s
        // copy grace, and a running copy refreshes `updated_at` every 60 s.
        // Exclude owned rows so a healthy long copy is never reset to
        // `Accepted` under the task's feet; a row orphaned by a crash is no
        // longer in the (in-memory) registry and falls back to the normal
        // 600 s grace.
        let protected: Vec<String> = {
            let registry = self
                .legacy_copy_registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            registry
                .running
                .keys()
                .cloned()
                .chain(
                    registry
                        .queued
                        .iter()
                        .map(|queued| queued.row.operation_id.clone()),
                )
                .collect()
        };
        let mut sql = String::from(
            r#"
            UPDATE operations SET status = 'Accepted', updated_by = 'reaper'
            WHERE status = 'Running'
              AND (
                (operation_type = 'MigrateVm' AND updated_at < strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-7200 seconds'))
                OR
                (operation_type IN ('SnapshotVm', 'RestoreSnapshot', 'SnapshotVolume', 'RestoreVolume', 'CloneVolume') AND updated_at < strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-600 seconds'))
                OR
                (operation_type = 'StartVm' AND updated_at < strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-300 seconds'))
                OR
                (operation_type NOT IN ('MigrateVm', 'SnapshotVm', 'RestoreSnapshot', 'SnapshotVolume', 'RestoreVolume', 'CloneVolume', 'StartVm') AND updated_at < strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-120 seconds'))
              )
            "#,
        );
        if !protected.is_empty() {
            let placeholders = std::iter::repeat_n("?", protected.len())
                .collect::<Vec<_>>()
                .join(",");
            sql.push_str(&format!(" AND operation_id NOT IN ({placeholders})"));
        }
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
        for operation_id in &protected {
            query = query.bind(operation_id);
        }
        let result = query
            .execute(&self.pool)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to reap stuck operations: {e}"),
            })?;

        let reaped = result.rows_affected();
        if reaped > 0 {
            warn!(
                count = reaped,
                "reaped stuck Running operations back to Accepted"
            );
        }
        Ok(reaped)
    }

    /// Detect nodes that have not reported observed state within 60 seconds and mark
    /// them as Unreachable so the scheduler will not place new VMs there.
    async fn check_node_liveness(&self) -> Result<(), ChvError> {
        let stale_nodes: Vec<(String,)> = sqlx::query_as(
            r#"
            SELECT node_id FROM node_observed_state
            WHERE observed_state NOT IN ('Unreachable', 'Failed')
              AND last_seen_at < strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-60 seconds')
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to query stale nodes: {e}"),
        })?;

        for (node_id,) in &stale_nodes {
            warn!(node_id = %node_id, "node has not reported in 60s, marking Unreachable");
            sqlx::query(
                r#"UPDATE node_observed_state
                   SET observed_state = 'Unreachable',
                       updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                   WHERE node_id = ?"#,
            )
            .bind(node_id)
            .execute(&self.pool)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to mark node {node_id} as Unreachable: {e}"),
            })?;

            // Evict from connection pool since the agent is likely dead
            self.node_client_pool.evict(node_id);
        }

        Ok(())
    }

    /// #368 P2: bounded re-drive of terminally-failed VM creates.
    ///
    /// A create whose Core effect terminally failed on the agent (the
    /// #368 class: a transient backend failure) leaves the VM
    /// desired-but-never-created — the dispatch already acked ok, so the
    /// dispatch loop never converges it. The agent's #368 P1 telemetry
    /// reports that shape as `runtime_status = 'Failed'` with the Core
    /// failure code; this pass keys on exactly that signal and re-issues
    /// the create as a NEW `RecreateVm` operation at the original
    /// create's generation. The agent's dispatch shim routes it through
    /// the Core requeue primitive (C1): a new journaled CreateVm whose
    /// effector re-executes residue-idempotently. On success the agent's
    /// projection reports the VM again and this pass stops selecting it.
    ///
    /// Gates — every refusal arm just stops the loop for that VM
    /// (nothing is guessed; the agent-side requeue refuses independently):
    /// - the reported failure code is in the #368 transient class
    ///   (`RETRYABLE_CREATE_FAILURE_CODES`); a deterministic refusal
    ///   (`INVALID_REQUEST`, `UNSUPPORTED`, ...) or an unknown/missing code
    ///   is terminal and never consumes the re-drive budget (#969);
    /// - the desired state still demands the VM (a `vm_desired_state`
    ///   row that is not deleted — an operator delete stops the loop);
    /// - no incomplete create-family operation is in flight (this is
    ///   also the concurrent-delete and crash-during-re-drive safety: an
    ///   in-flight delete dispatch or an inspect-required re-drive holds
    ///   the gate closed);
    /// - the bound is not exhausted: at most `MAX_DISPATCH_RETRIES`
    ///   re-drive operations per VM, spaced by the dispatch-retry backoff
    ///   curve (10s, 20s, 40s). No new config knobs.
    ///
    /// On exhaustion the pass marks a terminal Failed `RecreateVm`
    /// operation carrying the reported failure code — the VM is visibly
    /// Failed-with-reason, never a silent zombie.
    ///
    /// `pub(crate)` so the crate's integration tests can drive the pass
    /// (and `tick`) without a wall-clock interval, the same seam
    /// `dispatch_update_overlay` already provides.
    pub(crate) async fn redrive_failed_creates(&self) -> Result<(), ChvError> {
        let rows = sqlx::query_as::<_, FailedCreateRedriveRow>(
            r#"
            SELECT
                vds.vm_id,
                vds.target_node_id,
                (SELECT o.desired_generation FROM operations o
                 WHERE o.resource_kind = 'vm' AND o.resource_id = vds.vm_id
                   AND o.operation_type IN ('create', 'CreateVm')
                 ORDER BY o.requested_at ASC, o.operation_id ASC LIMIT 1) AS create_generation,
                (SELECT o.operation_id FROM operations o
                 WHERE o.resource_kind = 'vm' AND o.resource_id = vds.vm_id
                   AND o.operation_type IN ('create', 'CreateVm')
                 ORDER BY o.requested_at ASC, o.operation_id ASC LIMIT 1) AS create_operation_id,
                (SELECT COUNT(*) FROM operations rd
                 WHERE rd.resource_kind = 'vm' AND rd.resource_id = vds.vm_id
                   AND rd.operation_type = 'RecreateVm') AS redrive_count,
                (SELECT rd.updated_at FROM operations rd
                 WHERE rd.resource_kind = 'vm' AND rd.resource_id = vds.vm_id
                   AND rd.operation_type = 'RecreateVm'
                 ORDER BY rd.updated_at DESC LIMIT 1) AS last_redrive_at,
                vos.last_error AS reported_error
            FROM vm_desired_state vds
            JOIN vm_observed_state vos ON vds.vm_id = vos.vm_id
            WHERE vos.runtime_status = 'Failed'
              AND COALESCE(vds.desired_power_state, '') != 'Deleted'
              AND vds.target_node_id IS NOT NULL
              AND NOT EXISTS (
                  SELECT 1 FROM operations o
                  WHERE o.resource_kind = 'vm' AND o.resource_id = vds.vm_id
                    AND o.operation_type IN ('create', 'CreateVm', 'RecreateVm')
                    AND o.status IN ('Accepted', 'RetryPending', 'Running')
              )
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to select failed creates for re-drive: {e}"),
        })?;

        for row in rows {
            let Some(create_generation) = row.create_generation.filter(|gen| *gen > 0) else {
                warn!(
                    vm_id = %row.vm_id,
                    "failed create has no journaled create operation to derive a generation from; not re-driving"
                );
                continue;
            };

            // #969: re-drive only the #368 transient class. A deterministic
            // agent refusal cannot succeed on another attempt; consuming the
            // bounded budget and replacing the reason with
            // `CREATE_REDRIVE_EXHAUSTED` hid the real failure. The reported
            // code stays visible on `vm_observed_state.last_error`, and no
            // synthetic exhausted marker is written for a class that was
            // never retried.
            if !create_failure_is_retryable(row.reported_error.as_deref()) {
                let code = row
                    .reported_error
                    .as_deref()
                    .map(str::trim)
                    .filter(|code| !code.is_empty())
                    .unwrap_or("CREATE_FAILED");
                // Surface the real code on the create task before skipping:
                // the submit-level ack was `Succeeded`, so without this the
                // operator's `task get/watch` would keep reporting success.
                if let Err(e) = self
                    .mark_create_effect_failed(
                        &row.vm_id,
                        row.create_operation_id.as_deref(),
                        code,
                        &format!(
                            "create effect terminally failed: {code}; deterministic failures are \
                             not re-driven"
                        ),
                    )
                    .await
                {
                    warn!(
                        vm_id = %row.vm_id,
                        error = %e,
                        "failed to record the terminal create failure on the create task"
                    );
                }
                debug!(
                    vm_id = %row.vm_id,
                    failure_code = ?row.reported_error,
                    "failed create is not in the retryable class; not re-driving"
                );
                continue;
            }

            if row.redrive_count >= i64::from(MAX_DISPATCH_RETRIES) {
                // Exhausted: mark a terminal Failed re-drive operation
                // carrying the reported failure code, once (the fixed
                // idempotency key converges repeat ticks on the one row).
                let marker_key = format!("recreate:{}:{}:exhausted", row.vm_id, create_generation);
                let reported = row
                    .reported_error
                    .clone()
                    .unwrap_or_else(|| "CREATE_FAILED".to_owned());
                let exhaustion_message = format!(
                    "create re-drives exhausted after {} attempts; last reported failure: {}",
                    MAX_DISPATCH_RETRIES, reported
                );
                match self
                    .mark_redrive_exhausted(&row.vm_id, &marker_key, &reported)
                    .await
                {
                    Ok(created) => {
                        if created {
                            warn!(
                                vm_id = %row.vm_id,
                                attempts = MAX_DISPATCH_RETRIES,
                                failure_code = %reported,
                                "create re-drives exhausted; VM marked Failed"
                            );
                            metrics::counter!("orchestrator_create_redrive_exhausted_total")
                                .increment(1);
                        }
                        // The create task is corrected on EVERY exhausted pass,
                        // including `Ok(false)`: the marker is fixed-key and may
                        // already be terminal from a previous tick, a crash
                        // between the two writes, or a failed correction. The
                        // store correction only rewrites a still-`Succeeded`
                        // create row (and releases its never-materialised boot
                        // volumes in that same transaction), so replays are
                        // harmless — and without this a crash window would
                        // leave the advertised task `Succeeded` forever.
                        if let Err(e) = self
                            .mark_create_effect_failed(
                                &row.vm_id,
                                row.create_operation_id.as_deref(),
                                "CREATE_REDRIVE_EXHAUSTED",
                                &exhaustion_message,
                            )
                            .await
                        {
                            warn!(
                                vm_id = %row.vm_id,
                                error = %e,
                                "failed to record the exhausted create failure on the create task"
                            );
                        }
                    }
                    Err(e) => {
                        warn!(
                            vm_id = %row.vm_id,
                            error = %e,
                            "failed to mark create re-drive exhaustion"
                        );
                    }
                }
                continue;
            }

            // Re-drive spacing: the dispatch-retry backoff curve
            // (10s * 2^(attempt-1)) measured from the previous re-drive's
            // last update.
            if let Some(last_redrive_at) = row.last_redrive_at.as_deref() {
                let attempt = row.redrive_count.max(1) as u32;
                let backoff_secs = 10i64 * (1 << (attempt - 1));
                match chv_common::datetime::parse_rfc3339(last_redrive_at) {
                    Ok(last)
                        if time::OffsetDateTime::now_utc()
                            < last + time::Duration::seconds(backoff_secs) =>
                    {
                        continue;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        warn!(
                            vm_id = %row.vm_id,
                            last_redrive_at,
                            error = %e,
                            "failed to parse last re-drive timestamp; not re-driving"
                        );
                        continue;
                    }
                }
            }

            let attempt = row.redrive_count + 1;
            let operation_id =
                OperationId::new(format!("RecreateVm-{}", chv_common::gen_resource_id())).map_err(
                    |e| ChvError::Internal {
                        reason: format!("invalid operation_id: {e}"),
                    },
                )?;
            let vm_id = ResourceId::new(row.vm_id.clone()).map_err(|e| ChvError::Internal {
                reason: format!("invalid resource_id: {e}"),
            })?;
            // Deterministic per (vm, generation, attempt): a racing tick
            // converges on the one operation row instead of double-issuing.
            let idempotency_key =
                format!("recreate:{}:{}:{}", row.vm_id, create_generation, attempt);
            self.operation_repo
                .create_or_get(&OperationCreateInput {
                    operation_id,
                    idempotency_key,
                    resource_kind: ResourceKind::Vm,
                    resource_id: Some(vm_id),
                    operation_type: "RecreateVm".into(),
                    status: OperationStatus::Accepted,
                    requested_by: Some("orchestrator".into()),
                    updated_by: Some("orchestrator".into()),
                    desired_generation: Some(Generation::new(create_generation as u64)),
                    observed_generation: None,
                    correlation_id: Some(format!("redrive-attempt={}", attempt)),
                    requested_unix_ms: now_unix_ms(),
                })
                .await
                .map_err(|e| ChvError::Internal {
                    reason: format!("failed to create re-drive operation: {e}"),
                })?;
            info!(
                vm_id = %row.vm_id,
                node_id = %row.target_node_id,
                attempt = attempt,
                generation = create_generation,
                "issuing create re-drive"
            );
            metrics::counter!("orchestrator_create_redrives_total").increment(1);
        }
        Ok(())
    }

    /// Marks the re-drive exhaustion for one VM: a terminal Failed
    /// `RecreateVm` operation with the reported failure code. Returns
    /// `true` when this call created the marker (the fixed idempotency
    /// key converges repeat invocations on the existing row).
    async fn mark_redrive_exhausted(
        &self,
        vm_id: &str,
        idempotency_key: &str,
        reported_failure: &str,
    ) -> Result<bool, ChvError> {
        let resource_id = ResourceId::new(vm_id.to_owned()).map_err(|e| ChvError::Internal {
            reason: format!("invalid resource_id: {e}"),
        })?;
        let operation_id =
            OperationId::new(format!("RecreateVm-{}", chv_common::gen_resource_id())).map_err(
                |e| ChvError::Internal {
                    reason: format!("invalid operation_id: {e}"),
                },
            )?;
        let receipt = self
            .operation_repo
            .create_or_get(&OperationCreateInput {
                operation_id,
                idempotency_key: idempotency_key.to_owned(),
                resource_kind: ResourceKind::Vm,
                resource_id: Some(resource_id),
                operation_type: "RecreateVm".into(),
                status: OperationStatus::Pending,
                requested_by: Some("orchestrator".into()),
                updated_by: Some("orchestrator".into()),
                desired_generation: None,
                observed_generation: None,
                correlation_id: Some("redrive-exhausted".into()),
                requested_unix_ms: now_unix_ms(),
            })
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to create re-drive exhaustion marker: {e}"),
            })?;
        if receipt.status.is_terminal() {
            // Already marked by a previous tick.
            return Ok(false);
        }
        self.operation_repo
            .update_status(&OperationStatusUpdateInput {
                operation_id: receipt.operation_id,
                status: OperationStatus::Failed,
                error_code: Some("CREATE_REDRIVE_EXHAUSTED".into()),
                error_message: Some(format!(
                    "create re-drives exhausted after {} attempts; last reported failure: {}",
                    MAX_DISPATCH_RETRIES, reported_failure
                )),
                observed_generation: None,
                updated_by: Some("orchestrator".into()),
                updated_unix_ms: now_unix_ms(),
            })
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to mark re-drive exhaustion terminal: {e}"),
            })?;
        Ok(true)
    }

    /// #969/#1015: make an asynchronous deterministic create failure visible
    /// on the operation the operator was told to watch, and release the boot
    /// volume that provably never materialised.
    ///
    /// `CreateVm` is marked `Succeeded` at submit-level ack, before the Core
    /// effect runs (the #368 M4.7 lie). A deterministic effect failure used to
    /// be hidden behind a synthetic `CREATE_REDRIVE_EXHAUSTED` operation that
    /// no `task get/watch` on the create id ever reads. Correct the original
    /// create row once, with the real code, so the task surface stops
    /// reporting success for a VM that never materialized.
    ///
    /// #1015: the correction goes through
    /// [`OperationRepository::complete_create_effect_failed`], which applies
    /// the same never-materialised release (#1005) as an accept-time failure
    /// in the SAME transaction as the status write. The exact row selected by
    /// this pass is corrected by id, so a replay (already `Failed`) and an
    /// in-flight row (the dispatcher's to settle) are untouched no-ops.
    async fn mark_create_effect_failed(
        &self,
        vm_id: &str,
        create_operation_id: Option<&str>,
        error_code: &str,
        error_message: &str,
    ) -> Result<(), ChvError> {
        let Some(create_operation_id) = create_operation_id else {
            warn!(
                vm_id,
                "failed create has no create operation to correct; nothing to record"
            );
            return Ok(());
        };
        let operation_id =
            OperationId::new(create_operation_id.to_owned()).map_err(|e| ChvError::Internal {
                reason: format!(
                    "failed create correction has an invalid operation id {create_operation_id}: {e}"
                ),
            })?;
        let completion = self
            .operation_repo
            .complete_create_effect_failed(
                &OperationStatusUpdateInput {
                    operation_id,
                    status: OperationStatus::Failed,
                    error_code: Some(error_code.to_owned()),
                    error_message: Some(error_message.to_owned()),
                    observed_generation: None,
                    updated_by: Some("orchestrator".to_owned()),
                    updated_unix_ms: now_unix_ms(),
                },
                vm_id,
            )
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to record terminal create failure for {vm_id}: {e}"),
            })?;
        if completion.status_applied {
            if completion.detached_volumes > 0 {
                info!(
                    vm_id,
                    operation_id = create_operation_id,
                    detached_volumes = completion.detached_volumes,
                    error_code,
                    "failed create corrected; never-materialised boot volumes released"
                );
            } else if error_code == BOOT_DID_NOT_EXECUTE_ERROR_CODE {
                info!(
                    vm_id,
                    operation_id = create_operation_id,
                    detached_volumes = 0,
                    error_code,
                    "failed create corrected; boot did not execute after materialisation, \
                     retaining the VMM and attached boot volume for delete"
                );
            } else {
                info!(
                    vm_id,
                    operation_id = create_operation_id,
                    error_code,
                    "failed create corrected; no never-materialised volumes to release"
                );
            }
        } else {
            debug!(
                vm_id,
                operation_id = create_operation_id,
                detached_volumes = completion.detached_volumes,
                "failed create correction applied no change"
            );
        }
        Ok(())
    }

    /// Resolve the `nfs` dispatch spec for a node from fresh inventory
    /// facts + the volume row, or refuse with the gate's reason. One
    /// producer for both the `CreateVolume` (E07.2b) and `DeleteVolume`
    /// (E07.2c) arms: the same block, the same freshness/eligibility
    /// judgement, so a class can never be shaped differently by the two
    /// carriers.
    ///
    /// `refuse` chooses the caller's error class: create keeps its
    /// `InvalidArgument`, delete uses `BackendUnavailable` so a transient
    /// mount problem stays on the retry curve instead of terminalising
    /// (ADR-031 §8 maps `NFS_FACTS_STALE` to Unavailable). Store failures
    /// remain `Internal` in both arms.
    ///
    /// `requested_capacity_bytes` is set only by the create arm (E07.5): after
    /// the freshness/eligibility gate passes, the same facts record answers the
    /// binding capacity check, so create never re-reads the row. Delete passes
    /// `None` — a reclaim must not be refused because the export is full.
    async fn nfs_dispatch_spec(
        &self,
        node_id: &str,
        row: &AcceptedOperationRow,
        surface: &str,
        requested_capacity_bytes: Option<i64>,
        refuse: impl Fn(String) -> ChvError,
    ) -> Result<Option<AgentNfsSpec>, ChvError> {
        if row.volume_storage_class.as_deref() != Some("nfs") {
            return Ok(None);
        }
        let record = resolve_nfs_mount_record(&self.pool, node_id, surface)
            .await
            .map_err(|error| match error {
                ChvError::InvalidArgument { reason, .. } => refuse(reason),
                other => other,
            })?;
        if let Some(requested_bytes) = requested_capacity_bytes {
            if let Some(refusal) =
                nfs_capacity_refusal(&row.resource_id, requested_bytes, record.available_bytes)
            {
                return Err(refusal);
            }
        }
        Ok(Some(AgentNfsSpec {
            mount_path: record.mount_path,
            fsid: record.fsid,
            image_type: row
                .volume_image_type
                .clone()
                .unwrap_or_else(|| "raw".to_string()),
            migratable: row.volume_migratable.unwrap_or(false),
        }))
    }

    /// #935: terminalise a pre-fix operation whose dispatch payload cannot be
    /// reconstructed (NULL `correlation_id` and no payload discriminator in
    /// the idempotency key). Dispatching the historical default would apply a
    /// different request, so it is never attempted.
    async fn fail_missing_dispatch_payload(
        &self,
        row: &AcceptedOperationRow,
        expected_discriminator: &str,
    ) -> Result<(), ChvError> {
        let status_update = OperationStatusUpdateInput {
            operation_id: OperationId::new(row.operation_id.clone()).map_err(|e| {
                ChvError::Internal {
                    reason: format!("invalid operation_id: {e}"),
                }
            })?,
            status: OperationStatus::Failed,
            error_code: Some(DISPATCH_PAYLOAD_MISSING_ERROR_CODE.into()),
            error_message: Some(format!(
                "{} operation {} has no valid dispatch payload: correlation_id is NULL or not a \
                 valid '{}' value, and idempotency_key '{}' has no usable discriminator",
                row.operation_type, row.operation_id, expected_discriminator, row.idempotency_key
            )),
            observed_generation: None,
            updated_by: Some("orchestrator".into()),
            updated_unix_ms: now_unix_ms(),
        };
        // The row left `Accepted`/`Running` while it was being dispatched if a
        // concurrent tombstone (or reaper) already terminalised it. Never
        // rewrite a terminal row, especially a `Failed/NODE_REMOVED`: the
        // removal cause is authoritative and this dispatch never ran. The
        // guarded status write and the snapshot-marker clear commit together
        // (#988 round 2), so this terminal arm cannot strand the marker.
        let applied = self
            .complete_terminal_and_clear_snapshot_intent(
                row,
                &status_update,
                TerminalStatusGuard::ActiveOnly,
            )
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!(
                    "failed to terminalise operation {} with a missing dispatch payload: {e}",
                    row.operation_id
                ),
            })?;
        if !applied {
            info!(
                operation_id = %row.operation_id,
                operation_type = %row.operation_type,
                idempotency_key = %row.idempotency_key,
                "operation is no longer active; leaving its terminal state untouched after a missing dispatch payload"
            );
            return Ok(());
        }
        warn!(
            operation_id = %row.operation_id,
            operation_type = %row.operation_type,
            idempotency_key = %row.idempotency_key,
            "operation has no dispatch payload; failing closed without retry"
        );
        Ok(())
    }

    async fn dispatch_operation(&self, row: &AcceptedOperationRow) -> Result<(), ChvError> {
        // UpdateOverlay fans out to EVERY participating node of the network
        // (ADR-021 bounded flood list), not just the claim-resolved anchor
        // node, so it bypasses the single-node resolution below entirely.
        if row.operation_type == "UpdateOverlay" {
            return self
                .dispatch_update_overlay(&row.operation_id, &row.resource_id)
                .await;
        }

        // #355 (PR 1 of the decomposition): the network firewall-policy
        // dispatch fans out to every node with an attached VM on the
        // network (DP2 — `networks.node_id` is NULL for the
        // operator-created networks that carry rules, and materialization
        // is per-node and lazy), so it bypasses the single-node resolution
        // below exactly like UpdateOverlay. Dead-but-live with this PR:
        // no producer journals an `UpdateNetworkPolicy` operation until
        // the BFF route lands (PR 2).
        if row.operation_type == "UpdateNetworkPolicy" {
            return self
                .dispatch_update_network_policy(&row.operation_id, &row.resource_id)
                .await;
        }

        let node_id = row
            .node_id
            .as_deref()
            .ok_or_else(|| ChvError::InvalidArgument {
                field: "node_id".to_string(),
                reason: format!("operation {} has no target node", row.operation_id),
            })?;

        // cluster-1.0 E02 defense in depth: a node may be tombstoned between
        // the claim and this dispatch. Never send a lifecycle verb to a
        // removed host; terminalize the operation the same way the removal
        // transaction would have.
        if self.node_is_removed(node_id).await? {
            let status_update = OperationStatusUpdateInput {
                operation_id: OperationId::new(row.operation_id.clone()).map_err(|e| {
                    ChvError::Internal {
                        reason: format!("invalid operation_id: {e}"),
                    }
                })?,
                status: OperationStatus::Failed,
                error_code: Some("NODE_REMOVED".into()),
                error_message: Some(format!("node {node_id} was removed")),
                observed_generation: None,
                updated_by: Some("orchestrator".into()),
                updated_unix_ms: now_unix_ms(),
            };
            // Node removal is a terminal outcome for a snapshot-family
            // operation too: the guarded status write and its own in-flight
            // marker clear commit together (#988 round 2), and an
            // Attach/Detach topology revert is part of the same transaction.
            self.complete_terminal_and_clear_snapshot_intent(
                row,
                &status_update,
                TerminalStatusGuard::ActiveOnly,
            )
            .await?;
            warn!(
                operation_id = %row.operation_id,
                operation_type = %row.operation_type,
                node_id = %node_id,
                "refusing dispatch to a removed node"
            );
            return Ok(());
        }

        // Schedulability check: operations that place new workloads require TenantReady
        if Self::requires_schedulable_node(&row.operation_type) {
            self.require_node_schedulable(node_id).await?;
        }

        let node_repo = NodeRepository::new(self.pool.clone());
        let resolved = resolve_node_endpoint(&node_repo, &self.agent_transport, node_id).await?;
        let mut client = self
            .node_client_pool
            .get_or_connect(node_id, &resolved)
            .await?;

        let generation = match row.desired_generation {
            Some(g) => g.to_string(),
            None => {
                // Fetch the node's current observed_generation from the DB
                // rather than defaulting to "1" which could cause stale operations.
                let observed: Option<i64> = sqlx::query_scalar(
                    "SELECT observed_generation FROM vm_observed_state WHERE vm_id = ?",
                )
                .bind(&row.resource_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| ChvError::Internal {
                    reason: format!(
                        "failed to fetch observed_generation for {}: {e}",
                        row.resource_id
                    ),
                })?
                .flatten();
                observed.unwrap_or(1).to_string()
            }
        };

        // Status already set to Running by the atomic claim in tick()

        // #979 round 2: durably record this agent dispatch before the RPC.
        // A refusal from the operation's only dispatch is provably
        // pre-publish; a re-dispatch may follow an earlier attempt that
        // already published `{target}.img` (#959). Counted for every
        // operation type (the column is inert outside clone discard) and
        // never reset by retry scheduling.
        self.operation_repo
            .record_dispatch_attempt(&OperationId::new(row.operation_id.clone()).map_err(|e| {
                ChvError::Internal {
                    reason: format!("invalid operation_id: {e}"),
                }
            })?)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!(
                    "failed to record the dispatch attempt for {}: {e}",
                    row.operation_id
                ),
            })?;

        let ack = match row.operation_type.as_str() {
            // "RecreateVm" is the #368 P2 re-drive: dispatched exactly like
            // a create (same desired-state path, the original create's
            // generation) — the agent's shim routes it through the Core
            // requeue primitive when the journal holds a terminally failed
            // create, and acks idempotently when it has converged.
            "create" | "CreateVm" | "ResizeVm" | "RecreateVm" => {
                // Desired-state path: build full agent spec and dispatch ApplyVmDesiredState
                let vm_spec_json = self.build_agent_vm_spec(&row.resource_id).await?;
                client
                    .apply_vm_desired_state(
                        node_id,
                        &row.resource_id,
                        &generation,
                        vm_spec_json.into_bytes(),
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            "StartVm" => {
                client
                    .start_vm(
                        node_id,
                        &row.resource_id,
                        &generation,
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            "StopVm" => {
                client
                    .stop_vm(
                        node_id,
                        &row.resource_id,
                        &generation,
                        false,
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            "ForceStopVm" => {
                client
                    .stop_vm(
                        node_id,
                        &row.resource_id,
                        &generation,
                        true,
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            "RebootVm" => {
                let Some(force_reboot) =
                    reboot_payload_force(row.correlation_id.as_deref(), &row.idempotency_key)
                else {
                    return self
                        .fail_missing_dispatch_payload(
                            row,
                            crate::dispatch_payload::REBOOT_FORCE_PREFIX,
                        )
                        .await;
                };
                client
                    .reboot_vm(
                        node_id,
                        &row.resource_id,
                        &generation,
                        force_reboot,
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            "DeleteVm" => {
                client
                    .delete_vm(
                        node_id,
                        &row.resource_id,
                        &generation,
                        false,
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            "SnapshotVm" => {
                let destination = row.correlation_id.as_deref().unwrap_or("");
                client
                    .snapshot_vm(
                        node_id,
                        &row.resource_id,
                        &generation,
                        destination,
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            "RestoreSnapshot" => {
                let source = row.correlation_id.as_deref().unwrap_or("");
                client
                    .restore_snapshot(
                        node_id,
                        &row.resource_id,
                        &generation,
                        source,
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            "AttachVolume" => {
                let corr = row.correlation_id.as_deref().unwrap_or("");
                let vm_id = corr
                    .strip_prefix("vm=")
                    .and_then(|s| s.split(':').next())
                    .unwrap_or(corr);
                // E07/E09: an `nfs` attach carries the same fresh export
                // identity the create carrier does, so the agent's open and
                // lease hint cannot disagree with the dispatch that minted
                // (or will later share) the volume.
                let nfs_spec = if row.volume_storage_class.as_deref() == Some("nfs") {
                    let record =
                        resolve_nfs_mount_record(&self.pool, node_id, "volume attach dispatch")
                            .await?;
                    Some(AgentNfsSpec {
                        mount_path: record.mount_path,
                        fsid: record.fsid,
                        image_type: row
                            .volume_image_type
                            .clone()
                            .unwrap_or_else(|| "raw".to_string()),
                        migratable: row.volume_migratable.unwrap_or(false),
                    })
                } else {
                    None
                };
                client
                    .attach_volume(
                        node_id,
                        &row.resource_id,
                        vm_id,
                        &generation,
                        &row.operation_id,
                        None,
                        // #379 PR 2 (A8): the volume's class rides the
                        // attach dispatch (resolved in the claim query);
                        // NULL emits the key-free `{}` (PR 3 correction).
                        row.volume_storage_class.as_deref(),
                        // #533: the volume's KIND rides it too (resolved
                        // in the same claim query), so a standalone
                        // ('data') volume's attach opens at the #513
                        // create carrier's `{volume_id}.img` locator
                        // instead of the A4 bare-id default's second
                        // file — the #522 delete's DP4 destroy targets
                        // the carrier locator exactly.
                        row.volume_kind.as_deref(),
                        // #984: a non-nfs `volumes.image_type = 'qcow2'`
                        // row carries its declared format to the agent (the
                        // nfs block already carries its own). Raw rows omit
                        // the key, keeping the pre-#984 bytes.
                        row.volume_image_type.as_deref(),
                        nfs_spec.as_ref(),
                    )
                    .await
            }
            "DetachVolume" => {
                let corr = row.correlation_id.as_deref().unwrap_or("");
                let vm_id = corr
                    .strip_prefix("vm=")
                    .and_then(|s| s.split(':').next())
                    .unwrap_or(corr);
                let force = corr.contains("force=true");
                client
                    .detach_volume(
                        node_id,
                        &row.resource_id,
                        vm_id,
                        &generation,
                        force,
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            "ResizeVolume" => {
                let Some(new_size) =
                    resize_payload_bytes(row.correlation_id.as_deref(), &row.idempotency_key)
                else {
                    return self
                        .fail_missing_dispatch_payload(
                            row,
                            crate::dispatch_payload::RESIZE_SIZE_PREFIX,
                        )
                        .await;
                };
                client
                    .resize_volume(
                        node_id,
                        &row.resource_id,
                        &generation,
                        // `resize_payload_bytes` bounds this to `i64::MAX`, so
                        // the cast back to the wire `u64` is lossless.
                        new_size as u64,
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            // #959 PR 1: the legacy copy family's send phase is a single named
            // seam so the supervised copy lane (PR 3) can give these RPCs a
            // copy-scaled deadline. Payload preparation, dispatch-attempt
            // accounting and outcome application stay inline in
            // `dispatch_operation`; this call is the same three RPCs in the
            // same order with the same administrative 30 s bound as before.
            "SnapshotVolume" | "RestoreVolume" | "CloneVolume" => {
                Self::send_legacy_copy_rpc(&mut client, row, node_id, &generation).await
            }
            "DeleteVolumeSnapshot" => {
                let snapshot_name =
                    snapshot_name_from_correlation(row.correlation_id.as_deref()).unwrap_or("");
                client
                    .delete_volume_snapshot(
                        node_id,
                        &row.resource_id,
                        &generation,
                        snapshot_name,
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            // #513 PR 1 (DP2): the standalone volume-create dispatch
            // arm. MUST land before the BFF route (PR 2) — an unknown
            // operation_type is actively Failed below, so a journaled
            // CreateVolume with no arm would ship the
            // accepted-then-failed UX #378 was filed to kill. The
            // capacity and class resolve in the claim query (the
            // AttachVolume arm's single-round-trip discipline); the
            // agent's handler opens WITH the size (create-on-open), so
            // a missing/non-positive capacity is refused here rather
            // than dispatching an open that can never provision.
            "CreateVolume" => {
                let capacity = row.volume_capacity_bytes.unwrap_or(0);
                if capacity <= 0 {
                    return Err(ChvError::InvalidArgument {
                        field: "capacity_bytes".to_string(),
                        reason: format!(
                            "CreateVolume dispatch for {} requires a positive capacity_bytes \
                             on the volume row (resolved: {capacity})",
                            row.resource_id
                        ),
                    });
                }
                // E07.2b: re-check the node's `nfs` facts at dispatch and
                // carry the export identity + recorded format. Missing,
                // stale, or ineligible facts fail the operation; the
                // class is never lowered to local and the volume is never
                // created on an unmounted path.
                let nfs_spec = self
                    .nfs_dispatch_spec(
                        node_id,
                        row,
                        "volume create dispatch",
                        Some(capacity),
                        |reason| ChvError::InvalidArgument {
                            field: "nfs".to_string(),
                            reason,
                        },
                    )
                    .await?;
                client
                    .create_volume(
                        node_id,
                        &row.resource_id,
                        capacity as u64,
                        &generation,
                        &row.operation_id,
                        None,
                        // The volume's class rides the dispatch through
                        // the #511 wire-key seam; NULL emits a
                        // key-free size-only payload (local default at
                        // the agent).
                        row.volume_storage_class.as_deref(),
                        // #984: same non-nfs qcow2 carrier as the attach
                        // arm; raw/undeclared rows stay byte-identical.
                        row.volume_image_type.as_deref(),
                        nfs_spec.as_ref(),
                    )
                    .await
            }
            // #522 PR 1 (DP2): the volume-delete dispatch arm —
            // dead-but-live: no producer journals a `DeleteVolume`
            // operation until the BFF route lands (PR 2), and the arm
            // MUST precede it (an unknown operation_type is actively
            // Failed below — the accepted-then-failed UX #378 was
            // filed to kill). Simpler than create's arm: no capacity
            // refusal, no placement check (a delete reclaims, it does
            // not place); the class resolves in the claim query (the
            // attach arm's discipline) so the agent can shape the DP4
            // carrier locator; NULL emits the empty string.
            //
            // E07.2c: an `nfs` destroy needs the same export identity the
            // create carries. Re-resolve the node's facts here (never
            // guess a path) and shape the same block through the shared
            // producer. Missing/stale/ineligible facts refuse the dispatch
            // with `BackendUnavailable` — ADR-031 §8's mapping for
            // `NFS_FACTS_STALE`/`NFS_EXPORT_UNMOUNTED` — so the operation
            // stays on the retry curve while an operator fixes a
            // transient mount problem instead of terminalising.
            "DeleteVolume" => {
                // Contract §4 rule 10: the caller-supplied expected
                // generation must reach the agent, which requires equality
                // with the generation it last observed. An operation without
                // it (a pre-0084 row or a producer bug) is refused rather
                // than dispatched with an invented value.
                let expected_generation = row
                    .expected_generation
                    .and_then(|generation| u64::try_from(generation).ok())
                    .filter(|generation| *generation > 0)
                    .ok_or_else(|| ChvError::InvalidArgument {
                        field: "expected_generation".to_string(),
                        reason: format!(
                            "DeleteVolume operation {} has no expected_generation; refusing the destroy",
                            row.operation_id
                        ),
                    })?;
                // D-CL1 / contract §4 rule 10 defense in depth: the BFF
                // accept gate reads `volume_lease` and writes
                // `desired_status = 'Deleting'` in the same `BEGIN IMMEDIATE`
                // transaction as the operation insert, and `acquire`
                // re-checks that tombstone inside its own `BEGIN IMMEDIATE`
                // (refusing a later grant as `VolumeDeleting`). A lease
                // therefore cannot be re-acquired between accept and this
                // dispatch. This re-read is defense in depth against a policy
                // regression or a pre-tombstone row, not a reachable acquire
                // window. Re-read the live row immediately before the destroy
                // carrier and refuse a live, unexpired claim. Returning the
                // refusal here (before the agent RPC) keeps the existing retry
                // shape: `tick` treats it like any other pre-ack dispatch
                // failure, schedules `RetryPending` with backoff, and the
                // operation stays on the curve while the holder releases.
                // `fenced`/`suspect`/handoff rows refuse regardless of
                // expiry; only an expired `held` row clears, and the reliance
                // is logged. No other arm checks leases.
                let volume_id =
                    ResourceId::new(row.resource_id.clone()).map_err(|e| ChvError::Internal {
                        reason: format!("invalid volume id {}: {e}", row.resource_id),
                    })?;
                let live_lease = VolumeLeaseRepository::new(self.pool.clone())
                    .get(&volume_id)
                    .await
                    .map_err(|e| ChvError::BackendUnavailable {
                        backend: "controlplane-store".to_string(),
                        reason: format!(
                            "volume lease re-check for delete of {} failed: {e}",
                            row.resource_id
                        ),
                    })?;
                if let Some(lease) = live_lease {
                    match destroy_lease_gate(
                        &row.resource_id,
                        Some(DestroyLeaseRow::from(&lease)),
                        now_unix_ms(),
                    ) {
                        Ok(DestroyLeaseClearance::Expired) => {
                            warn!(
                                volume_id = %row.resource_id,
                                operation_id = %row.operation_id,
                                "live volume lease expired; dispatching the destroy per contract rule 10"
                            );
                        }
                        Ok(_) => {}
                        Err(refusal) => {
                            warn!(
                                volume_id = %row.resource_id,
                                operation_id = %row.operation_id,
                                code = refusal.code,
                                "refusing DeleteVolume dispatch under a live volume lease"
                            );
                            return Err(ChvError::LeaseRefused {
                                code: refusal.code.to_string(),
                                volume_id: row.resource_id.clone(),
                                message: refusal.message,
                            });
                        }
                    }
                }
                let nfs_spec = self
                    .nfs_dispatch_spec(node_id, row, "volume delete dispatch", None, |reason| {
                        ChvError::BackendUnavailable {
                            backend: "nfs".to_string(),
                            reason,
                        }
                    })
                    .await?;
                // R2-2 upgrade/backfill: a volume created or attached before
                // the agent started recording volume generations has no local
                // observation, so its destroy equality check would refuse
                // deterministically after the BFF already committed the
                // tombstone. Backfill the journaled caller generation through
                // the side-effect-free ObserveVolumeGeneration RPC before the
                // destroy. This is best-effort: an older agent without the RPC
                // has no equality check to satisfy, and a transient failure
                // means the agent's check fails closed and the operation
                // retries (re-running this seed). The CP's accept-time
                // comparison is the authoritative guard; this only makes the
                // agent-side defense in depth applicable to pre-upgrade
                // volumes.
                match client
                    .observe_volume_generation(
                        node_id,
                        &row.resource_id,
                        expected_generation,
                        &row.operation_id,
                        None,
                    )
                    .await
                {
                    Ok(_) => {}
                    Err(ChvError::Unimplemented { .. }) => {
                        debug!(
                            volume_id = %row.resource_id,
                            operation_id = %row.operation_id,
                            "agent does not implement ObserveVolumeGeneration; relying on its existing observation"
                        );
                    }
                    Err(error) => {
                        warn!(
                            volume_id = %row.resource_id,
                            operation_id = %row.operation_id,
                            error = %error,
                            "volume generation backfill failed; the agent destroy check will fail closed if it has no observation"
                        );
                    }
                }
                client
                    .delete_volume(
                        node_id,
                        &row.resource_id,
                        &generation,
                        &row.operation_id,
                        None,
                        row.volume_storage_class.as_deref(),
                        nfs_spec.as_ref(),
                        expected_generation,
                    )
                    .await
            }
            "StartNetwork" => {
                client
                    .start_network(
                        node_id,
                        &row.resource_id,
                        &generation,
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            "StopNetwork" => {
                client
                    .stop_network(
                        node_id,
                        &row.resource_id,
                        &generation,
                        false,
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            "ForceStopNetwork" => {
                client
                    .stop_network(
                        node_id,
                        &row.resource_id,
                        &generation,
                        true,
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            "RestartNetwork" => {
                client
                    .restart_network(
                        node_id,
                        &row.resource_id,
                        &generation,
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            "PauseVm" => {
                client
                    .pause_vm(
                        node_id,
                        &row.resource_id,
                        &generation,
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            "ResumeVm" => {
                client
                    .resume_vm(
                        node_id,
                        &row.resource_id,
                        &generation,
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            "PowerButtonVm" => {
                client
                    .power_button_vm(
                        node_id,
                        &row.resource_id,
                        &generation,
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            "CoredumpVm" => {
                let Some(destination) = coredump_payload_destination(row) else {
                    return self
                        .fail_missing_dispatch_payload(
                            row,
                            crate::dispatch_payload::COREDUMP_DESTINATION_PREFIX,
                        )
                        .await;
                };
                client
                    .coredump_vm(
                        node_id,
                        &row.resource_id,
                        &generation,
                        destination,
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            "MigrateVm" => {
                // MigrateVm is a long-running operation driven by the migration state machine.
                // Parse correlation_id to extract source, dest, and config.
                let corr = row.correlation_id.as_deref().unwrap_or("");
                let (source_node_id, dest_node_id, config) =
                    crate::migration::MigrationConfig::from_correlation_id(corr);

                if source_node_id.is_empty() || dest_node_id.is_empty() {
                    return Err(ChvError::InvalidArgument {
                        field: "correlation_id".to_string(),
                        reason: format!(
                            "MigrateVm requires source= and dest= in correlation_id, got: {}",
                            corr
                        ),
                    });
                }

                let migration_id = format!("mig-{}", row.operation_id);

                // MigrateVm is retried by the generic dispatch arm below, but
                // the migration state machine is not resumable. Classify the
                // row a previous attempt left behind before journaling a new
                // one:
                //   * pre-send failure  -> discard it and retry the attempt;
                //   * send invoked / NeedsAttention / Completed -> terminal,
                //     never re-run (the guest may already be on the
                //     destination);
                //   * non-terminal pre-send -> recovery/reaper owns it, never
                //     start a second machine.
                let retry_disposition =
                    crate::migration::migration_retry_disposition(&self.pool, &migration_id)
                        .await?;
                match retry_disposition {
                    crate::migration::MigrationRetryDisposition::RestartPreSend => {
                        // Only a terminal pre-send row is safe to replace. A
                        // no-op delete leaves a fresh operation untouched.
                        sqlx::query(
                            "DELETE FROM migrations WHERE migration_id = ? \
                             AND send_invoked_at IS NULL \
                             AND phase IN ('Failed', 'RolledBack')",
                        )
                        .bind(&migration_id)
                        .execute(&self.pool)
                        .await
                        .map_err(|e| ChvError::Internal {
                            reason: format!(
                                "failed to replace a pre-send migration row on retry: {e}"
                            ),
                        })?;
                    }
                    crate::migration::MigrationRetryDisposition::Terminal
                    | crate::migration::MigrationRetryDisposition::InFlight => {
                        let (code, summary) = match retry_disposition {
                            crate::migration::MigrationRetryDisposition::Terminal => (
                                "MIGRATION_NEEDS_ATTENTION",
                                "the previous attempt invoked the source send or is terminal; \
                                 a new migration must not be started automatically",
                            ),
                            _ => (
                                "MIGRATION_IN_PROGRESS",
                                "a non-terminal migration row already exists; recovery or the \
                                 reaper owns it",
                            ),
                        };
                        self.operation_repo
                            .update_status(&OperationStatusUpdateInput {
                                operation_id: OperationId::new(row.operation_id.clone()).map_err(
                                    |e| ChvError::Internal {
                                        reason: format!("invalid operation_id: {e}"),
                                    },
                                )?,
                                status: OperationStatus::Failed,
                                error_code: Some(code.into()),
                                error_message: Some(format!(
                                    "{code}: migration {} cannot be retried: {summary}",
                                    migration_id
                                )),
                                observed_generation: None,
                                updated_by: Some("orchestrator".into()),
                                updated_unix_ms: now_unix_ms(),
                            })
                            .await
                            .map_err(|e| ChvError::Internal {
                                reason: format!(
                                    "failed to terminalise non-retryable migration: {e}"
                                ),
                            })?;
                        return Err(ChvError::Internal {
                            reason: format!(
                                "{code}: migration {migration_id} cannot be retried: {summary}"
                            ),
                        });
                    }
                }

                // Capture the generation before the migration starts; the
                // completion CAS refuses if a concurrent placement moved the
                // VM in the meantime.
                let expected_placement_generation: i64 =
                    sqlx::query_scalar("SELECT placement_generation FROM vms WHERE vm_id = ?")
                        .bind(&row.resource_id)
                        .fetch_optional(&self.pool)
                        .await
                        .map_err(|e| ChvError::Internal {
                            reason: format!("failed to read placement generation: {e}"),
                        })?
                        .unwrap_or(0);
                let mut state = crate::migration::MigrationState {
                    migration_id: migration_id.clone(),
                    operation_id: row.operation_id.clone(),
                    vm_id: row.resource_id.clone(),
                    source_node_id: source_node_id.clone(),
                    dest_node_id: dest_node_id.clone(),
                    phase: crate::migration::MigrationPhase::Pending,
                    config,
                    bytes_transferred: 0,
                    total_bytes: 0,
                    convergence_round: 0,
                    dirty_blocks_remaining: 0,
                    expected_placement_generation: u64::try_from(expected_placement_generation)
                        .unwrap_or(0),
                };

                // Create migration record in DB
                crate::migration::create_migration_record(&self.pool, &state).await?;

                // Execute the migration state machine. `mode` is durable at
                // journal time and selects the data path: the legacy
                // disk-precopy machine or E09's shared-storage memory-only
                // handoff.
                let result =
                    if state.config.mode == crate::migration::MigrationMode::SharedStorageMemory {
                        crate::migration_shared::execute_shared_storage_migration(self, &mut state)
                            .await
                    } else {
                        crate::migration::execute_migration(
                            &self.pool,
                            &self.node_client_pool,
                            &self.agent_transport,
                            &mut state,
                            self.migration_signing_secret.as_deref(),
                            self.migration_token_ttl,
                            self.allow_insecure_migration_authorization,
                        )
                        .await
                    };

                // Mark the operation based on migration result
                let (final_status, error_message) = match &result {
                    Ok(()) => (OperationStatus::Succeeded, None),
                    Err(e) => (OperationStatus::Failed, Some(e.to_string())),
                };

                self.operation_repo
                    .update_status(&OperationStatusUpdateInput {
                        operation_id: OperationId::new(row.operation_id.clone()).map_err(|e| {
                            ChvError::Internal {
                                reason: format!("invalid operation_id: {e}"),
                            }
                        })?,
                        status: final_status,
                        error_code: if let Err(e) = &result {
                            Some(crate::migration::migration_error_code(e))
                        } else {
                            None
                        },
                        error_message,
                        observed_generation: None,
                        updated_by: Some("orchestrator".into()),
                        updated_unix_ms: now_unix_ms(),
                    })
                    .await
                    .map_err(|e| ChvError::Internal {
                        reason: format!("failed to mark migration operation terminal: {e}"),
                    })?;

                // Return Ok since we handled the status update ourselves
                return match result {
                    Ok(()) => Ok(()),
                    Err(e) => Err(e),
                };
            }
            other => {
                return Err(ChvError::Internal {
                    reason: format!("unsupported operation_type for dispatch: {other}"),
                });
            }
        };

        match self
            .apply_dispatch_ack(row, node_id, &ack, DispatchLane::Inline)
            .await
        {
            Ok(()) => Ok(()),
            Err(DispatchAckError::Agent(_)) => match ack {
                Err(error) => Err(error),
                Ok(_) => Err(ChvError::Internal {
                    reason: "inline dispatch ack unexpectedly reported an agent error".to_string(),
                }),
            },
            Err(DispatchAckError::Store(error)) => Err(error),
        }
    }

    /// Apply one dispatch result (ack or error) to the operation row.
    ///
    /// Shared verbatim by the inline dispatch path and the supervised
    /// legacy-copy lane (#959 PR 3). Terminal writes defer to
    /// [`Self::apply_terminal_ack_outcome`], so both lanes use the same
    /// `ActiveOnly` status transition and an ack can never
    /// double-apply a side effect against an observation.
    ///
    /// `lane` changes only ambiguous-copy classification: a supervised copy
    /// that may already be live is observed rather than terminalised, and a
    /// pre-send failure falls back to the ordinary bounded retry.
    async fn apply_dispatch_ack<'a>(
        &self,
        row: &AcceptedOperationRow,
        node_id: &str,
        ack: &'a Result<control_plane_node_api::control_plane_node_api::AckResponse, ChvError>,
        lane: DispatchLane,
    ) -> Result<(), DispatchAckError<'a>> {
        match ack {
            Ok(result) => {
                // B1: the ack status is a SUBMIT result for the synchronous
                // lifecycle verbs (the agent journaled/accepted the intent)
                // and an EXECUTION result for the core-managed async family
                // (`snapshot_volume`/`clone_volume`/`snapshot_vm`). The latter
                // report `in_progress` until the Core executor reaches a
                // terminal state; only `ok` (Succeeded) or `failed` may write
                // a terminal CP row. A terminal Core failure carries its typed
                // code in `error_code`; carry it through to the operation row
                // instead of discarding it, so the operator surface keeps the
                // machine-readable cause.
                let result_meta = result.result.clone();
                let async_execution = matches!(
                    row.operation_type.as_str(),
                    "SnapshotVolume" | "CloneVolume" | "SnapshotVm"
                );
                if result_meta.is_none() && (async_execution || lane.is_supervised()) {
                    // #938 review: an empty ack for an execution operation is
                    // not evidence of success. It is a retryable contract
                    // violation: the tick routes it through the non-terminal
                    // observation path (re-dispatch, budget unchanged), so the
                    // row can never become Succeeded. A supervised legacy copy
                    // is observed directly (there is no Core journal to read).
                    warn!(
                        operation_id = %row.operation_id,
                        operation_type = %row.operation_type,
                        "agent ack for a core-managed async operation omitted ResultMeta; treating as a retryable dispatch failure"
                    );
                    if lane.is_supervised() {
                        metrics::counter!("orchestrator_legacy_copy_missing_result_meta_total")
                            .increment(1);
                        return self
                            .observe_legacy_copy(
                                row,
                                "legacy copy ack omitted ResultMeta; execution state is unknown",
                            )
                            .await
                            .map_err(DispatchAckError::Store);
                    }
                    return Err(DispatchAckError::Store(ChvError::Internal {
                        reason: format!(
                            "agent ack for async operation {} omitted ResultMeta",
                            row.operation_id
                        ),
                    }));
                }
                let status = result_meta
                    .as_ref()
                    .map(|meta| meta.status.clone())
                    .unwrap_or_else(|| chv_common::ACK_STATUS_OK.to_string());
                if status.eq_ignore_ascii_case(chv_common::ACK_STATUS_IN_PROGRESS) {
                    if lane.is_supervised() {
                        // #959 PR 3: a legacy copy is still copying. Never
                        // terminalise it and never consume the retry budget;
                        // re-dispatch the same operation id so PR 2's fence
                        // observes the live copy (or replays its terminal ack).
                        return self
                            .observe_legacy_copy(row, "legacy copy is still executing on the node")
                            .await
                            .map_err(DispatchAckError::Store);
                    }
                    if async_execution {
                        // The executor is still running. Leave the row
                        // non-terminal (no status write, no topology revert,
                        // no `snapshot_op` clear) and schedule a re-dispatch
                        // that replays the same operation id.
                        return self
                            .poll_core_operation_execution(
                                row,
                                "core-managed operation is still executing on the node",
                            )
                            .await
                            .map_err(DispatchAckError::Store);
                    }
                    // Outside the three async execution types `in_progress`
                    // is a contract violation. Never silently succeed: fall
                    // through to the ordinary non-ok (Failed) path.
                    warn!(
                        operation_id = %row.operation_id,
                        operation_type = %row.operation_type,
                        "agent acked `in_progress` for an operation type outside the core-managed async execution set; treating it as a failure"
                    );
                }
                // #936: the typed terminal code must reach the operation row
                // unchanged (e.g. `ATTACH_DISK_BUFFERED_IO`) instead of
                // collapsing to a generic `INTERNAL`/`DISPATCH_FAILED`.
                let (final_status, error_code, error_message) =
                    agent_ack_terminal(result_meta.as_ref());
                let status_update = OperationStatusUpdateInput {
                    operation_id: OperationId::new(row.operation_id.clone()).map_err(|e| {
                        DispatchAckError::Store(ChvError::Internal {
                            reason: format!("invalid operation_id: {e}"),
                        })
                    })?,
                    status: final_status,
                    error_code,
                    error_message,
                    observed_generation: None,
                    updated_by: Some("orchestrator".into()),
                    updated_unix_ms: now_unix_ms(),
                };

                self.apply_terminal_ack_outcome(row, &status_update)
                    .await
                    .map_err(DispatchAckError::Store)?;

                info!(
                    operation_id = %row.operation_id,
                    operation_type = %row.operation_type,
                    node_id = %node_id,
                    "dispatch succeeded"
                );
                Ok(())
            }
            Err(e) => {
                if matches!(e, ChvError::BackendUnavailable { .. }) {
                    self.node_client_pool.evict(node_id);
                }
                // #951: the agent accepted the mutation into the Core journal
                // but its bounded wait expired while the operation was still
                // `Accepted`/`Running`. The node is healthy and the operation
                // may still complete, so this must not write a terminal
                // `Failed/AGENT_REJECTED` row and must not consume the dispatch
                // retry budget. Re-dispatch after a short delay exactly like
                // `poll_core_operation_execution`; the optimistic topology is
                // intentionally left untouched (no revert) and the node client
                // stays pooled.
                //
                // The marker contract is attachment-topology only. Scope this
                // bypass to Attach/Detach so a future or misbehaving peer
                // cannot use it on another RPC to skip that operation's
                // Unimplemented/stale/snapshot/migration/bounded-retry
                // handling. Any other operation type fails closed into the
                // existing arms below, which apply their normal terminal or
                // retry policy to the error.
                if matches!(row.operation_type.as_str(), "AttachVolume" | "DetachVolume") {
                    if let ChvError::CoreOperationPending { operation_id, .. } = e {
                        let pending_id =
                            OperationId::new(row.operation_id.clone()).map_err(|e| {
                                DispatchAckError::Store(ChvError::Internal {
                                    reason: format!("invalid operation_id: {e}"),
                                })
                            })?;
                        let retry_count: i32 = sqlx::query_scalar(
                            "SELECT retry_count FROM operations WHERE operation_id = ?",
                        )
                        .bind(&row.operation_id)
                        .fetch_one(&self.pool)
                        .await
                        .unwrap_or(0);
                        let next_retry_at = chv_common::datetime::format_rfc3339(
                            time::OffsetDateTime::now_utc()
                                + time::Duration::seconds(
                                    CORE_OPERATION_PENDING_RETRY_INTERVAL_SECONDS,
                                ),
                        );
                        let message = format!(
                            "core operation {operation_id} is still pending; re-dispatching to \
                         observe its terminal outcome"
                        );
                        self.operation_repo
                            .mark_for_retry(
                                &pending_id,
                                retry_count,
                                &next_retry_at,
                                &message,
                                now_unix_ms(),
                            )
                            .await
                            .map_err(|e| {
                                DispatchAckError::Store(ChvError::Internal {
                                    reason: format!(
                                "failed to schedule the pending-core-operation retry for {}: {e}",
                                row.operation_id
                            ),
                                })
                            })?;
                        info!(
                            operation_id = %row.operation_id,
                            core_operation_id = %operation_id,
                            retry_count,
                            next_retry_at = %next_retry_at,
                            "core operation still pending; scheduled a non-terminal re-dispatch"
                        );
                        return Ok(());
                    }
                }
                // #937: a journaled-generation refusal is terminalised by the
                // tick error arm as `Stale`/`STALE_GENERATION` through a
                // guarded transition (and, for Attach/Detach, atomically with
                // the optimistic-topology revert). Do not first write a
                // generic `Failed`/`AGENT_REJECTED` row here: that terminal
                // row would either block the guarded transition or force an
                // unguarded overwrite that could clobber a concurrent
                // terminal writer such as node removal.
                if matches!(e, ChvError::StaleGenerationRefused { .. }) {
                    return Err(DispatchAckError::Agent(e));
                }
                if lane.is_supervised() {
                    // A deterministic refusal (INVALID_ARGUMENT) never started
                    // a copy. Terminalise it through the same ack outcome
                    // helper, which applies the #979 clone disposition (the
                    // store's `dispatch_attempts = 1` guard decides whether the
                    // target may be discarded).
                    if matches!(e, ChvError::InvalidArgument { .. }) {
                        let status_update = OperationStatusUpdateInput {
                            operation_id: OperationId::new(row.operation_id.clone()).map_err(
                                |e| {
                                    DispatchAckError::Store(ChvError::Internal {
                                        reason: format!("invalid operation_id: {e}"),
                                    })
                                },
                            )?,
                            status: OperationStatus::Failed,
                            error_code: Some("INVALID_ARGUMENT".into()),
                            error_message: Some(e.to_string()),
                            observed_generation: None,
                            updated_by: Some("orchestrator".into()),
                            updated_unix_ms: now_unix_ms(),
                        };
                        self.apply_terminal_ack_outcome(row, &status_update)
                            .await
                            .map_err(DispatchAckError::Store)?;
                        return Ok(());
                    }
                    // `Unimplemented` deliberately falls through to the
                    // historical terminal fast-fail below.
                    if !matches!(e, ChvError::Unimplemented { .. }) {
                        if lane.send_started() {
                            // The RPC was invoked: the copy may be live even
                            // though its result was lost. Observe, never
                            // terminalise, and never charge the retry budget.
                            metrics::counter!(
                                "orchestrator_legacy_copy_ambiguous_outcomes_total",
                                "operation" => row.operation_type.clone(),
                            )
                            .increment(1);
                            if self.terminalise_if_superseded(row).await {
                                return Ok(());
                            }
                            return self
                                .observe_legacy_copy(
                                    row,
                                    "legacy copy execution state is unknown after its RPC was sent",
                                )
                                .await
                                .map_err(DispatchAckError::Store);
                        }
                        // Pre-send failure (resolve/connect/attempt record):
                        // the copy provably never started. Use the ordinary
                        // bounded retry and truthful exhaustion.
                        return Err(DispatchAckError::Agent(e));
                    }
                }
                // #938 review: for the core-managed async execution family a
                // retryable dispatch error leaves the execution state UNKNOWN
                // — the agent may have journaled and started the copy before
                // the ack was lost. Do not write a terminal row and do not let
                // the generic retry arm exhaust into Failed (which would clear
                // the snapshot marker): route it through the same non-terminal
                // observation path and rely on idempotent replay.
                //
                // The deterministic terminal arms stay untouched:
                // `Unimplemented` and `StaleGenerationRefused` are handled by
                // the tick error arm, and a newer accepted intent still wins
                // via `terminalise_if_superseded` below.
                if matches!(
                    row.operation_type.as_str(),
                    "SnapshotVolume" | "CloneVolume" | "SnapshotVm"
                ) && !matches!(
                    e,
                    ChvError::Unimplemented { .. } | ChvError::StaleGenerationRefused { .. }
                ) {
                    if self.terminalise_if_superseded(row).await {
                        return Ok(());
                    }
                    return self
                        .poll_core_operation_execution(
                            row,
                            "core-managed operation execution state is unknown after a dispatch error",
                        )
                        .await
                        .map_err(DispatchAckError::Store);
                }
                // #988 round 2: only a non-retryable refusal writes a
                // terminal row here. Every other dispatch error returns to
                // the tick, which either schedules a retry in one durable
                // `RetryPending` transition or terminalises at exhaustion.
                // The old intermediate `Failed/AGENT_REJECTED` carrier is
                // gone: a crash between it and the retry write could strand a
                // terminal row (never claimed again) with its snapshot marker
                // still set.
                if !matches!(e, ChvError::Unimplemented { .. }) {
                    return Err(DispatchAckError::Agent(e));
                }
                // #378 §7 fast-fail: an UNIMPLEMENTED answer names the
                // cause (the agent does not implement this RPC — e.g. a
                // legacy-only surface behind the Core authority), so the
                // terminal row's error code must name it too. The tick
                // handler bypasses its retry arm for this class; the
                // message text is the agent's own refusal explanation.
                let status_update = OperationStatusUpdateInput {
                    operation_id: OperationId::new(row.operation_id.clone()).map_err(|e| {
                        DispatchAckError::Store(ChvError::Internal {
                            reason: format!("invalid operation_id: {e}"),
                        })
                    })?,
                    status: OperationStatus::Failed,
                    error_code: Some(UNSUPPORTED_BY_AGENT_ERROR_CODE.into()),
                    error_message: Some(e.to_string()),
                    observed_generation: None,
                    updated_by: Some("orchestrator".into()),
                    updated_unix_ms: now_unix_ms(),
                };
                if row.operation_type == "CloneVolume" {
                    // #979: a legacy-only or otherwise absent clone RPC is a
                    // deterministic refusal. On the operation's single
                    // dispatch it precedes any publish; on a re-dispatch the
                    // earlier attempt may have published the target artifact
                    // (#959), so the store's `dispatch_attempts = 1` guard
                    // retains it. Discard (or retain) in the same transaction
                    // as the terminal write; a row without the structural
                    // source/generation falls back to the ordinary write
                    // below.
                    match clone_target_discard(row) {
                        Some(discard) => self
                            .operation_repo
                            .complete_clone_refusal_and_discard_target(
                                &status_update,
                                &discard,
                            )
                            .await
                            .map(|completion| {
                                if completion.target_discarded {
                                    info!(
                                        operation_id = %row.operation_id,
                                        target_volume_id = %row.resource_id,
                                        status_applied = completion.status_applied,
                                        target_discarded = completion.target_discarded,
                                        "first-dispatch clone refusal; unmaterialized target discarded"
                                    );
                                } else if completion.status_applied {
                                    let detail = match completion.retention {
                                        Some(CloneRetentionReason::UnknownDispatchHistory) => {
                                            "target retained: the operation's dispatch history is missing or zero (pre-migration row), so an earlier publish cannot be excluded and the target is retained for operator repair (#959)"
                                        }
                                        Some(CloneRetentionReason::Redispatched) => {
                                            "target retained: the operation was dispatched more than once, so an earlier attempt may have published its artifact (#959)"
                                        }
                                        Some(CloneRetentionReason::Dependent) => {
                                            "target retained: a dependent clone intent or another volume operation still references it"
                                        }
                                        _ => "target retained: a structural discard guard refused",
                                    };
                                    warn!(
                                        operation_id = %row.operation_id,
                                        target_volume_id = %row.resource_id,
                                        status_applied = completion.status_applied,
                                        target_discarded = completion.target_discarded,
                                        retention = ?completion.retention,
                                        "{detail}"
                                    );
                                } else {
                                    info!(
                                        operation_id = %row.operation_id,
                                        target_volume_id = %row.resource_id,
                                        retention = ?completion.retention,
                                        "clone dispatch refusal already recorded; this call discarded no target"
                                    );
                                }
                            })
                            .map_err(|e2| ChvError::Internal {
                                reason: format!(
                                    "agent rejected clone operation and its status update failed: {e2}"
                                ),
                            }),
                        None => {
                            warn!(
                                operation_id = %row.operation_id,
                                target_volume_id = %row.resource_id,
                                correlation_id = ?row.correlation_id,
                                "clone dispatch refusal lacks the source/generation needed to discard its target; recording the terminal failure only"
                            );
                            self.operation_repo
                                .update_status(&status_update)
                                .await
                                .map_err(|e2| ChvError::Internal {
                                    reason: format!(
                                        "agent rejected operation and status update failed: {e2}"
                                    ),
                                })
                        }
                    }
                    .map_err(DispatchAckError::Store)?;
                } else {
                    // The terminal status write, the Attach/Detach topology
                    // revert (when present) and the snapshot-marker clear all
                    // commit together (#988 round 2).
                    self.complete_terminal_and_clear_snapshot_intent(
                        row,
                        &status_update,
                        TerminalStatusGuard::Unconditional,
                    )
                    .await
                    .map_err(DispatchAckError::Store)?;
                }
                Err(DispatchAckError::Agent(e))
            }
        }
    }

    /// Apply the terminal status write and its side effects for an operation
    /// whose executor outcome is known (`Succeeded`/`Failed`).
    ///
    /// Shared by the agent-ack path (#936/#938) and the #947 Core-journal
    /// status read: the terminal status write and every follow-up side effect
    /// (volume topology, clone target discard/retention, the `snapshot_op`
    /// intent, resized capacity) are identical for both observations, so they
    /// live in exactly one place.
    ///
    /// Both callers use [`TerminalStatusGuard::ActiveOnly`], so a late ack can
    /// never overwrite a terminal row (including `NODE_REMOVED`, `Stale`, or a
    /// status this very observation already applied). Side effects run only
    /// when THIS call applied the status write, so a racing writer (an ack and
    /// a status read) can never apply them twice.
    ///
    /// The terminal status write and the operation-owned `snapshot_op` clear
    /// commit in ONE transaction (#988 round 2), so a crash or SQL error can
    /// never leave a terminal operation with its in-flight marker set forever.
    async fn apply_terminal_ack_outcome(
        &self,
        row: &AcceptedOperationRow,
        status_update: &OperationStatusUpdateInput,
    ) -> Result<bool, ChvError> {
        let accepted = status_update.status == OperationStatus::Succeeded;
        let mut applied = true;

        // #792: a succeeded VM delete is the completion hook for the
        // volume-retention contract — mark the operation terminal and
        // detach (never delete) the VM's volumes in one transaction.
        // A failed delete takes the ordinary status path and leaves
        // attachments untouched, so the failure never lies.
        if accepted
            && (row.operation_type == "DetachVolume" || row.operation_type == "DeleteVolume")
        {
            // #876 review: a detached volume still exists and is
            // known to the agent, which reports it `Available` on the
            // next tick at the same generation. Converging to any
            // other steady state here (`Detached`) would be
            // immediately overwritten by that equal-generation
            // report. Deleted is different: the volume is gone and
            // its row is a tombstone.
            let runtime_status = if row.operation_type == "DeleteVolume" {
                "Deleted"
            } else {
                "Available"
            };
            // The detach/delete generation is the operation's desired
            // generation. A missing/non-positive value is not invented:
            // the operation still terminalizes, but no observed
            // generation is stamped.
            let observed_generation = row
                .desired_generation
                .and_then(|generation| u64::try_from(generation).ok())
                .filter(|generation| *generation > 0)
                .map(Generation::new);
            let converged = self
                .operation_repo
                .complete_volume_mutation_succeeded(
                    status_update,
                    &row.operation_type,
                    &row.resource_id,
                    observed_generation,
                    runtime_status,
                )
                .await
                .map_err(|e| ChvError::Internal {
                    reason: format!(
                        "failed to complete {} {} and stamp its observed state: {e}",
                        row.operation_type, row.operation_id
                    ),
                })?;
            applied = converged;
            if converged {
                debug!(
                    operation_id = %row.operation_id,
                    volume_id = %row.resource_id,
                    operation_type = %row.operation_type,
                    runtime_status,
                    "volume mutation succeeded; observed row converged"
                );
            } else {
                debug!(
                    operation_id = %row.operation_id,
                    volume_id = %row.resource_id,
                    operation_type = %row.operation_type,
                    "volume mutation completion did not win the terminal transition"
                );
            }
        } else if accepted && row.operation_type == "DeleteVm" {
            let cleared = self
                .operation_repo
                .complete_delete_vm_succeeded(status_update, &row.resource_id)
                .await
                .map_err(|e| ChvError::Internal {
                    reason: format!(
                        "failed to complete DeleteVm {} and detach its volumes: {e}",
                        row.operation_id
                    ),
                })?;
            if cleared > 0 {
                info!(
                    operation_id = %row.operation_id,
                    vm_id = %row.resource_id,
                    detached_volume_attachments = cleared,
                    "VM delete succeeded; volumes detached and retained"
                );
            } else {
                // `Ok(0)` means the guarded status write matched no
                // row (already terminal, or another writer owns the
                // transition) OR the VM had no attached volumes; the
                // store returns only rows affected, so the message
                // must be true for both. Either way this completion
                // detached nothing.
                info!(
                    operation_id = %row.operation_id,
                    vm_id = %row.resource_id,
                    detached_volume_attachments = cleared,
                    "DeleteVm completion detached no volume attachments by this completion"
                );
            }
        } else if !accepted
            && matches!(row.operation_type.as_str(), "AttachVolume" | "DetachVolume")
        {
            // M2 + review major 4: a terminal Attach/Detach failure
            // means the agent never reached the accept-time desired
            // topology. Revert the optimistic `attached_vm_id` (to the
            // prior attachment for a failed attach, or the still-live
            // one for a failed detach) in the SAME transaction as the
            // terminal status write and the snapshot-marker clear, so a
            // failed status write can never leave a redispatched row
            // behind an already reverted topology. The revert is
            // generation-CAS'd, so a newer intent is never clobbered.
            // The failed operation row (with the agent's typed code)
            // remains the operator-visible repair signal.
            let reverted = self
                .complete_terminal_and_clear_snapshot_intent(
                    row,
                    status_update,
                    TerminalStatusGuard::ActiveOnly,
                )
                .await?;
            applied = reverted;
            if !reverted {
                debug!(
                    operation_id = %row.operation_id,
                    volume_id = %row.resource_id,
                    operation_type = %row.operation_type,
                    "volume mutation failure did not win the terminal transition"
                );
            }
        } else if !accepted && row.operation_type == "CreateVm" {
            // #1005: the BFF writes the optimistic boot-volume rows before
            // the agent has materialised anything. A terminal create failure
            // must release only the never-materialised attachments
            // (`Pending` + no observed row) in the same transaction as the
            // status write; observed or already-non-Pending volumes stay
            // attached under the #792 retention contract. The Failed
            // operation remains the operator-visible repair signal and a
            // later `DeleteVm` still detaches anything left.
            let completion = self
                .operation_repo
                .complete_create_vm_failed(status_update, &row.resource_id)
                .await
                .map_err(|e| ChvError::Internal {
                    reason: format!(
                        "failed to complete CreateVm {} and release its boot volumes: {e}",
                        row.operation_id
                    ),
                })?;
            applied = completion.status_applied;
            if completion.status_applied {
                let error_code = status_update.error_code.as_deref().unwrap_or("");
                if completion.detached_volumes > 0 {
                    info!(
                        operation_id = %row.operation_id,
                        vm_id = %row.resource_id,
                        detached_volumes = completion.detached_volumes,
                        error_code,
                        "VM create failed; never-materialised boot volumes released"
                    );
                } else if error_code == BOOT_DID_NOT_EXECUTE_ERROR_CODE {
                    info!(
                        operation_id = %row.operation_id,
                        vm_id = %row.resource_id,
                        detached_volumes = 0,
                        error_code,
                        "VM create failed after materialisation; boot did not execute, retaining \
                         the VMM and attached boot volume for delete"
                    );
                } else {
                    info!(
                        operation_id = %row.operation_id,
                        vm_id = %row.resource_id,
                        detached_volumes = 0,
                        error_code,
                        "VM create failed; no never-materialised boot volumes to release"
                    );
                }
            } else {
                debug!(
                    operation_id = %row.operation_id,
                    vm_id = %row.resource_id,
                    "failed VM create did not win the terminal transition; released nothing"
                );
            }
        } else if !accepted
            && row.operation_type == "CloneVolume"
            && clone_refusal_code_is_pre_publish(status_update.error_code.as_deref())
        {
            // #979: only a refusal from the operation's single
            // dispatch is provably pre-publish (the store enforces
            // `dispatch_attempts = 1`). A re-dispatched operation may
            // have published `{target}.img` on an earlier attempt
            // (#959), so its target is retained. Terminalize the
            // operation in every case; the Failed row (with the
            // agent's typed code) remains the operator-visible
            // evidence. A row without the structural source/generation
            // falls back to the ordinary terminal write — never skip
            // the outcome.
            match clone_target_discard(row) {
                Some(discard) => {
                    let completion = self
                        .operation_repo
                        .complete_clone_refusal_and_discard_target(
                            status_update,
                            &discard,
                        )
                        .await
                        .map_err(|e| ChvError::Internal {
                            reason: format!(
                                "failed to complete refused clone {} and discard its materialized target: {e}",
                                row.operation_id
                            ),
                        })?;
                    applied = completion.status_applied;
                    if completion.target_discarded {
                        info!(
                            operation_id = %row.operation_id,
                            target_volume_id = %row.resource_id,
                            status_applied = completion.status_applied,
                            target_discarded = completion.target_discarded,
                            "first-dispatch clone refusal; unmaterialized target discarded"
                        );
                    } else if completion.status_applied {
                        let detail = match completion.retention {
                            Some(CloneRetentionReason::UnknownDispatchHistory) => {
                                "target retained: the operation's dispatch history is missing or zero (pre-migration row), so an earlier publish cannot be excluded and the target is retained for operator repair (#959)"
                            }
                            Some(CloneRetentionReason::Redispatched) => {
                                "target retained: the operation was dispatched more than once, so an earlier attempt may have published its artifact (#959)"
                            }
                            Some(CloneRetentionReason::Dependent) => {
                                "target retained: a dependent clone intent or another volume operation still references it"
                            }
                            _ => "target retained: a structural discard guard refused",
                        };
                        warn!(
                            operation_id = %row.operation_id,
                            target_volume_id = %row.resource_id,
                            status_applied = completion.status_applied,
                            target_discarded = completion.target_discarded,
                            retention = ?completion.retention,
                            "{detail}"
                        );
                    } else {
                        info!(
                            operation_id = %row.operation_id,
                            target_volume_id = %row.resource_id,
                            retention = ?completion.retention,
                            "clone refusal already recorded; this call discarded no target"
                        );
                    }
                }
                None => {
                    warn!(
                        operation_id = %row.operation_id,
                        target_volume_id = %row.resource_id,
                        correlation_id = ?row.correlation_id,
                        "clone refusal lacks the source/generation needed to discard its target; recording the terminal failure only"
                    );
                    applied = self
                        .complete_terminal_and_clear_snapshot_intent(
                            row,
                            status_update,
                            TerminalStatusGuard::ActiveOnly,
                        )
                        .await?;
                }
            }
        } else {
            // The terminal status and the operation-owned `snapshot_op`
            // clear commit together (#988). A guarded `ActiveOnly` transition
            // never overwrites a row another writer already terminalised.
            applied = self
                .complete_terminal_and_clear_snapshot_intent(
                    row,
                    status_update,
                    TerminalStatusGuard::ActiveOnly,
                )
                .await?;
        }

        if !applied {
            // A racing writer (a terminal ack, another poll, node removal) won
            // the terminal transition. Its call owns the side effects; this
            // call must not repeat them.
            return Ok(false);
        }

        // For successful resize, apply the new size to volumes.capacity_bytes
        if accepted && row.operation_type == "ResizeVolume" {
            if let Some(new_size) =
                resize_payload_bytes(row.correlation_id.as_deref(), &row.idempotency_key)
            {
                let volume_id = &row.resource_id;
                if let Err(e) =
                    sqlx::query("UPDATE volumes SET capacity_bytes = ? WHERE volume_id = ?")
                        .bind(new_size)
                        .bind(volume_id)
                        .execute(&self.pool)
                        .await
                {
                    tracing::error!(
                        operation_id = %row.operation_id,
                        volume_id = %volume_id,
                        new_size = new_size,
                        error = %e,
                        "failed to persist resized capacity after successful dispatch"
                    );
                }
                if let Err(e) = sqlx::query(
                    "UPDATE volume_desired_state SET resize_to_bytes = NULL WHERE volume_id = ?",
                )
                .bind(volume_id)
                .execute(&self.pool)
                .await
                {
                    tracing::error!(
                        operation_id = %row.operation_id,
                        volume_id = %volume_id,
                        error = %e,
                        "failed to clear resize_to_bytes after successful dispatch"
                    );
                }
            }
        }
        Ok(true)
    }

    /// #947: terminalise a CP operation from a positively identified terminal
    /// Core journal observation.
    ///
    /// This is the same terminalisation a terminal agent ack performs: the
    /// status write and every side effect go through
    /// [`Self::apply_terminal_ack_outcome`] with the guarded transition, so a
    /// concurrent writer wins once and only the winner applies side effects.
    /// Returns `true` when this call applied the terminal write.
    async fn terminalise_observed_core_operation(
        &self,
        row: &AcceptedOperationRow,
        succeeded: bool,
        error_code: String,
        error_message: String,
    ) -> Result<bool, ChvError> {
        let status_update = OperationStatusUpdateInput {
            operation_id: OperationId::new(row.operation_id.clone()).map_err(|e| {
                ChvError::Internal {
                    reason: format!("invalid operation_id: {e}"),
                }
            })?,
            status: if succeeded {
                OperationStatus::Succeeded
            } else {
                OperationStatus::Failed
            },
            error_code: (!succeeded && !error_code.is_empty()).then_some(error_code),
            error_message: (!succeeded).then_some(error_message),
            observed_generation: None,
            updated_by: Some("orchestrator".into()),
            updated_unix_ms: now_unix_ms(),
        };
        let applied = self.apply_terminal_ack_outcome(row, &status_update).await?;
        metrics::counter!("orchestrator_core_operation_status_terminal_total").increment(1);
        info!(
            operation_id = %row.operation_id,
            operation_type = %row.operation_type,
            status = status_update.status.as_str(),
            applied,
            "terminal core operation observed in the node journal; reconciling the control-plane operation"
        );
        Ok(applied)
    }

    /// #947: read the node's Core journal for one execution operation and
    /// classify the outcome for the poll.
    ///
    /// Returns [`CoreOperationObservation::NonTerminal`] for every outcome
    /// that is not a positively identified terminal row: non-terminal states,
    /// `NOT_FOUND`, `IDENTITY_MISMATCH`, `OBSERVATION_UNSUPPORTED`,
    /// `UNSPECIFIED`, an old agent (`UNIMPLEMENTED`), timeout, transport
    /// failure, and any control-plane-side identity disagreement. A read is an
    /// observation aid; it terminalises nothing on its own. `None` means the
    /// read could not be attempted (unbuildable identity), which is treated
    /// identically.
    async fn observe_core_operation_status(
        &self,
        row: &AcceptedOperationRow,
    ) -> Option<CoreOperationObservation> {
        use control_plane_node_api::control_plane_node_api::CoreOperationState;
        let node_id = row.node_id.as_deref()?;
        let (kind, subject_id, generation) = core_operation_status_identity(row)?;
        let node_repo = NodeRepository::new(self.pool.clone());
        let resolved = match resolve_node_endpoint(&node_repo, &self.agent_transport, node_id).await
        {
            Ok(resolved) => resolved,
            Err(error) => {
                debug!(
                    operation_id = %row.operation_id,
                    node_id,
                    error = %error,
                    "cannot resolve the node endpoint for the core operation status read; keeping the fail-closed poll"
                );
                return Some(CoreOperationObservation::NonTerminal);
            }
        };
        let mut client = match self
            .node_client_pool
            .get_or_connect(node_id, &resolved)
            .await
        {
            Ok(client) => client,
            Err(error) => {
                debug!(
                    operation_id = %row.operation_id,
                    node_id,
                    error = %error,
                    "cannot connect to the node for the core operation status read; keeping the fail-closed poll"
                );
                return Some(CoreOperationObservation::NonTerminal);
            }
        };
        let response = match client
            .get_operation_status(
                node_id,
                &row.operation_id,
                kind,
                subject_id,
                generation,
                None,
            )
            .await
        {
            Ok(response) => response,
            Err(ChvError::Unimplemented { .. }) => {
                // An agent that predates #947. This must never reach the
                // dispatch `Unimplemented` fast-fail path: it is only the
                // observation that is unavailable.
                debug!(
                    operation_id = %row.operation_id,
                    node_id,
                    "agent does not implement GetOperationStatus; keeping the fail-closed poll"
                );
                return Some(CoreOperationObservation::NonTerminal);
            }
            Err(error) => {
                if matches!(error, ChvError::BackendUnavailable { .. }) {
                    self.node_client_pool.evict(node_id);
                }
                debug!(
                    operation_id = %row.operation_id,
                    node_id,
                    error = %error,
                    "core operation status read failed; keeping the fail-closed poll"
                );
                return Some(CoreOperationObservation::NonTerminal);
            }
        };

        let Some(operation) = response.operation else {
            warn!(
                operation_id = %row.operation_id,
                node_id,
                "agent returned no core operation observation; keeping the fail-closed poll"
            );
            return Some(CoreOperationObservation::NonTerminal);
        };
        // Re-bind the echoed identity on the control-plane side. The agent
        // already refused a mismatched row; this second check keeps a buggy or
        // stale agent answer from terminalising a different operation (for
        // example a replayed answer for a replaced row at another generation).
        let identity_matches = response.node_id == node_id
            && !operation.core_operation_id.is_empty()
            && operation.external_operation_id == row.operation_id
            && operation.kind == kind as i32
            && operation.subject_id == subject_id
            && operation.generation == generation
            && response
                .result
                .as_ref()
                .is_some_and(|result| result.operation_id == row.operation_id);
        if !identity_matches {
            warn!(
                operation_id = %row.operation_id,
                node_id,
                core_operation_id = %operation.core_operation_id.escape_debug(),
                echoed_kind = operation.kind,
                echoed_subject = %operation.subject_id.escape_debug(),
                echoed_generation = operation.generation,
                "core operation status response does not match the requested identity; keeping the fail-closed poll"
            );
            return Some(CoreOperationObservation::NonTerminal);
        }

        let state = match CoreOperationState::try_from(operation.state) {
            Ok(state) => state,
            Err(_) => {
                // A wire value this build does not know is never terminal.
                warn!(
                    operation_id = %row.operation_id,
                    state = operation.state,
                    "agent returned an unknown core operation state; keeping the fail-closed poll"
                );
                return Some(CoreOperationObservation::NonTerminal);
            }
        };
        match state {
            CoreOperationState::Succeeded => {
                // Route the outcome through the ack translator so a status
                // read and a terminal ack produce the identical operation
                // representation.
                let ack = control_plane_node_api::control_plane_node_api::ResultMeta {
                    operation_id: row.operation_id.clone(),
                    status: chv_common::ACK_STATUS_OK.to_string(),
                    node_observed_generation: String::new(),
                    error_code: String::new(),
                    human_summary: format!(
                        "core operation {} succeeded",
                        operation.core_operation_id
                    ),
                    receiver_url: String::new(),
                };
                let (status, error_code, error_message) = agent_ack_terminal(Some(&ack));
                Some(CoreOperationObservation::Terminal {
                    succeeded: status == OperationStatus::Succeeded,
                    error_code: error_code.unwrap_or_default(),
                    error_message: error_message.unwrap_or_default(),
                })
            }
            CoreOperationState::Failed | CoreOperationState::Unsupported => {
                let reason = if operation.error_message.trim().is_empty() {
                    "core operation is terminal".to_string()
                } else {
                    operation.error_message.clone()
                };
                let state_name = if state == CoreOperationState::Unsupported {
                    "unsupported"
                } else {
                    "failed"
                };
                let ack = control_plane_node_api::control_plane_node_api::ResultMeta {
                    operation_id: row.operation_id.clone(),
                    status: chv_common::ACK_STATUS_FAILED.to_string(),
                    node_observed_generation: String::new(),
                    // The agent already applied the terminal-ack extraction
                    // and fallback (`CORE_OPERATION_FAILED`), so the CP
                    // preserves the code exactly as a terminal ack would.
                    error_code: operation.error_code.clone(),
                    human_summary: format!(
                        "core operation {} is terminally {}: {}",
                        operation.core_operation_id, state_name, reason
                    ),
                    receiver_url: String::new(),
                };
                let (status, error_code, error_message) = agent_ack_terminal(Some(&ack));
                Some(CoreOperationObservation::Terminal {
                    succeeded: status == OperationStatus::Succeeded,
                    error_code: error_code.unwrap_or_default(),
                    error_message: error_message.unwrap_or_default(),
                })
            }
            CoreOperationState::InspectRequired => {
                Some(CoreOperationObservation::InspectRequired {
                    assessment: operation.recovery_assessment.clone(),
                })
            }
            CoreOperationState::Accepted
            | CoreOperationState::Running
            | CoreOperationState::NotFound
            | CoreOperationState::IdentityMismatch
            | CoreOperationState::ObservationUnsupported
            | CoreOperationState::Unspecified => Some(CoreOperationObservation::NonTerminal),
        }
    }

    /// #959 PR 1: send phase for the legacy copy family.
    ///
    /// These three `legacy`-authority verbs copy synchronously on the agent and
    /// return only when the copy is done, so they are the only dispatches that
    /// need a copy-scaled deadline (PR 3). Extracting exactly their send phase
    /// gives PR 3 one place to pass that deadline without moving any lifecycle
    /// write, dispatch-attempt accounting or outcome classification out of
    /// [`Self::dispatch_operation`].
    ///
    /// The bodies are the same RPCs, with the same arguments and the same
    /// administrative 30 s wrappers, in the same order as before the split.
    ///
    /// A full `prepare / send / apply` split is deliberately not done here: the
    /// surrounding match arms return `Result<(), ChvError>` non-locally
    /// (missing-dispatch-payload failures, the DeleteVolume lease refusal, the
    /// whole migration state machine), so lifting them out would change control
    /// flow rather than preserve it.
    async fn send_legacy_copy_rpc(
        client: &mut crate::node_client::NodeClient,
        row: &AcceptedOperationRow,
        node_id: &str,
        generation: &str,
    ) -> Result<control_plane_node_api::control_plane_node_api::AckResponse, ChvError> {
        match row.operation_type.as_str() {
            "SnapshotVolume" => {
                let snapshot_name = row.correlation_id.as_deref().unwrap_or("");
                client
                    .snapshot_volume(
                        node_id,
                        &row.resource_id,
                        generation,
                        snapshot_name,
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            "RestoreVolume" => {
                let snapshot_name = row.correlation_id.as_deref().unwrap_or("");
                client
                    .restore_volume(
                        node_id,
                        &row.resource_id,
                        generation,
                        snapshot_name,
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            "CloneVolume" => {
                let source = row.correlation_id.as_deref().unwrap_or("");
                let source_volume_id = source.strip_prefix("source=").unwrap_or(source);
                client
                    .clone_volume(
                        node_id,
                        source_volume_id,
                        &row.resource_id,
                        generation,
                        &row.operation_id,
                        None,
                    )
                    .await
            }
            // Unreachable: the sole caller matches exactly the three types
            // above before calling. Kept as an error rather than a panic so a
            // future caller bug cannot take the control plane down.
            other => Err(ChvError::Internal {
                reason: format!("send_legacy_copy_rpc called for non-copy operation_type: {other}"),
            }),
        }
    }

    /// #938: keep a core-managed async operation alive while the agent's Core
    /// executor is still working (or while its execution state is unknown).
    ///
    /// The agent acked `in_progress` for an `Accepted`/`Running` journal row,
    /// or the dispatch failed in a way that leaves the execution state
    /// unknown. In both cases the CP must not write a terminal row: the
    /// executor may still be copying. Schedule the same operation id for a
    /// re-dispatch without consuming the ordinary dispatch-retry budget:
    /// `retry_count` is read and written back unchanged so a long-but-healthy
    /// execution cannot exhaust `MAX_DISPATCH_RETRIES`. The tick replays the
    /// id and the Core store returns the existing row (a terminal row replays;
    /// it does not re-execute), so the eventual terminal ack arrives.
    ///
    /// Execution-observation bound without a schema migration:
    /// `operations.started_at` is written once, on the FIRST observation, and
    /// is the only anchor. `created_at` includes queueing, retry backoff and
    /// agent-unreachable time, so it must never bound the executor. Once
    /// `now - started_at` exceeds [`CORE_OPERATION_POLL_WINDOW_SECONDS`] the
    /// row keeps polling at the slower
    /// [`CORE_OPERATION_DEGRADED_POLL_INTERVAL_SECONDS`] cadence and records a
    /// public-safe long-running cause. It is deliberately NOT terminalised: a
    /// CP timeout is not an executor terminal state.
    ///
    /// #947 adds a real observation: before scheduling the retry the poll
    /// reads the node's Core journal through `GetOperationStatus`. A terminal
    /// row that is positively bound to this operation and generation
    /// terminalises the CP row exactly like a terminal ack (same guarded
    /// transition, same side effects, `snapshot_op` cleared only at the
    /// matching generation). A non-terminal row, `inspect_required` (surfaced
    /// in the public-safe message and a metric, never terminal),
    /// `not_found`, `identity_mismatch`, `observation_unsupported`, an old
    /// agent (`UNIMPLEMENTED`), or any transport/timeout failure keeps this
    /// poll: retry budget unchanged, marker retained, no terminal write.
    /// `inspect_required` needs an operator resolution; an unavailable journal
    /// stays fail-closed. Residual operator action: an operation that stays
    /// long-running is visible via its `error_message`/log/metric and must be
    /// resolved by the executor reaching a terminal state, an operator
    /// inspection resolution, or an operator-driven node/volume repair.
    async fn poll_core_operation_execution(
        &self,
        row: &AcceptedOperationRow,
        observation_message: &str,
    ) -> Result<(), ChvError> {
        let operation_id =
            OperationId::new(row.operation_id.clone()).map_err(|e| ChvError::Internal {
                reason: format!("invalid operation_id: {e}"),
            })?;
        let now = time::OffsetDateTime::now_utc();

        // Anchor the observation once. `started_at IS NULL` makes the first
        // observation win, so a re-dispatch can neither reset nor extend the
        // bound.
        let started_at: Option<String> =
            sqlx::query_scalar("SELECT started_at FROM operations WHERE operation_id = ?")
                .bind(&row.operation_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| ChvError::Internal {
                    reason: format!("failed to read started_at for {}: {e}", row.operation_id),
                })?;
        let anchor = match started_at.as_deref().filter(|value| !value.is_empty()) {
            Some(value) => chv_common::datetime::parse_rfc3339(value).ok(),
            None => {
                let started_at_value = chv_common::datetime::format_rfc3339(now);
                self.operation_repo
                    .mark_started_once(&operation_id, &started_at_value)
                    .await
                    .map_err(|e| ChvError::Internal {
                        reason: format!(
                            "failed to anchor the execution observation for {}: {e}",
                            row.operation_id
                        ),
                    })?;
                Some(now)
            }
        };
        let elapsed = anchor.map(|anchor| now - anchor);
        let degraded = elapsed.is_some_and(|elapsed| {
            elapsed >= time::Duration::seconds(CORE_OPERATION_POLL_WINDOW_SECONDS)
        });
        let interval = if degraded {
            CORE_OPERATION_DEGRADED_POLL_INTERVAL_SECONDS
        } else {
            CORE_OPERATION_POLL_INTERVAL_SECONDS
        };

        // #947: turn the poll into a real observation. Read the node's Core
        // journal before scheduling another retry:
        //
        // * a positively identified terminal row terminalises the operation
        //   exactly like a terminal agent ack, through the same guarded
        //   transition and side effects, and nothing is re-scheduled;
        // * `inspect_required` is surfaced (public-safe message + metric) but
        //   never terminalised;
        // * every other outcome — non-terminal, not found, identity mismatch,
        //   observation unsupported, old agent (UNIMPLEMENTED), timeout,
        //   transport failure — falls through to the existing fail-closed poll
        //   with `retry_count` unchanged, the marker retained, and no terminal
        //   write. There is still no CP timeout and no terminalisation from
        //   elapsed time or absence.
        let mut inspect_required: Option<String> = None;
        match self.observe_core_operation_status(row).await {
            Some(CoreOperationObservation::Terminal {
                succeeded,
                error_code,
                error_message,
            }) => {
                self.terminalise_observed_core_operation(row, succeeded, error_code, error_message)
                    .await?;
                return Ok(());
            }
            Some(CoreOperationObservation::InspectRequired { assessment }) => {
                inspect_required = Some(assessment);
            }
            Some(CoreOperationObservation::NonTerminal) | None => {}
        }

        // Poll without burning the failure budget: a still-running (or
        // unknown-state) executor is not a dispatch failure.
        let retry_count: i32 =
            sqlx::query_scalar("SELECT retry_count FROM operations WHERE operation_id = ?")
                .bind(&row.operation_id)
                .fetch_one(&self.pool)
                .await
                .unwrap_or(0);
        let next_retry_at =
            chv_common::datetime::format_rfc3339(now + time::Duration::seconds(interval));
        let message = if inspect_required.is_some() {
            CORE_OPERATION_INSPECT_REQUIRED_MESSAGE
        } else if degraded {
            CORE_OPERATION_LONG_RUNNING_MESSAGE
        } else {
            observation_message
        };
        self.operation_repo
            .mark_for_retry(
                &operation_id,
                retry_count,
                &next_retry_at,
                message,
                now_unix_ms(),
            )
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!(
                    "failed to schedule the execution poll for {}: {e}",
                    row.operation_id
                ),
            })?;

        if let Some(assessment) = inspect_required {
            metrics::counter!("orchestrator_core_operation_inspect_required_total").increment(1);
            warn!(
                operation_id = %row.operation_id,
                operation_type = %row.operation_type,
                retry_count,
                next_retry_at = %next_retry_at,
                recovery_assessment = %assessment,
                "core operation is restart-interrupted (inspect required) on the node; keeping the fail-closed poll and the snapshot intent until an operator resolves it"
            );
        } else if degraded {
            metrics::counter!("orchestrator_core_operation_long_running_total").increment(1);
            warn!(
                operation_id = %row.operation_id,
                operation_type = %row.operation_type,
                started_at = ?started_at,
                window_seconds = CORE_OPERATION_POLL_WINDOW_SECONDS,
                interval_seconds = interval,
                "core-managed operation is still non-terminal past the expected execution window; polling at a degraded cadence"
            );
        } else {
            debug!(
                operation_id = %row.operation_id,
                operation_type = %row.operation_type,
                retry_count,
                next_retry_at = %next_retry_at,
                "core-managed operation still executing; scheduled a short re-dispatch"
            );
        }
        Ok(())
    }

    /// M2: revert the accept-time volume topology after a terminal
    /// Attach/Detach failure.
    ///
    /// The BFF/lifecycle accept path writes `attached_vm_id` optimistically;
    /// the agent's observed projection (and thus the CP's ability to see the
    /// truth) only advances on a `Succeeded` operation. A terminal failure
    /// therefore leaves desired and observed disagreeing:
    ///
    /// * `AttachVolume` failed → restore the attachment recorded in the
    ///   operation's `prev=` correlation segment (the attachment A that
    ///   attach-to-B would otherwise clear), or `NULL` when there was none;
    /// * `DetachVolume` failed → the runtime still holds the attachment (the
    ///   agent removes/close only on success): restore the attached VM named
    ///   by the operation's correlation id.
    ///
    /// The write is generation-CAS'd so it is a no-op when a newer intent has
    /// already advanced the row. The failed operation row (carrying the
    /// agent's typed `error_code`) remains the operator-visible repair task;
    /// an outright SQL failure is logged at error rather than masking the
    /// already-recorded terminal row.
    ///
    /// This direct form is kept for the unit tests and as a standalone repair;
    /// the production terminal transitions use
    /// [`Self::complete_terminal_and_clear_snapshot_intent`], which commits
    /// the status write, this revert and any snapshot-marker clear in one
    /// transaction.
    #[cfg(test)]
    async fn revert_volume_topology_after_failed_dispatch(&self, row: &AcceptedOperationRow) {
        let Some(revert) = volume_topology_revert(row) else {
            return;
        };
        let result = sqlx::query(
            "UPDATE volume_desired_state SET attached_vm_id = ?1 \
             WHERE volume_id = ?2 AND desired_generation = ?3",
        )
        .bind(revert.attached_vm_id)
        .bind(revert.volume_id)
        .bind(revert.desired_generation)
        .execute(&self.pool)
        .await
        .map(|done| done.rows_affected());
        match result {
            Ok(0) => tracing::debug!(
                operation_id = %row.operation_id,
                volume_id = %row.resource_id,
                operation_type = %row.operation_type,
                "volume topology revert skipped: a newer generation owns the desired row"
            ),
            Ok(_) => tracing::warn!(
                operation_id = %row.operation_id,
                volume_id = %row.resource_id,
                operation_type = %row.operation_type,
                "terminal volume mutation failure; reverted the optimistic desired topology"
            ),
            Err(error) => tracing::error!(
                operation_id = %row.operation_id,
                volume_id = %row.resource_id,
                operation_type = %row.operation_type,
                error = %error,
                "terminal volume mutation failure and the desired-topology revert also failed; the row keeps the optimistic attachment until an operator repairs it"
            ),
        }
    }

    /// Terminalise a row the agent's generation fence refused when no newer
    /// intent is on record here (#801, #937).
    ///
    /// The status write goes through the same guarded terminal transition as
    /// every other Attach/Detach failure, so an Attach/Detach row's optimistic
    /// desired topology is reverted in the same transaction. The transition is
    /// active-only: a row a concurrent writer already terminalised (for
    /// example `Failed/NODE_REMOVED` by node removal) is left untouched and
    /// its topology is not reverted by this path.
    async fn mark_stale_generation(
        &self,
        row: &AcceptedOperationRow,
        reason: &str,
        updated_unix_ms: i64,
    ) -> Result<(), ChvError> {
        let status_update = stale_generation_status_update(row, reason, updated_unix_ms)?;
        // #988 round 2: the guarded `Stale` status write and the snapshot
        // marker this operation owns clear in one transaction. A concurrent
        // writer that already terminalised the row does not make the clear
        // unsafe: it is owned-operation-id CAS'd and idempotent.
        let applied = self
            .complete_terminal_and_clear_snapshot_intent(
                row,
                &status_update,
                TerminalStatusGuard::ActiveOnly,
            )
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!(
                    "failed to mark operation {} stale-generation: {e}",
                    row.operation_id
                ),
            })?;
        if applied {
            metrics::counter!("orchestrator_operations_stale_generation_total").increment(1);
        } else {
            debug!(
                operation_id = %row.operation_id,
                operation_type = %row.operation_type,
                "stale-generation mark skipped: the operation is already terminal"
            );
        }
        Ok(())
    }

    /// Write a terminal status for `row` and clear the volume snapshot intent
    /// it owns in ONE transaction (#988 round 2).
    ///
    /// The store also applies the Attach/Detach optimistic-topology revert
    /// inside that transaction when the row carries one **and the status is a
    /// failure**; a successful attach/detach keeps the intended topology it
    /// already persisted at accept time. The revert is deliberately not built
    /// for `Succeeded` here, and the store enforces the same rule.
    ///
    /// `snapshot_op` is an in-flight marker that migration preflight refuses
    /// on; leaving it set makes the volume un-migratable forever. Each
    /// operation owns exactly one literal: `SnapshotVolume` -> `'create'`,
    /// `RestoreVolume` -> `'restore'`, `DeleteVolumeSnapshot` -> `'delete'`.
    /// Any other operation type is a no-op.
    ///
    /// The store CAS clears only where `snapshot_op` is still that exact
    /// literal, `snapshot_operation_id` still names this operation, and
    /// `snapshot_name` still matches. The operation identity (#993/#996) is
    /// what prevents an older operation's late terminal write from erasing a
    /// newer intent (or a same-generation sibling accept's marker), and it is
    /// stable across the sibling attach/resize generation bumps that made the
    /// old `desired_generation` fence miss. A missing snapshot name is
    /// fail-closed: the status still terminalises, the marker is left in
    /// place, and a warning names the operation.
    ///
    /// Deliberate non-paths: `terminalise_if_superseded` only matches VM
    /// lifecycle operations (`superseded_by` filters `resource_kind='vm'`),
    /// the generic stuck-operation reaper only returns `Running` rows to
    /// `Accepted`, and migration recovery/reaper owns `MigrateVm` rows. None
    /// of them terminalises a volume snapshot-family operation, so none
    /// needs a clear here.
    async fn complete_terminal_and_clear_snapshot_intent(
        &self,
        row: &AcceptedOperationRow,
        status_update: &chv_controlplane_store::OperationStatusUpdateInput,
        guard: TerminalStatusGuard,
    ) -> Result<bool, ChvError> {
        // #988 round 3: the optimistic-topology revert is failure-only. A
        // successful Attach/Detach already wrote the intended `attached_vm_id`
        // at accept time; reverting on `Succeeded` would clear a fresh attach
        // or re-attach a detached volume. The store refuses a revert paired
        // with `Succeeded` independently.
        let revert = if status_update.status == OperationStatus::Succeeded {
            None
        } else {
            volume_topology_revert(row)
        };
        // The marker is owned by operation type + the owning operation id +
        // snapshot name (#993/#996): identity, not the mutable desired
        // generation a sibling attach/resize can bump. The name comes from the
        // same `correlation_id` the dispatch sends; a row without one fails
        // closed and keeps the marker.
        let snapshot_name = snapshot_name_from_correlation(row.correlation_id.as_deref());
        let completion = self
            .operation_repo
            .complete_terminal_and_clear_snapshot_intent(
                status_update,
                &row.operation_type,
                &row.resource_id,
                snapshot_name,
                guard,
                revert.as_ref(),
            )
            .await
            .map_err(|error| ChvError::Internal {
                reason: format!(
                    "failed to terminalize {} {} atomically with its snapshot marker: {error}",
                    row.operation_type, row.operation_id
                ),
            })?;
        match completion.snapshot_intent {
            SnapshotIntentClear::MissingSnapshotName => {
                warn!(
                    operation_id = %row.operation_id,
                    operation_type = %row.operation_type,
                    volume_id = %row.resource_id,
                    "terminal volume snapshot operation has no snapshot name; leaving snapshot_op in place (fail-closed)"
                );
            }
            SnapshotIntentClear::StatusNotApplied => {
                debug!(
                    operation_id = %row.operation_id,
                    operation_type = %row.operation_type,
                    "terminal transition was already won by another writer; its snapshot marker is untouched"
                );
            }
            SnapshotIntentClear::Cleared
            | SnapshotIntentClear::NotMatched
            | SnapshotIntentClear::NotOwned => {}
        }
        Ok(completion.status_applied)
    }

    /// Dispatch an `UpdateOverlay` operation (ADR-021): compile per-node
    /// fabric plans for the network and fan them out to every participating
    /// node agent via the overlay manager.
    ///
    /// On success the operation is marked `Succeeded` here (the generic
    /// single-node ack handling in `dispatch_operation` does not apply to a
    /// fan-out). On failure the error propagates to `tick()` — except the
    /// #378 §7 fast-fail shape: when every per-node failure was an
    /// `Unimplemented` refusal, the overlay manager preserves the refusal
    /// identity, and this arm mirrors the single-node dispatch path by
    /// writing the terminal `Failed` / `UNSUPPORTED_BY_AGENT` row BEFORE the
    /// error propagates (the tick's Unimplemented bypass skips
    /// `mark_for_retry`, so without this write the row would be stranded in
    /// `Running`). Every other error class propagates with no terminal
    /// write, keeping the shared retry machinery byte-for-byte.
    ///
    /// `pub(crate)` so integration tests can invoke the dispatch directly
    /// (driving the full orchestrator tick loop requires live agent
    /// sockets for every claimed operation).
    pub(crate) async fn dispatch_update_overlay(
        &self,
        operation_id: &str,
        network_id: &str,
    ) -> Result<(), ChvError> {
        let overlay_manager = self
            .overlay_manager
            .as_ref()
            .ok_or_else(|| ChvError::Internal {
                reason: "overlay manager is not configured; cannot dispatch UpdateOverlay"
                    .to_string(),
            })?;

        let plans = self
            .fabric_planner
            .compile_for_network(network_id)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to compile fabric plan for network {network_id}: {e}"),
            })?;

        if let Err(e) = overlay_manager
            .send_fabric_update(network_id, &plans, operation_id)
            .await
        {
            // #378 §7 fast-fail, UpdateOverlay leg: an all-refusals
            // fan-out arrives here as `ChvError::Unimplemented` (the
            // overlay manager preserves the identity exactly when every
            // per-node failure was a refusal). Mirror the single-node
            // dispatch arm: write the terminal Failed row with the
            // cause-naming UNSUPPORTED_BY_AGENT code carrying the agents'
            // refusal detail BEFORE propagating, because the tick's
            // Unimplemented bypass never reaches mark_for_retry — without
            // this write the row would sit in Running forever. In the
            // partial-success shape (#502) the roll-up reason riding
            // `error_message` names both sets — refusing nodes with their
            // per-node error text, and the applied nodes — so the #530
            // surfaces (task detail, TaskTimeline, `chvctl task watch`)
            // render the distinction verbatim with zero client work. Any
            // other error class (mixed failures included) propagates
            // unchanged with no terminal write, so the shared retry curve
            // keeps today's semantics.
            if matches!(e, ChvError::Unimplemented { .. }) {
                self.operation_repo
                    .update_status(&OperationStatusUpdateInput {
                        operation_id: OperationId::new(operation_id.to_string()).map_err(|e| {
                            ChvError::Internal {
                                reason: format!("invalid operation_id: {e}"),
                            }
                        })?,
                        status: OperationStatus::Failed,
                        error_code: Some(UNSUPPORTED_BY_AGENT_ERROR_CODE.into()),
                        error_message: Some(e.to_string()),
                        observed_generation: None,
                        updated_by: Some("orchestrator".into()),
                        updated_unix_ms: now_unix_ms(),
                    })
                    .await
                    // Same convention as the single-node arm: if the
                    // terminal write itself fails, the Unimplemented
                    // identity is flattened to Internal — the row stays
                    // retryable and a re-dispatch re-derives it.
                    .map_err(|e2| ChvError::Internal {
                        reason: format!("overlay fan-out refused and status update failed: {e2}"),
                    })?;
            }
            return Err(e);
        }

        let nodes: Vec<&str> = plans.iter().map(|p| p.node_id.as_str()).collect();
        info!(
            operation_id = operation_id,
            network_id = network_id,
            nodes = %nodes.join(","),
            "fabric plans dispatched to all participating nodes"
        );

        self.operation_repo
            .update_status(&OperationStatusUpdateInput {
                operation_id: OperationId::new(operation_id.to_string()).map_err(|e| {
                    ChvError::Internal {
                        reason: format!("invalid operation_id: {e}"),
                    }
                })?,
                status: OperationStatus::Succeeded,
                error_code: None,
                error_message: None,
                observed_generation: None,
                updated_by: Some("orchestrator".into()),
                updated_unix_ms: now_unix_ms(),
            })
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to mark UpdateOverlay operation terminal: {e}"),
            })?;

        Ok(())
    }

    /// #355 (PR 1 of the decomposition): dispatch the network's stored
    /// firewall ruleset to every node with an attached VM on the
    /// network (DP2), with the UpdateOverlay fan-out discipline: the
    /// #378 §7 all-refusals fast-fail (terminal `Failed` /
    /// `UNSUPPORTED_BY_AGENT`, no retry), mixed failures on the shared
    /// retry curve, and the #502 partial-success roll-up naming both
    /// sets. Zero targets is a no-op `Succeeded` — a fleet network with
    /// rules but no attached VMs yet is the normal create-then-populate
    /// order, and the attach-time snapshot path applies the policy at
    /// first materialization. Dead-but-live with this PR: no producer
    /// journals an `UpdateNetworkPolicy` operation until the BFF route
    /// lands (PR 2).
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn dispatch_update_network_policy(
        &self,
        operation_id: &str,
        network_id: &str,
    ) -> Result<(), ChvError> {
        // The stored ruleset + generation (the DP7 fence rides the
        // request's meta.desired_state_version; enforcement lands in
        // PR 3). A missing or tombstoned NDS row is a no-op success: a
        // policy update racing a network delete has nothing to apply —
        // the delete path tears the topology down at last-detach.
        let nds = sqlx::query_as::<_, (Option<String>, Option<String>, i64)>(
            "SELECT firewall_rules_json, desired_status, desired_generation \
             FROM network_desired_state WHERE network_id = ?",
        )
        .bind(network_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to query network desired state for {network_id}: {e}"),
        })?;
        let Some((firewall_rules_json, desired_status, desired_generation)) = nds else {
            info!(
                operation_id = operation_id,
                network_id = network_id,
                "network policy update: no desired-state row; no-op success"
            );
            return self.mark_network_policy_succeeded(operation_id).await;
        };
        if desired_status.as_deref() == Some("Deleting") {
            info!(
                operation_id = operation_id,
                network_id = network_id,
                "network policy update: network is Deleting; no-op success"
            );
            return self.mark_network_policy_succeeded(operation_id).await;
        }
        // DP4 (ruled 2026-10-08, #355 PR 3): `[]` — and a never-set
        // ruleset — mean "no user rules", and the boundary is the
        // shared BASELINE (DHCP UDP 67/68, DNS UDP/TCP 53, conntrack
        // from the engine) on top of default-deny. This replaces the
        // #360 workaround (a semantically empty ruleset was never
        // dispatched, because nwd's engine engages default-deny with
        // zero allows and would cut the network's guests off): the
        // baseline keeps DHCP/DNS alive inside the boundary, so empty
        // dispatches instead of skipping. The agent's carrier handler
        // resolves the same baseline belt-and-suspenders.
        let policy_json = match firewall_rules_json {
            Some(p) if !chv_common::firewall_ruleset_is_empty(&p) => p,
            _ => chv_common::firewall::baseline_policy_json(),
        };

        // DP2 target set: distinct nodes with at least one NIC of a
        // live (non-Deleting) VM on the network. Tombstone-aware so a
        // policy update racing a VM delete does not dispatch to a node
        // about to tear the topology down.
        let target_nodes: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT vds.target_node_id \
             FROM vm_nic_desired_state n \
             JOIN vm_desired_state vds ON vds.vm_id = n.vm_id \
             JOIN nodes tn ON tn.node_id = vds.target_node_id \
             WHERE n.network_id = ? AND vds.target_node_id IS NOT NULL \
               AND COALESCE(vds.desired_status, '') != 'Deleting' \
               AND tn.removed_at IS NULL",
        )
        .bind(network_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to resolve network policy target nodes for {network_id}: {e}"),
        })?;
        if target_nodes.is_empty() {
            info!(
                operation_id = operation_id,
                network_id = network_id,
                "network policy update: no attached VMs; no-op success (applies at first attach)"
            );
            return self.mark_network_policy_succeeded(operation_id).await;
        }

        let mut failures: Vec<String> = Vec::new();
        let mut applied: Vec<String> = Vec::new();
        // #378 §7 fast-fail, network-policy leg: whether every
        // per-node failure was an `Unimplemented` refusal.
        let mut all_refusals = true;
        for node_id in &target_nodes {
            let dispatch = async {
                let node_repo = NodeRepository::new(self.pool.clone());
                let resolved =
                    resolve_node_endpoint(&node_repo, &self.agent_transport, node_id).await?;
                let mut client = self
                    .node_client_pool
                    .get_or_connect(node_id, &resolved)
                    .await?;
                client
                    .apply_network_policy(
                        node_id,
                        network_id,
                        &desired_generation.to_string(),
                        policy_json.as_bytes(),
                        operation_id,
                        Some("orchestrator"),
                    )
                    .await?;
                Ok::<(), ChvError>(())
            };
            match dispatch.await {
                Ok(()) => {
                    applied.push(node_id.clone());
                    info!(
                        operation_id = operation_id,
                        network_id = network_id,
                        node_id = %node_id,
                        "network policy dispatched to node"
                    );
                }
                Err(e) => {
                    warn!(
                        operation_id = operation_id,
                        network_id = network_id,
                        node_id = %node_id,
                        error = %e,
                        "failed to dispatch network policy to node"
                    );
                    if !matches!(e, ChvError::Unimplemented { .. }) {
                        all_refusals = false;
                    }
                    failures.push(format!("{node_id}: {e}"));
                }
            }
        }

        if !failures.is_empty() {
            // The UpdateOverlay roll-up discipline verbatim: an
            // all-refusals fan-out preserves the refusal identity so
            // the tick's Unimplemented bypass fast-fails the operation
            // terminal with the cause-naming code (the terminal row is
            // written HERE — the bypass never reaches mark_for_retry);
            // mixed failures keep the Internal aggregation and stay on
            // the shared retry curve. The #502 partial-success shape
            // names both sets.
            if all_refusals {
                let applied_summary = if applied.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; applied on {} node(s): {}",
                        applied.len(),
                        applied.join(", ")
                    )
                };
                let reason = format!(
                    "network policy update for {network_id} refused by all {} failing node(s): {}{}",
                    failures.len(),
                    failures.join("; "),
                    applied_summary,
                );
                self.operation_repo
                    .update_status(&OperationStatusUpdateInput {
                        operation_id: OperationId::new(operation_id.to_string()).map_err(|e| {
                            ChvError::Internal {
                                reason: format!("invalid operation_id: {e}"),
                            }
                        })?,
                        status: OperationStatus::Failed,
                        error_code: Some(UNSUPPORTED_BY_AGENT_ERROR_CODE.into()),
                        error_message: Some(reason.clone()),
                        observed_generation: None,
                        updated_by: Some("orchestrator".into()),
                        updated_unix_ms: now_unix_ms(),
                    })
                    .await
                    .map_err(|e2| ChvError::Internal {
                        reason: format!("network policy refused and status update failed: {e2}"),
                    })?;
                return Err(ChvError::Unimplemented { reason });
            }
            return Err(ChvError::Internal {
                reason: format!(
                    "network policy update for {network_id} failed on {} node(s): {}",
                    failures.len(),
                    failures.join("; ")
                ),
            });
        }

        let nodes: Vec<&str> = target_nodes.iter().map(String::as_str).collect();
        info!(
            operation_id = operation_id,
            network_id = network_id,
            nodes = %nodes.join(","),
            "network policy dispatched to all nodes with attached VMs"
        );
        self.mark_network_policy_succeeded(operation_id).await
    }

    /// The success terminal write shared by the #355 network policy
    /// dispatch paths (`dispatch_update_network_policy`). Carries no
    /// `error_message` by design — the #502 convention: a successful
    /// terminal write clears the error fields, so a mid-retry failure
    /// message never survives a success. The no-op REASON (empty
    /// ruleset, no attached VMs, missing/Deleting NDS row) is
    /// info-logged at each call site with the operation id.
    async fn mark_network_policy_succeeded(&self, operation_id: &str) -> Result<(), ChvError> {
        self.operation_repo
            .update_status(&OperationStatusUpdateInput {
                operation_id: OperationId::new(operation_id.to_string()).map_err(|e| {
                    ChvError::Internal {
                        reason: format!("invalid operation_id: {e}"),
                    }
                })?,
                status: OperationStatus::Succeeded,
                error_code: None,
                error_message: None,
                observed_generation: None,
                updated_by: Some("orchestrator".into()),
                updated_unix_ms: now_unix_ms(),
            })
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to mark UpdateNetworkPolicy operation terminal: {e}"),
            })?;
        Ok(())
    }

    fn requires_schedulable_node(operation_type: &str) -> bool {
        matches!(
            operation_type,
            // #513 PR 1: a standalone volume create places new storage
            // on the node — the same placement discipline as a VM
            // create (the design's DP3 rationale: silent storage
            // placement is worse than silent VM placement).
            "create" | "CreateVm" | "CreateVolume" | "MigrateVm" | "ResizeVm"
        )
    }

    async fn node_is_removed(&self, node_id: &str) -> Result<bool, ChvError> {
        let removed_at = sqlx::query_scalar::<_, Option<String>>(
            "SELECT removed_at FROM nodes WHERE node_id = ?",
        )
        .bind(node_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to check node tombstone: {e}"),
        })?;
        Ok(matches!(removed_at, Some(Some(_))))
    }

    async fn require_node_schedulable(&self, node_id: &str) -> Result<(), ChvError> {
        // One predicate for every surface: the same lifecycle, pause, D-CL3
        // heartbeat timeline, inventory freshness, and derived health the
        // placement path and the metrics emitter enforce. Divergence here was
        // the E06 review finding: a node could be "schedulable" in the
        // orchestrator while the scrape said `suspect`.
        let row = sqlx::query_as::<
            _,
            (
                String,
                String,
                Option<String>,
                Option<i64>,
                Option<i64>,
                i64,
                i64,
            ),
        >(
            r#"
            SELECT
                COALESCE(NULLIF(nos.observed_state, ''), 'Unknown') AS state,
                COALESCE(NULLIF(nds.desired_state, ''), 'TenantReady') AS desired_state,
                nos.health_status,
                CASE
                    WHEN nos.last_seen_at IS NULL OR nos.last_seen_at = '' THEN NULL
                    ELSE MAX(0, (CAST((julianday('now') - julianday(nos.last_seen_at)) * 86400000 AS INTEGER) + 999) / 1000)
                END AS evidence_age_seconds,
                CASE
                    WHEN ni.last_reported_at IS NULL OR ni.last_reported_at = '' THEN NULL
                    ELSE MAX(0, (CAST((julianday('now') - julianday(ni.last_reported_at)) * 86400000 AS INTEGER) + 999) / 1000)
                END AS inventory_age_seconds,
                COALESCE(nds.scheduling_paused, 0) AS scheduling_paused,
                CASE WHEN nos.node_id IS NULL THEN 0 ELSE 1 END AS has_observation
            FROM nodes n
            LEFT JOIN node_observed_state nos ON nos.node_id = n.node_id
            LEFT JOIN node_inventory ni ON ni.node_id = n.node_id
            LEFT JOIN node_desired_state nds ON nds.node_id = n.node_id
            WHERE n.node_id = ? AND n.removed_at IS NULL
            "#,
        )
        .bind(node_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to check node schedulability for {}: {e}", node_id),
        })?
        .ok_or_else(|| ChvError::InvalidArgument {
            field: "node_id".to_string(),
            reason: format!("node {} is not enrolled", node_id),
        })?;

        let (
            state,
            desired_state,
            health_status,
            evidence_age,
            inventory_age,
            paused,
            has_observation,
        ) = row;
        let has_observation = has_observation != 0;
        let health = chv_controlplane_types::cluster::derive_node_health(
            has_observation,
            &state,
            health_status.as_deref(),
            evidence_age,
            inventory_age,
        );
        let paused = paused != 0;

        if chv_controlplane_types::cluster::node_is_schedulable(
            &state,
            Some(&desired_state),
            health,
            evidence_age,
            inventory_age,
            paused,
        ) {
            return Ok(());
        }

        let reason = if !has_observation {
            format!(
                "node {} has no observed state, cannot accept placements",
                node_id
            )
        } else if desired_state != "TenantReady" {
            format!(
                "node {} has desired state '{}', must be TenantReady for placement",
                node_id, desired_state
            )
        } else if state != "TenantReady" {
            format!(
                "node {} is in state '{}', must be TenantReady for placement",
                node_id, state
            )
        } else if paused {
            format!("node {} has scheduling paused", node_id)
        } else if evidence_age.is_none_or(|age| {
            age > chv_controlplane_types::cluster::HEARTBEAT_SUSPECT_AFTER_SECONDS
        }) {
            format!(
                "node {} has no fresh heartbeat evidence (health '{}'), cannot accept placements",
                node_id, health
            )
        } else if inventory_age
            .is_none_or(|age| age > chv_controlplane_types::cluster::INVENTORY_STALE_AFTER_SECONDS)
        {
            format!(
                "node {} has stale or missing inventory, cannot accept placements",
                node_id
            )
        } else {
            format!(
                "node {} is not healthy ('{}'), cannot accept placements",
                node_id, health
            )
        };
        Err(ChvError::InvalidArgument {
            field: "node_id".to_string(),
            reason,
        })
    }

    /// Build the agent-compatible VmSpec JSON from control-plane DB records.
    pub(crate) async fn build_agent_vm_spec(&self, vm_id: &str) -> Result<String, ChvError> {
        self.build_agent_vm_spec_inner(vm_id, None, false).await
    }

    /// E09: build the destination's **standby** spec.
    ///
    /// Identical to the ordinary create spec except that the `nfs` export
    /// identity comes from `destination_node_id` (placement has not moved
    /// yet) and every disk carries `lease_purpose = "handoff_prepare"`, so
    /// the agent opens a non-writable `E+1` ticket instead of taking the
    /// source's write lease. `desired_state` stays the VM's configured value;
    /// the agent's prepared-hint gate keeps the standby unbooted until the
    /// control plane activates the handoff.
    pub(crate) async fn build_destination_standby_spec(
        &self,
        vm_id: &str,
        destination_node_id: &str,
    ) -> Result<String, ChvError> {
        self.build_agent_vm_spec_inner(vm_id, Some(destination_node_id), true)
            .await
    }

    async fn build_agent_vm_spec_inner(
        &self,
        vm_id: &str,
        nfs_node_override: Option<&str>,
        standby: bool,
    ) -> Result<String, ChvError> {
        let vm_row = sqlx::query_as::<_, VmDesiredStateRow>(
            r#"
            SELECT
                v.display_name,
                vds.cpu_count,
                vds.memory_bytes,
                vds.image_ref,
                vds.desired_power_state,
                vds.cloud_init_userdata,
                vds.vsock_enabled,
                vds.target_node_id,
                v.hv_cpu_nested,
                v.hv_cpu_amx,
                v.hv_cpu_kvm_hyperv,
                v.hv_memory_mergeable,
                v.hv_memory_hugepages,
                v.hv_memory_shared,
                v.hv_memory_prefault,
                v.hv_iommu,
                v.hv_rng_src,
                v.hv_watchdog,
                v.hv_landlock_enable,
                v.hv_serial_mode,
                v.hv_console_mode,
                v.hv_pvpanic,
                v.hv_tpm_type,
                v.hv_tpm_socket_path
            FROM vms v
            JOIN vm_desired_state vds ON v.vm_id = vds.vm_id
            WHERE v.vm_id = ?
            "#,
        )
        .bind(vm_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to query vm desired state: {e}"),
        })?
        .ok_or_else(|| ChvError::NotFound {
            resource: "vm_desired_state".to_string(),
            id: vm_id.to_string(),
        })?;

        let global = HypervisorSettingsRepository::new(self.pool.clone())
            .get_settings()
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(vm_id = %vm_id, error = %e, "failed to fetch hypervisor_settings, using defaults");
                HypervisorSettingsRow {
                    id: 1,
                    cpu_nested: chv_common::hypervisor::DEFAULT_CPU_NESTED,
                    cpu_amx: chv_common::hypervisor::DEFAULT_CPU_AMX,
                    cpu_kvm_hyperv: chv_common::hypervisor::DEFAULT_CPU_KVM_HYPERV,
                    memory_mergeable: chv_common::hypervisor::DEFAULT_MEMORY_MERGEABLE,
                    memory_hugepages: chv_common::hypervisor::DEFAULT_MEMORY_HUGEPAGES,
                    memory_shared: chv_common::hypervisor::DEFAULT_MEMORY_SHARED,
                    memory_prefault: chv_common::hypervisor::DEFAULT_MEMORY_PREFAULT,
                    iommu: chv_common::hypervisor::DEFAULT_IOMMU,
                    rng_src: chv_common::hypervisor::DEFAULT_RNG_SRC.to_string(),
                    watchdog: chv_common::hypervisor::DEFAULT_WATCHDOG,
                    landlock_enable: chv_common::hypervisor::DEFAULT_LANDLOCK_ENABLE,
                    serial_mode: chv_common::hypervisor::DEFAULT_SERIAL_MODE.to_string(),
                    console_mode: chv_common::hypervisor::DEFAULT_CONSOLE_MODE.to_string(),
                    pvpanic: chv_common::hypervisor::DEFAULT_PVPANIC,
                    tpm_type: chv_common::hypervisor::DEFAULT_TPM_TYPE.map(|s| s.to_string()),
                    tpm_socket_path: chv_common::hypervisor::DEFAULT_TPM_SOCKET_PATH.map(|s| s.to_string()),
                    profile_id: None,
                    updated_at: String::new(),
                }
            });

        let volume_rows = sqlx::query_as::<_, VolumeDesiredStateRow>(
            r#"
            SELECT
                vds.volume_id,
                vds.read_only,
                v.capacity_bytes,
                v.storage_class,
                v.image_type,
                v.migratable
            FROM volume_desired_state vds
            JOIN volumes v ON v.volume_id = vds.volume_id
            WHERE vds.attached_vm_id = ?
            ORDER BY vds.volume_id
            "#,
        )
        .bind(vm_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to query volume desired state: {e}"),
        })?;

        // E07.2d defence in depth (ADR-031 §3): a migratable volume MUST be
        // raw — two hosts cannot share a qcow2 image, and Cloud Hypervisor's
        // `direct` on qcow2 is invalid. The BFF refuses the pair at accept
        // (E07.2b-2a); this catches a hand-edited row BEFORE any agent call.
        // It runs before the nfs facts fetch: the pair is permanently wrong,
        // so a stale-facts retry code must not mask it.
        for v in &volume_rows {
            if v.migratable && v.image_type != "raw" {
                return Err(ChvError::InvalidArgument {
                    field: "image_type".to_string(),
                    reason: format!(
                        "NFS_WRONG_IMAGE_TYPE: volume {} is migratable but has image_type \
                         '{}'; a migratable volume must be raw",
                        v.volume_id, v.image_type
                    ),
                });
            }
        }

        // E07.3 defence in depth: v1 has no shared read-only `nfs` mode.
        // A reader cannot be given a separate (non-write) authority, so
        // honouring `read_only` would either take the writer's lease
        // (`NFS_LEASE_HELD` for the real writer) or fake authority. The
        // combination is permanently wrong, like the qcow2 pair above, so
        // refuse it before the nfs facts fetch and any agent call.
        for v in &volume_rows {
            if v.read_only.unwrap_or(false) && v.storage_class.as_deref() == Some("nfs") {
                return Err(ChvError::InvalidArgument {
                    field: "read_only".to_string(),
                    reason: format!(
                        "NFS_READ_ONLY_UNSUPPORTED: volume {} is read_only and class nfs; \
                         v1 does not support shared read-only nfs disks",
                        v.volume_id
                    ),
                });
            }
        }

        let nic_rows = sqlx::query_as::<_, VmNicRow>(
            r#"
            SELECT
                network_id,
                mac_address,
                ip_address
            FROM vm_nic_desired_state
            WHERE vm_id = ?
            ORDER BY nic_id
            "#,
        )
        .bind(vm_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to query vm nic desired state: {e}"),
        })?;

        let kernel_path = if let Some(ref image_ref) = vm_row.image_ref {
            self.resolve_kernel_path(image_ref)?
        } else {
            self.kernel_path.clone()
        };

        // E07.2b: an `nfs` disk's export identity comes from the target
        // node's FRESH facts, re-checked at dispatch (the accept-time gate
        // may be minutes old). A missing/stale/ineligible report fails the
        // operation with the gate's code — never a silent local downgrade.
        let needs_nfs = volume_rows
            .iter()
            .any(|v| v.storage_class.as_deref() == Some("nfs"));
        let nfs_record = if needs_nfs {
            let node_id = nfs_node_override
                .or(vm_row.target_node_id.as_deref())
                .ok_or_else(|| ChvError::InvalidArgument {
                    field: "nfs".to_string(),
                    reason: format!("vm {vm_id} has an nfs disk but no target node"),
                })?;
            let node = NodeId::new(node_id).map_err(|e| ChvError::Internal {
                reason: format!("invalid target node id '{node_id}': {e}"),
            })?;
            let node_repo = NodeRepository::new(self.pool.clone());
            if let Some(reason) = node_repo
                .node_nfs_placement_rejection(&node, "vm dispatch")
                .await
                .map_err(|e| ChvError::Internal {
                    reason: format!("failed to check nfs facts for node {node_id}: {e}"),
                })?
            {
                if reason.trim_start().starts_with("NFS_UID_MISMATCH:") {
                    return Err(ChvError::AccessDenied {
                        resource: format!("nfs export for node {node_id}"),
                        reason,
                    });
                }
                return Err(ChvError::InvalidArgument {
                    field: "nfs".to_string(),
                    reason,
                });
            }
            Some(
                NfsMountRepository::new(self.pool.clone())
                    .get(&node)
                    .await
                    .map_err(|e| ChvError::Internal {
                        reason: format!("failed to read nfs facts for node {node_id}: {e}"),
                    })?
                    .ok_or_else(|| ChvError::InvalidArgument {
                        field: "nfs".to_string(),
                        reason: format!(
                            "NFS_FACTS_STALE: node {node_id} has no NFS mount report for vm dispatch"
                        ),
                    })?,
            )
        } else {
            None
        };

        if standby
            && volume_rows
                .iter()
                .any(|v| v.storage_class.as_deref() != Some("nfs"))
        {
            return Err(ChvError::InvalidArgument {
                field: "standby".to_string(),
                reason: format!(
                    "MIGRATION_UNSUPPORTED_LOCAL_STORAGE: vm {vm_id} has a non-nfs disk; a \
                     standby handoff create is only valid for shared-storage migration"
                ),
            });
        }

        let disks: Vec<AgentDiskSpec> = volume_rows
            .into_iter()
            .map(|v| {
                let is_nfs = v.storage_class.as_deref() == Some("nfs");
                // #984: declare the format for a non-nfs qcow2 volume. The
                // nfs block below already carries its own, and a
                // raw/undeclared row keeps the pre-#984 wire bytes.
                let image_type = crate::node_client::declared_spec_image_type(
                    v.storage_class.as_deref(),
                    Some(v.image_type.as_str()),
                )
                .map(str::to_string);
                let nfs = if is_nfs {
                    nfs_record.as_ref().map(|record| AgentNfsSpec {
                        mount_path: record.mount_path.clone(),
                        fsid: record.fsid.clone(),
                        image_type: v.image_type.clone(),
                        migratable: v.migratable,
                    })
                } else {
                    None
                };
                AgentDiskSpec {
                    volume_id: v.volume_id,
                    read_only: v.read_only.unwrap_or(false),
                    size_bytes: v.capacity_bytes.and_then(|b| {
                        if b > 0 {
                            Some(b as u64)
                        } else {
                            None
                        }
                    }),
                    // #379 PR 2 (A5): the volume's stord backend class
                    // leaves the store — NULL stays absent on the wire
                    // (the agent's "local" default, PR 1's A6 seam);
                    // "local" is never materialized into the spec.
                    backend_class: v.storage_class,
                    image_type,
                    nfs,
                    // E07.2d: O_DIRECT only for a migratable nfs disk;
                    // every other disk omits the key entirely (the
                    // agent's buffered default).
                    direct: if is_nfs && v.migratable {
                        Some(true)
                    } else {
                        None
                    },
                    // E09: only the migration-destination standby create
                    // presents prepared tickets. Every other create keeps
                    // the pre-E09 wire shape (absent = write lease).
                    lease_purpose: (standby && is_nfs).then(|| "handoff_prepare".to_string()),
                }
            })
            .collect();

        let mut network_configs: std::collections::HashMap<String, NetworkNicConfig> =
            std::collections::HashMap::new();
        let unique_network_ids: Vec<&str> = nic_rows
            .iter()
            .map(|n| n.network_id.as_str())
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();
        if !unique_network_ids.is_empty() {
            let placeholders = unique_network_ids
                .iter()
                .map(|_| "?")
                .collect::<Vec<_>>()
                .join(",");
            let query_str = format!(
                "SELECT nds.network_id, nds.cidr, nds.gateway, nds.firewall_rules_json, \
                 n.vlan_id, n.uplink_iface, n.l2_segment_id, n.mtu, n.dhcp_mode, \
                 n.migratable, n.role \
                 FROM network_desired_state nds \
                 LEFT JOIN networks n ON n.network_id = nds.network_id \
                 WHERE nds.network_id IN ({})",
                placeholders
            );
            let mut query = sqlx::query_as::<_, NetworkDesiredStateWithIdRow>(sqlx::AssertSqlSafe(
                query_str.as_str(),
            ));
            for id in &unique_network_ids {
                query = query.bind(id);
            }
            let net_rows = query
                .fetch_all(&self.pool)
                .await
                .map_err(|e| ChvError::Internal {
                    reason: format!("failed to query network desired states: {e}"),
                })?;
            for nr in net_rows {
                // E03: the proto/agent default for DHCP depends on whether an
                // L2 identity is present (`external` for access mode, `chv`
                // for the historical bridge topology). An explicit `chv` on a
                // host-local VLAN must therefore be carried, not elided as if
                // it were the universal default.
                let access_mode = nr.vlan_id.is_some()
                    || nr
                        .uplink_iface
                        .as_deref()
                        .is_some_and(|v| !v.trim().is_empty())
                    || nr
                        .l2_segment_id
                        .as_deref()
                        .is_some_and(|v| !v.trim().is_empty())
                    || nr.migratable.unwrap_or(0) != 0
                    || nr
                        .role
                        .as_deref()
                        .is_some_and(|v| !v.trim().is_empty() && v.trim() != "tenant");
                network_configs.insert(
                    nr.network_id,
                    NetworkNicConfig {
                        cidr: nr.cidr.unwrap_or_default(),
                        gateway: nr.gateway.unwrap_or_default(),
                        // #355 DP4: the snapshot rides the spec AS-IS —
                        // an empty ruleset (`[]` = no user rules) is no
                        // longer filtered out here; the Core executor's
                        // attach path resolves it (and a never-set
                        // snapshot) to the shared BASELINE +
                        // default-deny, so a rule-less network gets a
                        // filtered boundary at materialization instead
                        // of the pre-DP4 unfiltered skip.
                        firewall_policy_json: nr.firewall_rules_json,
                        // E03: only non-default L2 identity is emitted, so
                        // a pre-E03 network's serialized spec stays
                        // byte-identical.
                        vlan_id: nr.vlan_id.map(|v| v as u32),
                        uplink_iface: nr
                            .uplink_iface
                            .and_then(|v| (!v.trim().is_empty()).then_some(v)),
                        l2_segment_id: nr
                            .l2_segment_id
                            .and_then(|v| (!v.trim().is_empty()).then_some(v)),
                        mtu: nr.mtu.and_then(|v| (v != 1500).then_some(v as u32)),
                        dhcp_mode: if access_mode {
                            nr.dhcp_mode
                        } else {
                            nr.dhcp_mode.filter(|v| v != "chv")
                        },
                        migratable: nr.migratable.unwrap_or(0) != 0,
                        role: nr.role.filter(|v| v != "tenant"),
                    },
                );
            }
        }

        let nics: Vec<AgentNicSpec> = nic_rows
            .into_iter()
            .map(|n| {
                let network = network_configs
                    .get(&n.network_id)
                    .cloned()
                    .unwrap_or_default();
                AgentNicSpec {
                    network_id: n.network_id,
                    mac_address: n.mac_address.unwrap_or_default(),
                    ip_address: n.ip_address.unwrap_or_default(),
                    cidr: network.cidr,
                    gateway: network.gateway,
                    firewall_policy_json: network.firewall_policy_json,
                    vlan_id: network.vlan_id,
                    uplink_iface: network.uplink_iface,
                    l2_segment_id: network.l2_segment_id,
                    mtu: network.mtu,
                    dhcp_mode: network.dhcp_mode,
                    migratable: network.migratable.then_some(true),
                    role: network.role,
                }
            })
            .collect();

        let desired_state = vm_row
            .desired_power_state
            .unwrap_or_else(|| "Running".to_string());

        let overrides = HypervisorOverrides {
            cpu_nested: Some(vm_row.hv_cpu_nested.unwrap_or(global.cpu_nested)),
            cpu_amx: Some(vm_row.hv_cpu_amx.unwrap_or(global.cpu_amx)),
            cpu_kvm_hyperv: Some(vm_row.hv_cpu_kvm_hyperv.unwrap_or(global.cpu_kvm_hyperv)),
            memory_mergeable: Some(
                vm_row
                    .hv_memory_mergeable
                    .unwrap_or(global.memory_mergeable),
            ),
            memory_hugepages: Some(
                vm_row
                    .hv_memory_hugepages
                    .unwrap_or(global.memory_hugepages),
            ),
            memory_shared: Some(vm_row.hv_memory_shared.unwrap_or(global.memory_shared)),
            memory_prefault: Some(vm_row.hv_memory_prefault.unwrap_or(global.memory_prefault)),
            iommu: Some(vm_row.hv_iommu.unwrap_or(global.iommu)),
            rng_src: Some(vm_row.hv_rng_src.unwrap_or_else(|| global.rng_src.clone())),
            watchdog: Some(vm_row.hv_watchdog.unwrap_or(global.watchdog)),
            landlock_enable: Some(vm_row.hv_landlock_enable.unwrap_or(global.landlock_enable)),
            // E09 standby: the destination's pre-created VMM must not bind
            // the serial unix socket. Cloud Hypervisor's receive path
            // creates the console devices for the *incoming* config before
            // dropping the ones it already holds, so a standby listener on
            // the same path makes `UnixListener::bind` fail with
            // EADDRINUSE and aborts the migration at the Config step
            // (observed in the lab: "Failed to receive migratable
            // component snapshot"). The source config carried by the
            // migration recreates the Socket serial device on the
            // destination.
            serial_mode: Some(if standby {
                "Off".to_string()
            } else {
                vm_row
                    .hv_serial_mode
                    .unwrap_or_else(|| global.serial_mode.clone())
            }),
            console_mode: Some(
                vm_row
                    .hv_console_mode
                    .unwrap_or_else(|| global.console_mode.clone()),
            ),
            pvpanic: Some(vm_row.hv_pvpanic.unwrap_or(global.pvpanic)),
            tpm_type: vm_row
                .hv_tpm_type
                .clone()
                .or_else(|| global.tpm_type.clone())
                .or_else(|| chv_common::hypervisor::DEFAULT_TPM_TYPE.map(|s| s.to_string())),
            tpm_socket_path: vm_row
                .hv_tpm_socket_path
                .clone()
                .or_else(|| global.tpm_socket_path.clone())
                .or_else(|| chv_common::hypervisor::DEFAULT_TPM_SOCKET_PATH.map(|s| s.to_string())),
        };

        if let Err(e) = validate_merged_overrides(&overrides) {
            return Err(ChvError::InvalidArgument {
                field: "hypervisor_overrides".to_string(),
                reason: e,
            });
        }

        // Validate disk seed image path exists before dispatching to agent.
        //
        // That stat is only meaningful when the control plane shares a
        // filesystem with the target agent (all-in-one). Under
        // `deployment.topology = multi-host` the image may exist only on the
        // target node, so a local `stat` would reject a valid placement. The
        // agent-side reconciler already checks the seed and retries with
        // backoff; do not pre-empt it with a control-plane filesystem probe.
        let disk_seed_path = self.resolve_disk_seed_path(vm_row.image_ref.as_deref());
        let disk_seed_path = match disk_seed_path {
            Some(Err(error)) => return Err(error),
            Some(Ok(path)) => Some(path),
            None => None,
        };
        if !self.agent_transport.require_tcp {
            if let Some(ref seed_path) = disk_seed_path {
                let path = std::path::Path::new(seed_path);
                if !path.exists() {
                    return Err(ChvError::InvalidArgument {
                        field: "image_ref".to_string(),
                        reason: format!(
                            "image file not found at resolved path: {}. Import the image first.",
                            seed_path
                        ),
                    });
                }
            }
        } else if let Some(ref seed_path) = disk_seed_path {
            debug!(
                image_ref = ?vm_row.image_ref,
                resolved_path = %seed_path,
                "multi-host dispatch: skipping local disk-seed existence check; the agent \
                 validates and retries the seed on its own filesystem"
            );
        }

        let spec = AgentVmSpec {
            name: vm_row.display_name.unwrap_or_else(|| vm_id.to_string()),
            cpus: vm_row.cpu_count.unwrap_or(1) as u32,
            memory_bytes: vm_row.memory_bytes.unwrap_or(512 * 1024 * 1024) as u64,
            kernel_path,
            firmware_path: Some(self.firmware_path.clone()),
            disk_seed_path,
            disks,
            nics,
            desired_state,
            cloud_init_userdata: vm_row.cloud_init_userdata,
            hypervisor_overrides: Some(overrides),
            // G5 vsock opt-in: emitted ONLY when the VM was created with
            // it — every other VM's spec JSON stays byte-shaped like a
            // pre-G5 one (the agent's serde-tolerant parser treats
            // absence as the opt-out). The spec carries the marker only;
            // the node authority allocates the CID and socket path.
            vsock: vm_row
                .vsock_enabled
                .unwrap_or(false)
                .then_some(AgentVsockSpec { enabled: true }),
        };

        serde_json::to_string(&spec).map_err(|e| ChvError::Internal {
            reason: format!("failed to serialize agent vm spec: {e}"),
        })
    }

    fn resolve_kernel_path(&self, image_ref: &str) -> Result<String, ChvError> {
        // For the first VM milestone, use a simple config-based mapping.
        // In production this would query an image registry.
        // If image_ref looks like a disk image path (absolute path or file:// URI),
        // use the default kernel path instead.
        if image_ref == "default"
            || image_ref.is_empty()
            || image_ref.starts_with('/')
            || image_ref.starts_with("file://")
        {
            return Ok(self.kernel_path.clone());
        }
        // A relative image_ref becomes a single path component under the
        // kernels root: reject anything that could escape it (a ".."
        // component in image_ref is an API-client-supplied path traversal,
        // not an image name). `is_safe_path_component` (not the stricter
        // `is_safe_id`) so tag-style names accepted before this boundary
        // check existed — e.g. `image:latest` — keep working.
        if !chv_common::is_safe_path_component(image_ref) {
            return Err(ChvError::InvalidArgument {
                field: "image_ref".to_string(),
                reason: format!(
                    "'{image_ref}' is not a safe image name (must be a single path component)"
                ),
            });
        }
        Ok(format!("/var/lib/chv/kernels/{image_ref}"))
    }

    fn resolve_disk_seed_path(&self, image_ref: Option<&str>) -> Option<Result<String, ChvError>> {
        let image_ref = image_ref?.trim();
        if image_ref.is_empty() || image_ref == "default" {
            return None;
        }
        // Absolute and file:// paths are the operator escape hatch and pass
        // through verbatim; the node-side stord allowlist constrains what
        // the agent will actually open. A RELATIVE image_ref is joined under
        // the images root and must be a single safe component.
        if let Some(path) = image_ref.strip_prefix("file://") {
            return Some(Ok(path.to_string()));
        }
        if image_ref.starts_with('/') {
            return Some(Ok(image_ref.to_string()));
        }
        if !chv_common::is_safe_path_component(image_ref) {
            return Some(Err(ChvError::InvalidArgument {
                field: "image_ref".to_string(),
                reason: format!(
                    "'{image_ref}' is not a safe image name (must be a single path component)"
                ),
            }));
        }
        Some(Ok(format!("/var/lib/chv/images/{image_ref}")))
    }
}

fn validate_merged_overrides(overrides: &HypervisorOverrides) -> Result<(), String> {
    if overrides.iommu == Some(true) && overrides.memory_shared != Some(true) {
        return Err("iommu=true requires memory_shared=true".to_string());
    }
    Ok(())
}

#[derive(Clone, sqlx::FromRow)]
struct AcceptedOperationRow {
    operation_id: String,
    /// #935: the last `:`-separated segment is the accept discriminator. A
    /// genuine pre-fix `ResizeVolume`/`RebootVm`/`CoredumpVm` row kept its
    /// dispatch parameter only here (`correlation_id` was NULL), so the claim
    /// selects it to recover the payload without depending on a replay.
    idempotency_key: String,
    operation_type: String,
    #[allow(dead_code)]
    resource_kind: String,
    resource_id: String,
    desired_generation: Option<i64>,
    /// E07 / contract §4 rule 10: the caller-supplied generation the
    /// DeleteVolume caller expected at accept (NULL for other operations).
    expected_generation: Option<i64>,
    node_id: Option<String>,
    correlation_id: Option<String>,
    /// #379 PR 2 (A8): the volume's storage class, resolved in the same
    /// claim statement for Volume-kind rows (NULL for other kinds and for
    /// class-less volumes) so the AttachVolume dispatch can carry it in
    /// `volume_spec_json` without a follow-up query.
    volume_storage_class: Option<String>,
    /// #513 PR 1 (DP2): the volume's capacity, resolved in the same
    /// claim statement for Volume-kind rows (NULL when the resource is
    /// not a volume row) so the CreateVolume dispatch can carry the
    /// provisioning size in `volume_spec_json` without a follow-up
    /// query — the same single-round-trip discipline as the class.
    volume_capacity_bytes: Option<i64>,
    /// E07.2b: the volume's image format and migratability, resolved in
    /// the same claim statement so the standalone `CreateVolume` dispatch
    /// can shape the agent's `nfs` block without a follow-up query.
    volume_image_type: Option<String>,
    volume_migratable: Option<bool>,
    /// #533: the volume's kind, resolved in the same claim statement
    /// for Volume-kind rows (NULL for other kinds and for every
    /// embedded/boot/pre-#513 volume) so the AttachVolume dispatch can
    /// shape a standalone (`volume_kind = 'data'`) volume's open
    /// locator as the #513 create carrier's — the same
    /// single-round-trip discipline as the class and capacity.
    volume_kind: Option<String>,
}

/// Derive the desired-topology revert for a terminal Attach/Detach failure
/// (review major 4).
///
/// * `AttachVolume` → restore the `prev=` segment captured at accept: the
///   attachment A that attaching B optimistically cleared (or no attachment
///   when A was unattached). Rows accepted before `prev=` existed fall back to
///   `NULL`, matching the pre-fix behavior.
/// * `DetachVolume` → restore the `vm=` segment: the runtime still holds the
///   attachment because the agent removes/closes it only on success.
///
/// Returns `None` for other operation kinds or when the row carries no usable
/// desired generation or correlation.
fn volume_topology_revert(
    row: &AcceptedOperationRow,
) -> Option<chv_controlplane_store::VolumeTopologyRevert<'_>> {
    let desired_generation = row.desired_generation?;
    let attached_vm_id = chv_controlplane_store::volume_topology_revert_target(
        &row.operation_type,
        row.correlation_id.as_deref(),
    )?;
    Some(chv_controlplane_store::VolumeTopologyRevert {
        volume_id: row.resource_id.as_str(),
        desired_generation,
        attached_vm_id,
    })
}

/// #368 P2 selection: one VM whose desired state still demands it, whose
/// agent-reported state says the create terminally failed, and that has
/// no incomplete create-family operation in flight.
#[derive(sqlx::FromRow)]
struct FailedCreateRedriveRow {
    vm_id: String,
    target_node_id: String,
    /// The generation the ORIGINAL create operation dispatched at (the
    /// re-drive must re-issue the same generation-1 task shape).
    create_generation: Option<i64>,
    /// The exact original create operation row (#1015). The #969 correction
    /// uses this identity instead of re-deriving it, so it can only ever
    /// rewrite the row the pass selected.
    create_operation_id: Option<String>,
    /// How many `RecreateVm` operations this VM has already been issued.
    redrive_count: i64,
    /// `updated_at` of the most recent re-drive (backoff anchor).
    last_redrive_at: Option<String>,
    /// The agent-reported Core failure code (#368 P1).
    reported_error: Option<String>,
}

#[derive(sqlx::FromRow)]
struct VmDesiredStateRow {
    display_name: Option<String>,
    cpu_count: Option<i32>,
    memory_bytes: Option<i64>,
    image_ref: Option<String>,
    desired_power_state: Option<String>,
    cloud_init_userdata: Option<String>,
    /// G5 vsock device opt-in (NOT NULL, 0 = off, from 0062).
    vsock_enabled: Option<bool>,
    /// E07.2b: the node the VM is placed on — the node whose fresh `nfs`
    /// facts shape every `nfs` disk's export identity.
    target_node_id: Option<String>,
    hv_cpu_nested: Option<bool>,
    hv_cpu_amx: Option<bool>,
    hv_cpu_kvm_hyperv: Option<bool>,
    hv_memory_mergeable: Option<bool>,
    hv_memory_hugepages: Option<bool>,
    hv_memory_shared: Option<bool>,
    hv_memory_prefault: Option<bool>,
    hv_iommu: Option<bool>,
    hv_rng_src: Option<String>,
    hv_watchdog: Option<bool>,
    hv_landlock_enable: Option<bool>,
    hv_serial_mode: Option<String>,
    hv_console_mode: Option<String>,
    hv_pvpanic: Option<bool>,
    hv_tpm_type: Option<String>,
    hv_tpm_socket_path: Option<String>,
}

#[derive(sqlx::FromRow)]
struct VolumeDesiredStateRow {
    volume_id: String,
    read_only: Option<bool>,
    capacity_bytes: Option<i64>,
    /// #379 PR 2 (A5): the volume's storage class (NULL = local).
    storage_class: Option<String>,
    /// E07.2b: the volume's recorded format and migratability (NOT NULL
    /// columns since migration 0081), carried into the agent's `nfs`
    /// block for an `nfs` disk.
    image_type: String,
    migratable: bool,
}

#[derive(sqlx::FromRow)]
struct VmNicRow {
    network_id: String,
    mac_address: Option<String>,
    ip_address: Option<String>,
}

#[derive(sqlx::FromRow)]
struct NetworkDesiredStateWithIdRow {
    network_id: String,
    cidr: Option<String>,
    gateway: Option<String>,
    firewall_rules_json: Option<String>,
    vlan_id: Option<i64>,
    uplink_iface: Option<String>,
    l2_segment_id: Option<String>,
    mtu: Option<i64>,
    dhcp_mode: Option<String>,
    migratable: Option<i64>,
    role: Option<String>,
}

/// The network fields a NIC needs at dispatch time, including the E03
/// access-mode L2 identity from the physical `networks` row.
#[derive(Default, Clone)]
struct NetworkNicConfig {
    cidr: String,
    gateway: String,
    firewall_policy_json: Option<String>,
    vlan_id: Option<u32>,
    uplink_iface: Option<String>,
    l2_segment_id: Option<String>,
    mtu: Option<u32>,
    dhcp_mode: Option<String>,
    migratable: bool,
    role: Option<String>,
}

#[derive(serde::Serialize)]
struct AgentVmSpec {
    name: String,
    cpus: u32,
    memory_bytes: u64,
    kernel_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    firmware_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    disk_seed_path: Option<String>,
    disks: Vec<AgentDiskSpec>,
    nics: Vec<AgentNicSpec>,
    desired_state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    cloud_init_userdata: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hypervisor_overrides: Option<HypervisorOverrides>,
    /// G5 vsock device opt-in — serialized under the key the agent's
    /// `VmSpec` parser reads (`vsock`, PR-7's additive field) and
    /// OMITTED when the VM did not opt in.
    #[serde(skip_serializing_if = "Option::is_none")]
    vsock: Option<AgentVsockSpec>,
}

/// The wire mirror of the agent-side `VsockSpec` opt-in marker.
#[derive(serde::Serialize)]
struct AgentVsockSpec {
    enabled: bool,
}

#[derive(serde::Serialize)]
struct AgentDiskSpec {
    volume_id: String,
    read_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    size_bytes: Option<u64>,
    /// #379 PR 2 (A5): the volume's stord backend class, from
    /// `volumes.storage_class` — serialized under the key the agent's
    /// `DiskSpec` parser reads (`backend_class`, PR 1's A6 field) and
    /// OMITTED when NULL so the agent's `"local"` default applies
    /// (NULL = local end-to-end; the string is never materialized).
    #[serde(skip_serializing_if = "Option::is_none")]
    backend_class: Option<String>,
    /// #984: the declared image format for a non-`nfs` volume
    /// (`volumes.image_type = 'qcow2'`). The `nfs` block below carries its
    /// own `image_type`; a `raw`/undeclared row omits this key so its
    /// serialized bytes stay exactly the pre-#984 shape.
    #[serde(skip_serializing_if = "Option::is_none")]
    image_type: Option<String>,
    /// E07.2b: the operator-validated export identity for an `nfs`-class
    /// disk. Populated ONLY for `nfs`; every other class omits the key, so
    /// its serialized bytes stay exactly the pre-E07 shape. The agent
    /// derives `{mount_path}/{volume_id}.img` and its locator options
    /// from this block.
    #[serde(skip_serializing_if = "Option::is_none")]
    nfs: Option<AgentNfsSpec>,
    /// E07.2d (ADR-031 §3): O_DIRECT for a migratable `nfs` disk.
    /// `Some(true)` iff the volume row is `storage_class = nfs` AND
    /// `migratable = true` (and therefore `image_type = raw`); every other
    /// disk OMITS the key — absence is the documented default and keeps
    /// the pre-E07.2d wire bytes. The CP never sends `Some(false)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    direct: Option<bool>,
    /// E09 (contract §4 rule 3): `"handoff_prepare"` for a migration
    /// destination's standby disks. Omitted everywhere else so the
    /// pre-E09 wire bytes are unchanged (absence means "write").
    #[serde(skip_serializing_if = "Option::is_none")]
    lease_purpose: Option<String>,
}

#[derive(serde::Serialize)]
struct AgentNicSpec {
    network_id: String,
    mac_address: String,
    ip_address: String,
    cidr: String,
    gateway: String,
    /// The network's firewall_rules_json snapshot at dispatch time (#355):
    /// the Core executor applies it at attach time (default-deny + the
    /// operator's rules) so a policy actually materializes on the deployed
    /// path. Only included when the operator stored rules — an empty
    /// ruleset would engage default-deny with no allows and cut the
    /// network's guests off entirely.
    firewall_policy_json: Option<String>,
    /// E03 access-mode identity (ADR-032), omitted for the historical
    /// untagged/CHV-DHCP/tenant topology so pre-E03 specs stay byte-identical.
    #[serde(skip_serializing_if = "Option::is_none")]
    vlan_id: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    uplink_iface: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    l2_segment_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mtu: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dhcp_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    migratable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<String>,
}

fn now_unix_ms() -> i64 {
    chv_common::now_unix_ms()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chv_controlplane_store::test_util::create_test_pool;
    use chv_controlplane_store::{NfsMountInput, NfsMountStatus, NFS_MOUNT_STALE_AFTER_MS};
    use control_plane_node_api::control_plane_node_api as proto;

    /// SQL used by `tick()` to claim Accepted operations and resolve `node_id`
    /// in a single round trip via correlated subqueries in RETURNING.
    /// Kept in sync with the production query in `tick()`.
    const CLAIM_ACCEPTED_SQL: &str = r#"
        UPDATE operations SET status = 'Running', updated_by = 'orchestrator'
        WHERE operation_id IN (
            SELECT o.operation_id
            FROM operations o
            WHERE o.status = 'Accepted'
            ORDER BY o.requested_at ASC
            LIMIT 10
        )
        RETURNING
            operation_id,
            idempotency_key,
            operation_type,
            resource_kind,
            resource_id,
            desired_generation,
            expected_generation,
            correlation_id,
            COALESCE(
                (SELECT target_node_id FROM vm_desired_state WHERE vm_id = operations.resource_id),
                (SELECT node_id FROM volumes WHERE volume_id = operations.resource_id),
                (SELECT node_id FROM networks WHERE network_id = operations.resource_id)
            ) AS node_id,
            (SELECT storage_class FROM volumes WHERE volume_id = operations.resource_id) AS volume_storage_class,
            (SELECT capacity_bytes FROM volumes WHERE volume_id = operations.resource_id) AS volume_capacity_bytes,
            (SELECT image_type FROM volumes WHERE volume_id = operations.resource_id) AS volume_image_type,
            (SELECT migratable FROM volumes WHERE volume_id = operations.resource_id) AS volume_migratable,
            (SELECT volume_kind FROM volumes WHERE volume_id = operations.resource_id) AS volume_kind
    "#;

    async fn seed_node(pool: &StorePool, node_id: &str) {
        sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
            .bind(node_id)
            .bind(format!("host-{node_id}"))
            .bind(format!("Node {node_id}"))
            .execute(pool)
            .await
            .expect("insert node");
    }

    /// #513 PR 1: the CreateVolume dispatch arm joins the placement
    /// discipline (`requires_schedulable_node`), so its tests seed the
    /// TenantReady observed state the VM-create paths' nodes carry. Since E06
    /// the orchestrator enforces the same shared predicate as placement:
    /// fresh heartbeat evidence, fresh inventory, and derived health.
    async fn seed_node_tenant_ready(pool: &StorePool, node_id: &str) {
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
             (node_id, architecture, cpu_count, memory_bytes, last_reported_at) \
             VALUES (?, 'x86_64', 8, 8589934592, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(node_id)
        .execute(pool)
        .await
        .expect("insert node inventory");
    }

    /// Seed the node's `nfs` facts advertised in inventory, with the given
    /// export capacity/availability and validation timestamp (E07.5 tests
    /// vary freshness and free space on the same record).
    async fn seed_nfs_facts(
        pool: &StorePool,
        node_id: &str,
        capacity_bytes: i64,
        available_bytes: i64,
        validated_unix_ms: i64,
    ) {
        sqlx::query("UPDATE node_inventory SET storage_classes = '[\"nfs\"]' WHERE node_id = ?")
            .bind(node_id)
            .execute(pool)
            .await
            .expect("advertise nfs inventory");
        NfsMountRepository::new(pool.clone())
            .upsert(&NfsMountInput {
                node_id: NodeId::new(node_id).expect("valid node id"),
                mount_path: "/mnt/chv-shared".into(),
                export_source: "10.0.0.5:/export/chv".into(),
                fsid: "00000000000000ab".into(),
                fstype: "nfs4".into(),
                version: "4.1".into(),
                options: Some("rw,vers=4.1,hard".into()),
                writable: true,
                sparse_capable: true,
                uid: None,
                gid: None,
                capacity_bytes,
                available_bytes,
                validated_unix_ms,
                status: NfsMountStatus::Ok,
                detail: None,
            })
            .await
            .expect("seed nfs facts");
    }

    /// #936: the agent's typed attach-disk terminal code must reach the
    /// operation-row update unchanged. This is the CP stage of the
    /// Core runtime → executor JSON → Core ack → CP operation chain.
    #[test]
    fn agent_ack_terminal_preserves_the_typed_attach_disk_code() {
        let meta = proto::ResultMeta {
            operation_id: "op-attach-buffered".into(),
            status: "failed".into(),
            node_observed_generation: "2".into(),
            error_code: "ATTACH_DISK_BUFFERED_IO".into(),
            human_summary: "core operation op-attach-buffered terminally failed \
                            (ATTACH_DISK_BUFFERED_IO)"
                .into(),
            receiver_url: String::new(),
        };
        let (status, error_code, error_message) = agent_ack_terminal(Some(&meta));
        assert_eq!(status, OperationStatus::Failed);
        assert_eq!(error_code.as_deref(), Some("ATTACH_DISK_BUFFERED_IO"));
        assert!(
            error_message
                .as_deref()
                .is_some_and(|message| message.contains("ATTACH_DISK_BUFFERED_IO")),
            "{error_message:?}"
        );

        let ok = proto::ResultMeta {
            status: "ok".into(),
            error_code: String::new(),
            human_summary: "attached".into(),
            ..meta
        };
        let (status, error_code, error_message) = agent_ack_terminal(Some(&ok));
        assert_eq!(status, OperationStatus::Succeeded);
        assert_eq!(error_code, None);
        assert_eq!(error_message, None);
    }

    #[tokio::test]
    async fn require_node_schedulable_matches_the_shared_predicate() {
        let pool = create_test_pool().await;
        let orchestrator = test_orchestrator(&pool, "/tmp/unused-{node_id}.sock");

        seed_node(&pool, "n-ok").await;
        seed_node_tenant_ready(&pool, "n-ok").await;
        assert!(orchestrator.require_node_schedulable("n-ok").await.is_ok());

        seed_node(&pool, "n-stale-heartbeat").await;
        seed_node_tenant_ready(&pool, "n-stale-heartbeat").await;
        sqlx::query(
            "UPDATE node_observed_state \
             SET last_seen_at = strftime('%Y-%m-%dT%H:%M:%SZ','now','-20 seconds') \
             WHERE node_id = ?",
        )
        .bind("n-stale-heartbeat")
        .execute(&pool)
        .await
        .expect("age heartbeat");
        let err = orchestrator
            .require_node_schedulable("n-stale-heartbeat")
            .await
            .expect_err("20 s heartbeat must not be schedulable");
        assert!(
            format!("{err}").contains("fresh heartbeat"),
            "the refusal must name the heartbeat gate: {err}"
        );

        seed_node(&pool, "n-stale-inventory").await;
        seed_node_tenant_ready(&pool, "n-stale-inventory").await;
        sqlx::query(
            "UPDATE node_inventory \
             SET last_reported_at = strftime('%Y-%m-%dT%H:%M:%SZ','now','-120 seconds') \
             WHERE node_id = ?",
        )
        .bind("n-stale-inventory")
        .execute(&pool)
        .await
        .expect("age inventory");
        let err = orchestrator
            .require_node_schedulable("n-stale-inventory")
            .await
            .expect_err("stale inventory must not be schedulable");
        assert!(
            format!("{err}").contains("inventory"),
            "the refusal must name the inventory gate: {err}"
        );

        seed_node(&pool, "n-paused").await;
        seed_node_tenant_ready(&pool, "n-paused").await;
        sqlx::query(
            "INSERT INTO node_desired_state \
             (node_id, desired_generation, desired_state, scheduling_paused) \
             VALUES (?, 1, 'TenantReady', 1)",
        )
        .bind("n-paused")
        .execute(&pool)
        .await
        .expect("pause node");
        let err = orchestrator
            .require_node_schedulable("n-paused")
            .await
            .expect_err("a paused node must not be schedulable");
        assert!(format!("{err}").contains("paused"), "{err}");

        seed_node(&pool, "n-degraded").await;
        seed_node_tenant_ready(&pool, "n-degraded").await;
        sqlx::query("UPDATE node_observed_state SET health_status = 'degraded' WHERE node_id = ?")
            .bind("n-degraded")
            .execute(&pool)
            .await
            .expect("degrade node");
        let err = orchestrator
            .require_node_schedulable("n-degraded")
            .await
            .expect_err("degraded health must not be schedulable");
        assert!(format!("{err}").contains("not healthy"), "{err}");

        let err = orchestrator
            .require_node_schedulable("n-missing")
            .await
            .expect_err("an unenrolled node is refused");
        assert!(format!("{err}").contains("not enrolled"), "{err}");
    }

    async fn seed_vm(pool: &StorePool, vm_id: &str, target_node_id: &str) {
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
            .bind(vm_id)
            .bind(format!("VM {vm_id}"))
            .execute(pool)
            .await
            .expect("insert vm");
        sqlx::query(
            "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id) \
             VALUES (?, 1, ?)",
        )
        .bind(vm_id)
        .bind(target_node_id)
        .execute(pool)
        .await
        .expect("insert vm_desired_state");
    }

    async fn seed_volume(pool: &StorePool, volume_id: &str, node_id: &str) {
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) \
             VALUES (?, ?, ?, 1024)",
        )
        .bind(volume_id)
        .bind(node_id)
        .bind(format!("Vol {volume_id}"))
        .execute(pool)
        .await
        .expect("insert volume");
    }

    async fn seed_network(pool: &StorePool, network_id: &str, node_id: &str) {
        sqlx::query("INSERT INTO networks (network_id, node_id, display_name) VALUES (?, ?, ?)")
            .bind(network_id)
            .bind(node_id)
            .bind(format!("Net {network_id}"))
            .execute(pool)
            .await
            .expect("insert network");
    }

    async fn seed_accepted_op(
        pool: &StorePool,
        operation_id: &str,
        resource_kind: &str,
        resource_id: &str,
        operation_type: &str,
        requested_at: &str,
    ) {
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              desired_generation, expected_generation, requested_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, 'Accepted', 1, 1, ?, ?)",
        )
        .bind(operation_id)
        .bind(format!("idem-{operation_id}"))
        .bind(resource_kind)
        .bind(resource_id)
        .bind(operation_type)
        .bind(requested_at)
        .bind(requested_at)
        .execute(pool)
        .await
        .expect("insert operation");
    }

    /// #935: seeds a genuine pre-fix operation row. Before the payload fix
    /// the accept wrote the request parameter only into the idempotency
    /// discriminator, so `correlation_id` is NULL and the key ends in
    /// `size=`/`force=`/`destination=`. `None` models a key with no payload
    /// segment at all (the four-segment shape).
    async fn seed_pre_fix_accepted_op(
        pool: &StorePool,
        operation_id: &str,
        node_id: &str,
        resource_kind: &str,
        resource_id: &str,
        operation_type: &str,
        discriminator: Option<&str>,
    ) {
        let idempotency_key = match discriminator {
            Some(discriminator) => {
                format!("{operation_type}:{node_id}:{resource_id}:1:{discriminator}")
            }
            None => format!("{operation_type}:{node_id}:{resource_id}:1"),
        };
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              desired_generation, expected_generation, correlation_id, requested_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, 'Accepted', 1, 1, NULL, \
              '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .bind(operation_id)
        .bind(idempotency_key)
        .bind(resource_kind)
        .bind(resource_id)
        .bind(operation_type)
        .execute(pool)
        .await
        .expect("insert pre-fix operation");
    }

    /// #798: seeds an operation row with an explicit lifecycle generation
    /// and status, mirroring what the BFF/orchestrator leave behind.
    async fn seed_lifecycle_op(
        pool: &StorePool,
        operation_id: &str,
        operation_type: &str,
        vm_id: &str,
        generation: i64,
        status: &str,
    ) {
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              desired_generation, requested_at, updated_at) \
             VALUES (?, ?, 'vm', ?, ?, ?, ?, '2026-12-02T00:00:00Z', '2026-12-02T00:00:00Z')",
        )
        .bind(operation_id)
        .bind(format!("idem-{operation_id}"))
        .bind(vm_id)
        .bind(operation_type)
        .bind(status)
        .bind(generation)
        .execute(pool)
        .await
        .expect("insert lifecycle operation");
    }

    /// #798: the claimed row `tick()` would hand to the dispatch loop.
    /// Only the fields `superseded_by`/`mark_superseded` read are set.
    fn claimed_lifecycle_row(
        operation_id: &str,
        operation_type: &str,
        vm_id: &str,
        generation: i64,
    ) -> AcceptedOperationRow {
        AcceptedOperationRow {
            operation_id: operation_id.to_string(),
            idempotency_key: format!("idem-{operation_id}"),
            operation_type: operation_type.to_string(),
            resource_kind: "vm".to_string(),
            resource_id: vm_id.to_string(),
            desired_generation: Some(generation),
            expected_generation: None,
            node_id: Some("node-a".to_string()),
            correlation_id: None,
            volume_storage_class: None,
            volume_capacity_bytes: None,
            volume_image_type: None,
            volume_migratable: None,
            volume_kind: None,
        }
    }

    /// #798 regression: the day-2 stop/start supersession. The stop's first
    /// dispatch lost the agent's resource-version race and was scheduled for
    /// retry; the newer start already succeeded. The retry claim must not
    /// re-dispatch the stop — it is marked `Stale`/`SUPERSEDED` and left out
    /// of the dispatch set, so the newer `Running` intent stands.
    #[tokio::test]
    async fn superseded_retried_stop_is_marked_stale_and_not_dispatched() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-race", "node-a").await;

        seed_lifecycle_op(
            &pool,
            "StopVm-old",
            "StopVm",
            "vm-race",
            100,
            "RetryPending",
        )
        .await;
        seed_lifecycle_op(&pool, "StartVm-new", "StartVm", "vm-race", 101, "Succeeded").await;

        let orchestrator = Orchestrator::new(
            pool.clone(),
            OperationRepository::new(pool.clone()),
            String::new(),
            "/kernel".to_string(),
            String::new(),
            NodeClientPool::new(),
            crate::convergence_metrics::new_shared(),
        );

        let kept = orchestrator
            .discard_superseded_lifecycle_ops(vec![claimed_lifecycle_row(
                "StopVm-old",
                "StopVm",
                "vm-race",
                100,
            )])
            .await;

        assert!(
            kept.is_empty(),
            "the superseded stop must not reach the dispatch loop"
        );
        let (status, error_code): (String, String) = sqlx::query_as(
            "SELECT status, COALESCE(error_code, '') FROM operations WHERE operation_id = 'StopVm-old'",
        )
        .fetch_one(&pool)
        .await
        .expect("read stop row");
        assert_eq!(status, "Stale");
        assert_eq!(error_code, SUPERSEDED_ERROR_CODE);
        let newer_status: String =
            sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = 'StartVm-new'")
                .fetch_one(&pool)
                .await
                .expect("read start row");
        assert_eq!(
            newer_status, "Succeeded",
            "the newer intent must be left untouched"
        );
    }

    /// #798: only a newer *accepted* mutation supersedes. A `Pending` newer
    /// row has not written desired state yet and a `Rejected` one never did,
    /// so the older intent keeps its place; a `Failed` newer row did write
    /// desired state at acceptance, so it still supersedes.
    #[tokio::test]
    async fn supersession_requires_an_accepted_newer_intent() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-acc", "node-a").await;
        let orchestrator = Orchestrator::new(
            pool.clone(),
            OperationRepository::new(pool.clone()),
            String::new(),
            "/kernel".to_string(),
            String::new(),
            NodeClientPool::new(),
            crate::convergence_metrics::new_shared(),
        );

        seed_lifecycle_op(
            &pool,
            "StopVm-pending",
            "StopVm",
            "vm-acc",
            200,
            "RetryPending",
        )
        .await;
        seed_lifecycle_op(
            &pool,
            "StartVm-pending",
            "StartVm",
            "vm-acc",
            201,
            "Pending",
        )
        .await;
        let kept = orchestrator
            .discard_superseded_lifecycle_ops(vec![claimed_lifecycle_row(
                "StopVm-pending",
                "StopVm",
                "vm-acc",
                200,
            )])
            .await;
        assert_eq!(kept.len(), 1, "a Pending newer row must not supersede");

        seed_lifecycle_op(
            &pool,
            "StopVm-failed",
            "StopVm",
            "vm-acc",
            300,
            "RetryPending",
        )
        .await;
        seed_lifecycle_op(&pool, "StartVm-failed", "StartVm", "vm-acc", 301, "Failed").await;
        let kept = orchestrator
            .discard_superseded_lifecycle_ops(vec![claimed_lifecycle_row(
                "StopVm-failed",
                "StopVm",
                "vm-acc",
                300,
            )])
            .await;
        assert_eq!(
            kept.len(),
            1,
            "a Failed newer row whose intent write never landed must not supersede"
        );

        // Same row, but now the desired-state write did land before the
        // failure: the newer generation is authoritative and supersedes.
        sqlx::query("UPDATE vm_desired_state SET desired_generation = 301 WHERE vm_id = 'vm-acc'")
            .execute(&pool)
            .await
            .expect("advance desired generation");
        let kept = orchestrator
            .discard_superseded_lifecycle_ops(vec![claimed_lifecycle_row(
                "StopVm-failed",
                "StopVm",
                "vm-acc",
                300,
            )])
            .await;
        assert!(
            kept.is_empty(),
            "a Failed newer row that wrote desired state must supersede"
        );
    }

    /// #798: a newer `DeleteVm` supersedes an older start, and a newer
    /// `DeleteVm` intent is itself ordered like the power verbs (so a newer
    /// start supersedes an older, undelivered delete).
    #[tokio::test]
    async fn delete_vm_participates_in_lifecycle_ordering() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-del", "node-a").await;
        let orchestrator = Orchestrator::new(
            pool.clone(),
            OperationRepository::new(pool.clone()),
            String::new(),
            "/kernel".to_string(),
            String::new(),
            NodeClientPool::new(),
            crate::convergence_metrics::new_shared(),
        );

        seed_lifecycle_op(
            &pool,
            "StartVm-old",
            "StartVm",
            "vm-del",
            400,
            "RetryPending",
        )
        .await;
        seed_lifecycle_op(&pool, "DeleteVm-new", "DeleteVm", "vm-del", 401, "Accepted").await;
        let kept = orchestrator
            .discard_superseded_lifecycle_ops(vec![claimed_lifecycle_row(
                "StartVm-old",
                "StartVm",
                "vm-del",
                400,
            )])
            .await;
        assert!(kept.is_empty(), "a newer delete supersedes an older start");

        seed_lifecycle_op(
            &pool,
            "DeleteVm-old",
            "DeleteVm",
            "vm-del",
            500,
            "RetryPending",
        )
        .await;
        seed_lifecycle_op(&pool, "StartVm-new", "StartVm", "vm-del", 501, "Succeeded").await;
        let kept = orchestrator
            .discard_superseded_lifecycle_ops(vec![claimed_lifecycle_row(
                "DeleteVm-old",
                "DeleteVm",
                "vm-del",
                500,
            )])
            .await;
        assert!(
            kept.is_empty(),
            "a newer start supersedes an older undelivered delete"
        );
    }

    /// M2: a terminal AttachVolume failure (the agent returned a non-`ok`
    /// ack after its executor failed) must not leave the optimistic
    /// `attached_vm_id` in the desired row. The agent's observed projection
    /// only advances on success, so clearing it re-converges desired with
    /// observed and the failed operation row carries the typed cause.
    #[tokio::test]
    async fn terminal_attach_failure_reverts_the_optimistic_attachment() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-m2").await;
        seed_vm(&pool, "vm-target", "node-m2").await;
        seed_volume(&pool, "vol-m2-attach", "node-m2").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-m2-attach', 7, 'Attached', 'vm-target')",
        )
        .execute(&pool)
        .await
        .expect("seed volume desired state");
        let orchestrator = test_orchestrator(&pool, "/tmp/m2-{node_id}.sock");
        let row = AcceptedOperationRow {
            operation_id: "op-m2-attach".into(),
            idempotency_key: "idem-op-m2-attach".into(),
            operation_type: "AttachVolume".into(),
            resource_kind: "Volume".into(),
            resource_id: "vol-m2-attach".into(),
            desired_generation: Some(7),
            expected_generation: None,
            node_id: Some("node-m2".into()),
            correlation_id: Some("vm=vm-target".into()),
            volume_storage_class: None,
            volume_capacity_bytes: None,
            volume_image_type: None,
            volume_migratable: None,
            volume_kind: None,
        };
        orchestrator
            .revert_volume_topology_after_failed_dispatch(&row)
            .await;
        let attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-m2-attach'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            attached, None,
            "a failed attach must not leave the volume claimed by a VM"
        );
    }

    /// M2: a terminal DetachVolume failure means the runtime still holds the
    /// attachment (detach/close only run on success). Restore the attachment
    /// pointer named by the operation's `vm=<id>` correlation id.
    #[tokio::test]
    async fn terminal_detach_failure_restores_the_runtime_attachment() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-m2").await;
        seed_vm(&pool, "vm-still-attached", "node-m2").await;
        seed_volume(&pool, "vol-m2-detach", "node-m2").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-m2-detach', 8, 'Detached', NULL)",
        )
        .execute(&pool)
        .await
        .expect("seed volume desired state");
        let orchestrator = test_orchestrator(&pool, "/tmp/m2-{node_id}.sock");
        let row = AcceptedOperationRow {
            operation_id: "op-m2-detach".into(),
            idempotency_key: "idem-op-m2-detach".into(),
            operation_type: "DetachVolume".into(),
            resource_kind: "Volume".into(),
            resource_id: "vol-m2-detach".into(),
            desired_generation: Some(8),
            expected_generation: None,
            node_id: Some("node-m2".into()),
            correlation_id: Some("vm=vm-still-attached:force=false".into()),
            volume_storage_class: None,
            volume_capacity_bytes: None,
            volume_image_type: None,
            volume_migratable: None,
            volume_kind: None,
        };
        orchestrator
            .revert_volume_topology_after_failed_dispatch(&row)
            .await;
        let attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-m2-detach'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            attached.as_deref(),
            Some("vm-still-attached"),
            "a failed detach must keep the runtime's attachment in the desired row"
        );
    }

    /// M2: the revert is generation-CAS'd; a newer intent is never clobbered
    /// by an older operation's terminal failure.
    #[tokio::test]
    async fn stale_terminal_failure_does_not_revert_a_newer_attachment() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-m2").await;
        seed_vm(&pool, "vm-newer", "node-m2").await;
        seed_vm(&pool, "vm-old", "node-m2").await;
        seed_volume(&pool, "vol-m2-newer", "node-m2").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-m2-newer', 9, 'Attached', 'vm-newer')",
        )
        .execute(&pool)
        .await
        .expect("seed volume desired state");
        let orchestrator = test_orchestrator(&pool, "/tmp/m2-{node_id}.sock");
        let row = AcceptedOperationRow {
            operation_id: "op-m2-stale".into(),
            idempotency_key: "idem-op-m2-stale".into(),
            operation_type: "AttachVolume".into(),
            resource_kind: "Volume".into(),
            resource_id: "vol-m2-newer".into(),
            desired_generation: Some(7),
            expected_generation: None,
            node_id: Some("node-m2".into()),
            correlation_id: Some("vm=vm-old".into()),
            volume_storage_class: None,
            volume_capacity_bytes: None,
            volume_image_type: None,
            volume_migratable: None,
            volume_kind: None,
        };
        orchestrator
            .revert_volume_topology_after_failed_dispatch(&row)
            .await;
        let attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-m2-newer'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            attached.as_deref(),
            Some("vm-newer"),
            "the older failure must not clear a newer generation's attachment"
        );
    }

    /// Review major 4: attach-to-B over an existing attachment A must restore
    /// A on a terminal failure (NULL would lose the still-valid attachment),
    /// and the status write + revert must commit together.
    #[tokio::test]
    async fn terminal_attach_failure_restores_the_prior_attachment_atomically() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-m4").await;
        seed_vm(&pool, "vm-a", "node-m4").await;
        seed_vm(&pool, "vm-b", "node-m4").await;
        seed_volume(&pool, "vol-m4-prev", "node-m4").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-m4-prev', 1, 'Attached', 'vm-b')",
        )
        .execute(&pool)
        .await
        .expect("seed volume desired state");
        seed_accepted_op(
            &pool,
            "op-m4-prev",
            "Volume",
            "vol-m4-prev",
            "AttachVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        let orchestrator = test_orchestrator(&pool, "/tmp/m4-{node_id}.sock");
        let row = AcceptedOperationRow {
            operation_id: "op-m4-prev".into(),
            idempotency_key: "idem-op-m4-prev".into(),
            operation_type: "AttachVolume".into(),
            resource_kind: "Volume".into(),
            resource_id: "vol-m4-prev".into(),
            desired_generation: Some(1),
            expected_generation: None,
            node_id: Some("node-m4".into()),
            correlation_id: Some("vm=vm-b:prev=vm-a".into()),
            volume_storage_class: None,
            volume_capacity_bytes: None,
            volume_image_type: None,
            volume_migratable: None,
            volume_kind: None,
        };
        let applied = orchestrator
            .complete_terminal_and_clear_snapshot_intent(
                &row,
                &chv_controlplane_store::OperationStatusUpdateInput {
                    operation_id: OperationId::new("op-m4-prev").unwrap(),
                    status: OperationStatus::Failed,
                    error_code: Some("DISPATCH_FAILED".into()),
                    error_message: Some("terminal".into()),
                    observed_generation: None,
                    updated_by: Some("orchestrator".into()),
                    updated_unix_ms: now_unix_ms(),
                },
                TerminalStatusGuard::Unconditional,
            )
            .await
            .expect("atomic terminalize + revert");
        assert!(applied, "the accepted row must transition");
        let (status, error_code, _, _, _, _) = op_row(&pool, "op-m4-prev").await;
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("DISPATCH_FAILED"));
        let attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-m4-prev'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            attached.as_deref(),
            Some("vm-a"),
            "a failed attach-to-B must restore the prior attachment A, not clear it"
        );
    }

    /// #988 round 3 (blocking 1): a successful Attach/Detach must keep the
    /// intended desired topology. The failure-only revert previously ran on
    /// `Succeeded` too: a fresh attach (`vm=B:prev=`) reset `attached_vm_id`
    /// to NULL, attach-over-A reverted it to A, and a successful detach
    /// re-attached the volume. Each case below asserts the topology the accept
    /// path wrote is still there after completion.
    #[tokio::test]
    async fn successful_topology_operations_keep_the_intended_desired_attachment() {
        struct Case {
            operation_type: &'static str,
            correlation: &'static str,
            seeded_attachment: Option<&'static str>,
            expected: Option<&'static str>,
        }
        let cases = [
            // Fresh attach: no prior attachment (`prev=` empty).
            Case {
                operation_type: "AttachVolume",
                correlation: "vm=vm-new:prev=",
                seeded_attachment: Some("vm-new"),
                expected: Some("vm-new"),
            },
            // Attach-to-B over an existing attachment A.
            Case {
                operation_type: "AttachVolume",
                correlation: "vm=vm-new:prev=vm-old",
                seeded_attachment: Some("vm-new"),
                expected: Some("vm-new"),
            },
            // Successful detach leaves the volume unattached.
            Case {
                operation_type: "DetachVolume",
                correlation: "vm=vm-old:force=false",
                seeded_attachment: None,
                expected: None,
            },
        ];

        for (index, case) in cases.iter().enumerate() {
            let pool = create_test_pool().await;
            let node_id = format!("node-topo-{index}");
            let volume_id = format!("vol-topo-{index}");
            let operation_id = format!("op-topo-{index}");
            seed_node(&pool, &node_id).await;
            seed_vm(&pool, "vm-new", &node_id).await;
            seed_vm(&pool, "vm-old", &node_id).await;
            seed_volume(&pool, &volume_id, &node_id).await;
            seed_accepted_op(
                &pool,
                &operation_id,
                "Volume",
                &volume_id,
                case.operation_type,
                "2026-01-01T00:00:00Z",
            )
            .await;
            sqlx::query("UPDATE operations SET correlation_id = ? WHERE operation_id = ?")
                .bind(case.correlation)
                .bind(&operation_id)
                .execute(&pool)
                .await
                .expect("seed correlation");
            sqlx::query(
                "INSERT INTO volume_desired_state \
                 (volume_id, desired_generation, desired_status, attached_vm_id) \
                 VALUES (?, 1, 'Attached', ?)",
            )
            .bind(&volume_id)
            .bind(case.seeded_attachment)
            .execute(&pool)
            .await
            .expect("seed volume desired state");

            let dir = tempfile::tempdir().unwrap();
            let pattern = dir
                .path()
                .join("agent-{node_id}.sock")
                .to_str()
                .unwrap()
                .to_string();
            spawn_mock_lifecycle_agent(&pattern, &node_id, mock_lifecycle_agent());

            let orchestrator = test_orchestrator(&pool, &pattern);
            orchestrator
                .tick()
                .await
                .expect("tick dispatches the topology operation");

            let (status, _, _, _, _, _) = op_row(&pool, &operation_id).await;
            assert_eq!(
                status, "Succeeded",
                "{} must complete successfully",
                case.operation_type
            );
            let attached: Option<String> = sqlx::query_scalar(
                "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = ?",
            )
            .bind(&volume_id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(
                attached.as_deref(),
                case.expected,
                "{} ({}) must keep the intended desired topology",
                case.operation_type,
                case.correlation
            );
        }
    }

    /// #988 round 3: the failure-only revert still applies to a terminal
    /// Detach failure — the runtime still holds the attachment, so the
    /// `vm=` id must be restored in the same transaction as the failure.
    #[tokio::test]
    async fn terminal_detach_failure_restores_the_runtime_attachment_atomically() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-topo-detach").await;
        seed_vm(&pool, "vm-still-attached", "node-topo-detach").await;
        seed_volume(&pool, "vol-topo-detach", "node-topo-detach").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-topo-detach', 1, 'Detached', NULL)",
        )
        .execute(&pool)
        .await
        .expect("seed volume desired state");
        seed_accepted_op(
            &pool,
            "op-topo-detach",
            "Volume",
            "vol-topo-detach",
            "DetachVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        let orchestrator = test_orchestrator(&pool, "/tmp/topo-detach-{node_id}.sock");
        let row = AcceptedOperationRow {
            operation_id: "op-topo-detach".into(),
            idempotency_key: "idem-op-topo-detach".into(),
            operation_type: "DetachVolume".into(),
            resource_kind: "Volume".into(),
            resource_id: "vol-topo-detach".into(),
            desired_generation: Some(1),
            expected_generation: None,
            node_id: Some("node-topo-detach".into()),
            correlation_id: Some("vm=vm-still-attached:force=false".into()),
            volume_storage_class: None,
            volume_capacity_bytes: None,
            volume_image_type: None,
            volume_migratable: None,
            volume_kind: None,
        };
        let applied = orchestrator
            .complete_terminal_and_clear_snapshot_intent(
                &row,
                &chv_controlplane_store::OperationStatusUpdateInput {
                    operation_id: OperationId::new("op-topo-detach").unwrap(),
                    status: OperationStatus::Failed,
                    error_code: Some("DISPATCH_FAILED".into()),
                    error_message: Some("terminal".into()),
                    observed_generation: None,
                    updated_by: Some("orchestrator".into()),
                    updated_unix_ms: now_unix_ms(),
                },
                TerminalStatusGuard::Unconditional,
            )
            .await
            .expect("atomic terminalize + revert");
        assert!(applied, "the accepted row must transition");
        let attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-topo-detach'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            attached.as_deref(),
            Some("vm-still-attached"),
            "a failed detach must restore the runtime's attachment"
        );
    }

    /// Review major 4: a node tombstoned between claim and dispatch terminalizes
    /// `NODE_REMOVED` AND reverts the accepted attach topology.
    #[tokio::test]
    async fn node_removed_before_dispatch_reverts_the_attach_topology() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-m4-rm").await;
        seed_vm(&pool, "vm-a", "node-m4-rm").await;
        seed_vm(&pool, "vm-b", "node-m4-rm").await;
        seed_volume(&pool, "vol-m4-rm", "node-m4-rm").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-m4-rm', 1, 'Attached', 'vm-b')",
        )
        .execute(&pool)
        .await
        .expect("seed volume desired state");
        seed_accepted_op(
            &pool,
            "op-m4-rm",
            "Volume",
            "vol-m4-rm",
            "AttachVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        sqlx::query(
            "UPDATE nodes SET removed_at = '2026-01-01T00:00:00Z' WHERE node_id = 'node-m4-rm'",
        )
        .execute(&pool)
        .await
        .expect("tombstone node");
        let orchestrator = test_orchestrator(&pool, "/tmp/m4-rm-{node_id}.sock");
        let row = AcceptedOperationRow {
            operation_id: "op-m4-rm".into(),
            idempotency_key: "idem-op-m4-rm".into(),
            operation_type: "AttachVolume".into(),
            resource_kind: "Volume".into(),
            resource_id: "vol-m4-rm".into(),
            desired_generation: Some(1),
            expected_generation: None,
            node_id: Some("node-m4-rm".into()),
            correlation_id: Some("vm=vm-b:prev=vm-a".into()),
            volume_storage_class: None,
            volume_capacity_bytes: None,
            volume_image_type: None,
            volume_migratable: None,
            volume_kind: None,
        };
        orchestrator
            .dispatch_operation(&row)
            .await
            .expect("a removed node terminalizes instead of erroring");
        let (status, error_code, _, _, _, _) = op_row(&pool, "op-m4-rm").await;
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("NODE_REMOVED"));
        let attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-m4-rm'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            attached.as_deref(),
            Some("vm-a"),
            "a removed node never ran the attach, so the prior attachment must be restored"
        );
    }

    /// Review major 4: the retry-exhaustion terminal path (`DISPATCH_FAILED`)
    /// must revert the accepted topology too — not only the agent-ack arm.
    #[tokio::test]
    async fn dispatch_failed_after_retries_reverts_the_attach_topology() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-m4-df").await;
        seed_vm(&pool, "vm-a", "node-m4-df").await;
        seed_vm(&pool, "vm-b", "node-m4-df").await;
        seed_volume(&pool, "vol-m4-df", "node-m4-df").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-m4-df', 1, 'Attached', 'vm-b')",
        )
        .execute(&pool)
        .await
        .expect("seed volume desired state");
        seed_accepted_op(
            &pool,
            "op-m4-df",
            "Volume",
            "vol-m4-df",
            "AttachVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        sqlx::query("UPDATE operations SET correlation_id = 'vm=vm-b:prev=vm-a' WHERE operation_id = 'op-m4-df'")
            .execute(&pool)
            .await
            .expect("seed correlation");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("unbound-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let orchestrator = test_orchestrator(&pool, &pattern);

        // Initial attempt + MAX_DISPATCH_RETRIES retries all fail to connect;
        // the last one terminalizes DISPATCH_FAILED.
        for attempt in 0..=super::MAX_DISPATCH_RETRIES {
            if attempt > 0 {
                sqlx::query("UPDATE operations SET next_retry_at = '2026-01-01T00:00:00Z' WHERE operation_id = 'op-m4-df'")
                    .execute(&pool)
                    .await
                    .expect("backdate retry anchor");
            }
            orchestrator.tick().await.expect("tick");
        }
        let (status, error_code, _, _, _, _) = op_row(&pool, "op-m4-df").await;
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("DISPATCH_FAILED"));
        let attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-m4-df'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            attached.as_deref(),
            Some("vm-a"),
            "retry exhaustion must revert the accepted attach topology"
        );
    }

    /// #951: an attach whose Core operation is still pending is NOT a
    /// rejection. The dispatch error arm must schedule a plain retry —
    /// `RetryPending` with the existing `retry_count` preserved and no
    /// `Failed/AGENT_REJECTED` row — and must not revert the accept-time
    /// optimistic topology, because the executor may still complete it.
    #[tokio::test]
    async fn core_operation_pending_is_retried_without_rejection_or_topology_revert() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-951").await;
        seed_vm(&pool, "vm-a", "node-951").await;
        seed_vm(&pool, "vm-b", "node-951").await;
        seed_volume(&pool, "vol-951", "node-951").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-951', 1, 'Attached', 'vm-b')",
        )
        .execute(&pool)
        .await
        .expect("seed volume desired state");
        seed_accepted_op(
            &pool,
            "op-951",
            "Volume",
            "vol-951",
            "AttachVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        sqlx::query(
            "UPDATE operations SET correlation_id = 'vm=vm-b:prev=vm-a', retry_count = 2 \
             WHERE operation_id = 'op-951'",
        )
        .execute(&pool)
        .await
        .expect("seed correlation and prior retry count");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        agent.set_ack(
            "attach_volume",
            "failed_precondition",
            chv_errors::CORE_OPERATION_PENDING_MARKER,
            "core-op-951",
        );
        spawn_mock_lifecycle_agent(&pattern, "node-951", agent);

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let (status, error_code, error_message, retry_count, next_retry_at, _) =
            op_row(&pool, "op-951").await;
        assert_eq!(
            status, "RetryPending",
            "a pending Core operation must be re-dispatched, not terminalised"
        );
        assert_ne!(
            error_code.as_deref(),
            Some("AGENT_REJECTED"),
            "a pending Core operation is not an agent rejection"
        );
        assert_eq!(
            retry_count, 2,
            "observing a pending Core operation must not burn the dispatch-retry budget"
        );
        assert!(
            next_retry_at.is_some(),
            "a short non-terminal re-dispatch must be scheduled"
        );
        assert!(
            error_message
                .as_deref()
                .is_some_and(|message| message.contains("core-op-951")),
            "the operator-facing message must name the pending Core operation: {error_message:?}"
        );

        let attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-951'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            attached.as_deref(),
            Some("vm-b"),
            "a still-pending attach must keep the accept-time optimistic topology"
        );
    }

    /// #951 review: the pending marker is an attachment-topology contract, so
    /// the non-terminal bypass must be scoped to Attach/Detach. An unrelated
    /// operation type that (mis)uses the marker must fall through to its
    /// normal handling: here StopVm takes the generic retry arm, which records
    /// `AGENT_REJECTED` on a single `RetryPending` transition and burns the
    /// dispatch budget instead of preserving `retry_count` like the pending
    /// branch.
    #[tokio::test]
    async fn core_operation_pending_on_an_unrelated_operation_takes_the_generic_retry_arm() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-951-unrelated").await;
        seed_vm(&pool, "vm-951-unrelated", "node-951-unrelated").await;
        seed_lifecycle_op(
            &pool,
            "StopVm-951-unrelated",
            "StopVm",
            "vm-951-unrelated",
            100,
            "Accepted",
        )
        .await;
        sqlx::query("UPDATE operations SET retry_count = 2 WHERE operation_id = ?")
            .bind("StopVm-951-unrelated")
            .execute(&pool)
            .await
            .expect("seed prior retry count");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let mut agent = mock_lifecycle_agent();
        agent.stop_status = core_operation_pending_status("core-op-951-unrelated");
        spawn_mock_lifecycle_agent(&pattern, "node-951-unrelated", agent);

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let (status, error_code, error_message, retry_count, next_retry_at, _) =
            op_row(&pool, "StopVm-951-unrelated").await;
        assert_eq!(
            status, "RetryPending",
            "an unrelated operation still takes the generic retry arm"
        );
        assert_eq!(
            error_code.as_deref(),
            Some("AGENT_REJECTED"),
            "the generic retry arm must record the cause for an out-of-scope operation type"
        );
        assert_eq!(
            retry_count, 3,
            "the generic arm burns the dispatch-retry budget instead of preserving it"
        );
        assert!(
            next_retry_at.is_some(),
            "the generic arm schedules its ordinary backoff"
        );
        assert!(
            !error_message
                .as_deref()
                .is_some_and(|message| message.contains("re-dispatching to observe")),
            "the pending-retry branch must not be taken for StopVm: {error_message:?}"
        );
    }

    /// #792 completion hook, success arm: a `DeleteVm` the agent acks OK
    /// must mark the operation `Succeeded` AND clear every
    /// `volume_desired_state.attached_vm_id` pointing at the VM in the same
    /// transaction — while retaining the volume rows/backing files. Only the
    /// attachment pointer and the generation bump change; the succeeded
    /// delete is hidden from `live_vms`.
    #[tokio::test]
    async fn succeeded_delete_vm_detaches_and_retains_attached_volumes() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-792").await;
        seed_vm(&pool, "vm-792", "node-792").await;
        seed_volume(&pool, "vol-792", "node-792").await;
        seed_volume(&pool, "vol-unrelated", "node-792").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-792', 5, 'Attached', 'vm-792'), \
                    ('vol-unrelated', 5, 'Attached', NULL)",
        )
        .execute(&pool)
        .await
        .expect("seed volume desired state");
        seed_accepted_op(
            &pool,
            "op-del-792",
            "vm",
            "vm-792",
            "DeleteVm",
            "2026-01-01T00:00:00Z",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            create_status: tonic::Status::ok(""),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-792", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let (status, ..) = op_row(&pool, "op-del-792").await;
        assert_eq!(status, "Succeeded", "the OK ack is terminal Succeeded");

        let (attached, generation): (Option<String>, i64) = sqlx::query_as(
            "SELECT attached_vm_id, desired_generation \
             FROM volume_desired_state WHERE volume_id = 'vol-792'",
        )
        .fetch_one(&pool)
        .await
        .expect("attached volume row");
        assert_eq!(
            attached, None,
            "the deleted VM's volume attachment must be cleared"
        );
        assert!(
            generation > 5,
            "the detach must reserve above the volume's previous generation: {generation}"
        );

        let retained: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-792'")
                .fetch_one(&pool)
                .await
                .expect("count retained volume");
        assert_eq!(retained, 1, "the volume row (and backing) is retained");

        let (unrelated_attached, unrelated_generation): (Option<String>, i64) = sqlx::query_as(
            "SELECT attached_vm_id, desired_generation \
             FROM volume_desired_state WHERE volume_id = 'vol-unrelated'",
        )
        .fetch_one(&pool)
        .await
        .expect("unrelated volume row");
        assert_eq!(unrelated_attached, None);
        assert_eq!(
            unrelated_generation, 5,
            "an unrelated volume is never touched"
        );

        let live: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM live_vms WHERE vm_id = 'vm-792'")
            .fetch_one(&pool)
            .await
            .expect("count live vms");
        assert_eq!(live, 0, "a succeeded delete is hidden from live_vms");
    }

    /// #792 failure arm: a `DeleteVm` the agent refuses must go terminal
    /// `Failed` (UNSUPPORTED_BY_AGENT) and leave the volume attachment
    /// untouched, and the VM must stay visible (the tombstone predicate only
    /// excludes terminal `Succeeded`).
    #[tokio::test]
    async fn failed_delete_vm_keeps_volume_attachment_and_stays_visible() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-792f").await;
        seed_vm(&pool, "vm-792f", "node-792f").await;
        seed_volume(&pool, "vol-792f", "node-792f").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-792f', 5, 'Attached', 'vm-792f')",
        )
        .execute(&pool)
        .await
        .expect("seed volume desired state");
        seed_accepted_op(
            &pool,
            "op-del-792f",
            "vm",
            "vm-792f",
            "DeleteVm",
            "2026-01-01T00:00:00Z",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            create_status: tonic::Status::ok(""),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            // #792: reuse the delete knob; Unimplemented is a terminal
            // refusal the tick's retry arm deliberately bypasses.
            delete_status: tonic::Status::unimplemented("vm delete is unsupported"),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-792f", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let (status, error_code, ..) = op_row(&pool, "op-del-792f").await;
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("UNSUPPORTED_BY_AGENT"));

        let (attached, generation): (Option<String>, i64) = sqlx::query_as(
            "SELECT attached_vm_id, desired_generation \
             FROM volume_desired_state WHERE volume_id = 'vol-792f'",
        )
        .fetch_one(&pool)
        .await
        .expect("volume row");
        assert_eq!(
            attached.as_deref(),
            Some("vm-792f"),
            "a failed delete must not detach the volume"
        );
        assert_eq!(
            generation, 5,
            "a failed delete must not bump the generation"
        );

        let live: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM live_vms WHERE vm_id = 'vm-792f'")
            .fetch_one(&pool)
            .await
            .expect("count live vms");
        assert_eq!(live, 1, "a failed delete stays visible");
    }

    /// #798: non-lifecycle rows (and the newest lifecycle row itself) are
    /// never filtered by the supersession pass.
    #[tokio::test]
    async fn supersession_leaves_non_lifecycle_and_newest_rows_alone() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-keep", "node-a").await;
        let orchestrator = Orchestrator::new(
            pool.clone(),
            OperationRepository::new(pool.clone()),
            String::new(),
            "/kernel".to_string(),
            String::new(),
            NodeClientPool::new(),
            crate::convergence_metrics::new_shared(),
        );

        seed_lifecycle_op(
            &pool,
            "StartVm-newest",
            "StartVm",
            "vm-keep",
            600,
            "Accepted",
        )
        .await;
        let create_row = claimed_lifecycle_row("CreateVm-old", "CreateVm", "vm-keep", 500);
        let kept = orchestrator
            .discard_superseded_lifecycle_ops(vec![
                claimed_lifecycle_row("StartVm-newest", "StartVm", "vm-keep", 600),
                create_row,
            ])
            .await;
        assert_eq!(kept.len(), 2, "newest lifecycle + create rows must survive");
    }

    /// #798: the fix has to be wired into `tick()`, not just callable in
    /// isolation. Seed the day-2 shape as a due retry and run a real tick:
    /// the stop must be claimed, marked `Stale`/`SUPERSEDED`, and never reach
    /// dispatch (a dispatched row would end `Succeeded`/`Failed`/`Running`).
    #[tokio::test]
    async fn tick_supersedes_due_retry_before_dispatch() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-tick", "node-a").await;
        seed_lifecycle_op(
            &pool,
            "StopVm-retry",
            "StopVm",
            "vm-tick",
            100,
            "RetryPending",
        )
        .await;
        sqlx::query(
            "UPDATE operations \
             SET next_retry_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-1 hour'), retry_count = 1 \
             WHERE operation_id = 'StopVm-retry'",
        )
        .execute(&pool)
        .await
        .expect("make retry due");
        seed_lifecycle_op(&pool, "StartVm-won", "StartVm", "vm-tick", 101, "Succeeded").await;

        let orchestrator = Orchestrator::new(
            pool.clone(),
            OperationRepository::new(pool.clone()),
            String::new(),
            "/kernel".to_string(),
            String::new(),
            NodeClientPool::new(),
            crate::convergence_metrics::new_shared(),
        );
        orchestrator.tick().await.expect("tick succeeds");

        let (status, error_code, retry_count): (String, String, i64) = sqlx::query_as(
            "SELECT status, COALESCE(error_code, ''), retry_count FROM operations \
             WHERE operation_id = 'StopVm-retry'",
        )
        .fetch_one(&pool)
        .await
        .expect("read stop row");
        assert_eq!(status, "Stale");
        assert_eq!(error_code, SUPERSEDED_ERROR_CODE);
        assert_eq!(retry_count, 1, "supersession must not re-arm the retry");
    }

    /// #801: the agent's journaled-generation fence refuses a superseded
    /// dispatch with `failed_precondition`, but the node client flattens
    /// that code into `Internal`, so the shared retry arm used to schedule
    /// doomed backoff cycles before #798's next-tick discard caught the row.
    /// The dispatch-failure path now re-checks the same authoritative
    /// ordering predicate and terminalises the row `Stale` immediately.
    #[tokio::test]
    async fn dispatch_failure_after_a_newer_intent_is_stale_not_retried() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_lifecycle_op(&pool, "StopVm-fenced", "StopVm", "vm-fence", 100, "Running").await;
        seed_lifecycle_op(
            &pool,
            "StartVm-newer",
            "StartVm",
            "vm-fence",
            101,
            "Accepted",
        )
        .await;

        let orchestrator = Orchestrator::new(
            pool.clone(),
            OperationRepository::new(pool.clone()),
            String::new(),
            "/kernel".to_string(),
            String::new(),
            NodeClientPool::new(),
            crate::convergence_metrics::new_shared(),
        );
        let row = claimed_lifecycle_row("StopVm-fenced", "StopVm", "vm-fence", 100);
        assert!(
            orchestrator.terminalise_if_superseded(&row).await,
            "a row a newer accepted intent overtook is terminalised, not retried"
        );

        let (status, error_code, _, retry_count, next_retry_at, _) =
            op_row(&pool, "StopVm-fenced").await;
        assert_eq!(status, "Stale");
        assert_eq!(error_code.as_deref(), Some(SUPERSEDED_ERROR_CODE));
        assert_eq!(retry_count, 0, "the retry arm must not run");
        assert_eq!(next_retry_at, None, "no backoff may be scheduled");
    }

    /// #801: end-to-end through a real `tick()`, not just the helper. The
    /// stop is claimed while it is still the newest intent; the agent then
    /// answers with the flattened `failed_precondition` fence refusal and,
    /// while that dispatch is in flight, a newer start is accepted. The
    /// dispatch-error arm must terminalise the stop `Stale`/`SUPERSEDED`
    /// instead of arming the retry backoff — the wiring the helper-level
    /// tests cannot pin.
    #[tokio::test]
    async fn tick_marks_a_fenced_dispatch_stale_instead_of_retrying() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-fenced", "node-a").await;
        seed_lifecycle_op(
            &pool,
            "StopVm-fenced",
            "StopVm",
            "vm-fenced",
            100,
            "Accepted",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let mut agent = network_policy_mock_agent(tonic::Status::ok(""));
        agent.stop_status = tonic::Status::failed_precondition(
            "stale generation for vm vm-fenced: offered 100 is below journaled 101",
        );
        agent.supersede_on_stop = Some((pool.clone(), "vm-fenced".to_string(), 101));
        spawn_mock_lifecycle_agent(&pattern, "node-a", agent);

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let (status, error_code, error_message, retry_count, next_retry_at, _) =
            op_row(&pool, "StopVm-fenced").await;
        assert_eq!(status, "Stale", "the fenced dispatch must not retry");
        assert_eq!(error_code.as_deref(), Some(SUPERSEDED_ERROR_CODE));
        assert!(
            error_message
                .as_deref()
                .unwrap_or_default()
                .contains("superseded by newer lifecycle operation vm-fenced-newer"),
            "the newer intent must be named: {error_message:?}"
        );
        assert_eq!(retry_count, 0, "the retry arm must not run");
        assert_eq!(
            next_retry_at, None,
            "no backoff may be scheduled for a superseded dispatch"
        );
    }

    /// #801: a fence refusal with **no** newer intent on record — the
    /// control plane was restored below the agent's journal high-water, or
    /// the journaled mutation's operation row is gone — is terminal too.
    /// The agent marks that refusal in status metadata, so the row ends
    /// `Stale`/`STALE_GENERATION` with the agent's cause preserved and no
    /// retry armed. Without the marker this row would be retried as a
    /// generic `Internal` until its budget ran out.
    #[tokio::test]
    async fn tick_marks_an_unmatched_fence_refusal_stale_generation() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-journal-ahead", "node-a").await;
        seed_lifecycle_op(
            &pool,
            "StopVm-journal-ahead",
            "StopVm",
            "vm-journal-ahead",
            100,
            "Accepted",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let mut agent = network_policy_mock_agent(tonic::Status::ok(""));
        let mut refusal = tonic::Status::failed_precondition(
            "stale generation for vm vm-journal-ahead: offered 100 is below journaled 101",
        );
        refusal.metadata_mut().insert(
            chv_errors::REFUSAL_REASON_METADATA_KEY,
            chv_errors::STALE_GENERATION_REFUSAL
                .parse()
                .expect("static ASCII"),
        );
        agent.stop_status = refusal;
        spawn_mock_lifecycle_agent(&pattern, "node-a", agent);

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let (status, error_code, error_message, retry_count, next_retry_at, _) =
            op_row(&pool, "StopVm-journal-ahead").await;
        assert_eq!(
            status, "Stale",
            "a refused intent with no newer intent on record can never apply"
        );
        assert_eq!(error_code.as_deref(), Some(STALE_GENERATION_ERROR_CODE));
        assert!(
            error_message
                .as_deref()
                .unwrap_or_default()
                .contains("offered 100 is below journaled 101"),
            "the agent's cause must be preserved: {error_message:?}"
        );
        assert_eq!(retry_count, 0, "the retry arm must not run");
        assert_eq!(
            next_retry_at, None,
            "no backoff may be scheduled for a deterministic refusal"
        );
    }

    /// #937: a stale-generation refusal of an AttachVolume dispatch is a
    /// terminal failure of that attach, so the optimistic accept-time
    /// `attached_vm_id` must be restored (here to the attachment the
    /// `prev=` correlation says it replaced) in the same transaction as the
    /// `Stale`/`STALE_GENERATION` status.
    #[tokio::test]
    async fn stale_generation_attach_failure_reverts_the_optimistic_topology() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-937").await;
        seed_vm(&pool, "vm-prior", "node-937").await;
        seed_vm(&pool, "vm-target", "node-937").await;
        seed_volume(&pool, "vol-937", "node-937").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-937', 1, 'Attached', 'vm-target')",
        )
        .execute(&pool)
        .await
        .expect("seed optimistic volume desired state");
        seed_accepted_op(
            &pool,
            "op-937",
            "Volume",
            "vol-937",
            "AttachVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        sqlx::query(
            "UPDATE operations SET correlation_id = 'vm=vm-target:prev=vm-prior' \
             WHERE operation_id = 'op-937'",
        )
        .execute(&pool)
        .await
        .expect("seed attach correlation");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = network_policy_mock_agent(tonic::Status::ok(""));
        agent.set_stale_generation_refusal(
            "attach_volume",
            "stale generation for volume vol-937: offered 1 is below journaled 2",
        );
        spawn_mock_lifecycle_agent(&pattern, "node-937", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let (status, error_code, error_message, retry_count, next_retry_at, _) =
            op_row(&pool, "op-937").await;
        assert_eq!(
            status, "Stale",
            "a fenced attach cannot apply and must not consume the retry budget"
        );
        assert_eq!(error_code.as_deref(), Some(STALE_GENERATION_ERROR_CODE));
        assert!(
            error_message
                .as_deref()
                .unwrap_or_default()
                .contains("stale generation for volume vol-937"),
            "the agent's cause must be preserved: {error_message:?}"
        );
        assert_eq!(retry_count, 0, "the retry arm must not run");
        assert_eq!(next_retry_at, None, "no backoff may be scheduled");
        assert_eq!(
            agent.attach_calls.lock().unwrap().len(),
            1,
            "the refusal is terminal after one dispatch"
        );

        let attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-937'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            attached.as_deref(),
            Some("vm-prior"),
            "a stale-generation attach failure must restore the prior attachment"
        );
    }

    /// #937: the topology revert remains generation-CAS'd. An older
    /// stale-generation refusal may terminalise its own operation row, but it
    /// must not overwrite the desired attachment a newer generation owns.
    #[tokio::test]
    async fn stale_generation_attach_failure_does_not_clobber_a_newer_generation() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-937-newer").await;
        seed_vm(&pool, "vm-prior", "node-937-newer").await;
        seed_vm(&pool, "vm-target", "node-937-newer").await;
        seed_vm(&pool, "vm-newer", "node-937-newer").await;
        seed_volume(&pool, "vol-937-newer", "node-937-newer").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-937-newer', 2, 'Attached', 'vm-newer')",
        )
        .execute(&pool)
        .await
        .expect("seed a newer generation owning the desired row");
        seed_accepted_op(
            &pool,
            "op-937-newer",
            "Volume",
            "vol-937-newer",
            "AttachVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        sqlx::query(
            "UPDATE operations SET correlation_id = 'vm=vm-target:prev=vm-prior' \
             WHERE operation_id = 'op-937-newer'",
        )
        .execute(&pool)
        .await
        .expect("seed attach correlation");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = network_policy_mock_agent(tonic::Status::ok(""));
        agent.set_stale_generation_refusal(
            "attach_volume",
            "stale generation for volume vol-937-newer: offered 1 is below journaled 2",
        );
        spawn_mock_lifecycle_agent(&pattern, "node-937-newer", agent);

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let (status, error_code, _, _, _, _) = op_row(&pool, "op-937-newer").await;
        assert_eq!(status, "Stale");
        assert_eq!(error_code.as_deref(), Some(STALE_GENERATION_ERROR_CODE));

        let attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-937-newer'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            attached.as_deref(),
            Some("vm-newer"),
            "the older refusal must not revert a newer generation's attachment"
        );
    }

    /// #937: a row a concurrent writer already terminalised (here the
    /// node-removal transaction's `Failed/NODE_REMOVED`) is never overwritten
    /// by the stale-generation path and its topology is not reverted.
    #[tokio::test]
    async fn stale_generation_does_not_overwrite_an_already_terminal_row() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-937-terminal").await;
        seed_vm(&pool, "vm-prior", "node-937-terminal").await;
        seed_vm(&pool, "vm-target", "node-937-terminal").await;
        seed_volume(&pool, "vol-937-terminal", "node-937-terminal").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-937-terminal', 1, 'Attached', 'vm-target')",
        )
        .execute(&pool)
        .await
        .expect("seed optimistic volume desired state");
        seed_accepted_op(
            &pool,
            "op-937-terminal",
            "Volume",
            "vol-937-terminal",
            "AttachVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        sqlx::query(
            "UPDATE operations \
             SET status = 'Failed', error_code = 'NODE_REMOVED', \
                 error_message = 'node node-937-terminal was removed', \
                 completed_at = '2026-01-01T00:00:01Z' \
             WHERE operation_id = 'op-937-terminal'",
        )
        .execute(&pool)
        .await
        .expect("simulate a concurrent node-removal terminalisation");

        let orchestrator = test_orchestrator(&pool, "/tmp/937-terminal-{node_id}.sock");
        let row = AcceptedOperationRow {
            operation_id: "op-937-terminal".into(),
            idempotency_key: "idem-op-937-terminal".into(),
            operation_type: "AttachVolume".into(),
            resource_kind: "Volume".into(),
            resource_id: "vol-937-terminal".into(),
            desired_generation: Some(1),
            expected_generation: None,
            node_id: Some("node-937-terminal".into()),
            correlation_id: Some("vm=vm-target:prev=vm-prior".into()),
            volume_storage_class: None,
            volume_capacity_bytes: None,
            volume_image_type: None,
            volume_migratable: None,
            volume_kind: None,
        };
        orchestrator
            .mark_stale_generation(
                &row,
                "stale generation for volume vol-937-terminal: offered 1 is below journaled 2",
                now_unix_ms(),
            )
            .await
            .expect("the guarded transition is a no-op, not an error");

        let (status, error_code, error_message, _, _, completed_at) =
            op_row(&pool, "op-937-terminal").await;
        assert_eq!(
            status, "Failed",
            "an already-terminal row must not be rewritten as Stale"
        );
        assert_eq!(error_code.as_deref(), Some("NODE_REMOVED"));
        assert_eq!(
            error_message.as_deref(),
            Some("node node-937-terminal was removed")
        );
        assert_eq!(completed_at.as_deref(), Some("2026-01-01T00:00:01Z"));

        let attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-937-terminal'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            attached.as_deref(),
            Some("vm-target"),
            "a no-op stale mark must not revert topology owned by the terminal writer"
        );
    }

    /// #801 control: an **unmarked** `failed_precondition` is deliberately
    /// not classified — several agent preconditions are explicitly
    /// retryable — so the row must take the ordinary retry arm. This is
    /// what keeps the marker from turning every precondition into a
    /// terminal result.
    #[tokio::test]
    async fn tick_retries_an_unmarked_precondition_refusal() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-precondition", "node-a").await;
        seed_lifecycle_op(
            &pool,
            "StopVm-precondition",
            "StopVm",
            "vm-precondition",
            100,
            "Accepted",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let mut agent = network_policy_mock_agent(tonic::Status::ok(""));
        agent.stop_status = tonic::Status::failed_precondition(
            "create for this VM is incomplete (in flight or inspect-required); \
             retry after it resolves",
        );
        spawn_mock_lifecycle_agent(&pattern, "node-a", agent);

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let (status, error_code, _, retry_count, next_retry_at, _) =
            op_row(&pool, "StopVm-precondition").await;
        assert_eq!(
            status, "RetryPending",
            "an unmarked precondition must stay retryable"
        );
        assert_ne!(
            error_code.as_deref(),
            Some(STALE_GENERATION_ERROR_CODE),
            "an unmarked precondition must not be classified as a fence refusal"
        );
        assert_eq!(retry_count, 1, "the retry arm must run");
        assert!(
            next_retry_at.is_some(),
            "a backoff must be scheduled for a retryable refusal"
        );
    }

    /// #801 control: a dispatch failure with no newer intent must still take
    /// the ordinary retry path — the re-check must never turn a transient
    /// error into a terminal `Stale`.
    #[tokio::test]
    async fn dispatch_failure_without_a_newer_intent_is_left_to_retry() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_lifecycle_op(
            &pool,
            "StopVm-current",
            "StopVm",
            "vm-current",
            100,
            "Running",
        )
        .await;

        let orchestrator = Orchestrator::new(
            pool.clone(),
            OperationRepository::new(pool.clone()),
            String::new(),
            "/kernel".to_string(),
            String::new(),
            NodeClientPool::new(),
            crate::convergence_metrics::new_shared(),
        );
        let row = claimed_lifecycle_row("StopVm-current", "StopVm", "vm-current", 100);
        assert!(
            !orchestrator.terminalise_if_superseded(&row).await,
            "the newest intent must fall through to the retry arm"
        );

        let (status, _, _, retry_count, _, _) = op_row(&pool, "StopVm-current").await;
        assert_eq!(status, "Running", "the row is left exactly as claimed");
        assert_eq!(retry_count, 0);
    }

    /// #798: a defensively NULL-generation row (current accept paths always
    /// stamp a generation) cannot be ordered against newer rows, so it must
    /// be kept and left to the agent's version guard rather than silently
    /// dropped.
    #[tokio::test]
    async fn supersession_keeps_rows_without_a_desired_generation() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-nogen", "node-a").await;
        seed_lifecycle_op(
            &pool,
            "StopVm-nogen",
            "StopVm",
            "vm-nogen",
            100,
            "RetryPending",
        )
        .await;
        sqlx::query(
            "UPDATE operations SET desired_generation = NULL WHERE operation_id = 'StopVm-nogen'",
        )
        .execute(&pool)
        .await
        .expect("clear generation");
        seed_lifecycle_op(
            &pool,
            "StartVm-new",
            "StartVm",
            "vm-nogen",
            101,
            "Succeeded",
        )
        .await;

        let orchestrator = Orchestrator::new(
            pool.clone(),
            OperationRepository::new(pool.clone()),
            String::new(),
            "/kernel".to_string(),
            String::new(),
            NodeClientPool::new(),
            crate::convergence_metrics::new_shared(),
        );
        let mut claimed = claimed_lifecycle_row("StopVm-nogen", "StopVm", "vm-nogen", 100);
        claimed.desired_generation = None;
        let kept = orchestrator
            .discard_superseded_lifecycle_ops(vec![claimed])
            .await;
        assert_eq!(
            kept.len(),
            1,
            "a row without a generation cannot be ordered and must survive"
        );
    }

    /// #798 review: `PauseVm`/`ResumeVm`/`PowerButtonVm` also write desired
    /// power state at acceptance and must participate in both directions.
    #[tokio::test]
    async fn pause_resume_and_power_button_participate_in_ordering() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-pause", "node-a").await;
        let orchestrator = Orchestrator::new(
            pool.clone(),
            OperationRepository::new(pool.clone()),
            String::new(),
            "/kernel".to_string(),
            String::new(),
            NodeClientPool::new(),
            crate::convergence_metrics::new_shared(),
        );

        for (older_op, older_gen, newer_op, newer_gen, vm_id) in [
            ("StopVm", 700, "PauseVm", 701, "vm-pause"),
            ("PauseVm", 710, "StartVm", 711, "vm-pause"),
            ("ResumeVm", 720, "PowerButtonVm", 721, "vm-pause"),
        ] {
            let older_id = format!("{older_op}-{older_gen}");
            let newer_id = format!("{newer_op}-{newer_gen}");
            seed_lifecycle_op(&pool, &older_id, older_op, vm_id, older_gen, "RetryPending").await;
            seed_lifecycle_op(&pool, &newer_id, newer_op, vm_id, newer_gen, "Succeeded").await;
            let kept = orchestrator
                .discard_superseded_lifecycle_ops(vec![claimed_lifecycle_row(
                    &older_id, older_op, vm_id, older_gen,
                )])
                .await;
            assert!(
                kept.is_empty(),
                "{newer_op} must supersede the older {older_op}"
            );
        }
    }

    /// #355 DP4 (PR 3): the VM spec fragment carries the network's
    /// firewall policy snapshot AS-IS — an empty ruleset (`[]` = no
    /// user rules) rides the spec too, and the Core executor's attach
    /// path resolves it (and a never-set snapshot) to the shared
    /// BASELINE (DHCP/DNS/conntrack allows + default-deny). The
    /// pre-DP4 filter here is what left rule-less networks
    /// unfiltered.
    #[tokio::test]
    async fn build_agent_vm_spec_carries_network_firewall_policy_snapshot() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-spec", "node-a").await;
        let policy = r#"[{"direction":"inbound","action":"accept","protocol":"icmp"}]"#;
        for (idx, (network_id, rules)) in [("net-with-policy", policy), ("net-bare", "[]")]
            .into_iter()
            .enumerate()
        {
            seed_network(&pool, network_id, "node-a").await;
            sqlx::query(
                "INSERT INTO network_desired_state \
                 (network_id, desired_generation, desired_status, cidr, gateway, dhcp_enabled, \
                  ipam_mode, is_default, firewall_rules_json) \
                 VALUES (?, 1, 'Pending', '10.200.0.0/24', '10.200.0.1', 1, 'internal', 0, ?)",
            )
            .bind(network_id)
            .bind(rules)
            .execute(&pool)
            .await
            .expect("seed network desired state");
            sqlx::query(
                "INSERT INTO vm_nic_desired_state (nic_id, vm_id, network_id, mac_address) \
                 VALUES (?, 'vm-spec', ?, ?)",
            )
            .bind(format!("nic-{network_id}"))
            .bind(network_id)
            .bind(format!("02:00:00:00:00:{idx:02x}"))
            .execute(&pool)
            .await
            .expect("seed vm nic");
        }

        let orchestrator = Orchestrator::new(
            pool.clone(),
            OperationRepository::new(pool.clone()),
            String::new(),
            "/kernel".to_string(),
            String::new(),
            NodeClientPool::new(),
            crate::convergence_metrics::new_shared(),
        );
        let spec_json = orchestrator
            .build_agent_vm_spec("vm-spec")
            .await
            .expect("build agent vm spec");
        let spec: serde_json::Value = serde_json::from_str(&spec_json).expect("spec json");
        let nics = spec["nics"].as_array().expect("nics array");
        assert_eq!(nics.len(), 2, "both nics must ride the spec: {spec}");

        let by_network = |id: &str| {
            nics.iter()
                .find(|n| n["network_id"] == id)
                .unwrap_or_else(|| panic!("nic for {id} missing: {spec}"))
                .clone()
        };
        assert_eq!(
            by_network("net-with-policy")["firewall_policy_json"].as_str(),
            Some(policy),
            "a non-empty policy snapshot must ride the spec"
        );
        assert_eq!(
            by_network("net-bare")["firewall_policy_json"].as_str(),
            Some("[]"),
            "an empty ruleset rides the spec AS-IS (#355 DP4): the Core executor's \
             attach path resolves it to the shared baseline + default-deny — the \
             pre-DP4 filter here is what left rule-less networks unfiltered"
        );
    }

    /// G5 (prompt-06 task 2): the vsock opt-in rides the agent spec ONLY
    /// when the VM was created with it, and carries ONLY the marker —
    /// the CID and host socket path are node-authority runtime state,
    /// never control-plane fields. A VM that did not opt in produces a
    /// spec byte-shaped like a pre-G5 one (no vsock key at all).
    #[tokio::test]
    async fn build_agent_vm_spec_emits_the_vsock_opt_in_only_when_enabled() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-vsock-on", "node-a").await;
        seed_vm(&pool, "vm-vsock-off", "node-a").await;
        sqlx::query("UPDATE vm_desired_state SET vsock_enabled = 1 WHERE vm_id = 'vm-vsock-on'")
            .execute(&pool)
            .await
            .expect("opt the vm in");

        let orchestrator = Orchestrator::new(
            pool.clone(),
            OperationRepository::new(pool.clone()),
            String::new(),
            "/kernel".to_string(),
            String::new(),
            NodeClientPool::new(),
            crate::convergence_metrics::new_shared(),
        );

        let spec_json = orchestrator
            .build_agent_vm_spec("vm-vsock-on")
            .await
            .expect("build agent vm spec (opted in)");
        let spec: serde_json::Value = serde_json::from_str(&spec_json).expect("spec json");
        assert_eq!(
            spec["vsock"]["enabled"],
            serde_json::json!(true),
            "the opt-in must ride the spec: {spec}"
        );
        assert_eq!(
            spec["vsock"].as_object().expect("vsock object").len(),
            1,
            "the spec carries ONLY the marker — no cid/socket (node state): {spec}"
        );

        let spec_json = orchestrator
            .build_agent_vm_spec("vm-vsock-off")
            .await
            .expect("build agent vm spec (opted out)");
        let spec: serde_json::Value = serde_json::from_str(&spec_json).expect("spec json");
        assert!(
            spec.get("vsock").is_none(),
            "no opt-in, no key — the spec stays byte-shaped like a pre-G5 one: {spec}"
        );
    }

    /// End-to-end check that the production claim SQL atomically:
    ///   1. transitions Accepted -> Running, and
    ///   2. resolves `node_id` for VM, volume, and network operations,
    /// all within a single statement (no follow-up SELECTs needed).
    #[tokio::test]
    async fn claim_returning_resolves_node_id_for_mixed_resources() {
        let pool = create_test_pool().await;

        seed_node(&pool, "node-a").await;
        seed_node(&pool, "node-b").await;
        seed_node(&pool, "node-c").await;

        seed_vm(&pool, "vm-1", "node-a").await;
        seed_volume(&pool, "vol-1", "node-b").await;
        seed_network(&pool, "net-1", "node-c").await;

        // requested_at varies so we can assert ORDER BY requested_at ASC ordering survives.
        seed_accepted_op(
            &pool,
            "op-vm",
            "Vm",
            "vm-1",
            "StartVm",
            "2026-01-01T00:00:01Z",
        )
        .await;
        seed_accepted_op(
            &pool,
            "op-vol",
            "Volume",
            "vol-1",
            "AttachVolume",
            "2026-01-01T00:00:02Z",
        )
        .await;
        seed_accepted_op(
            &pool,
            "op-net",
            "Network",
            "net-1",
            "StartNetwork",
            "2026-01-01T00:00:03Z",
        )
        .await;
        // Operation whose resource_id matches no resource → node_id must be NULL.
        seed_accepted_op(
            &pool,
            "op-orphan",
            "Vm",
            "ghost",
            "StartVm",
            "2026-01-01T00:00:04Z",
        )
        .await;

        let rows = sqlx::query_as::<_, AcceptedOperationRow>(CLAIM_ACCEPTED_SQL)
            .fetch_all(&pool)
            .await
            .expect("claim query must succeed: SQLite supports correlated subqueries in RETURNING");

        // All four Accepted ops should be claimed in one statement.
        assert_eq!(rows.len(), 4, "expected all Accepted ops claimed");

        // RETURNING does not guarantee order, so look up by operation_id.
        let by_id: std::collections::HashMap<&str, &AcceptedOperationRow> =
            rows.iter().map(|r| (r.operation_id.as_str(), r)).collect();

        assert_eq!(
            by_id["op-vm"].node_id.as_deref(),
            Some("node-a"),
            "VM op should resolve node_id from vm_desired_state.target_node_id"
        );
        assert_eq!(
            by_id["op-vol"].node_id.as_deref(),
            Some("node-b"),
            "Volume op should resolve node_id from volumes.node_id"
        );
        assert_eq!(
            by_id["op-net"].node_id.as_deref(),
            Some("node-c"),
            "Network op should resolve node_id from networks.node_id"
        );
        assert!(
            by_id["op-orphan"].node_id.is_none(),
            "orphan op (no matching resource) must yield NULL node_id"
        );

        // Confirm the UPDATE actually transitioned the rows to Running.
        let still_accepted: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE status = 'Accepted'")
                .fetch_one(&pool)
                .await
                .expect("count");
        assert_eq!(still_accepted, 0, "all Accepted ops should now be Running");

        let now_running: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE status = 'Running'")
                .fetch_one(&pool)
                .await
                .expect("count");
        assert_eq!(now_running, 4);
    }

    /// Subsequent ticks must not re-claim rows already moved to Running.
    /// This guards against accidental loosening of the WHERE-IN subquery.
    #[tokio::test]
    async fn claim_does_not_reclaim_running_rows() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-1", "node-a").await;
        seed_accepted_op(
            &pool,
            "op-1",
            "Vm",
            "vm-1",
            "StartVm",
            "2026-01-01T00:00:00Z",
        )
        .await;

        let first = sqlx::query_as::<_, AcceptedOperationRow>(CLAIM_ACCEPTED_SQL)
            .fetch_all(&pool)
            .await
            .expect("first claim");
        assert_eq!(first.len(), 1);

        let second = sqlx::query_as::<_, AcceptedOperationRow>(CLAIM_ACCEPTED_SQL)
            .fetch_all(&pool)
            .await
            .expect("second claim");
        assert!(
            second.is_empty(),
            "second tick must not reclaim already-Running rows"
        );
    }

    // ============================================================
    // #379 PR 2 — CP class carry (A5 spec, A8 attach dispatch)
    // ============================================================

    /// #379 PR 2 (A5): `build_agent_vm_spec` embeds each volume's
    /// storage class under the key the agent's `DiskSpec` parser reads —
    /// a NULL class OMITS the key (the agent's "local" default applies;
    /// the string is never materialized), a set class rides verbatim.
    #[tokio::test]
    async fn build_agent_vm_spec_embeds_volume_backend_class() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-spec-cls", "node-a").await;
        for (volume_id, class) in [("vol-cls-lvm", Some("lvm")), ("vol-cls-null", None)] {
            sqlx::query(
                "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, storage_class) \
                 VALUES (?, 'node-a', ?, 1024, ?)",
            )
            .bind(volume_id)
            .bind(format!("Vol {volume_id}"))
            .bind(class)
            .execute(&pool)
            .await
            .expect("seed volume");
            sqlx::query(
                "INSERT INTO volume_desired_state \
                 (volume_id, desired_generation, desired_status, attached_vm_id, read_only) \
                 VALUES (?, 1, 'Pending', 'vm-spec-cls', 0)",
            )
            .bind(volume_id)
            .execute(&pool)
            .await
            .expect("seed volume desired state");
        }

        let orchestrator = Orchestrator::new(
            pool.clone(),
            OperationRepository::new(pool.clone()),
            String::new(),
            "/kernel".to_string(),
            String::new(),
            NodeClientPool::new(),
            crate::convergence_metrics::new_shared(),
        );
        let spec_json = orchestrator
            .build_agent_vm_spec("vm-spec-cls")
            .await
            .expect("build agent vm spec");
        let spec: serde_json::Value = serde_json::from_str(&spec_json).expect("spec json");
        let disks = spec["disks"].as_array().expect("disks array");
        assert_eq!(disks.len(), 2, "both disks must ride the spec: {spec}");

        let by_volume = |id: &str| {
            disks
                .iter()
                .find(|d| d["volume_id"] == id)
                .unwrap_or_else(|| panic!("disk for {id} missing: {spec}"))
                .clone()
        };
        assert_eq!(
            by_volume("vol-cls-lvm")["backend_class"].as_str(),
            Some("lvm"),
            "a set class must ride the spec verbatim: {spec}"
        );
        assert!(
            by_volume("vol-cls-null").get("backend_class").is_none(),
            "a NULL class must OMIT the key (never materialize 'local'): {spec}"
        );
    }

    /// Multi-host dispatch must not reject a seed image that exists only on the
    /// target node. The control plane cannot see that filesystem; the agent's
    /// reconciler owns the existence check and backoff.
    #[tokio::test]
    async fn build_agent_vm_spec_does_not_stat_a_seed_image_on_multi_host() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-multihost-seed", "node-a").await;
        let missing = format!("/tmp/chv-e01-missing-seed-{}.img", std::process::id());
        sqlx::query("UPDATE vm_desired_state SET image_ref = ? WHERE vm_id = ?")
            .bind(&missing)
            .bind("vm-multihost-seed")
            .execute(&pool)
            .await
            .expect("set image_ref");

        let orchestrator = Orchestrator::new(
            pool.clone(),
            OperationRepository::new(pool.clone()),
            AgentTransportConfig {
                require_tcp: true,
                ..Default::default()
            },
            "/kernel".to_string(),
            String::new(),
            NodeClientPool::new(),
            crate::convergence_metrics::new_shared(),
        );
        let spec_json = orchestrator
            .build_agent_vm_spec("vm-multihost-seed")
            .await
            .expect("multi-host must not fail on a local seed-image stat");
        let spec: serde_json::Value = serde_json::from_str(&spec_json).expect("spec json");
        assert_eq!(
            spec["disk_seed_path"].as_str(),
            Some(missing.as_str()),
            "the resolved seed still rides the spec for the agent: {spec}"
        );
    }

    /// The all-in-one path keeps its early, local refusal: it shares a
    /// filesystem with the agent, so a missing seed is a permanent request
    /// error, not something to retry.
    #[tokio::test]
    async fn build_agent_vm_spec_refuses_a_missing_seed_image_on_single_host() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-singlehost-seed", "node-a").await;
        let missing = format!("/tmp/chv-e01-missing-seed-{}.img", std::process::id());
        sqlx::query("UPDATE vm_desired_state SET image_ref = ? WHERE vm_id = ?")
            .bind(&missing)
            .bind("vm-singlehost-seed")
            .execute(&pool)
            .await
            .expect("set image_ref");

        let orchestrator = Orchestrator::new(
            pool.clone(),
            OperationRepository::new(pool.clone()),
            String::new(),
            "/kernel".to_string(),
            String::new(),
            NodeClientPool::new(),
            crate::convergence_metrics::new_shared(),
        );
        let err = orchestrator
            .build_agent_vm_spec("vm-singlehost-seed")
            .await
            .expect_err("single-host must refuse a missing seed image");
        assert!(
            err.to_string().contains("image file not found"),
            "expected the local seed refusal, got: {err}"
        );
    }

    /// #379 PR 2 (A5 wire hardening): byte-level pin — a classless
    /// `AgentDiskSpec` serializes to EXACTLY the pre-PR2 bytes (the
    /// new field is `skip_serializing_if`-omitted), so an old agent's
    /// serde-tolerant `DiskSpec` receives an unchanged spec. The JSON
    /// assertions above check semantics; this pins the raw bytes.
    #[test]
    fn agent_disk_spec_classless_serialization_is_byte_identical_to_pre_pr2() {
        let spec = AgentDiskSpec {
            volume_id: "vol-1".to_string(),
            read_only: false,
            size_bytes: Some(1024),
            backend_class: None,
            image_type: None,
            nfs: None,
            direct: None,
            lease_purpose: None,
        };
        assert_eq!(
            serde_json::to_vec(&spec).unwrap(),
            br#"{"volume_id":"vol-1","read_only":false,"size_bytes":1024}"#.to_vec(),
            "a NULL class must not change the wire bytes an old agent receives"
        );

        // E07.2b: a non-nfs class still omits the new key entirely, so its
        // bytes are exactly the pre-E07 shape.
        let lvm = AgentDiskSpec {
            volume_id: "vol-1".to_string(),
            read_only: false,
            size_bytes: Some(1024),
            backend_class: Some("lvm".to_string()),
            image_type: None,
            nfs: None,
            direct: None,
            lease_purpose: None,
        };
        assert_eq!(
            serde_json::to_vec(&lvm).unwrap(),
            br#"{"volume_id":"vol-1","read_only":false,"size_bytes":1024,"backend_class":"lvm"}"#
                .to_vec(),
            "a non-nfs class must not grow an nfs key"
        );

        // #984: a non-nfs qcow2 volume declares the format at the top
        // level; the raw case (above) stays key-free.
        let local_qcow2 = AgentDiskSpec {
            volume_id: "vol-1".to_string(),
            read_only: false,
            size_bytes: Some(1024),
            backend_class: Some("local".to_string()),
            image_type: Some("qcow2".to_string()),
            nfs: None,
            direct: None,
            lease_purpose: None,
        };
        assert_eq!(
            serde_json::to_vec(&local_qcow2).unwrap(),
            br#"{"volume_id":"vol-1","read_only":false,"size_bytes":1024,"backend_class":"local","image_type":"qcow2"}"#.to_vec(),
            "a non-nfs qcow2 disk must carry the declared image_type"
        );

        // And a migratable `nfs` disk carries the exact export identity
        // block plus E07.2d's O_DIRECT flag (migratable ⇒ raw ⇒ direct).
        let nfs = AgentDiskSpec {
            volume_id: "vol-1".to_string(),
            read_only: false,
            size_bytes: Some(1024),
            backend_class: Some("nfs".to_string()),
            image_type: None,
            nfs: Some(AgentNfsSpec {
                mount_path: "/mnt/chv-shared".to_string(),
                fsid: "00000000000000ab".to_string(),
                image_type: "raw".to_string(),
                migratable: true,
            }),
            direct: Some(true),
            lease_purpose: None,
        };
        assert_eq!(
            serde_json::to_vec(&nfs).unwrap(),
            br#"{"volume_id":"vol-1","read_only":false,"size_bytes":1024,"backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true},"direct":true}"#.to_vec(),
            "a migratable nfs disk must carry direct:true after the nfs block"
        );

        // A NON-migratable `nfs` disk omits `direct` entirely: absence is
        // the documented buffered default, never `"direct":false`.
        let nfs_static = AgentDiskSpec {
            volume_id: "vol-1".to_string(),
            read_only: false,
            size_bytes: Some(1024),
            backend_class: Some("nfs".to_string()),
            image_type: None,
            nfs: Some(AgentNfsSpec {
                mount_path: "/mnt/chv-shared".to_string(),
                fsid: "00000000000000ab".to_string(),
                image_type: "qcow2".to_string(),
                migratable: false,
            }),
            direct: None,
            lease_purpose: None,
        };
        assert_eq!(
            serde_json::to_vec(&nfs_static).unwrap(),
            br#"{"volume_id":"vol-1","read_only":false,"size_bytes":1024,"backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"qcow2","migratable":false}}"#.to_vec(),
            "a non-migratable nfs disk must not grow a direct key"
        );
    }

    /// E07.2b: a VM with an `nfs` disk must re-check the target node's
    /// facts at dispatch and shape the export identity from them + the
    /// volume row. Missing facts fail the spec build (so no agent call is
    /// made); fresh facts produce the exact block.
    #[tokio::test]
    async fn build_agent_vm_spec_shapes_nfs_identity_and_requires_fresh_facts() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-nfs").await;
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, storage_classes) \
             VALUES ('node-nfs', 'x86_64', 1, 1024, '[\"nfs\"]')",
        )
        .execute(&pool)
        .await
        .expect("seed nfs inventory");
        seed_vm(&pool, "vm-nfs", "node-nfs").await;
        sqlx::query(
            "INSERT INTO volumes \
             (volume_id, node_id, display_name, capacity_bytes, storage_class, image_type, migratable) \
             VALUES ('vol-nfs', 'node-nfs', 'Vol vol-nfs', 1024, 'nfs', 'raw', 1)",
        )
        .execute(&pool)
        .await
        .expect("seed nfs volume");
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-nfs', 1, 'Attached', 'vm-nfs')",
        )
        .execute(&pool)
        .await
        .expect("seed nfs attachment");
        // E07.2d: the same VM also carries a NON-migratable nfs volume,
        // the explicit opt-out: its disk must omit `direct` entirely.
        sqlx::query(
            "INSERT INTO volumes \
             (volume_id, node_id, display_name, capacity_bytes, storage_class, image_type, migratable) \
             VALUES ('vol-nfs-static', 'node-nfs', 'Vol vol-nfs-static', 1024, 'nfs', 'qcow2', 0)",
        )
        .execute(&pool)
        .await
        .expect("seed non-migratable nfs volume");
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-nfs-static', 1, 'Attached', 'vm-nfs')",
        )
        .execute(&pool)
        .await
        .expect("seed non-migratable nfs attachment");

        let orchestrator = crate::Orchestrator::new(
            pool.clone(),
            chv_controlplane_store::OperationRepository::new(pool.clone()),
            "/tmp/chv-{node_id}.sock".to_string(),
            "/var/lib/chv/vmlinux".to_string(),
            "/var/lib/chv/CLOUDHV.fd".to_string(),
            crate::NodeClientPool::new(),
            crate::convergence_metrics::new_shared(),
        );

        let err = orchestrator
            .build_agent_vm_spec("vm-nfs")
            .await
            .expect_err("missing nfs facts must fail the spec build");
        assert!(
            err.to_string().contains("NFS_FACTS_STALE"),
            "the refusal must carry the greppable code: {err}"
        );

        NfsMountRepository::new(pool.clone())
            .upsert(&NfsMountInput {
                node_id: NodeId::new("node-nfs").unwrap(),
                mount_path: "/mnt/chv-shared".into(),
                export_source: "10.0.0.5:/export/chv".into(),
                fsid: "00000000000000ab".into(),
                fstype: "nfs4".into(),
                version: "4.1".into(),
                options: Some("rw,vers=4.1,hard".into()),
                writable: true,
                sparse_capable: true,
                uid: None,
                gid: None,
                capacity_bytes: 1,
                available_bytes: 1,
                validated_unix_ms: chv_common::now_unix_ms(),
                status: NfsMountStatus::Ok,
                detail: None,
            })
            .await
            .expect("seed fresh nfs facts");

        let spec_json = orchestrator
            .build_agent_vm_spec("vm-nfs")
            .await
            .expect("fresh facts must build the spec");
        let spec: serde_json::Value = serde_json::from_str(&spec_json).unwrap();
        let disks = spec["disks"].as_array().expect("disks array");
        let by_volume = |id: &str| {
            disks
                .iter()
                .find(|d| d["volume_id"] == id)
                .unwrap_or_else(|| panic!("disk for {id} missing: {spec}"))
        };
        let disk = by_volume("vol-nfs");
        assert_eq!(disk["backend_class"], "nfs");
        assert_eq!(disk["nfs"]["mount_path"], "/mnt/chv-shared");
        assert_eq!(disk["nfs"]["fsid"], "00000000000000ab");
        assert_eq!(disk["nfs"]["image_type"], "raw");
        assert_eq!(disk["nfs"]["migratable"], true);
        // E07.2d: a migratable nfs disk is opened with O_DIRECT.
        assert_eq!(
            disk["direct"],
            serde_json::json!(true),
            "a migratable nfs disk must carry direct:true: {spec}"
        );
        // ... and a non-migratable one omits the key entirely (never
        // `"direct":false`) — the agent's buffered default.
        let static_disk = by_volume("vol-nfs-static");
        assert!(
            static_disk.get("direct").is_none(),
            "a non-migratable nfs disk must omit the direct key: {spec}"
        );
    }

    /// E07.2d defence in depth (ADR-031 §3): a `migratable` volume whose
    /// row says `qcow2` (only possible via a hand-edited row — the BFF
    /// refuses the pair at accept) fails the dispatch with the stable
    /// `NFS_WRONG_IMAGE_TYPE:` reason, before any agent call. It fails
    /// ahead of the nfs-facts check: the pair is permanently wrong, so a
    /// stale-facts retry code must not mask it.
    #[tokio::test]
    async fn build_agent_vm_spec_refuses_migratable_qcow2_disk() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-nfs").await;
        seed_vm(&pool, "vm-bad-format", "node-nfs").await;
        sqlx::query(
            "INSERT INTO volumes \
             (volume_id, node_id, display_name, capacity_bytes, storage_class, image_type, migratable) \
             VALUES ('vol-bad', 'node-nfs', 'Vol vol-bad', 1024, 'nfs', 'qcow2', 1)",
        )
        .execute(&pool)
        .await
        .expect("seed hand-edited volume row");
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-bad', 1, 'Attached', 'vm-bad-format')",
        )
        .execute(&pool)
        .await
        .expect("seed attachment");

        let orchestrator = crate::Orchestrator::new(
            pool.clone(),
            chv_controlplane_store::OperationRepository::new(pool.clone()),
            "/tmp/chv-{node_id}.sock".to_string(),
            "/var/lib/chv/vmlinux".to_string(),
            "/var/lib/chv/CLOUDHV.fd".to_string(),
            crate::NodeClientPool::new(),
            crate::convergence_metrics::new_shared(),
        );

        let err = orchestrator
            .build_agent_vm_spec("vm-bad-format")
            .await
            .expect_err("a migratable qcow2 row must fail the dispatch");
        assert!(
            err.to_string().starts_with("invalid argument")
                && err.to_string().contains("NFS_WRONG_IMAGE_TYPE:"),
            "the refusal must carry the stable code: {err}"
        );
        assert!(
            err.to_string().contains("vol-bad"),
            "the refusal must name the volume: {err}"
        );
    }

    /// E07.3 defence in depth: a `read_only` `nfs` volume has no supported
    /// shared-reader authority in v1. Honouring it would either take the
    /// writer's lease or fake a non-write grant, so the dispatch fails with
    /// the stable `NFS_READ_ONLY_UNSUPPORTED:` reason before the nfs-facts
    /// fetch and any agent call.
    #[tokio::test]
    async fn build_agent_vm_spec_refuses_read_only_nfs_disk() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-nfs-ro").await;
        seed_vm(&pool, "vm-ro-nfs", "node-nfs-ro").await;
        sqlx::query(
            "INSERT INTO volumes \
             (volume_id, node_id, display_name, capacity_bytes, storage_class, image_type, migratable) \
             VALUES ('vol-ro', 'node-nfs-ro', 'Vol vol-ro', 1024, 'nfs', 'raw', 1)",
        )
        .execute(&pool)
        .await
        .expect("seed read-only nfs volume row");
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id, read_only) \
             VALUES ('vol-ro', 1, 'Attached', 'vm-ro-nfs', 1)",
        )
        .execute(&pool)
        .await
        .expect("seed read-only attachment");

        let orchestrator = crate::Orchestrator::new(
            pool.clone(),
            chv_controlplane_store::OperationRepository::new(pool.clone()),
            "/tmp/chv-{node_id}.sock".to_string(),
            "/var/lib/chv/vmlinux".to_string(),
            "/var/lib/chv/CLOUDHV.fd".to_string(),
            crate::NodeClientPool::new(),
            crate::convergence_metrics::new_shared(),
        );

        // No nfs facts are seeded: a facts check that ran first would fail
        // with a stale/unavailable-facts code instead of this refusal.
        let err = orchestrator
            .build_agent_vm_spec("vm-ro-nfs")
            .await
            .expect_err("a read-only nfs disk must fail the dispatch");
        assert!(
            err.to_string().starts_with("invalid argument")
                && err.to_string().contains("NFS_READ_ONLY_UNSUPPORTED:"),
            "the refusal must carry the stable code: {err}"
        );
        assert!(
            err.to_string().contains("vol-ro"),
            "the refusal must name the volume: {err}"
        );
    }

    /// #379 PR 2 (A8): the claim query resolves the volume's storage
    /// class in the same statement — Some for a class-carrying volume,
    /// NULL for a class-less volume and for non-volume ops.
    #[tokio::test]
    async fn claim_returning_resolves_volume_storage_class() {
        let pool = create_test_pool().await;

        seed_node(&pool, "node-a").await;
        seed_node(&pool, "node-b").await;
        seed_vm(&pool, "vm-1", "node-a").await;
        seed_volume(&pool, "vol-bare", "node-b").await;
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, storage_class) \
             VALUES ('vol-lvm', 'node-b', 'Vol vol-lvm', 1024, 'lvm')",
        )
        .execute(&pool)
        .await
        .expect("seed class-carrying volume");
        // #533: a standalone 'data' volume (the #513 DP8 stamp), so the
        // claim's kind resolution is pinned beside the class's.
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, volume_kind) \
             VALUES ('vol-std', 'node-b', 'Vol vol-std', 1024, 'data')",
        )
        .execute(&pool)
        .await
        .expect("seed standalone volume");

        seed_accepted_op(
            &pool,
            "op-vol-lvm",
            "Volume",
            "vol-lvm",
            "AttachVolume",
            "2026-01-01T00:00:01Z",
        )
        .await;
        seed_accepted_op(
            &pool,
            "op-vol-bare",
            "Volume",
            "vol-bare",
            "AttachVolume",
            "2026-01-01T00:00:02Z",
        )
        .await;
        seed_accepted_op(
            &pool,
            "op-vol-std",
            "Volume",
            "vol-std",
            "AttachVolume",
            "2026-01-01T00:00:03Z",
        )
        .await;
        seed_accepted_op(
            &pool,
            "op-vm",
            "Vm",
            "vm-1",
            "StartVm",
            "2026-01-01T00:00:04Z",
        )
        .await;

        let rows = sqlx::query_as::<_, AcceptedOperationRow>(CLAIM_ACCEPTED_SQL)
            .fetch_all(&pool)
            .await
            .expect("claim query must succeed");

        let by_id: std::collections::HashMap<&str, &AcceptedOperationRow> =
            rows.iter().map(|r| (r.operation_id.as_str(), r)).collect();
        assert_eq!(
            by_id["op-vol-lvm"].volume_storage_class.as_deref(),
            Some("lvm"),
            "a class-carrying volume resolves its class in the claim"
        );
        assert_eq!(
            by_id["op-vol-bare"].volume_storage_class, None,
            "a class-less volume resolves NULL (the local default)"
        );
        assert_eq!(
            by_id["op-vm"].volume_storage_class, None,
            "a non-volume op resolves NULL"
        );
        // #533: the kind rides the same claim statement — Some("data")
        // only for the #513 standalone stamp, NULL for embedded
        // volumes and non-volume ops.
        assert_eq!(
            by_id["op-vol-std"].volume_kind.as_deref(),
            Some("data"),
            "a standalone volume resolves its kind in the claim (#533's locator discriminator)"
        );
        assert_eq!(
            by_id["op-vol-lvm"].volume_kind, None,
            "an embedded volume resolves a NULL kind"
        );
        assert_eq!(
            by_id["op-vm"].volume_kind, None,
            "a non-volume op resolves a NULL kind"
        );
    }

    /// #379 PR 2 (A8) + the clone carry: the AttachVolume dispatch
    /// populates `volume_spec_json` from the volume's class —
    /// `{"backend_class":"lvm"}` for a class-carrying volume, and `{}`
    /// (the empty JSON object) for a NULL-class volume. PR 2 pinned the
    /// NULL-class leg as byte-exact EMPTY bytes but disclosed that they
    /// fail the agent's A4 JSON parse (EOF on empty input); PR 3 (DP5)
    /// corrects the leg to `{}` so a NULL-class attach actually reaches
    /// the open — still no keys, still no materialized `"local"`. The
    /// class-carrying volume is a #501 CLONE TARGET (the clone copies
    /// `storage_class` from the source), pinning that a clone of a
    /// class-carrying volume dispatches with the class.
    #[tokio::test]
    async fn attach_volume_dispatch_carries_the_volume_class() {
        use crate::lifecycle::LifecycleService as _;
        use chv_controlplane_store::{DesiredStateRepository, EventRepository, NodeRepository};
        use chv_controlplane_types::domain::{Generation, NodeId, ResourceId};

        let pool = create_test_pool().await;
        seed_node(&pool, "node-att").await;

        // A class-carrying source volume, cloned through the real #501
        // transaction so the target row is exactly what production
        // materializes (storage_class copied from the source).
        let clone_service = crate::lifecycle::LifecycleServiceImplementation::new(
            NodeRepository::new(pool.clone()),
            OperationRepository::new(pool.clone()),
            EventRepository::new(pool.clone()),
            DesiredStateRepository::new(pool.clone()),
        );
        DesiredStateRepository::new(pool.clone())
            .upsert_volume(
                &chv_controlplane_store::VolumeDesiredStateInput {
                    volume_id: ResourceId::new("vol-clone-src").unwrap(),
                    node_id: Some(NodeId::new("node-att").unwrap()),
                    display_name: "vol-clone-src".into(),
                    capacity_bytes: 1024,
                    volume_kind: Some("disk".into()),
                    storage_class: Some("lvm".into()),
                    owner_id: Some("user-att".into()),
                    desired_generation: Generation::new(1),
                    desired_status: None,
                    requested_by: Some("test-user".into()),
                    updated_by: None,
                    attached_vm_id: None,
                    attachment_mode: None,
                    device_name: None,
                    read_only: false,
                    resize_to_bytes: None,
                    snapshot_op: None,
                    snapshot_name: None,
                    clone_source_volume_id: None,
                    image_type: None,
                    migratable: None,
                    requested_unix_ms: 1000,
                },
                None,
            )
            .await
            .unwrap();
        let ack = clone_service
            .clone_volume(
                proto::CloneVolumeRequest {
                    meta: Some(proto::RequestMeta {
                        operation_id: "op-clone-src".into(),
                        requested_by: "test-user".into(),
                        target_node_id: "node-att".into(),
                        desired_state_version: "1".into(),
                        request_unix_ms: 1000,
                    }),
                    node_id: "node-att".into(),
                    source_volume_id: "vol-clone-src".into(),
                    target_volume_id: "vol-clone-dst".into(),
                },
                None,
            )
            .await
            .expect("clone must be accepted");
        assert_eq!(
            ack.result.expect("ack result").status,
            "OK",
            "clone must be accepted"
        );
        let cloned_class: Option<String> = sqlx::query_scalar(
            "SELECT storage_class FROM volumes WHERE volume_id = 'vol-clone-dst'",
        )
        .fetch_one(&pool)
        .await
        .expect("clone target row");
        assert_eq!(
            cloned_class.as_deref(),
            Some("lvm"),
            "the #501 clone must copy the source's class (#384/#501 pin, restated for #379)"
        );

        // A NULL-class volume for the empty-object spec_json leg (the
        // PR 3 `{}` correction of PR 2's empty-bytes pin).
        seed_volume(&pool, "vol-bare", "node-att").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id, read_only) \
             VALUES ('vol-bare', 1, 'Pending', NULL, 0)",
        )
        .execute(&pool)
        .await
        .expect("seed volume desired state");

        for (op_id, volume_id) in [("op-att-cls", "vol-clone-dst"), ("op-att-bare", "vol-bare")] {
            sqlx::query(
                "INSERT INTO operations \
                 (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
                  desired_generation, correlation_id, requested_at, updated_at) \
                 VALUES (?, ?, 'Volume', ?, 'AttachVolume', 'Accepted', 1, 'vm=vm-att', \
                  '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            )
            .bind(op_id)
            .bind(format!("idem-{op_id}"))
            .bind(volume_id)
            .execute(&pool)
            .await
            .expect("seed attach op");
        }

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            create_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-att", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let calls = agent.attach_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 2, "both attach ops dispatched: {calls:?}");
        let spec_json_for = |volume_id: &str| {
            calls
                .iter()
                .find(|c| c.volume.as_ref().map(|v| v.volume_id.as_str()) == Some(volume_id))
                .unwrap_or_else(|| panic!("no attach dispatch for {volume_id}: {calls:?}"))
                .volume
                .clone()
                .unwrap()
                .volume_spec_json
        };
        assert_eq!(
            spec_json_for("vol-clone-dst"),
            br#"{"backend_class":"lvm"}"#.to_vec(),
            "a class-carrying volume's attach must carry exactly the class key"
        );
        assert_eq!(
            spec_json_for("vol-bare"),
            b"{}".to_vec(),
            "a NULL-class volume's attach must carry the empty JSON object (PR 3 correction: parseable, key-free, defaults at the agent)"
        );

        // Both ops converged on the OK ack.
        for op_id in ["op-att-cls", "op-att-bare"] {
            let status: String =
                sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
                    .bind(op_id)
                    .fetch_one(&pool)
                    .await
                    .expect("op status");
            assert_eq!(status, "Succeeded", "{op_id} must converge");
        }
    }

    /// #935: an accepted `ResizeVolume` must carry the requested size in
    /// `operations.correlation_id` and dispatch it. Before the fix the size
    /// lived only in the idempotency discriminator, so the column stayed NULL
    /// and the orchestrator dispatched a resize to zero bytes.
    #[tokio::test]
    async fn resize_volume_accept_dispatches_the_requested_size() {
        use crate::lifecycle::LifecycleService as _;
        use chv_controlplane_store::{DesiredStateRepository, EventRepository, NodeRepository};

        let pool = create_test_pool().await;
        seed_node(&pool, "node-resize-935").await;
        seed_volume(&pool, "vol-resize-935", "node-resize-935").await;

        let lifecycle = crate::lifecycle::LifecycleServiceImplementation::new(
            NodeRepository::new(pool.clone()),
            OperationRepository::new(pool.clone()),
            EventRepository::new(pool.clone()),
            DesiredStateRepository::new(pool.clone()),
        );
        let requested_size = 42 * 1024 * 1024 * 1024_u64;
        let ack = lifecycle
            .resize_volume(
                proto::ResizeVolumeRequest {
                    meta: Some(proto::RequestMeta {
                        operation_id: String::new(),
                        requested_by: "test".into(),
                        target_node_id: "node-resize-935".into(),
                        desired_state_version: "1".into(),
                        request_unix_ms: 1000,
                    }),
                    node_id: "node-resize-935".into(),
                    volume_id: "vol-resize-935".into(),
                    new_size_bytes: requested_size,
                },
                None,
            )
            .await
            .expect("resize must be accepted");
        assert_eq!(ack.result.expect("ack result").status, "OK");

        let correlated: Option<String> = sqlx::query_scalar(
            "SELECT correlation_id FROM operations WHERE operation_type = 'ResizeVolume'",
        )
        .fetch_one(&pool)
        .await
        .expect("resize operation");
        assert_eq!(
            correlated.as_deref(),
            Some(format!("size={requested_size}").as_str()),
            "the accept must write the dispatch payload on the operation row"
        );

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-resize-935", agent.clone());

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick");

        let calls = agent.resize_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "the resize must dispatch once: {calls:?}");
        assert_eq!(
            calls[0].new_size_bytes, requested_size,
            "the agent must receive the size from the request payload"
        );
    }

    /// #935 review: `i64::MAX` is the largest resize the control plane can
    /// persist, and it must round-trip to the agent unchanged.
    #[tokio::test]
    async fn resize_volume_accepts_and_dispatches_i64_max() {
        use crate::lifecycle::LifecycleService as _;
        use chv_controlplane_store::{DesiredStateRepository, EventRepository, NodeRepository};

        let pool = create_test_pool().await;
        seed_node(&pool, "node-resize-max").await;
        seed_volume(&pool, "vol-resize-max", "node-resize-max").await;
        let lifecycle = crate::lifecycle::LifecycleServiceImplementation::new(
            NodeRepository::new(pool.clone()),
            OperationRepository::new(pool.clone()),
            EventRepository::new(pool.clone()),
            DesiredStateRepository::new(pool.clone()),
        );
        let requested_size = i64::MAX as u64;
        lifecycle
            .resize_volume(
                proto::ResizeVolumeRequest {
                    meta: Some(proto::RequestMeta {
                        operation_id: String::new(),
                        requested_by: "test".into(),
                        target_node_id: "node-resize-max".into(),
                        desired_state_version: "1".into(),
                        request_unix_ms: 1000,
                    }),
                    node_id: "node-resize-max".into(),
                    volume_id: "vol-resize-max".into(),
                    new_size_bytes: requested_size,
                },
                None,
            )
            .await
            .expect("i64::MAX must be accepted");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-resize-max", agent.clone());
        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick");

        let calls = agent.resize_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "the resize must dispatch once: {calls:?}");
        assert_eq!(calls[0].new_size_bytes, requested_size);
        let capacity: i64 = sqlx::query_scalar(
            "SELECT capacity_bytes FROM volumes WHERE volume_id = 'vol-resize-max'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(capacity, i64::MAX);
    }

    /// #935 review: a resize above `i64::MAX` cannot be persisted, so accept
    /// rejects it before journaling instead of wrapping `resize_to_bytes`.
    #[tokio::test]
    async fn resize_volume_rejects_a_size_above_i64_max() {
        use crate::lifecycle::LifecycleService as _;
        use chv_controlplane_store::{DesiredStateRepository, EventRepository, NodeRepository};

        let pool = create_test_pool().await;
        seed_node(&pool, "node-resize-overflow").await;
        seed_volume(&pool, "vol-resize-overflow", "node-resize-overflow").await;
        let lifecycle = crate::lifecycle::LifecycleServiceImplementation::new(
            NodeRepository::new(pool.clone()),
            OperationRepository::new(pool.clone()),
            EventRepository::new(pool.clone()),
            DesiredStateRepository::new(pool.clone()),
        );

        let result = lifecycle
            .resize_volume(
                proto::ResizeVolumeRequest {
                    meta: Some(proto::RequestMeta {
                        operation_id: String::new(),
                        requested_by: "test".into(),
                        target_node_id: "node-resize-overflow".into(),
                        desired_state_version: "1".into(),
                        request_unix_ms: 1000,
                    }),
                    node_id: "node-resize-overflow".into(),
                    volume_id: "vol-resize-overflow".into(),
                    new_size_bytes: i64::MAX as u64 + 1,
                },
                None,
            )
            .await;
        match result {
            Err(crate::ControlPlaneServiceError::InvalidArgument(message)) => {
                assert!(message.contains("maximum persistable"), "got: {message}");
            }
            other => panic!("a size above i64::MAX must be rejected, got {other:?}"),
        }
        let operations: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'ResizeVolume'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(operations, 0, "a rejected resize journals no operation");
    }

    /// #935: an accepted `RebootVm` must carry `force` in the dispatch
    /// payload, not only in the dedupe key.
    #[tokio::test]
    async fn reboot_vm_accept_dispatches_the_force_flag() {
        use crate::lifecycle::LifecycleService as _;
        use chv_controlplane_store::{DesiredStateRepository, EventRepository, NodeRepository};

        let pool = create_test_pool().await;
        seed_node(&pool, "node-reboot-935").await;
        seed_vm(&pool, "vm-reboot-935", "node-reboot-935").await;

        let lifecycle = crate::lifecycle::LifecycleServiceImplementation::new(
            NodeRepository::new(pool.clone()),
            OperationRepository::new(pool.clone()),
            EventRepository::new(pool.clone()),
            DesiredStateRepository::new(pool.clone()),
        );
        let ack = lifecycle
            .reboot_vm(
                proto::RebootVmRequest {
                    meta: Some(proto::RequestMeta {
                        operation_id: String::new(),
                        requested_by: "test".into(),
                        target_node_id: "node-reboot-935".into(),
                        desired_state_version: "1".into(),
                        request_unix_ms: 1000,
                    }),
                    node_id: "node-reboot-935".into(),
                    vm_id: "vm-reboot-935".into(),
                    force: true,
                },
                None,
            )
            .await
            .expect("reboot must be accepted");
        assert_eq!(ack.result.expect("ack result").status, "OK");

        let correlated: Option<String> = sqlx::query_scalar(
            "SELECT correlation_id FROM operations WHERE operation_type = 'RebootVm'",
        )
        .fetch_one(&pool)
        .await
        .expect("reboot operation");
        assert_eq!(
            correlated.as_deref(),
            Some("force=true"),
            "the accept must write the dispatch payload on the operation row"
        );

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            reboot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-reboot-935", agent.clone());

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick");

        let calls = agent.reboot_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "the reboot must dispatch once: {calls:?}");
        assert!(
            calls[0].force,
            "the agent must receive force=true from the request payload"
        );
    }

    /// #935: an accepted `CoredumpVm` must carry the destination verbatim in
    /// the dispatch payload; the idempotency key keeps the
    /// `destination=<path>` discriminator.
    #[tokio::test]
    async fn coredump_vm_accept_dispatches_the_destination() {
        use crate::lifecycle::LifecycleService as _;
        use chv_controlplane_store::{DesiredStateRepository, EventRepository, NodeRepository};

        let pool = create_test_pool().await;
        seed_node(&pool, "node-core-935").await;
        seed_vm(&pool, "vm-core-935", "node-core-935").await;

        let lifecycle = crate::lifecycle::LifecycleServiceImplementation::new(
            NodeRepository::new(pool.clone()),
            OperationRepository::new(pool.clone()),
            EventRepository::new(pool.clone()),
            DesiredStateRepository::new(pool.clone()),
        );
        let destination = "/var/lib/chv/coredumps/vm-core-935.core";
        let ack = lifecycle
            .coredump_vm(proto::CoredumpVmRequest {
                meta: Some(proto::RequestMeta {
                    operation_id: String::new(),
                    requested_by: "test".into(),
                    target_node_id: "node-core-935".into(),
                    desired_state_version: "1".into(),
                    request_unix_ms: 1000,
                }),
                node_id: "node-core-935".into(),
                vm_id: "vm-core-935".into(),
                destination: destination.into(),
            })
            .await
            .expect("coredump must be accepted");
        assert_eq!(ack.result.expect("ack result").status, "OK");

        let correlated: Option<String> = sqlx::query_scalar(
            "SELECT correlation_id FROM operations WHERE operation_type = 'CoredumpVm'",
        )
        .fetch_one(&pool)
        .await
        .expect("coredump operation");
        assert_eq!(
            correlated.as_deref(),
            Some(destination),
            "the dispatch payload is the bare destination, not the discriminator"
        );

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            coredump_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            operation_status: Default::default(),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-core-935", agent.clone());

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick");

        let calls = agent.coredump_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "the coredump must dispatch once: {calls:?}");
        assert_eq!(
            calls[0].destination, destination,
            "the agent must receive the destination from the request payload"
        );
    }

    /// #935 review: an empty coredump destination is invalid on the wire (the
    /// agent builds `file://{destination}`), so accept must reject it before
    /// journaling rather than leaving `correlation_id` open to the caller-id
    /// fallback.
    #[tokio::test]
    async fn coredump_vm_rejects_an_empty_destination() {
        use crate::lifecycle::LifecycleService as _;
        use chv_controlplane_store::{DesiredStateRepository, EventRepository, NodeRepository};

        let pool = create_test_pool().await;
        seed_node(&pool, "node-core-empty").await;
        seed_vm(&pool, "vm-core-empty", "node-core-empty").await;
        let lifecycle = crate::lifecycle::LifecycleServiceImplementation::new(
            NodeRepository::new(pool.clone()),
            OperationRepository::new(pool.clone()),
            EventRepository::new(pool.clone()),
            DesiredStateRepository::new(pool.clone()),
        );

        let result = lifecycle
            .coredump_vm(proto::CoredumpVmRequest {
                meta: Some(proto::RequestMeta {
                    operation_id: String::new(),
                    requested_by: "test".into(),
                    target_node_id: "node-core-empty".into(),
                    desired_state_version: "1".into(),
                    request_unix_ms: 1000,
                }),
                node_id: "node-core-empty".into(),
                vm_id: "vm-core-empty".into(),
                destination: String::new(),
            })
            .await;
        match result {
            Err(crate::ControlPlaneServiceError::InvalidArgument(message)) => {
                assert!(message.contains("empty"), "got: {message}");
            }
            other => panic!("empty destination must be rejected, got {other:?}"),
        }
        let operations: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'CoredumpVm'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            operations, 0,
            "a rejected destination journals no operation"
        );
    }

    /// #935 review: a relative coredump destination cannot be built into a
    /// `file://` URL, so accept rejects it.
    #[tokio::test]
    async fn coredump_vm_rejects_a_relative_destination() {
        use crate::lifecycle::LifecycleService as _;
        use chv_controlplane_store::{DesiredStateRepository, EventRepository, NodeRepository};

        let pool = create_test_pool().await;
        seed_node(&pool, "node-core-relative").await;
        seed_vm(&pool, "vm-core-relative", "node-core-relative").await;
        let lifecycle = crate::lifecycle::LifecycleServiceImplementation::new(
            NodeRepository::new(pool.clone()),
            OperationRepository::new(pool.clone()),
            EventRepository::new(pool.clone()),
            DesiredStateRepository::new(pool.clone()),
        );

        let result = lifecycle
            .coredump_vm(proto::CoredumpVmRequest {
                meta: Some(proto::RequestMeta {
                    operation_id: String::new(),
                    requested_by: "test".into(),
                    target_node_id: "node-core-relative".into(),
                    desired_state_version: "1".into(),
                    request_unix_ms: 1000,
                }),
                node_id: "node-core-relative".into(),
                vm_id: "vm-core-relative".into(),
                destination: "coredumps/vm-core-relative.core".into(),
            })
            .await;
        match result {
            Err(crate::ControlPlaneServiceError::InvalidArgument(message)) => {
                assert!(message.contains("absolute"), "got: {message}");
            }
            other => panic!("relative destination must be rejected, got {other:?}"),
        }
        let operations: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'CoredumpVm'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            operations, 0,
            "a rejected destination journals no operation"
        );
    }

    /// #935 review: a destination byte-identical to a caller-supplied
    /// `meta.operation_id` is indistinguishable from a legacy caller-id row at
    /// dispatch, so accept rejects it rather than guessing which one it is.
    #[tokio::test]
    async fn coredump_vm_rejects_a_destination_equal_to_the_caller_id() {
        use crate::lifecycle::LifecycleService as _;
        use chv_controlplane_store::{DesiredStateRepository, EventRepository, NodeRepository};

        let pool = create_test_pool().await;
        seed_node(&pool, "node-core-ambiguous").await;
        seed_vm(&pool, "vm-core-ambiguous", "node-core-ambiguous").await;
        let lifecycle = crate::lifecycle::LifecycleServiceImplementation::new(
            NodeRepository::new(pool.clone()),
            OperationRepository::new(pool.clone()),
            EventRepository::new(pool.clone()),
            DesiredStateRepository::new(pool.clone()),
        );
        let caller_id = "/tmp/ambiguous.core";

        let result = lifecycle
            .coredump_vm(proto::CoredumpVmRequest {
                meta: Some(proto::RequestMeta {
                    operation_id: caller_id.into(),
                    requested_by: "test".into(),
                    target_node_id: "node-core-ambiguous".into(),
                    desired_state_version: "1".into(),
                    request_unix_ms: 1000,
                }),
                node_id: "node-core-ambiguous".into(),
                vm_id: "vm-core-ambiguous".into(),
                destination: caller_id.into(),
            })
            .await;
        match result {
            Err(crate::ControlPlaneServiceError::InvalidArgument(message)) => {
                assert!(message.contains("ambiguous"), "got: {message}");
            }
            other => {
                panic!("a destination equal to meta.operation_id must be rejected, got {other:?}")
            }
        }
        let operations: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'CoredumpVm'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            operations, 0,
            "a rejected destination journals no operation"
        );
    }

    /// #935 backward compatibility: a genuine pre-fix `ResizeVolume` row has
    /// `correlation_id` NULL and carries the size only as the `size=`
    /// discriminator in `idempotency_key`. An already-claimed row must
    /// dispatch the size from the key without waiting for a replay.
    #[tokio::test]
    async fn pre_fix_resize_volume_discriminator_still_dispatches_the_size() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-resize-prefix").await;
        seed_volume(&pool, "vol-resize-prefix", "node-resize-prefix").await;
        seed_pre_fix_accepted_op(
            &pool,
            "op-resize-prefix",
            "node-resize-prefix",
            "Volume",
            "vol-resize-prefix",
            "ResizeVolume",
            Some("size=8192"),
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-resize-prefix", agent.clone());

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick");

        let calls = agent.resize_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "the old row must still dispatch: {calls:?}");
        assert_eq!(
            calls[0].new_size_bytes, 8192,
            "the pre-fix size= discriminator is the dispatch payload fallback"
        );
    }

    /// #935 review: a legacy row at exactly `i64::MAX` is persistable and
    /// still dispatches unchanged.
    #[tokio::test]
    async fn pre_fix_resize_at_i64_max_dispatches() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-resize-prefix-max").await;
        seed_volume(&pool, "vol-resize-prefix-max", "node-resize-prefix-max").await;
        let discriminator = format!("size={}", i64::MAX);
        seed_pre_fix_accepted_op(
            &pool,
            "op-resize-prefix-max",
            "node-resize-prefix-max",
            "Volume",
            "vol-resize-prefix-max",
            "ResizeVolume",
            Some(&discriminator),
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-resize-prefix-max", agent.clone());

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick");

        let calls = agent.resize_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "the boundary row must dispatch: {calls:?}");
        assert_eq!(calls[0].new_size_bytes, i64::MAX as u64);
    }

    /// #935 review: a legacy row above `i64::MAX` cannot be persisted, so it
    /// must fail closed rather than send an unrecordable resize.
    #[tokio::test]
    async fn pre_fix_resize_above_i64_max_fails_closed() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-resize-prefix-overflow").await;
        seed_volume(
            &pool,
            "vol-resize-prefix-overflow",
            "node-resize-prefix-overflow",
        )
        .await;
        let discriminator = format!("size={}", i64::MAX as u64 + 1);
        seed_pre_fix_accepted_op(
            &pool,
            "op-resize-prefix-overflow",
            "node-resize-prefix-overflow",
            "Volume",
            "vol-resize-prefix-overflow",
            "ResizeVolume",
            Some(&discriminator),
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-resize-prefix-overflow", agent.clone());

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick");

        let (status, error_code): (String, Option<String>) = sqlx::query_as(
            "SELECT status, error_code FROM operations \
             WHERE operation_id = 'op-resize-prefix-overflow'",
        )
        .fetch_one(&pool)
        .await
        .expect("operation row");
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("DISPATCH_PAYLOAD_MISSING"));
        assert!(
            agent.resize_calls.lock().unwrap().is_empty(),
            "an unpersistable legacy size must never reach the agent"
        );
    }

    /// #935: the retry claim must carry the same payload fallback as the
    /// Accepted claim. A pre-fix row that already consumed a retry still has a
    /// NULL `correlation_id` and only the key discriminator to dispatch from.
    #[tokio::test]
    async fn pre_fix_retry_row_recovers_the_discriminator_payload() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-resize-retry-prefix").await;
        seed_volume(&pool, "vol-resize-retry-prefix", "node-resize-retry-prefix").await;
        seed_pre_fix_accepted_op(
            &pool,
            "op-resize-retry-prefix",
            "node-resize-retry-prefix",
            "Volume",
            "vol-resize-retry-prefix",
            "ResizeVolume",
            Some("size=16384"),
        )
        .await;
        sqlx::query(
            "UPDATE operations SET status = 'RetryPending', retry_count = 1, \
             next_retry_at = '2026-01-01T00:00:00Z' \
             WHERE operation_id = 'op-resize-retry-prefix'",
        )
        .execute(&pool)
        .await
        .expect("seed retry state");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-resize-retry-prefix", agent.clone());

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick");

        let calls = agent.resize_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "the retry row must dispatch: {calls:?}");
        assert_eq!(
            calls[0].new_size_bytes, 16384,
            "the retry claim must recover the pre-fix idempotency discriminator"
        );
    }

    /// #935: a non-NULL coredump payload is dispatched verbatim, payload-first;
    /// only the NULL fallback reads the `destination=` discriminator from the
    /// idempotency key. Round 2 additionally requires the payload to be an
    /// absolute path.
    #[tokio::test]
    async fn coredump_payload_is_dispatched_verbatim() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-core-verbatim").await;
        seed_vm(&pool, "vm-core-verbatim", "node-core-verbatim").await;
        seed_accepted_op(
            &pool,
            "op-core-verbatim",
            "Vm",
            "vm-core-verbatim",
            "CoredumpVm",
            "2026-01-01T00:00:00Z",
        )
        .await;
        let payload = "/var/lib/chv/coredumps/destination=verbatim.core";
        sqlx::query(
            "UPDATE operations SET correlation_id = ?, \
             idempotency_key = 'CoredumpVm:node-core-verbatim:vm-core-verbatim:1:destination=/tmp/other.core' \
             WHERE operation_id = 'op-core-verbatim'",
        )
        .bind(payload)
        .execute(&pool)
        .await
        .expect("seed the verbatim payload");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            coredump_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            operation_status: Default::default(),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-core-verbatim", agent.clone());

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick");

        let calls = agent.coredump_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "the row must dispatch: {calls:?}");
        assert_eq!(
            calls[0].destination, payload,
            "a non-NULL payload must be dispatched verbatim, not read or stripped from the key"
        );
    }

    /// #935 backward compatibility: a genuine pre-fix `RebootVm` row carries
    /// `force` only as the `force=` discriminator in `idempotency_key`.
    #[tokio::test]
    async fn pre_fix_reboot_vm_discriminator_still_dispatches_force() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-reboot-prefix").await;
        seed_vm(&pool, "vm-reboot-prefix", "node-reboot-prefix").await;
        seed_pre_fix_accepted_op(
            &pool,
            "op-reboot-prefix",
            "node-reboot-prefix",
            "Vm",
            "vm-reboot-prefix",
            "RebootVm",
            Some("force=true"),
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            reboot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-reboot-prefix", agent.clone());

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick");

        let calls = agent.reboot_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "the old row must still dispatch: {calls:?}");
        assert!(
            calls[0].force,
            "the pre-fix force= discriminator is the dispatch payload fallback"
        );
    }

    /// #935 backward compatibility: a genuine pre-fix `CoredumpVm` row carries
    /// the accept discriminator (`destination=<path>`) in `idempotency_key`
    /// and a NULL `correlation_id`. The dispatcher strips the prefix on that
    /// fallback only.
    #[tokio::test]
    async fn pre_fix_coredump_discriminator_still_dispatches_the_destination() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-core-prefix").await;
        seed_vm(&pool, "vm-core-prefix", "node-core-prefix").await;
        seed_pre_fix_accepted_op(
            &pool,
            "op-core-prefix",
            "node-core-prefix",
            "Vm",
            "vm-core-prefix",
            "CoredumpVm",
            Some("destination=/tmp/pre-fix.core"),
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            coredump_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            operation_status: Default::default(),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-core-prefix", agent.clone());

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick");

        let calls = agent.coredump_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "the old row must still dispatch: {calls:?}");
        assert_eq!(
            calls[0].destination, "/tmp/pre-fix.core",
            "the pre-fix destination= discriminator must be stripped on dispatch"
        );
    }

    /// #935: replaying a genuine pre-fix `ResizeVolume` through the real accept
    /// path backfills `correlation_id` from the idempotency discriminator, so
    /// both the row and the fake agent see the requested size.
    #[tokio::test]
    async fn resize_volume_replay_backfills_a_pre_fix_discriminator() {
        use crate::lifecycle::LifecycleService as _;
        use chv_controlplane_store::{DesiredStateRepository, EventRepository, NodeRepository};

        let pool = create_test_pool().await;
        seed_node(&pool, "node-resize-replay").await;
        seed_volume(&pool, "vol-resize-replay", "node-resize-replay").await;
        seed_pre_fix_accepted_op(
            &pool,
            "op-resize-replay",
            "node-resize-replay",
            "Volume",
            "vol-resize-replay",
            "ResizeVolume",
            Some("size=8192"),
        )
        .await;

        let lifecycle = crate::lifecycle::LifecycleServiceImplementation::new(
            NodeRepository::new(pool.clone()),
            OperationRepository::new(pool.clone()),
            EventRepository::new(pool.clone()),
            DesiredStateRepository::new(pool.clone()),
        );
        let ack = lifecycle
            .resize_volume(
                proto::ResizeVolumeRequest {
                    meta: Some(proto::RequestMeta {
                        operation_id: String::new(),
                        requested_by: "test".into(),
                        target_node_id: "node-resize-replay".into(),
                        desired_state_version: "1".into(),
                        request_unix_ms: 1000,
                    }),
                    node_id: "node-resize-replay".into(),
                    volume_id: "vol-resize-replay".into(),
                    new_size_bytes: 8192,
                },
                None,
            )
            .await
            .expect("replay must be accepted");
        assert_eq!(ack.result.expect("ack result").status, "OK");

        let correlation: Option<String> = sqlx::query_scalar(
            "SELECT correlation_id FROM operations WHERE operation_id = 'op-resize-replay'",
        )
        .fetch_one(&pool)
        .await
        .expect("resize operation");
        assert_eq!(
            correlation.as_deref(),
            Some("size=8192"),
            "the replay must backfill the pre-fix row's NULL dispatch payload"
        );

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-resize-replay", agent.clone());

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick");

        let calls = agent.resize_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "the replay must dispatch once: {calls:?}");
        assert_eq!(
            calls[0].new_size_bytes, 8192,
            "the agent must receive the size recovered from the pre-fix key"
        );
    }

    /// #935: replaying a genuine pre-fix `RebootVm` backfills the dispatch
    /// force flag from `idempotency_key` and dispatches it.
    #[tokio::test]
    async fn reboot_vm_replay_backfills_a_pre_fix_discriminator() {
        use crate::lifecycle::LifecycleService as _;
        use chv_controlplane_store::{DesiredStateRepository, EventRepository, NodeRepository};

        let pool = create_test_pool().await;
        seed_node(&pool, "node-reboot-replay").await;
        seed_vm(&pool, "vm-reboot-replay", "node-reboot-replay").await;
        seed_pre_fix_accepted_op(
            &pool,
            "op-reboot-replay",
            "node-reboot-replay",
            "Vm",
            "vm-reboot-replay",
            "RebootVm",
            Some("force=true"),
        )
        .await;

        let lifecycle = crate::lifecycle::LifecycleServiceImplementation::new(
            NodeRepository::new(pool.clone()),
            OperationRepository::new(pool.clone()),
            EventRepository::new(pool.clone()),
            DesiredStateRepository::new(pool.clone()),
        );
        let ack = lifecycle
            .reboot_vm(
                proto::RebootVmRequest {
                    meta: Some(proto::RequestMeta {
                        operation_id: String::new(),
                        requested_by: "test".into(),
                        target_node_id: "node-reboot-replay".into(),
                        desired_state_version: "1".into(),
                        request_unix_ms: 1000,
                    }),
                    node_id: "node-reboot-replay".into(),
                    vm_id: "vm-reboot-replay".into(),
                    force: true,
                },
                None,
            )
            .await
            .expect("replay must be accepted");
        assert_eq!(ack.result.expect("ack result").status, "OK");

        let correlation: Option<String> = sqlx::query_scalar(
            "SELECT correlation_id FROM operations WHERE operation_id = 'op-reboot-replay'",
        )
        .fetch_one(&pool)
        .await
        .expect("reboot operation");
        assert_eq!(
            correlation.as_deref(),
            Some("force=true"),
            "the replay must backfill the pre-fix row's NULL dispatch payload"
        );

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            reboot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-reboot-replay", agent.clone());

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick");

        let calls = agent.reboot_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "the replay must dispatch once: {calls:?}");
        assert!(
            calls[0].force,
            "the agent must receive the force flag recovered from the pre-fix key"
        );
    }

    /// #935: replaying a genuine pre-fix `CoredumpVm` backfills the bare
    /// destination from the `destination=` key discriminator and dispatches it.
    #[tokio::test]
    async fn coredump_vm_replay_backfills_a_pre_fix_discriminator() {
        use crate::lifecycle::LifecycleService as _;
        use chv_controlplane_store::{DesiredStateRepository, EventRepository, NodeRepository};

        let pool = create_test_pool().await;
        seed_node(&pool, "node-core-replay").await;
        seed_vm(&pool, "vm-core-replay", "node-core-replay").await;
        seed_pre_fix_accepted_op(
            &pool,
            "op-core-replay",
            "node-core-replay",
            "Vm",
            "vm-core-replay",
            "CoredumpVm",
            Some("destination=/tmp/pre-fix-replay.core"),
        )
        .await;

        let lifecycle = crate::lifecycle::LifecycleServiceImplementation::new(
            NodeRepository::new(pool.clone()),
            OperationRepository::new(pool.clone()),
            EventRepository::new(pool.clone()),
            DesiredStateRepository::new(pool.clone()),
        );
        let ack = lifecycle
            .coredump_vm(proto::CoredumpVmRequest {
                meta: Some(proto::RequestMeta {
                    operation_id: String::new(),
                    requested_by: "test".into(),
                    target_node_id: "node-core-replay".into(),
                    desired_state_version: "1".into(),
                    request_unix_ms: 1000,
                }),
                node_id: "node-core-replay".into(),
                vm_id: "vm-core-replay".into(),
                destination: "/tmp/pre-fix-replay.core".into(),
            })
            .await
            .expect("replay must be accepted");
        assert_eq!(ack.result.expect("ack result").status, "OK");

        let correlation: Option<String> = sqlx::query_scalar(
            "SELECT correlation_id FROM operations WHERE operation_id = 'op-core-replay'",
        )
        .fetch_one(&pool)
        .await
        .expect("coredump operation");
        assert_eq!(
            correlation.as_deref(),
            Some("/tmp/pre-fix-replay.core"),
            "the replay must backfill the bare destination on the pre-fix row"
        );

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            coredump_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            operation_status: Default::default(),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-core-replay", agent.clone());

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick");

        let calls = agent.coredump_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "the replay must dispatch once: {calls:?}");
        assert_eq!(
            calls[0].destination, "/tmp/pre-fix-replay.core",
            "the agent must receive the destination recovered from the pre-fix key"
        );
    }

    /// #935 review: a pre-fix coredump key may contain colons in the path.
    /// Recovery must keep everything after the `:destination=` delimiter, not
    /// just the last `:`-separated segment.
    #[tokio::test]
    async fn pre_fix_coredump_preserves_colons_in_the_destination() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-core-colon").await;
        seed_vm(&pool, "vm-core-colon", "node-core-colon").await;
        let destination = "/var/lib/chv/core:vm:1";
        let discriminator = format!("destination={destination}");
        seed_pre_fix_accepted_op(
            &pool,
            "op-core-colon",
            "node-core-colon",
            "Vm",
            "vm-core-colon",
            "CoredumpVm",
            Some(&discriminator),
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            coredump_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            operation_status: Default::default(),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-core-colon", agent.clone());

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick");

        let calls = agent.coredump_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "the pre-fix row must dispatch: {calls:?}");
        assert_eq!(
            calls[0].destination, destination,
            "the colon-containing path must be recovered in full"
        );
    }

    /// #935 review: recovery must strip the exact generated key prefix, not
    /// scan the raw key. A resource id containing `:destination=` must not
    /// supply an earlier, wrong path.
    #[tokio::test]
    async fn pre_fix_coredump_ignores_destination_text_in_the_resource_id() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-core-resource-key").await;
        let resource_id = "vm:destination=/tmp/evil";
        seed_vm(&pool, resource_id, "node-core-resource-key").await;
        let destination = "/var/lib/chv/core:vm:1";
        let discriminator = format!("destination={destination}");
        seed_pre_fix_accepted_op(
            &pool,
            "op-core-resource-key",
            "node-core-resource-key",
            "Vm",
            resource_id,
            "CoredumpVm",
            Some(&discriminator),
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            coredump_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            operation_status: Default::default(),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-core-resource-key", agent.clone());

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick");

        let calls = agent.coredump_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "the pre-fix row must dispatch: {calls:?}");
        assert_eq!(
            calls[0].destination, destination,
            "only the suffix after the exact generated prefix is the destination"
        );
    }

    /// #935 review: a key outside the generated coredump shape must not yield
    /// a destination even when it contains `:destination=` text.
    #[tokio::test]
    async fn coredump_key_outside_the_generated_prefix_fails_closed() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-core-request-key").await;
        seed_vm(&pool, "vm-core-request-key", "node-core-request-key").await;
        seed_accepted_op(
            &pool,
            "op-core-request-key",
            "Vm",
            "vm-core-request-key",
            "CoredumpVm",
            "2026-01-01T00:00:00Z",
        )
        .await;
        sqlx::query(
            "UPDATE operations SET idempotency_key = 'request:caller:destination=/tmp/evil.core', \
             correlation_id = NULL WHERE operation_id = 'op-core-request-key'",
        )
        .execute(&pool)
        .await
        .expect("seed the non-generated key");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            coredump_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            operation_status: Default::default(),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-core-request-key", agent.clone());

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick");

        let (status, error_code): (String, Option<String>) = sqlx::query_as(
            "SELECT status, error_code FROM operations WHERE operation_id = 'op-core-request-key'",
        )
        .fetch_one(&pool)
        .await
        .expect("operation row");
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("DISPATCH_PAYLOAD_MISSING"));
        assert!(agent.coredump_calls.lock().unwrap().is_empty());
    }

    /// #935 review: a legacy caller-id coredump row (`request:<id>` key,
    /// `correlation_id = <id>`) must not dispatch the operation id as a
    /// destination; a non-absolute correlation fails closed.
    #[tokio::test]
    async fn legacy_coredump_caller_id_fails_closed() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-core-caller").await;
        seed_vm(&pool, "vm-core-caller", "node-core-caller").await;
        seed_accepted_op(
            &pool,
            "op-core-caller",
            "Vm",
            "vm-core-caller",
            "CoredumpVm",
            "2026-01-01T00:00:00Z",
        )
        .await;
        sqlx::query(
            "UPDATE operations SET idempotency_key = 'request:caller-op-core', \
             correlation_id = 'caller-op-core' WHERE operation_id = 'op-core-caller'",
        )
        .execute(&pool)
        .await
        .expect("seed the legacy caller-id row");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            coredump_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            operation_status: Default::default(),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-core-caller", agent.clone());

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick");

        let (status, error_code): (String, Option<String>) = sqlx::query_as(
            "SELECT status, error_code FROM operations WHERE operation_id = 'op-core-caller'",
        )
        .fetch_one(&pool)
        .await
        .expect("operation row");
        assert_eq!(status, "Failed");
        assert_eq!(
            error_code.as_deref(),
            Some("DISPATCH_PAYLOAD_MISSING"),
            "a caller id is not a coredump destination"
        );
        assert!(
            agent.coredump_calls.lock().unwrap().is_empty(),
            "the caller id must never reach the agent as a destination"
        );
    }

    /// #935 review: even when a legacy caller id happens to be an absolute
    /// path, `request:<correlation_id>` means the value is an operation id, not
    /// a destination, so dispatch fails closed instead of writing that file.
    #[tokio::test]
    async fn legacy_coredump_absolute_caller_id_fails_closed() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-core-caller-abs").await;
        seed_vm(&pool, "vm-core-caller-abs", "node-core-caller-abs").await;
        seed_accepted_op(
            &pool,
            "op-core-caller-abs",
            "Vm",
            "vm-core-caller-abs",
            "CoredumpVm",
            "2026-01-01T00:00:00Z",
        )
        .await;
        sqlx::query(
            "UPDATE operations SET idempotency_key = 'request:/tmp/evil.core', \
             correlation_id = '/tmp/evil.core' WHERE operation_id = 'op-core-caller-abs'",
        )
        .execute(&pool)
        .await
        .expect("seed the absolute legacy caller-id row");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            coredump_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            operation_status: Default::default(),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-core-caller-abs", agent.clone());

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick");

        let (status, error_code): (String, Option<String>) = sqlx::query_as(
            "SELECT status, error_code FROM operations WHERE operation_id = 'op-core-caller-abs'",
        )
        .fetch_one(&pool)
        .await
        .expect("operation row");
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("DISPATCH_PAYLOAD_MISSING"));
        assert!(
            agent.coredump_calls.lock().unwrap().is_empty(),
            "an absolute caller id is still an operation id, never a destination"
        );
    }

    /// #935 fail-closed: a NULL `correlation_id` with no payload discriminator
    /// cannot be reconstructed. Every affected surface must terminalise with
    /// `DISPATCH_PAYLOAD_MISSING` instead of dispatching the historical
    /// default (0 bytes / `force=false` / an empty path).
    #[tokio::test]
    async fn pre_fix_rows_without_a_discriminator_fail_closed() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-payload-missing").await;
        seed_volume(&pool, "vol-payload-missing", "node-payload-missing").await;
        seed_vm(&pool, "vm-payload-missing", "node-payload-missing").await;
        for (op_id, kind, resource_id, operation_type) in [
            (
                "op-resize-missing",
                "Volume",
                "vol-payload-missing",
                "ResizeVolume",
            ),
            ("op-reboot-missing", "Vm", "vm-payload-missing", "RebootVm"),
            ("op-core-missing", "Vm", "vm-payload-missing", "CoredumpVm"),
        ] {
            seed_pre_fix_accepted_op(
                &pool,
                op_id,
                "node-payload-missing",
                kind,
                resource_id,
                operation_type,
                None,
            )
            .await;
        }

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            reboot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            coredump_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            operation_status: Default::default(),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-payload-missing", agent.clone());

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick");

        for operation_type in ["ResizeVolume", "RebootVm", "CoredumpVm"] {
            let (status, error_code): (String, Option<String>) = sqlx::query_as(
                "SELECT status, error_code FROM operations WHERE operation_type = ?",
            )
            .bind(operation_type)
            .fetch_one(&pool)
            .await
            .expect("operation row");
            assert_eq!(status, "Failed", "{operation_type} must fail closed");
            assert_eq!(
                error_code.as_deref(),
                Some("DISPATCH_PAYLOAD_MISSING"),
                "{operation_type} must name the missing payload"
            );
        }
        assert!(agent.resize_calls.lock().unwrap().is_empty());
        assert!(agent.reboot_calls.lock().unwrap().is_empty());
        assert!(agent.coredump_calls.lock().unwrap().is_empty());
    }

    /// #935 review: the missing-payload terminal write is active-only. If a
    /// concurrent tombstone already wrote `Failed/NODE_REMOVED` after the
    /// claim, the fail-closed path must leave that authoritative cause
    /// untouched.
    #[tokio::test]
    async fn missing_payload_does_not_overwrite_a_terminal_node_removed_row() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-payload-terminal").await;
        seed_volume(&pool, "vol-payload-terminal", "node-payload-terminal").await;
        seed_pre_fix_accepted_op(
            &pool,
            "op-payload-terminal",
            "node-payload-terminal",
            "Volume",
            "vol-payload-terminal",
            "ResizeVolume",
            None,
        )
        .await;
        sqlx::query(
            "UPDATE operations SET status = 'Failed', error_code = 'NODE_REMOVED', \
             error_message = 'node removed while dispatching' \
             WHERE operation_id = 'op-payload-terminal'",
        )
        .execute(&pool)
        .await
        .expect("seed the concurrent terminal row");

        let row = AcceptedOperationRow {
            operation_id: "op-payload-terminal".into(),
            idempotency_key: "ResizeVolume:node-payload-terminal:vol-payload-terminal:1".into(),
            operation_type: "ResizeVolume".into(),
            resource_kind: "Volume".into(),
            resource_id: "vol-payload-terminal".into(),
            desired_generation: Some(1),
            expected_generation: Some(1),
            node_id: Some("node-payload-terminal".into()),
            correlation_id: None,
            volume_storage_class: None,
            volume_capacity_bytes: None,
            volume_image_type: None,
            volume_migratable: None,
            volume_kind: None,
        };
        test_orchestrator(&pool, "/tmp/payload-terminal-{node_id}.sock")
            .fail_missing_dispatch_payload(&row, crate::dispatch_payload::RESIZE_SIZE_PREFIX)
            .await
            .expect("the guarded terminal write must succeed without applying");

        let (status, error_code, error_message): (String, Option<String>, Option<String>) =
            sqlx::query_as(
                "SELECT status, error_code, error_message FROM operations \
                 WHERE operation_id = 'op-payload-terminal'",
            )
            .fetch_one(&pool)
            .await
            .expect("operation row");
        assert_eq!(status, "Failed");
        assert_eq!(
            error_code.as_deref(),
            Some("NODE_REMOVED"),
            "the concurrent removal cause must survive the missing-payload attempt"
        );
        assert_eq!(
            error_message.as_deref(),
            Some("node removed while dispatching")
        );
    }

    /// #533 (the #513 design's DP2 locator guard, §8): the
    /// AttachVolume dispatch shapes a STANDALONE volume's
    /// (`volume_kind = 'data'` — the #513 DP8 stamp, the same
    /// discriminator the #522 delete's kind gate rides)
    /// `volume_spec_json` with the create carrier's relative
    /// `{volume_id}.img` locator, so the agent's A4 open lands on the
    /// file the #513 create carrier minted — not a create-on-open
    /// SECOND default-size file at the bare-id default, the stray the
    /// #522 delete's DP4 destroy deliberately never chases. LVM keeps
    /// the class-only shape (the agent's LVM default already shapes
    /// the carrier's dm-path token). An embedded volume (NULL kind —
    /// every pre-#513 volume, boot disk, import, template) keeps the
    /// pre-#533 bytes: no locator key, so the A4 bare-id default and
    /// the A1 vm-nested path are untouched.
    #[tokio::test]
    async fn attach_volume_dispatch_shapes_the_standalone_carrier_locator() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-att-533").await;

        // Two standalone 'data' volumes in the #513 route's own row
        // shapes (NULL class = local, never materialized; the LVM one
        // carries its class), plus an embedded NULL-kind volume.
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, volume_kind, storage_class) \
             VALUES ('vol-std', 'node-att-533', 'Vol vol-std', 1073741824, 'data', NULL), \
                    ('vol-std-lvm', 'node-att-533', 'Vol vol-std-lvm', 1073741824, 'data', 'lvm')",
        )
        .execute(&pool)
        .await
        .expect("seed standalone volumes");
        seed_volume(&pool, "vol-emb", "node-att-533").await;
        for volume_id in ["vol-std", "vol-std-lvm", "vol-emb"] {
            sqlx::query(
                "INSERT INTO volume_desired_state \
                 (volume_id, desired_generation, desired_status, attached_vm_id, read_only) \
                 VALUES (?, 1, 'Pending', NULL, 0)",
            )
            .bind(volume_id)
            .execute(&pool)
            .await
            .expect("seed volume desired state");
        }
        for (op_id, volume_id) in [
            ("op-att-std", "vol-std"),
            ("op-att-std-lvm", "vol-std-lvm"),
            ("op-att-emb", "vol-emb"),
        ] {
            sqlx::query(
                "INSERT INTO operations \
                 (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
                  desired_generation, correlation_id, requested_at, updated_at) \
                 VALUES (?, ?, 'Volume', ?, 'AttachVolume', 'Accepted', 1, 'vm=vm-att', \
                  '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            )
            .bind(op_id)
            .bind(format!("idem-{op_id}"))
            .bind(volume_id)
            .execute(&pool)
            .await
            .expect("seed attach op");
        }

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            create_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-att-533", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let calls = agent.attach_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 3, "all three attach ops dispatched: {calls:?}");
        let spec_json_for = |volume_id: &str| {
            calls
                .iter()
                .find(|c| c.volume.as_ref().map(|v| v.volume_id.as_str()) == Some(volume_id))
                .unwrap_or_else(|| panic!("no attach dispatch for {volume_id}: {calls:?}"))
                .volume
                .clone()
                .unwrap()
                .volume_spec_json
        };
        assert_eq!(
            spec_json_for("vol-std"),
            br#"{"locator":"vol-std.img"}"#.to_vec(),
            "a standalone NULL-class volume's attach must carry the create carrier's relative locator — exactly that key"
        );
        assert_eq!(
            spec_json_for("vol-std-lvm"),
            br#"{"backend_class":"lvm"}"#.to_vec(),
            "a standalone LVM volume's attach keeps the class-only shape (the agent's LVM default IS the carrier locator)"
        );
        assert_eq!(
            spec_json_for("vol-emb"),
            b"{}".to_vec(),
            "an embedded (NULL-kind) volume's attach keeps the pre-#533 key-free bytes"
        );

        // All three ops converged on the OK ack.
        for op_id in ["op-att-std", "op-att-std-lvm", "op-att-emb"] {
            let status: String =
                sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
                    .bind(op_id)
                    .fetch_one(&pool)
                    .await
                    .expect("op status");
            assert_eq!(status, "Succeeded", "{op_id} must converge");
        }
    }

    /// #513 PR 1 (DP2): the `CreateVolume` dispatch arm resolves the
    /// volume's capacity AND class in the claim query and dispatches
    /// the carrier RPC with a provisioning payload —
    /// `{"backend_class":"lvm","size_bytes":N}` for a class-carrying
    /// volume, `{"size_bytes":N}` for a NULL-class one (the
    /// never-materialize-`"local"` discipline; the #511 wire-key seam).
    /// Dead-but-live: no producer journals a `CreateVolume` operation
    /// until the BFF route lands (PR 2) — the rows here are seeded
    /// directly, exactly as the attach arm's test does.
    #[tokio::test]
    async fn create_volume_dispatch_carries_size_and_class() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-cr").await;
        // The create arm places new storage: the node must be schedulable
        // (the VM-create placement discipline).
        seed_node_tenant_ready(&pool, "node-cr").await;

        // A class-carrying volume and a NULL-class one, with distinct
        // capacities the dispatch must carry verbatim.
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, storage_class) \
             VALUES ('vol-cr-lvm', 'node-cr', 'Vol vol-cr-lvm', 1073741824, 'lvm'), \
                    ('vol-cr-bare', 'node-cr', 'Vol vol-cr-bare', 536870912, NULL)",
        )
        .execute(&pool)
        .await
        .expect("seed volumes");
        for (op_id, volume_id) in [("op-cr-cls", "vol-cr-lvm"), ("op-cr-bare", "vol-cr-bare")] {
            sqlx::query(
                "INSERT INTO operations \
                 (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
                  desired_generation, requested_at, updated_at) \
                 VALUES (?, ?, 'Volume', ?, 'CreateVolume', 'Accepted', 1, \
                  '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            )
            .bind(op_id)
            .bind(format!("idem-{op_id}"))
            .bind(volume_id)
            .execute(&pool)
            .await
            .expect("seed create-volume op");
        }

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            create_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-cr", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let calls = agent.create_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 2, "both create ops dispatched: {calls:?}");
        let call_for = |volume_id: &str| {
            calls
                .iter()
                .find(|c| c.volume.as_ref().map(|v| v.volume_id.as_str()) == Some(volume_id))
                .unwrap_or_else(|| panic!("no create dispatch for {volume_id}: {calls:?}"))
        };
        assert_eq!(
            call_for("vol-cr-lvm")
                .volume
                .as_ref()
                .unwrap()
                .volume_spec_json,
            br#"{"backend_class":"lvm","size_bytes":1073741824}"#.to_vec(),
            "a class-carrying volume's create must carry exactly the class and size keys"
        );
        assert_eq!(
            call_for("vol-cr-bare")
                .volume
                .as_ref()
                .unwrap()
                .volume_spec_json,
            br#"{"size_bytes":536870912}"#.to_vec(),
            "a NULL-class volume's create must carry the size only — no materialized \"local\""
        );
        // The dispatch targets the volume's node and leaves the unused
        // vm_id empty (DP4: standalone volumes have no VM).
        for call in &calls {
            assert_eq!(call.node_id, "node-cr");
            assert_eq!(call.volume.as_ref().unwrap().vm_id, "");
        }

        // Both ops converged on the OK ack.
        for op_id in ["op-cr-cls", "op-cr-bare"] {
            let status: String =
                sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
                    .bind(op_id)
                    .fetch_one(&pool)
                    .await
                    .expect("op status");
            assert_eq!(status, "Succeeded", "{op_id} must converge");
        }
    }

    /// #513 PR 1: the arm refuses to dispatch a create whose volume row
    /// carries no positive capacity (the agent's open cannot provision
    /// without a size — the load-bearing §2.4 finding). The refusal is
    /// an ordinary dispatch error (not terminal-class): the operation
    /// enters the shared retry arm, byte-exactly like every other
    /// non-Unimplemented dispatch failure, and no RPC reaches the agent.
    #[tokio::test]
    async fn create_volume_dispatch_without_capacity_enters_the_retry_arm() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-cr2").await;
        seed_node_tenant_ready(&pool, "node-cr2").await;
        // No volumes row for the resource: the claim resolves
        // capacity NULL (and node via the vm fallback — seed a VM row so
        // the dispatch gets past node resolution and fails at the arm).
        seed_vm(&pool, "vol-cr-missing", "node-cr2").await;
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              desired_generation, requested_at, updated_at) \
             VALUES ('op-cr-nocap', 'idem-op-cr-nocap', 'Volume', 'vol-cr-missing', \
              'CreateVolume', 'Accepted', 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("seed capacity-less create op");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            create_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-cr2", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let (status, _, error_message, retry_count, next_retry_at, _) =
            op_row(&pool, "op-cr-nocap").await;
        assert_eq!(
            status, "RetryPending",
            "a capacity-less create is an ordinary retried dispatch error"
        );
        assert_eq!(retry_count, 1);
        assert!(next_retry_at.is_some(), "the backoff schedule is written");
        assert!(
            error_message
                .as_deref()
                .unwrap_or_default()
                .contains("positive capacity_bytes"),
            "the refusal must name the missing input: {error_message:?}"
        );
        assert!(
            agent.create_calls.lock().unwrap().is_empty(),
            "no RPC may reach the agent for a capacity-less create"
        );
    }

    /// E07.2b: an `nfs` create re-checks the node's export facts at
    /// dispatch. Facts gone (here: never reported) is an ordinary
    /// dispatch error carrying `NFS_FACTS_STALE`, and no RPC reaches the
    /// agent — the volume must never be created on an unmounted path.
    #[tokio::test]
    async fn create_volume_nfs_dispatch_without_facts_never_calls_the_agent() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-crnfs").await;
        seed_node_tenant_ready(&pool, "node-crnfs").await;
        sqlx::query(
            "UPDATE node_inventory SET storage_classes = '[\"nfs\"]' WHERE node_id = 'node-crnfs'",
        )
        .execute(&pool)
        .await
        .expect("advertise nfs inventory");
        sqlx::query(
            "INSERT INTO volumes \
             (volume_id, node_id, display_name, capacity_bytes, storage_class, image_type, migratable) \
             VALUES ('vol-cr-nfs', 'node-crnfs', 'Vol vol-cr-nfs', 1024, 'nfs', 'raw', 1)",
        )
        .execute(&pool)
        .await
        .expect("seed nfs volume");
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              desired_generation, requested_at, updated_at) \
             VALUES ('op-cr-nfs', 'idem-op-cr-nfs', 'Volume', 'vol-cr-nfs', 'CreateVolume', \
              'Accepted', 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("seed nfs create op");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            create_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-crnfs", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let (_, _, error_message, _, _, _) = op_row(&pool, "op-cr-nfs").await;
        assert!(
            error_message
                .as_deref()
                .unwrap_or_default()
                .contains("NFS_FACTS_STALE"),
            "the refusal must carry the greppable code: {error_message:?}"
        );
        assert!(
            agent.create_calls.lock().unwrap().is_empty(),
            "no RPC may reach the agent when the node has no NFS facts"
        );
    }

    /// E07.5: the create arm's binding capacity check runs on the SAME fresh
    /// facts record the eligibility gate just read. An export with room
    /// dispatches; a request above `available_bytes` is refused with
    /// `NFS_CAPACITY_EXHAUSTED` before any RPC reaches the agent.
    #[tokio::test]
    async fn create_volume_nfs_dispatch_refuses_below_fresh_available_capacity() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-cr-nfs-cap").await;
        seed_node_tenant_ready(&pool, "node-cr-nfs-cap").await;
        sqlx::query(
            "INSERT INTO volumes \
             (volume_id, node_id, display_name, capacity_bytes, storage_class, image_type, migratable) \
             VALUES ('vol-cr-nfs-roomy', 'node-cr-nfs-cap', 'Roomy', 1024, 'nfs', 'raw', 1), \
                    ('vol-cr-nfs-tight', 'node-cr-nfs-cap', 'Tight', 4096, 'nfs', 'raw', 1)",
        )
        .execute(&pool)
        .await
        .expect("seed nfs volumes");
        seed_accepted_op(
            &pool,
            "op-cr-nfs-roomy",
            "Volume",
            "vol-cr-nfs-roomy",
            "CreateVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        seed_accepted_op(
            &pool,
            "op-cr-nfs-tight",
            "Volume",
            "vol-cr-nfs-tight",
            "CreateVolume",
            "2026-01-01T00:00:01Z",
        )
        .await;
        // Fresh facts with 2048 bytes available: the 1024-byte volume fits,
        // the 4096-byte one does not. Capacity above availability is a normal
        // thin-provisioned export, not a malformed record.
        seed_nfs_facts(
            &pool,
            "node-cr-nfs-cap",
            10_000,
            2048,
            chv_common::now_unix_ms(),
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            create_status: tonic::Status::ok(""),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-cr-nfs-cap", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let calls = agent.create_calls.lock().unwrap().clone();
        assert_eq!(
            calls.len(),
            1,
            "only the volume that fits the fresh export may dispatch: {calls:?}"
        );
        assert_eq!(
            calls[0].volume.as_ref().unwrap().volume_id,
            "vol-cr-nfs-roomy"
        );
        let (_, _, error_message, _, _, _) = op_row(&pool, "op-cr-nfs-tight").await;
        let message = error_message.unwrap_or_default();
        assert!(
            message.contains("NFS_CAPACITY_EXHAUSTED"),
            "the refusal must carry the greppable code: {message}"
        );
        for expected in ["vol-cr-nfs-tight", "4096", "2048"] {
            assert!(
                message.contains(expected),
                "the refusal must name {expected:?}: {message}"
            );
        }
    }

    /// E07.5: the capacity check is *after* the freshness gate, not a
    /// replacement for it. Stale facts still refuse with `NFS_FACTS_STALE`
    /// even when their (stale) `available_bytes` would also fail the size
    /// check — capacity never masks a stale/missing report.
    #[tokio::test]
    async fn create_volume_nfs_stale_facts_refuse_before_capacity() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-cr-nfs-stale").await;
        seed_node_tenant_ready(&pool, "node-cr-nfs-stale").await;
        sqlx::query(
            "INSERT INTO volumes \
             (volume_id, node_id, display_name, capacity_bytes, storage_class, image_type, migratable) \
             VALUES ('vol-cr-nfs-stale', 'node-cr-nfs-stale', 'Stale', 4096, 'nfs', 'raw', 1)",
        )
        .execute(&pool)
        .await
        .expect("seed nfs volume");
        seed_accepted_op(
            &pool,
            "op-cr-nfs-stale",
            "Volume",
            "vol-cr-nfs-stale",
            "CreateVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        seed_nfs_facts(
            &pool,
            "node-cr-nfs-stale",
            10_000,
            1,
            chv_common::now_unix_ms() - NFS_MOUNT_STALE_AFTER_MS - 1_000,
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            create_status: tonic::Status::ok(""),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-cr-nfs-stale", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let (_, _, error_message, _, _, _) = op_row(&pool, "op-cr-nfs-stale").await;
        let message = error_message.unwrap_or_default();
        assert!(
            message.contains("NFS_FACTS_STALE"),
            "stale facts keep their freshness refusal: {message}"
        );
        assert!(
            !message.contains("NFS_CAPACITY_EXHAUSTED"),
            "capacity must not mask stale facts: {message}"
        );
        assert!(
            agent.create_calls.lock().unwrap().is_empty(),
            "no RPC may reach the agent on stale facts"
        );
    }

    #[test]
    fn nfs_capacity_refusal_is_inclusive_at_the_available_boundary() {
        assert!(
            nfs_capacity_refusal("vol-1", 1024, 2048).is_none(),
            "room below the request passes"
        );
        assert!(
            nfs_capacity_refusal("vol-1", 2048, 2048).is_none(),
            "exactly the available bytes passes"
        );
        let refusal =
            nfs_capacity_refusal("vol-1", 4096, 2048).expect("a short export must refuse");
        assert!(matches!(refusal, ChvError::ResourceExhausted { .. }));
        let message = refusal.to_string();
        assert!(message.contains("NFS_CAPACITY_EXHAUSTED:"));
        for expected in ["vol-1", "4096", "2048"] {
            assert!(
                message.contains(expected),
                "missing {expected:?}: {message}"
            );
        }
    }

    /// #513 DP7 (the CP half of the core-managed posture): an agent
    /// refusing the create with gRPC `Unimplemented` (the fail-closed
    /// core-managed gate) takes the operation terminal on the FIRST
    /// dispatch — `Failed`/`UNSUPPORTED_BY_AGENT` carrying the agent's
    /// refusal text, zero retries, no `mark_for_retry` resurrection —
    /// the #378 §7 fast-fail machinery, pinned on the new arm.
    #[tokio::test]
    async fn create_volume_dispatch_refusal_fails_fast_without_retry() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-cr3").await;
        seed_node_tenant_ready(&pool, "node-cr3").await;
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) \
             VALUES ('vol-cr-cm', 'node-cr3', 'Vol vol-cr-cm', 1024)",
        )
        .execute(&pool)
        .await
        .expect("seed volume");
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              desired_generation, requested_at, updated_at) \
             VALUES ('op-cr-cm', 'idem-op-cr-cm', 'Volume', 'vol-cr-cm', 'CreateVolume', \
              'Accepted', 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("seed create op");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            create_status: tonic::Status::unimplemented(
                "create_volume is unsupported in core-managed mode",
            ),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-cr3", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);

        // First (and only) dispatch: the op must go terminal here.
        orchestrator.tick().await.expect("tick 1");
        let (status, error_code, error_message, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-cr-cm").await;
        assert_eq!(
            status, "Failed",
            "Unimplemented is terminal on first dispatch"
        );
        assert_eq!(
            error_code.as_deref(),
            Some("UNSUPPORTED_BY_AGENT"),
            "the error code must name the cause"
        );
        assert!(
            error_message
                .as_deref()
                .unwrap_or_default()
                .contains("create_volume is unsupported in core-managed mode"),
            "the agent's refusal text must ride the error message: {error_message:?}"
        );
        assert_eq!(retry_count, 0, "no retry may be scheduled");
        assert_eq!(next_retry_at, None, "mark_for_retry must never run");
        assert!(
            completed_at.is_some(),
            "the terminal write stamps completed_at"
        );

        // Further ticks must not resurrect the terminal row or re-dispatch.
        orchestrator.tick().await.expect("tick 2");
        orchestrator.tick().await.expect("tick 3");
        assert_eq!(
            agent.create_calls.lock().unwrap().len(),
            1,
            "exactly one agent dispatch across all ticks"
        );
        let (status, _, _, retry_count, next_retry_at, _) = op_row(&pool, "op-cr-cm").await;
        assert_eq!(status, "Failed", "the terminal row stays terminal");
        assert_eq!(retry_count, 0);
        assert_eq!(next_retry_at, None);
    }

    /// #522 PR 1 (DP2): the `DeleteVolume` dispatch arm resolves the
    /// volume's class in the claim query (the attach arm's discipline)
    /// and dispatches the carrier RPC — a class-carrying volume's
    /// delete threads the class so the agent can shape the DP4 carrier
    /// locator; a NULL-class volume's delete threads the EMPTY string
    /// (never a materialized `"local"`). Dead-but-live: no producer
    /// journals a `DeleteVolume` operation until the BFF route lands
    /// (PR 2) — the rows here are seeded directly, exactly as the
    /// create arm's test does.
    #[tokio::test]
    async fn delete_volume_dispatch_carries_volume_and_class() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-dl").await;
        // A delete reclaims storage; it does not place any — the
        // schedulability gate is deliberately NOT joined (the
        // create arm's placement discipline does not apply).
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, storage_class) \
             VALUES ('vol-dl-lvm', 'node-dl', 'Vol vol-dl-lvm', 1073741824, 'lvm'), \
                     ('vol-dl-bare', 'node-dl', 'Vol vol-dl-bare', 536870912, NULL)",
        )
        .execute(&pool)
        .await
        .expect("seed volumes");
        for (op_id, volume_id) in [("op-dl-cls", "vol-dl-lvm"), ("op-dl-bare", "vol-dl-bare")] {
            sqlx::query(
                "INSERT INTO operations \
                 (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
                  desired_generation, expected_generation, requested_at, updated_at) \
                 VALUES (?, ?, 'Volume', ?, 'DeleteVolume', 'Accepted', 1, 1, \
                  '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            )
            .bind(op_id)
            .bind(format!("idem-{op_id}"))
            .bind(volume_id)
            .execute(&pool)
            .await
            .expect("seed delete-volume op");
        }

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            create_status: tonic::Status::ok(""),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-dl", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let calls = agent.delete_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 2, "both delete ops dispatched: {calls:?}");
        let call_for = |volume_id: &str| {
            calls
                .iter()
                .find(|c| c.volume_id == volume_id)
                .unwrap_or_else(|| panic!("no delete dispatch for {volume_id}: {calls:?}"))
        };
        // The dispatch targets the volume's node and resource id, and
        // threads the class through the #511 wire-key discipline (NULL
        // emits the empty string, never "local").
        assert_eq!(call_for("vol-dl-lvm").node_id, "node-dl");
        assert_eq!(call_for("vol-dl-lvm").volume_id, "vol-dl-lvm");
        assert_eq!(call_for("vol-dl-lvm").backend_class, "lvm");
        assert_eq!(
            call_for("vol-dl-bare").backend_class,
            "",
            "a NULL-class volume's delete must carry the empty class — no materialized \"local\""
        );
        // E07.2c: a non-nfs delete carries EMPTY spec bytes, so the
        // request is on-the-wire identical to the pre-E07 shape.
        assert!(
            call_for("vol-dl-lvm").volume_spec_json.is_empty(),
            "an lvm delete must not carry a volume spec"
        );
        assert!(
            call_for("vol-dl-bare").volume_spec_json.is_empty(),
            "a NULL-class delete must not carry a volume spec"
        );

        // Both ops converged on the OK ack.
        for op_id in ["op-dl-cls", "op-dl-bare"] {
            let status: String =
                sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
                    .bind(op_id)
                    .fetch_one(&pool)
                    .await
                    .expect("op status");
            assert_eq!(status, "Succeeded", "{op_id} must converge");
        }
    }

    /// #876 review: once the agent confirms a detach it stops reporting the
    /// volume as attached, so the completion hook is the only writer that can
    /// move the observed row off `Attached`. Without it the row sits at the
    /// detach generation still saying `Attached`, drift reads zero, and the
    /// false convergence hides a detach the UI never sees.
    #[tokio::test]
    async fn detach_completion_converges_observed_state_at_the_detach_generation() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-dt").await;
        seed_volume(&pool, "vol-dt", "node-dt").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-dt', 5, 'Attached', NULL)",
        )
        .execute(&pool)
        .await
        .expect("seed volume desired state");
        sqlx::query(
            "INSERT INTO volume_observed_state \
             (volume_id, observed_generation, runtime_status, health_status) \
             VALUES ('vol-dt', 5, 'Attached', 'healthy')",
        )
        .execute(&pool)
        .await
        .expect("seed observed state");
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              desired_generation, requested_at, updated_at, correlation_id) \
             VALUES ('op-dt', 'idem-op-dt', 'Volume', 'vol-dt', 'DetachVolume', 'Accepted', 6, \
              '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'vm=vm-dt:force=false')",
        )
        .execute(&pool)
        .await
        .expect("seed detach op");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            create_status: tonic::Status::ok(""),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-dt", agent);

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let status: String =
            sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = 'op-dt'")
                .fetch_one(&pool)
                .await
                .expect("operation status");
        assert_eq!(status, "Succeeded");
        let (runtime, generation, health, attached): (String, i64, Option<String>, Option<String>) =
            sqlx::query_as(
                "SELECT runtime_status, observed_generation, health_status, attached_vm_id \
             FROM volume_observed_state WHERE volume_id = 'vol-dt'",
            )
            .fetch_one(&pool)
            .await
            .expect("volume observed state");
        assert_eq!(runtime, "Available");
        assert_eq!(
            generation, 6,
            "the completion must stamp the detach generation"
        );
        assert_eq!(health, None, "a converged detach has no fabricated health");
        assert_eq!(attached, None);
    }

    /// R2-2 upgrade path: dispatch must backfill the agent's observed volume
    /// generation from the operation's caller value BEFORE the destroy, so a
    /// volume that predates the agent's generation recording can still delete.
    /// The reconcile mock records the seed and the lifecycle mock records the
    /// delete; both must carry the same pre-delete generation.
    #[tokio::test]
    async fn delete_volume_dispatch_backfills_the_agent_generation_before_destroy() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-bf").await;
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, storage_class) \
             VALUES ('vol-bf', 'node-bf', 'Vol vol-bf', 1073741824, 'lvm')",
        )
        .execute(&pool)
        .await
        .expect("seed volume");
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              desired_generation, expected_generation, requested_at, updated_at) \
             VALUES ('op-bf', 'idem-op-bf', 'Volume', 'vol-bf', 'DeleteVolume', 'Accepted', 8, 7, \
              '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("seed delete op");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let lifecycle = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            create_status: tonic::Status::ok(""),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        let reconcile = MockReconcileAgent::default();
        {
            let socket = pattern.replace("{node_id}", "node-bf");
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            let lifecycle_service =
                proto::lifecycle_service_server::LifecycleServiceServer::new(lifecycle.clone());
            let reconcile_service =
                proto::reconcile_service_server::ReconcileServiceServer::new(reconcile.clone());
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(lifecycle_service)
                    .add_service(reconcile_service)
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let seeds = reconcile
            .volume_generation_observations
            .lock()
            .unwrap()
            .clone();
        assert_eq!(seeds.len(), 1, "one backfill before the one destroy");
        assert_eq!(seeds[0].node_id, "node-bf");
        assert_eq!(seeds[0].volume_id, "vol-bf");
        assert_eq!(seeds[0].generation, 7);
        assert_eq!(
            seeds[0]
                .meta
                .as_ref()
                .map(|meta| meta.desired_state_version.as_str()),
            Some("7"),
            "the seed carries the caller's pre-bump generation"
        );

        let deletes = lifecycle.delete_calls.lock().unwrap().clone();
        assert_eq!(deletes.len(), 1);
        assert_eq!(deletes[0].volume_id, "vol-bf");
        assert_eq!(
            deletes[0].expected_generation, 7,
            "the delete carries the same value the agent was seeded with"
        );
    }

    /// E07.2c: an `nfs` delete re-resolves the node's export facts at
    /// dispatch (never a guessed path) and carries the create-side block
    /// in `volume_spec_json`, including the volume row's recorded
    /// `image_type`/`migratable`.
    #[tokio::test]
    async fn delete_volume_nfs_dispatch_carries_the_export_identity() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-dlnfs").await;
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, storage_classes) \
             VALUES ('node-dlnfs', 'x86_64', 1, 1024, '[\"nfs\"]')",
        )
        .execute(&pool)
        .await
        .expect("seed nfs inventory");
        sqlx::query(
            "INSERT INTO volumes \
             (volume_id, node_id, display_name, capacity_bytes, storage_class, image_type, migratable) \
             VALUES ('vol-dl-nfs', 'node-dlnfs', 'Vol vol-dl-nfs', 1024, 'nfs', 'raw', 1)",
        )
        .execute(&pool)
        .await
        .expect("seed nfs volume");
        seed_accepted_op(
            &pool,
            "op-dl-nfs",
            "Volume",
            "vol-dl-nfs",
            "DeleteVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        NfsMountRepository::new(pool.clone())
            .upsert(&NfsMountInput {
                node_id: NodeId::new("node-dlnfs").unwrap(),
                mount_path: "/mnt/chv-shared".into(),
                export_source: "10.0.0.5:/export/chv".into(),
                fsid: "00000000000000ab".into(),
                fstype: "nfs4".into(),
                version: "4.1".into(),
                options: Some("rw,vers=4.1,hard".into()),
                writable: true,
                sparse_capable: true,
                uid: None,
                gid: None,
                capacity_bytes: 1,
                available_bytes: 1,
                validated_unix_ms: chv_common::now_unix_ms(),
                status: NfsMountStatus::Ok,
                detail: None,
            })
            .await
            .expect("seed fresh nfs facts");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            create_status: tonic::Status::ok(""),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-dlnfs", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let calls = agent.delete_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "one delete dispatch: {calls:?}");
        assert_eq!(calls[0].backend_class, "nfs");
        assert_eq!(
            calls[0].volume_spec_json,
            br#"{"nfs":{"fsid":"00000000000000ab","image_type":"raw","migratable":true,"mount_path":"/mnt/chv-shared"}}"#.to_vec(),
            "the delete must carry the exact create-side export identity block"
        );
        let status: String =
            sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = 'op-dl-nfs'")
                .fetch_one(&pool)
                .await
                .expect("op status");
        assert_eq!(status, "Succeeded");
    }

    /// E07.2c: an `nfs` delete with no (or stale) facts is REFUSED before
    /// any agent call — never a guessed path. The refusal uses
    /// `BackendUnavailable` so the operation stays on the retry curve
    /// (a transient mount problem must not terminalise the delete).
    #[tokio::test]
    async fn delete_volume_nfs_dispatch_without_facts_never_calls_the_agent() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-dlnfs2").await;
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, storage_classes) \
             VALUES ('node-dlnfs2', 'x86_64', 1, 1024, '[\"nfs\"]')",
        )
        .execute(&pool)
        .await
        .expect("seed nfs inventory");
        sqlx::query(
            "INSERT INTO volumes \
             (volume_id, node_id, display_name, capacity_bytes, storage_class, image_type, migratable) \
             VALUES ('vol-dl-nfs2', 'node-dlnfs2', 'Vol vol-dl-nfs2', 1024, 'nfs', 'raw', 1)",
        )
        .execute(&pool)
        .await
        .expect("seed nfs volume");
        seed_accepted_op(
            &pool,
            "op-dl-nfs2",
            "Volume",
            "vol-dl-nfs2",
            "DeleteVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            create_status: tonic::Status::ok(""),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-dlnfs2", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let (status, _, error_message, retry_count, _, _) = op_row(&pool, "op-dl-nfs2").await;
        assert_eq!(
            status, "RetryPending",
            "a transient missing-facts refusal must retry, not terminalise"
        );
        assert_eq!(retry_count, 1);
        assert!(
            error_message
                .as_deref()
                .unwrap_or_default()
                .contains("NFS_FACTS_STALE"),
            "the refusal must carry the greppable code: {error_message:?}"
        );
        assert!(
            agent.delete_calls.lock().unwrap().is_empty(),
            "no RPC may reach the agent without fresh NFS facts"
        );
    }

    /// D-CL1 / contract §4 rule 10 (the dispatch half): a live, unexpired
    /// `volume_lease` row re-read at dispatch refuses the destroy before any
    /// agent RPC. The refusal is the existing retryable shape — the tick
    /// schedules `RetryPending` and keeps the `NFS_LEASE_HELD` code — so the
    /// operation waits for the holder to release instead of terminalising.
    #[tokio::test]
    async fn delete_volume_dispatch_refuses_a_live_lease_before_the_agent() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-dl-lease").await;
        seed_node(&pool, "node-holder").await;
        seed_volume(&pool, "vol-dl-lease", "node-dl-lease").await;
        seed_accepted_op(
            &pool,
            "op-dl-lease",
            "Volume",
            "vol-dl-lease",
            "DeleteVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        sqlx::query(
            "INSERT INTO volume_lease \
             (volume_id, owner_node_id, epoch, state, operation_id, purpose, \
              acquired_unix_ms, renewed_unix_ms, expires_unix_ms) \
             VALUES ('vol-dl-lease', 'node-holder', 9, 'held', 'op-holder', 'write', 0, 0, ?)",
        )
        .bind(chv_common::now_unix_ms() + 60_000)
        .execute(&pool)
        .await
        .expect("seed live volume lease");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            create_status: tonic::Status::ok(""),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-dl-lease", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let (status, _, error_message, retry_count, _, _) = op_row(&pool, "op-dl-lease").await;
        assert_eq!(
            status, "RetryPending",
            "a live-lease refusal must retry, not terminalise"
        );
        assert_eq!(retry_count, 1);
        assert!(
            error_message
                .as_deref()
                .unwrap_or_default()
                .contains("NFS_LEASE_HELD"),
            "the refusal must carry the contract code: {error_message:?}"
        );
        assert!(
            agent.delete_calls.lock().unwrap().is_empty(),
            "no destroy RPC may reach the agent under a live lease"
        );
    }

    /// #522 DP10 (the CP half of the core-managed posture): an agent
    /// refusing the delete with gRPC `Unimplemented` (the fail-closed
    /// core-managed gate) takes the operation terminal on the FIRST
    /// dispatch — `Failed`/`UNSUPPORTED_BY_AGENT` carrying the agent's
    /// refusal text, zero retries — the #378 §7 fast-fail machinery,
    /// pinned on the new arm (the create arm's twin).
    #[tokio::test]
    async fn delete_volume_dispatch_refusal_fails_fast_without_retry() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-dl2").await;
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) \
             VALUES ('vol-dl-cm', 'node-dl2', 'Vol vol-dl-cm', 1024)",
        )
        .execute(&pool)
        .await
        .expect("seed volume");
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              desired_generation, expected_generation, requested_at, updated_at) \
             VALUES ('op-dl-cm', 'idem-op-dl-cm', 'Volume', 'vol-dl-cm', 'DeleteVolume', \
              'Accepted', 1, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("seed delete op");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            create_status: tonic::Status::ok(""),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::unimplemented(
                "delete_volume is unsupported in core-managed mode",
            ),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-dl2", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);

        // First (and only) dispatch: the op must go terminal here.
        orchestrator.tick().await.expect("tick 1");
        let (status, error_code, error_message, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-dl-cm").await;
        assert_eq!(
            status, "Failed",
            "Unimplemented is terminal on first dispatch"
        );
        assert_eq!(
            error_code.as_deref(),
            Some("UNSUPPORTED_BY_AGENT"),
            "the error code must name the cause"
        );
        assert!(
            error_message
                .as_deref()
                .unwrap_or_default()
                .contains("delete_volume is unsupported in core-managed mode"),
            "the agent's refusal text must ride the error message: {error_message:?}"
        );
        assert_eq!(retry_count, 0, "no retry may be scheduled");
        assert_eq!(next_retry_at, None, "mark_for_retry must never run");
        assert!(
            completed_at.is_some(),
            "the terminal write stamps completed_at"
        );

        // Further ticks must not resurrect the terminal row or re-dispatch.
        orchestrator.tick().await.expect("tick 2");
        assert_eq!(
            agent.delete_calls.lock().unwrap().len(),
            1,
            "exactly one agent dispatch across all ticks"
        );
        let (status, _, _, retry_count, next_retry_at, _) = op_row(&pool, "op-dl-cm").await;
        assert_eq!(status, "Failed", "the terminal row stays terminal");
        assert_eq!(retry_count, 0);
        assert_eq!(next_retry_at, None);
    }

    // ============================================================
    // #355 PR 1 — the UpdateNetworkPolicy dispatch carrier (fan-out)
    // (design docs/design/issue-355-network-policy-dispatch.md, §3
    // Option A + DP2; the M2.2b carve-out is pinned agent-side)
    // ============================================================

    /// Seeds a network + desired-state row with the given ruleset and
    /// generation, and (optionally) a VM with a NIC on it at the given
    /// node. The networks row is the fleet shape the design targets:
    /// `node_id` NULL (an operator-created network has no owning node
    /// — DP2's whole premise).
    async fn seed_network_policy_fixture(
        pool: &StorePool,
        network_id: &str,
        firewall_rules_json: Option<&str>,
        desired_generation: i64,
    ) {
        sqlx::query("INSERT INTO networks (network_id, node_id, display_name) VALUES (?, NULL, ?)")
            .bind(network_id)
            .bind(format!("Net {network_id}"))
            .execute(pool)
            .await
            .expect("insert network");
        sqlx::query(
            "INSERT INTO network_desired_state \
             (network_id, desired_generation, desired_status, cidr, gateway, dhcp_enabled, \
              ipam_mode, is_default, firewall_rules_json) \
             VALUES (?, ?, 'Pending', '10.200.0.0/24', '10.200.0.1', 1, 'internal', 0, ?)",
        )
        .bind(network_id)
        .bind(desired_generation)
        .bind(firewall_rules_json)
        .execute(pool)
        .await
        .expect("seed network desired state");
    }

    async fn seed_vm_with_nic(
        pool: &StorePool,
        vm_id: &str,
        node_id: &str,
        network_id: &str,
        desired_status: Option<&str>,
    ) {
        seed_node(pool, node_id).await;
        seed_vm(pool, vm_id, node_id).await;
        sqlx::query(
            "INSERT INTO vm_nic_desired_state (nic_id, vm_id, network_id, mac_address) \
             VALUES (?, ?, ?, '52:54:00:00:00:01')",
        )
        .bind(format!("nic-{vm_id}"))
        .bind(vm_id)
        .bind(network_id)
        .execute(pool)
        .await
        .expect("seed vm nic");
        if let Some(status) = desired_status {
            sqlx::query("UPDATE vm_desired_state SET desired_status = ? WHERE vm_id = ?")
                .bind(status)
                .bind(vm_id)
                .execute(pool)
                .await
                .expect("set vm desired_status");
        }
    }

    /// #355 PR 1 (DP2): the dispatch fans out to every node with a
    /// LIVE attached VM on the network — the fleet-network shape where
    /// `networks.node_id` is meaningless — threading the stored
    /// ruleset and the NDS generation (the DP7 fence rides
    /// meta.desired_state_version), and a Deleting VM's node is
    /// excluded (tombstone-aware target resolution). Dead-but-live: no
    /// producer journals an `UpdateNetworkPolicy` operation until the
    /// BFF route lands (PR 2) — the row here is seeded directly, exactly
    /// as the volume arms' tests do.
    #[tokio::test]
    async fn update_network_policy_fans_out_to_nodes_with_live_attached_vms() {
        let pool = create_test_pool().await;
        let policy = r#"[{"direction":"ingress","action":"accept","protocol":"icmp","source":"10.200.0.0/24"}]"#;
        seed_network_policy_fixture(&pool, "net-np", Some(policy), 4).await;
        seed_vm_with_nic(&pool, "vm-np-a", "node-np-a", "net-np", None).await;
        seed_vm_with_nic(&pool, "vm-np-b", "node-np-b", "net-np", None).await;
        // A Deleting VM's node must NOT join the target set.
        seed_vm_with_nic(
            &pool,
            "vm-np-dying",
            "node-np-dying",
            "net-np",
            Some("Deleting"),
        )
        .await;
        seed_accepted_op(
            &pool,
            "op-np",
            "Network",
            "net-np",
            "UpdateNetworkPolicy",
            "2026-01-01T00:00:00Z",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            create_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-np-a", agent.clone());
        spawn_mock_lifecycle_agent(&pattern, "node-np-b", agent.clone());
        spawn_mock_lifecycle_agent(&pattern, "node-np-dying", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let calls = agent.network_policy_calls.lock().unwrap().clone();
        assert_eq!(
            calls.len(),
            2,
            "exactly the two live nodes dispatch, not the Deleting VM's node: {calls:?}"
        );
        let mut target_nodes: Vec<&str> = calls.iter().map(|c| c.node_id.as_str()).collect();
        target_nodes.sort_unstable();
        assert_eq!(target_nodes, ["node-np-a", "node-np-b"]);
        for call in &calls {
            assert_eq!(call.network_id, "net-np");
            assert_eq!(call.policy_json, policy.as_bytes().to_vec());
            assert_eq!(
                call.meta.as_ref().map(|m| m.desired_state_version.as_str()),
                Some("4"),
                "the NDS generation rides meta.desired_state_version (the DP7 fence)"
            );
        }
        let status: String =
            sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
                .bind("op-np")
                .fetch_one(&pool)
                .await
                .expect("op status");
        assert_eq!(status, "Succeeded", "the fan-out converged on the OK acks");
    }

    /// #355 PR 1: the #360 discipline (unchanged by this PR) — a
    /// semantically empty ruleset is never dispatched; the operation
    /// completes no-op Succeeded rather than failing. PR 3 flips the
    /// semantics (DP4, ruled 2026-10-08: `[]` = baseline +
    /// default-deny).
    #[tokio::test]
    async fn update_network_policy_empty_ruleset_dispatches_the_dp4_baseline() {
        let pool = create_test_pool().await;
        seed_network_policy_fixture(&pool, "net-np-empty", Some("[]"), 2).await;
        seed_vm_with_nic(&pool, "vm-np-empty", "node-np-empty", "net-np-empty", None).await;
        seed_accepted_op(
            &pool,
            "op-np-empty",
            "Network",
            "net-np-empty",
            "UpdateNetworkPolicy",
            "2026-01-01T00:00:00Z",
        )
        .await;
        // The never-set (NULL) ruleset arm: same DP4 meaning ("no user
        // rules" → baseline). Unreachable from the BFF producer (it
        // journals only when firewall_rules rode the request), but the
        // arm is generic — pin the resolution so a future producer
        // cannot reintroduce an unfiltered skip for rule-less
        // networks.
        seed_network_policy_fixture(&pool, "net-np-null", None, 3).await;
        seed_vm_with_nic(&pool, "vm-np-null", "node-np-null", "net-np-null", None).await;
        seed_accepted_op(
            &pool,
            "op-np-null",
            "Network",
            "net-np-null",
            "UpdateNetworkPolicy",
            "2026-01-01T00:00:00Z",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            create_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-np-empty", agent.clone());
        spawn_mock_lifecycle_agent(&pattern, "node-np-null", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        // DP4 (ruled 2026-10-08): `[]` = no user rules → the shared
        // BASELINE + default-deny is dispatched to the attached node —
        // the pre-DP4 #360 no-op is gone, and the bytes the agent's
        // fence sees are the shared module's baseline verbatim (with
        // the generation riding meta.desired_state_version). The
        // never-set (NULL) ruleset resolves identically.
        let calls = agent.network_policy_calls.lock().unwrap().clone();
        assert_eq!(
            calls.len(),
            2,
            "the empty and never-set rulesets each dispatch the baseline (DP4): {calls:?}"
        );
        let mut by_network: std::collections::HashMap<&str, &proto::ApplyNetworkPolicyRequest> =
            calls.iter().map(|c| (c.network_id.as_str(), c)).collect();
        for (network_id, generation) in [("net-np-empty", "2"), ("net-np-null", "3")] {
            let call = by_network
                .remove(network_id)
                .unwrap_or_else(|| panic!("no dispatch for {network_id}: {calls:?}"));
            assert_eq!(
                call.policy_json,
                chv_common::firewall::baseline_policy_json().into_bytes(),
                "{network_id}: the dispatched bytes are the shared DP4 baseline verbatim"
            );
            assert_eq!(
                call.meta.as_ref().map(|m| m.desired_state_version.as_str()),
                Some(generation),
                "{network_id}: the DP7 fence rides the NDS generation"
            );
        }
        assert!(by_network.is_empty(), "no unexpected dispatches: {calls:?}");
        let (status, _, _, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-np-empty").await;
        assert_eq!(
            status, "Succeeded",
            "the dispatch completes, it does not fail"
        );
        assert_eq!(retry_count, 0);
        assert_eq!(next_retry_at, None);
        assert!(
            completed_at.is_some(),
            "the terminal write stamps completed_at"
        );
        let (status, _, _, _, _, completed_at) = op_row(&pool, "op-np-null").await;
        assert_eq!(status, "Succeeded", "the never-set dispatch completes too");
        assert!(completed_at.is_some());
    }

    /// #355 PR 1 (DP2): a fleet network with rules but no attached VMs
    /// yet is the normal create-then-populate order — zero targets is
    /// a no-op Succeeded (the attach-time snapshot path applies the
    /// policy at first materialization), not a failure.
    #[tokio::test]
    async fn update_network_policy_without_attached_vms_is_a_noop_success() {
        let pool = create_test_pool().await;
        seed_network_policy_fixture(
            &pool,
            "net-np-bare",
            Some(r#"[{"direction":"ingress","action":"accept","protocol":"icmp"}]"#),
            3,
        )
        .await;
        seed_accepted_op(
            &pool,
            "op-np-bare",
            "Network",
            "net-np-bare",
            "UpdateNetworkPolicy",
            "2026-01-01T00:00:00Z",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        let (status, _, _, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-np-bare").await;
        assert_eq!(status, "Succeeded", "zero targets is a no-op success");
        assert_eq!(retry_count, 0);
        assert_eq!(next_retry_at, None);
        assert!(
            completed_at.is_some(),
            "the terminal write stamps completed_at"
        );
    }

    /// #355 PR 1 review fold: the two remaining no-op branches — a
    /// missing NDS row (the op's network was deleted before the
    /// dispatch claimed it) and a `'Deleting'` NDS row (the policy
    /// update raced the network delete) — complete no-op `Succeeded`,
    /// never a failure: the delete path tears the topology down at
    /// last-detach, so there is nothing to apply.
    #[tokio::test]
    async fn update_network_policy_missing_or_deleting_nds_is_a_noop_success() {
        let pool = create_test_pool().await;
        // Missing NDS: the op names a network with no desired-state
        // row at all.
        seed_accepted_op(
            &pool,
            "op-np-missing",
            "Network",
            "net-np-gone",
            "UpdateNetworkPolicy",
            "2026-01-01T00:00:00Z",
        )
        .await;
        // Deleting NDS: the row exists but is tombstoned.
        seed_network_policy_fixture(
            &pool,
            "net-np-del",
            Some(r#"[{"direction":"ingress","action":"accept","protocol":"icmp"}]"#),
            2,
        )
        .await;
        sqlx::query("UPDATE network_desired_state SET desired_status = 'Deleting' WHERE network_id = 'net-np-del'")
            .execute(&pool)
            .await
            .expect("tombstone the NDS row");
        seed_accepted_op(
            &pool,
            "op-np-del",
            "Network",
            "net-np-del",
            "UpdateNetworkPolicy",
            "2026-01-01T00:00:00Z",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        // A live target on the Deleting network would dispatch if the
        // tombstone check were missing — seed one and prove it does
        // not (the branch is not vacuously safe).
        seed_vm_with_nic(&pool, "vm-np-del", "node-np-del", "net-np-del", None).await;
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            create_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-np-del", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        assert!(
            agent.network_policy_calls.lock().unwrap().is_empty(),
            "neither a missing nor a Deleting NDS row may dispatch — the live target on the \
             tombstoned network proves the branch is not vacuously safe"
        );
        for op_id in ["op-np-missing", "op-np-del"] {
            let (status, error_code, _, retry_count, next_retry_at, completed_at) =
                op_row(&pool, op_id).await;
            assert_eq!(status, "Succeeded", "{op_id} completes as a no-op");
            assert_eq!(error_code, None, "{op_id} carries no failure cause");
            assert_eq!(retry_count, 0);
            assert_eq!(next_retry_at, None);
            assert!(
                completed_at.is_some(),
                "{op_id}'s terminal write stamps completed_at"
            );
        }
    }

    /// A `MockLifecycleAgent` preset for the #355 network-policy fan-out
    /// tests: only the policy status varies; every sibling surface
    /// stays at its inert default (snapshot/VM refusals, OK acks
    /// elsewhere).
    fn network_policy_mock_agent(network_policy_status: tonic::Status) -> MockLifecycleAgent {
        MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status,
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            create_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        }
    }

    /// #355 PR 1 review round 2: the MIXED-failure branch — one node
    /// acks, one node's transport is DOWN (a connect failure, not an
    /// `Unimplemented` refusal) — must stay on the shared retry curve
    /// (`RetryPending`, a scheduled retry), NOT go terminal: the
    /// overlay arm's `update_overlay_fan_out_mixed_failure_keeps_retry_semantics`
    /// discipline, now pinned for the network-policy leg too.
    #[tokio::test]
    async fn update_network_policy_mixed_failure_keeps_retry_semantics() {
        let pool = create_test_pool().await;
        seed_network_policy_fixture(
            &pool,
            "net-np-mix",
            Some(r#"[{"direction":"ingress","action":"accept","protocol":"icmp"}]"#),
            2,
        )
        .await;
        seed_vm_with_nic(&pool, "vm-np-mix-a", "node-np-mix-a", "net-np-mix", None).await;
        seed_vm_with_nic(&pool, "vm-np-mix-b", "node-np-mix-b", "net-np-mix", None).await;
        seed_accepted_op(
            &pool,
            "op-np-mix",
            "Network",
            "net-np-mix",
            "UpdateNetworkPolicy",
            "2026-01-01T00:00:00Z",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        // Node A: a healthy agent. Node B: NO socket at all — the
        // connect failure is a transport error, not a refusal, so the
        // fan-out is MIXED (all_refusals = false).
        let agent_a = network_policy_mock_agent(tonic::Status::ok(""));
        spawn_mock_lifecycle_agent(&pattern, "node-np-mix-a", agent_a.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        // The healthy node dispatched exactly once...
        assert_eq!(
            agent_a.network_policy_calls.lock().unwrap().len(),
            1,
            "the reachable node's dispatch happened"
        );
        // ...and the op sits on the retry curve, not terminal.
        let (status, error_code, _, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-np-mix").await;
        assert_eq!(
            status, "RetryPending",
            "a mixed failure retries — it does not go terminal"
        );
        assert_eq!(
            error_code.as_deref(),
            Some("AGENT_REJECTED"),
            "the single retry transition records the dispatch cause; the row is \
             not terminal (`completed_at` stays NULL)"
        );
        assert_eq!(retry_count, 1, "exactly one retry is scheduled");
        assert!(
            next_retry_at.is_some(),
            "the retry is scheduled for the future"
        );
        assert_eq!(completed_at, None, "the op is not completed");
    }

    /// #355 PR 1 review round 2: the partial-success ALL-REFUSALS
    /// shape — one node acks, one node refuses `unimplemented` (the
    /// mixed-version fleet rollout shape) — goes terminal
    /// `Failed`/`UNSUPPORTED_BY_AGENT` on the first dispatch AND the
    /// #502 roll-up names the applied set alongside the refusing set.
    #[tokio::test]
    async fn update_network_policy_partial_refusal_names_the_applied_set() {
        let pool = create_test_pool().await;
        seed_network_policy_fixture(
            &pool,
            "net-np-part",
            Some(r#"[{"direction":"ingress","action":"accept","protocol":"icmp"}]"#),
            2,
        )
        .await;
        seed_vm_with_nic(&pool, "vm-np-part-a", "node-np-part-a", "net-np-part", None).await;
        seed_vm_with_nic(&pool, "vm-np-part-b", "node-np-part-b", "net-np-part", None).await;
        seed_accepted_op(
            &pool,
            "op-np-part",
            "Network",
            "net-np-part",
            "UpdateNetworkPolicy",
            "2026-01-01T00:00:00Z",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent_a = network_policy_mock_agent(tonic::Status::ok(""));
        let agent_b = network_policy_mock_agent(tonic::Status::unimplemented(
            "apply_network_policy is not served by this agent version",
        ));
        spawn_mock_lifecycle_agent(&pattern, "node-np-part-a", agent_a.clone());
        spawn_mock_lifecycle_agent(&pattern, "node-np-part-b", agent_b.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick");

        // Both nodes were attempted...
        assert_eq!(
            agent_a.network_policy_calls.lock().unwrap().len(),
            1,
            "the accepting node's dispatch happened"
        );
        assert_eq!(
            agent_b.network_policy_calls.lock().unwrap().len(),
            1,
            "the refusing node was attempted too"
        );
        // ...the op went terminal with the refusal cause...
        let (status, error_code, error_message, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-np-part").await;
        assert_eq!(status, "Failed", "an all-refusals fan-out is terminal");
        assert_eq!(error_code.as_deref(), Some("UNSUPPORTED_BY_AGENT"));
        assert_eq!(retry_count, 0);
        assert_eq!(next_retry_at, None);
        assert!(completed_at.is_some());
        // ...and the roll-up names BOTH sets (the #502 discipline).
        let message = error_message.as_deref().unwrap_or_default();
        assert!(
            message.contains("refused by all"),
            "the all-refusals shape is named: {message:?}"
        );
        assert!(
            message.contains("applied on 1 node(s): node-np-part-a"),
            "the applied set is named beside the refusing set: {message:?}"
        );
    }

    /// #355 PR 1: the #378 §7 fast-fail, network-policy leg — an
    /// all-refusals fan-out (every agent answering `unimplemented`,
    /// e.g. a mixed-version fleet before the agent leg rolls out)
    /// goes terminal `Failed` / `UNSUPPORTED_BY_AGENT` on the first
    /// dispatch with no retry, exactly like the volume carriers.
    #[tokio::test]
    async fn update_network_policy_refusal_fails_fast_without_retry() {
        let pool = create_test_pool().await;
        seed_network_policy_fixture(
            &pool,
            "net-np-ref",
            Some(r#"[{"direction":"ingress","action":"accept","protocol":"icmp"}]"#),
            2,
        )
        .await;
        seed_vm_with_nic(&pool, "vm-np-ref", "node-np-ref", "net-np-ref", None).await;
        seed_accepted_op(
            &pool,
            "op-np-ref",
            "Network",
            "net-np-ref",
            "UpdateNetworkPolicy",
            "2026-01-01T00:00:00Z",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::unimplemented(
                "apply_network_policy is not served by this agent version",
            ),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            create_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-np-ref", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);

        // First (and only) dispatch: the op must go terminal here.
        orchestrator.tick().await.expect("tick 1");
        let (status, error_code, error_message, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-np-ref").await;
        assert_eq!(
            status, "Failed",
            "Unimplemented is terminal on first dispatch"
        );
        assert_eq!(
            error_code.as_deref(),
            Some("UNSUPPORTED_BY_AGENT"),
            "the error code must name the cause"
        );
        assert!(
            error_message
                .as_deref()
                .unwrap_or_default()
                .contains("refused by all"),
            "the roll-up must name the all-refusals shape: {error_message:?}"
        );
        assert_eq!(retry_count, 0, "no retry may be scheduled");
        assert_eq!(next_retry_at, None, "mark_for_retry must never run");
        assert!(
            completed_at.is_some(),
            "the terminal write stamps completed_at"
        );

        // Further ticks must not resurrect the terminal row or re-dispatch.
        orchestrator.tick().await.expect("tick 2");
        orchestrator.tick().await.expect("tick 3");
        assert_eq!(
            agent.network_policy_calls.lock().unwrap().len(),
            1,
            "exactly one agent dispatch across all ticks"
        );
        let (status, _, _, retry_count, next_retry_at, _) = op_row(&pool, "op-np-ref").await;
        assert_eq!(status, "Failed", "the terminal row stays terminal");
        assert_eq!(retry_count, 0);
        assert_eq!(next_retry_at, None);
    }

    // ============================================================
    // #368 P2 — bounded re-drive of terminally-failed creates
    // (design §7 CP rows; see docs/design/issue-368-journaled-create-redrive.md)
    // ============================================================

    /// Seed the #368 zombie shape's observed half: the agent-reported
    /// state says the create terminally failed with a Core failure code
    /// (#368 P1 telemetry), while the desired state still demands the VM.
    async fn seed_failed_observed_state(
        pool: &StorePool,
        vm_id: &str,
        node_id: &str,
        failure_code: &str,
    ) {
        seed_vm(pool, vm_id, node_id).await;
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, node_id, last_error) \
             VALUES (?, 0, 'Failed', ?, ?)",
        )
        .bind(vm_id)
        .bind(node_id)
        .bind(failure_code)
        .execute(pool)
        .await
        .expect("insert vm_observed_state");
    }

    /// Seed the journaled ORIGINAL create operation for a VM (the row
    /// the re-drive derives its generation from), in the given status.
    async fn seed_journaled_create(
        pool: &StorePool,
        vm_id: &str,
        create_generation: i64,
        status: &str,
        error_code: &str,
    ) {
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              desired_generation, error_code, requested_at, updated_at) \
             VALUES (?, ?, 'vm', ?, 'create', ?, ?, ?, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .bind(format!("op-create-{vm_id}"))
        .bind(format!("idem-create-{vm_id}"))
        .bind(vm_id)
        .bind(status)
        .bind(create_generation)
        .bind(error_code)
        .execute(pool)
        .await
        .expect("insert original create operation");
    }

    /// Seed one already-issued `RecreateVm` operation (a prior re-drive
    /// attempt) in the given status with the given `updated_at` (the
    /// backoff anchor).
    async fn seed_recreate_op(
        pool: &StorePool,
        vm_id: &str,
        create_generation: i64,
        attempt: i64,
        status: &str,
        updated_at: &str,
    ) {
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              desired_generation, requested_at, updated_at) \
             VALUES (?, ?, 'vm', ?, 'RecreateVm', ?, ?, '2026-01-01T00:00:00Z', ?)",
        )
        .bind(format!("op-recreate-{vm_id}-{attempt}"))
        .bind(format!("recreate:{vm_id}:{create_generation}:{attempt}"))
        .bind(vm_id)
        .bind(status)
        .bind(create_generation)
        .bind(updated_at)
        .execute(pool)
        .await
        .expect("insert prior re-drive operation");
    }

    /// All `RecreateVm` operation rows for a VM, as
    /// (idempotency_key, status, error_code, correlation_id,
    /// desired_generation).
    async fn recreate_op_rows(
        pool: &StorePool,
        vm_id: &str,
    ) -> Vec<(String, String, Option<String>, Option<String>, Option<i64>)> {
        sqlx::query_as(
            "SELECT idempotency_key, status, error_code, correlation_id, desired_generation \
             FROM operations \
             WHERE resource_kind = 'vm' AND resource_id = ? AND operation_type = 'RecreateVm'",
        )
        .bind(vm_id)
        .fetch_all(pool)
        .await
        .expect("select RecreateVm operations")
    }

    fn test_orchestrator(pool: &StorePool, socket_pattern: &str) -> Orchestrator {
        Orchestrator::new(
            pool.clone(),
            OperationRepository::new(pool.clone()),
            socket_pattern.to_string(),
            "/kernel".to_string(),
            String::new(),
            NodeClientPool::new(),
            crate::convergence_metrics::new_shared(),
        )
    }

    /// §7 CP row "re-drive happy path": the #368 zombie shape (desired
    /// state still demands the VM, observed state reports the create
    /// terminally failed, the original create is journaled terminal)
    /// is selected and re-issued as a NEW `RecreateVm` operation at the
    /// ORIGINAL create's generation — never a resurrection of the
    /// failed op. A VM that never hit a terminally-failed create is not
    /// touched.
    #[tokio::test]
    async fn redrive_failed_create_issues_new_recreate_operation() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_failed_observed_state(&pool, "vm-zombie", "node-a", "RUNTIME_UNAVAILABLE").await;
        seed_journaled_create(&pool, "vm-zombie", 3, "Failed", "RUNTIME_UNAVAILABLE").await;
        // Control: a healthy VM must not be re-driven.
        seed_vm(&pool, "vm-healthy", "node-a").await;
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, node_id) \
             VALUES ('vm-healthy', 3, 'Running', 'node-a')",
        )
        .execute(&pool)
        .await
        .expect("insert healthy observed state");

        test_orchestrator(&pool, "")
            .redrive_failed_creates()
            .await
            .expect("re-drive pass");

        let rows = recreate_op_rows(&pool, "vm-zombie").await;
        assert_eq!(rows.len(), 1, "exactly one re-drive operation: {rows:?}");
        assert_eq!(rows[0].0, "recreate:vm-zombie:3:1");
        assert_eq!(rows[0].1, "Accepted");
        assert_eq!(
            rows[0].4,
            Some(3),
            "the re-drive re-issues the ORIGINAL create's generation"
        );
        assert_eq!(rows[0].3.as_deref(), Some("redrive-attempt=1"));

        assert!(
            recreate_op_rows(&pool, "vm-healthy").await.is_empty(),
            "VMs that never hit a terminally-failed create are not re-driven"
        );
        // The failed op stays terminal: the original create was not
        // resurrected or mutated.
        let original: (String,) = sqlx::query_as(
            "SELECT status FROM operations WHERE idempotency_key = 'idem-create-vm-zombie'",
        )
        .fetch_one(&pool)
        .await
        .expect("original create op");
        assert_eq!(original.0, "Failed", "failed ops stay terminal");
    }

    /// §7 CP row "operator delete during re-drive stops the loop": a
    /// `Deleted` desired power state (the operator-delete intent,
    /// persisted before any delete dispatch) means the desired state no
    /// longer demands the VM — nothing is re-driven.
    #[tokio::test]
    async fn redrive_refuses_operator_deleted_vm() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_failed_observed_state(&pool, "vm-deleted", "node-a", "RUNTIME_UNAVAILABLE").await;
        seed_journaled_create(&pool, "vm-deleted", 1, "Failed", "RUNTIME_UNAVAILABLE").await;
        sqlx::query("UPDATE vm_desired_state SET desired_power_state = 'Deleted' WHERE vm_id = ?")
            .bind("vm-deleted")
            .execute(&pool)
            .await
            .expect("mark desired state Deleted");

        test_orchestrator(&pool, "")
            .redrive_failed_creates()
            .await
            .expect("re-drive pass");

        assert!(
            recreate_op_rows(&pool, "vm-deleted").await.is_empty(),
            "an operator-deleted VM must not be re-driven"
        );
    }

    /// §7 CP row "in-flight create-family gate": any incomplete
    /// create-family operation (`create`/`CreateVm`/`RecreateVm` in
    /// Accepted/RetryPending/Running) holds the gate closed. This is
    /// also the CP half of crash-during-re-drive safety: a re-drive
    /// crashed mid-dispatch is left Running and stops the loop until the
    /// CP-side op resolves — `reap_stuck_operations` re-queues the stuck
    /// Running row back to Accepted and the dispatch-retry path drives it
    /// to a terminal status (the agent-side requeued create is recovered
    /// separately, by the operator's inspect-required resolve RPC).
    #[tokio::test]
    async fn redrive_refuses_incomplete_create_family_in_flight() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        let cases = [
            ("create", "Accepted"),
            ("CreateVm", "RetryPending"),
            ("RecreateVm", "Running"),
            ("RecreateVm", "RetryPending"),
        ];
        for (idx, (op_type, status)) in cases.iter().enumerate() {
            let vm_id = format!("vm-inflight-{idx}");
            seed_failed_observed_state(&pool, &vm_id, "node-a", "RUNTIME_UNAVAILABLE").await;
            sqlx::query(
                "INSERT INTO operations \
                 (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
                  status, desired_generation, requested_at, updated_at) \
                 VALUES (?, ?, 'vm', ?, ?, ?, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            )
            .bind(format!("op-inflight-{idx}"))
            .bind(format!("idem-inflight-{idx}"))
            .bind(&vm_id)
            .bind(op_type)
            .bind(status)
            .execute(&pool)
            .await
            .expect("insert in-flight operation");
        }

        test_orchestrator(&pool, "")
            .redrive_failed_creates()
            .await
            .expect("re-drive pass");

        for (idx, (op_type, _)) in cases.iter().enumerate() {
            let vm_id = format!("vm-inflight-{idx}");
            let expected = if *op_type == "RecreateVm" { 1 } else { 0 };
            assert_eq!(
                recreate_op_rows(&pool, &vm_id).await.len(),
                expected,
                "an incomplete create-family op in flight must hold the gate closed for {vm_id}"
            );
        }
    }

    /// §7 CP row "bounded backoff": re-drives are spaced by the
    /// dispatch-retry backoff curve (10s * 2^(attempt-1)) measured from
    /// the previous re-drive's last update. A fresh prior re-drive is
    /// skipped; once its backoff window has elapsed the next attempt is
    /// issued.
    #[tokio::test]
    async fn redrive_backoff_spaces_attempts() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_failed_observed_state(&pool, "vm-backoff", "node-a", "RUNTIME_UNAVAILABLE").await;
        seed_journaled_create(&pool, "vm-backoff", 1, "Failed", "RUNTIME_UNAVAILABLE").await;
        // A prior re-drive updated "now" — inside the 10s window.
        seed_recreate_op(
            &pool,
            "vm-backoff",
            1,
            1,
            "Failed",
            &chv_common::datetime::format_rfc3339(time::OffsetDateTime::now_utc()),
        )
        .await;

        test_orchestrator(&pool, "")
            .redrive_failed_creates()
            .await
            .expect("re-drive pass (backoff)");
        assert_eq!(
            recreate_op_rows(&pool, "vm-backoff").await.len(),
            1,
            "a re-drive inside its backoff window must not be re-issued"
        );

        // Elapse the window: backdate the prior re-drive's update.
        sqlx::query(
            "UPDATE operations SET updated_at = '2026-01-01T00:00:00Z' \
                     WHERE idempotency_key = 'recreate:vm-backoff:1:1'",
        )
        .execute(&pool)
        .await
        .expect("backdate prior re-drive");

        test_orchestrator(&pool, "")
            .redrive_failed_creates()
            .await
            .expect("re-drive pass (due)");
        let rows = recreate_op_rows(&pool, "vm-backoff").await;
        assert_eq!(
            rows.len(),
            2,
            "the next attempt is issued once due: {rows:?}"
        );
        assert!(
            rows.iter().any(|r| r.0 == "recreate:vm-backoff:1:2"),
            "attempt numbering advances: {rows:?}"
        );
    }

    /// §7 CP row "exhaustion → Failed with reason": once
    /// `MAX_DISPATCH_RETRIES` re-drives have been issued, the pass
    /// marks the VM visibly Failed via a terminal `RecreateVm`
    /// operation carrying `CREATE_REDRIVE_EXHAUSTED` and the reported
    /// Core failure code — never a silent zombie. The fixed marker key
    /// converges repeat passes on the one row.
    #[tokio::test]
    async fn redrive_exhaustion_marks_vm_failed_with_reason() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_failed_observed_state(&pool, "vm-exhausted", "node-a", "RUNTIME_UNAVAILABLE").await;
        // Production shape: the CP create op is `Succeeded` at submit-level
        // ack; the Core effect is what failed.
        seed_journaled_create(&pool, "vm-exhausted", 2, "Succeeded", "").await;
        for attempt in 1..=i64::from(MAX_DISPATCH_RETRIES) {
            seed_recreate_op(
                &pool,
                "vm-exhausted",
                2,
                attempt,
                "Failed",
                "2026-01-01T00:00:00Z",
            )
            .await;
        }

        test_orchestrator(&pool, "")
            .redrive_failed_creates()
            .await
            .expect("re-drive pass (exhausted)");

        let rows = recreate_op_rows(&pool, "vm-exhausted").await;
        let marker = rows
            .iter()
            .find(|r| r.0 == "recreate:vm-exhausted:2:exhausted")
            .unwrap_or_else(|| panic!("exhaustion marker must exist: {rows:?}"));
        assert_eq!(marker.1, "Failed", "the marker is terminal Failed");
        assert_eq!(
            marker.2.as_deref(),
            Some("CREATE_REDRIVE_EXHAUSTED"),
            "the marker carries the exhaustion code"
        );
        assert!(
            rows.iter().all(|r| r.0 != "recreate:vm-exhausted:2:4"),
            "no attempt beyond the bound is issued"
        );
        let marker_message: String = sqlx::query_scalar(
            "SELECT error_message FROM operations \
             WHERE idempotency_key = 'recreate:vm-exhausted:2:exhausted'",
        )
        .fetch_one(&pool)
        .await
        .expect("marker error_message");
        assert!(
            marker_message.contains("RUNTIME_UNAVAILABLE"),
            "the marker reports the agent's failure code: {marker_message}"
        );
        // #969: the create task itself stops reporting submit-level success.
        let (create_status, create_code): (String, Option<String>) = sqlx::query_as(
            "SELECT status, error_code FROM operations WHERE operation_id = 'op-create-vm-exhausted'",
        )
        .fetch_one(&pool)
        .await
        .expect("read the create operation");
        assert_eq!(create_status, "Failed");
        assert_eq!(
            create_code.as_deref(),
            Some("CREATE_REDRIVE_EXHAUSTED"),
            "the create task must carry the terminal exhaustion outcome"
        );

        // A repeat pass converges on the one marker row (no duplication,
        // no re-marking).
        test_orchestrator(&pool, "")
            .redrive_failed_creates()
            .await
            .expect("repeat re-drive pass");
        assert_eq!(
            recreate_op_rows(&pool, "vm-exhausted").await.len(),
            rows.len(),
            "repeat passes must not duplicate the exhaustion marker"
        );
    }

    /// #969 review round 2: the exhaustion marker and the create-task
    /// correction are two writes. If the process dies (or the correction
    /// fails) between them, a later pass finds a terminal fixed-key marker and
    /// must STILL correct the advertised create task; otherwise it stays
    /// falsely `Succeeded` forever.
    #[tokio::test]
    async fn redrive_exhaustion_replay_corrects_a_stale_succeeded_create_task() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_failed_observed_state(
            &pool,
            "vm-exhausted-replay",
            "node-a",
            "RUNTIME_UNAVAILABLE",
        )
        .await;
        seed_journaled_create(&pool, "vm-exhausted-replay", 2, "Succeeded", "").await;
        for attempt in 1..=i64::from(MAX_DISPATCH_RETRIES) {
            seed_recreate_op(
                &pool,
                "vm-exhausted-replay",
                2,
                attempt,
                "Failed",
                "2026-01-01T00:00:00Z",
            )
            .await;
        }
        // The previous tick terminalized the marker but never reached the
        // create-task correction.
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              error_code, requested_at, updated_at) \
             VALUES ('op-marker-replay', 'recreate:vm-exhausted-replay:2:exhausted', 'vm', \
                     'vm-exhausted-replay', 'RecreateVm', 'Failed', 'CREATE_REDRIVE_EXHAUSTED', \
                     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("seed the pre-existing exhaustion marker");

        test_orchestrator(&pool, "")
            .redrive_failed_creates()
            .await
            .expect("re-drive pass over a pre-existing marker");

        let (status, code): (String, Option<String>) = sqlx::query_as(
            "SELECT status, error_code FROM operations \
             WHERE operation_id = 'op-create-vm-exhausted-replay'",
        )
        .fetch_one(&pool)
        .await
        .expect("read the create operation");
        assert_eq!(
            status, "Failed",
            "a replayed exhaustion pass must correct the create task"
        );
        assert_eq!(code.as_deref(), Some("CREATE_REDRIVE_EXHAUSTED"));
    }

    /// #969: deterministic agent refusals are terminal for the #368
    /// re-drive pass. They cannot succeed on another attempt, so the pass
    /// must neither issue a `RecreateVm` nor spend the bounded budget on
    /// them; replacing the real reason with `CREATE_REDRIVE_EXHAUSTED`
    /// would hide the actionable failure. The table includes the seeded
    /// three-attempt shape so a pre-fix pass would have written the
    /// exhaustion marker.
    #[tokio::test]
    async fn redrive_refuses_deterministic_failure_codes() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;

        let codes = [
            "INVALID_REQUEST",
            "UNSUPPORTED",
            "SNAPSHOT_IN_USE",
            "STALE_GENERATION",
            "NOT_FOUND",
            "CONFLICT",
            "RESOURCE_EXHAUSTED",
            "ATTACH_DISK_NOT_APPLIED",
            "INTERNAL",
            "VM_TOMBSTONED",
            "SOMETHING_NEW",
            "",
        ];

        for (index, code) in codes.iter().enumerate() {
            let vm_id = format!("vm-deterministic-{index}");
            seed_failed_observed_state(&pool, &vm_id, "node-a", code).await;
            seed_journaled_create(&pool, &vm_id, 1, "Succeeded", "").await;
            for attempt in 1..=i64::from(MAX_DISPATCH_RETRIES) {
                seed_recreate_op(&pool, &vm_id, 1, attempt, "Failed", "2026-01-01T00:00:00Z").await;
            }
        }

        test_orchestrator(&pool, "")
            .redrive_failed_creates()
            .await
            .expect("re-drive pass");

        for (index, code) in codes.iter().enumerate() {
            let vm_id = format!("vm-deterministic-{index}");
            let rows = recreate_op_rows(&pool, &vm_id).await;
            assert_eq!(
                rows.len(),
                MAX_DISPATCH_RETRIES as usize,
                "{code:?} must not be re-driven: {rows:?}"
            );
            assert!(
                rows.iter()
                    .all(|r| r.2.as_deref() != Some("CREATE_REDRIVE_EXHAUSTED")),
                "{code:?} was never retried; it must not be reported exhausted: {rows:?}"
            );
            let reported: Option<String> =
                sqlx::query_scalar("SELECT last_error FROM vm_observed_state WHERE vm_id = ?")
                    .bind(&vm_id)
                    .fetch_one(&pool)
                    .await
                    .expect("read observed last_error");
            assert_eq!(
                reported.as_deref(),
                Some(*code),
                "{code:?} must stay visible on the observed row"
            );
            // #969 review: the submit-level ack had marked the create task
            // `Succeeded`, so the operator's `task get/watch` reported success
            // for a VM that never materialized. The pass must correct the
            // create task with the real terminal code.
            let (status, error_code): (String, Option<String>) = sqlx::query_as(
                "SELECT status, error_code FROM operations \
                 WHERE resource_kind = 'vm' AND resource_id = ? \
                   AND operation_type IN ('create', 'CreateVm')",
            )
            .bind(&vm_id)
            .fetch_one(&pool)
            .await
            .expect("read the create operation");
            assert_eq!(
                status, "Failed",
                "{code:?} create task must not stay Succeeded"
            );
            assert_eq!(
                error_code.as_deref(),
                Some(if code.is_empty() {
                    "CREATE_FAILED"
                } else {
                    *code
                }),
                "{code:?} create task must carry the real terminal code"
            );
        }
    }

    /// #1015: a core-managed create is submit-acked `Succeeded`; when the
    /// Core effect then fails, the #969 pass must correct the exact `CreateVm`
    /// row AND release the boot volume that never materialised (#1005). A
    /// volume with an observed row is real storage and stays attached.
    #[tokio::test]
    async fn redrive_deterministic_failure_releases_never_materialised_boot_volume() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_failed_observed_state(&pool, "vm-effect-failed", "node-a", "INVALID_REQUEST").await;
        // Production BFF shape: the `CreateVm` row was terminalised
        // `Succeeded` by the agent's submit ack, with no error code.
        // `seed_journaled_create` writes the legacy `create` literal, so seed
        // the production row directly.
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              desired_generation, error_code, requested_at, updated_at) \
             VALUES ('op-create-effect-failed', 'idem-create-effect-failed', 'vm', \
                     'vm-effect-failed', 'CreateVm', 'Succeeded', 1, NULL, \
                     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("insert production create operation");

        for volume_id in ["vol-boot-effect-failed", "vol-materialised"] {
            seed_volume(&pool, volume_id, "node-a").await;
        }
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-boot-effect-failed', 1, 'Pending', 'vm-effect-failed'), \
                    ('vol-materialised', 1, 'Attached', 'vm-effect-failed')",
        )
        .execute(&pool)
        .await
        .expect("seed attached volumes");
        sqlx::query(
            "INSERT INTO volume_observed_state \
             (volume_id, observed_generation, runtime_status, attached_vm_id) \
             VALUES ('vol-materialised', 1, 'Attached', 'vm-effect-failed')",
        )
        .execute(&pool)
        .await
        .expect("seed materialised observation");

        test_orchestrator(&pool, "")
            .redrive_failed_creates()
            .await
            .expect("re-drive pass over a deterministic effect failure");

        let (status, error_code): (String, Option<String>) = sqlx::query_as(
            "SELECT status, error_code FROM operations \
             WHERE operation_id = 'op-create-effect-failed'",
        )
        .fetch_one(&pool)
        .await
        .expect("read create operation");
        assert_eq!(status, "Failed", "the failed create task is corrected");
        assert_eq!(error_code.as_deref(), Some("INVALID_REQUEST"));

        let (attached, desired_status, generation): (Option<String>, String, i64) = sqlx::query_as(
            "SELECT attached_vm_id, desired_status, desired_generation \
                 FROM volume_desired_state WHERE volume_id = 'vol-boot-effect-failed'",
        )
        .fetch_one(&pool)
        .await
        .expect("read boot volume");
        assert_eq!(
            attached, None,
            "the never-materialised boot volume is detached"
        );
        assert_eq!(desired_status, "Detached");
        assert!(
            generation > 1,
            "the release mints a fresh generation: {generation}"
        );
        let observed: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM volume_observed_state \
             WHERE volume_id = 'vol-boot-effect-failed'",
        )
        .fetch_one(&pool)
        .await
        .expect("count boot observations");
        assert_eq!(
            observed, 0,
            "a never-materialised volume gets no observation"
        );

        let (attached, desired_status, generation): (Option<String>, String, i64) = sqlx::query_as(
            "SELECT attached_vm_id, desired_status, desired_generation \
                 FROM volume_desired_state WHERE volume_id = 'vol-materialised'",
        )
        .fetch_one(&pool)
        .await
        .expect("read materialised volume");
        assert_eq!(
            (attached.as_deref(), desired_status.as_str(), generation),
            (Some("vm-effect-failed"), "Attached", 1),
            "materialised storage stays attached unchanged"
        );

        // A second pass is a no-op: the release generation is unchanged, the
        // create row is not duplicated, and a deterministic failure is never
        // re-driven.
        let boot_generation_after_release: i64 = sqlx::query_scalar(
            "SELECT desired_generation FROM volume_desired_state \
             WHERE volume_id = 'vol-boot-effect-failed'",
        )
        .fetch_one(&pool)
        .await
        .expect("read released boot generation");
        test_orchestrator(&pool, "")
            .redrive_failed_creates()
            .await
            .expect("repeat re-drive pass");
        let boot_generation_after_replay: i64 = sqlx::query_scalar(
            "SELECT desired_generation FROM volume_desired_state \
             WHERE volume_id = 'vol-boot-effect-failed'",
        )
        .fetch_one(&pool)
        .await
        .expect("read boot generation after replay");
        assert_eq!(
            boot_generation_after_replay, boot_generation_after_release,
            "a replay must not mint another release generation"
        );
        let create_rows: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations \
             WHERE resource_kind = 'vm' AND resource_id = 'vm-effect-failed' \
               AND operation_type IN ('create', 'CreateVm', 'RecreateVm')",
        )
        .fetch_one(&pool)
        .await
        .expect("count create-family rows");
        assert_eq!(create_rows, 1, "repeat passes must not add operation rows");
        assert!(
            recreate_op_rows(&pool, "vm-effect-failed").await.is_empty(),
            "a deterministic failure is never re-driven"
        );
    }

    /// #1036/#1015 full-chain regression across the CP seam. The Core runtime
    /// half (`chv-agent-runtime-ch`) pins that a post-materialisation boot
    /// failure returns `BOOT_DID_NOT_EXECUTE`; the reconcile half pins that the
    /// legacy create path records that exact provenance. Here the agent's VM
    /// report (arriving BEFORE any volume report) enters through the REAL
    /// telemetry ingestion, then `redrive_failed_creates` corrects the
    /// submit-acked create with `complete_create_effect_failed`. The boot
    /// volume must stay Pending/attached: the VMM was materialised, so the
    /// generic never-materialised release must not run.
    #[tokio::test]
    async fn redrive_boot_did_not_execute_after_core_boot_failure_retains_boot_volume() {
        use crate::telemetry::{TelemetryService, TelemetryServiceImplementation};
        use chv_controlplane_store::{
            AlertRepository, EventRepository, NodeRepository, ObservedStateRepository,
        };

        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-boot-did-not-execute", "node-a").await;
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              desired_generation, error_code, requested_at, updated_at) \
             VALUES ('op-create-boot-did-not-execute', 'idem-create-boot-did-not-execute', 'vm', \
                     'vm-boot-did-not-execute', 'CreateVm', 'Succeeded', 1, NULL, \
                     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("insert production create operation");

        for volume_id in ["vol-boot-did-not-execute", "vol-materialised"] {
            seed_volume(&pool, volume_id, "node-a").await;
        }
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-boot-did-not-execute', 1, 'Pending', 'vm-boot-did-not-execute'), \
                    ('vol-materialised', 1, 'Attached', 'vm-boot-did-not-execute')",
        )
        .execute(&pool)
        .await
        .expect("seed attached volumes");
        sqlx::query(
            "INSERT INTO volume_observed_state \
             (volume_id, observed_generation, runtime_status, attached_vm_id) \
             VALUES ('vol-materialised', 1, 'Attached', 'vm-boot-did-not-execute')",
        )
        .execute(&pool)
        .await
        .expect("seed materialised observation");

        // The agent reports only the VM state first: the core create failed
        // after materialising the VMM/storage. No volume report precedes it.
        let telemetry = TelemetryServiceImplementation::new(
            NodeRepository::new(pool.clone()),
            ObservedStateRepository::new(pool.clone()),
            EventRepository::new(pool.clone()),
            AlertRepository::new(pool.clone()),
        );
        telemetry
            .report_vm_state(proto::VmStateReport {
                node_id: "node-a".to_string(),
                vm_id: "vm-boot-did-not-execute".to_string(),
                runtime_status: "Failed".to_string(),
                observed_generation: "1".to_string(),
                health_status: "Unknown".to_string(),
                last_error: BOOT_DID_NOT_EXECUTE_ERROR_CODE.to_string(),
                reported_unix_ms: 1_759_000_000_000,
                ..Default::default()
            })
            .await
            .expect("report the post-materialisation boot failure");
        let boot_observed_before: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM volume_observed_state \
             WHERE volume_id = 'vol-boot-did-not-execute'",
        )
        .fetch_one(&pool)
        .await
        .expect("count boot observations");
        assert_eq!(
            boot_observed_before, 0,
            "the VM report must arrive before any boot-volume report"
        );

        test_orchestrator(&pool, "")
            .redrive_failed_creates()
            .await
            .expect("re-drive pass over a materialised boot failure");

        let (status, error_code): (String, Option<String>) = sqlx::query_as(
            "SELECT status, error_code FROM operations \
             WHERE operation_id = 'op-create-boot-did-not-execute'",
        )
        .fetch_one(&pool)
        .await
        .expect("read create operation");
        assert_eq!(status, "Failed", "the failed create task is corrected");
        assert_eq!(error_code.as_deref(), Some(BOOT_DID_NOT_EXECUTE_ERROR_CODE));

        let (attached, desired_status, generation): (Option<String>, String, i64) = sqlx::query_as(
            "SELECT attached_vm_id, desired_status, desired_generation \
             FROM volume_desired_state WHERE volume_id = 'vol-boot-did-not-execute'",
        )
        .fetch_one(&pool)
        .await
        .expect("read boot volume");
        assert_eq!(
            (attached.as_deref(), desired_status.as_str(), generation),
            (Some("vm-boot-did-not-execute"), "Pending", 1),
            "a materialised boot volume must stay Pending/attached for the retained VMM"
        );
        let boot_observed_after: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM volume_observed_state \
             WHERE volume_id = 'vol-boot-did-not-execute'",
        )
        .fetch_one(&pool)
        .await
        .expect("count boot observations after correction");
        assert_eq!(
            boot_observed_after, 0,
            "the retained volume was never released, so no observation is invented"
        );

        let (attached, desired_status, generation): (Option<String>, String, i64) = sqlx::query_as(
            "SELECT attached_vm_id, desired_status, desired_generation \
             FROM volume_desired_state WHERE volume_id = 'vol-materialised'",
        )
        .fetch_one(&pool)
        .await
        .expect("read materialised volume");
        assert_eq!(
            (attached.as_deref(), desired_status.as_str(), generation),
            (Some("vm-boot-did-not-execute"), "Attached", 1),
            "other materialised storage stays attached unchanged"
        );

        // A second pass is a no-op: no new release generation, no re-drive.
        test_orchestrator(&pool, "")
            .redrive_failed_creates()
            .await
            .expect("repeat re-drive pass");
        let replay_generation: i64 = sqlx::query_scalar(
            "SELECT desired_generation FROM volume_desired_state \
             WHERE volume_id = 'vol-boot-did-not-execute'",
        )
        .fetch_one(&pool)
        .await
        .expect("read boot generation after replay");
        assert_eq!(
            replay_generation, 1,
            "a replay must not detach the retained boot volume"
        );
        assert!(
            recreate_op_rows(&pool, "vm-boot-did-not-execute")
                .await
                .is_empty(),
            "a materialised boot failure is terminal, not re-driven"
        );
    }

    /// #969: a missing failure code fails closed. `vm_observed_state.last_error`
    /// is nullable; an absent code proves nothing about retry safety.
    #[tokio::test]
    async fn redrive_refuses_a_missing_failure_code() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-no-code", "node-a").await;
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, node_id, last_error) \
             VALUES ('vm-no-code', 0, 'Failed', 'node-a', NULL)",
        )
        .execute(&pool)
        .await
        .expect("insert observed state without a failure code");
        seed_journaled_create(&pool, "vm-no-code", 1, "Failed", "").await;

        test_orchestrator(&pool, "")
            .redrive_failed_creates()
            .await
            .expect("re-drive pass");

        assert!(
            recreate_op_rows(&pool, "vm-no-code").await.is_empty(),
            "a create with no reported failure code must not be re-driven"
        );
    }

    /// #969: a transient failure that later reports a deterministic code
    /// stops the loop immediately; the next tick must not consume the
    /// remaining budget.
    #[tokio::test]
    async fn redrive_stops_when_transient_failure_becomes_deterministic() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_failed_observed_state(&pool, "vm-flip", "node-a", "INVALID_REQUEST").await;
        seed_journaled_create(&pool, "vm-flip", 1, "Failed", "RUNTIME_UNAVAILABLE").await;
        // The first (transient) re-drive was already issued and failed.
        seed_recreate_op(&pool, "vm-flip", 1, 1, "Failed", "2026-01-01T00:00:00Z").await;

        test_orchestrator(&pool, "")
            .redrive_failed_creates()
            .await
            .expect("re-drive pass");

        let rows = recreate_op_rows(&pool, "vm-flip").await;
        assert_eq!(
            rows.len(),
            1,
            "a deterministic follow-up failure must stop the loop: {rows:?}"
        );
    }

    /// §7 CP refusal arm: a failed VM with no journaled create
    /// operation has no generation to re-issue at — the pass refuses
    /// rather than guessing.
    #[tokio::test]
    async fn redrive_skips_failed_vm_without_journaled_create() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_failed_observed_state(&pool, "vm-nojournal", "node-a", "RUNTIME_UNAVAILABLE").await;

        test_orchestrator(&pool, "")
            .redrive_failed_creates()
            .await
            .expect("re-drive pass");

        assert!(
            recreate_op_rows(&pool, "vm-nojournal").await.is_empty(),
            "no journaled create to derive a generation from — must not re-drive"
        );
    }

    /// #368 review round 2 — joins the resolve→report→re-drive path across
    /// the CP seam. The agent half is pinned in chv-agent-core
    /// (`resolve_inspect_required_as_failed_reports_failed_state_for_redrive`):
    /// after the operator resolves a crash-interrupted re-drive as Failed,
    /// P1 reports the VM as `runtime_status="Failed"` with
    /// `last_error="OPERATOR_RESOLUTION"` and `observed_generation="0"`.
    /// This test feeds that EXACT reported state through the REAL
    /// telemetry ingestion (`TelemetryServiceImplementation::report_vm_state`
    /// — the same `vm_observed_state` upsert the gRPC server performs) and
    /// asserts `redrive_failed_creates` re-arms: while the crashed re-drive
    /// is unresolved the agent reports `Pending` (selection closed), and
    /// the Failed report issues the next attempt.
    #[tokio::test]
    async fn redrive_rearms_after_operator_resolves_inspect_required() {
        use crate::telemetry::{TelemetryService, TelemetryServiceImplementation};
        use chv_controlplane_store::{
            AlertRepository, EventRepository, NodeRepository, ObservedStateRepository,
        };

        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-crash", "node-a").await;
        seed_journaled_create(&pool, "vm-crash", 1, "Failed", "RUNTIME_UNAVAILABLE").await;
        // The first re-drive was dispatched and acked ok at submit level
        // (the CP's view of the re-drive the agent later crashed on); it
        // is terminal here, so the incomplete-create-family gate is open.
        seed_recreate_op(&pool, "vm-crash", 1, 1, "Succeeded", "2026-01-01T00:00:00Z").await;

        // The real telemetry ingestion path — the same upsert the CP's
        // gRPC server performs for the agent's VmStateReport.
        let telemetry = TelemetryServiceImplementation::new(
            NodeRepository::new(pool.clone()),
            ObservedStateRepository::new(pool.clone()),
            EventRepository::new(pool.clone()),
            AlertRepository::new(pool.clone()),
        );
        let report =
            |runtime_status: &'static str, last_error: &'static str| proto::VmStateReport {
                node_id: "node-a".to_string(),
                vm_id: "vm-crash".to_string(),
                runtime_status: runtime_status.to_string(),
                observed_generation: "0".to_string(),
                health_status: "Unknown".to_string(),
                last_error: last_error.to_string(),
                reported_unix_ms: 1_759_000_000_000,
                ..Default::default()
            };

        // Crash window: the agent's re-drive is inspect-required, so P1
        // reports Pending (never the desired-state phantom) — the
        // re-drive pass must not select the VM.
        telemetry
            .report_vm_state(report("Pending", ""))
            .await
            .expect("telemetry report (inspect-required window)");
        test_orchestrator(&pool, "")
            .redrive_failed_creates()
            .await
            .expect("re-drive pass (crash window)");
        assert_eq!(
            recreate_op_rows(&pool, "vm-crash").await.len(),
            1,
            "an inspect-required (Pending-reported) VM must not be re-driven"
        );

        // The operator resolves the inspect-required re-drive as Failed →
        // P1 reports Failed with the resolution code (the exact shape the
        // agent-tier counterpart test produces).
        telemetry
            .report_vm_state(report("Failed", "OPERATOR_RESOLUTION"))
            .await
            .expect("telemetry report (post-resolution)");

        // The ingestion path itself is pinned: the reported state is what
        // the selection keys on.
        let (observed_status, observed_error): (String, Option<String>) = sqlx::query_as(
            "SELECT runtime_status, last_error FROM vm_observed_state WHERE vm_id = 'vm-crash'",
        )
        .fetch_one(&pool)
        .await
        .expect("observed state row");
        assert_eq!(observed_status, "Failed");
        assert_eq!(observed_error.as_deref(), Some("OPERATOR_RESOLUTION"));

        // Re-armed: the next attempt issues (attempt+1).
        test_orchestrator(&pool, "")
            .redrive_failed_creates()
            .await
            .expect("re-drive pass (re-armed)");
        let rows = recreate_op_rows(&pool, "vm-crash").await;
        assert_eq!(rows.len(), 2, "the re-drive must re-arm: {rows:?}");
        let attempt2 = rows
            .iter()
            .find(|r| r.0 == "recreate:vm-crash:1:2")
            .unwrap_or_else(|| panic!("attempt 2 must be issued: {rows:?}"));
        assert_eq!(attempt2.1, "Accepted");
        assert_eq!(attempt2.3.as_deref(), Some("redrive-attempt=2"));
        assert_eq!(
            attempt2.4,
            Some(1),
            "the re-issued attempt fences on the original create's generation"
        );
    }

    /// Mock ReconcileService agent for the #368 end-to-end dispatch
    /// test: records every ApplyVmDesiredState it receives and acks ok.
    #[derive(Clone, Default)]
    struct MockReconcileAgent {
        vm_applies: std::sync::Arc<std::sync::Mutex<Vec<proto::ApplyVmDesiredStateRequest>>>,
        volume_generation_observations:
            std::sync::Arc<std::sync::Mutex<Vec<proto::ObserveVolumeGenerationRequest>>>,
        /// #938: status reported by every ApplyVmDesiredState ack. Empty
        /// means the historical `ok`; tests set `in_progress` to model an
        /// async ack on a non-async execution operation.
        ack_status: std::sync::Arc<std::sync::Mutex<String>>,
        /// #1005: typed code/summary carried by a non-ok ack, so the
        /// failed-create terminalisation test can pin the agent's refusal.
        ack_error_code: std::sync::Arc<std::sync::Mutex<String>>,
        ack_human_summary: std::sync::Arc<std::sync::Mutex<String>>,
    }

    fn mock_ok_ack(operation_id: &str) -> proto::AckResponse {
        proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: operation_id.to_string(),
                status: "ok".into(),
                node_observed_generation: String::new(),
                error_code: String::new(),
                human_summary: String::new(),
                receiver_url: String::new(),
            }),
        }
    }

    #[tonic::async_trait]
    impl proto::reconcile_service_server::ReconcileService for MockReconcileAgent {
        async fn apply_node_desired_state(
            &self,
            _request: tonic::Request<proto::ApplyNodeDesiredStateRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Ok(tonic::Response::new(mock_ok_ack("")))
        }

        async fn apply_vm_desired_state(
            &self,
            request: tonic::Request<proto::ApplyVmDesiredStateRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            let inner = request.into_inner();
            let operation_id = inner
                .meta
                .as_ref()
                .map(|m| m.operation_id.clone())
                .unwrap_or_default();
            self.vm_applies.lock().unwrap().push(inner);
            let status = self.ack_status.lock().unwrap().clone();
            let mut ack = mock_ok_ack(&operation_id);
            if !status.is_empty() {
                if let Some(meta) = ack.result.as_mut() {
                    meta.status = status;
                    meta.error_code = self.ack_error_code.lock().unwrap().clone();
                    meta.human_summary = self.ack_human_summary.lock().unwrap().clone();
                }
            }
            Ok(tonic::Response::new(ack))
        }

        async fn apply_volume_desired_state(
            &self,
            _request: tonic::Request<proto::ApplyVolumeDesiredStateRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Ok(tonic::Response::new(mock_ok_ack("")))
        }

        async fn apply_network_desired_state(
            &self,
            _request: tonic::Request<proto::ApplyNetworkDesiredStateRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Ok(tonic::Response::new(mock_ok_ack("")))
        }

        async fn acknowledge_desired_state_version(
            &self,
            _request: tonic::Request<proto::AcknowledgeDesiredStateVersionRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Ok(tonic::Response::new(mock_ok_ack("")))
        }

        async fn observe_volume_generation(
            &self,
            request: tonic::Request<proto::ObserveVolumeGenerationRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            let inner = request.into_inner();
            let operation_id = inner
                .meta
                .as_ref()
                .map(|m| m.operation_id.clone())
                .unwrap_or_default();
            self.volume_generation_observations
                .lock()
                .unwrap()
                .push(inner);
            Ok(tonic::Response::new(mock_ok_ack(&operation_id)))
        }
    }

    /// §7 CP row "re-drive end-to-end at mock tier": a failed create is
    /// re-driven through `tick()` and the re-drive dispatches to the
    /// agent as ApplyVmDesiredState — the same desired-state path a
    /// fresh create takes — fenced on the ORIGINAL create's generation.
    /// The agent's ok ack converges the re-drive operation.
    #[tokio::test]
    async fn recreate_vm_dispatches_via_apply_vm_desired_state() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-redrive").await;
        seed_failed_observed_state(&pool, "vm-e2e", "node-redrive", "RUNTIME_UNAVAILABLE").await;
        seed_journaled_create(&pool, "vm-e2e", 3, "Failed", "RUNTIME_UNAVAILABLE").await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockReconcileAgent::default();
        {
            let socket = pattern.replace("{node_id}", "node-redrive");
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            let service =
                proto::reconcile_service_server::ReconcileServiceServer::new(agent.clone());
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(service)
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let orchestrator = test_orchestrator(&pool, &pattern);

        // Tick 1: nothing Accepted to dispatch yet; the tail pass issues
        // the re-drive.
        orchestrator.tick().await.expect("tick 1");
        let rows = recreate_op_rows(&pool, "vm-e2e").await;
        assert_eq!(rows.len(), 1, "one re-drive issued: {rows:?}");
        assert_eq!(rows[0].1, "Accepted");
        let redrive_op_id: String = sqlx::query_scalar(
            "SELECT operation_id FROM operations WHERE idempotency_key = 'recreate:vm-e2e:3:1'",
        )
        .fetch_one(&pool)
        .await
        .expect("re-drive operation id");

        // Tick 2: claims the RecreateVm op and dispatches it to the agent
        // through the create arm.
        orchestrator.tick().await.expect("tick 2");

        let applies = agent.vm_applies.lock().unwrap().clone();
        assert_eq!(applies.len(), 1, "exactly one agent dispatch: {applies:?}");
        let apply = &applies[0];
        assert_eq!(apply.vm_id, "vm-e2e");
        assert_eq!(apply.node_id, "node-redrive");
        let meta = apply.meta.as_ref().expect("request meta");
        assert_eq!(meta.operation_id, redrive_op_id);
        assert_eq!(
            meta.desired_state_version, "3",
            "the re-drive fences on the ORIGINAL create's generation"
        );
        let fragment = apply.fragment.as_ref().expect("desired-state fragment");
        assert_eq!(fragment.kind, "vm");
        assert_eq!(fragment.generation, "3");
        let spec: serde_json::Value =
            serde_json::from_slice(&fragment.spec_json).expect("agent vm spec json");
        assert_eq!(
            spec["name"].as_str(),
            Some("VM vm-e2e"),
            "the re-drive carries the full agent spec: {spec}"
        );

        // The ok ack converged the re-drive operation, and the tail pass
        // did not double-issue (backoff).
        let status: String =
            sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
                .bind(&redrive_op_id)
                .fetch_one(&pool)
                .await
                .expect("re-drive status");
        assert_eq!(status, "Succeeded");
        assert_eq!(
            recreate_op_rows(&pool, "vm-e2e").await.len(),
            1,
            "no second re-drive inside the backoff window"
        );
    }

    /// #1005: the legacy create is refused in-band by the agent
    /// (`Failed/INVALID_REQUEST`). The CP must terminalise the `CreateVm`
    /// operation on the first dispatch and release the optimistic
    /// never-materialised boot volume in the same transaction. The VM must
    /// never be advertised as Running (no observed row), and the failure must
    /// not burn retries.
    #[tokio::test]
    async fn failed_create_ack_terminalises_and_releases_the_boot_volume() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-1005").await;
        seed_node_tenant_ready(&pool, "node-1005").await;
        seed_vm(&pool, "vm-1005", "node-1005").await;
        seed_volume(&pool, "vol-boot-1005", "node-1005").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-boot-1005', 5, 'Pending', 'vm-1005')",
        )
        .execute(&pool)
        .await
        .expect("seed optimistic boot volume");
        seed_accepted_op(
            &pool,
            "op-create-1005",
            "vm",
            "vm-1005",
            "CreateVm",
            "2026-01-01T00:00:00Z",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockReconcileAgent::default();
        *agent.ack_status.lock().unwrap() = chv_common::ACK_STATUS_FAILED.to_string();
        *agent.ack_error_code.lock().unwrap() = "INVALID_ARGUMENT".to_string();
        *agent.ack_human_summary.lock().unwrap() =
            "invalid argument: size_bytes — requested size_bytes 2147483648 is smaller \
             than the materialized seed image 3758096384 bytes"
                .to_string();
        {
            let socket = pattern.replace("{node_id}", "node-1005");
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            let service =
                proto::reconcile_service_server::ReconcileServiceServer::new(agent.clone());
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(service)
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("dispatch tick");

        let (status, error_code, error_message, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-create-1005").await;
        assert_eq!(
            status, "Failed",
            "an undersized create must never end Succeeded"
        );
        assert_eq!(error_code.as_deref(), Some("INVALID_ARGUMENT"));
        assert!(
            error_message
                .as_deref()
                .unwrap_or_default()
                .contains("materialized seed image"),
            "the agent's refusal reason rides the terminal row: {error_message:?}"
        );
        assert_eq!(retry_count, 0, "a deterministic refusal does not retry");
        assert_eq!(next_retry_at, None);
        assert!(completed_at.is_some());
        assert_eq!(
            agent.vm_applies.lock().unwrap().len(),
            1,
            "the terminal ack is not re-dispatched"
        );

        let (attached, desired_status, generation): (Option<String>, String, i64) = sqlx::query_as(
            "SELECT attached_vm_id, desired_status, desired_generation \
                 FROM volume_desired_state WHERE volume_id = 'vol-boot-1005'",
        )
        .fetch_one(&pool)
        .await
        .expect("boot volume row");
        assert_eq!(
            attached, None,
            "the never-materialised boot volume must be released"
        );
        assert_eq!(desired_status, "Detached");
        assert!(
            generation > 5,
            "the release must reserve above the previous generation: {generation}"
        );
        let observed: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM vm_observed_state WHERE vm_id = 'vm-1005'")
                .fetch_one(&pool)
                .await
                .expect("count vm observed rows");
        assert_eq!(
            observed, 0,
            "a refused create must never advertise the VM as Running"
        );
    }

    /// #1005 end-to-end CP half: after a failed create has released the boot
    /// volume, the operator's normal `DeleteVm` converges to Succeeded and
    /// leaves the (already-detached) volume alone. The agent half — an absent
    /// runtime delete acking `ok` — is pinned in `chv-agent-core`.
    #[tokio::test]
    async fn delete_vm_succeeds_after_a_failed_create_released_its_boot_volume() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-1005-del").await;
        seed_vm(&pool, "vm-1005-del", "node-1005-del").await;
        seed_volume(&pool, "vol-boot-1005-del", "node-1005-del").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-boot-1005-del', 6, 'Detached', NULL)",
        )
        .execute(&pool)
        .await
        .expect("seed released boot volume");
        seed_accepted_op(
            &pool,
            "op-create-1005-del",
            "vm",
            "vm-1005-del",
            "CreateVm",
            "2026-01-01T00:00:00Z",
        )
        .await;
        sqlx::query(
            "UPDATE operations SET status = 'Failed', error_code = 'INVALID_REQUEST', \
             completed_at = '2026-01-01T00:00:01Z' WHERE operation_id = 'op-create-1005-del'",
        )
        .execute(&pool)
        .await
        .expect("mark failed create");
        seed_accepted_op(
            &pool,
            "op-delete-1005-del",
            "vm",
            "vm-1005-del",
            "DeleteVm",
            "2026-01-01T00:00:02Z",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        spawn_mock_lifecycle_agent(&pattern, "node-1005-del", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("delete dispatch tick");

        let (status, ..) = op_row(&pool, "op-delete-1005-del").await;
        assert_eq!(
            status, "Succeeded",
            "deleting a VM whose create failed must converge"
        );
        let (attached, desired_status): (Option<String>, String) = sqlx::query_as(
            "SELECT attached_vm_id, desired_status \
             FROM volume_desired_state WHERE volume_id = 'vol-boot-1005-del'",
        )
        .fetch_one(&pool)
        .await
        .expect("read boot volume");
        assert_eq!(attached, None);
        assert_eq!(desired_status, "Detached");
    }

    // ============================================================
    // #378 §7 — Unimplemented dispatch fast-fail (no retry, no
    // mark_for_retry resurrection of the terminal Failed row)
    // ============================================================

    /// Mock agent-side LifecycleService served over a real UDS socket:
    /// records every `SnapshotVolume` / `SnapshotVm` / `UpdateOverlay`
    /// request and answers it with the configured tonic status; every
    /// other RPC fails closed. Driving the real tonic client against this
    /// socket means the tests pin the full identity-preservation path:
    /// server status → `with_timeout` mapping → `ChvError` variant →
    /// orchestrator classification. `UpdateOverlay` is answered per node
    /// (`overlay_status_by_node`); a node with no entry gets the OK ack,
    /// so the same mock serves the fabric fan-out legs.
    /// #938: a canned `AckResponse.result` payload. Tests use this to model
    /// the agent observing the Core journal move `Accepted`/`Running` →
    /// `in_progress` and later `Succeeded`/`Failed`.
    #[derive(Clone, Default)]
    struct MockAck {
        status: String,
        error_code: String,
        human_summary: String,
        /// #938 review: model a peer that omits `ResultMeta` entirely.
        omit_result: bool,
    }

    #[derive(Clone)]
    struct MockLifecycleAgent {
        snapshot_calls: std::sync::Arc<std::sync::Mutex<Vec<proto::SnapshotVolumeRequest>>>,
        snapshot_status: tonic::Status,
        /// #959 PR 3: hold every `snapshot_volume` response for this long, so
        /// the supervision tests can model a copy that outlives the tick and
        /// prove the tick never awaits it. `None` answers immediately.
        snapshot_delay: Option<Duration>,
        /// #938: per-method ack overrides keyed by the lifecycle RPC name.
        /// An absent entry preserves the mock's historical behavior
        /// (`snapshot_volume` acks ok, `create_vm` is unimplemented).
        ack_overrides: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, MockAck>>>,
        snapshot_vm_calls: std::sync::Arc<std::sync::Mutex<Vec<proto::SnapshotVmRequest>>>,
        snapshot_vm_status: tonic::Status,
        overlay_calls: std::sync::Arc<std::sync::Mutex<Vec<proto::UpdateOverlayRequest>>>,
        overlay_status_by_node:
            std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, tonic::Status>>>,
        /// #379 PR 2 (A8): every AttachVolume request, answered with the
        /// OK ack so the dispatch converges; tests assert the
        /// `volume_spec_json` the CP threaded.
        attach_calls: std::sync::Arc<std::sync::Mutex<Vec<proto::AttachVolumeRequest>>>,
        /// #513 PR 1: every CreateVolume request, answered with
        /// `create_status` (OK by default) so tests can pin the
        /// size/class the CP threaded — and the terminal fast-fail on a
        /// refusal (the core-managed posture).
        create_calls: std::sync::Arc<std::sync::Mutex<Vec<proto::CreateVolumeRequest>>>,
        create_status: tonic::Status,
        /// #522 PR 1: every DeleteVolume request, answered with
        /// `delete_status` (OK by default) so tests can pin the
        /// volume_id/class the CP threaded — and the terminal
        /// fast-fail on a refusal (the core-managed posture).
        ///
        /// #792: `delete_status` also gates DeleteVm acks so the
        /// succeeded-delete completion hook (volume detach+retain) can
        /// be pinned on both the success and failure arms.
        delete_calls: std::sync::Arc<std::sync::Mutex<Vec<proto::DeleteVolumeRequest>>>,
        delete_status: tonic::Status,
        /// #355 PR 1: every ApplyNetworkPolicy request, answered with
        /// `network_policy_status` (OK by default) so tests can pin the
        /// network_id/policy bytes the CP threaded — and the fan-out
        /// roll-ups (all-refusals terminal, mixed retry, no-op shapes).
        network_policy_calls:
            std::sync::Arc<std::sync::Mutex<Vec<proto::ApplyNetworkPolicyRequest>>>,
        network_policy_status: tonic::Status,
        /// #801: the status `stop_vm` answers with. `Unimplemented` by
        /// default, which is exactly the previous hardcoded behavior; the
        /// dispatch-failure ordering path needs a real refusal through a
        /// real `tick()`.
        stop_status: tonic::Status,
        /// #801: when set, `stop_vm` first inserts a newer accepted
        /// `StartVm` operation for the same VM at the given generation,
        /// modelling a mutation accepted between the pre-dispatch
        /// supersession check and the dispatch refusal. A pre-seeded newer
        /// row would be discarded before dispatch and never reach the error
        /// arm.
        supersede_on_stop: Option<(chv_controlplane_store::StorePool, String, i64)>,
        /// #935: every `RebootVm` request, answered with OK, so tests can pin
        /// the `force` flag the CP threaded from `operations.correlation_id`.
        reboot_calls: std::sync::Arc<std::sync::Mutex<Vec<proto::RebootVmRequest>>>,
        /// #935: every `ResizeVolume` request, answered with OK, so tests can
        /// pin the `new_size_bytes` the CP threaded.
        resize_calls: std::sync::Arc<std::sync::Mutex<Vec<proto::ResizeVolumeRequest>>>,
        /// #935: every `CoredumpVm` request, answered with OK, so tests can
        /// pin the destination the CP threaded.
        coredump_calls: std::sync::Arc<std::sync::Mutex<Vec<proto::CoredumpVmRequest>>>,
        /// #947: programmable `GetOperationStatus` answer. `None` is the
        /// pre-#947 agent (gRPC UNIMPLEMENTED); `Some(..)` reports the
        /// configured observation, or the configured error status.
        operation_status: std::sync::Arc<std::sync::Mutex<Option<MockOperationStatus>>>,
    }

    /// #947: one programmable `GetOperationStatus` answer.
    #[derive(Clone, Default)]
    struct MockOperationStatus {
        state: proto::CoreOperationState,
        /// When set, echo this external operation id instead of the
        /// request's (an identity-mismatch probe).
        external_operation_id: Option<String>,
        error_code: String,
        error_message: String,
        recovery_assessment: String,
        /// When set, echo this generation instead of the request's (a stale
        /// answer for a replaced row at another generation).
        generation: Option<u64>,
        /// When set, the RPC fails with this status instead of answering
        /// (for example UNAVAILABLE or UNIMPLEMENTED).
        error: Option<tonic::Status>,
    }

    impl Default for MockLifecycleAgent {
        fn default() -> Self {
            Self {
                snapshot_calls: Default::default(),
                snapshot_status: tonic::Status::ok(""),
                snapshot_delay: None,
                ack_overrides: Default::default(),
                snapshot_vm_calls: Default::default(),
                snapshot_vm_status: tonic::Status::ok(""),
                overlay_calls: Default::default(),
                overlay_status_by_node: Default::default(),
                attach_calls: Default::default(),
                create_calls: Default::default(),
                create_status: tonic::Status::ok(""),
                delete_calls: Default::default(),
                delete_status: tonic::Status::ok(""),
                network_policy_calls: Default::default(),
                network_policy_status: tonic::Status::ok(""),
                stop_status: tonic::Status::unimplemented(""),
                supersede_on_stop: None,
                reboot_calls: Default::default(),
                resize_calls: Default::default(),
                coredump_calls: Default::default(),
                operation_status: Default::default(),
            }
        }
    }

    /// A lifecycle mock with the historical defaults (snapshot acks ok, every
    /// other verb fails closed). #938 tests layer ack overrides on top.
    fn mock_lifecycle_agent() -> MockLifecycleAgent {
        MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::ok(""),
            snapshot_delay: None,
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            create_status: tonic::Status::ok(""),
            reboot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            coredump_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            operation_status: Default::default(),
        }
    }

    impl MockLifecycleAgent {
        fn set_ack(&self, method: &str, status: &str, error_code: &str, human_summary: &str) {
            self.ack_overrides.lock().unwrap().insert(
                method.to_string(),
                MockAck {
                    status: status.to_string(),
                    error_code: error_code.to_string(),
                    human_summary: human_summary.to_string(),
                    omit_result: false,
                },
            );
        }

        /// #938 review: answer with `AckResponse { result: None }`, the
        /// shape that must never be read as success for an async execution.
        fn set_empty_ack(&self, method: &str) {
            self.ack_overrides.lock().unwrap().insert(
                method.to_string(),
                MockAck {
                    status: String::new(),
                    error_code: String::new(),
                    human_summary: String::new(),
                    omit_result: true,
                },
            );
        }

        fn ack_override(&self, method: &str) -> Option<MockAck> {
            self.ack_overrides.lock().unwrap().get(method).cloned()
        }

        /// #947: configure the `GetOperationStatus` answer (absent = the
        /// pre-#947 agent, which answers UNIMPLEMENTED).
        fn set_operation_status(&self, status: MockOperationStatus) {
            *self.operation_status.lock().unwrap() = Some(status);
        }

        /// #937: make a dispatch answer exactly as the agent's journaled-
        /// generation fence does (`failed_precondition` plus the refusal
        /// marker the node client maps to `ChvError::StaleGenerationRefused`).
        fn set_stale_generation_refusal(&self, method: &str, reason: &str) {
            self.ack_overrides.lock().unwrap().insert(
                method.to_string(),
                MockAck {
                    status: "failed_precondition".to_string(),
                    error_code: chv_errors::STALE_GENERATION_REFUSAL.to_string(),
                    human_summary: reason.to_string(),
                    omit_result: false,
                },
            );
        }
    }

    fn stale_generation_refusal_status(reason: &str) -> tonic::Status {
        let mut status = tonic::Status::failed_precondition(reason);
        status.metadata_mut().insert(
            chv_errors::REFUSAL_REASON_METADATA_KEY,
            chv_errors::STALE_GENERATION_REFUSAL
                .parse()
                .expect("static ASCII"),
        );
        status
    }

    /// #951: the status the real agent returns when a Core topology operation
    /// is still `Accepted`/`Running` at the bounded-wait deadline. Modeling it
    /// over the real tonic client pins the full server-status → `with_timeout`
    /// → typed `ChvError` → orchestrator classification path.
    fn core_operation_pending_status(operation_id: &str) -> tonic::Status {
        let mut status = tonic::Status::failed_precondition(format!(
            "core operation {operation_id} is still pending after 20s"
        ));
        status.metadata_mut().insert(
            chv_errors::REFUSAL_REASON_METADATA_KEY,
            chv_errors::CORE_OPERATION_PENDING_MARKER
                .parse()
                .expect("static ASCII"),
        );
        status.metadata_mut().insert(
            chv_errors::CORE_OPERATION_ID_METADATA_KEY,
            operation_id.parse().expect("static ASCII"),
        );
        status
    }

    #[tonic::async_trait]
    impl proto::lifecycle_service_server::LifecycleService for MockLifecycleAgent {
        /// #990: the reclaim probe is not exercised by the orchestrator
        /// mocks.
        async fn probe_volume_artifact(
            &self,
            _request: tonic::Request<proto::ProbeVolumeArtifactRequest>,
        ) -> Result<tonic::Response<proto::ProbeVolumeArtifactResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        /// #947: answer from the programmable status knob, echoing the
        /// request identity (unless the test overrides it) the way the real
        /// agent echoes its journal row.
        async fn get_operation_status(
            &self,
            request: tonic::Request<proto::GetOperationStatusRequest>,
        ) -> Result<tonic::Response<proto::GetOperationStatusResponse>, tonic::Status> {
            let Some(configured) = self.operation_status.lock().unwrap().clone() else {
                // The pre-#947 agent: the RPC does not exist.
                return Err(tonic::Status::unimplemented(""));
            };
            if let Some(status) = configured.error {
                return Err(status);
            }
            let inner = request.into_inner();
            let meta = inner.meta.unwrap_or_default();
            let external_operation_id = configured
                .external_operation_id
                .unwrap_or_else(|| meta.operation_id.clone());
            Ok(tonic::Response::new(proto::GetOperationStatusResponse {
                result: Some(proto::ResultMeta {
                    operation_id: external_operation_id.clone(),
                    status: "ok".to_string(),
                    node_observed_generation: "1".to_string(),
                    error_code: String::new(),
                    human_summary: "core operation status observed".to_string(),
                    receiver_url: String::new(),
                }),
                node_id: meta.target_node_id.clone(),
                operation: Some(proto::CoreOperationObservation {
                    state: configured.state as i32,
                    core_operation_id: "core-op-mock".to_string(),
                    external_operation_id,
                    kind: inner.kind,
                    subject_id: inner.subject_id.clone(),
                    generation: configured.generation.unwrap_or(inner.generation),
                    error_code: configured.error_code.clone(),
                    error_message: configured.error_message.clone(),
                    recovery_assessment: configured.recovery_assessment.clone(),
                }),
            }))
        }

        async fn snapshot_volume(
            &self,
            request: tonic::Request<proto::SnapshotVolumeRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            let inner = request.into_inner();
            let op_id = inner
                .meta
                .as_ref()
                .map(|m| m.operation_id.clone())
                .unwrap_or_default();
            self.snapshot_calls.lock().unwrap().push(inner);
            if self.snapshot_status.code() != tonic::Code::Ok {
                return Err(self.snapshot_status.clone());
            }
            if let Some(delay) = self.snapshot_delay {
                tokio::time::sleep(delay).await;
            }
            let ack = self
                .ack_override("snapshot_volume")
                .unwrap_or_else(|| MockAck {
                    status: chv_common::ACK_STATUS_OK.to_string(),
                    error_code: String::new(),
                    human_summary: "snapshot accepted".to_string(),
                    omit_result: false,
                });
            if ack.omit_result {
                return Ok(tonic::Response::new(proto::AckResponse { result: None }));
            }
            Ok(tonic::Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: op_id,
                    status: ack.status,
                    node_observed_generation: "1".to_string(),
                    error_code: ack.error_code,
                    human_summary: ack.human_summary,
                    receiver_url: String::new(),
                }),
            }))
        }

        async fn create_vm(
            &self,
            _request: tonic::Request<proto::CreateVmRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn create_volume(
            &self,
            request: tonic::Request<proto::CreateVolumeRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            let inner = request.into_inner();
            let op_id = inner
                .meta
                .as_ref()
                .map(|m| m.operation_id.clone())
                .unwrap_or_default();
            self.create_calls.lock().unwrap().push(inner);
            if self.create_status.code() != tonic::Code::Ok {
                return Err(self.create_status.clone());
            }
            Ok(tonic::Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: op_id,
                    status: "ok".to_string(),
                    node_observed_generation: "1".to_string(),
                    error_code: "".to_string(),
                    human_summary: "volume created".to_string(),
                    receiver_url: String::new(),
                }),
            }))
        }

        async fn start_vm(
            &self,
            _request: tonic::Request<proto::StartVmRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn stop_vm(
            &self,
            _request: tonic::Request<proto::StopVmRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            // #801: let the test insert the newer accepted intent while this
            // dispatch is in flight, then answer exactly as the agent's
            // journaled-generation fence does (`failed_precondition`, which
            // the node client flattens to `Internal`).
            if let Some((pool, vm_id, generation)) = &self.supersede_on_stop {
                sqlx::query(
                    "INSERT INTO operations \
                     (operation_id, idempotency_key, resource_kind, resource_id, \
                      operation_type, status, desired_generation, requested_at, updated_at) \
                     VALUES (?, ?, 'vm', ?, 'StartVm', 'Accepted', ?, \
                      '2026-12-02T00:00:00Z', '2026-12-02T00:00:00Z')",
                )
                .bind(format!("{vm_id}-newer"))
                .bind(format!("idem-{vm_id}-newer"))
                .bind(vm_id)
                .bind(generation)
                .execute(pool)
                .await
                .expect("insert the newer accepted intent");
            }
            Err(self.stop_status.clone())
        }

        async fn reboot_vm(
            &self,
            request: tonic::Request<proto::RebootVmRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            let inner = request.into_inner();
            let op_id = inner
                .meta
                .as_ref()
                .map(|m| m.operation_id.clone())
                .unwrap_or_default();
            self.reboot_calls.lock().unwrap().push(inner);
            Ok(tonic::Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: op_id,
                    status: "ok".to_string(),
                    node_observed_generation: "1".to_string(),
                    error_code: "".to_string(),
                    human_summary: "reboot accepted".to_string(),
                    receiver_url: String::new(),
                }),
            }))
        }

        async fn delete_vm(
            &self,
            request: tonic::Request<proto::DeleteVmRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            // #792: answer with `delete_status` (OK by default) so the
            // succeeded-delete completion hook can be exercised end-to-end.
            // No existing test dispatched a VM delete through this mock, so
            // sharing the volume-delete status knob is contained.
            let inner = request.into_inner();
            if self.delete_status.code() != tonic::Code::Ok {
                return Err(self.delete_status.clone());
            }
            Ok(tonic::Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: inner
                        .meta
                        .as_ref()
                        .map(|m| m.operation_id.clone())
                        .unwrap_or_default(),
                    status: "ok".to_string(),
                    node_observed_generation: "1".to_string(),
                    error_code: "".to_string(),
                    human_summary: "vm deleted".to_string(),
                    receiver_url: String::new(),
                }),
            }))
        }

        async fn delete_volume(
            &self,
            request: tonic::Request<proto::DeleteVolumeRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            let inner = request.into_inner();
            let op_id = inner
                .meta
                .as_ref()
                .map(|m| m.operation_id.clone())
                .unwrap_or_default();
            self.delete_calls.lock().unwrap().push(inner);
            if self.delete_status.code() != tonic::Code::Ok {
                return Err(self.delete_status.clone());
            }
            Ok(tonic::Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: op_id,
                    status: "ok".to_string(),
                    node_observed_generation: "1".to_string(),
                    error_code: "".to_string(),
                    human_summary: "volume deleted".to_string(),
                    receiver_url: String::new(),
                }),
            }))
        }

        async fn apply_network_policy(
            &self,
            request: tonic::Request<proto::ApplyNetworkPolicyRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            let inner = request.into_inner();
            let op_id = inner
                .meta
                .as_ref()
                .map(|m| m.operation_id.clone())
                .unwrap_or_default();
            self.network_policy_calls.lock().unwrap().push(inner);
            if self.network_policy_status.code() != tonic::Code::Ok {
                return Err(self.network_policy_status.clone());
            }
            Ok(tonic::Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: op_id,
                    status: "ok".to_string(),
                    node_observed_generation: "1".to_string(),
                    error_code: "".to_string(),
                    human_summary: "network policy applied".to_string(),
                    receiver_url: String::new(),
                }),
            }))
        }

        async fn resize_vm(
            &self,
            _request: tonic::Request<proto::ResizeVmRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn pause_vm(
            &self,
            _request: tonic::Request<proto::PauseVmRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn resume_vm(
            &self,
            _request: tonic::Request<proto::ResumeVmRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn power_button_vm(
            &self,
            _request: tonic::Request<proto::PowerButtonVmRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn attach_volume(
            &self,
            request: tonic::Request<proto::AttachVolumeRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            let inner = request.into_inner();
            let op_id = inner
                .meta
                .as_ref()
                .map(|m| m.operation_id.clone())
                .unwrap_or_default();
            self.attach_calls.lock().unwrap().push(inner);
            if let Some(ack) = self.ack_override("attach_volume") {
                if ack.error_code == chv_errors::STALE_GENERATION_REFUSAL {
                    return Err(stale_generation_refusal_status(&ack.human_summary));
                }
                if ack.error_code == chv_errors::CORE_OPERATION_PENDING_MARKER {
                    return Err(core_operation_pending_status(&ack.human_summary));
                }
                if ack.omit_result {
                    return Ok(tonic::Response::new(proto::AckResponse { result: None }));
                }
                // #1004: a generic terminal ack override (for example the
                // agent's in-band `Failed`/`INVALID_ARGUMENT` spec refusal).
                return Ok(tonic::Response::new(proto::AckResponse {
                    result: Some(proto::ResultMeta {
                        operation_id: op_id,
                        status: ack.status,
                        node_observed_generation: "1".to_string(),
                        error_code: ack.error_code,
                        human_summary: ack.human_summary,
                        receiver_url: String::new(),
                    }),
                }));
            }
            Ok(tonic::Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: op_id,
                    status: "ok".to_string(),
                    node_observed_generation: "1".to_string(),
                    error_code: "".to_string(),
                    human_summary: "volume attached".to_string(),
                    receiver_url: String::new(),
                }),
            }))
        }

        async fn detach_volume(
            &self,
            request: tonic::Request<proto::DetachVolumeRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            let inner = request.into_inner();
            let op_id = inner
                .meta
                .as_ref()
                .map(|m| m.operation_id.clone())
                .unwrap_or_default();
            Ok(tonic::Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: op_id,
                    status: "ok".to_string(),
                    node_observed_generation: "1".to_string(),
                    error_code: "".to_string(),
                    human_summary: "volume detached".to_string(),
                    receiver_url: String::new(),
                }),
            }))
        }

        async fn resize_volume(
            &self,
            request: tonic::Request<proto::ResizeVolumeRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            let inner = request.into_inner();
            let op_id = inner
                .meta
                .as_ref()
                .map(|m| m.operation_id.clone())
                .unwrap_or_default();
            self.resize_calls.lock().unwrap().push(inner);
            Ok(tonic::Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: op_id,
                    status: "ok".to_string(),
                    node_observed_generation: "1".to_string(),
                    error_code: "".to_string(),
                    human_summary: "resize accepted".to_string(),
                    receiver_url: String::new(),
                }),
            }))
        }

        async fn restore_volume(
            &self,
            request: tonic::Request<proto::RestoreVolumeRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            let inner = request.into_inner();
            let op_id = inner
                .meta
                .as_ref()
                .map(|m| m.operation_id.clone())
                .unwrap_or_default();
            // #988: no override preserves the mock's historical
            // `Unimplemented` posture; the restore/delete tests layer a
            // terminal ack or a stale-generation refusal on top.
            let Some(ack) = self.ack_override("restore_volume") else {
                return Err(tonic::Status::unimplemented(""));
            };
            if ack.error_code == chv_errors::STALE_GENERATION_REFUSAL {
                return Err(stale_generation_refusal_status(&ack.human_summary));
            }
            if ack.omit_result {
                return Ok(tonic::Response::new(proto::AckResponse { result: None }));
            }
            Ok(tonic::Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: op_id,
                    status: ack.status,
                    node_observed_generation: "1".to_string(),
                    error_code: ack.error_code,
                    human_summary: ack.human_summary,
                    receiver_url: String::new(),
                }),
            }))
        }

        async fn delete_volume_snapshot(
            &self,
            request: tonic::Request<proto::DeleteVolumeSnapshotRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            let inner = request.into_inner();
            let op_id = inner
                .meta
                .as_ref()
                .map(|m| m.operation_id.clone())
                .unwrap_or_default();
            let Some(ack) = self.ack_override("delete_volume_snapshot") else {
                return Err(tonic::Status::unimplemented(""));
            };
            if ack.error_code == chv_errors::STALE_GENERATION_REFUSAL {
                return Err(stale_generation_refusal_status(&ack.human_summary));
            }
            if ack.omit_result {
                return Ok(tonic::Response::new(proto::AckResponse { result: None }));
            }
            Ok(tonic::Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: op_id,
                    status: ack.status,
                    node_observed_generation: "1".to_string(),
                    error_code: ack.error_code,
                    human_summary: ack.human_summary,
                    receiver_url: String::new(),
                }),
            }))
        }

        async fn clone_volume(
            &self,
            request: tonic::Request<proto::CloneVolumeRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            let inner = request.into_inner();
            let op_id = inner
                .meta
                .as_ref()
                .map(|m| m.operation_id.clone())
                .unwrap_or_default();
            let Some(ack) = self.ack_override("clone_volume") else {
                return Err(tonic::Status::unimplemented(""));
            };
            if ack.omit_result {
                return Ok(tonic::Response::new(proto::AckResponse { result: None }));
            }
            Ok(tonic::Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: op_id,
                    status: ack.status,
                    node_observed_generation: "1".to_string(),
                    error_code: ack.error_code,
                    human_summary: ack.human_summary,
                    receiver_url: String::new(),
                }),
            }))
        }

        async fn add_disk(
            &self,
            _request: tonic::Request<proto::AddDiskRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn remove_device(
            &self,
            _request: tonic::Request<proto::RemoveDeviceRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn add_net(
            &self,
            _request: tonic::Request<proto::AddNetRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn resize_disk(
            &self,
            _request: tonic::Request<proto::ResizeDiskRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn snapshot_vm(
            &self,
            request: tonic::Request<proto::SnapshotVmRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            let inner = request.into_inner();
            let op_id = inner
                .meta
                .as_ref()
                .map(|m| m.operation_id.clone())
                .unwrap_or_default();
            self.snapshot_vm_calls.lock().unwrap().push(inner);
            let Some(ack) = self.ack_override("snapshot_vm") else {
                return Err(self.snapshot_vm_status.clone());
            };
            if ack.omit_result {
                return Ok(tonic::Response::new(proto::AckResponse { result: None }));
            }
            Ok(tonic::Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: op_id,
                    status: ack.status,
                    node_observed_generation: "1".to_string(),
                    error_code: ack.error_code,
                    human_summary: ack.human_summary,
                    receiver_url: String::new(),
                }),
            }))
        }

        async fn restore_snapshot(
            &self,
            _request: tonic::Request<proto::RestoreSnapshotRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn coredump_vm(
            &self,
            request: tonic::Request<proto::CoredumpVmRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            let inner = request.into_inner();
            let op_id = inner
                .meta
                .as_ref()
                .map(|m| m.operation_id.clone())
                .unwrap_or_default();
            self.coredump_calls.lock().unwrap().push(inner);
            Ok(tonic::Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: op_id,
                    status: "ok".to_string(),
                    node_observed_generation: "1".to_string(),
                    error_code: "".to_string(),
                    human_summary: "coredump accepted".to_string(),
                    receiver_url: String::new(),
                }),
            }))
        }

        async fn ping_vmm(
            &self,
            _request: tonic::Request<proto::PingVmmRequest>,
        ) -> Result<tonic::Response<proto::PingVmmResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn pause_node_scheduling(
            &self,
            _request: tonic::Request<proto::PauseNodeSchedulingRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn resume_node_scheduling(
            &self,
            _request: tonic::Request<proto::ResumeNodeSchedulingRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn drain_node(
            &self,
            _request: tonic::Request<proto::DrainNodeRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn enter_maintenance(
            &self,
            _request: tonic::Request<proto::EnterMaintenanceRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn exit_maintenance(
            &self,
            _request: tonic::Request<proto::ExitMaintenanceRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn remove_node(
            &self,
            _request: tonic::Request<proto::RemoveNodeRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn start_network(
            &self,
            _request: tonic::Request<proto::StartNetworkRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn stop_network(
            &self,
            _request: tonic::Request<proto::StopNetworkRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn restart_network(
            &self,
            _request: tonic::Request<proto::RestartNetworkRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn migrate_vm(
            &self,
            _request: tonic::Request<proto::MigrateVmRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn update_overlay(
            &self,
            request: tonic::Request<proto::UpdateOverlayRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            let inner = request.into_inner();
            let status = self
                .overlay_status_by_node
                .lock()
                .unwrap()
                .get(&inner.node_id)
                .cloned();
            self.overlay_calls.lock().unwrap().push(inner);
            match status {
                Some(status) => Err(status),
                None => Ok(tonic::Response::new(proto::AckResponse {
                    result: Some(proto::ResultMeta {
                        operation_id: String::new(),
                        status: "OK".into(),
                        node_observed_generation: String::new(),
                        error_code: String::new(),
                        human_summary: "fabric plan applied".into(),
                        receiver_url: String::new(),
                    }),
                })),
            }
        }

        async fn send_gratuitous_arp(
            &self,
            _request: tonic::Request<proto::SendGratuitousArpRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }

        async fn resolve_inspect_required_operation(
            &self,
            _request: tonic::Request<proto::ResolveInspectRequiredOperationRequest>,
        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented(""))
        }
    }

    /// Seed the volume-op shape the fast-fail tests dispatch: a node, a
    /// volume on it (the claim query resolves the dispatch node from
    /// `volumes.node_id`), and an Accepted `SnapshotVolume` operation.
    async fn seed_snapshot_op(pool: &StorePool, node_id: &str, volume_id: &str, op_id: &str) {
        seed_node(pool, node_id).await;
        seed_volume(pool, volume_id, node_id).await;
        seed_accepted_op(
            pool,
            op_id,
            "Volume",
            volume_id,
            "SnapshotVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
    }

    /// #947 review: seed the dispatch payload (`correlation_id`) that names
    /// the snapshot an operation owns. The terminal marker clear is fenced on
    /// operation type + name + generation, so tests that expect a clear must
    /// carry the same name the accept would write.
    async fn seed_snapshot_operation_name(pool: &StorePool, op_id: &str, snapshot_name: &str) {
        sqlx::query("UPDATE operations SET correlation_id = ? WHERE operation_id = ?")
            .bind(snapshot_name)
            .bind(op_id)
            .execute(pool)
            .await
            .expect("seed snapshot operation name");
    }

    /// #938: seed the durable in-flight snapshot marker a `SnapshotVolume`
    /// dispatch is expected to keep (or clear) on a terminal ack.
    ///
    /// `owner` is the accepting operation id the terminal clear CASes on
    /// (#993/#996); a NULL owner (a pre-0095 row) is deliberately not clearable.
    async fn seed_snapshot_intent(
        pool: &StorePool,
        volume_id: &str,
        snapshot_name: &str,
        owner: &str,
    ) {
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, snapshot_op, snapshot_name, \
              snapshot_operation_id) \
             VALUES (?, 1, 'Available', 'create', ?, ?)",
        )
        .bind(volume_id)
        .bind(snapshot_name)
        .bind(owner)
        .execute(pool)
        .await
        .expect("seed snapshot intent");
    }

    async fn assert_snapshot_intent(pool: &StorePool, volume_id: &str, expected: Option<&str>) {
        let intent: Option<String> =
            sqlx::query_scalar("SELECT snapshot_op FROM volume_desired_state WHERE volume_id = ?")
                .bind(volume_id)
                .fetch_one(pool)
                .await
                .expect("read snapshot intent");
        assert_eq!(intent.as_deref(), expected, "snapshot_op for {volume_id}");
    }

    /// #988: seed a nonterminal restore/delete-snapshot operation together
    /// with the durable `snapshot_op` marker that operation owns, both at the
    /// same acceptance-time generation.
    async fn seed_volume_snapshot_family_op(
        pool: &StorePool,
        node_id: &str,
        volume_id: &str,
        op_id: &str,
        operation_type: &str,
        marker: &str,
        generation: i64,
    ) {
        seed_node(pool, node_id).await;
        seed_volume(pool, volume_id, node_id).await;
        seed_accepted_op(
            pool,
            op_id,
            "Volume",
            volume_id,
            operation_type,
            "2026-01-01T00:00:00Z",
        )
        .await;
        sqlx::query(
            "UPDATE operations SET desired_generation = ?, correlation_id = 'snap-family' \
             WHERE operation_id = ?",
        )
        .bind(generation)
        .bind(op_id)
        .execute(pool)
        .await
        .expect("seed snapshot-family operation generation");
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, snapshot_op, snapshot_name, \
              snapshot_operation_id) \
             VALUES (?, ?, 'Available', ?, 'snap-family', ?)",
        )
        .bind(volume_id)
        .bind(generation)
        .bind(marker)
        .bind(op_id)
        .execute(pool)
        .await
        .expect("seed snapshot-family marker");
    }

    /// #988: the marker pair (`snapshot_op`, `snapshot_name`) as stored.
    async fn snapshot_marker(
        pool: &StorePool,
        volume_id: &str,
    ) -> (Option<String>, Option<String>) {
        sqlx::query_as(
            "SELECT snapshot_op, snapshot_name FROM volume_desired_state WHERE volume_id = ?",
        )
        .bind(volume_id)
        .fetch_one(pool)
        .await
        .expect("read snapshot marker")
    }

    /// #938: let the next tick claim the row without waiting out the poll
    /// interval.
    async fn backdate_next_retry_at(pool: &StorePool, op_id: &str) {
        sqlx::query(
            "UPDATE operations SET next_retry_at = '2026-01-01T00:00:00Z' \
             WHERE operation_id = ?",
        )
        .bind(op_id)
        .execute(pool)
        .await
        .expect("backdate the poll anchor");
    }

    /// Seed the VM-snapshot shape the second fast-fail test dispatches:
    /// a node, a VM placed on it (the claim query resolves the dispatch
    /// node from `vm_desired_state.target_node_id`), and an Accepted
    /// `SnapshotVm` operation.
    async fn seed_snapshot_vm_op(pool: &StorePool, node_id: &str, vm_id: &str, op_id: &str) {
        seed_node(pool, node_id).await;
        seed_vm(pool, vm_id, node_id).await;
        seed_accepted_op(
            pool,
            op_id,
            "vm",
            vm_id,
            "SnapshotVm",
            "2026-01-01T00:00:00Z",
        )
        .await;
    }

    /// The operations row as the ops surface reads it: status, error
    /// code, error message, retry bookkeeping, and terminal timestamp.
    #[allow(clippy::type_complexity)]
    async fn op_row(
        pool: &StorePool,
        op_id: &str,
    ) -> (
        String,
        Option<String>,
        Option<String>,
        i32,
        Option<String>,
        Option<String>,
    ) {
        sqlx::query_as(
            "SELECT status, error_code, error_message, retry_count, next_retry_at, completed_at \
             FROM operations WHERE operation_id = ?",
        )
        .bind(op_id)
        .fetch_one(pool)
        .await
        .expect("operations row")
    }

    /// Serve a mock lifecycle agent on a UDS socket matching `pattern`
    /// for `node_id`.
    fn spawn_mock_lifecycle_agent(pattern: &str, node_id: &str, agent: MockLifecycleAgent) {
        let socket = pattern.replace("{node_id}", node_id);
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        let service = proto::lifecycle_service_server::LifecycleServiceServer::new(agent);
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(service)
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });
    }

    /// §7 fast-fail, the pinned behavior: an agent answering gRPC
    /// `Unimplemented` (here modeling a pre-E04 agent, which still
    /// refused `snapshot_volume` on a core-managed node) sends the
    /// operation terminal on the
    /// FIRST dispatch — `Failed` with the cause-naming
    /// `UNSUPPORTED_BY_AGENT` code carrying the agent's refusal text —
    /// with zero retries and no `mark_for_retry` resurrection of the
    /// terminal row (retry_count stays 0, no `next_retry_at` is ever
    /// scheduled, and the agent sees exactly one request).
    #[tokio::test]
    async fn unimplemented_dispatch_fails_fast_without_retry() {
        let pool = create_test_pool().await;
        seed_snapshot_op(&pool, "node-ff", "vol-ff", "op-ff-1").await;
        // The dispatch payload rides `operations.correlation_id`; seed it so
        // the test also pins that the orchestrator forwards it verbatim
        // (E04 live-leg regression: the lifecycle used to leave it NULL and
        // the agent received an empty snapshot name).
        sqlx::query(
            "UPDATE operations SET correlation_id = 'ff-snap' WHERE operation_id = 'op-ff-1'",
        )
        .execute(&pool)
        .await
        .expect("seed snapshot correlation_id");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(
                "snapshot_volume is unsupported in core-managed mode",
            ),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            create_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-ff", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);

        // First (and only) dispatch: the op must go terminal here.
        orchestrator.tick().await.expect("tick 1");

        let (status, error_code, error_message, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-ff-1").await;
        assert_eq!(
            status, "Failed",
            "Unimplemented is terminal on first dispatch"
        );
        assert_eq!(
            error_code.as_deref(),
            Some("UNSUPPORTED_BY_AGENT"),
            "the error code must name the cause"
        );
        assert!(
            error_message
                .as_deref()
                .unwrap_or_default()
                .contains("snapshot_volume is unsupported in core-managed mode"),
            "the agent's refusal text must ride the error message: {error_message:?}"
        );
        assert_eq!(
            retry_count, 0,
            "no retry may be scheduled for a terminal-class error"
        );
        assert_eq!(
            next_retry_at, None,
            "mark_for_retry must never run: no next_retry_at may be written"
        );
        assert!(
            completed_at.is_some(),
            "the terminal write stamps completed_at"
        );

        // Further ticks must not resurrect the terminal row (the
        // mark_for_retry UPDATE has no status guard — the bypass in the
        // tick error handler is what prevents the Failed → RetryPending
        // flip) and must not re-dispatch.
        orchestrator.tick().await.expect("tick 2");
        orchestrator.tick().await.expect("tick 3");
        assert_eq!(
            agent.snapshot_calls.lock().unwrap().len(),
            1,
            "exactly one agent dispatch across all ticks"
        );
        assert_eq!(
            agent.snapshot_calls.lock().unwrap()[0].snapshot_name,
            "ff-snap",
            "the dispatched snapshot name must come from correlation_id"
        );
        let (status, _, _, retry_count, next_retry_at, _) = op_row(&pool, "op-ff-1").await;
        assert_eq!(status, "Failed", "the terminal row stays terminal");
        assert_eq!(retry_count, 0);
        assert_eq!(next_retry_at, None);
    }

    /// §7 fast-fail pinned on a second, NON-volume surface: `SnapshotVm`
    /// — modeled here as an agent that still answers `Unimplemented`
    /// (`snapshot_vm is unsupported in core-managed mode`, the pre-E04
    /// gate shape) dispatched through
    /// the identical single-node error arm. Pinning the same properties
    /// on a VM-surface operation proves the fast-fail is a property of
    /// the shared dispatch path, not of the volume surfaces: terminal
    /// `Failed` / `UNSUPPORTED_BY_AGENT` with the agent's refusal text
    /// on the FIRST dispatch, `retry_count` 0, no `next_retry_at` ever
    /// written, exactly one agent request, and no resurrection across
    /// further ticks.
    #[tokio::test]
    async fn unimplemented_snapshot_vm_dispatch_fails_fast_without_retry() {
        let pool = create_test_pool().await;
        seed_snapshot_vm_op(&pool, "node-ff", "vm-ff", "op-ff-4").await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(
                "snapshot_vm is unsupported in core-managed mode",
            ),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            create_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-ff", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);

        // First (and only) dispatch: the op must go terminal here.
        orchestrator.tick().await.expect("tick 1");

        let (status, error_code, error_message, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-ff-4").await;
        assert_eq!(
            status, "Failed",
            "Unimplemented is terminal on first dispatch (non-volume surface)"
        );
        assert_eq!(
            error_code.as_deref(),
            Some("UNSUPPORTED_BY_AGENT"),
            "the error code must name the cause on the shared dispatch path"
        );
        assert!(
            error_message
                .as_deref()
                .unwrap_or_default()
                .contains("snapshot_vm is unsupported in core-managed mode"),
            "the agent's refusal text must ride the error message: {error_message:?}"
        );
        assert_eq!(
            retry_count, 0,
            "no retry may be scheduled for a terminal-class error"
        );
        assert_eq!(
            next_retry_at, None,
            "mark_for_retry must never run: no next_retry_at may be written"
        );
        assert!(
            completed_at.is_some(),
            "the terminal write stamps completed_at"
        );

        // Further ticks must not resurrect the terminal row and must
        // not re-dispatch — same pins as the volume-surface test.
        orchestrator.tick().await.expect("tick 2");
        orchestrator.tick().await.expect("tick 3");
        assert_eq!(
            agent.snapshot_vm_calls.lock().unwrap().len(),
            1,
            "exactly one agent dispatch across all ticks"
        );
        let (status, _, _, retry_count, next_retry_at, _) = op_row(&pool, "op-ff-4").await;
        assert_eq!(status, "Failed", "the terminal row stays terminal");
        assert_eq!(retry_count, 0);
        assert_eq!(next_retry_at, None);
    }

    /// #938 review: a non-Unimplemented tonic status (`Unavailable` from the
    /// agent) leaves a core-managed async operation's execution state
    /// UNKNOWN. It must keep observing at the poll cadence — never consume
    /// `MAX_DISPATCH_RETRIES` and never terminalise Failed + clear the
    /// snapshot marker.
    #[tokio::test]
    async fn unavailable_dispatch_keeps_observing_without_consuming_the_budget() {
        let pool = create_test_pool().await;
        seed_snapshot_op(&pool, "node-ff", "vol-ff", "op-ff-2").await;
        seed_snapshot_intent(&pool, "vol-ff", "snap-ff", "op-ff-2").await;
        seed_snapshot_operation_name(&pool, "op-ff-2", "snap-ff").await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let mut agent = mock_lifecycle_agent();
        agent.snapshot_status = tonic::Status::unavailable("agent restarting");
        spawn_mock_lifecycle_agent(&pattern, "node-ff", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);

        // Four ticks would previously exhaust MAX_DISPATCH_RETRIES and write
        // Failed/DISPATCH_FAILED + clear the marker.
        for attempt in 1..=4 {
            backdate_next_retry_at(&pool, "op-ff-2").await;
            orchestrator.tick().await.expect("observation tick");
            let (status, error_code, _, retry_count, next_retry_at, completed_at) =
                op_row(&pool, "op-ff-2").await;
            assert_eq!(
                status, "RetryPending",
                "attempt {attempt}: unknown execution state stays non-terminal"
            );
            assert_eq!(error_code, None);
            assert_eq!(
                retry_count, 0,
                "attempt {attempt}: observation must not consume the failure budget"
            );
            assert!(next_retry_at.is_some());
            assert_eq!(completed_at, None);
            assert_snapshot_intent(&pool, "vol-ff", Some("create")).await;
        }

        assert_eq!(
            agent.snapshot_calls.lock().unwrap().len(),
            4,
            "each tick replayed the same operation id"
        );
    }

    /// E04 m11: a terminal snapshot operation clears the durable
    /// `snapshot_op='create'` intent that acceptance wrote. Migration
    /// preflight refuses a volume while that marker is set, so a leaked
    /// marker would make the volume permanently un-migratable.
    #[tokio::test]
    async fn terminal_snapshot_operation_clears_snapshot_intent() {
        let pool = create_test_pool().await;
        seed_snapshot_op(&pool, "node-m11", "vol-m11", "op-m11-1").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, snapshot_op, snapshot_name, \
              snapshot_operation_id) \
             VALUES ('vol-m11', 1, 'Available', 'create', 'snap-m11', 'op-m11-1')",
        )
        .execute(&pool)
        .await
        .expect("seed snapshot intent");
        seed_snapshot_operation_name(&pool, "op-m11-1", "snap-m11").await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::ok(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::ok(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            create_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-m11", agent);

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick dispatches the snapshot");

        let intent: Option<String> = sqlx::query_scalar(
            "SELECT snapshot_op FROM volume_desired_state WHERE volume_id = 'vol-m11'",
        )
        .fetch_one(&pool)
        .await
        .expect("read snapshot intent");
        assert_eq!(
            intent, None,
            "a terminal snapshot operation must clear snapshot_op"
        );
        let (status, _, _, _, _, _) = op_row(&pool, "op-m11-1").await;
        assert_eq!(status, "Succeeded");
    }

    /// E04 m11 control: a retryable dispatch failure is not terminal, so it
    /// must NOT clear the in-flight snapshot marker. Clearing early would let
    /// migration preflight race a snapshot that is still scheduled to run.
    #[tokio::test]
    async fn retryable_snapshot_dispatch_keeps_snapshot_intent() {
        let pool = create_test_pool().await;
        seed_snapshot_op(&pool, "node-m11-r", "vol-m11-r", "op-m11-r").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, snapshot_op, snapshot_name) \
             VALUES ('vol-m11-r', 1, 'Available', 'create', 'snap-m11-r')",
        )
        .execute(&pool)
        .await
        .expect("seed snapshot intent");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unavailable("agent restarting"),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            create_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-m11-r", agent);

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick schedules the retry");

        let (status, _, _, _, _, _) = op_row(&pool, "op-m11-r").await;
        assert_eq!(status, "RetryPending");
        let intent: Option<String> = sqlx::query_scalar(
            "SELECT snapshot_op FROM volume_desired_state WHERE volume_id = 'vol-m11-r'",
        )
        .fetch_one(&pool)
        .await
        .expect("read snapshot intent");
        assert_eq!(
            intent.as_deref(),
            Some("create"),
            "a retry keeps the in-flight snapshot marker"
        );
    }

    /// #988: a terminal `RestoreVolume` must clear the `snapshot_op='restore'`
    /// marker it owns. Migration preflight refuses any non-NULL marker, so a
    /// leaked one makes the volume un-migratable forever.
    #[tokio::test]
    async fn terminal_restore_operation_clears_its_snapshot_intent() {
        let pool = create_test_pool().await;
        seed_volume_snapshot_family_op(
            &pool,
            "node-988-restore-ok",
            "vol-988-restore-ok",
            "op-988-restore-ok",
            "RestoreVolume",
            "restore",
            1,
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        agent.set_ack("restore_volume", chv_common::ACK_STATUS_OK, "", "restored");
        spawn_mock_lifecycle_agent(&pattern, "node-988-restore-ok", agent);

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick dispatches the restore");

        let (status, _, _, _, _, _) = op_row(&pool, "op-988-restore-ok").await;
        assert_eq!(status, "Succeeded");
        assert_eq!(
            snapshot_marker(&pool, "vol-988-restore-ok").await,
            (None, None),
            "successful restore must clear snapshot_op and snapshot_name"
        );
    }

    /// #988: an agent-typed terminal refusal is still a terminal outcome.
    /// The operation keeps the agent's code and its marker must be cleared.
    #[tokio::test]
    async fn refused_restore_operation_clears_its_snapshot_intent() {
        let pool = create_test_pool().await;
        seed_volume_snapshot_family_op(
            &pool,
            "node-988-restore-refused",
            "vol-988-restore-refused",
            "op-988-restore-refused",
            "RestoreVolume",
            "restore",
            1,
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        agent.set_ack(
            "restore_volume",
            "failed",
            "SNAPSHOT_NOT_FOUND",
            "snapshot snap-family does not exist",
        );
        spawn_mock_lifecycle_agent(&pattern, "node-988-restore-refused", agent);

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick dispatches the restore");

        let (status, error_code, _, _, _, _) = op_row(&pool, "op-988-restore-refused").await;
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("SNAPSHOT_NOT_FOUND"));
        assert_eq!(
            snapshot_marker(&pool, "vol-988-restore-refused").await,
            (None, None),
            "a typed restore refusal is terminal, so it must clear the marker"
        );
    }

    /// #988: retry exhaustion is the terminal arm for a dispatch that keeps
    /// failing transport. `Failed/DISPATCH_FAILED` must clear the marker.
    #[tokio::test]
    async fn retry_exhausted_restore_operation_clears_its_snapshot_intent() {
        let pool = create_test_pool().await;
        seed_volume_snapshot_family_op(
            &pool,
            "node-988-restore-exhaust",
            "vol-988-restore-exhaust",
            "op-988-restore-exhaust",
            "RestoreVolume",
            "restore",
            1,
        )
        .await;

        let orchestrator = test_orchestrator(&pool, "/tmp/opencode-chv-988-unbound-{node_id}.sock");
        // Initial attempt + MAX_DISPATCH_RETRIES retries all fail to connect;
        // the last one terminalizes DISPATCH_FAILED.
        for attempt in 0..=super::MAX_DISPATCH_RETRIES {
            if attempt > 0 {
                backdate_next_retry_at(&pool, "op-988-restore-exhaust").await;
            }
            orchestrator.tick().await.expect("tick");
        }

        let (status, error_code, _, _, _, _) = op_row(&pool, "op-988-restore-exhaust").await;
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("DISPATCH_FAILED"));
        assert_eq!(
            snapshot_marker(&pool, "vol-988-restore-exhaust").await,
            (None, None),
            "retry exhaustion is terminal, so it must clear the marker"
        );
    }

    /// #988: the journaled-generation refusal is terminalised `Stale` by
    /// `mark_stale_generation`, which must clear the marker the refused
    /// operation owns.
    #[tokio::test]
    async fn stale_generation_restore_refusal_clears_its_snapshot_intent() {
        let pool = create_test_pool().await;
        seed_volume_snapshot_family_op(
            &pool,
            "node-988-restore-stale",
            "vol-988-restore-stale",
            "op-988-restore-stale",
            "RestoreVolume",
            "restore",
            1,
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        agent.set_stale_generation_refusal(
            "restore_volume",
            "stale generation for volume vol-988-restore-stale: offered 1 is below journaled 2",
        );
        spawn_mock_lifecycle_agent(&pattern, "node-988-restore-stale", agent);

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick dispatches the restore");

        let (status, error_code, _, _, _, _) = op_row(&pool, "op-988-restore-stale").await;
        assert_eq!(status, "Stale");
        assert_eq!(error_code.as_deref(), Some(STALE_GENERATION_ERROR_CODE));
        assert_eq!(
            snapshot_marker(&pool, "vol-988-restore-stale").await,
            (None, None),
            "a stale-generation refusal is terminal, so it must clear the marker"
        );
    }

    /// #988: the same terminal contract for `DeleteVolumeSnapshot`, on both
    /// the success and typed-refusal arms.
    #[tokio::test]
    async fn terminal_delete_snapshot_operation_clears_its_snapshot_intent() {
        for (suffix, ack_status, ack_code, expected_status) in [
            ("ok", chv_common::ACK_STATUS_OK, "", "Succeeded"),
            ("refused", "failed", "SNAPSHOT_NOT_FOUND", "Failed"),
        ] {
            let pool = create_test_pool().await;
            let node_id = format!("node-988-delete-{suffix}");
            let volume_id = format!("vol-988-delete-{suffix}");
            let op_id = format!("op-988-delete-{suffix}");
            seed_volume_snapshot_family_op(
                &pool,
                &node_id,
                &volume_id,
                &op_id,
                "DeleteVolumeSnapshot",
                "delete",
                1,
            )
            .await;

            let dir = tempfile::tempdir().unwrap();
            let pattern = dir
                .path()
                .join("agent-{node_id}.sock")
                .to_str()
                .unwrap()
                .to_string();
            let agent = mock_lifecycle_agent();
            agent.set_ack(
                "delete_volume_snapshot",
                ack_status,
                ack_code,
                "snapshot deleted",
            );
            spawn_mock_lifecycle_agent(&pattern, &node_id, agent);

            test_orchestrator(&pool, &pattern)
                .tick()
                .await
                .expect("tick dispatches the delete-snapshot");

            let (status, _, _, _, _, _) = op_row(&pool, &op_id).await;
            assert_eq!(status, expected_status, "case {suffix}");
            assert_eq!(
                snapshot_marker(&pool, &volume_id).await,
                (None, None),
                "case {suffix}: a terminal delete-snapshot must clear its marker"
            );
        }
    }

    /// #988: an `Unimplemented` delete-snapshot is the §7 fast-fail path —
    /// terminal on the first dispatch with no retry — and must clear too.
    #[tokio::test]
    async fn unimplemented_delete_snapshot_clears_its_snapshot_intent() {
        let pool = create_test_pool().await;
        seed_volume_snapshot_family_op(
            &pool,
            "node-988-delete-ff",
            "vol-988-delete-ff",
            "op-988-delete-ff",
            "DeleteVolumeSnapshot",
            "delete",
            1,
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        // No `delete_volume_snapshot` override: the mock keeps its
        // historical `Unimplemented` posture.
        spawn_mock_lifecycle_agent(&pattern, "node-988-delete-ff", mock_lifecycle_agent());

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick dispatches the delete-snapshot");

        let (status, error_code, _, retry_count, _, _) = op_row(&pool, "op-988-delete-ff").await;
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("UNSUPPORTED_BY_AGENT"));
        assert_eq!(retry_count, 0, "Unimplemented is terminal without retry");
        assert_eq!(
            snapshot_marker(&pool, "vol-988-delete-ff").await,
            (None, None),
            "the Unimplemented fast-fail is terminal, so it must clear the marker"
        );
    }

    /// #988 round 2 (blocker 2): a retryable dispatch failure for the restore
    /// and delete-snapshot family must move straight to `RetryPending`. No
    /// intermediate terminal `Failed` row may exist, so `completed_at` stays
    /// NULL and the snapshot marker is retained for the still-live retry.
    #[tokio::test]
    async fn retryable_restore_family_dispatch_never_writes_a_terminal_row() {
        for (operation_type, marker) in [
            ("RestoreVolume", "restore"),
            ("DeleteVolumeSnapshot", "delete"),
        ] {
            let pool = create_test_pool().await;
            let node_id = format!("node-988-retry-{}", marker);
            let volume_id = format!("vol-988-retry-{}", marker);
            let op_id = format!("op-988-retry-{}", marker);
            seed_volume_snapshot_family_op(
                &pool,
                &node_id,
                &volume_id,
                &op_id,
                operation_type,
                marker,
                1,
            )
            .await;

            let orchestrator = test_orchestrator(
                &pool,
                &format!("/tmp/opencode-chv-988-retry-{marker}-{{node_id}}.sock"),
            );
            orchestrator.tick().await.expect("tick dispatches");

            let (status, error_code, _, retry_count, next_retry_at, completed_at) =
                op_row(&pool, &op_id).await;
            assert_eq!(
                status, "RetryPending",
                "{operation_type}: a retryable failure is never terminal"
            );
            assert_eq!(
                error_code.as_deref(),
                Some("AGENT_REJECTED"),
                "{operation_type}: the retry row carries the dispatch cause"
            );
            assert_eq!(
                retry_count, 1,
                "{operation_type}: exactly one retry was recorded"
            );
            assert!(
                next_retry_at.is_some(),
                "{operation_type}: a retry must be scheduled"
            );
            assert!(
                completed_at.is_none(),
                "{operation_type}: no terminal transition may have been written"
            );
            assert_eq!(
                snapshot_marker(&pool, &volume_id).await,
                (Some(marker.to_string()), Some("snap-family".to_string())),
                "{operation_type}: a still-live retry keeps its marker"
            );
        }
    }

    /// #988 round 2: a non-retryable dispatch failure terminalises and clears
    /// the marker in one call, with no retry budget consumed.
    #[tokio::test]
    async fn unimplemented_restore_operation_clears_its_snapshot_intent() {
        let pool = create_test_pool().await;
        seed_volume_snapshot_family_op(
            &pool,
            "node-988-restore-ff",
            "vol-988-restore-ff",
            "op-988-restore-ff",
            "RestoreVolume",
            "restore",
            1,
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        // No `restore_volume` override: the mock keeps its historical
        // `Unimplemented` posture.
        spawn_mock_lifecycle_agent(&pattern, "node-988-restore-ff", mock_lifecycle_agent());

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick dispatches the restore");

        let (status, error_code, _, retry_count, _, completed_at) =
            op_row(&pool, "op-988-restore-ff").await;
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("UNSUPPORTED_BY_AGENT"));
        assert_eq!(retry_count, 0, "Unimplemented is terminal without retry");
        assert!(
            completed_at.is_some(),
            "the non-retryable refusal terminalises on its first dispatch"
        );
        assert_eq!(
            snapshot_marker(&pool, "vol-988-restore-ff").await,
            (None, None),
            "the non-retryable terminal write and the clear commit together"
        );
    }

    /// #993/#996: the owning operation id is the fence. A late terminal write
    /// for operation A must not erase the marker a newer owner B installed
    /// (even at the same literal and name).
    #[tokio::test]
    async fn stale_terminal_restore_does_not_clear_a_newer_snapshot_intent() {
        let pool = create_test_pool().await;
        seed_volume_snapshot_family_op(
            &pool,
            "node-988-restore-newer",
            "vol-988-restore-newer",
            "op-988-restore-newer",
            "RestoreVolume",
            "restore",
            1,
        )
        .await;
        // A newer restore intent was accepted while the generation-1
        // operation was in flight: it bumped the generation and claimed the
        // marker with its own operation id.
        sqlx::query(
            "UPDATE volume_desired_state \
             SET desired_generation = 2, snapshot_name = 'snap-newer', \
                 snapshot_operation_id = 'op-988-restore-newer-b' \
             WHERE volume_id = 'vol-988-restore-newer'",
        )
        .execute(&pool)
        .await
        .expect("seed a newer snapshot intent");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        agent.set_ack("restore_volume", chv_common::ACK_STATUS_OK, "", "restored");
        spawn_mock_lifecycle_agent(&pattern, "node-988-restore-newer", agent);

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick dispatches the restore");

        let (status, _, _, _, _, _) = op_row(&pool, "op-988-restore-newer").await;
        assert_eq!(status, "Succeeded");
        assert_eq!(
            snapshot_marker(&pool, "vol-988-restore-newer").await,
            (Some("restore".to_string()), Some("snap-newer".to_string())),
            "the operation-owned clear must not erase the newer owner's marker"
        );
    }

    /// #993/#996: the clear is owned by the operation id, so a terminal row
    /// without a `desired_generation` still clears its own marker (the old
    /// generation fence is deliberately gone).
    #[tokio::test]
    async fn terminal_restore_without_a_generation_still_clears_its_snapshot_intent() {
        let pool = create_test_pool().await;
        seed_volume_snapshot_family_op(
            &pool,
            "node-988-restore-nogen",
            "vol-988-restore-nogen",
            "op-988-restore-nogen",
            "RestoreVolume",
            "restore",
            1,
        )
        .await;
        sqlx::query(
            "UPDATE operations SET desired_generation = NULL WHERE operation_id = 'op-988-restore-nogen'",
        )
        .execute(&pool)
        .await
        .expect("drop the operation generation");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        agent.set_ack("restore_volume", chv_common::ACK_STATUS_OK, "", "restored");
        spawn_mock_lifecycle_agent(&pattern, "node-988-restore-nogen", agent);

        test_orchestrator(&pool, &pattern)
            .tick()
            .await
            .expect("tick dispatches the restore");

        let (status, _, _, _, _, _) = op_row(&pool, "op-988-restore-nogen").await;
        assert_eq!(status, "Succeeded");
        assert_eq!(
            snapshot_marker(&pool, "vol-988-restore-nogen").await,
            (None, None),
            "the owning operation clears its marker without a generation"
        );
    }

    /// #988: a node tombstoned between claim and dispatch terminalises
    /// `NODE_REMOVED` without ever reaching the agent; the marker must not
    /// outlive that terminal outcome.
    #[tokio::test]
    async fn node_removed_before_dispatch_clears_the_snapshot_intent() {
        let pool = create_test_pool().await;
        seed_volume_snapshot_family_op(
            &pool,
            "node-988-restore-removed",
            "vol-988-restore-removed",
            "op-988-restore-removed",
            "RestoreVolume",
            "restore",
            1,
        )
        .await;
        sqlx::query(
            "UPDATE nodes SET removed_at = '2026-01-01T00:00:00Z' \
             WHERE node_id = 'node-988-restore-removed'",
        )
        .execute(&pool)
        .await
        .expect("tombstone node");
        let orchestrator = test_orchestrator(&pool, "/tmp/988-removed-{node_id}.sock");
        let row = AcceptedOperationRow {
            operation_id: "op-988-restore-removed".into(),
            idempotency_key: "idem-op-988-restore-removed".into(),
            operation_type: "RestoreVolume".into(),
            resource_kind: "Volume".into(),
            resource_id: "vol-988-restore-removed".into(),
            desired_generation: Some(1),
            expected_generation: None,
            node_id: Some("node-988-restore-removed".into()),
            correlation_id: Some("snap-family".into()),
            volume_storage_class: None,
            volume_capacity_bytes: None,
            volume_image_type: None,
            volume_migratable: None,
            volume_kind: None,
        };
        orchestrator
            .dispatch_operation(&row)
            .await
            .expect("a removed node terminalizes instead of erroring");

        let (status, error_code, _, _, _, _) = op_row(&pool, "op-988-restore-removed").await;
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("NODE_REMOVED"));
        assert_eq!(
            snapshot_marker(&pool, "vol-988-restore-removed").await,
            (None, None),
            "node removal is terminal, so it must clear the marker"
        );
    }

    /// #938: an `in_progress` ack from the agent means the Core executor is
    /// still running. The CP must keep the row non-terminal, schedule a short
    /// re-dispatch, preserve the in-flight snapshot intent, and NOT consume
    /// the dispatch failure budget.
    #[tokio::test]
    async fn in_progress_snapshot_ack_polls_without_burning_the_retry_budget() {
        let pool = create_test_pool().await;
        seed_snapshot_op(&pool, "node-938", "vol-938", "op-938-inprogress").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, snapshot_op, snapshot_name) \
             VALUES ('vol-938', 1, 'Available', 'create', 'snap-938')",
        )
        .execute(&pool)
        .await
        .expect("seed snapshot intent");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        agent.set_ack(
            "snapshot_volume",
            chv_common::ACK_STATUS_IN_PROGRESS,
            "",
            "core operation is Running",
        );
        spawn_mock_lifecycle_agent(&pattern, "node-938", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick 1");

        let (status, error_code, _, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-938-inprogress").await;
        assert_eq!(
            status, "RetryPending",
            "in_progress keeps the operation non-terminal"
        );
        assert_eq!(
            retry_count, 0,
            "polling a live executor must not consume MAX_DISPATCH_RETRIES"
        );
        assert!(
            next_retry_at.is_some(),
            "the short re-dispatch must be scheduled"
        );
        assert_eq!(completed_at, None, "no terminal timestamp is written");
        assert_eq!(error_code, None, "no failure cause is written");
        let intent: Option<String> = sqlx::query_scalar(
            "SELECT snapshot_op FROM volume_desired_state WHERE volume_id = 'vol-938'",
        )
        .fetch_one(&pool)
        .await
        .expect("read snapshot intent");
        assert_eq!(
            intent.as_deref(),
            Some("create"),
            "the in-flight snapshot marker survives a poll"
        );
        assert_eq!(
            agent.snapshot_calls.lock().unwrap().len(),
            1,
            "one dispatch on the first poll tick"
        );
    }

    /// #938: the re-dispatch replays the same operation id and a later `ok`
    /// (the Core journal reached `Succeeded`) terminalises the row without
    /// ever burning the retry budget.
    #[tokio::test]
    async fn in_progress_then_ok_snapshot_ack_reaches_succeeded() {
        let pool = create_test_pool().await;
        seed_snapshot_op(&pool, "node-938-ok", "vol-938-ok", "op-938-ok").await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        agent.set_ack(
            "snapshot_volume",
            chv_common::ACK_STATUS_IN_PROGRESS,
            "",
            "core operation is Running",
        );
        spawn_mock_lifecycle_agent(&pattern, "node-938-ok", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("poll tick");
        let (status, _, _, retry_count, _, _) = op_row(&pool, "op-938-ok").await;
        assert_eq!(status, "RetryPending");
        assert_eq!(retry_count, 0);

        agent.set_ack(
            "snapshot_volume",
            chv_common::ACK_STATUS_OK,
            "",
            "snapshot done",
        );
        sqlx::query(
            "UPDATE operations SET next_retry_at = '2026-01-01T00:00:00Z' \
             WHERE operation_id = 'op-938-ok'",
        )
        .execute(&pool)
        .await
        .expect("backdate the poll anchor");
        orchestrator.tick().await.expect("re-dispatch tick");

        let (status, error_code, _, retry_count, _, completed_at) =
            op_row(&pool, "op-938-ok").await;
        assert_eq!(status, "Succeeded", "the eventual terminal success lands");
        assert_eq!(error_code, None);
        assert_eq!(retry_count, 0, "the poll never consumed the failure budget");
        assert!(completed_at.is_some());
        assert_eq!(
            agent.snapshot_calls.lock().unwrap().len(),
            2,
            "the same operation id was replayed, not re-created"
        );
    }

    /// #938 / E04: the lab symptom is a refused snapshot
    /// (`SNAPSHOT_IN_USE`) that used to appear as CP `Succeeded`. A `failed`
    /// ack must terminalise the row with the agent's journaled code.
    #[tokio::test]
    async fn failed_snapshot_ack_terminalises_with_the_agents_code() {
        let pool = create_test_pool().await;
        seed_snapshot_op(&pool, "node-938-fail", "vol-938-fail", "op-938-fail").await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        agent.set_ack(
            "snapshot_volume",
            chv_common::ACK_STATUS_FAILED,
            "SNAPSHOT_IN_USE",
            "core operation is terminally Failed: source attached to vm-live",
        );
        spawn_mock_lifecycle_agent(&pattern, "node-938-fail", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("dispatch tick");

        let (status, error_code, error_message, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-938-fail").await;
        assert_eq!(
            status, "Failed",
            "a refused snapshot must never be CP Succeeded"
        );
        assert_eq!(error_code.as_deref(), Some("SNAPSHOT_IN_USE"));
        assert!(
            error_message
                .as_deref()
                .unwrap_or_default()
                .contains("source attached to vm-live"),
            "the journaled reason rides the terminal row: {error_message:?}"
        );
        assert_eq!(retry_count, 0, "a terminal failure does not retry");
        assert_eq!(next_retry_at, None);
        assert!(completed_at.is_some());
        assert_eq!(agent.snapshot_calls.lock().unwrap().len(), 1);
    }

    /// #981: the agent classifies an unmapped stord in-band code as a typed
    /// `InvalidArgument`, which it acks in-band `Failed/INVALID_ARGUMENT`.
    /// The CP must take the terminal-ack path (one dispatch, terminal row,
    /// no retry budget), never the core-managed poll/redispatch path that
    /// leaves the operation `RetryPending` forever. The poll path is only
    /// reachable from `handle_dispatch_error`, so a single successful
    /// dispatch and a completed terminal row prove it was not entered.
    #[tokio::test]
    async fn unmapped_stord_code_ack_terminalises_as_invalid_argument() {
        let pool = create_test_pool().await;
        seed_snapshot_op(&pool, "node-981-map", "vol-981-map", "op-981-map").await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        agent.set_ack(
            "snapshot_volume",
            chv_common::ACK_STATUS_FAILED,
            "INVALID_ARGUMENT",
            "invalid argument: stord prepare_snapshot — unmapped stord code NEW_CODE: backend said no",
        );
        spawn_mock_lifecycle_agent(&pattern, "node-981-map", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("dispatch tick");

        let (status, error_code, error_message, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-981-map").await;
        assert_eq!(
            status, "Failed",
            "an unmapped stord code must terminalise, never stay RetryPending"
        );
        assert_eq!(error_code.as_deref(), Some("INVALID_ARGUMENT"));
        let message = error_message.as_deref().unwrap_or_default();
        assert!(
            message.contains("unmapped stord code") && message.contains("NEW_CODE"),
            "the journaled reason must carry the raw unmapped code: {error_message:?}"
        );
        assert_eq!(retry_count, 0, "a terminal failure does not retry");
        assert_eq!(next_retry_at, None);
        assert!(completed_at.is_some());
        assert_eq!(
            agent.snapshot_calls.lock().unwrap().len(),
            1,
            "a terminal ack must not be dispatched or polled again"
        );
    }

    /// #1004: the agent acks a spec-level attach refusal in-band
    /// (`Failed`/`INVALID_ARGUMENT`). The CP must terminalise that operation
    /// on the first dispatch (terminal row, topology revert, no retry budget)
    /// instead of treating it as an `AGENT_REJECTED` transport failure and
    /// ending `DISPATCH_FAILED` after retries. Mirrors the #981 snapshot test.
    #[tokio::test]
    async fn spec_level_attach_refusal_ack_terminalises_as_invalid_argument() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-1004-att").await;
        seed_vm(&pool, "vm-1004-att", "node-1004-att").await;
        seed_volume(&pool, "vol-1004-att", "node-1004-att").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-1004-att', 1, 'Attached', 'vm-1004-att')",
        )
        .execute(&pool)
        .await
        .expect("seed optimistic volume desired state");
        seed_accepted_op(
            &pool,
            "op-1004-att",
            "Volume",
            "vol-1004-att",
            "AttachVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        sqlx::query(
            "UPDATE operations SET correlation_id = 'vm=vm-1004-att' \
             WHERE operation_id = 'op-1004-att'",
        )
        .execute(&pool)
        .await
        .expect("seed attach correlation");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        agent.set_ack(
            "attach_volume",
            chv_common::ACK_STATUS_FAILED,
            "INVALID_ARGUMENT",
            "invalid argument: nfs — class nfs attach requires the nfs export block",
        );
        spawn_mock_lifecycle_agent(&pattern, "node-1004-att", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("dispatch tick");

        let (status, error_code, error_message, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-1004-att").await;
        assert_eq!(
            status, "Failed",
            "a spec-level attach refusal must terminalise, never stay RetryPending"
        );
        assert_eq!(error_code.as_deref(), Some("INVALID_ARGUMENT"));
        assert!(
            error_message
                .as_deref()
                .unwrap_or_default()
                .contains("requires the nfs export block"),
            "the journaled reason must carry the agent refusal: {error_message:?}"
        );
        assert_eq!(retry_count, 0, "a deterministic refusal does not retry");
        assert_eq!(next_retry_at, None);
        assert!(completed_at.is_some());
        assert_eq!(
            agent.attach_calls.lock().unwrap().len(),
            1,
            "a terminal ack must not be dispatched again"
        );
        let attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-1004-att'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            attached, None,
            "the optimistic attachment is reverted on the terminal refusal"
        );
    }

    /// #938: `in_progress` is only meaningful for the three core-managed
    /// async execution types. An ack of `in_progress` for any other operation
    /// is a contract violation and must fail (never silently succeed).
    #[tokio::test]
    async fn in_progress_ack_on_create_vm_does_not_succeed() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-938-cvm").await;
        seed_node_tenant_ready(&pool, "node-938-cvm").await;
        seed_vm(&pool, "vm-938-cvm", "node-938-cvm").await;
        seed_accepted_op(
            &pool,
            "op-938-cvm",
            "vm",
            "vm-938-cvm",
            "CreateVm",
            "2026-01-01T00:00:00Z",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockReconcileAgent::default();
        *agent.ack_status.lock().unwrap() = chv_common::ACK_STATUS_IN_PROGRESS.to_string();
        {
            let socket = pattern.replace("{node_id}", "node-938-cvm");
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            let service =
                proto::reconcile_service_server::ReconcileServiceServer::new(agent.clone());
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(service)
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("dispatch tick");

        let (status, error_code, _, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-938-cvm").await;
        assert_eq!(
            status, "Failed",
            "in_progress outside the async execution set is a failure, not success"
        );
        assert_ne!(status, "Succeeded");
        assert_eq!(error_code, None, "no agent error code was supplied");
        assert_eq!(retry_count, 0);
        assert_eq!(next_retry_at, None);
        assert!(completed_at.is_some());
    }

    /// #938 review: queue age is not execution age. `created_at` includes
    /// queueing, retry backoff and agent-unreachable time, so an operation
    /// queued for 31 minutes must NOT be considered timed out on its first
    /// `in_progress` ack. The first observation anchors on `started_at`.
    #[tokio::test]
    async fn old_created_at_does_not_expire_a_fresh_first_poll() {
        let pool = create_test_pool().await;
        seed_snapshot_op(&pool, "node-938-q", "vol-938-q", "op-938-q").await;
        seed_snapshot_intent(&pool, "vol-938-q", "snap-938-q", "op-938-q").await;
        seed_snapshot_operation_name(&pool, "op-938-q", "snap-938-q").await;
        sqlx::query(
            "UPDATE operations \
             SET created_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-31 minutes') \
             WHERE operation_id = 'op-938-q'",
        )
        .execute(&pool)
        .await
        .expect("backdate created_at");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        agent.set_ack(
            "snapshot_volume",
            chv_common::ACK_STATUS_IN_PROGRESS,
            "",
            "core operation is Running",
        );
        spawn_mock_lifecycle_agent(&pattern, "node-938-q", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("dispatch tick");

        let (status, error_code, _, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-938-q").await;
        assert_eq!(
            status, "RetryPending",
            "queue age must not terminalise a freshly observed execution"
        );
        assert_eq!(error_code, None);
        assert_eq!(retry_count, 0);
        assert_eq!(completed_at, None);
        let started_at: Option<String> =
            sqlx::query_scalar("SELECT started_at FROM operations WHERE operation_id = 'op-938-q'")
                .fetch_one(&pool)
                .await
                .expect("read started_at");
        assert!(
            started_at.is_some(),
            "the first in_progress ack anchors the observation"
        );
        let next_retry_at = next_retry_at.expect("a re-dispatch is scheduled");
        let next =
            chv_common::datetime::parse_rfc3339(&next_retry_at).expect("parse next_retry_at");
        assert!(
            next - time::OffsetDateTime::now_utc() < time::Duration::seconds(30),
            "a fresh observation polls at the short cadence"
        );
        assert_snapshot_intent(&pool, "vol-938-q", Some("create")).await;
    }

    /// #938 review: once the *execution* observation outlives the window the
    /// row is still non-terminal. It polls at a degraded cadence, records a
    /// public-safe cause, and retains the in-flight snapshot marker
    /// fail-closed. Only the executor's terminal ack may end it.
    #[tokio::test]
    async fn old_started_at_polls_degraded_and_stays_non_terminal() {
        let pool = create_test_pool().await;
        seed_snapshot_op(&pool, "node-938-d", "vol-938-d", "op-938-d").await;
        seed_snapshot_intent(&pool, "vol-938-d", "snap-938-d", "op-938-d").await;
        seed_snapshot_operation_name(&pool, "op-938-d", "snap-938-d").await;
        sqlx::query(
            "UPDATE operations \
             SET started_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-31 minutes') \
             WHERE operation_id = 'op-938-d'",
        )
        .execute(&pool)
        .await
        .expect("backdate started_at");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        agent.set_ack(
            "snapshot_volume",
            chv_common::ACK_STATUS_IN_PROGRESS,
            "",
            "core operation is Running",
        );
        spawn_mock_lifecycle_agent(&pattern, "node-938-d", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("dispatch tick");

        let (status, error_code, error_message, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-938-d").await;
        assert_eq!(
            status, "RetryPending",
            "a CP observation timeout is not an executor terminal state"
        );
        assert_eq!(error_code, None);
        assert_eq!(
            retry_count, 0,
            "degraded polling does not consume the budget"
        );
        assert_eq!(completed_at, None);
        assert!(
            error_message
                .as_deref()
                .unwrap_or_default()
                .contains("reduced cadence"),
            "the long-running cause is operator visible: {error_message:?}"
        );
        let next_retry_at = next_retry_at.expect("a re-dispatch is scheduled");
        let next =
            chv_common::datetime::parse_rfc3339(&next_retry_at).expect("parse next_retry_at");
        assert!(
            next - time::OffsetDateTime::now_utc() >= time::Duration::seconds(45),
            "the poll interval degrades to the slower cadence"
        );
        assert_snapshot_intent(&pool, "vol-938-d", Some("create")).await;

        // The eventual terminal ack still wins and clears the marker.
        agent.set_ack(
            "snapshot_volume",
            chv_common::ACK_STATUS_OK,
            "",
            "snapshot done",
        );
        backdate_next_retry_at(&pool, "op-938-d").await;
        orchestrator.tick().await.expect("terminal tick");
        let (status, _, _, retry_count, _, completed_at) = op_row(&pool, "op-938-d").await;
        assert_eq!(status, "Succeeded");
        assert_eq!(retry_count, 0);
        assert!(completed_at.is_some());
        assert_snapshot_intent(&pool, "vol-938-d", None).await;
    }

    /// #938 review: a dispatch transport error leaves the execution state
    /// unknown — the agent may have journaled and started the copy before the
    /// ack/connection was lost. It must stay non-terminal with the marker
    /// held, and a later terminal ack must still land.
    #[tokio::test]
    async fn dispatch_transport_error_after_started_at_is_not_terminal() {
        let pool = create_test_pool().await;
        seed_snapshot_op(&pool, "node-938-t", "vol-938-t", "op-938-t").await;
        seed_snapshot_intent(&pool, "vol-938-t", "snap-938-t", "op-938-t").await;
        seed_snapshot_operation_name(&pool, "op-938-t", "snap-938-t").await;
        sqlx::query(
            "UPDATE operations \
             SET started_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-31 minutes') \
             WHERE operation_id = 'op-938-t'",
        )
        .execute(&pool)
        .await
        .expect("backdate started_at");

        // No socket bound: the connect failure is the transport class.
        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("dispatch tick");

        let (status, error_code, _, retry_count, _, completed_at) = op_row(&pool, "op-938-t").await;
        assert_eq!(
            status, "RetryPending",
            "unknown execution state must not be terminalised"
        );
        assert_eq!(error_code, None);
        assert_eq!(retry_count, 0);
        assert_eq!(completed_at, None);
        assert_snapshot_intent(&pool, "vol-938-t", Some("create")).await;

        // The executor actually refused the copy; the terminal ack lands.
        let agent = mock_lifecycle_agent();
        agent.set_ack(
            "snapshot_volume",
            chv_common::ACK_STATUS_FAILED,
            "SNAPSHOT_IN_USE",
            "source attached to vm-live",
        );
        spawn_mock_lifecycle_agent(&pattern, "node-938-t", agent.clone());
        backdate_next_retry_at(&pool, "op-938-t").await;
        orchestrator.tick().await.expect("terminal tick");

        let (status, error_code, _, retry_count, _, completed_at) = op_row(&pool, "op-938-t").await;
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("SNAPSHOT_IN_USE"));
        assert_eq!(retry_count, 0);
        assert!(completed_at.is_some());
        assert_snapshot_intent(&pool, "vol-938-t", None).await;
    }

    /// #938 review: a terminal `NODE_REMOVED` row must never be resurrected
    /// or otherwise changed by a later poll attempt.
    #[tokio::test]
    async fn terminal_node_removed_row_survives_a_poll_attempt() {
        let pool = create_test_pool().await;
        seed_snapshot_op(&pool, "node-938-nr", "vol-938-nr", "op-938-nr").await;
        sqlx::query(
            "UPDATE operations \
             SET status = 'Failed', error_code = 'NODE_REMOVED', \
                 error_message = 'node was removed', \
                 completed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now','-1 hour') \
             WHERE operation_id = 'op-938-nr'",
        )
        .execute(&pool)
        .await
        .expect("terminalise as NODE_REMOVED");

        let orchestrator = test_orchestrator(&pool, "unused-{node_id}.sock");
        let row = claimed_lifecycle_row("op-938-nr", "SnapshotVolume", "vol-938-nr", 1);
        orchestrator
            .poll_core_operation_execution(&row, "poll attempt")
            .await
            .expect("poll attempt is inert");

        let (status, error_code, error_message, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-938-nr").await;
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("NODE_REMOVED"));
        assert_eq!(error_message.as_deref(), Some("node was removed"));
        assert_eq!(retry_count, 0);
        assert_eq!(next_retry_at, None);
        assert!(completed_at.is_some());
        let started_at: Option<String> = sqlx::query_scalar(
            "SELECT started_at FROM operations WHERE operation_id = 'op-938-nr'",
        )
        .fetch_one(&pool)
        .await
        .expect("read started_at");
        assert_eq!(started_at, None, "a terminal row is not even anchored");
    }

    /// #938 review: an ack that omits `ResultMeta` is not evidence of success
    /// for an async execution operation. It must stay retryable/non-terminal
    /// and never become `Succeeded`.
    #[tokio::test]
    async fn empty_ack_on_snapshot_volume_is_never_succeeded() {
        let pool = create_test_pool().await;
        seed_snapshot_op(&pool, "node-938-e", "vol-938-e", "op-938-e").await;
        seed_snapshot_intent(&pool, "vol-938-e", "snap-938-e", "op-938-e").await;
        seed_snapshot_operation_name(&pool, "op-938-e", "snap-938-e").await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        agent.set_empty_ack("snapshot_volume");
        spawn_mock_lifecycle_agent(&pattern, "node-938-e", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("dispatch tick");

        let (status, error_code, _, retry_count, _, completed_at) = op_row(&pool, "op-938-e").await;
        assert_eq!(status, "RetryPending", "an empty ack is not success");
        assert_eq!(retry_count, 0);
        assert_ne!(status, "Succeeded");
        assert_eq!(error_code, None);
        assert_eq!(completed_at, None);
        assert_snapshot_intent(&pool, "vol-938-e", Some("create")).await;
    }

    /// #938 review: the CP-side sequence — first a live executor, then a
    /// terminal refusal. Table-driven across all three async execution types
    /// so a missing arm in any one of them fails.
    #[tokio::test]
    async fn in_progress_then_terminal_failure_lands_across_the_async_family() {
        struct Case {
            operation_type: &'static str,
            node: &'static str,
            resource: &'static str,
            op: &'static str,
            rpc: &'static str,
            snapshot_marker: bool,
        }
        let cases = [
            Case {
                operation_type: "SnapshotVolume",
                node: "node-938-seq-sv",
                resource: "vol-938-seq-sv",
                op: "op-938-seq-sv",
                rpc: "snapshot_volume",
                snapshot_marker: true,
            },
            Case {
                operation_type: "CloneVolume",
                node: "node-938-seq-cl",
                resource: "vol-938-seq-cl",
                op: "op-938-seq-cl",
                rpc: "clone_volume",
                snapshot_marker: false,
            },
            Case {
                operation_type: "SnapshotVm",
                node: "node-938-seq-vm",
                resource: "vm-938-seq-vm",
                op: "op-938-seq-vm",
                rpc: "snapshot_vm",
                snapshot_marker: false,
            },
        ];

        for case in cases {
            let pool = create_test_pool().await;
            match case.operation_type {
                "SnapshotVm" => {
                    seed_snapshot_vm_op(&pool, case.node, case.resource, case.op).await;
                }
                "CloneVolume" => {
                    seed_node(&pool, case.node).await;
                    seed_volume(&pool, case.resource, case.node).await;
                    seed_accepted_op(
                        &pool,
                        case.op,
                        "Volume",
                        case.resource,
                        "CloneVolume",
                        "2026-01-01T00:00:00Z",
                    )
                    .await;
                }
                _ => seed_snapshot_op(&pool, case.node, case.resource, case.op).await,
            }
            if case.snapshot_marker {
                seed_snapshot_intent(&pool, case.resource, "snap-938-seq", case.op).await;
                seed_snapshot_operation_name(&pool, case.op, "snap-938-seq").await;
            }

            let dir = tempfile::tempdir().unwrap();
            let pattern = dir
                .path()
                .join("agent-{node_id}.sock")
                .to_str()
                .unwrap()
                .to_string();
            let agent = mock_lifecycle_agent();
            agent.set_ack(
                case.rpc,
                chv_common::ACK_STATUS_IN_PROGRESS,
                "",
                "core operation is Running",
            );
            spawn_mock_lifecycle_agent(&pattern, case.node, agent.clone());

            let orchestrator = test_orchestrator(&pool, &pattern);
            orchestrator.tick().await.expect("poll tick");
            let (status, _, _, retry_count, _, completed_at) = op_row(&pool, case.op).await;
            assert_eq!(
                status, "RetryPending",
                "{}: a live executor stays non-terminal",
                case.operation_type
            );
            assert_eq!(retry_count, 0);
            assert_eq!(completed_at, None);

            agent.set_ack(
                case.rpc,
                chv_common::ACK_STATUS_FAILED,
                "SNAPSHOT_IN_USE",
                "core operation is terminally Failed: source attached",
            );
            backdate_next_retry_at(&pool, case.op).await;
            orchestrator.tick().await.expect("terminal tick");
            let (status, error_code, _, retry_count, _, completed_at) =
                op_row(&pool, case.op).await;
            assert_eq!(
                status, "Failed",
                "{}: the terminal refusal must land",
                case.operation_type
            );
            assert_eq!(
                error_code.as_deref(),
                Some("SNAPSHOT_IN_USE"),
                "{}: the agent's typed cause is preserved",
                case.operation_type
            );
            assert_eq!(retry_count, 0);
            assert!(completed_at.is_some());
            if case.snapshot_marker {
                assert_snapshot_intent(&pool, case.resource, None).await;
            }
        }
    }

    /// #947: the status-read identity is built from the persisted operation
    /// row, and a clone is addressed by its TARGET volume. The dispatch
    /// journals the target as `resource_id` and the source in
    /// `correlation_id`, so the status read must never use the source.
    #[test]
    fn core_operation_status_identity_uses_the_clone_target_not_the_source() {
        let mut row = claimed_lifecycle_row("op-id", "CloneVolume", "vol-target", 7);
        row.resource_kind = "Volume".to_string();
        row.correlation_id = Some("source=vol-source".to_string());
        let (kind, subject, generation) =
            core_operation_status_identity(&row).expect("clone identity is buildable");
        assert_eq!(kind, proto::CoreOperationKind::CloneVolume);
        assert_eq!(subject, "vol-target");
        assert_eq!(generation, 7);

        let snapshot = claimed_lifecycle_row("op-id", "SnapshotVolume", "vol-source", 4);
        let (kind, subject, generation) =
            core_operation_status_identity(&snapshot).expect("snapshot identity is buildable");
        assert_eq!(kind, proto::CoreOperationKind::SnapshotVolume);
        assert_eq!(subject, "vol-source");
        assert_eq!(generation, 4);

        let vm = claimed_lifecycle_row("op-id", "SnapshotVm", "vm-1", 2);
        let (kind, subject, generation) =
            core_operation_status_identity(&vm).expect("vm snapshot identity is buildable");
        assert_eq!(kind, proto::CoreOperationKind::SnapshotVm);
        assert_eq!(subject, "vm-1");
        assert_eq!(generation, 2);

        // Not an execution kind, no positive generation, or no subject: the
        // poll must not attempt a read.
        let mut other = claimed_lifecycle_row("op-id", "AttachVolume", "vol-1", 1);
        assert!(core_operation_status_identity(&other).is_none());
        other.operation_type = "SnapshotVolume".to_string();
        other.desired_generation = None;
        assert!(core_operation_status_identity(&other).is_none());
        other.desired_generation = Some(0);
        assert!(core_operation_status_identity(&other).is_none());
        other.desired_generation = Some(1);
        other.resource_id = String::new();
        assert!(core_operation_status_identity(&other).is_none());
    }

    /// #947: a terminal ack that was lost (the agent is still acking
    /// `in_progress`) no longer strands the operation. The poll reads the
    /// node's Core journal and terminalises exactly like a terminal ack —
    /// table-driven across the three async execution types and all three
    /// terminal Core outcomes (`Succeeded`, `Failed`, `Unsupported`).
    #[tokio::test]
    async fn core_journal_terminal_observations_terminalise_the_async_family() {
        struct Case {
            operation_type: &'static str,
            node: &'static str,
            resource: &'static str,
            op: &'static str,
            rpc: &'static str,
            snapshot_marker: bool,
        }
        let cases = [
            Case {
                operation_type: "SnapshotVolume",
                node: "node-947-t-sv",
                resource: "vol-947-t-sv",
                op: "op-947-t-sv",
                rpc: "snapshot_volume",
                snapshot_marker: true,
            },
            Case {
                operation_type: "CloneVolume",
                node: "node-947-t-cl",
                resource: "vol-947-t-cl",
                op: "op-947-t-cl",
                rpc: "clone_volume",
                snapshot_marker: false,
            },
            Case {
                operation_type: "SnapshotVm",
                node: "node-947-t-vm",
                resource: "vm-947-t-vm",
                op: "op-947-t-vm",
                rpc: "snapshot_vm",
                snapshot_marker: false,
            },
        ];

        enum Expected {
            Succeeded,
            Failed {
                state: proto::CoreOperationState,
                code: &'static str,
                reason: &'static str,
            },
        }
        let expected = [
            Expected::Succeeded,
            Expected::Failed {
                state: proto::CoreOperationState::Failed,
                code: "SNAPSHOT_IN_USE",
                reason: "source volume is attached to vm-live",
            },
            Expected::Failed {
                state: proto::CoreOperationState::Unsupported,
                code: "SNAPSHOT_UNSUPPORTED",
                reason: "backend cannot snapshot this volume",
            },
        ];

        for case in cases {
            for expected in &expected {
                let pool = create_test_pool().await;
                match case.operation_type {
                    "SnapshotVm" => {
                        seed_snapshot_vm_op(&pool, case.node, case.resource, case.op).await;
                    }
                    "CloneVolume" => {
                        seed_node(&pool, case.node).await;
                        seed_volume(&pool, case.resource, case.node).await;
                        seed_accepted_op(
                            &pool,
                            case.op,
                            "Volume",
                            case.resource,
                            "CloneVolume",
                            "2026-01-01T00:00:00Z",
                        )
                        .await;
                    }
                    _ => seed_snapshot_op(&pool, case.node, case.resource, case.op).await,
                }
                if case.snapshot_marker {
                    seed_snapshot_intent(&pool, case.resource, "snap-947-t", case.op).await;
                    seed_snapshot_operation_name(&pool, case.op, "snap-947-t").await;
                }

                let dir = tempfile::tempdir().unwrap();
                let pattern = dir
                    .path()
                    .join("agent-{node_id}.sock")
                    .to_str()
                    .unwrap()
                    .to_string();
                let agent = mock_lifecycle_agent();
                // The terminal ack is lost: the agent still reports the
                // executor as running.
                agent.set_ack(
                    case.rpc,
                    chv_common::ACK_STATUS_IN_PROGRESS,
                    "",
                    "core operation is Running",
                );
                let (state, code, reason) = match expected {
                    Expected::Succeeded => (proto::CoreOperationState::Succeeded, "", ""),
                    Expected::Failed {
                        state,
                        code,
                        reason,
                    } => (*state, *code, *reason),
                };
                agent.set_operation_status(MockOperationStatus {
                    state,
                    error_code: code.to_string(),
                    error_message: reason.to_string(),
                    ..Default::default()
                });
                spawn_mock_lifecycle_agent(&pattern, case.node, agent);

                let orchestrator = test_orchestrator(&pool, &pattern);
                orchestrator.tick().await.expect("dispatch and poll tick");

                let (status, error_code, error_message, retry_count, next_retry_at, completed_at) =
                    op_row(&pool, case.op).await;
                match expected {
                    Expected::Succeeded => {
                        assert_eq!(
                            status, "Succeeded",
                            "{}: a terminal journal success must land",
                            case.operation_type
                        );
                        assert_eq!(error_code, None);
                        assert_eq!(error_message, None);
                    }
                    Expected::Failed { code, reason, .. } => {
                        assert_eq!(
                            status, "Failed",
                            "{}: a terminal journal failure must land",
                            case.operation_type
                        );
                        assert_eq!(
                            error_code.as_deref(),
                            Some(*code),
                            "{}: the journaled code is preserved",
                            case.operation_type
                        );
                        assert!(
                            error_message
                                .as_deref()
                                .is_some_and(|message| message.contains(*reason)),
                            "{}: the journaled reason is surfaced: {error_message:?}",
                            case.operation_type
                        );
                    }
                }
                assert_eq!(retry_count, 0);
                assert_eq!(
                    next_retry_at, None,
                    "{}: a terminal observation schedules no retry",
                    case.operation_type
                );
                assert!(
                    completed_at.is_some(),
                    "{}: the operation must be completed",
                    case.operation_type
                );
                if case.snapshot_marker {
                    assert_snapshot_intent(&pool, case.resource, None).await;
                }
            }
        }
    }

    /// #947: every observation that is not a positively identified terminal
    /// row keeps the existing fail-closed poll: non-terminal states, not
    /// found, identity mismatch (both the agent-typed state and a CP-side
    /// re-bind failure), unsupported observation, the defensive
    /// `UNSPECIFIED`, an unavailable journal, and a pre-#947 agent
    /// (`UNIMPLEMENTED`, which must never reach the dispatch fast-fail).
    /// `retry_count` is unchanged, the row is re-scheduled, `started_at` is
    /// anchored, and the snapshot intent is retained.
    #[tokio::test]
    async fn core_journal_non_terminal_observations_keep_the_fail_closed_poll() {
        struct Case {
            label: &'static str,
            /// `None` models a pre-#947 agent (gRPC UNIMPLEMENTED).
            status: Option<MockOperationStatus>,
        }
        let cases = [
            Case {
                label: "accepted",
                status: Some(MockOperationStatus {
                    state: proto::CoreOperationState::Accepted,
                    ..Default::default()
                }),
            },
            Case {
                label: "running",
                status: Some(MockOperationStatus {
                    state: proto::CoreOperationState::Running,
                    ..Default::default()
                }),
            },
            Case {
                label: "inspect required",
                status: Some(MockOperationStatus {
                    state: proto::CoreOperationState::InspectRequired,
                    recovery_assessment: "revision=1 classification=AmbiguousPreserve".into(),
                    ..Default::default()
                }),
            },
            Case {
                label: "not found",
                status: Some(MockOperationStatus {
                    state: proto::CoreOperationState::NotFound,
                    ..Default::default()
                }),
            },
            Case {
                label: "identity mismatch state",
                status: Some(MockOperationStatus {
                    state: proto::CoreOperationState::IdentityMismatch,
                    ..Default::default()
                }),
            },
            Case {
                label: "observation unsupported",
                status: Some(MockOperationStatus {
                    state: proto::CoreOperationState::ObservationUnsupported,
                    ..Default::default()
                }),
            },
            Case {
                label: "unspecified",
                status: Some(MockOperationStatus {
                    state: proto::CoreOperationState::Unspecified,
                    ..Default::default()
                }),
            },
            Case {
                label: "unavailable journal",
                status: Some(MockOperationStatus {
                    error: Some(tonic::Status::unavailable("journal store is down")),
                    ..Default::default()
                }),
            },
            Case {
                label: "pre-#947 agent",
                status: None,
            },
            Case {
                label: "echoed external id mismatch",
                status: Some(MockOperationStatus {
                    state: proto::CoreOperationState::Succeeded,
                    external_operation_id: Some("op-different".into()),
                    ..Default::default()
                }),
            },
            Case {
                label: "echoed generation mismatch",
                status: Some(MockOperationStatus {
                    state: proto::CoreOperationState::Succeeded,
                    generation: Some(9),
                    ..Default::default()
                }),
            },
        ];

        for case in cases {
            let pool = create_test_pool().await;
            let node = "node-947-n";
            let volume = "vol-947-n";
            let op = "op-947-n";
            seed_snapshot_op(&pool, node, volume, op).await;
            seed_snapshot_intent(&pool, volume, "snap-947-n", op).await;
            seed_snapshot_operation_name(&pool, op, "snap-947-n").await;

            let dir = tempfile::tempdir().unwrap();
            let pattern = dir
                .path()
                .join("agent-{node_id}.sock")
                .to_str()
                .unwrap()
                .to_string();
            let agent = mock_lifecycle_agent();
            agent.set_ack(
                "snapshot_volume",
                chv_common::ACK_STATUS_IN_PROGRESS,
                "",
                "core operation is Running",
            );
            if let Some(status) = case.status.clone() {
                agent.set_operation_status(status);
            }
            spawn_mock_lifecycle_agent(&pattern, node, agent);

            let orchestrator = test_orchestrator(&pool, &pattern);
            orchestrator.tick().await.expect("dispatch and poll tick");

            let (status, error_code, error_message, retry_count, next_retry_at, completed_at) =
                op_row(&pool, op).await;
            assert_eq!(
                status, "RetryPending",
                "{}: a non-terminal observation must not terminalise",
                case.label
            );
            assert_eq!(
                error_code, None,
                "{}: no terminal failure code is written",
                case.label
            );
            assert_eq!(
                retry_count, 0,
                "{}: the dispatch retry budget is unchanged",
                case.label
            );
            assert!(
                next_retry_at.is_some(),
                "{}: the fail-closed poll is rescheduled",
                case.label
            );
            assert_eq!(
                completed_at, None,
                "{}: no completion timestamp is written",
                case.label
            );
            assert_snapshot_intent(&pool, volume, Some("create")).await;
            let started_at: Option<String> =
                sqlx::query_scalar("SELECT started_at FROM operations WHERE operation_id = ?")
                    .bind(op)
                    .fetch_one(&pool)
                    .await
                    .expect("read started_at");
            assert!(
                started_at.is_some(),
                "{}: the execution observation is anchored",
                case.label
            );
            if case.label == "inspect required" {
                assert_eq!(
                    error_message.as_deref(),
                    Some(CORE_OPERATION_INSPECT_REQUIRED_MESSAGE),
                    "inspect-required is surfaced in a public-safe cause"
                );
            } else {
                assert_eq!(
                    error_message.as_deref(),
                    Some("core-managed operation is still executing on the node"),
                    "{}: the ordinary observation cause is retained",
                    case.label
                );
            }
        }
    }

    /// #947: the guarded terminal transition is exactly-once. If a racing
    /// writer already terminalised the row, the status read must not
    /// overwrite it and must not run the terminal side effects (here the
    /// `snapshot_op` clear).
    #[tokio::test]
    async fn core_journal_terminal_observation_does_not_overwrite_a_terminal_row() {
        let pool = create_test_pool().await;
        let node = "node-947-race";
        let volume = "vol-947-race";
        let op = "op-947-race";
        // An AttachVolume row makes the destructive side effect observable:
        // a failed attach would revert `attached_vm_id` to the prior VM.
        seed_node(&pool, node).await;
        seed_vm(&pool, "vm-947-race-prior", node).await;
        seed_vm(&pool, "vm-947-race-target", node).await;
        seed_volume(&pool, volume, node).await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES (?, 1, 'Attached', 'vm-947-race-target')",
        )
        .bind(volume)
        .execute(&pool)
        .await
        .expect("seed the optimistic attachment");
        seed_accepted_op(
            &pool,
            op,
            "Volume",
            volume,
            "AttachVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        sqlx::query(
            "UPDATE operations \
             SET status = 'Failed', error_code = 'ORIGINAL', error_message = 'original cause', \
                 completed_at = '2026-01-01T00:00:00Z', next_retry_at = NULL \
             WHERE operation_id = ?",
        )
        .bind(op)
        .execute(&pool)
        .await
        .expect("pre-terminalise the racing row");

        let mut row = claimed_lifecycle_row(op, "AttachVolume", volume, 1);
        row.node_id = Some(node.to_string());
        row.resource_kind = "Volume".to_string();
        row.correlation_id = Some("vm=vm-947-race-target:prev=vm-947-race-prior".to_string());
        let orchestrator = test_orchestrator(&pool, "unused-{node_id}.sock");
        let applied = orchestrator
            .terminalise_observed_core_operation(
                &row,
                false,
                "ATTACH_FAILED".into(),
                "attach failed on the node".into(),
            )
            .await
            .expect("the guarded transition is inert");
        assert!(
            !applied,
            "an already-terminal row is not won by the observation"
        );

        let (status, error_code, error_message, retry_count, next_retry_at, completed_at) =
            op_row(&pool, op).await;
        assert_eq!(
            status, "Failed",
            "the existing terminal row is not overwritten"
        );
        assert_eq!(error_code.as_deref(), Some("ORIGINAL"));
        assert_eq!(error_message.as_deref(), Some("original cause"));
        assert_eq!(retry_count, 0);
        assert_eq!(next_retry_at, None);
        assert_eq!(
            completed_at.as_deref(),
            Some("2026-01-01T00:00:00Z"),
            "the original completion timestamp is preserved"
        );
        let attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = ?",
        )
        .bind(volume)
        .fetch_one(&pool)
        .await
        .expect("read the optimistic attachment");
        assert_eq!(
            attached.as_deref(),
            Some("vm-947-race-target"),
            "the losing observation must not run the topology revert"
        );
    }

    /// #993/#996: the owner is the operation id, not the operation row's
    /// `desired_generation`. A sibling accept may advance that generation
    /// while this operation is live, so the terminal observation must still
    /// clear the marker it owns.
    #[tokio::test]
    async fn core_journal_terminal_observation_clears_its_intent_across_a_generation_bump() {
        let pool = create_test_pool().await;
        let node = "node-947-gen";
        let volume = "vol-947-gen";
        let op = "op-947-gen";
        seed_snapshot_op(&pool, node, volume, op).await;
        seed_snapshot_intent(&pool, volume, "snap-947-gen", op).await;
        seed_snapshot_operation_name(&pool, op, "snap-947-gen").await;
        // The marker is generation 1; the operation now belongs to
        // generation 2 (a sibling verb bumped the desired generation).
        sqlx::query("UPDATE operations SET desired_generation = 2 WHERE operation_id = ?")
            .bind(op)
            .execute(&pool)
            .await
            .expect("advance the operation generation");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        agent.set_ack(
            "snapshot_volume",
            chv_common::ACK_STATUS_IN_PROGRESS,
            "",
            "core operation is Running",
        );
        agent.set_operation_status(MockOperationStatus {
            state: proto::CoreOperationState::Succeeded,
            ..Default::default()
        });
        spawn_mock_lifecycle_agent(&pattern, node, agent);

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("dispatch and poll tick");

        let (status, _, _, _, _, completed_at) = op_row(&pool, op).await;
        assert_eq!(status, "Succeeded");
        assert!(completed_at.is_some());
        assert_snapshot_intent(&pool, volume, None).await;
    }

    /// #947: a terminal journal refusal reuses the ack path's clone
    /// completion semantics — the same pre-publish discard runs, so a
    /// lost-ack clone refusal does not leak its materialized target.
    #[tokio::test]
    async fn core_journal_terminal_refusal_discards_the_clone_target_like_the_ack_path() {
        let pool = create_test_pool().await;
        let node = "node-947-clone";
        let source = "vol-947-clone-src";
        let target = "vol-947-clone-dst";
        let op = "op-947-clone";
        seed_clone_refusal_op(&pool, node, source, target, op).await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        agent.set_ack(
            "clone_volume",
            chv_common::ACK_STATUS_IN_PROGRESS,
            "",
            "core operation is Running",
        );
        agent.set_operation_status(MockOperationStatus {
            state: proto::CoreOperationState::Failed,
            error_code: "RESOURCE_EXHAUSTED".into(),
            error_message: "clone refused: target capacity exceeds the source pool".into(),
            ..Default::default()
        });
        spawn_mock_lifecycle_agent(&pattern, node, agent);

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("dispatch and poll tick");

        let (status, error_code, _, _, _, completed_at) = op_row(&pool, op).await;
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("RESOURCE_EXHAUSTED"));
        assert!(completed_at.is_some());
        let (target_volumes, target_vds) = clone_target_row_counts(&pool, target).await;
        assert_eq!(
            (target_volumes, target_vds),
            (0, 0),
            "the pre-publish refusal discards the unmaterialized target"
        );
        let source_rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = ?")
                .bind(source)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(source_rows, 1, "the source volume is untouched");
    }

    /// #947: an unreachable or removed node is not evidence about the
    /// operation. The status read cannot even resolve the endpoint, so the
    /// poll keeps the row non-terminal and fail-closed.
    #[tokio::test]
    async fn core_journal_status_cannot_terminalise_from_an_unreachable_node() {
        let pool = create_test_pool().await;
        let op = "op-947-unreachable";
        seed_accepted_op(
            &pool,
            op,
            "Volume",
            "vol-947-unreachable",
            "SnapshotVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        // The node row is absent: the endpoint cannot be resolved.
        let mut row = claimed_lifecycle_row(op, "SnapshotVolume", "vol-947-unreachable", 1);
        row.node_id = Some("node-947-gone".to_string());
        row.resource_kind = "Volume".to_string();
        let orchestrator = test_orchestrator(&pool, "unused-{node_id}.sock");
        orchestrator
            .poll_core_operation_execution(&row, "poll attempt")
            .await
            .expect("an unreachable node keeps the fail-closed poll");

        let (status, error_code, _, retry_count, next_retry_at, completed_at) =
            op_row(&pool, op).await;
        assert_eq!(status, "RetryPending");
        assert_eq!(error_code, None);
        assert_eq!(retry_count, 0);
        assert!(next_retry_at.is_some());
        assert_eq!(completed_at, None);
    }

    /// #947 review blocking 1: the terminal status and the
    /// owning-operation-id-fenced `snapshot_op` clear are ONE transaction. If the marker-clear statement
    /// fails after the status write, BOTH roll back, so a later poll still
    /// sees the operation non-terminal and the marker set — the crash window
    /// that used to leave a terminal operation permanently un-migratable is
    /// gone. (A successful observation's clear is asserted by
    /// `core_journal_terminal_observations_terminalise_the_async_family`.)
    #[tokio::test]
    async fn core_journal_terminal_observation_rolls_back_the_status_with_the_intent() {
        let pool = create_test_pool().await;
        let node = "node-947-atomic";
        let volume = "vol-947-atomic";
        let op = "op-947-atomic";
        seed_snapshot_op(&pool, node, volume, op).await;
        seed_snapshot_intent(&pool, volume, "snap-947-atomic", op).await;
        seed_snapshot_operation_name(&pool, op, "snap-947-atomic").await;
        // Deterministically fail the marker clear AFTER the status write ran.
        sqlx::query(
            "CREATE TRIGGER force_snapshot_clear_failure \
             BEFORE UPDATE ON volume_desired_state \
             WHEN OLD.snapshot_op = 'create' AND NEW.snapshot_op IS NULL \
             BEGIN SELECT RAISE(ABORT, 'forced clear failure'); END",
        )
        .execute(&pool)
        .await
        .expect("install the forced marker-clear failure");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        agent.set_operation_status(MockOperationStatus {
            state: proto::CoreOperationState::Succeeded,
            ..Default::default()
        });
        spawn_mock_lifecycle_agent(&pattern, node, agent);

        let mut row = claimed_lifecycle_row(op, "SnapshotVolume", volume, 1);
        row.node_id = Some(node.to_string());
        row.resource_kind = "Volume".to_string();
        // The marker clear is fenced by the operation's snapshot name, which
        // the accept writes into `correlation_id`.
        row.correlation_id = Some("snap-947-atomic".to_string());
        let orchestrator = test_orchestrator(&pool, &pattern);
        let error = orchestrator
            .poll_core_operation_execution(&row, "poll attempt")
            .await
            .expect_err("the forced marker-clear failure must surface");
        assert!(
            matches!(error, ChvError::Internal { .. }),
            "the store failure is an internal error: {error:?}"
        );

        let (status, error_code, error_message, _, next_retry_at, completed_at) =
            op_row(&pool, op).await;
        assert_eq!(
            status, "Accepted",
            "the failed transaction must roll the terminal status back"
        );
        assert_eq!(error_code, None);
        assert_eq!(
            error_message, None,
            "the failed poll writes no observation message"
        );
        assert_eq!(next_retry_at, None);
        assert_eq!(
            completed_at, None,
            "no terminal completion survives the rolled-back transaction"
        );
        assert_snapshot_intent(&pool, volume, Some("create")).await;
    }

    /// #947/#996 review: the terminal marker clear is owned by operation
    /// type + the owning `snapshot_operation_id` + snapshot name. Accepts
    /// are serialised per volume, but a replay or a legacy row can still
    /// carry a different operation's name, so A terminalising must not
    /// clear the marker B installed: that would let migration preflight run
    /// while B's snapshot is still in flight.
    #[tokio::test]
    async fn core_journal_terminal_observation_clears_only_its_own_marker() {
        let pool = create_test_pool().await;
        let node = "node-947-name";
        let volume = "vol-947-name";
        seed_node(&pool, node).await;
        seed_volume(&pool, volume, node).await;
        for op in ["op-947-name-a", "op-947-name-b"] {
            seed_accepted_op(
                &pool,
                op,
                "Volume",
                volume,
                "SnapshotVolume",
                "2026-01-01T00:00:00Z",
            )
            .await;
        }
        // B owns the in-flight marker; A carries a different name at the same
        // generation.
        seed_snapshot_intent(&pool, volume, "snap-b", "op-947-name-b").await;
        seed_snapshot_operation_name(&pool, "op-947-name-a", "snap-a").await;
        seed_snapshot_operation_name(&pool, "op-947-name-b", "snap-b").await;

        let orchestrator = test_orchestrator(&pool, "unused-{node_id}.sock");
        let terminal_row = |op: &str, name: &str| {
            let mut row = claimed_lifecycle_row(op, "SnapshotVolume", volume, 1);
            row.node_id = Some(node.to_string());
            row.resource_kind = "Volume".to_string();
            row.correlation_id = Some(name.to_string());
            row
        };
        assert!(
            orchestrator
                .terminalise_observed_core_operation(
                    &terminal_row("op-947-name-a", "snap-a"),
                    true,
                    String::new(),
                    String::new(),
                )
                .await
                .expect("A terminalises"),
            "A wins its own status transition"
        );
        let (status, _, _, _, _, _) = op_row(&pool, "op-947-name-a").await;
        assert_eq!(status, "Succeeded");
        assert_eq!(
            snapshot_marker(&pool, volume).await,
            (Some("create".to_string()), Some("snap-b".to_string())),
            "A must not clear B's marker"
        );

        assert!(
            orchestrator
                .terminalise_observed_core_operation(
                    &terminal_row("op-947-name-b", "snap-b"),
                    true,
                    String::new(),
                    String::new(),
                )
                .await
                .expect("B terminalises"),
            "B wins its own status transition"
        );
        assert_eq!(
            snapshot_marker(&pool, volume).await,
            (None, None),
            "B's matching name clears the marker"
        );
    }

    /// #947 review low 2: the ack terminal path is guarded too. A late ack
    /// for a row a concurrent writer already terminalised as
    /// `Failed/NODE_REMOVED` must not overwrite that cause and must not apply
    /// the ack's destructive side effects (here the Attach/Detach topology
    /// revert). Only the winning writer applies them.
    #[tokio::test]
    async fn late_terminal_ack_does_not_overwrite_a_terminal_row() {
        let pool = create_test_pool().await;
        let node = "node-947-ack-guard";
        let volume = "vol-947-ack-guard";
        let op = "op-947-ack-guard";
        seed_node(&pool, node).await;
        seed_vm(&pool, "vm-947-prior", node).await;
        seed_vm(&pool, "vm-947-target", node).await;
        seed_volume(&pool, volume, node).await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES (?, 1, 'Attached', 'vm-947-target')",
        )
        .bind(volume)
        .execute(&pool)
        .await
        .expect("seed the optimistic attachment");
        seed_accepted_op(
            &pool,
            op,
            "Volume",
            volume,
            "AttachVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        sqlx::query(
            "UPDATE operations \
             SET correlation_id = 'vm=vm-947-target:prev=vm-947-prior', \
                 status = 'Failed', error_code = 'NODE_REMOVED', \
                 error_message = 'node was removed while dispatching', \
                 completed_at = '2026-01-01T00:00:00Z' \
             WHERE operation_id = ?",
        )
        .bind(op)
        .execute(&pool)
        .await
        .expect("simulate a concurrent node-removal terminalisation");

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        agent.set_ack(
            "attach_volume",
            chv_common::ACK_STATUS_FAILED,
            "ATTACH_FAILED",
            "attach failed",
        );
        spawn_mock_lifecycle_agent(&pattern, node, agent);

        let mut row = claimed_lifecycle_row(op, "AttachVolume", volume, 1);
        row.node_id = Some(node.to_string());
        row.resource_kind = "Volume".to_string();
        row.correlation_id = Some("vm=vm-947-target:prev=vm-947-prior".to_string());
        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator
            .dispatch_operation(&row)
            .await
            .expect("a late ack is a guarded no-op, not an error");

        let (status, error_code, error_message, _, _, completed_at) = op_row(&pool, op).await;
        assert_eq!(status, "Failed", "the terminal row is never overwritten");
        assert_eq!(
            error_code.as_deref(),
            Some("NODE_REMOVED"),
            "the authoritative removal cause survives the late ack"
        );
        assert_eq!(
            error_message.as_deref(),
            Some("node was removed while dispatching")
        );
        assert_eq!(completed_at.as_deref(), Some("2026-01-01T00:00:00Z"));
        let attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = ?",
        )
        .bind(volume)
        .fetch_one(&pool)
        .await
        .expect("read the optimistic attachment");
        assert_eq!(
            attached.as_deref(),
            Some("vm-947-target"),
            "the losing ack must not revert the topology"
        );
    }

    /// #979: seed the materialized clone target row, its VDS intent, and the
    /// Accepted `CloneVolume` operation carrying `source=` in
    /// `correlation_id` — the shape the clone accept leaves behind.
    async fn seed_clone_refusal_op(
        pool: &StorePool,
        node: &str,
        source: &str,
        target: &str,
        operation_id: &str,
    ) {
        seed_node(pool, node).await;
        seed_volume(pool, source, node).await;
        seed_volume(pool, target, node).await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, clone_source_volume_id, clone_operation_id) \
             VALUES (?, 1, ?, ?)",
        )
        .bind(target)
        .bind(source)
        .bind(operation_id)
        .execute(pool)
        .await
        .expect("insert target VDS intent");
        seed_accepted_op(
            pool,
            operation_id,
            "Volume",
            target,
            "CloneVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        sqlx::query("UPDATE operations SET correlation_id = ? WHERE operation_id = ?")
            .bind(format!("source={source}"))
            .bind(operation_id)
            .execute(pool)
            .await
            .expect("seed clone dispatch payload");
    }

    async fn clone_target_row_counts(pool: &StorePool, target: &str) -> (i64, i64) {
        let volumes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = ?")
            .bind(target)
            .fetch_one(pool)
            .await
            .expect("count target volumes");
        let vds: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM volume_desired_state WHERE volume_id = ?")
                .bind(target)
                .fetch_one(pool)
                .await
                .expect("count target VDS");
        (volumes, vds)
    }

    /// #979: a deterministic clone refusal (here capacity) is raised before
    /// the backend publishes `{target}.img`, so the target the accept
    /// materialized must be discarded with the terminal failure.
    #[tokio::test]
    async fn terminal_clone_refusal_discards_the_unmaterialized_target() {
        let pool = create_test_pool().await;
        seed_clone_refusal_op(
            &pool,
            "node-979-drop",
            "vol-979-src",
            "vol-979-dst",
            "op-979-drop",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        agent.set_ack(
            "clone_volume",
            chv_common::ACK_STATUS_FAILED,
            "RESOURCE_EXHAUSTED",
            "clone refused: target capacity exceeds the source pool",
        );
        spawn_mock_lifecycle_agent(&pattern, "node-979-drop", agent);

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("dispatch tick");

        let (status, error_code, _, _, _, completed_at) = op_row(&pool, "op-979-drop").await;
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("RESOURCE_EXHAUSTED"));
        assert!(completed_at.is_some(), "the refusal must be terminal");

        let (target_volumes, target_vds) = clone_target_row_counts(&pool, "vol-979-dst").await;
        assert_eq!(target_volumes, 0, "the target volumes row must be gone");
        assert_eq!(target_vds, 0, "the target VDS intent must be gone");
        let source: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-979-src'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(source, 1, "the source volume must be untouched");

        // A second tick must change nothing: the terminal row is not
        // re-dispatched and there is no target left to discard again.
        let operations_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .unwrap();
        orchestrator.tick().await.expect("second tick");
        let operations_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(operations_after, operations_before);
        let (target_volumes, target_vds) = clone_target_row_counts(&pool, "vol-979-dst").await;
        assert_eq!((target_volumes, target_vds), (0, 0));
    }

    /// #979 boundary: an unknown/transient code cannot prove the backend
    /// never wrote an artifact, so the target row is retained verbatim and
    /// only the terminal failure is recorded.
    #[tokio::test]
    async fn terminal_clone_failure_with_unknown_code_keeps_the_target() {
        let pool = create_test_pool().await;
        seed_clone_refusal_op(
            &pool,
            "node-979-keep",
            "vol-979-src",
            "vol-979-dst",
            "op-979-keep",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        agent.set_ack(
            "clone_volume",
            chv_common::ACK_STATUS_FAILED,
            "RUNTIME_UNAVAILABLE",
            "clone backend became unavailable mid-copy",
        );
        spawn_mock_lifecycle_agent(&pattern, "node-979-keep", agent);

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("dispatch tick");

        let (status, error_code, _, _, _, completed_at) = op_row(&pool, "op-979-keep").await;
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("RUNTIME_UNAVAILABLE"));
        assert!(completed_at.is_some());

        let (target_volumes, target_vds) = clone_target_row_counts(&pool, "vol-979-dst").await;
        assert_eq!(
            (target_volumes, target_vds),
            (1, 1),
            "an unclassified failure must not delete the target"
        );
    }

    /// #979 round 2: a re-dispatched clone refusal must retain the target.
    /// The first ack is `in_progress` (the polling path replays the same
    /// operation), so the second attempt may follow a publish from the first.
    /// Even a normally pre-publish code (`CLONE_CAPACITY`) is ambiguous then.
    #[tokio::test]
    async fn redispatched_clone_refusal_keeps_the_target() {
        let pool = create_test_pool().await;
        seed_clone_refusal_op(
            &pool,
            "node-979-retry",
            "vol-979-src",
            "vol-979-dst",
            "op-979-retry",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = mock_lifecycle_agent();
        agent.set_ack(
            "clone_volume",
            chv_common::ACK_STATUS_IN_PROGRESS,
            "",
            "core operation is Running",
        );
        spawn_mock_lifecycle_agent(&pattern, "node-979-retry", agent.clone());

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("poll tick");

        let attempts: i64 = sqlx::query_scalar(
            "SELECT dispatch_attempts FROM operations WHERE operation_id = 'op-979-retry'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(attempts, 1, "the first dispatch must be counted");
        let (status, _, _, _, _, _) = op_row(&pool, "op-979-retry").await;
        assert_eq!(status, "RetryPending");
        assert_eq!(
            clone_target_row_counts(&pool, "vol-979-dst").await,
            (1, 1),
            "the still-running target must be retained"
        );

        agent.set_ack(
            "clone_volume",
            chv_common::ACK_STATUS_FAILED,
            "CLONE_CAPACITY",
            "clone refused: the published artifact consumed the pool",
        );
        backdate_next_retry_at(&pool, "op-979-retry").await;
        orchestrator.tick().await.expect("retry tick");

        let (status, error_code, _, _, _, completed_at) = op_row(&pool, "op-979-retry").await;
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("CLONE_CAPACITY"));
        assert!(completed_at.is_some(), "the refusal must be terminal");
        let attempts: i64 = sqlx::query_scalar(
            "SELECT dispatch_attempts FROM operations WHERE operation_id = 'op-979-retry'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(attempts, 2, "the re-dispatch must be counted");
        assert_eq!(
            clone_target_row_counts(&pool, "vol-979-dst").await,
            (1, 1),
            "a re-dispatched refusal may follow a publish and must retain the target"
        );
    }

    /// Control for the fast-fail, transport class: an unreachable agent
    /// (no socket — the `BackendUnavailable` connect failure, which
    /// bypasses `dispatch_operation`'s error arm entirely) is re-observed,
    /// not terminalised and not charged to the retry budget.
    #[tokio::test]
    async fn transport_unavailable_dispatch_keeps_observing() {
        let pool = create_test_pool().await;
        seed_snapshot_op(&pool, "node-ff", "vol-ff", "op-ff-3").await;

        // A pattern whose socket is never bound: connect fails with
        // BackendUnavailable, the same class as an agent restart.
        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();

        let orchestrator = test_orchestrator(&pool, &pattern);
        orchestrator.tick().await.expect("tick 1");

        let (status, error_code, error_message, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-ff-3").await;
        assert_eq!(
            status, "RetryPending",
            "a transport failure keeps observing rather than terminalising"
        );
        assert_eq!(
            retry_count, 0,
            "unknown execution state must not consume the failure budget"
        );
        assert!(
            next_retry_at.is_some(),
            "the observation re-dispatch is scheduled"
        );
        assert_eq!(
            error_code, None,
            "no terminal write happens on the connect-failure path"
        );
        assert!(
            completed_at.is_none(),
            "the op is not terminal: it is re-observed"
        );
        assert!(
            error_message
                .as_deref()
                .unwrap_or_default()
                .contains("unknown"),
            "the observation row names the unknown execution state: {error_message:?}"
        );
    }

    /// Seed the two-node fabric cluster an `UpdateOverlay` dispatch fans
    /// out to: a vxlan network at desired generation 1, one VM placement
    /// per participating node (the bounded flood list), and full fabric
    /// identities (the compile is fail-closed without them) — plus the
    /// Accepted `UpdateOverlay` operation itself.
    async fn seed_update_overlay_op(pool: &StorePool, network_id: &str, op_id: &str) {
        let nodes = ["node-ovl-a", "node-ovl-b"];
        for node_id in nodes {
            seed_node(pool, node_id).await;
        }
        sqlx::query(
            "INSERT INTO networks (network_id, node_id, display_name, overlay_type) \
             VALUES (?, ?, ?, 'vxlan')",
        )
        .bind(network_id)
        .bind("node-ovl-a")
        .bind(format!("Net {network_id}"))
        .execute(pool)
        .await
        .expect("insert network");
        sqlx::query(
            "INSERT INTO network_desired_state (network_id, desired_generation) VALUES (?, 1)",
        )
        .bind(network_id)
        .execute(pool)
        .await
        .expect("insert network desired state");
        for (idx, node_id) in nodes.iter().enumerate() {
            let vm_id = format!("vm-ovl-{idx}");
            sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
                .bind(&vm_id)
                .bind(format!("VM {vm_id}"))
                .execute(pool)
                .await
                .expect("insert vm");
            sqlx::query(
                "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id) \
                 VALUES (?, 1, ?)",
            )
            .bind(&vm_id)
            .bind(node_id)
            .execute(pool)
            .await
            .expect("insert vm desired state");
            sqlx::query(
                "INSERT INTO vm_nic_desired_state (nic_id, vm_id, network_id) VALUES (?, ?, ?)",
            )
            .bind(format!("nic-{vm_id}"))
            .bind(&vm_id)
            .bind(network_id)
            .execute(pool)
            .await
            .expect("insert vm nic desired state");
        }
        let vtep_repo = chv_controlplane_store::VtepRepository::new(pool.clone());
        for (node_id, public_key, endpoint) in [
            (
                "node-ovl-a",
                "pub-aAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
                "10.0.0.1:65001",
            ),
            (
                "node-ovl-b",
                "pub-bBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=",
                "10.0.0.2:65001",
            ),
        ] {
            vtep_repo
                .register_fabric_identity(node_id, public_key, 0, None, None)
                .await
                .expect("register fabric identity");
            sqlx::query("UPDATE vtep_registry SET underlay_endpoint = ? WHERE node_id = ?")
                .bind(endpoint)
                .bind(node_id)
                .execute(pool)
                .await
                .expect("set underlay endpoint");
        }
        seed_accepted_op(
            pool,
            op_id,
            "Network",
            network_id,
            "UpdateOverlay",
            "2026-01-01T00:00:00Z",
        )
        .await;
    }

    /// `test_orchestrator` with the overlay manager wired (the
    /// `UpdateOverlay` dispatch arm fails closed without it), sharing the
    /// node client pool the way the service wiring does.
    fn test_orchestrator_with_overlay(pool: &StorePool, socket_pattern: &str) -> Orchestrator {
        let node_pool = NodeClientPool::new();
        Orchestrator::new(
            pool.clone(),
            OperationRepository::new(pool.clone()),
            socket_pattern.to_string(),
            "/kernel".to_string(),
            String::new(),
            node_pool.clone(),
            crate::convergence_metrics::new_shared(),
        )
        .with_overlay_manager(OverlayManager::new(
            node_pool,
            NodeRepository::new(pool.clone()),
            socket_pattern.to_string(),
        ))
    }

    /// §7 fast-fail, the `UpdateOverlay` fan-out leg: when EVERY
    /// participating node refuses the fabric-plan dispatch with gRPC
    /// `Unimplemented` (the all-core-managed cluster shape), the fan-out
    /// preserves the refusal identity instead of flattening it into a
    /// fresh Internal — the operation goes terminal on the FIRST dispatch
    /// with `Failed` / `UNSUPPORTED_BY_AGENT` carrying the agents'
    /// refusal text, zero retries, no `mark_for_retry` resurrection of
    /// the terminal row, and exactly one `UpdateOverlay` request per
    /// participating node across all ticks.
    #[tokio::test]
    async fn update_overlay_fan_out_all_unimplemented_fails_fast_without_retry() {
        let pool = create_test_pool().await;
        seed_update_overlay_op(&pool, "net-ovl", "op-ovl-1").await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let refusal =
            || tonic::Status::unimplemented("update_overlay is unsupported in core-managed mode");
        let mut overlay_status_by_node = std::collections::HashMap::new();
        overlay_status_by_node.insert("node-ovl-a".to_string(), refusal());
        overlay_status_by_node.insert("node-ovl-b".to_string(), refusal());
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                overlay_status_by_node,
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            create_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-ovl-a", agent.clone());
        spawn_mock_lifecycle_agent(&pattern, "node-ovl-b", agent.clone());

        let orchestrator = test_orchestrator_with_overlay(&pool, &pattern);

        // First (and only) dispatch: the op must go terminal here.
        orchestrator.tick().await.expect("tick 1");

        let (status, error_code, error_message, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-ovl-1").await;
        assert_eq!(
            status, "Failed",
            "an all-refusals fan-out is terminal on first dispatch"
        );
        assert_eq!(
            error_code.as_deref(),
            Some("UNSUPPORTED_BY_AGENT"),
            "the error code must name the cause"
        );
        assert!(
            error_message
                .as_deref()
                .unwrap_or_default()
                .contains("update_overlay is unsupported in core-managed mode"),
            "the agents' refusal text must ride the error message: {error_message:?}"
        );
        // #502: the pure all-refusals shape (nothing applied) keeps the
        // roll-up message byte-for-byte — no applied clause is appended.
        assert!(
            error_message
                .as_deref()
                .unwrap_or_default()
                .contains("refused by all 2 failing node(s)"),
            "the all-refusals roll-up shape is unchanged: {error_message:?}"
        );
        assert!(
            !error_message
                .as_deref()
                .unwrap_or_default()
                .contains("applied on"),
            "no applied clause when nothing applied: {error_message:?}"
        );
        assert_eq!(
            retry_count, 0,
            "no retry may be scheduled for a terminal-class error"
        );
        assert_eq!(
            next_retry_at, None,
            "mark_for_retry must never run: no next_retry_at may be written"
        );
        assert!(
            completed_at.is_some(),
            "the terminal write stamps completed_at"
        );
        assert_eq!(
            agent.overlay_calls.lock().unwrap().len(),
            2,
            "the fan-out still attempts every participating node exactly once"
        );

        // Further ticks must not resurrect the terminal row (the
        // mark_for_retry UPDATE has no status guard — the tick's
        // Unimplemented bypass is what prevents the Failed → RetryPending
        // flip) and must not re-dispatch.
        orchestrator.tick().await.expect("tick 2");
        orchestrator.tick().await.expect("tick 3");
        assert_eq!(
            agent.overlay_calls.lock().unwrap().len(),
            2,
            "exactly one dispatch per node across all ticks"
        );
        let (status, _, _, retry_count, next_retry_at, _) = op_row(&pool, "op-ovl-1").await;
        assert_eq!(status, "Failed", "the terminal row stays terminal");
        assert_eq!(retry_count, 0);
        assert_eq!(next_retry_at, None);
    }

    /// #502 partial-success roll-up: a fan-out where SOME participating
    /// nodes apply their fabric plan and the rest refuse with gRPC
    /// `Unimplemented` is still the all-refusals fast-fail shape (every
    /// FAILURE is a refusal), so the operation goes terminal on the FIRST
    /// dispatch with `Failed` / `UNSUPPORTED_BY_AGENT` and zero retries —
    /// but the terminal record now names BOTH sets: the refusing nodes
    /// with their per-node error text AND the applied nodes, so an
    /// operator reading the error message (the #530 surfaces render it
    /// verbatim) can tell partial application happened. Before #502 the
    /// roll-up listed only the refusing nodes.
    #[tokio::test]
    async fn update_overlay_fan_out_partial_success_rollup_names_applied_and_refused_nodes() {
        let pool = create_test_pool().await;
        seed_update_overlay_op(&pool, "net-ovl", "op-ovl-3").await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        // node-ovl-a applies its plan (no entry → Ok ack); node-ovl-b
        // refuses with the core-managed fail-closed gate.
        let mut overlay_status_by_node = std::collections::HashMap::new();
        overlay_status_by_node.insert(
            "node-ovl-b".to_string(),
            tonic::Status::unimplemented("update_overlay is unsupported in core-managed mode"),
        );
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                overlay_status_by_node,
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            create_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-ovl-a", agent.clone());
        spawn_mock_lifecycle_agent(&pattern, "node-ovl-b", agent.clone());

        let orchestrator = test_orchestrator_with_overlay(&pool, &pattern);

        // First (and only) dispatch: the op must go terminal here — a
        // partial refusal is terminal-class because every FAILURE was a
        // refusal (the applied nodes are not failures).
        orchestrator.tick().await.expect("tick 1");

        let (status, error_code, error_message, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-ovl-3").await;
        assert_eq!(
            status, "Failed",
            "a partial-success all-refusals fan-out is terminal on first dispatch"
        );
        assert_eq!(
            error_code.as_deref(),
            Some("UNSUPPORTED_BY_AGENT"),
            "the error code must name the cause"
        );
        let message = error_message.as_deref().unwrap_or_default();
        // The refusing set: count, node id, and the agent's refusal text.
        assert!(
            message.contains("refused by all 1 failing node(s)"),
            "the refusing count rides the roll-up: {message:?}"
        );
        assert!(
            message.contains("node-ovl-b"),
            "the refusing node is named: {message:?}"
        );
        assert!(
            message.contains("update_overlay is unsupported in core-managed mode"),
            "the refusing node's agent text rides the roll-up verbatim: {message:?}"
        );
        // The applied set (#502): the applied node is named distinctly.
        assert!(
            message.contains("applied on 1 node(s): node-ovl-a"),
            "the applied node is named distinctly from the refusals: {message:?}"
        );
        assert!(
            message.contains("node-ovl-a") && message.contains("node-ovl-b"),
            "both sets appear in one terminal message: {message:?}"
        );
        assert_eq!(
            retry_count, 0,
            "no retry may be scheduled for a terminal-class error"
        );
        assert_eq!(
            next_retry_at, None,
            "mark_for_retry must never run: no next_retry_at may be written"
        );
        assert!(
            completed_at.is_some(),
            "the terminal write stamps completed_at"
        );
        assert_eq!(
            agent.overlay_calls.lock().unwrap().len(),
            2,
            "the fan-out still attempts every participating node exactly once"
        );

        // Further ticks must not resurrect the terminal row or re-dispatch.
        orchestrator.tick().await.expect("tick 2");
        orchestrator.tick().await.expect("tick 3");
        assert_eq!(
            agent.overlay_calls.lock().unwrap().len(),
            2,
            "exactly one dispatch per node across all ticks"
        );
        let (status, _, _, retry_count, next_retry_at, _) = op_row(&pool, "op-ovl-3").await;
        assert_eq!(status, "Failed", "the terminal row stays terminal");
        assert_eq!(retry_count, 0);
        assert_eq!(next_retry_at, None);
    }

    /// Control for the fan-out fast-fail: a MIXED fan-out failure (one
    /// node refuses with `Unimplemented`, one fails with a non-refusal
    /// error) keeps today's aggregation semantics byte-for-byte — the
    /// fan-out error stays Internal, no terminal row is written at
    /// dispatch time, and the tick's shared retry arm schedules the
    /// 10/20/40 s backoff curve with exhaustion landing on `Failed` /
    /// `DISPATCH_FAILED` after exactly MAX_DISPATCH_RETRIES retries.
    #[tokio::test]
    async fn update_overlay_fan_out_mixed_failure_keeps_retry_semantics() {
        let pool = create_test_pool().await;
        seed_update_overlay_op(&pool, "net-ovl", "op-ovl-2").await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let mut overlay_status_by_node = std::collections::HashMap::new();
        overlay_status_by_node.insert(
            "node-ovl-a".to_string(),
            tonic::Status::unimplemented("update_overlay is unsupported in core-managed mode"),
        );
        overlay_status_by_node.insert(
            "node-ovl-b".to_string(),
            tonic::Status::unavailable("agent restarting"),
        );
        let agent = MockLifecycleAgent {
            snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshot_status: tonic::Status::unimplemented(""),
            snapshot_vm_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            ack_overrides: std::sync::Arc::default(),
            snapshot_vm_status: tonic::Status::unimplemented(""),
            overlay_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            overlay_status_by_node: std::sync::Arc::new(std::sync::Mutex::new(
                overlay_status_by_node,
            )),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            network_policy_status: tonic::Status::ok(""),
            stop_status: tonic::Status::unimplemented(""),
            supersede_on_stop: None,
            create_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            delete_status: tonic::Status::ok(""),
            create_status: tonic::Status::ok(""),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-ovl-a", agent.clone());
        spawn_mock_lifecycle_agent(&pattern, "node-ovl-b", agent.clone());

        let orchestrator = test_orchestrator_with_overlay(&pool, &pattern);

        // Attempt 1: mixed fan-out failure → Internal aggregation, no
        // terminal write at dispatch, resurrected to RetryPending (retry 1).
        orchestrator.tick().await.expect("tick 1");
        let (status, error_code, _, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-ovl-2").await;
        assert_eq!(
            status, "RetryPending",
            "mixed fan-out failures keep the retry semantics"
        );
        assert_eq!(retry_count, 1);
        assert!(
            next_retry_at.is_some(),
            "the backoff schedule is written as before"
        );
        assert_eq!(
            error_code.as_deref(),
            Some("AGENT_REJECTED"),
            "the direct `RetryPending` transition records the dispatch cause; \
             it is not a terminal write, as `completed_at` below shows"
        );
        assert!(
            completed_at.is_none(),
            "the op is not terminal: it is queued for retry"
        );
        assert_eq!(
            agent.overlay_calls.lock().unwrap().len(),
            2,
            "one fan-out attempt per node on the initial dispatch"
        );

        // Attempts 2 and 3: backdate the backoff anchor and re-tick.
        for expected_retry in [2, 3] {
            sqlx::query(
                "UPDATE operations SET next_retry_at = '2026-01-01T00:00:00Z' \
                 WHERE operation_id = 'op-ovl-2'",
            )
            .execute(&pool)
            .await
            .expect("backdate retry anchor");
            orchestrator.tick().await.expect("retry tick");
            let (status, _, _, retry_count, _, _) = op_row(&pool, "op-ovl-2").await;
            assert_eq!(status, "RetryPending");
            assert_eq!(retry_count, expected_retry);
        }

        // Attempt 4 exceeds MAX_DISPATCH_RETRIES: terminal
        // Failed/DISPATCH_FAILED with the exhaustion message.
        sqlx::query(
            "UPDATE operations SET next_retry_at = '2026-01-01T00:00:00Z' \
             WHERE operation_id = 'op-ovl-2'",
        )
        .execute(&pool)
        .await
        .expect("backdate retry anchor");
        orchestrator.tick().await.expect("exhaustion tick");
        let (status, error_code, error_message, _, _, _) = op_row(&pool, "op-ovl-2").await;
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("DISPATCH_FAILED"));
        assert!(
            error_message
                .as_deref()
                .unwrap_or_default()
                .contains("permanently failed after 3 retries"),
            "the exhaustion message shape is unchanged: {error_message:?}"
        );

        // The full curve dispatched the fan-out exactly 1 +
        // MAX_DISPATCH_RETRIES times (per node).
        assert_eq!(
            agent.overlay_calls.lock().unwrap().len(),
            8,
            "initial attempt plus 3 retries per node — the retry curve is unchanged"
        );
    }

    /// #855: a VM whose `DeleteVm` reached terminal Succeeded is an
    /// internal tombstone. Even when its retained observed row still
    /// reports an older generation, the ADR-009 VM drift gauge must not
    /// count it. The old query (no `live_vms` join) counted this row.
    #[tokio::test]
    async fn succeeded_delete_tombstone_is_excluded_from_vm_drift() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-tomb-drift", "node-a").await;
        sqlx::query(
            "UPDATE vm_desired_state SET desired_generation = 42 \
             WHERE vm_id = 'vm-tomb-drift'",
        )
        .execute(&pool)
        .await
        .expect("bump desired generation");
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status) \
             VALUES ('vm-tomb-drift', 7, 'Running')",
        )
        .execute(&pool)
        .await
        .expect("insert stale observed state");
        seed_lifecycle_op(
            &pool,
            "op-tomb-drift",
            "DeleteVm",
            "vm-tomb-drift",
            42,
            "Succeeded",
        )
        .await;

        let orchestrator = test_orchestrator(&pool, "/tmp/chv-855-no-such-agent-{node_id}.sock");
        orchestrator.tick().await.expect("tick");

        assert_eq!(
            orchestrator.convergence_metrics.read().await.drift_count,
            0,
            "a succeeded-delete tombstone must not contribute VM drift"
        );
        let live: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM live_vms")
            .fetch_one(&pool)
            .await
            .expect("count live vms");
        assert_eq!(live, 0, "the delete tombstone is not a live VM");
    }

    /// #855: the `live_vms` join must only drop tombstones — a live VM
    /// whose observed generation still lags its desired generation is
    /// still real drift.
    #[tokio::test]
    async fn live_vm_with_diverged_generation_still_counts_as_drift() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-live-drift", "node-a").await;
        sqlx::query(
            "UPDATE vm_desired_state SET desired_generation = 42 \
             WHERE vm_id = 'vm-live-drift'",
        )
        .execute(&pool)
        .await
        .expect("bump desired generation");
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status) \
             VALUES ('vm-live-drift', 7, 'Running')",
        )
        .execute(&pool)
        .await
        .expect("insert lagging observed state");

        let orchestrator = test_orchestrator(&pool, "/tmp/chv-855-no-such-agent-{node_id}.sock");
        orchestrator.tick().await.expect("tick");

        assert_eq!(
            orchestrator.convergence_metrics.read().await.drift_count,
            1,
            "a live VM with a generation gap is still drift"
        );
    }

    /// #860/#876 drift-query test: rows already observed at the control
    /// plane's generation converge to zero drift. This exercises the query in
    /// isolation (the rows are seeded directly); the composition of the
    /// agent's actual telemetry shape into those rows is covered by
    /// [`agent_telemetry_composes_to_zero_drift`].
    #[tokio::test]
    async fn healthy_live_vm_and_attached_volume_report_zero_drift() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-healthy", "node-a").await;
        sqlx::query(
            "UPDATE vm_desired_state SET desired_generation = 42 \
             WHERE vm_id = 'vm-healthy'",
        )
        .execute(&pool)
        .await
        .expect("bump vm desired generation");
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status) \
             VALUES ('vm-healthy', 42, 'Running')",
        )
        .execute(&pool)
        .await
        .expect("insert vm observed state");
        seed_volume(&pool, "vol-healthy", "node-a").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-healthy', 42, 'Attached', 'vm-healthy')",
        )
        .execute(&pool)
        .await
        .expect("insert volume desired state");
        sqlx::query(
            "INSERT INTO volume_observed_state \
             (volume_id, observed_generation, runtime_status) \
             VALUES ('vol-healthy', 42, 'Attached')",
        )
        .execute(&pool)
        .await
        .expect("insert volume observed state");

        let orchestrator = test_orchestrator(&pool, "/tmp/chv-860-no-such-agent-{node_id}.sock");
        orchestrator.tick().await.expect("tick");

        assert_eq!(
            orchestrator.convergence_metrics.read().await.drift_count,
            0,
            "a converged live VM and volume must not contribute drift"
        );
    }

    /// #876 review: the drift query must converge on the shape the agent
    /// actually reports, not only on hand-seeded rows. Build the volume
    /// report through `volume_states_for_tick`, then feed that struct's
    /// generation and status through the production observed-state upsert
    /// before ticking.
    #[tokio::test]
    async fn agent_telemetry_composes_to_zero_drift() {
        use chv_agent_core::cache::NodeCache;
        use chv_agent_core::telemetry::volume_states_for_tick;
        use chv_controlplane_store::{ObservedStateRepository, VolumeObservedStateInput};

        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-composed", "node-a").await;
        sqlx::query(
            "UPDATE vm_desired_state SET desired_generation = 42 \
             WHERE vm_id = 'vm-composed'",
        )
        .execute(&pool)
        .await
        .expect("bump vm desired generation");
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status) \
             VALUES ('vm-composed', 42, 'Running')",
        )
        .execute(&pool)
        .await
        .expect("insert vm observed state");
        seed_volume(&pool, "vol-composed", "node-a").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-composed', 42, 'Attached', 'vm-composed')",
        )
        .execute(&pool)
        .await
        .expect("insert volume desired state");

        // The agent's real derivation: a disk attached by `CreateVm` exists
        // only in `vm_attachments`; the tick freezes the attach generation
        // and reports it Attached.
        let mut cache = NodeCache::new("node-a");
        cache.observe_vm_attachment_with_generation(
            "vm-composed",
            &["vol-composed".to_string()],
            &[],
            "42",
        );
        let reports = volume_states_for_tick(
            &cache.volume_handles,
            &cache.volume_generations,
            &cache.vm_attachments,
        );
        let report = reports
            .get("vol-composed")
            .expect("the attached disk is reported by the agent tick");
        assert_eq!(report.runtime_status, "Attached");

        ObservedStateRepository::new(pool.clone())
            .upsert_volume(&VolumeObservedStateInput {
                volume_id: ResourceId::new("vol-composed").expect("volume id"),
                observed_generation: Generation::new(
                    report
                        .observed_generation
                        .parse::<u64>()
                        .expect("the tick carries the CP generation"),
                ),
                runtime_status: report.runtime_status.to_string(),
                health_status: Some("unknown".into()),
                attached_vm_id: Some(ResourceId::new("vm-composed").expect("vm id")),
                device_path: None,
                export_path: None,
                last_transition_unix_ms: None,
                observed_unix_ms: 1_000,
            })
            .await
            .expect("ingest the agent's volume report");

        let orchestrator =
            test_orchestrator(&pool, "/tmp/chv-876-compose-no-such-agent-{node_id}.sock");
        orchestrator.tick().await.expect("tick");

        assert_eq!(
            orchestrator.convergence_metrics.read().await.drift_count,
            0,
            "the agent's actual report shape must compose to zero drift"
        );
    }

    /// #876: the new attachment coverage must not hide a genuinely divergent
    /// volume — a real generation gap still counts.
    #[tokio::test]
    async fn volume_with_diverged_generation_still_counts_as_drift() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-volume-drift", "node-a").await;
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status) \
             VALUES ('vm-volume-drift', 1, 'Running')",
        )
        .execute(&pool)
        .await
        .expect("insert vm observed state");
        seed_volume(&pool, "vol-diverged", "node-a").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-diverged', 5, 'Attached', 'vm-volume-drift')",
        )
        .execute(&pool)
        .await
        .expect("insert volume desired state");
        sqlx::query(
            "INSERT INTO volume_observed_state \
             (volume_id, observed_generation, runtime_status) \
             VALUES ('vol-diverged', 2, 'Attached')",
        )
        .execute(&pool)
        .await
        .expect("insert lagging volume observed state");

        let orchestrator = test_orchestrator(&pool, "/tmp/chv-876-no-such-agent-{node_id}.sock");
        orchestrator.tick().await.expect("tick");

        assert_eq!(
            orchestrator.convergence_metrics.read().await.drift_count,
            1,
            "a volume whose observed generation lags its desired one is still drift"
        );
    }

    /// #887/#876 review: the volume drift gauge must select through
    /// `live_volumes`, exactly like VM drift uses `live_vms`. A succeeded
    /// `DeleteVolume` leaves the `volumes`/desired rows as tombstones; a
    /// stale observed row must not keep reporting drift forever after the
    /// agent has (correctly) stopped reporting the deleted volume.
    #[tokio::test]
    async fn succeeded_delete_tombstone_is_excluded_from_volume_drift() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_volume(&pool, "vol-tomb-drift", "node-a").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-tomb-drift', 42, 'Deleting', NULL)",
        )
        .execute(&pool)
        .await
        .expect("insert volume desired state");
        sqlx::query(
            "INSERT INTO volume_observed_state \
             (volume_id, observed_generation, runtime_status) \
             VALUES ('vol-tomb-drift', 7, 'Available')",
        )
        .execute(&pool)
        .await
        .expect("insert stale volume observed state");
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              desired_generation, requested_at, updated_at) \
             VALUES ('op-vol-tomb', 'idem-op-vol-tomb', 'volume', 'vol-tomb-drift', \
              'DeleteVolume', 'Succeeded', 42, \
              '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("seed succeeded delete op");

        let orchestrator = test_orchestrator(&pool, "/tmp/chv-887-no-such-agent-{node_id}.sock");
        orchestrator.tick().await.expect("tick");

        assert_eq!(
            orchestrator.convergence_metrics.read().await.drift_count,
            0,
            "a succeeded-delete volume tombstone must not contribute volume drift"
        );
    }

    /// The tombstone exclusion must not swallow an in-flight delete: a
    /// `DeleteVolume` that has not succeeded stays visible and its stale
    /// observation is real drift the operator must see.
    #[tokio::test]
    async fn in_flight_volume_delete_still_counts_as_drift() {
        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_volume(&pool, "vol-inflight-drift", "node-a").await;
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-inflight-drift', 42, 'Deleting', NULL)",
        )
        .execute(&pool)
        .await
        .expect("insert volume desired state");
        sqlx::query(
            "INSERT INTO volume_observed_state \
             (volume_id, observed_generation, runtime_status) \
             VALUES ('vol-inflight-drift', 7, 'Available')",
        )
        .execute(&pool)
        .await
        .expect("insert stale volume observed state");
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              desired_generation, requested_at, updated_at) \
             VALUES ('op-vol-inflight', 'idem-op-vol-inflight', 'volume', 'vol-inflight-drift', \
              'DeleteVolume', 'Running', 42, \
              '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("seed in-flight delete op");

        let orchestrator = test_orchestrator(&pool, "/tmp/chv-887b-no-such-agent-{node_id}.sock");
        orchestrator.tick().await.expect("tick");

        assert_eq!(
            orchestrator.convergence_metrics.read().await.drift_count,
            1,
            "an in-flight delete must remain visible as drift"
        );
    }

    fn delete_completion_input(operation_id: &str) -> OperationStatusUpdateInput {
        OperationStatusUpdateInput {
            operation_id: OperationId::new(operation_id.to_string()).expect("operation id"),
            status: OperationStatus::Succeeded,
            error_code: None,
            error_message: None,
            observed_generation: None,
            updated_by: Some("tester".to_string()),
            updated_unix_ms: 1_000,
        }
    }

    /// #855 review: agent telemetry is at-least-once and a report captured
    /// before a delete can be delivered after the completion transaction
    /// already stamped the tombstone `Deleted`. The observed-state upsert
    /// must not let that report resurrect the tombstone.
    #[tokio::test]
    async fn stale_telemetry_cannot_resurrect_a_succeeded_delete_tombstone() {
        use crate::telemetry::{TelemetryService, TelemetryServiceImplementation};
        use chv_controlplane_store::{
            AlertRepository, EventRepository, NodeRepository, ObservedStateRepository,
        };

        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-telemetry-tomb", "node-a").await;
        sqlx::query(
            "UPDATE vm_desired_state SET desired_generation = 42 \
             WHERE vm_id = 'vm-telemetry-tomb'",
        )
        .execute(&pool)
        .await
        .expect("bump desired generation");
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, health_status, last_error) \
             VALUES ('vm-telemetry-tomb', 7, 'Running', 'Healthy', 'stale')",
        )
        .execute(&pool)
        .await
        .expect("seed pre-delete observed state");
        seed_lifecycle_op(
            &pool,
            "op-telemetry-tomb",
            "DeleteVm",
            "vm-telemetry-tomb",
            42,
            "Running",
        )
        .await;

        OperationRepository::new(pool.clone())
            .complete_delete_vm_succeeded(
                &delete_completion_input("op-telemetry-tomb"),
                "vm-telemetry-tomb",
            )
            .await
            .expect("delete completion");

        // A report describing the state captured before the delete arrives
        // after completion. It must be accepted (at-least-once delivery) and
        // be a no-op for observed state.
        let telemetry = TelemetryServiceImplementation::new(
            NodeRepository::new(pool.clone()),
            ObservedStateRepository::new(pool.clone()),
            EventRepository::new(pool.clone()),
            AlertRepository::new(pool.clone()),
        );
        telemetry
            .report_vm_state(proto::VmStateReport {
                node_id: "node-a".to_string(),
                vm_id: "vm-telemetry-tomb".to_string(),
                runtime_status: "Running".to_string(),
                observed_generation: "7".to_string(),
                health_status: "Healthy".to_string(),
                last_error: "stale".to_string(),
                reported_unix_ms: 1_759_000_000_000,
                ..Default::default()
            })
            .await
            .expect("stale telemetry report is an accepted no-op");

        let (status, generation, health, error): (String, i64, Option<String>, Option<String>) =
            sqlx::query_as(
                "SELECT runtime_status, observed_generation, health_status, last_error \
             FROM vm_observed_state WHERE vm_id = 'vm-telemetry-tomb'",
            )
            .fetch_one(&pool)
            .await
            .expect("observed state row");
        assert_eq!(status, "Deleted");
        assert_eq!(generation, 42, "the completion stamp must survive");
        assert_eq!(health, None);
        assert_eq!(error, None);
    }

    /// #855 review: a delete can complete before any observed row was ever
    /// written. A late pre-delete report must not create a `Running` row for
    /// the tombstone.
    #[tokio::test]
    async fn stale_telemetry_cannot_create_observed_state_for_a_succeeded_delete_tombstone() {
        use crate::telemetry::{TelemetryService, TelemetryServiceImplementation};
        use chv_controlplane_store::{
            AlertRepository, EventRepository, NodeRepository, ObservedStateRepository,
        };

        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;
        seed_vm(&pool, "vm-telemetry-new", "node-a").await;
        sqlx::query(
            "UPDATE vm_desired_state SET desired_generation = 42 \
             WHERE vm_id = 'vm-telemetry-new'",
        )
        .execute(&pool)
        .await
        .expect("bump desired generation");
        seed_lifecycle_op(
            &pool,
            "op-telemetry-new",
            "DeleteVm",
            "vm-telemetry-new",
            42,
            "Running",
        )
        .await;

        OperationRepository::new(pool.clone())
            .complete_delete_vm_succeeded(
                &delete_completion_input("op-telemetry-new"),
                "vm-telemetry-new",
            )
            .await
            .expect("delete completion with no observed row to stamp");

        let telemetry = TelemetryServiceImplementation::new(
            NodeRepository::new(pool.clone()),
            ObservedStateRepository::new(pool.clone()),
            EventRepository::new(pool.clone()),
            AlertRepository::new(pool.clone()),
        );
        telemetry
            .report_vm_state(proto::VmStateReport {
                node_id: "node-a".to_string(),
                vm_id: "vm-telemetry-new".to_string(),
                runtime_status: "Running".to_string(),
                observed_generation: "7".to_string(),
                health_status: "Healthy".to_string(),
                reported_unix_ms: 1_759_000_000_000,
                ..Default::default()
            })
            .await
            .expect("stale telemetry report is an accepted no-op");

        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM vm_observed_state WHERE vm_id = 'vm-telemetry-new'",
        )
        .fetch_one(&pool)
        .await
        .expect("count observed rows");
        assert_eq!(
            count, 0,
            "a stale report must not create observed state for a tombstone"
        );
    }

    /// #855 review: the generation-ack writer is the other production VM
    /// observed-state path. It must not advance or create observed state for
    /// a succeeded-delete tombstone either.
    #[tokio::test]
    async fn generation_ack_does_not_rewrite_a_succeeded_delete_tombstone() {
        use chv_controlplane_store::ObservedStateRepository;

        let pool = create_test_pool().await;
        seed_node(&pool, "node-a").await;

        // Case 1: an existing tombstone row is frozen.
        seed_vm(&pool, "vm-ack-tomb", "node-a").await;
        sqlx::query(
            "UPDATE vm_desired_state SET desired_generation = 42 \
             WHERE vm_id = 'vm-ack-tomb'",
        )
        .execute(&pool)
        .await
        .expect("bump desired generation");
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status) \
             VALUES ('vm-ack-tomb', 42, 'Deleted')",
        )
        .execute(&pool)
        .await
        .expect("seed deleted observed state");
        seed_lifecycle_op(
            &pool,
            "op-ack-tomb",
            "DeleteVm",
            "vm-ack-tomb",
            42,
            "Succeeded",
        )
        .await;

        // Case 2: a tombstone with no observed row must not gain one.
        seed_vm(&pool, "vm-ack-new", "node-a").await;
        sqlx::query(
            "UPDATE vm_desired_state SET desired_generation = 42 \
             WHERE vm_id = 'vm-ack-new'",
        )
        .execute(&pool)
        .await
        .expect("bump desired generation");
        seed_lifecycle_op(
            &pool,
            "op-ack-new",
            "DeleteVm",
            "vm-ack-new",
            42,
            "Succeeded",
        )
        .await;

        let observed = ObservedStateRepository::new(pool.clone());
        for vm_id in ["vm-ack-tomb", "vm-ack-new"] {
            observed
                .acknowledge_vm_generation(
                    &ResourceId::new(vm_id.to_string()).expect("vm id"),
                    Generation::new(99),
                    1_000,
                    None,
                )
                .await
                .expect("ack on a tombstone is an accepted no-op");
        }

        let (status, generation): (String, i64) = sqlx::query_as(
            "SELECT runtime_status, observed_generation \
             FROM vm_observed_state WHERE vm_id = 'vm-ack-tomb'",
        )
        .fetch_one(&pool)
        .await
        .expect("existing tombstone row");
        assert_eq!(status, "Deleted");
        assert_eq!(generation, 42, "the ack must not advance the tombstone");

        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM vm_observed_state WHERE vm_id = 'vm-ack-new'")
                .fetch_one(&pool)
                .await
                .expect("count observed rows");
        assert_eq!(count, 0, "the ack must not create a tombstone row");
    }

    // ------------------------------------------------------------------
    // #959 PR 3: supervised legacy-copy lane
    // ------------------------------------------------------------------

    /// Seed a node plus the inventory facts the copy eligibility predicate
    /// reads (`authority_mode` and the PR 2 replay capability).
    async fn seed_copy_node(
        pool: &StorePool,
        node_id: &str,
        authority_mode: &str,
        replay_capable: bool,
    ) {
        sqlx::query(
            "INSERT OR IGNORE INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)",
        )
        .bind(node_id)
        .bind(format!("host-{node_id}"))
        .bind(format!("Node {node_id}"))
        .execute(pool)
        .await
        .expect("ensure copy node");
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, last_reported_at, \
              authority_mode, legacy_copy_replay_v1) \
             VALUES (?, 'x86_64', 8, 8589934592, \
              strftime('%Y-%m-%dT%H:%M:%SZ','now'), ?, ?) \
             ON CONFLICT(node_id) DO UPDATE SET \
              authority_mode = excluded.authority_mode, \
              legacy_copy_replay_v1 = excluded.legacy_copy_replay_v1",
        )
        .bind(node_id)
        .bind(authority_mode)
        .bind(i64::from(replay_capable))
        .execute(pool)
        .await
        .expect("upsert copy node inventory");
    }

    async fn mark_node_legacy_copy_capable(pool: &StorePool, node_id: &str) {
        seed_copy_node(pool, node_id, "legacy", true).await;
    }

    async fn seed_copy_op(
        pool: &StorePool,
        node_id: &str,
        volume_id: &str,
        operation_id: &str,
        operation_type: &str,
        requested_at: &str,
    ) {
        seed_copy_node(pool, node_id, "legacy", true).await;
        seed_volume(pool, volume_id, node_id).await;
        seed_accepted_op(
            pool,
            operation_id,
            "Volume",
            volume_id,
            operation_type,
            requested_at,
        )
        .await;
    }

    fn supervised_orchestrator(
        pool: &StorePool,
        socket_pattern: &str,
        config: LegacyCopyConfig,
    ) -> Orchestrator {
        test_orchestrator(pool, socket_pattern).with_legacy_copy_config(config)
    }

    fn copy_config(
        max_concurrent: u32,
        max_concurrent_per_node: u32,
        max_queued: u32,
    ) -> LegacyCopyConfig {
        LegacyCopyConfig {
            max_concurrent,
            max_concurrent_per_node,
            max_queued,
            queue_timeout_seconds: 3600,
            timeout_base_seconds: 300,
            timeout_seconds_per_gib: 120,
            timeout_max_seconds: 604_800,
        }
    }

    /// Wait until at least one supervised copy task has posted a result. The
    /// tick owns outcome application, so the test then calls `tick` once to
    /// drain it. Bounded so a lost result fails instead of hanging the suite.
    async fn wait_for_supervised_outcome(orchestrator: &Orchestrator) {
        wait_for_supervised_outcomes(orchestrator, 1).await;
    }

    async fn wait_for_supervised_outcomes(orchestrator: &Orchestrator, expected: usize) {
        for _ in 0..400 {
            let ready = {
                let registry = orchestrator
                    .legacy_copy_registry
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                registry.outcomes_rx.len() >= expected
            };
            if ready {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("supervised legacy copy posted fewer than {expected} results within 2 s");
    }

    fn copy_claim_row(
        operation_id: &str,
        operation_type: &str,
        node_id: &str,
    ) -> AcceptedOperationRow {
        let mut row = claimed_lifecycle_row(operation_id, operation_type, "vol-959", 1);
        row.resource_kind = "Volume".to_string();
        row.resource_id = "vol-959".to_string();
        row.node_id = Some(node_id.to_string());
        row
    }

    async fn dispatch_attempts(pool: &StorePool, operation_id: &str) -> i64 {
        sqlx::query_scalar("SELECT dispatch_attempts FROM operations WHERE operation_id = ?")
            .bind(operation_id)
            .fetch_one(pool)
            .await
            .expect("read dispatch_attempts")
    }

    /// Eligibility is decided from the node's authority + advertised
    /// capability, only for the three copy types. Everything else keeps the
    /// inline/journal path.
    #[tokio::test]
    async fn only_eligible_legacy_copies_are_offloaded() {
        let pool = create_test_pool().await;
        seed_copy_node(&pool, "node-legacy", "legacy", true).await;
        seed_copy_node(&pool, "node-core", "core", true).await;
        seed_copy_node(&pool, "node-no-cap", "legacy", false).await;

        let rows = vec![
            copy_claim_row("op-legacy-snap", "SnapshotVolume", "node-legacy"),
            copy_claim_row("op-legacy-restore", "RestoreVolume", "node-legacy"),
            copy_claim_row("op-core-snap", "SnapshotVolume", "node-core"),
            copy_claim_row("op-no-cap-clone", "CloneVolume", "node-no-cap"),
            copy_claim_row(
                "op-legacy-delete-snapshot",
                "DeleteVolumeSnapshot",
                "node-legacy",
            ),
        ];
        let orchestrator = test_orchestrator(&pool, "/tmp/unused-{node_id}.sock");
        let eligible = orchestrator.legacy_copy_operation_ids(&rows).await;

        assert!(eligible.contains("op-legacy-snap"));
        assert!(eligible.contains("op-legacy-restore"));
        assert!(!eligible.contains("op-core-snap"));
        assert!(!eligible.contains("op-no-cap-clone"));
        assert!(
            !eligible.contains("op-legacy-delete-snapshot"),
            "DeleteVolumeSnapshot is not a supervised copy"
        );
    }

    /// A copy whose RPC outlives the tick must not delay the tick or the
    /// dispatch of another node's copy.
    #[tokio::test]
    async fn slow_legacy_copy_does_not_block_the_tick_or_other_nodes() {
        let pool = create_test_pool().await;
        seed_copy_op(
            &pool,
            "node-slow",
            "vol-slow",
            "op-slow",
            "SnapshotVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        seed_copy_op(
            &pool,
            "node-fast",
            "vol-fast",
            "op-fast",
            "SnapshotVolume",
            "2026-01-01T00:00:01Z",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let slow_agent = MockLifecycleAgent {
            snapshot_delay: Some(Duration::from_secs(30)),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-slow", slow_agent);
        let fast_agent = MockLifecycleAgent::default();
        spawn_mock_lifecycle_agent(&pattern, "node-fast", fast_agent.clone());

        let orchestrator = supervised_orchestrator(&pool, &pattern, copy_config(4, 1, 8));

        let started = Instant::now();
        orchestrator.tick().await.expect("tick 1");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "tick must not await the slow copy: {:?}",
            started.elapsed()
        );

        // The fast node's copy must converge while the slow one is still held
        // by the agent. Outcome application is tick-owned, so wait for the
        // result and drain it on the next tick.
        wait_for_supervised_outcome(&orchestrator).await;
        orchestrator.tick().await.expect("tick 2");
        let (fast_status, _, _, _, _, fast_completed) = op_row(&pool, "op-fast").await;
        assert_eq!(fast_status, "Succeeded");
        assert!(fast_completed.is_some());
        let (slow_status, _, _, _, _, slow_completed) = op_row(&pool, "op-slow").await;
        assert_eq!(
            slow_status, "Running",
            "the in-flight copy stays owned by the lane"
        );
        assert!(slow_completed.is_none());
        assert_eq!(fast_agent.snapshot_calls.lock().unwrap().len(), 1);

        orchestrator.shutdown_legacy_copy_lane();
    }

    /// A full queue defers the claimed row without recording a dispatch
    /// attempt and without consuming the retry budget.
    #[tokio::test]
    async fn bounded_queue_defers_without_recording_a_dispatch_attempt() {
        let pool = create_test_pool().await;
        seed_copy_op(
            &pool,
            "node-q",
            "vol-q",
            "op-q1",
            "SnapshotVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        // The volumes are already seeded; add the other two operations on the
        // same volume/node with distinct accept order.
        seed_accepted_op(
            &pool,
            "op-q2",
            "Volume",
            "vol-q",
            "SnapshotVolume",
            "2026-01-01T00:00:01Z",
        )
        .await;
        seed_accepted_op(
            &pool,
            "op-q3",
            "Volume",
            "vol-q",
            "SnapshotVolume",
            "2026-01-01T00:00:02Z",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_delay: Some(Duration::from_secs(30)),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-q", agent);

        // One running slot on the only node, one queued slot, so the third
        // claimed row is deferred for lack of queue capacity.
        let orchestrator = supervised_orchestrator(&pool, &pattern, copy_config(4, 1, 1));
        orchestrator.tick().await.expect("tick 1");

        let (running, queued) = {
            let registry = orchestrator
                .legacy_copy_registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (registry.running.len(), registry.queued.len())
        };
        assert_eq!(running, 1, "one copy started");
        assert_eq!(queued, 1, "one copy waits in the bounded queue");

        let (deferred_status, _, _, deferred_retry, _, _) = op_row(&pool, "op-q3").await;
        assert_eq!(deferred_status, "RetryPending");
        assert_eq!(deferred_retry, 0, "queue deferral preserves retry_count");
        assert_eq!(
            dispatch_attempts(&pool, "op-q3").await,
            0,
            "a deferred copy records no dispatch attempt"
        );
        assert_eq!(
            dispatch_attempts(&pool, "op-q2").await,
            0,
            "a queued copy records no dispatch attempt either"
        );

        orchestrator.shutdown_legacy_copy_lane();
    }

    /// A result whose attempt no longer matches the running entry is a stale
    /// duplicate: it is dropped and cannot write lifecycle state.
    #[tokio::test]
    async fn stale_copy_result_is_dropped() {
        let pool = create_test_pool().await;
        seed_copy_op(
            &pool,
            "node-stale",
            "vol-stale",
            "op-stale",
            "SnapshotVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        sqlx::query("UPDATE operations SET status = 'Running' WHERE operation_id = 'op-stale'")
            .execute(&pool)
            .await
            .expect("claim the row");
        let orchestrator = test_orchestrator(&pool, "/tmp/unused-{node_id}.sock");
        {
            let mut registry = orchestrator
                .legacy_copy_registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            registry.running.insert(
                "op-stale".to_string(),
                RunningCopy {
                    attempt_id: 7,
                    row: copy_claim_row("op-stale", "SnapshotVolume", "node-stale"),
                    node_id: "node-stale".to_string(),
                    started_at: Instant::now(),
                    last_heartbeat: Instant::now(),
                    join: tokio::spawn(async {}),
                },
            );
        }

        let outcome = CopyOutcome {
            operation_id: "op-stale".to_string(),
            attempt_id: 8,
            row: copy_claim_row("op-stale", "SnapshotVolume", "node-stale"),
            node_id: "node-stale".to_string(),
            outcome: Ok(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: "op-stale".to_string(),
                    status: chv_common::ACK_STATUS_OK.to_string(),
                    node_observed_generation: "1".to_string(),
                    error_code: String::new(),
                    human_summary: "stale success".to_string(),
                    receiver_url: String::new(),
                }),
            }),
            send_started: true,
        };
        orchestrator
            .apply_legacy_copy_outcome(outcome)
            .await
            .unwrap_or_else(|boxed| {
                let (_, error) = *boxed;
                panic!("a stale result is a no-op: {error}");
            });

        let (status, _, _, _, _, completed_at) = op_row(&pool, "op-stale").await;
        assert_eq!(status, "Running", "the stale result wrote no terminal row");
        assert!(completed_at.is_none());
        let registry = orchestrator
            .legacy_copy_registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(
            registry.running.get("op-stale").map(|copy| copy.attempt_id),
            Some(7),
            "the live attempt remains registered"
        );
    }

    /// One failed lifecycle write must not drop the rest of the batch or the
    /// failing outcome. Completed siblings apply, the failing entry stays
    /// registered and is retried on a later tick, and then succeeds once the
    /// injected store failure is removed.
    #[tokio::test]
    async fn outcome_application_failure_does_not_drop_the_batch() {
        let pool = create_test_pool().await;
        for index in 1..=3 {
            seed_copy_op(
                &pool,
                &format!("node-apply-{index}"),
                &format!("vol-apply-{index}"),
                &format!("op-apply-{index}"),
                "SnapshotVolume",
                &format!("2026-01-01T00:00:0{index}Z"),
            )
            .await;
        }

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        for index in 1..=3 {
            spawn_mock_lifecycle_agent(
                &pattern,
                &format!("node-apply-{index}"),
                MockLifecycleAgent::default(),
            );
        }
        let orchestrator = supervised_orchestrator(&pool, &pattern, copy_config(4, 1, 8));
        orchestrator.tick().await.expect("start the copies");
        wait_for_supervised_outcomes(&orchestrator, 3).await;

        // Abort only the terminal update for one operation, leaving the other
        // two applicable in the same batch.
        sqlx::query(
            "CREATE TRIGGER fail_legacy_copy_outcome_apply \
             BEFORE UPDATE ON operations \
             WHEN NEW.operation_id = 'op-apply-2' \
              AND NEW.status IN ('Succeeded', 'Failed') \
             BEGIN SELECT RAISE(ABORT, 'injected legacy-copy outcome failure'); END",
        )
        .execute(&pool)
        .await
        .expect("install failure trigger");

        orchestrator.tick().await.expect("apply the batch");

        for index in [1, 3] {
            let (status, _, _, _, _, completed_at) =
                op_row(&pool, &format!("op-apply-{index}")).await;
            assert_eq!(status, "Succeeded", "op-apply-{index}");
            assert!(completed_at.is_some(), "op-apply-{index}");
        }
        let (status, _, _, retry_count, _, completed_at) = op_row(&pool, "op-apply-2").await;
        assert_eq!(status, "Running", "the failing outcome stays unapplied");
        assert_eq!(retry_count, 0);
        assert!(completed_at.is_none());
        {
            let registry = orchestrator
                .legacy_copy_registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            assert!(
                registry.running.contains_key("op-apply-2"),
                "the failing entry keeps its lane slot and heartbeat protection"
            );
            assert_eq!(registry.retry_outcomes.len(), 1);
            assert_eq!(registry.retry_outcomes[0].operation_id, "op-apply-2");
        }

        sqlx::query("DROP TRIGGER fail_legacy_copy_outcome_apply")
            .execute(&pool)
            .await
            .expect("remove failure trigger");
        orchestrator.tick().await.expect("retry the failed outcome");
        let (status, _, _, _, _, completed_at) = op_row(&pool, "op-apply-2").await;
        assert_eq!(status, "Succeeded");
        assert!(completed_at.is_some());
        let registry = orchestrator
            .legacy_copy_registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(registry.running.is_empty());
        assert!(registry.retry_outcomes.is_empty());
    }

    /// A task that exits without sending an outcome (a panic) must not keep
    /// its slot protected forever. The entry is released, the row is
    /// re-scheduled non-terminally with its retry budget and marker intact,
    /// and shutdown-aborted tasks take no lifecycle write at all.
    #[tokio::test]
    async fn panicked_copy_task_frees_the_lane_and_observes() {
        let pool = create_test_pool().await;
        seed_copy_op(
            &pool,
            "node-panic",
            "vol-panic",
            "op-panic",
            "SnapshotVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        seed_snapshot_intent(&pool, "vol-panic", "snap-panic", "op-panic").await;
        sqlx::query("UPDATE operations SET status = 'Running' WHERE operation_id = 'op-panic'")
            .execute(&pool)
            .await
            .expect("claim the row");
        let orchestrator = test_orchestrator(&pool, "/tmp/unused-{node_id}.sock");

        let join = tokio::spawn(async {});
        while !join.is_finished() {
            tokio::task::yield_now().await;
        }
        let mut row = copy_claim_row("op-panic", "SnapshotVolume", "node-panic");
        row.resource_id = "vol-panic".to_string();
        {
            let mut registry = orchestrator
                .legacy_copy_registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            registry.running.insert(
                "op-panic".to_string(),
                RunningCopy {
                    attempt_id: 9,
                    row: row.clone(),
                    node_id: "node-panic".to_string(),
                    started_at: Instant::now(),
                    last_heartbeat: Instant::now(),
                    join,
                },
            );
        }

        orchestrator.tick().await.expect("sweep the abandoned task");

        let (status, error_code, _, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-panic").await;
        assert_eq!(status, "RetryPending");
        assert_eq!(
            retry_count, 0,
            "an abandoned task preserves the retry budget"
        );
        assert!(next_retry_at.is_some());
        assert!(completed_at.is_none());
        assert_ne!(error_code.as_deref(), Some("DISPATCH_FAILED"));
        assert_snapshot_intent(&pool, "vol-panic", Some("create")).await;
        {
            let registry = orchestrator
                .legacy_copy_registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            assert!(registry.running.is_empty(), "the lane slot is released");
        }

        // Shutdown-aborted tasks are not converted: the registry entry is
        // dropped without any lifecycle write and the sweep is a no-op.
        seed_copy_op(
            &pool,
            "node-panic-shutdown",
            "vol-panic-shutdown",
            "op-panic-shutdown",
            "SnapshotVolume",
            "2026-01-01T00:00:01Z",
        )
        .await;
        seed_snapshot_intent(
            &pool,
            "vol-panic-shutdown",
            "snap-panic-shutdown",
            "op-panic-shutdown",
        )
        .await;
        sqlx::query(
            "UPDATE operations SET status = 'Running' WHERE operation_id = 'op-panic-shutdown'",
        )
        .execute(&pool)
        .await
        .expect("claim the shutdown row");
        let mut shutdown_row =
            copy_claim_row("op-panic-shutdown", "SnapshotVolume", "node-panic-shutdown");
        shutdown_row.resource_id = "vol-panic-shutdown".to_string();
        {
            let mut registry = orchestrator
                .legacy_copy_registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            registry.running.insert(
                "op-panic-shutdown".to_string(),
                RunningCopy {
                    attempt_id: 10,
                    row: shutdown_row,
                    node_id: "node-panic-shutdown".to_string(),
                    started_at: Instant::now(),
                    last_heartbeat: Instant::now(),
                    join: tokio::spawn(async {
                        tokio::time::sleep(Duration::from_secs(3600)).await;
                    }),
                },
            );
        }
        orchestrator.shutdown_legacy_copy_lane();
        orchestrator.reap_abandoned_legacy_copy_tasks().await;
        let (status, _, _, retry_count, _, completed_at) = op_row(&pool, "op-panic-shutdown").await;
        assert_eq!(status, "Running", "shutdown writes no lifecycle state");
        assert_eq!(retry_count, 0);
        assert!(completed_at.is_none());
        assert_snapshot_intent(&pool, "vol-panic-shutdown", Some("create")).await;
    }

    /// The reaper must not reclaim a live, registry-owned copy even when its
    /// row looks old; once the registry no longer owns it (crash/restart), the
    /// ordinary 600 s copy grace reclaims it.
    #[tokio::test]
    async fn live_copy_is_not_reaped_and_orphan_is_reclaimed_after_grace() {
        let pool = create_test_pool().await;
        seed_copy_op(
            &pool,
            "node-reap",
            "vol-reap",
            "op-reap",
            "SnapshotVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_delay: Some(Duration::from_secs(30)),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-reap", agent);
        let orchestrator = supervised_orchestrator(&pool, &pattern, copy_config(4, 1, 8));
        orchestrator.tick().await.expect("start the live copy");

        sqlx::query(
            "UPDATE operations SET updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now','-700 seconds') \
             WHERE operation_id = 'op-reap'",
        )
        .execute(&pool)
        .await
        .expect("age the live operation row");
        assert_eq!(
            orchestrator.reap_stuck_operations().await.expect("reap"),
            0,
            "a registry-owned copy is never reaped"
        );
        let (status, _, _, _, _, _) = op_row(&pool, "op-reap").await;
        assert_eq!(status, "Running");

        // Model a process restart/orphan: the in-memory registry is gone but
        // the row is still `Running` and old. The existing 600 s grace now
        // applies.
        orchestrator.shutdown_legacy_copy_lane();
        assert_eq!(
            orchestrator.reap_stuck_operations().await.expect("reap"),
            1,
            "an orphaned copy is reclaimed after the grace"
        );
        let (status, _, _, _, _, _) = op_row(&pool, "op-reap").await;
        assert_eq!(status, "Accepted");
    }

    /// A legacy restore that reports `in_progress` is observed indefinitely:
    /// `retry_count` never advances, the marker is retained, and the row never
    /// becomes a terminal DISPATCH_FAILED.
    #[tokio::test]
    async fn restore_observation_never_exhausts_the_retry_budget() {
        let pool = create_test_pool().await;
        seed_volume_snapshot_family_op(
            &pool,
            "node-restore",
            "vol-restore",
            "op-restore",
            "RestoreVolume",
            "restore",
            1,
        )
        .await;
        mark_node_legacy_copy_capable(&pool, "node-restore").await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent::default();
        agent.set_ack("restore_volume", "in_progress", "", "restoring");
        spawn_mock_lifecycle_agent(&pattern, "node-restore", agent);
        let orchestrator = supervised_orchestrator(&pool, &pattern, copy_config(4, 1, 8));

        for round in 0..3 {
            if round > 0 {
                backdate_next_retry_at(&pool, "op-restore").await;
            }
            orchestrator.tick().await.expect("start/retry the restore");
            wait_for_supervised_outcome(&orchestrator).await;
            orchestrator.tick().await.expect("apply the observation");

            let (status, error_code, _, retry_count, next_retry_at, completed_at) =
                op_row(&pool, "op-restore").await;
            assert_eq!(status, "RetryPending", "round {round}");
            assert_eq!(retry_count, 0, "observation preserves retry_count");
            assert!(next_retry_at.is_some());
            assert!(completed_at.is_none());
            assert_ne!(error_code.as_deref(), Some("DISPATCH_FAILED"));
            assert_snapshot_intent(&pool, "vol-restore", Some("restore")).await;
        }
        assert_eq!(
            dispatch_attempts(&pool, "op-restore").await,
            3,
            "each observation is a real replays-fenced dispatch"
        );
    }

    /// A post-send timeout means the copy may be live. It must be observed,
    /// never terminalised as DISPATCH_FAILED, and must not consume retries.
    #[tokio::test]
    async fn post_send_timeout_never_terminalises_a_legacy_copy() {
        let pool = create_test_pool().await;
        seed_copy_op(
            &pool,
            "node-timeout",
            "vol-timeout",
            "op-timeout",
            "SnapshotVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_delay: Some(Duration::from_secs(30)),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-timeout", agent);
        let orchestrator = supervised_orchestrator(
            &pool,
            &pattern,
            LegacyCopyConfig {
                timeout_base_seconds: 1,
                timeout_seconds_per_gib: 0,
                timeout_max_seconds: 1,
                ..copy_config(4, 1, 8)
            },
        );
        orchestrator.tick().await.expect("start the copy");
        wait_for_supervised_outcome(&orchestrator).await;
        orchestrator.tick().await.expect("apply the timeout");

        let (status, error_code, _, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-timeout").await;
        assert_eq!(status, "RetryPending");
        assert_ne!(error_code.as_deref(), Some("DISPATCH_FAILED"));
        assert_eq!(
            retry_count, 0,
            "a post-send timeout is not a dispatch failure"
        );
        assert!(next_retry_at.is_some());
        assert!(completed_at.is_none());
        assert_eq!(
            dispatch_attempts(&pool, "op-timeout").await,
            1,
            "the attempt was recorded immediately before the send"
        );
    }

    /// A core-managed restore is ineligible for the lane and keeps the
    /// existing terminal UNIMPLEMENTED fast-fail.
    #[tokio::test]
    async fn core_managed_restore_stays_terminal_unimplemented() {
        let pool = create_test_pool().await;
        seed_volume_snapshot_family_op(
            &pool,
            "node-core-restore",
            "vol-core-restore",
            "op-core-restore",
            "RestoreVolume",
            "restore",
            1,
        )
        .await;
        seed_copy_node(&pool, "node-core-restore", "core", true).await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        // The mock's historical restore posture is UNIMPLEMENTED.
        spawn_mock_lifecycle_agent(&pattern, "node-core-restore", MockLifecycleAgent::default());
        let orchestrator = supervised_orchestrator(&pool, &pattern, copy_config(4, 1, 8));
        orchestrator
            .tick()
            .await
            .expect("dispatch the restore inline");

        let (status, error_code, _, retry_count, next_retry_at, completed_at) =
            op_row(&pool, "op-core-restore").await;
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("UNSUPPORTED_BY_AGENT"));
        assert_eq!(retry_count, 0);
        assert!(next_retry_at.is_none());
        assert!(completed_at.is_some());
        let registry = orchestrator
            .legacy_copy_registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(registry.running.is_empty());
        assert!(registry.queued.is_empty());
    }

    /// The #979 clone disposition still applies to a supervised refusal: the
    /// single recorded dispatch may discard the unmaterialized target.
    #[tokio::test]
    async fn supervised_clone_refusal_keeps_the_clone_disposition() {
        let pool = create_test_pool().await;
        seed_clone_refusal_op(
            &pool,
            "node-959-clone",
            "vol-959-clone-src",
            "vol-959-clone-dst",
            "op-959-clone",
        )
        .await;
        mark_node_legacy_copy_capable(&pool, "node-959-clone").await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent::default();
        agent.set_ack(
            "clone_volume",
            "failed",
            "CLONE_CAPACITY",
            "not enough capacity",
        );
        spawn_mock_lifecycle_agent(&pattern, "node-959-clone", agent);
        let orchestrator = supervised_orchestrator(&pool, &pattern, copy_config(4, 1, 8));
        orchestrator.tick().await.expect("start the clone");
        wait_for_supervised_outcome(&orchestrator).await;
        orchestrator.tick().await.expect("apply the refusal");

        let (status, error_code, _, retry_count, _, _) = op_row(&pool, "op-959-clone").await;
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("CLONE_CAPACITY"));
        assert_eq!(retry_count, 0);
        assert_eq!(
            dispatch_attempts(&pool, "op-959-clone").await,
            1,
            "the first-dispatch proof is the attempt count"
        );
        assert_eq!(
            clone_target_row_counts(&pool, "vol-959-clone-dst").await,
            (0, 0),
            "a first-dispatch refusal discards the unmaterialized target"
        );
    }

    /// Shutdown cancels queued copies without sending them and aborts running
    /// tasks without any lifecycle write. The claimed rows recover through the
    /// orphan reaper path.
    #[tokio::test]
    async fn shutdown_cancels_copies_without_terminal_writes() {
        let pool = create_test_pool().await;
        seed_copy_op(
            &pool,
            "node-shutdown",
            "vol-shutdown",
            "op-shutdown-1",
            "SnapshotVolume",
            "2026-01-01T00:00:00Z",
        )
        .await;
        seed_accepted_op(
            &pool,
            "op-shutdown-2",
            "Volume",
            "vol-shutdown",
            "SnapshotVolume",
            "2026-01-01T00:00:01Z",
        )
        .await;

        let dir = tempfile::tempdir().unwrap();
        let pattern = dir
            .path()
            .join("agent-{node_id}.sock")
            .to_str()
            .unwrap()
            .to_string();
        let agent = MockLifecycleAgent {
            snapshot_delay: Some(Duration::from_secs(30)),
            ..MockLifecycleAgent::default()
        };
        spawn_mock_lifecycle_agent(&pattern, "node-shutdown", agent);
        let orchestrator = supervised_orchestrator(&pool, &pattern, copy_config(4, 1, 8));
        orchestrator.tick().await.expect("admit the copies");
        {
            let registry = orchestrator
                .legacy_copy_registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            assert_eq!(registry.running.len(), 1);
            assert_eq!(registry.queued.len(), 1);
        }

        orchestrator.shutdown_legacy_copy_lane();
        {
            let registry = orchestrator
                .legacy_copy_registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            assert!(registry.running.is_empty(), "running tasks are aborted");
            assert!(
                registry.queued.is_empty(),
                "queued copies are dropped unsent"
            );
        }

        for op_id in ["op-shutdown-1", "op-shutdown-2"] {
            let (status, error_code, _, retry_count, _, completed_at) = op_row(&pool, op_id).await;
            assert_eq!(
                status, "Running",
                "{op_id}: shutdown writes no lifecycle transition"
            );
            assert!(completed_at.is_none());
            assert_eq!(retry_count, 0);
            assert!(error_code.is_none());
        }
        assert_eq!(dispatch_attempts(&pool, "op-shutdown-2").await, 0);
    }

    /// The supervised deadline is derived from the claimed target capacity,
    /// not a flat administrative timeout.
    #[tokio::test]
    async fn copy_deadline_uses_the_target_capacity() {
        const GIB: i64 = 1024 * 1024 * 1024;
        let pool = create_test_pool().await;
        let orchestrator = test_orchestrator(&pool, "/tmp/unused-{node_id}.sock");

        let mut row = copy_claim_row("op-deadline", "SnapshotVolume", "node-deadline");
        row.volume_capacity_bytes = Some(10 * GIB);
        assert_eq!(
            orchestrator.legacy_copy_deadline(&row),
            Duration::from_secs(300 + 10 * 120),
            "10 GiB uses ten per-GiB units plus the base"
        );
        row.volume_capacity_bytes = Some(1);
        assert_eq!(
            orchestrator.legacy_copy_deadline(&row),
            Duration::from_secs(300 + 120),
            "a partial GiB rounds up"
        );
        row.volume_capacity_bytes = None;
        assert_eq!(
            orchestrator.legacy_copy_deadline(&row),
            Duration::from_secs(604_800),
            "unknown size uses the ceiling, never the base"
        );
    }
}
