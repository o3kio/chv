use crate::audit_outbox::{enqueue_adopted_row, AuditOutboxInsert};
use crate::generation::allocate_generation;
use crate::{StoreError, StorePool};
use chv_controlplane_types::domain::{
    Generation, OperationId, OperationStatus, ResourceId, ResourceKind,
};
use sqlx::SqliteConnection;

/// The exact `volume_desired_state.snapshot_op` literal a volume
/// snapshot-family operation owns.
///
/// The in-flight marker is not a per-volume boolean: each operation type
/// writes its own literal, and a terminal operation may clear only that
/// literal. `None` means the operation type never owns a marker (every
/// other operation is a no-op here).
pub fn snapshot_op_for_operation_type(operation_type: &str) -> Option<&'static str> {
    match operation_type {
        "SnapshotVolume" => Some("create"),
        "RestoreVolume" => Some("restore"),
        "DeleteVolumeSnapshot" => Some("delete"),
        _ => None,
    }
}

/// Recover the snapshot name an operation owns from its
/// `operations.correlation_id`.
///
/// The accept path writes the bare request name into `correlation_id` (the
/// `snapshot_name=<name>` form is the idempotency discriminator), and the
/// dispatch sends that value verbatim. A legacy/hand-crafted row may carry the
/// documented prefixed form, so strip it when present; everything else is the
/// bare name. An absent/empty value is `None` and the caller fails closed: it
/// must not clear a marker it cannot prove it owns.
pub fn snapshot_name_from_correlation(correlation_id: Option<&str>) -> Option<&str> {
    let value = correlation_id.map(str::trim)?;
    let value = value.strip_prefix("snapshot_name=").unwrap_or(value).trim();
    if value.is_empty() {
        return None;
    }
    Some(value)
}

/// #1036: the Core runtime's typed code for "the create materialised the VMM
/// and its attached storage, but the subsequent boot did not execute".
///
/// The runtime deliberately retains the VMM and open volume sessions so a
/// later delete can drain them. The control plane must therefore NOT treat the
/// create's `Pending`, unobserved boot volume as never materialised: releasing
/// it would detach storage the agent still has open (and may re-project after
/// a restart), leaving CP and agent disagreeing.
pub const BOOT_DID_NOT_EXECUTE_ERROR_CODE: &str = "BOOT_DID_NOT_EXECUTE";

/// #1036: may a failed create release its optimistic boot volumes?
///
/// Only a failure that proves no storage was materialised may. A
/// `BOOT_DID_NOT_EXECUTE` failure is explicitly post-materialisation, so it is
/// excluded along with every other code that did not come from the
/// never-materialised create-failure class. Callers keep the operation and VM
/// rows; the retained volume is drained by the later `DeleteVm`.
fn create_may_release_boot_volumes(error_code: Option<&str>) -> bool {
    error_code != Some(BOOT_DID_NOT_EXECUTE_ERROR_CODE)
}

/// Clear one operation's exact in-flight volume-snapshot marker.
///
/// Four predicates make this safe to invoke from a late terminal path:
/// `snapshot_op` must still be the literal the operation owns (so a newer
/// snapshot-family operation's marker is never erased), `snapshot_name`
/// must equal the name this operation carried (so a legacy or replayed
/// row with a different name cannot be cleared),
/// `snapshot_operation_id` must still be the operation that wrote the
/// marker (#993/#996: identity, not the mutable `desired_generation`, so a
/// sibling attach/resize generation bump cannot strand it and an earlier
/// operation cannot erase a newer same-literal/same-name owner's marker),
/// and a `NULL`/unknown owner deliberately matches nothing (a pre-0095
/// marker is retained for explicit operator repair rather than risking an
/// unknown owner's marker). All three marker columns are cleared together.
pub(crate) const CLEAR_VOLUME_SNAPSHOT_INTENT_SQL: &str = r#"
UPDATE volume_desired_state
SET snapshot_op = NULL,
    snapshot_name = NULL,
    snapshot_operation_id = NULL
WHERE volume_id = $1
  AND snapshot_op = $2
  AND snapshot_operation_id = $3
  AND snapshot_name = $4
"#;

/// How a terminal status write is fenced against concurrent writers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalStatusGuard {
    /// Only a non-terminal row transitions (the guarded
    /// `COMPLETE_OPERATION_IF_ACTIVE_SQL` update); a concurrent terminal
    /// outcome is never overwritten.
    ActiveOnly,
    /// The plain terminal update contract (`UPDATE_OPERATION_STATUS_SQL`):
    /// the caller owns the transition.
    Unconditional,
}

/// What happened to the operation's own volume snapshot marker during an
/// atomic terminal transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotIntentClear {
    /// The operation type never owns a `volume_desired_state.snapshot_op`
    /// literal, so there was nothing to clear.
    NotOwned,
    /// The terminal status write matched no active row (another writer already
    /// terminalised it), so this call did not touch the marker at all.
    StatusNotApplied,
    /// Fail-closed: the operation carries no snapshot name it can prove it
    /// owns, so no clear was attempted and any marker is retained.
    MissingSnapshotName,
    /// The ownership-CAS clear removed the marker.
    Cleared,
    /// The CAS matched no row: another literal, another owner (including a
    /// legacy `NULL` owner), or another same-owner name owns the marker, so it
    /// was deliberately left in place.
    NotMatched,
}

/// Result of an atomic terminal status write plus snapshot-marker clear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalCompletion {
    /// Whether the caller's status transition matched a row.
    pub status_applied: bool,
    /// What happened to the operation's own snapshot marker.
    pub snapshot_intent: SnapshotIntentClear,
}

/// Result of terminalising a failed `CreateVm` and releasing the boot
/// volumes that provably never materialised (#1005).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CreateVmFailureCompletion {
    /// Whether this call won the guarded terminal transition.
    pub status_applied: bool,
    /// How many never-materialised volume attachments this call detached.
    pub detached_volumes: u64,
}

/// #988 round 2: a retryable dispatch failure moves an active row straight to
/// `RetryPending` in one durable write.
///
/// There is deliberately no intermediate terminal `Failed/AGENT_REJECTED`
/// row: a crash between that write and [`Self::mark_for_retry`] would strand a
/// terminal row that the orchestrator never claims again (its claim predicates
/// only select `Accepted`/`RetryPending`), leaving the snapshot marker set
/// forever. The predicate permits the same source states the retry contract
/// always allowed, including a legacy stranded `Failed/AGENT_REJECTED` row;
/// only `Failed/NODE_REMOVED` stays terminal.
const MARK_DISPATCH_FAILURE_FOR_RETRY_SQL: &str = r#"
UPDATE operations SET
    status = 'RetryPending',
    retry_count = $2,
    next_retry_at = $3,
    error_code = $4,
    error_message = $5,
    updated_by = 'orchestrator',
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $6 / 1000.0, 'unixepoch')
WHERE operation_id = $1
  AND (
      status IN ('Accepted', 'Running', 'RetryPending')
      OR (status = 'Failed' AND COALESCE(error_code, '') != 'NODE_REMOVED')
  )
"#;

const INSERT_OPERATION_SQL: &str = r#"
INSERT INTO operations (
    operation_id,
    idempotency_key,
    resource_kind,
    resource_id,
    operation_type,
    status,
    requested_by,
    updated_by,
    desired_generation,
    observed_generation,
    correlation_id,
    requested_at,
    updated_at
)
SELECT
    $1,
    $2,
    $3,
    $4,
    $5,
    $6,
    $7,
    $8,
    $9,
    $10,
    $11,
    strftime('%Y-%m-%dT%H:%M:%SZ', $12 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $12 / 1000.0, 'unixepoch')
-- cluster-1.0 E02: `$13` is the operation's target node. When supplied,
-- the INSERT and the liveness check are one SQLite statement, so it is
-- atomic with the removal transaction: a tombstone that commits first
-- makes this statement produce zero rows, and an admission that commits
-- first is visible to the tombstone's in-flight reconciliation.
WHERE $13 IS NULL
   OR EXISTS (
       SELECT 1 FROM nodes
       WHERE node_id = $13 AND removed_at IS NULL
   )
ON CONFLICT (idempotency_key) DO NOTHING
"#;

const ACCEPT_OPERATION_SQL: &str = r#"
UPDATE operations
SET status = 'Accepted',
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $2 / 1000.0, 'unixepoch')
WHERE operation_id = $1
  -- An idempotent replay of a business-level failure may be re-accepted
  -- once the operator fixes the cause. A removal tombstone failure is
  -- different: the node is gone, so `NODE_REMOVED` must stay terminal.
  -- An already-accepted operation matches and still reports as accepted:
  -- cleanup completion keys on this bool, and an Accepted retry must stay
  -- true (#706 review). On the shared path this idempotent match rewrites
  -- only updated_at; the adopted path below pre-reads the status to avoid
  -- both that write and a fresh audit row.
  AND (
      status IN ('Pending', 'Accepted')
      OR (status = 'Failed' AND COALESCE(error_code, '') != 'NODE_REMOVED')
  )
"#;

const COMPLETE_OPERATION_IF_ACTIVE_SQL: &str = r#"
UPDATE operations
SET
    status = $2,
    error_code = $3,
    error_message = $4,
    observed_generation = $5,
    updated_by = $6,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $7 / 1000.0, 'unixepoch'),
    completed_at = CASE
        WHEN $2 IN ('Succeeded', 'Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict')
        THEN strftime('%Y-%m-%dT%H:%M:%SZ', $7 / 1000.0, 'unixepoch')
        ELSE completed_at
    END
WHERE operation_id = $1
  AND status IN ('Pending', 'Accepted', 'Running', 'RetryPending')
"#;

/// Cleanup operations (stop/delete of a VM retained on a tombstoned node)
/// complete in the control plane. If node removal terminalized the operation
/// as `Failed/NODE_REMOVED` after it was journaled, the cleanup supersedes
/// that outcome: the VM was confirmed stopped by removal, so the retained
/// record can now be finalized. A `Failed/INTENT_PERSISTENCE_FAILED` row is
/// likewise superseded only after a retry successfully persisted the intent.
/// The predicate is deliberately narrow to those two exact outcomes; every
/// other terminal state is still immutable.
const COMPLETE_CLEANUP_SUCCEEDED_SQL: &str = r#"
UPDATE operations
SET
    status = 'Succeeded',
    error_code = NULL,
    error_message = NULL,
    updated_by = $2,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $3 / 1000.0, 'unixepoch'),
    completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', $3 / 1000.0, 'unixepoch')
WHERE operation_id = $1
  AND (
      status IN ('Pending', 'Accepted', 'Running', 'RetryPending')
      -- Two failure outcomes are retry/supersede-safe: removal's terminal
      -- result (the guest was confirmed stopped) and a cleanup admission
      -- whose intent write failed (a later retry persisted it).
      OR (
          status = 'Failed'
          AND COALESCE(error_code, '') IN ('NODE_REMOVED', 'INTENT_PERSISTENCE_FAILED')
      )
  )
"#;

const SELECT_OPERATION_SQL: &str = r#"
SELECT
    operation_id,
    status,
    operation_type,
    resource_id
FROM operations
WHERE idempotency_key = $1
"#;

const UPDATE_OPERATION_STATUS_SQL: &str = r#"
UPDATE operations
SET
    status = $2,
    error_code = $3,
    error_message = $4,
    observed_generation = $5,
    updated_by = $6,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $7 / 1000.0, 'unixepoch'),
    completed_at = CASE
        WHEN $2 IN ('Succeeded', 'Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict')
        THEN strftime('%Y-%m-%dT%H:%M:%SZ', $7 / 1000.0, 'unixepoch')
        ELSE completed_at
    END
WHERE operation_id = $1
"#;

/// #792 review: the delete completion update is guarded to the exact
/// operation the orchestrator is completing — a `DeleteVm` for this VM that
/// is still non-terminal. The generic status update only keys on
/// `operation_id`, so a concurrent writer could terminalize (or replace) the
/// row between the read and this write; the guard makes the terminal write
/// and the volume detach conditional on actually winning that transition.
const COMPLETE_DELETE_VM_STATUS_SQL: &str = r#"
UPDATE operations
SET
    status = $3,
    error_code = $4,
    error_message = $5,
    observed_generation = $6,
    updated_by = $7,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $8 / 1000.0, 'unixepoch'),
    completed_at = CASE
        WHEN $3 IN ('Succeeded', 'Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict')
        THEN strftime('%Y-%m-%dT%H:%M:%SZ', $8 / 1000.0, 'unixepoch')
        ELSE completed_at
    END
WHERE operation_id = $1
  AND operation_type = 'DeleteVm'
  AND resource_id = $2
  -- A DeleteVm retained on a tombstoned node is finalized in the control
  -- plane after removal already confirmed the VM stopped. If the removal
  -- transaction terminalized it first, the cleanup supersedes that exact
  -- NODE_REMOVED outcome; a retry that finally persisted the intent
  -- supersedes only INTENT_PERSISTENCE_FAILED. Every other terminal state
  -- stays immutable.
  AND (
      status IN ('Pending', 'Accepted', 'Running', 'RetryPending')
      -- Removal's terminal result and a failed cleanup intent write are the
      -- only two failure outcomes a retried cleanup may supersede.
      OR (
          status = 'Failed'
          AND COALESCE(error_code, '') IN ('NODE_REMOVED', 'INTENT_PERSISTENCE_FAILED')
      )
  )
"#;

/// #1005: the guarded terminal write for a failed `CreateVm`. Guarded to the
/// exact operation, operation type, VM, and a non-terminal source status so
/// only the writer that actually wins the transition may release the boot
/// volumes. A concurrent terminal writer (another ack/poll, node removal)
/// leaves the rows untouched.
const COMPLETE_CREATE_VM_FAILED_STATUS_SQL: &str = r#"
UPDATE operations
SET
    status = $3,
    error_code = $4,
    error_message = $5,
    observed_generation = $6,
    updated_by = $7,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $8 / 1000.0, 'unixepoch'),
    completed_at = CASE
        WHEN $3 IN ('Succeeded', 'Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict')
        THEN strftime('%Y-%m-%dT%H:%M:%SZ', $8 / 1000.0, 'unixepoch')
        ELSE completed_at
    END
WHERE operation_id = $1
  AND operation_type = 'CreateVm'
  AND resource_id = $2
  AND status IN ('Pending', 'Accepted', 'Running', 'RetryPending')
"#;

/// #1015: the guarded correction write for a core-managed create whose
/// execution failed after the submit ack already terminalised it
/// `Succeeded`.
///
/// The guard is the exact operation plus this VM and the submit-acked
/// `Succeeded` source status: a replay (already `Failed`) matches no row and
/// releases nothing, and any non-`Succeeded` row is excluded, so an in-flight
/// row (the dispatcher's to settle) is never touched. Both the production
/// BFF literal (`CreateVm`) and the legacy journaled literal (`create`) are
/// accepted, matching the #969 selection predicate.
const COMPLETE_CREATE_EFFECT_FAILED_STATUS_SQL: &str = r#"
UPDATE operations
SET
    status = $3,
    error_code = $4,
    error_message = $5,
    -- Preserve the row's existing observation when the caller supplies none;
    -- the raw #969 correction never touched this column.
    observed_generation = COALESCE($6, observed_generation),
    updated_by = $7,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $8 / 1000.0, 'unixepoch'),
    completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', $8 / 1000.0, 'unixepoch')
WHERE operation_id = $1
  AND operation_type IN ('create', 'CreateVm')
  AND resource_id = $2
  AND status = 'Succeeded'
"#;

/// #792: a succeeded `DeleteVm` detaches (but never deletes) the volumes that
/// were attached to the VM. OpenStack/Cinder semantics: the instance
/// disappears, its attached volumes are detached and retained, and an
/// explicit `volume delete` remains the destructive action.
///
/// #972: the detach is an acceptance mint for each retained volume, not a
/// row-local `+ 1`. `complete_delete_vm_succeeded` reserves one generation
/// per attached volume from the durable sequence inside the delete
/// transaction, so the detach cannot land below a concurrent attach/delete
/// acceptance. The caller binds the reserved value.
const CLEAR_VOLUME_ATTACHMENT_SQL: &str = r#"
UPDATE volume_desired_state
SET
    attached_vm_id = NULL,
    -- The BFF prefers desired_status over runtime_status, so a retained
    -- volume must not keep displaying Attached after the VM is gone.
    desired_status = 'Detached',
    desired_generation = $2,
    updated_by = $3,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $4 / 1000.0, 'unixepoch')
WHERE volume_id = $1 AND attached_vm_id = $5
"#;

/// Volumes still attached to the VM being deleted. Read inside the same
/// write transaction as the per-volume reservation and clear.
const ATTACHED_VOLUME_IDS_SQL: &str =
    "SELECT volume_id FROM volume_desired_state WHERE attached_vm_id = $1 ORDER BY volume_id";

/// #1005: the boot volumes a failed `CreateVm` may release. Only a volume
/// that is still `Pending` and has never been observed can be proven
/// never-materialised: it was written by the BFF's optimistic create
/// transaction and no agent has reported storage for it. A volume with an
/// observed row, or one that is not `Pending`, is real storage the operator
/// created — the #792 retention contract says a failing VM operation must
/// not silently detach it, so it stays attached for the operator to inspect
/// or delete explicitly.
const UNMATERIALIZED_ATTACHED_VOLUME_IDS_SQL: &str = r#"
SELECT volume_id FROM volume_desired_state
WHERE attached_vm_id = $1
  AND desired_status = 'Pending'
  AND NOT EXISTS (
      SELECT 1 FROM volume_observed_state o
      WHERE o.volume_id = volume_desired_state.volume_id
  )
ORDER BY volume_id
"#;

/// #876: a succeeded `DeleteVm` detaches and retains the VM's volumes, but
/// the agent removes them from both `volume_handles` and `vm_attachments`
/// during cleanup, so it will never report observed state for them again.
/// Converge each detached volume's observed row to the generation the detach
/// itself just minted, in the same transaction. Without this a retained
/// volume is permanent drift; with it the observed state truthfully says
/// "available, at this generation" and a later attach/delete still moves it.
const CONVERGE_VOLUME_OBSERVED_STATE_SQL: &str = r#"
INSERT INTO volume_observed_state (
    volume_id,
    observed_generation,
    runtime_status,
    health_status,
    attached_vm_id,
    observed_at,
    updated_at
)
VALUES (
    $1,
    $2,
    $3,
    NULL,
    NULL,
    strftime('%Y-%m-%dT%H:%M:%SZ','now'),
    strftime('%Y-%m-%dT%H:%M:%SZ','now')
)
ON CONFLICT (volume_id) DO UPDATE SET
    observed_generation = EXCLUDED.observed_generation,
    runtime_status = EXCLUDED.runtime_status,
    health_status = NULL,
    attached_vm_id = NULL,
    observed_at = EXCLUDED.observed_at,
    updated_at = EXCLUDED.updated_at
-- Monotonic: a late report already in flight must not rewind a converged
-- detach/delete row.
WHERE volume_observed_state.observed_generation <= EXCLUDED.observed_generation
"#;

/// #876 review: `DetachVolume` and `DeleteVolume` complete with the same
/// guarded-terminal-write discipline as the VM delete hook. The operation
/// type and resource id are part of the predicate, so a concurrent writer
/// that already terminalized (or replaced) the row makes this call a no-op:
/// only the caller that wins the transition converges the volume's observed
/// row.
const COMPLETE_VOLUME_OPERATION_STATUS_SQL: &str = r#"
UPDATE operations
SET
    status = $4,
    error_code = $5,
    error_message = $6,
    observed_generation = $7,
    updated_by = $8,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $9 / 1000.0, 'unixepoch'),
    completed_at = CASE
        WHEN $4 IN ('Succeeded', 'Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict')
        THEN strftime('%Y-%m-%dT%H:%M:%SZ', $9 / 1000.0, 'unixepoch')
        ELSE completed_at
    END
WHERE operation_id = $1
  AND operation_type = $2
  AND resource_id = $3
  AND status IN ('Pending', 'Accepted', 'Running', 'RetryPending')
"#;

/// #979: a clone target is materialized in `volumes`/`volume_desired_state`
/// before the backend copy runs. A refusal from the operation's FIRST and
/// only dispatch is provably pre-publish, so the row describes no artifact.
/// Any later dispatch may follow an earlier attempt that already published
/// `{target}.img` (#959: legacy copies are not idempotent), so
/// `dispatch_attempts` must be exactly 1 — rows from before migration 0093
/// read 0 and fail closed.
///
/// The DELETE is additionally guarded by every fact that proves the row is
/// that unmaterialized target: the VDS intent still names this operation's
/// source at its generation with no desired status and no attachment, the
/// operation itself is the Failed `CloneVolume` for this id carrying the
/// refusal code, and no observed row or lease exists (either would mean the
/// volume escaped the pre-publish window). Incarnation identity fences a
/// later operation's replacement target. Dependents fence the id from being
/// reused: a child clone intent, a live clone operation sourced from this
/// volume, or any other volume operation on the target that is still
/// non-terminal or Succeeded (a succeeded snapshot/attach/restore proves the
/// target was touched). Deleting the parent cascades the VDS/observed/lease
/// rows (migrations 0001, 0031, 0082); nothing is deleted when any guard
/// fails.
const DISCARD_UNMATERIALIZED_CLONE_TARGET_SQL: &str = r#"
DELETE FROM volumes
WHERE volume_id = $1
  AND EXISTS (
      SELECT 1 FROM volume_desired_state vds
      WHERE vds.volume_id = volumes.volume_id
        AND vds.clone_source_volume_id = $2
        AND vds.desired_generation = $3
        AND vds.clone_operation_id = $4
        AND vds.desired_status IS NULL
        AND vds.attached_vm_id IS NULL
  )
  AND EXISTS (
      SELECT 1 FROM operations o
      WHERE o.operation_id = $4
        AND o.operation_type = 'CloneVolume'
        AND o.resource_id = volumes.volume_id
        AND o.status = 'Failed'
        AND COALESCE(o.error_code, '') = $5
        AND o.dispatch_attempts = 1
  )
  AND NOT EXISTS (
      SELECT 1 FROM volume_desired_state d
      WHERE d.clone_source_volume_id = volumes.volume_id
  )
  AND NOT EXISTS (
      SELECT 1 FROM operations o
      WHERE o.resource_kind = 'volume'
        AND COALESCE(o.correlation_id, '') = 'source=' || volumes.volume_id
        AND o.status IN ('Pending', 'Accepted', 'Running', 'RetryPending')
  )
  AND NOT EXISTS (
      SELECT 1 FROM operations o
      WHERE o.resource_kind = 'volume'
        AND o.resource_id = volumes.volume_id
        AND o.operation_id <> $4
        AND o.status NOT IN ('Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict')
  )
  AND NOT EXISTS (
      SELECT 1 FROM volume_observed_state vos
      WHERE vos.volume_id = volumes.volume_id
  )
  AND NOT EXISTS (
      SELECT 1 FROM volume_lease l
      WHERE l.volume_id = volumes.volume_id
  )
"#;

/// #990: operator reclaim of a retained re-dispatched clone target.
///
/// This is the explicit repair path for the #979 conservative retention: a
/// target whose clone was refused after a re-dispatch is kept because an
/// earlier attempt may have published `{target}.img`. The operator runs the
/// agent artifact probe first (no `exists`, no in-flight `.part`), then this
/// guarded delete frees the id. The ONLY relaxation from
/// [`DISCARD_UNMATERIALIZED_CLONE_TARGET_SQL`] is `dispatch_attempts`: the
/// reclaim requires `>= 2` (the `CloneRetentionReason::Redispatched` class)
/// instead of exactly 1, because the operator's probe — not the dispatch
/// history — is the proof that nothing was published. Every other guard is
/// the same: no observed state, no lease, no child clone intent, no live
/// source operation, no other non-terminal/Succeeded operation on the target,
/// the VDS intent still names this Failed clone and its source at the
/// operation's own acceptance generation (the #979 incarnation guard, so a row
/// advanced to a later generation under the same clone identity is not
/// deleted), and the
/// operation correlation names that same source. Deleting the parent cascades
/// the VDS/observed/lease rows; nothing is deleted when any guard fails.
const RECLAIM_REDISPATCHED_CLONE_TARGET_SQL: &str = r#"
DELETE FROM volumes
WHERE volume_id = $1
  AND EXISTS (
      SELECT 1 FROM volume_desired_state vds
      WHERE vds.volume_id = volumes.volume_id
        AND vds.clone_source_volume_id = $2
        AND vds.clone_operation_id = $3
        AND vds.desired_generation = $4
        AND vds.desired_status IS NULL
        AND vds.attached_vm_id IS NULL
  )
  AND EXISTS (
      SELECT 1 FROM operations o
      WHERE o.operation_id = $3
        AND o.operation_type = 'CloneVolume'
        AND o.resource_id = volumes.volume_id
        AND o.status = 'Failed'
        AND o.dispatch_attempts >= 2
        AND COALESCE(o.correlation_id, '') = 'source=' || $2
  )
  AND NOT EXISTS (
      SELECT 1 FROM volume_desired_state d
      WHERE d.clone_source_volume_id = volumes.volume_id
  )
  AND NOT EXISTS (
      SELECT 1 FROM operations o
      WHERE o.resource_kind = 'volume'
        AND COALESCE(o.correlation_id, '') = 'source=' || volumes.volume_id
        AND o.status IN ('Pending', 'Accepted', 'Running', 'RetryPending')
  )
  AND NOT EXISTS (
      SELECT 1 FROM operations o
      WHERE o.resource_kind = 'volume'
        AND o.resource_id = volumes.volume_id
        AND o.operation_id <> $3
        AND o.status NOT IN ('Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict')
  )
  AND NOT EXISTS (
      SELECT 1 FROM volume_observed_state vos
      WHERE vos.volume_id = volumes.volume_id
  )
  AND NOT EXISTS (
      SELECT 1 FROM volume_lease l
      WHERE l.volume_id = volumes.volume_id
  )
"#;

/// #990: the audit operation type written in the reclaim transaction.
pub const RECLAIM_CLONE_TARGET_OPERATION_TYPE: &str = "ReclaimCloneTarget";

/// tombstone, so its `vm_observed_state` row must not stay `Running` at the
/// pre-delete generation. Stamp it `Deleted` and converge the observed
/// generation to the delete's desired generation in the same transaction
/// that terminalizes the operation; otherwise the ADR-009 drift query counts
/// every deleted VM forever. The generation falls back to the existing
/// observed value when no `vm_desired_state` row remains (e.g. the row was
/// cascaded away), so the stamp never invents a generation.
const CONVERGE_DELETED_VM_OBSERVED_STATE_SQL: &str = r#"
UPDATE vm_observed_state
SET runtime_status = 'Deleted',
    observed_generation = COALESCE(
        (SELECT desired_generation FROM vm_desired_state WHERE vm_id = $1),
        observed_generation
    ),
    health_status = NULL,
    last_error = NULL,
    observed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'),
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
WHERE vm_id = $1
"#;

/// Outcome of an adopted operation acceptance (#706).
///
/// `accepted` keeps the cleanup-completion semantics: an already-accepted
/// replay is still accepted. `enqueued` reports whether *this* call
/// transitioned the row and committed the evidence row; only then may the
/// caller mark the request's audit ticket committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdoptedAcceptance {
    pub accepted: bool,
    pub enqueued: bool,
}

/// #979: descriptor for a clone target that was materialized but never
/// received an artifact because the clone was refused before publish.
///
/// `volume_id` is `operations.resource_id` (the target), `source_volume_id`
/// is the `source=`-stripped `operations.correlation_id`, and
/// `desired_generation` is the acceptance-time generation the target VDS
/// intent was written at.
#[derive(Debug, Clone, Copy)]
pub struct CloneTargetDiscard<'a> {
    pub volume_id: &'a str,
    pub source_volume_id: &'a str,
    pub desired_generation: i64,
}

/// Why [`OperationRepository::complete_clone_refusal_and_discard_target`]
/// retained a refused clone's target row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloneRetentionReason {
    /// The operation's durable dispatch history is missing or zero (a row
    /// from before migration 0093, or otherwise unknown). The refusal cannot
    /// be attributed to the operation's only dispatch, and an artifact may
    /// predate the counter, so the row is retained (fail-closed).
    UnknownDispatchHistory,
    /// The operation was dispatched more than once, so an earlier attempt
    /// may already have published the target artifact (#959). Artifact
    /// state is unknown; the row is retained for operator repair.
    Redispatched,
    /// A child clone intent, a live clone operation sourced from the
    /// target, or another volume operation on the target still references
    /// it (or proves it was touched). Freeing the id could rebind a
    /// delayed attempt to a replacement.
    Dependent,
    /// Another structural guard refused the delete (shape, generation,
    /// observed state, lease, an already-terminal different outcome, or the
    /// target row no longer existed because an earlier call discarded it).
    Guarded,
}

/// Outcome of
/// [`OperationRepository::complete_clone_refusal_and_discard_target`]:
/// whether this call won the guarded terminal write, whether it deleted
/// the unmaterialized target row, and — when it did not — why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloneRefusalCompletion {
    pub status_applied: bool,
    pub target_discarded: bool,
    /// `None` exactly when `target_discarded` is true.
    pub retention: Option<CloneRetentionReason>,
}

/// #990: inputs for [`OperationRepository::complete_reclaimed_clone_target`].
///
/// `clone_operation_id` is the terminal `Failed` `CloneVolume` operation that
/// retained the target, and `source_volume_id` is the clone source the VDS
/// intent and operation correlation must still name. `actor` is the
/// authenticated operator recorded on the audit row.
#[derive(Debug, Clone, Copy)]
pub struct ReclaimCloneTarget<'a> {
    pub volume_id: &'a str,
    pub source_volume_id: &'a str,
    pub clone_operation_id: &'a str,
    /// The retaining clone operation's acceptance-time desired generation
    /// (#979's fence). Deliberately the operation column, not the mutable VDS
    /// row: a later failed resize can advance the VDS generation while the
    /// clone identity remains, and binding the current VDS value would be
    /// tautological.
    pub desired_generation: i64,
    pub actor: &'a str,
    pub now_unix_ms: i64,
}

/// Outcome of [`OperationRepository::complete_reclaimed_clone_target`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReclaimCloneTargetOutcome {
    /// The row was deleted and this audit operation was journaled with it.
    Reclaimed { audit_operation_id: String },
    /// A guard refused the reclaim; nothing was deleted or journaled.
    Retained(CloneRetentionReason),
}

#[derive(Clone)]
pub struct OperationRepository {
    pool: StorePool,
}

/// #990: the materialized clone target plus the terminal operation that
/// retained it, as read before the artifact probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReclaimCloneTargetCandidate {
    pub volume_id: String,
    pub source_volume_id: String,
    pub clone_operation_id: String,
    /// The retaining clone's acceptance-time generation from the `operations`
    /// row. The reclaim binds it so the delete cannot act on a VDS row that
    /// advanced to a later incarnation.
    pub operation_desired_generation: Option<i64>,
    pub node_id: Option<String>,
    pub storage_class: Option<String>,
    pub dispatch_attempts: i64,
    pub operation_status: String,
    pub error_code: Option<String>,
}

impl OperationRepository {
    pub fn new(pool: StorePool) -> Self {
        Self { pool }
    }

    /// #990: read the clone target's VDS intent and the operation that
    /// created it. Used by the operator reclaim to choose the probe's node,
    /// class and locator; the authoritative eligibility checks still run in
    /// [`Self::complete_reclaimed_clone_target`]'s transaction.
    pub async fn get_reclaim_clone_target_candidate(
        &self,
        volume_id: &str,
    ) -> Result<Option<ReclaimCloneTargetCandidate>, StoreError> {
        type CandidateRow = (
            String,
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<String>,
            Option<String>,
            i64,
            String,
            Option<String>,
        );
        let row: Option<CandidateRow> = sqlx::query_as(
            r#"
            SELECT
                v.volume_id,
                vds.clone_source_volume_id,
                vds.clone_operation_id,
                o.desired_generation,
                v.node_id,
                v.storage_class,
                o.dispatch_attempts,
                o.status,
                o.error_code
            FROM volumes v
            JOIN volume_desired_state vds ON vds.volume_id = v.volume_id
            JOIN operations o ON o.operation_id = vds.clone_operation_id
            WHERE v.volume_id = $1
              AND vds.clone_source_volume_id IS NOT NULL
              AND vds.clone_operation_id IS NOT NULL
              AND o.operation_type = 'CloneVolume'
            "#,
        )
        .bind(volume_id)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.and_then(
            |(
                volume_id,
                source_volume_id,
                clone_operation_id,
                operation_desired_generation,
                node_id,
                storage_class,
                dispatch_attempts,
                operation_status,
                error_code,
            )| {
                Some(ReclaimCloneTargetCandidate {
                    volume_id,
                    source_volume_id: source_volume_id?,
                    clone_operation_id: clone_operation_id?,
                    operation_desired_generation,
                    node_id,
                    storage_class,
                    dispatch_attempts,
                    operation_status,
                    error_code,
                })
            },
        ))
    }

    pub fn pool(&self) -> &StorePool {
        &self.pool
    }

    pub async fn create_or_get(
        &self,
        input: &OperationCreateInput,
    ) -> Result<OperationReceipt, StoreError> {
        self.create_or_get_inner(input, None).await
    }

    /// Create a new operation only while `node_id` is still live. The guard
    /// is in the INSERT statement itself (see [`INSERT_OPERATION_SQL`]), so
    /// node removal cannot interleave between the liveness check and the
    /// journal write. A replay of an already-recorded idempotency key still
    /// returns that operation even when the node has since been tombstoned.
    pub async fn create_or_get_for_node(
        &self,
        input: &OperationCreateInput,
        node_id: &str,
    ) -> Result<OperationReceipt, StoreError> {
        self.create_or_get_inner(input, Some(node_id)).await
    }

    /// Create (or replay) an operation whose desired generation is reserved
    /// inside the INSERT transaction (#972).
    ///
    /// This is the control-plane accept path for
    /// [`crate::DESIRED_GENERATION_AUTO`]. The `BEGIN IMMEDIATE` transaction
    /// spans the reservation, the idempotency-key construction that embeds
    /// it, and the operation INSERT, so another process can never journal a
    /// later acceptance below this one. A replay with a [`AutoOperationKey::Fixed`]
    /// key returns the recorded generation and does not burn a number; a
    /// failed admission rolls the reservation back with the transaction.
    pub async fn create_or_get_auto_generation(
        &self,
        input: &AutoOperationCreateInput,
        key: AutoOperationKey,
    ) -> Result<(OperationReceipt, Generation), StoreError> {
        self.create_or_get_auto_generation_inner(input, key, None)
            .await
    }

    /// [`Self::create_or_get_auto_generation`] with the same live-node
    /// admission guard as [`Self::create_or_get_for_node`].
    pub async fn create_or_get_auto_generation_for_node(
        &self,
        input: &AutoOperationCreateInput,
        key: AutoOperationKey,
        node_id: &str,
    ) -> Result<(OperationReceipt, Generation), StoreError> {
        self.create_or_get_auto_generation_inner(input, key, Some(node_id))
            .await
    }

    async fn create_or_get_auto_generation_inner(
        &self,
        input: &AutoOperationCreateInput,
        key: AutoOperationKey,
        admission_node_id: Option<&str>,
    ) -> Result<(OperationReceipt, Generation), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;

        // A fixed key is known before allocation, so an idempotent replay is
        // detected without reserving (and then burning) a generation. A
        // `PerGeneration` key needs the reserved number, so allocate exactly
        // once here and use that same value for the key and the row.
        let (idempotency_key, generation) = match key {
            AutoOperationKey::Fixed(key) => {
                if let Some(row) = select_operation_by_key(&mut tx, &key).await? {
                    let (receipt, generation) = auto_replay_receipt(row)?;
                    tx.rollback().await?;
                    return Ok((receipt, generation));
                }
                let generation = allocate_generation(&mut tx).await?;
                (key, generation)
            }
            AutoOperationKey::PerGeneration(build) => {
                let generation = allocate_generation(&mut tx).await?;
                (build(generation), generation)
            }
        };

        let insert = sqlx::query(INSERT_OPERATION_SQL)
            .bind(input.operation_id.as_str())
            .bind(idempotency_key.as_str())
            .bind(input.resource_kind.as_str())
            .bind(input.resource_id.as_ref().map(ResourceId::as_str))
            .bind(&input.operation_type)
            .bind(input.status.as_str())
            .bind(&input.requested_by)
            .bind(&input.updated_by)
            .bind(Some(generation_to_i64(generation)?))
            .bind(
                input
                    .observed_generation
                    .map(generation_to_i64)
                    .transpose()?,
            )
            .bind(&input.correlation_id)
            .bind(input.requested_unix_ms)
            .bind(admission_node_id)
            .execute(&mut *tx)
            .await?;

        if insert.rows_affected() == 0 {
            // Either the key appeared (a racing replay) or the node
            // admission guard suppressed the row. Re-select to distinguish
            // the two. Roll back rather than commit: a replay must not burn
            // the generation this call reserved, and a refused admission
            // must not journal anything.
            if let Some(row) = select_operation_by_key(&mut tx, &idempotency_key).await? {
                let (receipt, generation) = auto_replay_receipt(row)?;
                tx.rollback().await?;
                return Ok((receipt, generation));
            }
            return Err(match admission_node_id {
                Some(node_id) => StoreError::NotFound {
                    entity: "node",
                    id: node_id.to_string(),
                },
                None => StoreError::InvalidConfiguration {
                    reason: "auto-generation operation insert produced no row and has no \
                             idempotency record"
                        .to_string(),
                },
            });
        }

        tx.commit().await?;
        Ok((
            OperationReceipt {
                operation_id: input.operation_id.clone(),
                status: input.status,
                operation_type: input.operation_type.clone(),
                resource_id: input.resource_id.clone(),
                created: true,
            },
            generation,
        ))
    }

    async fn create_or_get_inner(
        &self,
        input: &OperationCreateInput,
        admission_node_id: Option<&str>,
    ) -> Result<OperationReceipt, StoreError> {
        let insert = sqlx::query(INSERT_OPERATION_SQL)
            .bind(input.operation_id.as_str())
            .bind(&input.idempotency_key)
            .bind(input.resource_kind.as_str())
            .bind(input.resource_id.as_ref().map(ResourceId::as_str))
            .bind(&input.operation_type)
            .bind(input.status.as_str())
            .bind(&input.requested_by)
            .bind(&input.updated_by)
            .bind(
                input
                    .desired_generation
                    .map(generation_to_i64)
                    .transpose()?,
            )
            .bind(
                input
                    .observed_generation
                    .map(generation_to_i64)
                    .transpose()?,
            )
            .bind(&input.correlation_id)
            .bind(input.requested_unix_ms)
            .bind(admission_node_id)
            .execute(&self.pool)
            .await?;

        // ON CONFLICT DO NOTHING: rows_affected == 0 means the idempotency
        // key already existed — this call is a REPLAY of an earlier
        // request, not a fresh journal entry (#384: the clone target
        // materialization needs this distinction to tell its own earlier
        // target row apart from a racing different request's row).
        let created = insert.rows_affected() > 0;

        let row =
            sqlx::query_as::<_, (String, String, String, Option<String>)>(SELECT_OPERATION_SQL)
                .bind(&input.idempotency_key)
                .fetch_optional(&self.pool)
                .await?;

        let Some(row) = row else {
            // The INSERT was suppressed by the admission guard and no
            // recorded operation exists: the target node was tombstoned
            // before this request could be journaled.
            return Err(match admission_node_id {
                Some(node_id) => StoreError::NotFound {
                    entity: "node",
                    id: node_id.to_string(),
                },
                None => StoreError::InvalidConfiguration {
                    reason: "operation insert produced no row and has no idempotency record"
                        .to_string(),
                },
            });
        };

        Ok(OperationReceipt {
            operation_id: OperationId::new(row.0).map_err(|e| {
                StoreError::InvalidConfiguration {
                    reason: e.to_string(),
                }
            })?,
            status: row
                .1
                .parse()
                .map_err(|e: _| StoreError::InvalidConfiguration {
                    reason: format!("invalid operation status in database: {e}"),
                })?,
            operation_type: row.2,
            resource_id: row.3.map(ResourceId::new).transpose().map_err(|e| {
                StoreError::InvalidConfiguration {
                    reason: format!("invalid operation resource id in database: {e}"),
                }
            })?,
            created,
        })
    }

    pub async fn update_status(
        &self,
        input: &OperationStatusUpdateInput,
    ) -> Result<(), StoreError> {
        sqlx::query(UPDATE_OPERATION_STATUS_SQL)
            .bind(input.operation_id.as_str())
            .bind(input.status.as_str())
            .bind(&input.error_code)
            .bind(&input.error_message)
            .bind(
                input
                    .observed_generation
                    .map(generation_to_i64)
                    .transpose()?,
            )
            .bind(&input.updated_by)
            .bind(input.updated_unix_ms)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Clear the durable in-flight marker owned by a terminal volume
    /// snapshot-family operation.
    ///
    /// `SnapshotVolume`, `RestoreVolume` and `DeleteVolumeSnapshot` each write
    /// their own `volume_desired_state.snapshot_op` literal (`create`,
    /// `restore`, `delete`). Terminal completion and failure must clear the
    /// exact marker the operation owns, or migration preflight refuses the
    /// volume forever.
    ///
    /// The fence is the marker's owning operation id (#993/#996), not
    /// `desired_generation`: a sibling attach/resize accept may bump the
    /// generation while the operation is still live, and two direct accepts
    /// may share a generation and name. Only the operation that wrote the
    /// marker can clear it; a legacy `NULL` owner matches nothing.
    ///
    /// Returns `true` when this call cleared the marker, `false` when the
    /// operation type owns no marker, the name is missing (fail-closed), or
    /// the CAS matched nothing.
    pub async fn clear_volume_snapshot_intent(
        &self,
        operation_type: &str,
        volume_id: &str,
        operation_id: &str,
        snapshot_name: Option<&str>,
    ) -> Result<bool, StoreError> {
        let Some(marker) = snapshot_op_for_operation_type(operation_type) else {
            return Ok(false);
        };
        let Some(snapshot_name) = snapshot_name else {
            // Fail closed: without the operation's snapshot name the clear
            // cannot prove ownership (legacy intents may differ).
            return Ok(false);
        };
        let result = sqlx::query(CLEAR_VOLUME_SNAPSHOT_INTENT_SQL)
            .bind(volume_id)
            .bind(marker)
            .bind(operation_id)
            .bind(snapshot_name)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// #979 round 2: durably record one actual agent dispatch attempt.
    ///
    /// Incremented exactly once per dispatch, immediately before the agent
    /// RPC, so a terminal refusal can distinguish "the operation's only
    /// dispatch" (provably pre-publish) from a re-dispatch whose earlier
    /// attempt may already have published the artifact (#959). Never reset:
    /// `mark_for_retry` preserves the counter.
    pub async fn record_dispatch_attempt(
        &self,
        operation_id: &OperationId,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "UPDATE operations SET dispatch_attempts = dispatch_attempts + 1 \
             WHERE operation_id = $1",
        )
        .bind(operation_id.as_str())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Accept a pending operation without ever resurrecting a terminal row.
    ///
    /// Node removal can fail an operation between its journal INSERT and the
    /// separate `Accepted` status write. An unconditional status update would
    /// flip `Failed/NODE_REMOVED` back to `Accepted`, making the operation
    /// claimable again. This guarded transition keeps terminal outcomes
    /// terminal; an already-accepted row matches and reports `true` (a
    /// replay of a successful acceptance is still "accepted"), while a
    /// terminal `NODE_REMOVED`/other terminal row reports `false`.
    pub async fn accept_if_pending(
        &self,
        operation_id: &OperationId,
        updated_unix_ms: i64,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(ACCEPT_OPERATION_SQL)
            .bind(operation_id.as_str())
            .bind(updated_unix_ms)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// [`Self::accept_if_pending`] coupled to an adopted audit row (#706).
    ///
    /// When `audit` is present the status transition and the outbox enqueue
    /// share one `BEGIN IMMEDIATE` transaction. The enqueue happens only
    /// when the guarded UPDATE actually changed a row: an already-accepted
    /// replay performs no state write, so it must not claim a fresh audit
    /// row here and must report `enqueued = false` (the caller's direct path
    /// records the request instead). `accepted` still reports `true` for that
    /// replay: cleanup completion keys on "is accepted", not "did this call
    /// change it".
    pub async fn accept_if_pending_adopted(
        &self,
        operation_id: &OperationId,
        updated_unix_ms: i64,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<AdoptedAcceptance, StoreError> {
        let Some(audit) = audit else {
            let accepted = self
                .accept_if_pending(operation_id, updated_unix_ms)
                .await?;
            return Ok(AdoptedAcceptance {
                accepted,
                enqueued: false,
            });
        };
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        // Decide on the *pre-update* status inside the same write transaction.
        // An already-Accepted retry must report success (cleanup completion
        // keys on this bool) but must not claim a fresh audit row: no state
        // changes on that path. A Pending/Failed re-accept does change state
        // and enqueues.
        let current_status = sqlx::query_scalar::<_, String>(
            "SELECT status FROM operations WHERE operation_id = $1",
        )
        .bind(operation_id.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        let Some(current_status) = current_status else {
            return Ok(AdoptedAcceptance {
                accepted: false,
                enqueued: false,
            });
        };
        if current_status == "Accepted" {
            tx.commit().await?;
            return Ok(AdoptedAcceptance {
                accepted: true,
                enqueued: false,
            });
        }
        let result = sqlx::query(ACCEPT_OPERATION_SQL)
            .bind(operation_id.as_str())
            .bind(updated_unix_ms)
            .execute(&mut *tx)
            .await?;
        if result.rows_affected() == 0 {
            // No state change: drop the transaction without enqueueing.
            return Ok(AdoptedAcceptance {
                accepted: false,
                enqueued: false,
            });
        }
        enqueue_adopted_row(&mut tx, audit).await?;
        tx.commit().await?;
        Ok(AdoptedAcceptance {
            accepted: true,
            enqueued: true,
        })
    }

    /// Terminal-complete an active operation. Terminal rows are never
    /// rewritten.
    pub async fn complete_if_active(
        &self,
        input: &OperationStatusUpdateInput,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(COMPLETE_OPERATION_IF_ACTIVE_SQL)
            .bind(input.operation_id.as_str())
            .bind(input.status.as_str())
            .bind(&input.error_code)
            .bind(&input.error_message)
            .bind(
                input
                    .observed_generation
                    .map(generation_to_i64)
                    .transpose()?,
            )
            .bind(&input.updated_by)
            .bind(input.updated_unix_ms)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// #988 round 2: write a terminal operation status and clear the volume
    /// snapshot marker that operation owns in ONE `BEGIN IMMEDIATE`
    /// transaction.
    ///
    /// The terminal status write and the marker clear used to be separate
    /// autocommit statements. A crash or DB error between them left a
    /// terminal operation whose `snapshot_op` marker survived forever: the
    /// orchestrator only claims `Accepted`/`RetryPending` rows, so nothing
    /// re-drove the clear, and migration preflight refused the volume
    /// permanently. Committing both in one transaction removes that window.
    ///
    /// `guard` selects the same status semantics the call site used before:
    /// [`TerminalStatusGuard::ActiveOnly`] for a guarded transition, and
    /// [`TerminalStatusGuard::Unconditional`] for the plain terminal update.
    /// `revert`, when present, applies the Attach/Detach optimistic-topology
    /// revert inside the same transaction and only when the status write
    /// actually applied **and** the terminal status is not
    /// [`OperationStatus::Succeeded`]. The revert is failure-only: a
    /// successful attach/detach already leaves `attached_vm_id` at the
    /// intended topology, so reverting it on success would undo a real
    /// attach (or re-attach a detached volume). The store enforces this
    /// independently of the caller as defence in depth.
    ///
    /// The marker clear is deliberate about these edge cases:
    ///
    /// - It runs only when the status write applied. A losing terminal writer
    ///   returns [`SnapshotIntentClear::StatusNotApplied`] and never touches
    ///   the marker: the winning writer owns that transition.
    /// - A 0-row clear (another literal, another owner, a legacy `NULL` owner,
    ///   or another name) is not an error and must NOT roll back a legitimate
    ///   terminal status: it simply means the marker belongs to someone else.
    /// - A missing snapshot name is fail-closed: the status still
    ///   terminalises, the marker is retained, and the caller is told via
    ///   [`SnapshotIntentClear::MissingSnapshotName`] so it can warn.
    ///
    /// `snapshot_name` is the name the operation carried
    /// (`operations.correlation_id`, parsed with
    /// [`snapshot_name_from_correlation`]). The marker is owned by the
    /// operation id in `input` (#993/#996), not by the mutable desired
    /// generation; the name is an additional ownership predicate.
    #[allow(clippy::too_many_arguments)] // mirrors the operation's ownership tuple
    pub async fn complete_terminal_and_clear_snapshot_intent(
        &self,
        input: &OperationStatusUpdateInput,
        operation_type: &str,
        volume_id: &str,
        snapshot_name: Option<&str>,
        guard: TerminalStatusGuard,
        revert: Option<&VolumeTopologyRevert<'_>>,
    ) -> Result<TerminalCompletion, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let completion = complete_terminal_and_clear_snapshot_intent_in(
            &mut tx,
            input,
            operation_type,
            Some(volume_id),
            snapshot_name,
            guard,
            revert,
        )
        .await?;
        tx.commit().await?;
        Ok(completion)
    }

    /// [`Self::complete_terminal_and_clear_snapshot_intent`] for an
    /// accept-failure path that only carries the operation id.
    ///
    /// The operation row supplies the type, volume, and snapshot name the
    /// marker CAS needs; the owning operation id is `input.operation_id`.
    /// The read, the status write and the clear share one transaction, so a
    /// `Pending` row can never be left behind holding a live marker.
    ///
    /// The name comes from the same `correlation_id` the dispatch sends
    /// ([`snapshot_name_from_correlation`]); a row without one fails closed
    /// and retains the marker.
    ///
    /// This variant takes a pool connection and opens its own
    /// `BEGIN IMMEDIATE`; it must not be called while the caller already
    /// holds a transaction. Every current caller (`fail_operation` and
    /// `fail_operation_if_active`) runs after the store call that failed has
    /// returned and released its transaction, so no transaction is open here.
    pub async fn complete_terminal_and_clear_snapshot_intent_for_operation(
        &self,
        input: &OperationStatusUpdateInput,
        guard: TerminalStatusGuard,
    ) -> Result<TerminalCompletion, StoreError> {
        // operation_type, resource_id, resource_kind, correlation_id
        type OwnerRow = (String, Option<String>, String, Option<String>);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let row: Option<OwnerRow> = sqlx::query_as(
            "SELECT operation_type, resource_id, LOWER(resource_kind), \
             correlation_id FROM operations WHERE operation_id = $1",
        )
        .bind(input.operation_id.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        let completion = match row {
            Some((operation_type, resource_id, resource_kind, correlation_id)) => {
                let volume_id = resource_id.as_deref().filter(|_| resource_kind == "volume");
                let snapshot_name = snapshot_name_from_correlation(correlation_id.as_deref());
                complete_terminal_and_clear_snapshot_intent_in(
                    &mut tx,
                    input,
                    &operation_type,
                    volume_id,
                    snapshot_name,
                    guard,
                    None,
                )
                .await?
            }
            None => {
                // No operation row: keep the historical outcome (the status
                // update matches nothing) without inventing a marker owner.
                complete_terminal_and_clear_snapshot_intent_in(
                    &mut tx, input, "", None, None, guard, None,
                )
                .await?
            }
        };
        tx.commit().await?;
        Ok(completion)
    }

    /// #979: Terminalize a deterministic `CloneVolume` refusal and discard the
    /// materialized-but-never-published target row in one transaction.
    ///
    /// The target is materialized before the agent copies the source
    /// (#384), so a refusal raised before stord publishes `{target}.img`
    /// leaves a `volumes`/`volume_desired_state` row that describes no
    /// volume. Retrying the same target id was rejected with "target volume
    /// id already exists", burning the id permanently.
    ///
    /// Idempotency is structural: the DELETE's predicate is the operation
    /// id + target + source + generation + error code, so a replay either
    /// finds nothing to delete or deletes the same row once. The call writes
    /// no extra operation, event or audit row: the Failed operation row is
    /// the durable, operator-visible evidence of the refusal.
    ///
    /// No `DeleteVolume` is journaled: a Succeeded `DeleteVolume` tombstones
    /// the id forever through the `live_volumes` view, which would make the
    /// id unusable even after the discard. A VDS tombstone is likewise
    /// wrong: nothing was ever materialized, so there is no volume to
    /// retain or later destroy.
    ///
    /// The status write is the same guarded terminal transition as
    /// [`Self::complete_volume_mutation_succeeded`]. When it matches no row
    /// the transaction does NOT roll back: a replay may still be finishing
    /// a discard whose status write committed. The DELETE's own operation
    /// guard (status `Failed` + matching code) keeps an already-terminal
    /// different outcome safe.
    ///
    /// The DELETE additionally requires `operations.dispatch_attempts = 1`
    /// (migration 0093). A refusal from the operation's only dispatch is
    /// provably pre-publish; any re-dispatch may follow an earlier attempt
    /// that already published `{target}.img` (#959), so the target is
    /// retained and `retention` names the reason.
    pub async fn complete_clone_refusal_and_discard_target(
        &self,
        input: &OperationStatusUpdateInput,
        discard: &CloneTargetDiscard<'_>,
    ) -> Result<CloneRefusalCompletion, StoreError> {
        if input.status != OperationStatus::Failed {
            return Err(StoreError::InvalidConfiguration {
                reason: format!(
                    "complete_clone_refusal_and_discard_target requires Failed, got {}",
                    input.status.as_str()
                ),
            });
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let updated = sqlx::query(COMPLETE_VOLUME_OPERATION_STATUS_SQL)
            .bind(input.operation_id.as_str())
            .bind("CloneVolume")
            .bind(discard.volume_id)
            .bind(input.status.as_str())
            .bind(&input.error_code)
            .bind(&input.error_message)
            .bind(
                input
                    .observed_generation
                    .map(generation_to_i64)
                    .transpose()?,
            )
            .bind(&input.updated_by)
            .bind(input.updated_unix_ms)
            .execute(&mut *tx)
            .await?;
        let status_applied = updated.rows_affected() > 0;

        let discarded = sqlx::query(DISCARD_UNMATERIALIZED_CLONE_TARGET_SQL)
            .bind(discard.volume_id)
            .bind(discard.source_volume_id)
            .bind(discard.desired_generation)
            .bind(input.operation_id.as_str())
            .bind(input.error_code.as_deref().unwrap_or_default())
            .execute(&mut *tx)
            .await?;
        let target_discarded = discarded.rows_affected() > 0;

        let retention = if target_discarded {
            None
        } else {
            let attempts: Option<i64> = sqlx::query_scalar(
                "SELECT dispatch_attempts FROM operations WHERE operation_id = $1",
            )
            .bind(input.operation_id.as_str())
            .fetch_optional(&mut *tx)
            .await?;
            match attempts {
                Some(1) => {
                    let dependent: i64 = sqlx::query_scalar(
                        "SELECT CASE WHEN \
                             EXISTS (SELECT 1 FROM volume_desired_state d \
                                     WHERE d.clone_source_volume_id = $1) \
                          OR EXISTS (SELECT 1 FROM operations o \
                                     WHERE o.resource_kind = 'volume' \
                                       AND COALESCE(o.correlation_id, '') = 'source=' || $1 \
                                       AND o.status IN ('Pending', 'Accepted', 'Running', 'RetryPending')) \
                          OR EXISTS (SELECT 1 FROM operations o \
                                     WHERE o.resource_kind = 'volume' \
                                       AND o.resource_id = $1 \
                                       AND o.operation_id <> $2 \
                                       AND o.status NOT IN ('Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict')) \
                         THEN 1 ELSE 0 END",
                    )
                    .bind(discard.volume_id)
                    .bind(input.operation_id.as_str())
                    .fetch_one(&mut *tx)
                    .await?;
                    if dependent != 0 {
                        Some(CloneRetentionReason::Dependent)
                    } else {
                        Some(CloneRetentionReason::Guarded)
                    }
                }
                Some(attempts) if attempts >= 2 => Some(CloneRetentionReason::Redispatched),
                _ => Some(CloneRetentionReason::UnknownDispatchHistory),
            }
        };

        tx.commit().await?;
        Ok(CloneRefusalCompletion {
            status_applied,
            target_discarded,
            retention,
        })
    }

    /// #990: reclaim a retained re-dispatched clone target after the operator
    /// has proved (via the agent artifact probe) that nothing is published.
    ///
    /// The single `BEGIN IMMEDIATE` transaction either deletes the target's
    /// `volumes` row (cascading its VDS/observed/lease rows) and journals a
    /// `ReclaimCloneTarget` audit operation, or deletes nothing and reports
    /// why. The `dispatch_attempts >= 2` relaxation is the only difference
    /// from [`Self::complete_clone_refusal_and_discard_target`]; every other
    /// structural guard — source and operation-acceptance-generation match, no observed state, no
    /// lease, no child clone intent, no live dependent operation, no other
    /// non-terminal/Succeeded target operation — is unchanged.
    ///
    /// The audit row is inserted with the delete so the two facts are atomic:
    /// a replay that finds the target gone writes no second audit row, and a
    /// failed insert rolls the delete back. `requested_by`/`updated_by` name
    /// the authenticated operator; the audit row is terminal `Succeeded` and
    /// carries `reclaim_of={clone_operation_id}` as its correlation.
    pub async fn complete_reclaimed_clone_target(
        &self,
        reclaim: &ReclaimCloneTarget<'_>,
    ) -> Result<ReclaimCloneTargetOutcome, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;

        let deleted = sqlx::query(RECLAIM_REDISPATCHED_CLONE_TARGET_SQL)
            .bind(reclaim.volume_id)
            .bind(reclaim.source_volume_id)
            .bind(reclaim.clone_operation_id)
            .bind(reclaim.desired_generation)
            .execute(&mut *tx)
            .await?;

        if deleted.rows_affected() == 0 {
            let attempts: Option<i64> = sqlx::query_scalar(
                "SELECT dispatch_attempts FROM operations WHERE operation_id = $1",
            )
            .bind(reclaim.clone_operation_id)
            .fetch_optional(&mut *tx)
            .await?;
            let reason = match attempts {
                Some(attempts) if attempts >= 2 => {
                    let dependent: i64 = sqlx::query_scalar(
                        "SELECT CASE WHEN \
                             EXISTS (SELECT 1 FROM volume_desired_state d \
                                     WHERE d.clone_source_volume_id = $1) \
                          OR EXISTS (SELECT 1 FROM operations o \
                                     WHERE o.resource_kind = 'volume' \
                                       AND COALESCE(o.correlation_id, '') = 'source=' || $1 \
                                       AND o.status IN ('Pending', 'Accepted', 'Running', 'RetryPending')) \
                          OR EXISTS (SELECT 1 FROM operations o \
                                     WHERE o.resource_kind = 'volume' \
                                       AND o.resource_id = $1 \
                                       AND o.operation_id <> $2 \
                                       AND o.status NOT IN ('Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict')) \
                         THEN 1 ELSE 0 END",
                    )
                    .bind(reclaim.volume_id)
                    .bind(reclaim.clone_operation_id)
                    .fetch_one(&mut *tx)
                    .await?;
                    if dependent != 0 {
                        CloneRetentionReason::Dependent
                    } else {
                        CloneRetentionReason::Guarded
                    }
                }
                // A target that is not a re-dispatch is not this repair's
                // concern: the ordinary refusal path owns it.
                Some(_) => CloneRetentionReason::Guarded,
                None => CloneRetentionReason::UnknownDispatchHistory,
            };
            tx.rollback().await?;
            return Ok(ReclaimCloneTargetOutcome::Retained(reason));
        }

        let audit_operation_id = format!("op-reclaim-{}", uuid::Uuid::new_v4());
        let correlation = format!("reclaim_of={}", reclaim.clone_operation_id);
        sqlx::query(INSERT_OPERATION_SQL)
            .bind(&audit_operation_id)
            .bind(format!(
                "reclaim-clone-target:{}:{}",
                reclaim.volume_id, reclaim.clone_operation_id
            ))
            .bind("volume")
            .bind(reclaim.volume_id)
            .bind(RECLAIM_CLONE_TARGET_OPERATION_TYPE)
            .bind(OperationStatus::Succeeded.as_str())
            .bind(reclaim.actor)
            .bind(reclaim.actor)
            .bind(None::<i64>)
            .bind(None::<i64>)
            .bind(&correlation)
            .bind(reclaim.now_unix_ms)
            .bind(None::<&str>)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;
        Ok(ReclaimCloneTargetOutcome::Reclaimed { audit_operation_id })
    }

    /// Terminal-complete a cleanup operation that removal may have failed
    /// with `NODE_REMOVED`. See [`COMPLETE_CLEANUP_SUCCEEDED_SQL`].
    pub async fn complete_cleanup_succeeded(
        &self,
        operation_id: &OperationId,
        updated_by: Option<&str>,
        updated_unix_ms: i64,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(COMPLETE_CLEANUP_SUCCEEDED_SQL)
            .bind(operation_id.as_str())
            .bind(updated_by)
            .bind(updated_unix_ms)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Current `(status, error_code)` for one operation, used to distinguish
    /// an idempotent replay from a tombstone's terminal `NODE_REMOVED`.
    pub async fn operation_outcome(
        &self,
        operation_id: &OperationId,
    ) -> Result<Option<(String, Option<String>)>, StoreError> {
        let row = sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT status, error_code FROM operations WHERE operation_id = $1",
        )
        .bind(operation_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// Most recent recorded operation for one resource/type/status, used to
    /// replay an already-tombstoned node's removal outcome.
    pub async fn latest_operation_id(
        &self,
        operation_type: &str,
        resource_kind: &str,
        resource_id: &str,
        status: &str,
    ) -> Result<Option<String>, StoreError> {
        let id = sqlx::query_scalar::<_, String>(
            r#"
            SELECT operation_id
            FROM operations
            WHERE operation_type = $1
              AND resource_kind = $2
              AND resource_id = $3
              AND status = $4
            ORDER BY completed_at DESC, operation_id DESC
            LIMIT 1
            "#,
        )
        .bind(operation_type)
        .bind(resource_kind)
        .bind(resource_id)
        .bind(status)
        .fetch_optional(&self.pool)
        .await?;
        Ok(id)
    }

    /// #792 completion hook: mark a `DeleteVm` operation terminal
    /// `Succeeded` and clear every `volume_desired_state` attachment to the
    /// deleted VM in ONE transaction.
    ///
    /// #855: the same transaction also stamps the tombstone's
    /// `vm_observed_state` row (`runtime_status = 'Deleted'`, observed
    /// generation converged to the delete's desired generation). The `vms`
    /// row is retained as an internal tombstone, so without this stamp the
    /// observed row would leak `Running` state and the ADR-009 drift query
    /// would count that generation gap forever.
    ///
    /// #876: each detached volume's `volume_observed_state` row is converged
    /// to the generation the detach itself minted. The agent forgets the
    /// volume during cleanup, so this is the only observation the control
    /// plane will get for a retained volume; leaving it absent counted every
    /// retained volume as permanent drift.
    ///
    /// The volume data is deliberately retained: only the attachment
    /// pointer is cleared (plus the generation/updated_at bump every
    /// desired-state mutation carries). The backing files and volume rows
    /// stay until an explicit `volume delete`.
    ///
    /// Atomicity matters for truthfulness: a failed volume clear must not
    /// leave a Succeeded delete whose volumes still look attached, and a
    /// failed terminal write must not leave the operation claiming success.
    /// On error the transaction rolls back, the operation stays
    /// `Running`/retryable, and a later dispatch retries the idempotent
    /// delete.
    ///
    /// The status write is guarded to `DeleteVm` + this `resource_id` +
    /// a non-terminal source status. If it affects no row (already terminal,
    /// a different operation, or a concurrent writer won), the call rolls
    /// back and returns `Ok(0)` **without** clearing attachments or touching
    /// the observed row: only the caller that actually performed the
    /// terminal transition may detach and stamp.
    pub async fn complete_delete_vm_succeeded(
        &self,
        input: &OperationStatusUpdateInput,
        vm_id: &str,
    ) -> Result<u64, StoreError> {
        if input.status != OperationStatus::Succeeded {
            return Err(StoreError::InvalidConfiguration {
                reason: format!(
                    "complete_delete_vm_succeeded requires Succeeded, got {}",
                    input.status.as_str()
                ),
            });
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let updated = sqlx::query(COMPLETE_DELETE_VM_STATUS_SQL)
            .bind(input.operation_id.as_str())
            .bind(vm_id)
            .bind(input.status.as_str())
            .bind(&input.error_code)
            .bind(&input.error_message)
            .bind(
                input
                    .observed_generation
                    .map(generation_to_i64)
                    .transpose()?,
            )
            .bind(&input.updated_by)
            .bind(input.updated_unix_ms)
            .execute(&mut *tx)
            .await?;

        if updated.rows_affected() == 0 {
            // The operation was already terminal, is not a DeleteVm for this
            // VM, or a concurrent writer won the transition. Do not detach
            // anything: this call did not complete the delete.
            tx.rollback().await?;
            return Ok(0);
        }

        // #972: reserve one generation per retained volume and stamp it in the
        // same transaction. A row-local `+ 1` could land below a concurrent
        // attach/delete acceptance and be refused `STALE_GENERATION` at the
        // agent's #801 fence.
        let volume_ids: Vec<String> = sqlx::query_scalar(ATTACHED_VOLUME_IDS_SQL)
            .bind(vm_id)
            .fetch_all(&mut *tx)
            .await?;
        let mut detached = Vec::with_capacity(volume_ids.len());
        for volume_id in volume_ids {
            let generation = generation_to_i64(allocate_generation(&mut tx).await?)?;
            sqlx::query(CLEAR_VOLUME_ATTACHMENT_SQL)
                .bind(&volume_id)
                .bind(generation)
                .bind(&input.updated_by)
                .bind(input.updated_unix_ms)
                .bind(vm_id)
                .execute(&mut *tx)
                .await?;
            detached.push((volume_id, generation));
        }

        // #876: the agent drops detached volumes from every telemetry
        // source during the same delete, so the control plane must converge
        // their observed row to the generation the detach just minted.
        for (volume_id, desired_generation) in &detached {
            sqlx::query(CONVERGE_VOLUME_OBSERVED_STATE_SQL)
                .bind(volume_id)
                .bind(desired_generation)
                // #876 review: `Available` is the steady runtime state the
                // agent reports for a known, unattached volume. The desired
                // status stays `Detached` above because that is the intent
                // that was just applied.
                .bind("Available")
                .execute(&mut *tx)
                .await?;
        }

        // #855: converge the retained tombstone's observed row so it cannot
        // leak `Running` and so the ADR-009 drift query sees the delete as
        // observed.
        sqlx::query(CONVERGE_DELETED_VM_OBSERVED_STATE_SQL)
            .bind(vm_id)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;
        Ok(detached.len() as u64)
    }

    /// #1005/#1015: detach the boot volumes a failed create provably never
    /// materialised, minting one fresh generation per volume from the durable
    /// sequence.
    ///
    /// Runs inside the caller's terminal-status transaction. The predicate is
    /// [`UNMATERIALIZED_ATTACHED_VOLUME_IDS_SQL`]: still `Pending` and no
    /// `volume_observed_state` row. Observed storage and storage in any other
    /// desired status stay attached under the #792 retention contract.
    async fn release_unmaterialized_create_volumes(
        conn: &mut SqliteConnection,
        vm_id: &str,
        updated_by: Option<&str>,
        updated_unix_ms: i64,
    ) -> Result<u64, StoreError> {
        let volume_ids: Vec<String> = sqlx::query_scalar(UNMATERIALIZED_ATTACHED_VOLUME_IDS_SQL)
            .bind(vm_id)
            .fetch_all(&mut *conn)
            .await?;
        let mut detached_volumes = 0u64;
        for volume_id in volume_ids {
            let generation = generation_to_i64(allocate_generation(&mut *conn).await?)?;
            let cleared = sqlx::query(CLEAR_VOLUME_ATTACHMENT_SQL)
                .bind(&volume_id)
                .bind(generation)
                .bind(updated_by)
                .bind(updated_unix_ms)
                .bind(vm_id)
                .execute(&mut *conn)
                .await?;
            if cleared.rows_affected() > 0 {
                detached_volumes += 1;
            }
        }
        Ok(detached_volumes)
    }

    /// #1005: terminalize a failed `CreateVm` and release the boot volumes
    /// that provably never materialised, in ONE `BEGIN IMMEDIATE`.
    ///
    /// The BFF writes the optimistic boot volume rows (`desired_status =
    /// 'Pending'`, `attached_vm_id = vm`) in the create transaction, before
    /// the agent has opened or materialised anything. When the create
    /// terminalises `Failed`, those rows describe storage that cannot exist;
    /// leaving them attached leaks the boot volume and makes the VM look
    /// half-created forever.
    ///
    /// Only a volume that is still `Pending` AND has no
    /// `volume_observed_state` row is released. Any observed volume, and any
    /// volume in another desired status, is real storage the operator created:
    /// the #792 retention contract says a failing VM operation must not
    /// silently detach it, so it stays attached for explicit repair/delete.
    /// See [`UNMATERIALIZED_ATTACHED_VOLUME_IDS_SQL`].
    ///
    /// #1036: `BOOT_DID_NOT_EXECUTE` is the one failure that proves the
    /// opposite — the create reached the hypervisor and materialised the VMM
    /// and its attached storage before the boot failed. The agent retains those
    /// handles for delete, so this path records the failure but releases
    /// nothing; see [`create_may_release_boot_volumes`].
    ///
    /// The detach is a generation-minting acceptance, exactly like
    /// [`Self::complete_delete_vm_succeeded`] (#972): each released volume
    /// reserves its own value from the durable sequence inside this
    /// transaction, so a later attach/delete can never be refused
    /// `STALE_GENERATION` because the detach landed below its acceptance.
    ///
    /// The guarded status write ([`COMPLETE_CREATE_VM_FAILED_STATUS_SQL`])
    /// runs first. If it matches no row (already terminal, wrong operation,
    /// or a concurrent writer won), nothing is detached and the result says
    /// so: only the writer that performed the terminal transition owns the
    /// side effect.
    ///
    /// The VM rows themselves stay; the Failed operation is the
    /// operator-visible repair signal. A later `DeleteVm` still converges via
    /// [`Self::complete_delete_vm_succeeded`], which detaches anything left.
    pub async fn complete_create_vm_failed(
        &self,
        input: &OperationStatusUpdateInput,
        vm_id: &str,
    ) -> Result<CreateVmFailureCompletion, StoreError> {
        if input.status != OperationStatus::Failed {
            return Err(StoreError::InvalidConfiguration {
                reason: format!(
                    "complete_create_vm_failed requires Failed, got {}",
                    input.status.as_str()
                ),
            });
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let updated = sqlx::query(COMPLETE_CREATE_VM_FAILED_STATUS_SQL)
            .bind(input.operation_id.as_str())
            .bind(vm_id)
            .bind(input.status.as_str())
            .bind(&input.error_code)
            .bind(&input.error_message)
            .bind(
                input
                    .observed_generation
                    .map(generation_to_i64)
                    .transpose()?,
            )
            .bind(&input.updated_by)
            .bind(input.updated_unix_ms)
            .execute(&mut *tx)
            .await?;

        if updated.rows_affected() == 0 {
            // The operation was already terminal, is not a CreateVm for this
            // VM, or a concurrent writer won the transition. Release nothing.
            tx.rollback().await?;
            return Ok(CreateVmFailureCompletion {
                status_applied: false,
                detached_volumes: 0,
            });
        }

        let detached_volumes = if create_may_release_boot_volumes(input.error_code.as_deref()) {
            Self::release_unmaterialized_create_volumes(
                &mut tx,
                vm_id,
                input.updated_by.as_deref(),
                input.updated_unix_ms,
            )
            .await?
        } else {
            // #1036: post-materialisation boot failure. The agent retains the
            // VMM and its open volume sessions, so leave the boot volume
            // attached to the VM for the later delete to drain.
            0
        };

        tx.commit().await?;
        Ok(CreateVmFailureCompletion {
            status_applied: true,
            detached_volumes,
        })
    }

    /// #1015: correct a submit-acked `CreateVm` row that later terminally
    /// failed during execution, and release the boot volumes that provably
    /// never materialised, in ONE `BEGIN IMMEDIATE`.
    ///
    /// A core-managed create is terminalised `Succeeded` from the agent's
    /// submit ack before the Core effect runs (#368 M4.7). When that effect
    /// terminally fails, the failure is projected into `vm_observed_state`
    /// only; the dispatcher no longer owns the row, so the #969 re-drive pass
    /// corrects it here with the exact operation id.
    ///
    /// The guard ([`COMPLETE_CREATE_EFFECT_FAILED_STATUS_SQL`]) is the exact
    /// operation id plus this VM, the create-family operation type, and the
    /// submit-acked `Succeeded` source status. A replay (already `Failed`)
    /// matches no row and releases nothing; any non-`Succeeded` row is
    /// excluded, so an in-flight row (the dispatcher's to settle) is never
    /// rewritten.
    ///
    /// The release predicate and generation-minting detach are identical to
    /// [`Self::complete_create_vm_failed`] (#1005): only a `Pending` boot
    /// volume with no `volume_observed_state` row is detached. Observed or
    /// already-non-Pending storage stays attached under the #792 retention
    /// contract.
    ///
    /// #1036: a `BOOT_DID_NOT_EXECUTE` correction likewise releases nothing:
    /// the VMM and its storage were materialised before the boot failed, and
    /// the agent retains the handles for delete.
    pub async fn complete_create_effect_failed(
        &self,
        input: &OperationStatusUpdateInput,
        vm_id: &str,
    ) -> Result<CreateVmFailureCompletion, StoreError> {
        if input.status != OperationStatus::Failed {
            return Err(StoreError::InvalidConfiguration {
                reason: format!(
                    "complete_create_effect_failed requires Failed, got {}",
                    input.status.as_str()
                ),
            });
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let updated = sqlx::query(COMPLETE_CREATE_EFFECT_FAILED_STATUS_SQL)
            .bind(input.operation_id.as_str())
            .bind(vm_id)
            .bind(input.status.as_str())
            .bind(&input.error_code)
            .bind(&input.error_message)
            .bind(
                input
                    .observed_generation
                    .map(generation_to_i64)
                    .transpose()?,
            )
            .bind(&input.updated_by)
            .bind(input.updated_unix_ms)
            .execute(&mut *tx)
            .await?;

        if updated.rows_affected() == 0 {
            // Already corrected (replay), not a create-family row for this
            // VM, still in flight, or another writer won. Release nothing.
            tx.rollback().await?;
            return Ok(CreateVmFailureCompletion {
                status_applied: false,
                detached_volumes: 0,
            });
        }

        let detached_volumes = if create_may_release_boot_volumes(input.error_code.as_deref()) {
            Self::release_unmaterialized_create_volumes(
                &mut tx,
                vm_id,
                input.updated_by.as_deref(),
                input.updated_unix_ms,
            )
            .await?
        } else {
            // #1036: the boot ran after the VMM and storage were materialised
            // and failed. The agent retains the handles; do not detach the
            // boot volume behind it.
            0
        };

        tx.commit().await?;
        Ok(CreateVmFailureCompletion {
            status_applied: true,
            detached_volumes,
        })
    }

    /// Terminalize a succeeded `DetachVolume`/`DeleteVolume` and converge the
    /// volume's observed row in the same transaction.
    ///
    /// The agent stops reporting a detached volume from `vm_attachments` and
    /// a deleted volume from every source, so this completion is the only
    /// observation the control plane can record for it. Without it the
    /// observed row keeps the pre-mutation status (for example
    /// `Attached/healthy`) at the new generation and drift reads zero — a
    /// false convergence hiding a detach/delete that never happened.
    ///
    /// Returns `false` when the guarded status update matched no row: a
    /// concurrent writer already terminalized the operation, so this call did
    /// not perform the transition and must not stamp the observed row.
    pub async fn complete_volume_mutation_succeeded(
        &self,
        input: &OperationStatusUpdateInput,
        operation_type: &str,
        volume_id: &str,
        observed_generation: Option<Generation>,
        runtime_status: &str,
    ) -> Result<bool, StoreError> {
        if input.status != OperationStatus::Succeeded {
            return Err(StoreError::InvalidConfiguration {
                reason: format!(
                    "complete_volume_mutation_succeeded requires Succeeded, got {}",
                    input.status.as_str()
                ),
            });
        }

        let mut tx = self.pool.begin().await?;
        let updated = sqlx::query(COMPLETE_VOLUME_OPERATION_STATUS_SQL)
            .bind(input.operation_id.as_str())
            .bind(operation_type)
            .bind(volume_id)
            .bind(input.status.as_str())
            .bind(&input.error_code)
            .bind(&input.error_message)
            .bind(
                input
                    .observed_generation
                    .map(generation_to_i64)
                    .transpose()?,
            )
            .bind(&input.updated_by)
            .bind(input.updated_unix_ms)
            .execute(&mut *tx)
            .await?;

        if updated.rows_affected() == 0 {
            tx.rollback().await?;
            return Ok(false);
        }

        if let Some(generation) = observed_generation {
            sqlx::query(CONVERGE_VOLUME_OBSERVED_STATE_SQL)
                .bind(volume_id)
                .bind(generation_to_i64(generation)?)
                .bind(runtime_status)
                .execute(&mut *tx)
                .await?;
        }

        tx.commit().await?;
        Ok(true)
    }

    /// #938: anchor a core-managed async operation's execution-observation
    /// window.
    ///
    /// Call this on the FIRST `in_progress` ack, never at claim time: a claim
    /// can spend its time in retry backoff or waiting for an unreachable
    /// agent, and that queue time must not count against the executor's poll
    /// window. The `started_at IS NULL` (or legacy empty-string) guard makes
    /// the first observation win, so a re-dispatch can neither reset nor
    /// extend the bound.
    pub async fn mark_started_once(
        &self,
        operation_id: &OperationId,
        started_at: &str,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE operations SET started_at = ?2 \
             WHERE operation_id = ?1 AND (started_at IS NULL OR started_at = '') \
               AND status IN ('Accepted', 'Running', 'RetryPending')",
        )
        .bind(operation_id.as_str())
        .bind(started_at)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn mark_for_retry(
        &self,
        operation_id: &OperationId,
        retry_count: i32,
        next_retry_at: &str,
        error_message: &str,
        updated_unix_ms: i64,
    ) -> Result<(), StoreError> {
        sqlx::query(
            r#"UPDATE operations SET
                status = 'RetryPending',
                retry_count = $2,
                next_retry_at = $3,
                error_message = $4,
                updated_by = 'orchestrator',
                updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $5 / 1000.0, 'unixepoch')
            WHERE operation_id = $1
              -- Resurrecting the transient `Failed/AGENT_REJECTED` row that
              -- a dispatch failure writes is the existing retry contract.
              -- A `Failed/NODE_REMOVED` row is terminal: the node is gone and
              -- retrying can never succeed.
              AND (
                  status IN ('Accepted', 'Running', 'RetryPending')
                  OR (status = 'Failed' AND COALESCE(error_code, '') != 'NODE_REMOVED')
              )"#,
        )
        .bind(operation_id.as_str())
        .bind(retry_count)
        .bind(next_retry_at)
        .bind(error_message)
        .bind(updated_unix_ms)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// #988 round 2: record a retryable dispatch failure as a single
    /// `RetryPending` transition.
    ///
    /// This replaces the old two-step `Failed/AGENT_REJECTED` then
    /// `mark_for_retry` sequence. Only one durable write exists, so no crash
    /// window can leave a terminal row that the claim predicates never select
    /// again with its snapshot marker still set. Returns whether an active (or
    /// legacy stranded `Failed`) row transitioned.
    pub async fn mark_dispatch_failure_for_retry(
        &self,
        operation_id: &OperationId,
        retry_count: i32,
        next_retry_at: &str,
        error_code: &str,
        error_message: &str,
        updated_unix_ms: i64,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(MARK_DISPATCH_FAILURE_FOR_RETRY_SQL)
            .bind(operation_id.as_str())
            .bind(retry_count)
            .bind(next_retry_at)
            .bind(error_code)
            .bind(error_message)
            .bind(updated_unix_ms)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }
}

/// Shared body of the atomic terminal-status + snapshot-marker clear.
///
/// Runs on the caller's connection so the public wrappers can choose a
/// one-shot `BEGIN IMMEDIATE` transaction (pool paths) or an already-open
/// transaction without acquiring a second connection.
#[allow(clippy::too_many_arguments)] // mirrors the public ownership tuple
async fn complete_terminal_and_clear_snapshot_intent_in(
    conn: &mut SqliteConnection,
    input: &OperationStatusUpdateInput,
    operation_type: &str,
    volume_id: Option<&str>,
    snapshot_name: Option<&str>,
    guard: TerminalStatusGuard,
    revert: Option<&VolumeTopologyRevert<'_>>,
) -> Result<TerminalCompletion, StoreError> {
    let sql = match guard {
        TerminalStatusGuard::ActiveOnly => COMPLETE_OPERATION_IF_ACTIVE_SQL,
        TerminalStatusGuard::Unconditional => UPDATE_OPERATION_STATUS_SQL,
    };
    let status_applied = sqlx::query(sql)
        .bind(input.operation_id.as_str())
        .bind(input.status.as_str())
        .bind(&input.error_code)
        .bind(&input.error_message)
        .bind(
            input
                .observed_generation
                .map(generation_to_i64)
                .transpose()?,
        )
        .bind(&input.updated_by)
        .bind(input.updated_unix_ms)
        .execute(&mut *conn)
        .await?
        .rows_affected()
        > 0;
    if status_applied {
        // Failure-only: a successful Attach/Detach already persisted the
        // intended `attached_vm_id` at accept time, so applying the revert on
        // `Succeeded` would undo the real topology (clear a fresh attach or
        // re-attach a detached volume). The orchestrator also stops passing a
        // revert for success; enforcing it here keeps the invariant local to
        // the store.
        if input.status != OperationStatus::Succeeded {
            if let Some(revert) = revert {
                sqlx::query(
                    "UPDATE volume_desired_state SET attached_vm_id = ?1 \
                     WHERE volume_id = ?2 AND desired_generation = ?3",
                )
                .bind(revert.attached_vm_id)
                .bind(revert.volume_id)
                .bind(revert.desired_generation)
                .execute(&mut *conn)
                .await?;
            }
        }
    }

    // Conditional clear: only a winning terminal writer may touch the marker,
    // and only when it can prove ownership (literal + owning operation id +
    // name). A 0-row CAS means someone else owns the marker and must never
    // roll back a legitimate terminal status write.
    let snapshot_intent = match (
        snapshot_op_for_operation_type(operation_type),
        volume_id,
        status_applied,
    ) {
        (None, _, _) | (_, None, _) => SnapshotIntentClear::NotOwned,
        (Some(_), Some(_), false) => SnapshotIntentClear::StatusNotApplied,
        (Some(marker), Some(volume_id), true) => {
            match snapshot_name.filter(|name| !name.is_empty()) {
                None => SnapshotIntentClear::MissingSnapshotName,
                Some(snapshot_name) => {
                    let cleared = sqlx::query(CLEAR_VOLUME_SNAPSHOT_INTENT_SQL)
                        .bind(volume_id)
                        .bind(marker)
                        .bind(input.operation_id.as_str())
                        .bind(snapshot_name)
                        .execute(&mut *conn)
                        .await?;
                    if cleared.rows_affected() > 0 {
                        SnapshotIntentClear::Cleared
                    } else {
                        SnapshotIntentClear::NotMatched
                    }
                }
            }
        }
    };
    Ok(TerminalCompletion {
        status_applied,
        snapshot_intent,
    })
}

#[derive(Clone)]
pub struct OperationCreateInput {
    pub operation_id: OperationId,
    pub idempotency_key: String,
    pub resource_kind: ResourceKind,
    pub resource_id: Option<ResourceId>,
    pub operation_type: String,
    pub status: OperationStatus,
    pub requested_by: Option<String>,
    pub updated_by: Option<String>,
    pub desired_generation: Option<Generation>,
    pub observed_generation: Option<Generation>,
    pub correlation_id: Option<String>,
    pub requested_unix_ms: i64,
}

/// Idempotency-key source for an operation whose generation is reserved by
/// the store inside the INSERT transaction (#972).
pub enum AutoOperationKey {
    /// Known before allocation. Pre-checked inside the transaction, so an
    /// idempotent replay neither reserves nor burns a generation. Used when
    /// the caller supplied `meta.operation_id` (key `request:<id>`).
    Fixed(String),
    /// Built from the reserved generation (the per-request shape used when
    /// the caller supplied no operation id). Every call reserves a fresh
    /// number, so a duplicate key cannot occur.
    PerGeneration(Box<dyn FnOnce(Generation) -> String + Send>),
}

/// An operation INSERT that reserves its desired generation in the same
/// transaction (#972). Mirrors [`OperationCreateInput`] minus the key and
/// generation, which the allocator owns.
#[derive(Clone)]
pub struct AutoOperationCreateInput {
    pub operation_id: OperationId,
    pub resource_kind: ResourceKind,
    pub resource_id: Option<ResourceId>,
    pub operation_type: String,
    pub status: OperationStatus,
    pub requested_by: Option<String>,
    pub updated_by: Option<String>,
    pub observed_generation: Option<Generation>,
    pub correlation_id: Option<String>,
    pub requested_unix_ms: i64,
}

#[derive(Clone)]
pub struct OperationStatusUpdateInput {
    pub operation_id: OperationId,
    pub status: OperationStatus,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub observed_generation: Option<Generation>,
    pub updated_by: Option<String>,
    pub updated_unix_ms: i64,
}

/// The desired-topology revert paired with a terminal Attach/Detach failure.
/// `attached_vm_id` is the value to restore (the attachment before the
/// optimistic accept write), not necessarily `NULL`.
#[derive(Debug, Clone, Copy)]
pub struct VolumeTopologyRevert<'a> {
    pub volume_id: &'a str,
    pub desired_generation: i64,
    pub attached_vm_id: Option<&'a str>,
}

/// Parse the attachment an Attach/Detach operation's correlation id says to
/// restore after a terminal failure.
///
/// Returns `None` when the operation kind is not a volume topology mutation or
/// the row carries no correlation. The inner `Option` is the `attached_vm_id`
/// to restore: `Some(None)` restores "detached" (a failed attach with no prior
/// attachment), `Some(Some(vm))` restores that VM (a failed attach-to-B over A
/// or a failed detach of an attachment the runtime still holds).
///
/// One parser serves both the orchestrator's terminal transitions and the
/// node-removal transaction, so the two cannot drift.
pub fn volume_topology_revert_target<'a>(
    operation_type: &str,
    correlation_id: Option<&'a str>,
) -> Option<Option<&'a str>> {
    let correlation = correlation_id?;
    match operation_type {
        "AttachVolume" => Some(
            correlation
                .split(':')
                .find_map(|segment| segment.strip_prefix("prev="))
                .filter(|previous| !previous.is_empty()),
        ),
        "DetachVolume" => Some(
            correlation
                .strip_prefix("vm=")
                .and_then(|rest| rest.split(':').next())
                .filter(|vm_id| !vm_id.is_empty()),
        ),
        _ => None,
    }
}

#[derive(Clone)]
pub struct OperationReceipt {
    pub operation_id: OperationId,
    pub status: OperationStatus,
    /// The journaled operation's RPC type and resource. A replay must be the
    /// same RPC on the same resource: the caller-supplied
    /// `meta.operation_id` key (`request:<id>`) is type-agnostic, so the
    /// accept path refuses a receipt whose type/resource differ from the
    /// request before it persists anything.
    pub operation_type: String,
    pub resource_id: Option<ResourceId>,
    /// `true` when this call journaled a NEW operation; `false` when the
    /// idempotency key already existed and the receipt describes the
    /// earlier request's operation (an idempotent replay). Callers that
    /// re-run intent persistence on replay use this to distinguish their
    /// own earlier materialization from a racing different request
    /// (#384 clone target materialization).
    pub created: bool,
}

fn generation_to_i64(generation: Generation) -> Result<i64, StoreError> {
    i64::try_from(generation.get()).map_err(|e| StoreError::InvalidConfiguration {
        reason: format!("generation out of range for bigint column: {e}"),
    })
}

/// Look up a recorded operation by idempotency key inside the allocator's
/// transaction (#972).
async fn select_operation_by_key(
    conn: &mut SqliteConnection,
    idempotency_key: &str,
) -> Result<Option<(String, String, Option<i64>, String, Option<String>)>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT operation_id, status, desired_generation, operation_type, resource_id \
         FROM operations WHERE idempotency_key = $1",
    )
    .bind(idempotency_key)
    .fetch_optional(conn)
    .await?)
}

/// Description of an already-recorded auto-generation operation.
fn auto_replay_receipt(
    row: (String, String, Option<i64>, String, Option<String>),
) -> Result<(OperationReceipt, Generation), StoreError> {
    let (operation_id, status, desired_generation, operation_type, resource_id) = row;
    let generation = desired_generation.ok_or_else(|| StoreError::InvalidConfiguration {
        reason: format!(
            "auto-generation replay for operation '{operation_id}' has no recorded generation"
        ),
    })?;
    let generation = u64::try_from(generation).map_err(|_| StoreError::InvalidConfiguration {
        reason: format!("recorded generation for operation '{operation_id}' is negative"),
    })?;
    Ok((
        OperationReceipt {
            operation_id: OperationId::new(operation_id).map_err(|e| {
                StoreError::InvalidConfiguration {
                    reason: e.to_string(),
                }
            })?,
            status: status
                .parse()
                .map_err(|e: _| StoreError::InvalidConfiguration {
                    reason: format!("invalid operation status in database: {e}"),
                })?,
            operation_type,
            resource_id: resource_id.map(ResourceId::new).transpose().map_err(|e| {
                StoreError::InvalidConfiguration {
                    reason: format!("invalid operation resource id in database: {e}"),
                }
            })?,
            created: false,
        },
        Generation::new(generation),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::create_test_pool;

    const VM_ID: &str = "vm-delete-guard";

    async fn seed_delete_case(pool: &StorePool, operation_status: &str) {
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ($1, $1)")
            .bind(VM_ID)
            .execute(pool)
            .await
            .expect("seed vm");
        sqlx::query(
            "INSERT INTO volumes (volume_id, display_name, capacity_bytes) \
             VALUES ('vol-delete-guard', 'vol', 1024)",
        )
        .execute(pool)
        .await
        .expect("seed volume");
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-delete-guard', 5, 'Attached', $1)",
        )
        .bind(VM_ID)
        .execute(pool)
        .await
        .expect("seed attachment");
        sqlx::query("INSERT INTO vm_desired_state (vm_id, desired_generation) VALUES ($1, 42)")
            .bind(VM_ID)
            .execute(pool)
            .await
            .expect("seed vm desired state");
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, health_status, last_error) \
             VALUES ($1, 2, 'Running', 'Healthy', 'stale')",
        )
        .bind(VM_ID)
        .execute(pool)
        .await
        .expect("seed vm observed state");
        sqlx::query(
            r#"INSERT INTO operations
               (operation_id, idempotency_key, resource_kind, resource_id,
                operation_type, status, requested_by, desired_generation,
                requested_at, created_at, updated_at)
               VALUES ('op-delete-guard', 'op-delete-guard', 'vm', $1,
                       'DeleteVm', $2, 'tester', 1,
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .bind(VM_ID)
        .bind(operation_status)
        .execute(pool)
        .await
        .expect("seed operation");
    }

    fn completion_input() -> OperationStatusUpdateInput {
        OperationStatusUpdateInput {
            operation_id: OperationId::new("op-delete-guard".to_string()).expect("operation id"),
            status: OperationStatus::Succeeded,
            error_code: None,
            error_message: None,
            observed_generation: None,
            updated_by: Some("tester".to_string()),
            updated_unix_ms: 1_000,
        }
    }

    async fn attached_vm(pool: &StorePool) -> Option<String> {
        sqlx::query_scalar("SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = ?")
            .bind("vol-delete-guard")
            .fetch_one(pool)
            .await
            .expect("read attachment")
    }

    async fn volume_desired_generation(pool: &StorePool, volume_id: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT desired_generation FROM volume_desired_state WHERE volume_id = ?",
        )
        .bind(volume_id)
        .fetch_one(pool)
        .await
        .expect("read volume desired generation")
    }

    async fn operation_status(pool: &StorePool) -> String {
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
            .bind("op-delete-guard")
            .fetch_one(pool)
            .await
            .expect("read status")
    }

    async fn observed_state(pool: &StorePool) -> (String, i64, Option<String>, Option<String>) {
        sqlx::query_as(
            "SELECT runtime_status, observed_generation, health_status, last_error \
             FROM vm_observed_state WHERE vm_id = ?",
        )
        .bind(VM_ID)
        .fetch_one(pool)
        .await
        .expect("read observed state")
    }

    async fn volume_observed_state(pool: &StorePool) -> (String, i64, Option<String>) {
        sqlx::query_as(
            "SELECT runtime_status, observed_generation, health_status \
             FROM volume_observed_state WHERE volume_id = 'vol-delete-guard'",
        )
        .fetch_one(pool)
        .await
        .expect("read volume observed state")
    }

    /// #792 review: a completion attempt against an operation that is no
    /// longer in a non-terminal source state must not detach volumes — that
    /// call did not win the terminal transition.
    #[tokio::test]
    async fn guarded_completion_refuses_failed_or_already_succeeded_operation() {
        for terminal in ["Failed", "Succeeded"] {
            let pool = create_test_pool().await;
            seed_delete_case(&pool, terminal).await;
            let repo = OperationRepository::new(pool.clone());

            let cleared = repo
                .complete_delete_vm_succeeded(&completion_input(), VM_ID)
                .await
                .expect("guarded completion is a safe no-op");
            assert_eq!(cleared, 0, "{terminal}: no row updated, nothing detached");
            assert_eq!(
                attached_vm(&pool).await.as_deref(),
                Some(VM_ID),
                "{terminal}: the volume attachment must survive"
            );
            assert_eq!(
                operation_status(&pool).await,
                terminal,
                "{terminal}: the terminal status must not be rewritten"
            );
            assert_eq!(
                observed_state(&pool).await,
                (
                    "Running".to_string(),
                    2,
                    Some("Healthy".to_string()),
                    Some("stale".to_string())
                ),
                "{terminal}: the no-op must not stamp the observed row"
            );
        }
    }

    /// The normal path still marks the operation Succeeded and detaches the
    /// volume in one transaction.
    #[tokio::test]
    async fn guarded_completion_detaches_on_the_normal_path() {
        let pool = create_test_pool().await;
        seed_delete_case(&pool, "Running").await;
        let repo = OperationRepository::new(pool.clone());

        let cleared = repo
            .complete_delete_vm_succeeded(&completion_input(), VM_ID)
            .await
            .expect("completion");
        assert_eq!(cleared, 1, "the VM's one attachment is detached");
        assert_eq!(attached_vm(&pool).await, None);
        assert_eq!(operation_status(&pool).await, "Succeeded");
        let completed_at: Option<String> =
            sqlx::query_scalar("SELECT completed_at FROM operations WHERE operation_id = ?")
                .bind("op-delete-guard")
                .fetch_one(&pool)
                .await
                .expect("read completed_at");
        assert!(
            completed_at.is_some(),
            "the terminal write sets completed_at"
        );
        assert_eq!(
            observed_state(&pool).await,
            ("Deleted".to_string(), 42, None, None),
            "the tombstone's observed row is stamped and converged"
        );
        let desired_generation = volume_desired_generation(&pool, "vol-delete-guard").await;
        assert!(
            desired_generation > 5,
            "the detach must reserve above the volume's previous generation: {desired_generation}"
        );
        assert_eq!(
            volume_observed_state(&pool).await,
            ("Available".to_string(), desired_generation, None),
            "the retained volume's observed row is converged to the detach generation (#876)"
        );
    }

    /// #972: each retained volume gets its own allocated generation inside the
    /// delete transaction, so a detach cannot land below a concurrent
    /// acceptance and two volumes never share a number.
    #[tokio::test]
    async fn completion_reserves_a_unique_generation_per_retained_volume() {
        let pool = create_test_pool().await;
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ($1, $1)")
            .bind(VM_ID)
            .execute(&pool)
            .await
            .expect("seed vm");
        for volume_id in ["vol-detach-a", "vol-detach-b"] {
            sqlx::query(
                "INSERT INTO volumes (volume_id, display_name, capacity_bytes) \
                 VALUES ($1, $1, 1024)",
            )
            .bind(volume_id)
            .execute(&pool)
            .await
            .expect("seed volume");
            sqlx::query(
                "INSERT INTO volume_desired_state \
                 (volume_id, desired_generation, desired_status, attached_vm_id) \
                 VALUES ($1, 5, 'Attached', $2)",
            )
            .bind(volume_id)
            .bind(VM_ID)
            .execute(&pool)
            .await
            .expect("seed attachment");
        }
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, requested_by, desired_generation) \
             VALUES ('op-delete-guard', 'op-delete-guard', 'vm', $1, 'DeleteVm', 'Running', 'tester', 1)",
        )
        .bind(VM_ID)
        .execute(&pool)
        .await
        .expect("seed operation");

        let repo = OperationRepository::new(pool.clone());
        let cleared = repo
            .complete_delete_vm_succeeded(&completion_input(), VM_ID)
            .await
            .expect("completion");
        assert_eq!(cleared, 2, "both attached volumes are detached");

        let a = volume_desired_generation(&pool, "vol-detach-a").await;
        let b = volume_desired_generation(&pool, "vol-detach-b").await;
        assert!(
            a > 5 && b > 5,
            "both generations must beat the previous 5: {a}, {b}"
        );
        assert_ne!(a, b, "each retained volume must get a unique generation");
        for (volume_id, expected) in [("vol-detach-a", a), ("vol-detach-b", b)] {
            let observed: (String, i64, Option<String>) = sqlx::query_as(
                "SELECT runtime_status, observed_generation, health_status \
                 FROM volume_observed_state WHERE volume_id = ?",
            )
            .bind(volume_id)
            .fetch_one(&pool)
            .await
            .expect("read volume observed state");
            assert_eq!(
                observed,
                ("Available".to_string(), expected, None),
                "{volume_id}: observed state must converge to the allocated detach generation"
            );
        }
    }

    /// #876: a pre-existing observed row for the retained volume is moved to
    /// the detach generation too; a stale row must not leave permanent drift.
    #[tokio::test]
    async fn completion_converges_an_existing_volume_observed_row() {
        let pool = create_test_pool().await;
        seed_delete_case(&pool, "Running").await;
        sqlx::query(
            "INSERT INTO volume_observed_state \
             (volume_id, observed_generation, runtime_status, health_status) \
             VALUES ('vol-delete-guard', 2, 'Attached', 'Healthy')",
        )
        .execute(&pool)
        .await
        .expect("seed stale volume observed state");
        let repo = OperationRepository::new(pool.clone());

        repo.complete_delete_vm_succeeded(&completion_input(), VM_ID)
            .await
            .expect("completion");

        let desired_generation = volume_desired_generation(&pool, "vol-delete-guard").await;
        assert!(
            desired_generation > 2,
            "the detach must reserve above the stale observed generation: {desired_generation}"
        );
        assert_eq!(
            volume_observed_state(&pool).await,
            ("Available".to_string(), desired_generation, None),
            "the retained volume's stale observed row is converged"
        );
    }

    const CREATE_VM_ID: &str = "vm-create-failed";

    async fn seed_create_failed_case(pool: &StorePool, operation_status: &str) {
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ($1, $1)")
            .bind(CREATE_VM_ID)
            .execute(pool)
            .await
            .expect("seed vm");
        sqlx::query(
            r#"INSERT INTO operations
               (operation_id, idempotency_key, resource_kind, resource_id,
                operation_type, status, requested_by, desired_generation,
                requested_at, created_at, updated_at)
               VALUES ('op-create-fail', 'op-create-fail', 'vm', $1,
                       'CreateVm', $2, 'tester', 1,
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .bind(CREATE_VM_ID)
        .bind(operation_status)
        .execute(pool)
        .await
        .expect("seed create operation");
    }

    async fn seed_create_attached_volume(pool: &StorePool, volume_id: &str, desired_status: &str) {
        sqlx::query(
            "INSERT INTO volumes (volume_id, display_name, capacity_bytes) \
             VALUES ($1, $1, 2147483648)",
        )
        .bind(volume_id)
        .execute(pool)
        .await
        .expect("seed volume");
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ($1, 5, $2, $3)",
        )
        .bind(volume_id)
        .bind(desired_status)
        .bind(CREATE_VM_ID)
        .execute(pool)
        .await
        .expect("seed attachment");
    }

    fn create_failure_input() -> OperationStatusUpdateInput {
        OperationStatusUpdateInput {
            operation_id: OperationId::new("op-create-fail".to_string()).expect("operation id"),
            status: OperationStatus::Failed,
            error_code: Some("INVALID_REQUEST".to_string()),
            error_message: Some("requested size_bytes is smaller than the seed".to_string()),
            observed_generation: None,
            updated_by: Some("tester".to_string()),
            updated_unix_ms: 1_000,
        }
    }

    fn create_failure_input_with_code(error_code: &str) -> OperationStatusUpdateInput {
        let mut input = create_failure_input();
        input.error_code = Some(error_code.to_string());
        input.error_message = Some(format!("{error_code} create failure"));
        input
    }

    async fn create_volume_row(pool: &StorePool, volume_id: &str) -> (Option<String>, String, i64) {
        sqlx::query_as(
            "SELECT attached_vm_id, desired_status, desired_generation \
             FROM volume_desired_state WHERE volume_id = ?",
        )
        .bind(volume_id)
        .fetch_one(pool)
        .await
        .expect("read volume row")
    }

    /// #1005: a never-materialised boot volume (`Pending`, no observed row)
    /// is detached at a freshly reserved generation in the same transaction
    /// as the failed terminal write.
    #[tokio::test]
    async fn complete_create_vm_failed_detaches_pending_unobserved_boot_volume() {
        let pool = create_test_pool().await;
        seed_create_failed_case(&pool, "Running").await;
        seed_create_attached_volume(&pool, "vol-boot-failed", "Pending").await;
        let repo = OperationRepository::new(pool.clone());

        let completion = repo
            .complete_create_vm_failed(&create_failure_input(), CREATE_VM_ID)
            .await
            .expect("create failure completion");
        assert!(completion.status_applied, "this call won the transition");
        assert_eq!(completion.detached_volumes, 1);

        let (status, error_code, completed_at): (String, Option<String>, Option<String>) =
            sqlx::query_as(
                "SELECT status, error_code, completed_at FROM operations \
                 WHERE operation_id = 'op-create-fail'",
            )
            .fetch_one(&pool)
            .await
            .expect("read operation");
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("INVALID_REQUEST"));
        assert!(
            completed_at.is_some(),
            "the terminal write stamps completion"
        );

        let (attached, desired_status, generation) =
            create_volume_row(&pool, "vol-boot-failed").await;
        assert_eq!(attached, None, "the boot volume no longer points at the VM");
        assert_eq!(desired_status, "Detached");
        assert!(
            generation > 5,
            "the release must reserve above the volume's previous generation: {generation}"
        );
        let observed: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM volume_observed_state WHERE volume_id = 'vol-boot-failed'",
        )
        .fetch_one(&pool)
        .await
        .expect("count observed rows");
        assert_eq!(
            observed, 0,
            "a never-materialised volume gets no observation"
        );
    }

    /// #1005/#792: observed storage and already-non-Pending storage are real
    /// volumes the operator created; a failed create must not detach them.
    #[tokio::test]
    async fn complete_create_vm_failed_keeps_observed_and_non_pending_volumes_attached() {
        let pool = create_test_pool().await;
        seed_create_failed_case(&pool, "Running").await;
        seed_create_attached_volume(&pool, "vol-boot-failed", "Pending").await;
        seed_create_attached_volume(&pool, "vol-observed", "Pending").await;
        seed_create_attached_volume(&pool, "vol-materialised", "Attached").await;
        sqlx::query(
            "INSERT INTO volume_observed_state \
             (volume_id, observed_generation, runtime_status, attached_vm_id) \
             VALUES ('vol-observed', 5, 'Attached', $1)",
        )
        .bind(CREATE_VM_ID)
        .execute(&pool)
        .await
        .expect("seed observed volume");
        let repo = OperationRepository::new(pool.clone());

        let completion = repo
            .complete_create_vm_failed(&create_failure_input(), CREATE_VM_ID)
            .await
            .expect("create failure completion");
        assert_eq!(
            completion.detached_volumes, 1,
            "only the pending, never-observed boot volume is released"
        );

        let (attached, status, _) = create_volume_row(&pool, "vol-boot-failed").await;
        assert_eq!((attached.as_deref(), status.as_str()), (None, "Detached"));

        for (volume_id, expected_status) in [
            ("vol-observed", "Pending"),
            ("vol-materialised", "Attached"),
        ] {
            let (attached, status, generation) = create_volume_row(&pool, volume_id).await;
            assert_eq!(
                (attached.as_deref(), status.as_str(), generation),
                (Some(CREATE_VM_ID), expected_status, 5),
                "{volume_id}: real storage must stay attached unchanged"
            );
        }
    }

    /// #1036/#1005: a boot failure is POST-materialisation — the Core runtime
    /// already created the VMM and attached/open the storage, and retains the
    /// handles for delete. The accept-time completion must record the failure
    /// but keep the `Pending`/unobserved boot volume attached so the later
    /// delete can drain it; releasing it would detach storage the agent still
    /// owns.
    #[tokio::test]
    async fn complete_create_vm_failed_keeps_boot_volume_for_boot_did_not_execute() {
        let pool = create_test_pool().await;
        seed_create_failed_case(&pool, "Running").await;
        seed_create_attached_volume(&pool, "vol-boot-materialised", "Pending").await;
        let repo = OperationRepository::new(pool.clone());

        let completion = repo
            .complete_create_vm_failed(
                &create_failure_input_with_code(BOOT_DID_NOT_EXECUTE_ERROR_CODE),
                CREATE_VM_ID,
            )
            .await
            .expect("create failure completion");
        assert!(completion.status_applied, "this call won the transition");
        assert_eq!(
            completion.detached_volumes, 0,
            "a post-materialisation boot failure must not release the boot volume"
        );

        let (status, error_code): (String, Option<String>) = sqlx::query_as(
            "SELECT status, error_code FROM operations WHERE operation_id = 'op-create-fail'",
        )
        .fetch_one(&pool)
        .await
        .expect("read operation");
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some(BOOT_DID_NOT_EXECUTE_ERROR_CODE));

        let (attached, desired_status, generation) =
            create_volume_row(&pool, "vol-boot-materialised").await;
        assert_eq!(
            (attached.as_deref(), desired_status.as_str(), generation),
            (Some(CREATE_VM_ID), "Pending", 5),
            "the materialised boot volume stays attached and unminted for delete"
        );
    }

    /// #1036/#1005: generic failures still prove nothing was materialised and
    /// keep the existing release behavior.
    #[tokio::test]
    async fn complete_create_vm_failed_releases_boot_volume_for_generic_internal_failure() {
        let pool = create_test_pool().await;
        seed_create_failed_case(&pool, "Running").await;
        seed_create_attached_volume(&pool, "vol-boot-unmaterialised", "Pending").await;
        let repo = OperationRepository::new(pool.clone());

        let completion = repo
            .complete_create_vm_failed(&create_failure_input_with_code("INTERNAL"), CREATE_VM_ID)
            .await
            .expect("create failure completion");
        assert!(completion.status_applied);
        assert_eq!(completion.detached_volumes, 1);

        let (attached, desired_status, generation) =
            create_volume_row(&pool, "vol-boot-unmaterialised").await;
        assert_eq!(attached, None, "the boot volume no longer points at the VM");
        assert_eq!(desired_status, "Detached");
        assert!(generation > 5, "the release mints a fresh generation");
    }

    /// #1005: a terminal writer that lost the race (the operation is already
    /// terminal) must not detach anything or report a detach.
    #[tokio::test]
    async fn complete_create_vm_failed_lost_race_detaches_nothing() {
        let pool = create_test_pool().await;
        seed_create_failed_case(&pool, "Failed").await;
        seed_create_attached_volume(&pool, "vol-boot-failed", "Pending").await;
        let repo = OperationRepository::new(pool.clone());

        let completion = repo
            .complete_create_vm_failed(&create_failure_input(), CREATE_VM_ID)
            .await
            .expect("a losing completion is a safe no-op");
        assert!(!completion.status_applied);
        assert_eq!(completion.detached_volumes, 0);

        let (attached, desired_status, generation) =
            create_volume_row(&pool, "vol-boot-failed").await;
        assert_eq!(attached.as_deref(), Some(CREATE_VM_ID));
        assert_eq!(desired_status, "Pending");
        assert_eq!(generation, 5, "a losing writer must not mint a generation");
        let status: String = sqlx::query_scalar(
            "SELECT status FROM operations WHERE operation_id = 'op-create-fail'",
        )
        .fetch_one(&pool)
        .await
        .expect("read operation status");
        assert_eq!(status, "Failed", "the terminal row is not rewritten");
    }

    /// #1015: a core-managed create is submit-acked `Succeeded` before the
    /// effect runs. When the effect fails, correcting that exact row must also
    /// release the never-materialised boot volume in the same transaction.
    #[tokio::test]
    async fn complete_create_effect_failed_releases_never_materialised_boot_volume() {
        let pool = create_test_pool().await;
        seed_create_failed_case(&pool, "Succeeded").await;
        seed_create_attached_volume(&pool, "vol-boot-failed", "Pending").await;
        let repo = OperationRepository::new(pool.clone());

        let completion = repo
            .complete_create_effect_failed(&create_failure_input(), CREATE_VM_ID)
            .await
            .expect("create effect failure completion");
        assert!(completion.status_applied, "this call won the correction");
        assert_eq!(completion.detached_volumes, 1);

        let (status, error_code, completed_at): (String, Option<String>, Option<String>) =
            sqlx::query_as(
                "SELECT status, error_code, completed_at FROM operations \
                 WHERE operation_id = 'op-create-fail'",
            )
            .fetch_one(&pool)
            .await
            .expect("read operation");
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("INVALID_REQUEST"));
        assert!(completed_at.is_some(), "the correction stamps completion");

        let (attached, desired_status, generation) =
            create_volume_row(&pool, "vol-boot-failed").await;
        assert_eq!(attached, None, "the boot volume no longer points at the VM");
        assert_eq!(desired_status, "Detached");
        assert!(
            generation > 5,
            "the release must reserve above the volume's previous generation: {generation}"
        );
        let observed: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM volume_observed_state WHERE volume_id = 'vol-boot-failed'",
        )
        .fetch_one(&pool)
        .await
        .expect("count observed rows");
        assert_eq!(
            observed, 0,
            "a never-materialised volume gets no observation"
        );
    }

    /// #1015/#1005: a boot volume with an observed row is real storage; the
    /// correction must not release it.
    #[tokio::test]
    async fn complete_create_effect_failed_keeps_observed_boot_volume_attached() {
        let pool = create_test_pool().await;
        seed_create_failed_case(&pool, "Succeeded").await;
        seed_create_attached_volume(&pool, "vol-unobserved", "Pending").await;
        seed_create_attached_volume(&pool, "vol-observed", "Pending").await;
        sqlx::query(
            "INSERT INTO volume_observed_state \
             (volume_id, observed_generation, runtime_status, attached_vm_id) \
             VALUES ('vol-observed', 5, 'Attached', $1)",
        )
        .bind(CREATE_VM_ID)
        .execute(&pool)
        .await
        .expect("seed observed volume");
        let repo = OperationRepository::new(pool.clone());

        let completion = repo
            .complete_create_effect_failed(&create_failure_input(), CREATE_VM_ID)
            .await
            .expect("create effect failure completion");
        assert_eq!(
            completion.detached_volumes, 1,
            "only the never-observed boot volume is released"
        );

        let (attached, status, _) = create_volume_row(&pool, "vol-unobserved").await;
        assert_eq!((attached.as_deref(), status.as_str()), (None, "Detached"));

        let (attached, status, generation) = create_volume_row(&pool, "vol-observed").await;
        assert_eq!(
            (attached.as_deref(), status.as_str(), generation),
            (Some(CREATE_VM_ID), "Pending", 5),
            "observed storage stays attached unchanged"
        );
    }

    /// #1036/#1015: the correction lane must apply the same materialisation
    /// distinction. A `BOOT_DID_NOT_EXECUTE` terminal failure records the
    /// Failed row but leaves the `Pending`/unobserved boot volume attached for
    /// the delete the agent still owes.
    #[tokio::test]
    async fn complete_create_effect_failed_keeps_boot_volume_for_boot_did_not_execute() {
        let pool = create_test_pool().await;
        seed_create_failed_case(&pool, "Succeeded").await;
        seed_create_attached_volume(&pool, "vol-boot-materialised", "Pending").await;
        let repo = OperationRepository::new(pool.clone());

        let completion = repo
            .complete_create_effect_failed(
                &create_failure_input_with_code(BOOT_DID_NOT_EXECUTE_ERROR_CODE),
                CREATE_VM_ID,
            )
            .await
            .expect("create effect failure completion");
        assert!(completion.status_applied, "this call won the correction");
        assert_eq!(
            completion.detached_volumes, 0,
            "a post-materialisation boot failure must not release the boot volume"
        );

        let (status, error_code): (String, Option<String>) = sqlx::query_as(
            "SELECT status, error_code FROM operations WHERE operation_id = 'op-create-fail'",
        )
        .fetch_one(&pool)
        .await
        .expect("read operation");
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some(BOOT_DID_NOT_EXECUTE_ERROR_CODE));

        let (attached, desired_status, generation) =
            create_volume_row(&pool, "vol-boot-materialised").await;
        assert_eq!(
            (attached.as_deref(), desired_status.as_str(), generation),
            (Some(CREATE_VM_ID), "Pending", 5),
            "the materialised boot volume stays attached and unminted for delete"
        );
    }

    /// #1036/#1015: a replay of the same `BOOT_DID_NOT_EXECUTE` correction is
    /// a no-op and still never releases the attached boot volume.
    #[tokio::test]
    async fn complete_create_effect_failed_boot_did_not_execute_replay_detaches_nothing() {
        let pool = create_test_pool().await;
        seed_create_failed_case(&pool, "Succeeded").await;
        seed_create_attached_volume(&pool, "vol-boot-materialised", "Pending").await;
        let repo = OperationRepository::new(pool.clone());
        let input = create_failure_input_with_code(BOOT_DID_NOT_EXECUTE_ERROR_CODE);

        let first = repo
            .complete_create_effect_failed(&input, CREATE_VM_ID)
            .await
            .expect("first correction");
        assert!(first.status_applied);
        assert_eq!(first.detached_volumes, 0);

        let replay = repo
            .complete_create_effect_failed(&input, CREATE_VM_ID)
            .await
            .expect("a replay is a safe no-op");
        assert!(!replay.status_applied);
        assert_eq!(replay.detached_volumes, 0);

        let (attached, desired_status, generation) =
            create_volume_row(&pool, "vol-boot-materialised").await;
        assert_eq!(
            (attached.as_deref(), desired_status.as_str(), generation),
            (Some(CREATE_VM_ID), "Pending", 5),
            "neither the correction nor its replay may release or re-mint the volume"
        );
    }

    /// #1036/#1015: a generic effect failure still releases a
    /// never-materialised boot volume.
    #[tokio::test]
    async fn complete_create_effect_failed_releases_boot_volume_for_generic_internal_failure() {
        let pool = create_test_pool().await;
        seed_create_failed_case(&pool, "Succeeded").await;
        seed_create_attached_volume(&pool, "vol-boot-unmaterialised", "Pending").await;
        let repo = OperationRepository::new(pool.clone());

        let completion = repo
            .complete_create_effect_failed(
                &create_failure_input_with_code("INTERNAL"),
                CREATE_VM_ID,
            )
            .await
            .expect("create effect failure completion");
        assert!(completion.status_applied);
        assert_eq!(completion.detached_volumes, 1);

        let (attached, desired_status, generation) =
            create_volume_row(&pool, "vol-boot-unmaterialised").await;
        assert_eq!(attached, None, "the boot volume no longer points at the VM");
        assert_eq!(desired_status, "Detached");
        assert!(generation > 5, "the release mints a fresh generation");
    }

    /// #1015: the correction runs on every relevant pass; a replay sees the
    /// row already `Failed`, applies nothing, and does not mint a generation.
    #[tokio::test]
    async fn complete_create_effect_failed_replay_detaches_nothing() {
        let pool = create_test_pool().await;
        seed_create_failed_case(&pool, "Succeeded").await;
        seed_create_attached_volume(&pool, "vol-boot-failed", "Pending").await;
        let repo = OperationRepository::new(pool.clone());

        let first = repo
            .complete_create_effect_failed(&create_failure_input(), CREATE_VM_ID)
            .await
            .expect("first correction");
        assert!(first.status_applied);
        assert_eq!(first.detached_volumes, 1);
        let (_, _, generation_after_release) = create_volume_row(&pool, "vol-boot-failed").await;

        let replay = repo
            .complete_create_effect_failed(&create_failure_input(), CREATE_VM_ID)
            .await
            .expect("a replay is a safe no-op");
        assert!(!replay.status_applied);
        assert_eq!(replay.detached_volumes, 0);

        let (attached, desired_status, generation) =
            create_volume_row(&pool, "vol-boot-failed").await;
        assert_eq!(attached.as_deref(), None);
        assert_eq!(desired_status, "Detached");
        assert_eq!(
            generation, generation_after_release,
            "a replay must not mint another generation"
        );
    }

    /// #1015: only a submit-acked `Succeeded` row is corrected. An in-flight
    /// row belongs to the dispatcher and must never be rewritten or release
    /// its optimistic volume here.
    #[tokio::test]
    async fn complete_create_effect_failed_never_rewrites_an_in_flight_row() {
        let pool = create_test_pool().await;
        seed_create_failed_case(&pool, "Running").await;
        seed_create_attached_volume(&pool, "vol-boot-failed", "Pending").await;
        let repo = OperationRepository::new(pool.clone());

        let completion = repo
            .complete_create_effect_failed(&create_failure_input(), CREATE_VM_ID)
            .await
            .expect("an in-flight row is skipped");
        assert!(!completion.status_applied);
        assert_eq!(completion.detached_volumes, 0);

        let status: String = sqlx::query_scalar(
            "SELECT status FROM operations WHERE operation_id = 'op-create-fail'",
        )
        .fetch_one(&pool)
        .await
        .expect("read operation status");
        assert_eq!(status, "Running");
        let (attached, desired_status, generation) =
            create_volume_row(&pool, "vol-boot-failed").await;
        assert_eq!(
            (attached.as_deref(), desired_status.as_str(), generation),
            (Some(CREATE_VM_ID), "Pending", 5),
            "an in-flight row releases nothing"
        );
    }

    async fn seed_volume_operation(
        pool: &StorePool,
        operation_id: &str,
        operation_type: &str,
        desired_generation: i64,
    ) {
        sqlx::query(
            "INSERT INTO volumes (volume_id, display_name, capacity_bytes) \
             VALUES ('vol-complete', 'vol', 1024)",
        )
        .execute(pool)
        .await
        .expect("seed volume");
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id) \
             VALUES ('vol-complete', $1, 'Attached', NULL)",
        )
        .bind(desired_generation)
        .execute(pool)
        .await
        .expect("seed volume desired state");
        sqlx::query(
            r#"INSERT INTO operations
               (operation_id, idempotency_key, resource_kind, resource_id,
                operation_type, status, requested_by, desired_generation,
                requested_at, created_at, updated_at)
               VALUES ($1, $1, 'volume', 'vol-complete',
                       $2, 'Running', 'tester', $3,
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .bind(operation_id)
        .bind(operation_type)
        .bind(desired_generation)
        .execute(pool)
        .await
        .expect("seed volume operation");
    }

    async fn completed_volume_row(
        pool: &StorePool,
        operation_id: &str,
    ) -> (String, String, i64, Option<String>) {
        let status: String =
            sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
                .bind(operation_id)
                .fetch_one(pool)
                .await
                .expect("read operation status");
        let (runtime, generation, health): (String, i64, Option<String>) = sqlx::query_as(
            "SELECT runtime_status, observed_generation, health_status \
             FROM volume_observed_state WHERE volume_id = 'vol-complete'",
        )
        .fetch_one(pool)
        .await
        .expect("read volume observed state");
        (status, runtime, generation, health)
    }

    #[tokio::test]
    async fn detach_completion_stamps_the_detach_generation() {
        let pool = create_test_pool().await;
        seed_volume_operation(&pool, "op-detach-complete", "DetachVolume", 8).await;
        sqlx::query(
            "INSERT INTO volume_observed_state \
             (volume_id, observed_generation, runtime_status, health_status) \
             VALUES ('vol-complete', 8, 'Attached', 'healthy')",
        )
        .execute(&pool)
        .await
        .expect("seed stale attached observation");
        let repo = OperationRepository::new(pool.clone());

        let converged = repo
            .complete_volume_mutation_succeeded(
                &completion_input_with("op-detach-complete"),
                "DetachVolume",
                "vol-complete",
                Some(Generation::new(8)),
                "Available",
            )
            .await
            .expect("detach completion");
        assert!(converged);
        assert_eq!(
            completed_volume_row(&pool, "op-detach-complete").await,
            ("Succeeded".to_string(), "Available".to_string(), 8, None),
            "the detach must replace Attached with Available at the detach generation"
        );
    }

    #[tokio::test]
    async fn delete_completion_stamps_the_delete_generation() {
        let pool = create_test_pool().await;
        seed_volume_operation(&pool, "op-delete-complete", "DeleteVolume", 9).await;
        let repo = OperationRepository::new(pool.clone());

        let converged = repo
            .complete_volume_mutation_succeeded(
                &completion_input_with("op-delete-complete"),
                "DeleteVolume",
                "vol-complete",
                Some(Generation::new(9)),
                "Deleted",
            )
            .await
            .expect("delete completion");
        assert!(converged);
        assert_eq!(
            completed_volume_row(&pool, "op-delete-complete").await,
            ("Succeeded".to_string(), "Deleted".to_string(), 9, None),
            "the delete must stamp Deleted at the delete generation"
        );
    }

    fn completion_input_with(operation_id: &str) -> OperationStatusUpdateInput {
        OperationStatusUpdateInput {
            operation_id: OperationId::new(operation_id.to_string()).expect("operation id"),
            status: OperationStatus::Succeeded,
            error_code: None,
            error_message: None,
            observed_generation: None,
            updated_by: Some("tester".into()),
            updated_unix_ms: 1_700_000_000_000,
        }
    }
}
