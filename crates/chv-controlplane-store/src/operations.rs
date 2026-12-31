use crate::audit_outbox::{enqueue_adopted_row, AuditOutboxInsert};
use crate::events::{EventAppendInput, EventRepository};
use crate::generation::allocate_generation;
use crate::migrations::{
    insert_core_migration_in_tx, load_core_fence_in_tx, verify_core_fence, NewCoreMigration,
};
use crate::observed_state::{
    legacy_volume_attachment_observation_in, vm_is_delete_tombstone_in,
    volume_vm_authoritative_clear_generation_in, volume_vm_placement_node_in,
    ObservedStateRepository, VolumeAttachmentClaimants, VolumeAttachmentRetirements,
};
use crate::{StorageExportRepository, StoreError, StorePool};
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

/// #1081: the placement snapshot an attach/detach accept-time decision was
/// made from. The operation journal write re-checks it inside the same
/// `BEGIN IMMEDIATE` transaction, so a VM/volume move that commits between
/// the lifecycle pre-check and the operation INSERT cannot leave an
/// accepted cross-node attach or a misdirected detach behind.
///
/// `None` nodes are meaningful (unknown placement fails open at attach
/// accept); the guard compares the current values against exactly what the
/// decision saw, after normalizing blank node ids to `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumePlacementGuard {
    pub volume_id: String,
    pub vm_id: String,
    pub volume_node_id: Option<String>,
    pub vm_node_id: Option<String>,
    pub storage_class: Option<String>,
}

/// Backwards-compatible name used by the attach accept path.
pub type AttachPlacementGuard = VolumePlacementGuard;

fn normalized_guard_node(node: Option<&str>) -> Option<&str> {
    node.map(str::trim).filter(|node| !node.is_empty())
}

/// Verify the volume-attachment placement snapshot under the caller's write
/// transaction. A mismatch aborts the operation INSERT and therefore the
/// whole acceptance; the caller maps the conflict to the typed
/// `VOLUME_NODE_MISMATCH` refusal.
///
/// Attach resolves through `live_vms` because it must never target a
/// tombstoned VM. Detach deliberately reads the physical `vms` row: a
/// successfully deleted VM remains a placement-bearing tombstone so its
/// retained volumes can still be released on the node that held them.
async fn ensure_volume_placement_guard(
    conn: &mut SqliteConnection,
    guard: &VolumePlacementGuard,
    operation_type: &str,
) -> Result<(), StoreError> {
    let (operation, entity) = match operation_type {
        "DetachVolume" => ("detach", "volume_detach"),
        _ => ("attach", "volume_attach"),
    };
    let volume = sqlx::query_as::<_, (Option<String>, Option<String>)>(
        "SELECT node_id, storage_class FROM volumes WHERE volume_id = ?",
    )
    .bind(&guard.volume_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((volume_node_id, storage_class)) = volume else {
        return Err(StoreError::Conflict {
            entity,
            id: guard.volume_id.clone(),
            reason: format!(
                "volume '{}' disappeared before {operation} admission; retry the {operation}",
                guard.volume_id
            ),
        });
    };
    let vm_node_id = if operation_type == "DetachVolume" {
        sqlx::query_scalar::<_, Option<String>>(
            r#"
            SELECT COALESCE(vds.target_node_id, v.node_id)
            FROM vms v
            LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
            WHERE v.vm_id = ?
            "#,
        )
        .bind(&guard.vm_id)
        .fetch_optional(&mut *conn)
        .await?
        .flatten()
    } else {
        sqlx::query_scalar::<_, Option<String>>(
            r#"
            SELECT COALESCE(vds.target_node_id, v.node_id)
            FROM live_vms v
            LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
            WHERE v.vm_id = ?
            "#,
        )
        .bind(&guard.vm_id)
        .fetch_optional(&mut *conn)
        .await?
        .flatten()
    };

    let actual_volume_node = normalized_guard_node(volume_node_id.as_deref());
    let expected_volume_node = normalized_guard_node(guard.volume_node_id.as_deref());
    let actual_vm_node = normalized_guard_node(vm_node_id.as_deref());
    let expected_vm_node = normalized_guard_node(guard.vm_node_id.as_deref());
    if actual_volume_node == expected_volume_node
        && actual_vm_node == expected_vm_node
        && storage_class == guard.storage_class
    {
        return Ok(());
    }

    let volume_node = actual_volume_node.unwrap_or("<unknown>");
    let vm_node = actual_vm_node.unwrap_or("<unknown>");
    let class = storage_class
        .as_deref()
        .map(str::trim)
        .filter(|class| !class.is_empty())
        .unwrap_or("local");
    Err(StoreError::Conflict {
        entity,
        id: guard.volume_id.clone(),
        reason: format!(
            "volume '{}' is on node '{}' but VM '{}' is on node '{}'; placement changed \
             before {operation} admission (storage class '{}'), so the {operation} was refused",
            guard.volume_id, volume_node, guard.vm_id, vm_node, class
        ),
    })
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

/// Result of terminalising a failed `CreateVm` and releasing/reclaiming the
/// boot volumes (#1005 legacy release, #974 marked create-reclaim).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CreateVmFailureCompletion {
    /// Whether this call won the guarded terminal transition.
    pub status_applied: bool,
    /// How many never-materialised legacy/absent-authority volume attachments
    /// this call detached. Marked create-reclaim volumes are never counted
    /// here: they transition to the Option A `Deleting` tombstone instead.
    pub detached_volumes: u64,
    /// Number of immutable-marker boot volumes transitioned to the
    /// deterministic create-reclaim tombstone/operation.
    pub reclaimed_volumes: u64,
    /// Exact #974 marker/reclaim outcome for structured logging and tests.
    pub create_reclaim: CreateReclaimOutcome,
}

/// #974 outcome of evaluating the immutable create-transaction marker in a
/// terminal failed-create completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateReclaimOutcome {
    /// No `volume_desired_state` row carries this create operation marker.
    /// The existing #1015 unmarked/legacy behavior applies.
    NoMarker,
    /// Exactly one marked boot volume was transitioned to `Deleting` at a
    /// fresh generation and one deterministic `DeleteVolume` was journaled.
    Reclaimed,
    /// The exact deterministic create-reclaim operation already exists; no
    /// new generation or operation was minted.
    Replayed,
    /// A marked row exists but a fail-closed guard retained it unchanged.
    Retained(CreateReclaimRetentionReason),
}

/// #974 typed reasons a marked create-reclaim candidate was retained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateReclaimRetentionReason {
    AmbiguousMarker,
    MissingVolume,
    MarkerMismatch,
    MaterialisedOutcome,
    BootDidNotExecute,
    LeasePresent,
    CompetingOperation,
    DependentVolume,
    OtherVmAttachment,
    EnabledBackupSchedule,
    UnsupportedBackend,
    UnprovenProvenance,
    NodeUnavailable,
    ExistingDeleteOperation,
    GenerationFailure,
    ReclaimUpdateLost,
}

impl CreateReclaimRetentionReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AmbiguousMarker => "ambiguous_marker",
            Self::MissingVolume => "missing_volume",
            Self::MarkerMismatch => "marker_mismatch",
            Self::MaterialisedOutcome => "materialised_outcome",
            Self::BootDidNotExecute => "boot_did_not_execute",
            Self::LeasePresent => "lease_present",
            Self::CompetingOperation => "competing_operation",
            Self::DependentVolume => "dependent_volume",
            Self::OtherVmAttachment => "other_vm_attachment",
            Self::EnabledBackupSchedule => "enabled_backup_schedule",
            Self::UnsupportedBackend => "unsupported_backend",
            Self::UnprovenProvenance => "unproven_provenance",
            Self::NodeUnavailable => "node_unavailable",
            Self::ExistingDeleteOperation => "existing_delete_operation",
            Self::GenerationFailure => "generation_failure",
            Self::ReclaimUpdateLost => "reclaim_update_lost",
        }
    }
}

impl CreateReclaimOutcome {
    pub const fn retention_reason(self) -> Option<CreateReclaimRetentionReason> {
        match self {
            Self::Retained(reason) => Some(reason),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoMarker => "no_marker",
            Self::Reclaimed => "reclaimed",
            Self::Replayed => "replayed",
            Self::Retained(_) => "retained",
        }
    }
}

/// #974 deterministic operation identity helpers shared by the store,
/// orchestrator, and tests.
pub const CREATE_RECLAIM_REQUESTED_BY: &str = "orchestrator";
pub const CREATE_RECLAIM_CREATE_FAMILY_OPERATION_TYPES: [&str; 2] = ["CreateVm", "create"];
pub const CREATE_RECLAIM_CORRELATION_PREFIX: &str = "create-reclaim:";

pub fn create_reclaim_idempotency_key(create_operation_id: &str, volume_id: &str) -> String {
    format!("create-reclaim:{create_operation_id}:{volume_id}")
}

pub fn create_reclaim_correlation(create_operation_id: &str, vm_id: &str) -> String {
    format!("{CREATE_RECLAIM_CORRELATION_PREFIX}op={create_operation_id}:vm={vm_id}")
}

/// Parse the exact #974 create-reclaim correlation written by the store.
/// Safe IDs cannot contain `:`, so the delimiter split is unambiguous.
pub fn parse_create_reclaim_correlation(correlation: &str) -> Option<(&str, &str)> {
    let rest = correlation.strip_prefix(CREATE_RECLAIM_CORRELATION_PREFIX)?;
    let rest = rest.strip_prefix("op=")?;
    let (create_operation_id, vm_id) = rest.split_once(":vm=")?;
    if create_operation_id.is_empty() || vm_id.is_empty() {
        return None;
    }
    if create_operation_id.contains(':') || vm_id.contains(':') {
        return None;
    }
    Some((create_operation_id, vm_id))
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
    dispatch_node_id,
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
    $12,
    strftime('%Y-%m-%dT%H:%M:%SZ', $13 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $13 / 1000.0, 'unixepoch')
-- #1081: `$12` is the node this operation must dispatch to when the
-- accept path resolved one (shareable cross-node attach); NULL keeps the
-- claim-time resource-derived resolution.
--
-- cluster-1.0 E02: `$14` is the operation's target node. When supplied,
-- the INSERT and the liveness check are one SQLite statement, so it is
-- atomic with the removal transaction: a tombstone that commits first
-- makes this statement produce zero rows, and an admission that commits
-- first is visible to the tombstone's in-flight reconciliation.
WHERE $14 IS NULL
   OR EXISTS (
       SELECT 1 FROM nodes
       WHERE node_id = $14 AND removed_at IS NULL
   )
ON CONFLICT (idempotency_key) DO NOTHING
"#;

/// Operation INSERT for the Core-managed snapshot-delete and resize accept
/// paths.
///
/// The generic [`INSERT_OPERATION_SQL`] deliberately has no
/// `expected_generation` column: only destructive/generation-fenced Core
/// paths (and the BFF-direct DeleteVolume tombstone) journal a caller-observed
/// generation. `$14` is that expected generation and `$15` is the admission
/// node; the remaining bindings match [`INSERT_OPERATION_SQL`].
const INSERT_OPERATION_WITH_EXPECTED_GENERATION_SQL: &str = r#"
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
    dispatch_node_id,
    requested_at,
    updated_at,
    expected_generation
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
    $12,
    strftime('%Y-%m-%dT%H:%M:%SZ', $13 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $13 / 1000.0, 'unixepoch'),
    $14
WHERE $15 IS NULL
   OR EXISTS (
       SELECT 1 FROM nodes
       WHERE node_id = $15 AND removed_at IS NULL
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

/// Synchronous control-plane-only operations (the node
/// scheduling/maintenance controls) are completed by the handler after its
/// required state writes commit. They never enter agent dispatch, so no row
/// is ever left `Accepted` for the orchestrator to claim. A legacy retry
/// may find an already-active row or a retryable `Failed` row produced by
/// the old accept/dispatch path; `Failed/NODE_REMOVED` remains terminal,
/// matching [`ACCEPT_OPERATION_SQL`]'s retry rule.
const COMPLETE_NODE_CONTROL_SUCCEEDED_SQL: &str = r#"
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
      OR (
          status = 'Failed'
          AND COALESCE(error_code, '') != 'NODE_REMOVED'
      )
  )
"#;

/// Guarded failure for a synchronous control-plane-only node control. Only an
/// active row or a legacy retryable failure (anything except `NODE_REMOVED`)
/// may transition to the requested failure code; a completed/strict terminal
/// row is never overwritten. A legacy retryable `Failed` row on an already
/// tombstoned node is also refused here so a late unguarded failure write can
/// never rewrite removal's authoritative outcome. Returns whether the row
/// transitioned so callers append exactly one `OperationFailed` event for a
/// real transition.
const FAIL_NODE_CONTROL_RETRYABLE_SQL: &str = r#"
UPDATE operations
SET
    status = 'Failed',
    error_code = $2,
    error_message = $3,
    updated_by = $4,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $5 / 1000.0, 'unixepoch'),
    completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', $5 / 1000.0, 'unixepoch')
WHERE operation_id = $1
  AND (
      status IN ('Pending', 'Accepted', 'Running', 'RetryPending')
      OR (
          status = 'Failed'
          AND COALESCE(error_code, '') != 'NODE_REMOVED'
          AND NOT EXISTS (
              SELECT 1
              FROM nodes
              WHERE operations.resource_kind = 'node'
                AND nodes.node_id = operations.resource_id
                AND nodes.removed_at IS NOT NULL
          )
      )
  )
"#;

/// Terminalize every retryable node-control row for one node as
/// `Failed/NODE_REMOVED` under the removal-aware fence. Strict terminal rows
/// (`Succeeded`, `Rejected`, `Cancelled`, `Stale`, `Conflict`,
/// `Failed/NODE_REMOVED`) stay untouched.
const FAIL_NODE_CONTROL_OPERATIONS_NODE_REMOVED_SQL: &str = r#"
UPDATE operations
SET
    status = 'Failed',
    error_code = 'NODE_REMOVED',
    error_message = $3,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $4 / 1000.0, 'unixepoch'),
    completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', $4 / 1000.0, 'unixepoch')
WHERE operation_type = $1
  AND resource_kind = 'node'
  AND resource_id = $2
  AND (
      status IN ('Pending', 'Accepted', 'Running', 'RetryPending')
      OR (
          status = 'Failed'
          AND COALESCE(error_code, '') != 'NODE_REMOVED'
      )
  )
"#;

/// Outcome of a node-liveness-fenced node-control failure reconciliation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeControlFailureReconciliation {
    /// Rows that actually transitioned to the requested failure code while
    /// the node was live, in scan order. Callers append one `OperationFailed`
    /// event per id.
    pub failed_operation_ids: Vec<String>,
    /// Whether removal was observed inside the store fence. When true the
    /// caller must report the removed-node refusal even if no row was listed;
    /// no row was transitioned to the requested failure code.
    pub node_removed: bool,
}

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

/// #974: insert the deterministic create-reclaim `DeleteVolume` operation
/// with its caller-observed expected generation and `ON CONFLICT DO NOTHING`
/// idempotency. Bindings mirror `INSERT_OPERATION_WITH_EXPECTED_GENERATION_SQL`
/// except that this insert intentionally has no admission-node liveness
/// subquery (the same transaction has already guarded the exact volume/node).
const INSERT_CREATE_RECLAIM_OPERATION_SQL: &str = r#"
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
    dispatch_node_id,
    requested_at,
    updated_at,
    expected_generation
)
VALUES (
    $1,
    $2,
    'volume',
    $3,
    'DeleteVolume',
    'Accepted',
    $4,
    $5,
    $6,
    NULL,
    $7,
    NULL,
    strftime('%Y-%m-%dT%H:%M:%SZ', $8 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $8 / 1000.0, 'unixepoch'),
    $9
)
ON CONFLICT (idempotency_key) DO NOTHING
"#;

/// #974: exact existing deterministic operation lookup (replay).
const SELECT_CREATE_RECLAIM_OPERATION_BY_KEY_SQL: &str = r#"
SELECT operation_id, resource_kind, resource_id, operation_type, status,
       desired_generation, correlation_id
FROM operations
WHERE idempotency_key = $1
"#;

/// #1256 Wave 9 L4a: the guarded terminal write for a succeeded Core-managed
/// `StartVm`. Guarded to the exact operation type, VM, and a non-terminal
/// source status so only the writer that wins the transition may attempt to
/// converge the VM's observed power state (subject to the desired-state
/// fence). A concurrent terminal writer (a retry poll, node removal, or
/// another ack) leaves the rows untouched.
const COMPLETE_START_VM_STATUS_SQL: &str = r#"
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
  AND operation_type = 'StartVm'
  AND resource_id = $2
  AND status IN ('Pending', 'Accepted', 'Running', 'RetryPending')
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
    attachment_id = NULL,
    -- The BFF prefers desired_status over runtime_status, so a retained
    -- volume must not keep displaying Attached after the VM is gone.
    desired_status = 'Detached',
    desired_generation = $2,
    updated_by = $3,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $4 / 1000.0, 'unixepoch')
WHERE volume_id = $1 AND attached_vm_id = $5
"#;

/// Volumes whose desired, source, scalar, legacy, or identity-less source
/// evidence involves the VM being deleted. Read inside the same write
/// transaction as the per-volume reservation and clear.
///
/// A shareable volume's desired row may name only one VM, so VDS alone is not
/// enough: another VM's source evidence must also be retired when that VM is
/// deleted. The union de-duplicates volumes that match more than one source.
///
/// An old-agent `Attached`/NULL source row has no VM identity. It is
/// attributable to the deleted VM only when the attachment journal proves the
/// VM had an attachment on that volume and the source node is attributable to
/// it through the operation's dispatch node, the VM's placement, or an existing
/// retirement's durable source attribution. Placement alone is deliberately
/// insufficient: an unrelated VM that merely shares the node must not pull a
/// co-located volume into the delete. A prior retirement's source node remains
/// evidence after the VM row is tombstoned or hard-deleted.
///
/// The folded journal CTE applies the same topology rule as the claimant
/// model: a successful detach cancels every earlier attach/ambiguous operation
/// for that VM, including pre-0098 rows that cannot have a retirement. The
/// identity-less frozen legacy baseline is discovered from the same folded
/// evidence because it has no source node to match.
const DELETE_VM_AFFECTED_VOLUME_IDS_SQL: &str = r#"
WITH folded_journal AS (
    SELECT
        o.resource_id AS volume_id,
        o.operation_type,
        o.status,
        o.dispatch_attempts,
        o.dispatch_node_id,
        o.desired_generation,
        o.rowid AS operation_rowid,
        CASE
            WHEN o.correlation_id LIKE 'vm=%'
            THEN substr(
                o.correlation_id,
                4,
                instr(o.correlation_id || ':', ':') - 4
            )
        END AS vm_id
    FROM operations o
    WHERE LOWER(o.resource_kind) = 'volume'
      AND o.operation_type IN ('AttachVolume', 'DetachVolume')
),
live_journal_evidence AS (
    SELECT e.*
    FROM folded_journal e
    WHERE (
        (
            e.operation_type = 'AttachVolume'
            AND (e.status = 'Succeeded' OR e.dispatch_attempts > 0)
        )
        OR (
            e.operation_type = 'DetachVolume'
            AND e.status != 'Succeeded'
            AND e.dispatch_attempts > 0
        )
    )
    AND NOT EXISTS (
        SELECT 1
        FROM folded_journal later
        WHERE later.volume_id = e.volume_id
          AND later.vm_id = e.vm_id
          AND later.operation_type = 'DetachVolume'
          AND later.status = 'Succeeded'
          AND (
              (
                  e.desired_generation IS NULL
                  AND later.desired_generation IS NOT NULL
              )
              OR (
                  e.desired_generation IS NULL
                  AND later.desired_generation IS NULL
                  AND later.operation_rowid > e.operation_rowid
              )
              OR (
                  e.desired_generation IS NOT NULL
                  AND later.desired_generation IS NOT NULL
                  AND (
                      later.desired_generation > e.desired_generation
                      OR (
                          later.desired_generation = e.desired_generation
                          AND later.operation_rowid > e.operation_rowid
                      )
                  )
              )
          )
    )
),
retirement_sources AS (
    -- Parent rows written before source history existed remain valid
    -- attribution; child rows retain every source across later moves.
    SELECT volume_id, vm_id, source_node_id
    FROM volume_attachment_retirement
    WHERE source_node_id IS NOT NULL
    UNION
    SELECT volume_id, vm_id, source_node_id
    FROM volume_attachment_retirement_source
)
SELECT volume_id FROM volume_desired_state WHERE attached_vm_id = $1
UNION
SELECT volume_id FROM volume_attachment_observed_state WHERE attached_vm_id = $1
UNION
SELECT volume_id FROM volume_observed_state
WHERE attached_vm_id = $1 OR legacy_attached_vm_id = $1
UNION
SELECT src.volume_id
FROM volume_attachment_observed_state src
WHERE src.runtime_status = 'Attached'
  AND src.attached_vm_id IS NULL
  AND (
      EXISTS (
          SELECT 1
          FROM live_journal_evidence e
          WHERE e.volume_id = src.volume_id
            AND e.vm_id = $1
            AND (
                e.dispatch_node_id = src.source_node_id
                -- Pre-0096 successful attaches have no dispatch node.
                -- While that attach is live, every identity-less source
                -- row is a fail-closed candidate for this VM only.
                OR (
                    e.operation_type = 'AttachVolume'
                    AND e.status = 'Succeeded'
                    AND e.dispatch_node_id IS NULL
                )
                OR src.source_node_id = (
                    SELECT COALESCE(vds.target_node_id, v.node_id)
                    FROM vms v
                    LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
                    WHERE v.vm_id = $1
                )
                OR EXISTS (
                    SELECT 1
                    FROM retirement_sources r
                    WHERE r.volume_id = src.volume_id
                      AND r.vm_id = $1
                      AND r.source_node_id = src.source_node_id
                )
            )
      )
      OR EXISTS (
          SELECT 1
          FROM retirement_sources r
          WHERE r.volume_id = src.volume_id
            AND r.vm_id = $1
            AND r.source_node_id = src.source_node_id
      )
  )
UNION
SELECT vos.volume_id
FROM volume_observed_state vos
WHERE vos.legacy_runtime_status = 'Attached'
  AND vos.legacy_attached_vm_id IS NULL
  AND EXISTS (
      SELECT 1
      FROM live_journal_evidence e
      WHERE e.volume_id = vos.volume_id
        AND e.vm_id = $1
  )
ORDER BY volume_id
"#;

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
  AND create_operation_id IS NULL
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

/// #1256 Wave 9 L4a: a succeeded Core-managed `StartVm` is a real VMM start
/// observation (the Core runtime only reaches terminal success after the
/// adapter start succeeded and persisted `ObservedPowerState::Running`). A
/// parallel start loser refuses and never reaches this convergence, so only
/// the winner stamps the VM's observed row `Running` at the operation's
/// desired generation in the same transaction that terminalizes the
/// operation. This removes the stale pre-start observed projection without
/// waiting for the next telemetry tick.
///
/// Convergence is fenced to the currently authoritative lifecycle intent: the
/// VM's `desired_power_state` must still be `Running`, its `desired_status`
/// must not be `Deleting`, and there must be no newer superseding VM lifecycle
/// operation (mirroring `orchestrator::superseded_by` / `VM_LIFECYCLE_OPS`),
/// nor a succeeded-delete tombstone. Non-lifecycle mutations such as metadata,
/// resize, or balloon target updates may advance the global desired
/// generation without changing power intent; they do not supersede a
/// still-winning start, which converges at its own truthful desired
/// generation. A newer accepted StopVm/PauseVm/DeleteVm supersedes the
/// in-flight start; the old operation may still terminalize truthfully, but
/// its late completion must not stamp `Running` over the newer intent.
///
/// The monotonic generation guard and `live_vms` tombstone guard match
/// telemetry persistence: a late report cannot rewind a converged row and a
/// deleted VM's `Deleted` stamp is never resurrected. Existing runtime
/// details (pid/socket/transition/memory) are preserved; only the observed
/// power/runtime truth, node placement, and error state are converged.
const CONVERGE_STARTED_VM_OBSERVED_STATE_SQL: &str = r#"
INSERT INTO vm_observed_state (
    vm_id,
    observed_generation,
    runtime_status,
    health_status,
    node_id,
    last_error,
    observed_at,
    updated_at,
    observed_power_state
)
SELECT
    $1,
    $2,
    'Running',
    NULL,
    COALESCE(
        (SELECT target_node_id FROM vm_desired_state WHERE vm_id = $1),
        (SELECT node_id FROM vms WHERE vm_id = $1)
    ),
    NULL,
    strftime('%Y-%m-%dT%H:%M:%SZ','now'),
    strftime('%Y-%m-%dT%H:%M:%SZ','now'),
    'Running'
WHERE NOT EXISTS (
    SELECT 1
    FROM vms v
    WHERE v.vm_id = $1
      AND NOT EXISTS (SELECT 1 FROM live_vms lv WHERE lv.vm_id = v.vm_id)
)
AND EXISTS (
    SELECT 1
    FROM vm_desired_state vds
    WHERE vds.vm_id = $1
      AND vds.desired_power_state = 'Running'
      AND vds.desired_status IS NOT 'Deleting'
)
AND NOT EXISTS (
    SELECT 1
    FROM operations o
    WHERE o.resource_kind = 'vm'
      AND o.resource_id = $1
      AND o.desired_generation IS NOT NULL
      AND o.desired_generation > $2
      AND o.operation_type IN (
          'StartVm',
          'StopVm',
          'ForceStopVm',
          'RebootVm',
          'DeleteVm',
          'PauseVm',
          'ResumeVm',
          'PowerButtonVm'
      )
      AND (
          o.status IN ('Accepted', 'Running', 'RetryPending', 'Succeeded')
          OR (
              o.status = 'Failed'
              AND o.desired_generation <= (
                  SELECT desired_generation
                  FROM vm_desired_state
                  WHERE vm_id = $1
              )
          )
      )
)
ON CONFLICT (vm_id) DO UPDATE SET
    observed_generation = EXCLUDED.observed_generation,
    runtime_status = EXCLUDED.runtime_status,
    health_status = NULL,
    node_id = COALESCE(EXCLUDED.node_id, vm_observed_state.node_id),
    last_error = NULL,
    observed_at = EXCLUDED.observed_at,
    updated_at = EXCLUDED.updated_at,
    observed_power_state = EXCLUDED.observed_power_state
WHERE EXISTS (SELECT 1 FROM live_vms lv WHERE lv.vm_id = $1)
  AND EXISTS (
      SELECT 1
      FROM vm_desired_state vds
      WHERE vds.vm_id = $1
        AND vds.desired_power_state = 'Running'
        AND vds.desired_status IS NOT 'Deleting'
  )
  AND NOT EXISTS (
      SELECT 1
      FROM operations o
      WHERE o.resource_kind = 'vm'
        AND o.resource_id = $1
        AND o.desired_generation IS NOT NULL
        AND o.desired_generation > $2
        AND o.operation_type IN (
            'StartVm',
            'StopVm',
            'ForceStopVm',
            'RebootVm',
            'DeleteVm',
            'PauseVm',
            'ResumeVm',
            'PowerButtonVm'
        )
        AND (
            o.status IN ('Accepted', 'Running', 'RetryPending', 'Succeeded')
            OR (
                o.status = 'Failed'
                AND o.desired_generation <= (
                    SELECT desired_generation
                    FROM vm_desired_state
                    WHERE vm_id = $1
                )
            )
        )
  )
  AND vm_observed_state.observed_generation <= EXCLUDED.observed_generation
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

/// Input for the P7-5 atomic Core-managed migration admission.
///
/// The operation row is journaled directly as `Accepted` together with the
/// immutable Core migration row/fences, its `OperationStarted` event, and the
/// adopted audit row in one `BEGIN IMMEDIATE`. `idempotency_key` is `Some`
/// when the caller supplied a fixed key (`request:<token>` or an explicit
/// numeric generation key); `None` means the key is derived from the
/// generation allocated inside this transaction.
#[derive(Clone)]
pub struct CoreMigrationOperationInput {
    pub operation_id: OperationId,
    pub resource_kind: ResourceKind,
    pub resource_id: Option<ResourceId>,
    pub operation_type: String,
    pub requested_by: Option<String>,
    pub updated_by: Option<String>,
    pub correlation_id: Option<String>,
    pub requested_unix_ms: i64,
    pub dispatch_node_id: Option<String>,
    pub admission_node_id: String,
    pub desired_generation: Option<Generation>,
    pub idempotency_key: Option<String>,
    pub idempotency_discriminator: Option<String>,
    pub event: Option<EventAppendInput>,
    pub accepted_unix_ms: i64,
}

pub struct CoreMigrationAdmission<'a> {
    pub input: CoreMigrationOperationInput,
    pub audit: Option<&'a AuditOutboxInsert>,
    pub core: &'a NewCoreMigration<'a>,
}

/// Outcome of the atomic Core migration admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreMigrationAcceptance {
    pub operation_id: OperationId,
    pub desired_generation: Generation,
    pub status: OperationStatus,
    pub created: bool,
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
    /// Optional pre-minted audit operation id. When supplied (the service
    /// mints it before the transaction so the audit outbox row committed in
    /// the same transaction can carry the same join key), the store uses it
    /// instead of generating one after the target delete.
    pub audit_operation_id: Option<&'a str>,
}

/// Outcome of [`OperationRepository::complete_reclaimed_clone_target`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReclaimCloneTargetOutcome {
    /// The row was deleted and this audit operation was journaled with it.
    Reclaimed { audit_operation_id: String },
    /// A guard refused the reclaim; nothing was deleted or journaled.
    Retained(CloneRetentionReason),
}

/// The newest VMM power/lifecycle operation for a VM, used by node removal
/// to decide whether an explicit StopVm is still evidence that no VMM owns
/// the workload.
///
/// A terminal-successful StopVm only proves teardown while it is newer than
/// every start/power intent for the same VM, both in journal order and in
/// generation. Core accepts equal generations, so an equal-generation
/// StartVm can still reach the executor after the stop; the caller owns that
/// policy.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct VmTeardownOperation {
    pub operation_id: String,
    pub vm_id: String,
    pub operation_type: String,
    pub status: String,
    pub error_code: Option<String>,
    /// Acceptance-time desired generation. A StopVm only fences start/power
    /// operations with a strictly older generation.
    pub desired_generation: Option<i64>,
    /// SQLite insertion order. Unlike the one-second timestamps, this
    /// distinguishes two power operations journaled in the same second.
    pub journal_sequence: i64,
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

/// The durable identity and journal state needed to replay a Core-managed
/// snapshot delete before mutable accept-time probes run.
///
/// `expected_generation` is the caller-observed volume generation (E), while
/// `desired_generation` is the auto-reserved dispatch/journal generation (G).
/// They are deliberately separate fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotDeleteReplayRecord {
    pub operation_id: OperationId,
    pub idempotency_key: String,
    pub status: OperationStatus,
    pub operation_type: String,
    pub resource_id: Option<ResourceId>,
    pub desired_generation: Option<Generation>,
    pub expected_generation: Option<Generation>,
    pub correlation_id: Option<String>,
    pub dispatch_node_id: Option<String>,
    pub error_code: Option<String>,
}

type SnapshotDeleteReplayRow = (
    String,
    String,
    String,
    String,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn replay_generation(
    value: Option<i64>,
    operation_id: &str,
    field: &str,
) -> Result<Option<Generation>, StoreError> {
    value
        .map(|raw| {
            u64::try_from(raw)
                .map(Generation::new)
                .map_err(|_| StoreError::InvalidConfiguration {
                    reason: format!("operation '{operation_id}' has negative {field} value {raw}"),
                })
        })
        .transpose()
}

fn snapshot_delete_replay_from_row(
    row: SnapshotDeleteReplayRow,
) -> Result<SnapshotDeleteReplayRecord, StoreError> {
    let (
        operation_id,
        idempotency_key,
        status,
        operation_type,
        resource_id,
        desired_generation,
        expected_generation,
        correlation_id,
        dispatch_node_id,
        error_code,
    ) = row;
    let parsed_operation_id =
        OperationId::new(operation_id.clone()).map_err(|e| StoreError::InvalidConfiguration {
            reason: format!("invalid operation id in database: {e}"),
        })?;
    let status = status
        .parse()
        .map_err(|e: _| StoreError::InvalidConfiguration {
            reason: format!("invalid operation status in database: {e}"),
        })?;
    let resource_id = resource_id.map(ResourceId::new).transpose().map_err(|e| {
        StoreError::InvalidConfiguration {
            reason: format!("invalid operation resource id in database: {e}"),
        }
    })?;
    Ok(SnapshotDeleteReplayRecord {
        operation_id: parsed_operation_id,
        idempotency_key,
        status,
        operation_type,
        resource_id,
        desired_generation: replay_generation(
            desired_generation,
            &operation_id,
            "desired_generation",
        )?,
        expected_generation: replay_generation(
            expected_generation,
            &operation_id,
            "expected_generation",
        )?,
        correlation_id,
        dispatch_node_id,
        error_code,
    })
}

/// Row 16: durable replay record for a Core-managed resize operation.
#[derive(Debug, Clone)]
pub struct ResizeVolumeReplayRecord {
    pub operation_id: OperationId,
    pub idempotency_key: String,
    pub status: OperationStatus,
    pub operation_type: String,
    pub resource_id: Option<ResourceId>,
    pub desired_generation: Option<Generation>,
    pub expected_generation: Option<Generation>,
    pub correlation_id: Option<String>,
    pub dispatch_node_id: Option<String>,
    pub error_code: Option<String>,
}

/// ADR-053 O2b: durable replay record for an online `AttachVolume`.
/// This reuses the existing `operations` columns only; no schema change.
pub type AttachVolumeReplayRecord = ResizeVolumeReplayRecord;

/// ADR-053 O2c: durable replay record for an online `AttachNetwork`.
/// Reuses the existing `operations` columns only; no schema/migration change.
pub type NetworkAttachmentReplayRecord = ResizeVolumeReplayRecord;

#[derive(sqlx::FromRow)]
struct ResizeVolumeReplayRow {
    operation_id: String,
    idempotency_key: String,
    status: String,
    operation_type: String,
    resource_id: Option<String>,
    desired_generation: Option<i64>,
    expected_generation: Option<i64>,
    correlation_id: Option<String>,
    dispatch_node_id: Option<String>,
    error_code: Option<String>,
}

fn resize_replay_from_row(
    row: ResizeVolumeReplayRow,
) -> Result<ResizeVolumeReplayRecord, StoreError> {
    let generation = |value: Option<i64>| -> Result<Option<Generation>, StoreError> {
        value
            .map(|value| {
                u64::try_from(value).map(Generation::new).map_err(|_| {
                    StoreError::InvalidConfiguration {
                        reason: format!(
                            "recorded generation for operation '{}' is negative",
                            row.operation_id
                        ),
                    }
                })
            })
            .transpose()
    };
    Ok(ResizeVolumeReplayRecord {
        operation_id: OperationId::new(row.operation_id.clone()).map_err(|e| {
            StoreError::InvalidConfiguration {
                reason: e.to_string(),
            }
        })?,
        idempotency_key: row.idempotency_key,
        status: row
            .status
            .parse()
            .map_err(|e: _| StoreError::InvalidConfiguration {
                reason: format!("invalid operation status in database: {e}"),
            })?,
        operation_type: row.operation_type,
        resource_id: row
            .resource_id
            .map(ResourceId::new)
            .transpose()
            .map_err(|e| StoreError::InvalidConfiguration {
                reason: format!("invalid operation resource id in database: {e}"),
            })?,
        desired_generation: generation(row.desired_generation)?,
        expected_generation: generation(row.expected_generation)?,
        correlation_id: row.correlation_id,
        dispatch_node_id: row.dispatch_node_id,
        error_code: row.error_code,
    })
}

/// Row 3: durable replay record for a Core-managed volume restore operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreVolumeReplayRecord {
    pub operation_id: OperationId,
    pub idempotency_key: String,
    pub status: OperationStatus,
    pub operation_type: String,
    pub resource_id: Option<ResourceId>,
    pub desired_generation: Option<Generation>,
    pub expected_generation: Option<Generation>,
    pub correlation_id: Option<String>,
    pub dispatch_node_id: Option<String>,
    pub error_code: Option<String>,
}

fn restore_volume_replay_from_row(
    row: SnapshotDeleteReplayRow,
) -> Result<RestoreVolumeReplayRecord, StoreError> {
    let record = snapshot_delete_replay_from_row(row)?;
    Ok(RestoreVolumeReplayRecord {
        operation_id: record.operation_id,
        idempotency_key: record.idempotency_key,
        status: record.status,
        operation_type: record.operation_type,
        resource_id: record.resource_id,
        desired_generation: record.desired_generation,
        expected_generation: record.expected_generation,
        correlation_id: record.correlation_id,
        dispatch_node_id: record.dispatch_node_id,
        error_code: record.error_code,
    })
}

/// Row 4: durable replay record for a Core-managed VM snapshot restore
/// operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreSnapshotReplayRecord {
    pub operation_id: OperationId,
    pub idempotency_key: String,
    pub status: OperationStatus,
    pub operation_type: String,
    pub resource_kind: ResourceKind,
    pub resource_id: Option<ResourceId>,
    pub desired_generation: Option<Generation>,
    pub expected_generation: Option<Generation>,
    pub correlation_id: Option<String>,
    pub dispatch_node_id: Option<String>,
    pub error_code: Option<String>,
}

type RestoreSnapshotReplayRow = (
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn restore_snapshot_replay_from_row(
    row: RestoreSnapshotReplayRow,
) -> Result<RestoreSnapshotReplayRecord, StoreError> {
    let (
        operation_id,
        idempotency_key,
        status,
        operation_type,
        resource_kind,
        resource_id,
        desired_generation,
        expected_generation,
        correlation_id,
        dispatch_node_id,
        error_code,
    ) = row;
    let parsed_operation_id =
        OperationId::new(operation_id.clone()).map_err(|e| StoreError::InvalidConfiguration {
            reason: format!("invalid operation id in database: {e}"),
        })?;
    let status = status
        .parse()
        .map_err(|e: _| StoreError::InvalidConfiguration {
            reason: format!("invalid operation status in database: {e}"),
        })?;
    let resource_kind =
        resource_kind
            .parse::<ResourceKind>()
            .map_err(|_| StoreError::InvalidConfiguration {
                reason: format!(
                    "invalid operation resource kind '{resource_kind}' in database for operation \
                 '{operation_id}'"
                ),
            })?;
    let resource_id = resource_id.map(ResourceId::new).transpose().map_err(|e| {
        StoreError::InvalidConfiguration {
            reason: format!("invalid operation resource id in database: {e}"),
        }
    })?;
    Ok(RestoreSnapshotReplayRecord {
        operation_id: parsed_operation_id,
        idempotency_key,
        status,
        operation_type,
        resource_kind,
        resource_id,
        desired_generation: replay_generation(
            desired_generation,
            &operation_id,
            "desired_generation",
        )?,
        expected_generation: replay_generation(
            expected_generation,
            &operation_id,
            "expected_generation",
        )?,
        correlation_id,
        dispatch_node_id,
        error_code,
    })
}

/// Enforce that a row returned by a RestoreSnapshot replay lookup really is
/// a VM snapshot-restore operation. A missed check here could let a forged or
/// cross-type row be replayed through the VM restore authority path.
fn validate_restore_snapshot_replay_record(
    record: &RestoreSnapshotReplayRecord,
) -> Result<(), StoreError> {
    let subject = record
        .resource_id
        .as_ref()
        .map(ResourceId::as_str)
        .unwrap_or("<none>");
    let fail = |reason: String| -> Result<(), StoreError> {
        Err(StoreError::Conflict {
            entity: "vm_restore",
            id: subject.to_string(),
            reason: format!("operation {} {reason}", record.operation_id),
        })
    };
    if record.operation_type != "RestoreSnapshot" {
        return fail(format!(
            "has operation_type '{}', not 'RestoreSnapshot'",
            record.operation_type
        ));
    }
    if record.resource_kind != ResourceKind::Vm {
        return fail(format!(
            "has resource_kind '{}', not 'vm'",
            record.resource_kind.as_str()
        ));
    }
    let Some(resource_id) = record.resource_id.as_ref() else {
        return fail("has no VM resource subject".to_string());
    };
    if resource_id.as_str().trim().is_empty() {
        return fail("has an empty VM resource subject".to_string());
    }
    if record.idempotency_key.trim().is_empty() {
        return fail("has an empty idempotency_key".to_string());
    }
    match record.expected_generation {
        None => {}
        Some(generation) if generation.get() == 0 => {
            return fail("has expected_generation 0, not a Core restore record".to_string());
        }
        Some(_) => {
            let node = record
                .dispatch_node_id
                .as_deref()
                .map(str::trim)
                .unwrap_or("");
            if node.is_empty() {
                return fail(
                    "is a Core restore snapshot record with no durable dispatch node".to_string(),
                );
            }
        }
    }
    Ok(())
}

fn validate_restore_snapshot_replay_subject(
    record: &RestoreSnapshotReplayRecord,
    vm_id: &ResourceId,
) -> Result<(), StoreError> {
    if record.resource_id.as_ref() != Some(vm_id) {
        return Err(StoreError::Conflict {
            entity: "vm_restore",
            id: vm_id.to_string(),
            reason: format!(
                "operation {} has resource subject {}, not vm {vm_id}",
                record.operation_id,
                record
                    .resource_id
                    .as_ref()
                    .map(ResourceId::as_str)
                    .unwrap_or("<none>")
            ),
        });
    }
    Ok(())
}

fn validate_restore_snapshot_replay_node(
    record: &RestoreSnapshotReplayRecord,
    vm_id: &ResourceId,
    node_id: &str,
) -> Result<(), StoreError> {
    let recorded = record
        .dispatch_node_id
        .as_deref()
        .map(str::trim)
        .filter(|node| !node.is_empty());
    if recorded != Some(node_id) {
        return Err(StoreError::Conflict {
            entity: "vm_restore",
            id: vm_id.to_string(),
            reason: format!(
                "operation {} was journaled for dispatch node {}, not {node_id}",
                record.operation_id,
                recorded.unwrap_or("<missing>")
            ),
        });
    }
    Ok(())
}

fn validate_media_boot_input(
    operation_type: &str,
    resource_kind: ResourceKind,
    resource_id: Option<&ResourceId>,
    vm_id: &ResourceId,
    node_id: &str,
) -> Result<(), StoreError> {
    let fail = |reason: String| -> Result<(), StoreError> {
        Err(StoreError::Conflict {
            entity: "vm_media",
            id: vm_id.to_string(),
            reason,
        })
    };
    if !matches!(
        operation_type,
        "AttachIsoMedia" | "DetachIsoMedia" | "UpdateBootOrder"
    ) {
        return fail(format!(
            "media/boot-order store helper requires AttachIsoMedia, DetachIsoMedia, or \
             UpdateBootOrder, got '{operation_type}'"
        ));
    }
    if resource_kind != ResourceKind::Vm {
        return fail(format!(
            "media/boot-order store helper requires resource_kind 'vm', got '{}'",
            resource_kind.as_str()
        ));
    }
    if resource_id != Some(vm_id) {
        return fail(format!(
            "media/boot-order store helper requires VM subject {vm_id}, got {}",
            resource_id.map(ResourceId::as_str).unwrap_or("<none>")
        ));
    }
    if node_id.trim().is_empty() {
        return fail(
            "media/boot-order store helper requires a non-empty dispatch node".to_string(),
        );
    }
    Ok(())
}

fn validate_restore_snapshot_input(
    operation_type: &str,
    resource_kind: ResourceKind,
    resource_id: Option<&ResourceId>,
    vm_id: &ResourceId,
    node_id: &str,
    idempotency_key: Option<&str>,
) -> Result<(), StoreError> {
    let fail = |reason: String| -> Result<(), StoreError> {
        Err(StoreError::Conflict {
            entity: "vm_restore",
            id: vm_id.to_string(),
            reason,
        })
    };
    if operation_type != "RestoreSnapshot" {
        return fail(format!(
            "RestoreSnapshot store helper requires operation_type 'RestoreSnapshot', got \
             '{operation_type}'"
        ));
    }
    if resource_kind != ResourceKind::Vm {
        return fail(format!(
            "RestoreSnapshot store helper requires resource_kind 'vm', got '{}'",
            resource_kind.as_str()
        ));
    }
    if resource_id != Some(vm_id) {
        return fail(format!(
            "RestoreSnapshot store helper requires VM subject {vm_id}, got {}",
            resource_id.map(ResourceId::as_str).unwrap_or("<none>")
        ));
    }
    if node_id.trim().is_empty() {
        return fail("RestoreSnapshot store helper requires a non-empty dispatch node".to_string());
    }
    if let Some(key) = idempotency_key {
        validate_restore_snapshot_idempotency_key(vm_id, key)?;
    }
    Ok(())
}

fn validate_restore_snapshot_idempotency_key(
    vm_id: &ResourceId,
    key: &str,
) -> Result<(), StoreError> {
    if key.trim().is_empty() {
        return Err(StoreError::Conflict {
            entity: "vm_restore",
            id: vm_id.to_string(),
            reason: "RestoreSnapshot store helper requires a non-empty idempotency_key".to_string(),
        });
    }
    Ok(())
}

fn restore_snapshot_receipt_and_generations(
    record: &RestoreSnapshotReplayRecord,
) -> Result<(OperationReceipt, Generation, Option<i64>), StoreError> {
    let generation = record
        .desired_generation
        .filter(|generation| generation.get() > 0)
        .ok_or_else(|| StoreError::Conflict {
            entity: "vm_restore",
            id: record
                .resource_id
                .as_ref()
                .map(ResourceId::as_str)
                .unwrap_or("<none>")
                .to_string(),
            reason: format!(
                "operation {} has no positive durable desired_generation; replay authority \
                 cannot be proven",
                record.operation_id
            ),
        })?;
    let recorded_expected = record
        .expected_generation
        .map(generation_to_i64)
        .transpose()?;
    Ok((
        OperationReceipt {
            operation_id: record.operation_id.clone(),
            status: record.status,
            operation_type: record.operation_type.clone(),
            resource_id: record.resource_id.clone(),
            created: false,
        },
        generation,
        recorded_expected,
    ))
}

async fn select_restore_snapshot_replay_by_key_tx(
    conn: &mut SqliteConnection,
    idempotency_key: &str,
) -> Result<Option<RestoreSnapshotReplayRecord>, StoreError> {
    let row: Option<RestoreSnapshotReplayRow> = sqlx::query_as(
        "SELECT operation_id, idempotency_key, status, operation_type, resource_kind, \
                resource_id, desired_generation, expected_generation, correlation_id, \
                dispatch_node_id, error_code \
         FROM operations WHERE idempotency_key = $1",
    )
    .bind(idempotency_key)
    .fetch_optional(&mut *conn)
    .await?;
    row.map(restore_snapshot_replay_from_row).transpose()
}

fn ensure_restore_snapshot_replay_identity(
    record: &RestoreSnapshotReplayRecord,
    vm_id: &ResourceId,
    node_id: &str,
    expected_key: Option<&str>,
) -> Result<(), StoreError> {
    validate_restore_snapshot_replay_record(record)?;
    validate_restore_snapshot_replay_subject(record, vm_id)?;
    validate_restore_snapshot_replay_node(record, vm_id, node_id)?;
    if let Some(key) = expected_key {
        if record.idempotency_key != key {
            return Err(StoreError::Conflict {
                entity: "vm_restore",
                id: vm_id.to_string(),
                reason: format!(
                    "operation {} has idempotency_key '{}', not '{key}'",
                    record.operation_id, record.idempotency_key
                ),
            });
        }
    }
    Ok(())
}

async fn node_is_live_on(conn: &mut SqliteConnection, node_id: &str) -> Result<bool, StoreError> {
    let removed_at: Option<Option<String>> =
        sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = ?")
            .bind(node_id)
            .fetch_optional(&mut *conn)
            .await?;
    Ok(matches!(removed_at, Some(None)))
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
        self.create_or_get_inner(input, None, None, None).await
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
        self.create_or_get_inner(input, Some(node_id), None, None)
            .await
    }

    /// [`Self::create_or_get_for_node`] that also records the node the
    /// operation must dispatch to (#1081). Used by shareable volume
    /// attach/detach, whose dispatch target is the VM's node rather than the
    /// volume's home node.
    pub async fn create_or_get_for_node_and_dispatch(
        &self,
        input: &OperationCreateInput,
        node_id: &str,
        dispatch_node_id: &str,
    ) -> Result<OperationReceipt, StoreError> {
        self.create_or_get_inner(input, Some(node_id), Some(dispatch_node_id), None)
            .await
    }

    /// Volume attach/detach admission with an atomic placement re-check
    /// (#1081).
    ///
    /// The lifecycle resolves VM/volume placement, decides whether the
    /// operation may cross nodes and (for nfs) the VM-node dispatch target,
    /// then passes that exact snapshot here. `BEGIN IMMEDIATE` serializes
    /// this check+insert against concurrent VM placement writes: if the
    /// snapshot is stale, no operation row is journaled and the caller
    /// receives a conflict before it writes the desired attachment.
    pub async fn create_or_get_for_volume_attachment(
        &self,
        input: &OperationCreateInput,
        node_id: &str,
        dispatch_node_id: Option<&str>,
        placement: &VolumePlacementGuard,
    ) -> Result<OperationReceipt, StoreError> {
        self.create_or_get_inner(input, Some(node_id), dispatch_node_id, Some(placement))
            .await
    }

    /// Backwards-compatible attach name for
    /// [`Self::create_or_get_for_volume_attachment`].
    pub async fn create_or_get_for_attach(
        &self,
        input: &OperationCreateInput,
        node_id: &str,
        dispatch_node_id: Option<&str>,
        placement: &AttachPlacementGuard,
    ) -> Result<OperationReceipt, StoreError> {
        self.create_or_get_for_volume_attachment(input, node_id, dispatch_node_id, placement)
            .await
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
        self.create_or_get_auto_generation_inner(input, key, None, None, None)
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
        self.create_or_get_auto_generation_inner(input, key, Some(node_id), None, None)
            .await
    }

    /// [`Self::create_or_get_auto_generation_for_node`] that also records
    /// the node the operation must dispatch to (#1081).
    pub async fn create_or_get_auto_generation_for_node_and_dispatch(
        &self,
        input: &AutoOperationCreateInput,
        key: AutoOperationKey,
        node_id: &str,
        dispatch_node_id: &str,
    ) -> Result<(OperationReceipt, Generation), StoreError> {
        self.create_or_get_auto_generation_inner(
            input,
            key,
            Some(node_id),
            Some(dispatch_node_id),
            None,
        )
        .await
    }

    /// [`Self::create_or_get_auto_generation_for_node`] with the #1081
    /// atomic volume-attachment placement guard and optional durable
    /// dispatch node.
    pub async fn create_or_get_auto_generation_for_volume_attachment(
        &self,
        input: &AutoOperationCreateInput,
        key: AutoOperationKey,
        node_id: &str,
        dispatch_node_id: Option<&str>,
        placement: &VolumePlacementGuard,
    ) -> Result<(OperationReceipt, Generation), StoreError> {
        self.create_or_get_auto_generation_inner(
            input,
            key,
            Some(node_id),
            dispatch_node_id,
            Some(placement),
        )
        .await
    }

    /// Backwards-compatible attach name for
    /// [`Self::create_or_get_auto_generation_for_volume_attachment`].
    pub async fn create_or_get_auto_generation_for_attach(
        &self,
        input: &AutoOperationCreateInput,
        key: AutoOperationKey,
        node_id: &str,
        dispatch_node_id: Option<&str>,
        placement: &AttachPlacementGuard,
    ) -> Result<(OperationReceipt, Generation), StoreError> {
        self.create_or_get_auto_generation_for_volume_attachment(
            input,
            key,
            node_id,
            dispatch_node_id,
            placement,
        )
        .await
    }

    /// Look up one operation by its exact idempotency key for accept-time
    /// replay handling. The caller must still validate operation type,
    /// resource, snapshot name, and expected generation before acting on it.
    pub async fn find_snapshot_delete_replay_by_key(
        &self,
        idempotency_key: &str,
    ) -> Result<Option<SnapshotDeleteReplayRecord>, StoreError> {
        let row: Option<SnapshotDeleteReplayRow> = sqlx::query_as(
            "SELECT operation_id, idempotency_key, status, operation_type, resource_id, \
                    desired_generation, expected_generation, correlation_id, \
                    dispatch_node_id, error_code \
             FROM operations WHERE idempotency_key = $1",
        )
        .bind(idempotency_key)
        .fetch_optional(&self.pool)
        .await?;
        row.map(snapshot_delete_replay_from_row).transpose()
    }

    /// Find Core snapshot-delete operations by the caller-observed natural
    /// identity `(volume, snapshot name, expected_generation)`.
    ///
    /// This is the replay key for BFF/auto requests that carry no
    /// `meta.operation_id`: their idempotency key contains an auto-reserved
    /// generation, so it cannot be reconstructed before the first accept.
    /// The observed generation is monotonic, so a later genuine delete of the
    /// same name uses a new E and cannot be confused with this operation.
    ///
    /// More than one match is ambiguous and must fail closed; callers receive
    /// at most two rows so they can detect that case without an unbounded read.
    pub async fn find_snapshot_delete_replays_by_observation(
        &self,
        volume_id: &ResourceId,
        snapshot_name: &str,
        expected_generation: Generation,
    ) -> Result<Vec<SnapshotDeleteReplayRecord>, StoreError> {
        let expected = generation_to_i64(expected_generation)?;
        let prefixed_name = format!("snapshot_name={snapshot_name}");
        let rows: Vec<SnapshotDeleteReplayRow> = sqlx::query_as(
            "SELECT operation_id, idempotency_key, status, operation_type, resource_id, \
                    desired_generation, expected_generation, correlation_id, \
                    dispatch_node_id, error_code \
             FROM operations \
             WHERE operation_type = 'DeleteVolumeSnapshot' \
               AND resource_id = $1 \
               AND expected_generation = $2 \
               AND (correlation_id = $3 OR correlation_id = $4) \
             ORDER BY requested_at ASC, operation_id ASC \
             LIMIT 2",
        )
        .bind(volume_id.as_str())
        .bind(expected)
        .bind(snapshot_name)
        .bind(prefixed_name)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(snapshot_delete_replay_from_row)
            .collect()
    }

    /// Read one Core snapshot-delete replay record by its durable operation
    /// id. Used after the specialized create path discovers that a concurrent
    /// accept already journaled the same natural-key operation.
    pub async fn find_snapshot_delete_replay_by_operation_id(
        &self,
        operation_id: &OperationId,
    ) -> Result<Option<SnapshotDeleteReplayRecord>, StoreError> {
        let row: Option<SnapshotDeleteReplayRow> = sqlx::query_as(
            "SELECT operation_id, idempotency_key, status, operation_type, resource_id, \
                    desired_generation, expected_generation, correlation_id, \
                    dispatch_node_id, error_code \
             FROM operations WHERE operation_id = $1",
        )
        .bind(operation_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        row.map(snapshot_delete_replay_from_row).transpose()
    }

    /// Row 3: look up one Core-managed restore operation by exact
    /// idempotency key for accept-time replay validation.
    pub async fn find_restore_volume_replay_by_key(
        &self,
        idempotency_key: &str,
    ) -> Result<Option<RestoreVolumeReplayRecord>, StoreError> {
        let row: Option<SnapshotDeleteReplayRow> = sqlx::query_as(
            "SELECT operation_id, idempotency_key, status, operation_type, resource_id, \
                    desired_generation, expected_generation, correlation_id, \
                    dispatch_node_id, error_code \
             FROM operations WHERE idempotency_key = $1",
        )
        .bind(idempotency_key)
        .fetch_optional(&self.pool)
        .await?;
        row.map(restore_volume_replay_from_row).transpose()
    }

    /// Row 3: find Core-managed restore operations by the caller-observed
    /// natural identity `(volume, snapshot name, expected_generation)`.
    pub async fn find_restore_volume_replays_by_observation(
        &self,
        volume_id: &ResourceId,
        snapshot_name: &str,
        expected_generation: Generation,
    ) -> Result<Vec<RestoreVolumeReplayRecord>, StoreError> {
        let expected = generation_to_i64(expected_generation)?;
        let prefixed_name = format!("snapshot_name={snapshot_name}");
        let rows: Vec<SnapshotDeleteReplayRow> = sqlx::query_as(
            "SELECT operation_id, idempotency_key, status, operation_type, resource_id, \
                    desired_generation, expected_generation, correlation_id, \
                    dispatch_node_id, error_code \
             FROM operations \
             WHERE operation_type = 'RestoreVolume' \
               AND resource_id = $1 \
               AND expected_generation = $2 \
               AND (correlation_id = $3 OR correlation_id = $4) \
             ORDER BY requested_at ASC, operation_id ASC \
             LIMIT 2",
        )
        .bind(volume_id.as_str())
        .bind(expected)
        .bind(snapshot_name)
        .bind(prefixed_name)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(restore_volume_replay_from_row)
            .collect()
    }

    /// Row 3: read one Core-managed restore replay record by durable id.
    pub async fn find_restore_volume_replay_by_operation_id(
        &self,
        operation_id: &OperationId,
    ) -> Result<Option<RestoreVolumeReplayRecord>, StoreError> {
        let row: Option<SnapshotDeleteReplayRow> = sqlx::query_as(
            "SELECT operation_id, idempotency_key, status, operation_type, resource_id, \
                    desired_generation, expected_generation, correlation_id, \
                    dispatch_node_id, error_code \
             FROM operations WHERE operation_id = $1",
        )
        .bind(operation_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        row.map(restore_volume_replay_from_row).transpose()
    }

    /// Row 4: look up one Core-managed VM snapshot restore operation by
    /// exact idempotency key for accept-time replay validation.
    pub async fn find_restore_snapshot_replay_by_key(
        &self,
        idempotency_key: &str,
    ) -> Result<Option<RestoreSnapshotReplayRecord>, StoreError> {
        let row: Option<RestoreSnapshotReplayRow> = sqlx::query_as(
            "SELECT operation_id, idempotency_key, status, operation_type, resource_kind, \
                    resource_id, desired_generation, expected_generation, correlation_id, \
                    dispatch_node_id, error_code \
             FROM operations WHERE idempotency_key = $1",
        )
        .bind(idempotency_key)
        .fetch_optional(&self.pool)
        .await?;
        let Some(record) = row.map(restore_snapshot_replay_from_row).transpose()? else {
            return Ok(None);
        };
        validate_restore_snapshot_replay_record(&record)?;
        if record.idempotency_key != idempotency_key {
            return Err(StoreError::Conflict {
                entity: "vm_restore",
                id: record
                    .resource_id
                    .as_ref()
                    .map(ResourceId::as_str)
                    .unwrap_or("<none>")
                    .to_string(),
                reason: format!(
                    "operation {} was selected for idempotency_key '{idempotency_key}' but \
                     records '{}'",
                    record.operation_id, record.idempotency_key
                ),
            });
        }
        Ok(Some(record))
    }

    /// Row 4: find Core-managed VM snapshot restore operations by the
    /// caller-observed natural identity `(vm, source, expected_generation)`.
    pub async fn find_restore_snapshot_replays_by_observation(
        &self,
        vm_id: &ResourceId,
        source: &str,
        expected_generation: Generation,
    ) -> Result<Vec<RestoreSnapshotReplayRecord>, StoreError> {
        let expected = generation_to_i64(expected_generation)?;
        let prefixed_source = format!("source={source}");
        let encoded_source_suffix = format!(";source={source}");
        let rows: Vec<RestoreSnapshotReplayRow> = sqlx::query_as(
            "SELECT operation_id, idempotency_key, status, operation_type, resource_kind, \
                    resource_id, desired_generation, expected_generation, correlation_id, \
                    dispatch_node_id, error_code \
             FROM operations \
             WHERE operation_type = 'RestoreSnapshot' \
               AND resource_id = $1 \
               AND expected_generation = $2 \
               AND (correlation_id = $3 OR correlation_id = $4 \
                    OR (correlation_id LIKE 'restore_options_v1=%' \
                        AND substr(correlation_id, -length($5)) = $5)) \
             ORDER BY requested_at ASC, operation_id ASC \
             LIMIT 2",
        )
        .bind(vm_id.as_str())
        .bind(expected)
        .bind(source)
        .bind(prefixed_source)
        .bind(&encoded_source_suffix)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(restore_snapshot_replay_from_row)
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|record| {
                validate_restore_snapshot_replay_record(&record)?;
                validate_restore_snapshot_replay_subject(&record, vm_id)?;
                if record.expected_generation != Some(expected_generation) {
                    return Err(StoreError::Conflict {
                        entity: "vm_restore",
                        id: vm_id.to_string(),
                        reason: format!(
                            "operation {} was journaled with expected_generation {:?}, not \
                             {expected_generation}",
                            record.operation_id, record.expected_generation
                        ),
                    });
                }
                if restore_snapshot_source_from_correlation(record.correlation_id.as_deref())
                    != Some(source)
                {
                    return Err(StoreError::Conflict {
                        entity: "vm_restore",
                        id: vm_id.to_string(),
                        reason: format!(
                            "operation {} was journaled for a different RestoreSnapshot source \
                             than '{source}'",
                            record.operation_id
                        ),
                    });
                }
                Ok(record)
            })
            .collect()
    }

    /// Row 4: read one Core-managed VM snapshot restore replay record by
    /// durable id.
    pub async fn find_restore_snapshot_replay_by_operation_id(
        &self,
        operation_id: &OperationId,
    ) -> Result<Option<RestoreSnapshotReplayRecord>, StoreError> {
        let row: Option<RestoreSnapshotReplayRow> = sqlx::query_as(
            "SELECT operation_id, idempotency_key, status, operation_type, resource_kind, \
                    resource_id, desired_generation, expected_generation, correlation_id, \
                    dispatch_node_id, error_code \
             FROM operations WHERE operation_id = $1",
        )
        .bind(operation_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        let Some(record) = row.map(restore_snapshot_replay_from_row).transpose()? else {
            return Ok(None);
        };
        validate_restore_snapshot_replay_record(&record)?;
        if &record.operation_id != operation_id {
            return Err(StoreError::Conflict {
                entity: "vm_restore",
                id: record
                    .resource_id
                    .as_ref()
                    .map(ResourceId::as_str)
                    .unwrap_or("<none>")
                    .to_string(),
                reason: format!(
                    "operation {} was selected for operation_id '{operation_id}'",
                    record.operation_id
                ),
            });
        }
        Ok(Some(record))
    }

    /// Row 16: look up one Core-managed resize operation by exact
    /// idempotency key for accept-time replay validation.
    pub async fn find_resize_volume_replay_by_key(
        &self,
        idempotency_key: &str,
    ) -> Result<Option<ResizeVolumeReplayRecord>, StoreError> {
        let row: Option<ResizeVolumeReplayRow> = sqlx::query_as(
            "SELECT operation_id, idempotency_key, status, operation_type, resource_id, \
                    desired_generation, expected_generation, correlation_id, \
                    dispatch_node_id, error_code \
             FROM operations WHERE idempotency_key = $1",
        )
        .bind(idempotency_key)
        .fetch_optional(&self.pool)
        .await?;
        row.map(resize_replay_from_row).transpose()
    }

    /// Row 16: find Core-managed resize operations by the caller-observed
    /// natural identity `(volume, new size, expected_generation)`.
    pub async fn find_resize_volume_replays_by_observation(
        &self,
        volume_id: &ResourceId,
        new_size_bytes: u64,
        expected_generation: Generation,
    ) -> Result<Vec<ResizeVolumeReplayRecord>, StoreError> {
        let expected = generation_to_i64(expected_generation)?;
        let exact = format!("size={new_size_bytes}");
        let prefixed = format!("size={new_size_bytes};%");
        let rows: Vec<ResizeVolumeReplayRow> = sqlx::query_as(
            "SELECT operation_id, idempotency_key, status, operation_type, resource_id, \
                    desired_generation, expected_generation, correlation_id, \
                    dispatch_node_id, error_code \
             FROM operations \
             WHERE operation_type = 'ResizeVolume' \
               AND resource_id = $1 \
               AND expected_generation = $2 \
               AND (correlation_id = $3 OR correlation_id LIKE $4) \
             ORDER BY requested_at ASC, operation_id ASC \
             LIMIT 2",
        )
        .bind(volume_id.as_str())
        .bind(expected)
        .bind(exact)
        .bind(prefixed)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(resize_replay_from_row).collect()
    }

    /// Row 16: read one Core-managed resize replay record by durable id.
    pub async fn find_resize_volume_replay_by_operation_id(
        &self,
        operation_id: &OperationId,
    ) -> Result<Option<ResizeVolumeReplayRecord>, StoreError> {
        let row: Option<ResizeVolumeReplayRow> = sqlx::query_as(
            "SELECT operation_id, idempotency_key, status, operation_type, resource_id, \
                    desired_generation, expected_generation, correlation_id, \
                    dispatch_node_id, error_code \
             FROM operations WHERE operation_id = $1",
        )
        .bind(operation_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        row.map(resize_replay_from_row).transpose()
    }

    /// ADR-053 O2b: read an `AttachVolume` replay row by idempotency key.
    pub async fn find_attach_volume_replay_by_key(
        &self,
        idempotency_key: &str,
    ) -> Result<Option<AttachVolumeReplayRecord>, StoreError> {
        let row: Option<ResizeVolumeReplayRow> = sqlx::query_as(
            "SELECT operation_id, idempotency_key, status, operation_type, resource_id, \
                    desired_generation, expected_generation, correlation_id, \
                    dispatch_node_id, error_code \
             FROM operations WHERE idempotency_key = $1",
        )
        .bind(idempotency_key)
        .fetch_optional(&self.pool)
        .await?;
        row.map(resize_replay_from_row).transpose()
    }

    /// ADR-053 O2b: read an `AttachVolume` replay row by durable operation id.
    pub async fn find_attach_volume_replay_by_operation_id(
        &self,
        operation_id: &OperationId,
    ) -> Result<Option<AttachVolumeReplayRecord>, StoreError> {
        let row: Option<ResizeVolumeReplayRow> = sqlx::query_as(
            "SELECT operation_id, idempotency_key, status, operation_type, resource_id, \
                    desired_generation, expected_generation, correlation_id, \
                    dispatch_node_id, error_code \
             FROM operations WHERE operation_id = $1",
        )
        .bind(operation_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        row.map(resize_replay_from_row).transpose()
    }

    /// ADR-053 O2b: find online `AttachVolume` rows for a volume by the exact
    /// online correlation prefix without an operation id. Bounded by two so
    /// an ambiguous duplicate observation fails closed.
    pub async fn find_attach_volume_replays_by_correlation_prefix(
        &self,
        volume_id: &ResourceId,
        correlation_prefix: &str,
    ) -> Result<Vec<AttachVolumeReplayRecord>, StoreError> {
        let like = format!("{correlation_prefix}%");
        let rows: Vec<ResizeVolumeReplayRow> = sqlx::query_as(
            "SELECT operation_id, idempotency_key, status, operation_type, resource_id, \
                    desired_generation, expected_generation, correlation_id, \
                    dispatch_node_id, error_code \
             FROM operations \
             WHERE operation_type = 'AttachVolume' \
               AND resource_id = $1 \
               AND correlation_id LIKE $2 \
             ORDER BY requested_at ASC, operation_id ASC \
             LIMIT 2",
        )
        .bind(volume_id.as_str())
        .bind(like)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(resize_replay_from_row).collect()
    }

    /// ADR-053 O2c: read an `AttachNetwork` replay row by idempotency key.
    pub async fn find_network_attachment_replay_by_key(
        &self,
        idempotency_key: &str,
    ) -> Result<Option<NetworkAttachmentReplayRecord>, StoreError> {
        let row: Option<ResizeVolumeReplayRow> = sqlx::query_as(
            "SELECT operation_id, idempotency_key, status, operation_type, resource_id, \
                    desired_generation, expected_generation, correlation_id, \
                    dispatch_node_id, error_code \
             FROM operations WHERE idempotency_key = $1",
        )
        .bind(idempotency_key)
        .fetch_optional(&self.pool)
        .await?;
        row.map(resize_replay_from_row).transpose()
    }

    /// ADR-053 O2c: read an `AttachNetwork` replay row by durable operation id.
    pub async fn find_network_attachment_replay_by_operation_id(
        &self,
        operation_id: &OperationId,
    ) -> Result<Option<NetworkAttachmentReplayRecord>, StoreError> {
        let row: Option<ResizeVolumeReplayRow> = sqlx::query_as(
            "SELECT operation_id, idempotency_key, status, operation_type, resource_id, \
                    desired_generation, expected_generation, correlation_id, \
                    dispatch_node_id, error_code \
             FROM operations WHERE operation_id = $1",
        )
        .bind(operation_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        row.map(resize_replay_from_row).transpose()
    }

    /// ADR-053 O2c: find online `AttachNetwork` rows for a VM binding the
    /// exact attachment, authority, node, and VM correlation fields without
    /// an operation id. Bounded by two so an ambiguous duplicate observation
    /// fails closed.
    pub async fn find_online_network_attachment_replays(
        &self,
        vm_id: &ResourceId,
        attachment_id: &str,
        authority: &str,
        node_id: &str,
    ) -> Result<Vec<NetworkAttachmentReplayRecord>, StoreError> {
        let rows: Vec<ResizeVolumeReplayRow> = sqlx::query_as(
            "SELECT operation_id, idempotency_key, status, operation_type, resource_id, \
                    desired_generation, expected_generation, correlation_id, \
                    dispatch_node_id, error_code \
             FROM operations \
             WHERE operation_type = 'AttachNetwork' \
               AND resource_id = $1 \
               AND correlation_id IS NOT NULL \
               AND json_valid(correlation_id) \
               AND json_extract(correlation_id, '$.online') = 1 \
               AND json_extract(correlation_id, '$.attachment_id') = $2 \
               AND json_extract(correlation_id, '$.online_authority') = $3 \
               AND json_extract(correlation_id, '$.online_node_id') = $4 \
               AND json_extract(correlation_id, '$.revert.vm_id') = $5 \
             ORDER BY requested_at ASC, operation_id ASC \
             LIMIT 2",
        )
        .bind(vm_id.as_str())
        .bind(attachment_id)
        .bind(authority)
        .bind(node_id)
        .bind(vm_id.as_str())
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(resize_replay_from_row).collect()
    }

    /// Core-managed `DeleteVolumeSnapshot` accept with an auto-reserved
    /// dispatch generation.
    ///
    /// The caller-observed `expected_generation` is validated against the
    /// volume's durable `volume_desired_state.desired_generation` inside the
    /// same `BEGIN IMMEDIATE` transaction that reserves the dispatch
    /// generation and inserts the operation. The two generations are
    /// intentionally independent: the expected generation is the
    /// destructive precondition, while the reserved generation is the
    /// journal/dispatch identity. A replay of the same idempotency key
    /// returns the original operation and generation only when its recorded
    /// `expected_generation` matches this request; a different observation is
    /// a conflict, never a fresh destructive operation.
    pub async fn create_or_get_auto_generation_for_delete_volume_snapshot(
        &self,
        input: &AutoOperationCreateInput,
        key: AutoOperationKey,
        node_id: &str,
        volume_id: &ResourceId,
        expected_generation: Generation,
    ) -> Result<(OperationReceipt, Generation), StoreError> {
        if expected_generation.get() == 0 {
            return Err(StoreError::Conflict {
                entity: "volume_snapshot_delete",
                id: volume_id.to_string(),
                reason: "expected_generation must be greater than zero".to_string(),
            });
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;

        let (idempotency_key, generation) = match key {
            AutoOperationKey::Fixed(key) => {
                if let Some(row) = select_operation_by_key(&mut tx, &key).await? {
                    let (receipt, generation, recorded) = auto_replay_receipt_with_expected(row)?;
                    ensure_replay_identity(
                        &receipt,
                        &input.operation_type,
                        input.resource_id.as_ref(),
                    )?;
                    ensure_replay_expected_generation(
                        &receipt,
                        recorded,
                        expected_generation,
                        volume_id,
                        "volume_snapshot_delete",
                    )?;
                    tx.rollback().await?;
                    return Ok((receipt, generation));
                }
                // A concurrent first accept can journal the same natural
                // identity `(volume, snapshot, E)` under its own auto-reserved
                // generation key before this request reaches the write lock.
                // Detect it before allocating a second generation or inserting
                // a duplicate row.
                if let Some((receipt, generation)) = find_snapshot_delete_natural_replay_tx(
                    &mut tx,
                    input.resource_id.as_ref(),
                    input.operation_type.as_str(),
                    volume_id,
                    expected_generation,
                    input.correlation_id.as_deref(),
                )
                .await?
                {
                    tx.rollback().await?;
                    return Ok((receipt, generation));
                }
                let generation = allocate_generation(&mut tx).await?;
                (key, generation)
            }
            AutoOperationKey::PerGeneration(build) => {
                if let Some((receipt, generation)) = find_snapshot_delete_natural_replay_tx(
                    &mut tx,
                    input.resource_id.as_ref(),
                    input.operation_type.as_str(),
                    volume_id,
                    expected_generation,
                    input.correlation_id.as_deref(),
                )
                .await?
                {
                    tx.rollback().await?;
                    return Ok((receipt, generation));
                }
                let generation = allocate_generation(&mut tx).await?;
                (build(generation), generation)
            }
        };

        // The expected-generation check and the operation INSERT share one
        // write transaction: a concurrent mutation cannot advance the volume
        // between the caller's observation check and this journal write.
        validate_delete_snapshot_expected_generation(&mut tx, volume_id, expected_generation)
            .await?;

        let insert = sqlx::query(INSERT_OPERATION_WITH_EXPECTED_GENERATION_SQL)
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
            // Core snapshot delete is volume-local: admission and dispatch
            // are the same durable node resolved from the volume record.
            // Persist it so a later volume-row change cannot redirect the
            // destructive dispatch. The generic legacy path leaves this NULL.
            .bind(Some(node_id))
            .bind(input.requested_unix_ms)
            .bind(generation_to_i64(expected_generation)?)
            .bind(Some(node_id))
            .execute(&mut *tx)
            .await?;

        if insert.rows_affected() == 0 {
            // A racing replay is impossible under BEGIN IMMEDIATE, but keep
            // the same defensive re-select as the generic auto path: a
            // suppressed INSERT here means the node admission guard failed.
            if let Some(row) = select_operation_by_key(&mut tx, &idempotency_key).await? {
                let (receipt, generation, recorded) = auto_replay_receipt_with_expected(row)?;
                ensure_replay_identity(
                    &receipt,
                    &input.operation_type,
                    input.resource_id.as_ref(),
                )?;
                ensure_replay_expected_generation(
                    &receipt,
                    recorded,
                    expected_generation,
                    volume_id,
                    "volume_snapshot_delete",
                )?;
                tx.rollback().await?;
                return Ok((receipt, generation));
            }
            tx.rollback().await?;
            return Err(StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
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

    /// Explicit-generation counterpart of
    /// [`Self::create_or_get_auto_generation_for_delete_volume_snapshot`].
    /// `input.desired_generation` is the dispatch generation; the caller's
    /// observed generation is validated and journaled independently. On a
    /// replay the requested dispatch generation must also equal the durable
    /// operation row's generation before the receipt is returned, so a caller
    /// operation id cannot be reused with a forged `G`.
    pub async fn create_or_get_for_delete_volume_snapshot(
        &self,
        input: &OperationCreateInput,
        node_id: &str,
        volume_id: &ResourceId,
        expected_generation: Generation,
    ) -> Result<OperationReceipt, StoreError> {
        if expected_generation.get() == 0 {
            return Err(StoreError::Conflict {
                entity: "volume_snapshot_delete",
                id: volume_id.to_string(),
                reason: "expected_generation must be greater than zero".to_string(),
            });
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;

        if let Some(row) = select_operation_by_key(&mut tx, &input.idempotency_key).await? {
            let (receipt, generation, recorded) = auto_replay_receipt_with_expected(row)?;
            ensure_replay_identity(&receipt, &input.operation_type, input.resource_id.as_ref())?;
            ensure_replay_expected_generation(
                &receipt,
                recorded,
                expected_generation,
                volume_id,
                "volume_snapshot_delete",
            )?;
            ensure_replay_desired_generation(
                &receipt,
                generation,
                input.desired_generation,
                volume_id,
                "volume_snapshot_delete",
            )?;
            tx.rollback().await?;
            return Ok(receipt);
        }

        // Same natural-key dedupe as the auto path: a concurrent accept under
        // a different caller operation id must converge on the one journaled
        // operation instead of inserting a duplicate observation row.
        if let Some((receipt, recorded_generation)) = find_snapshot_delete_natural_replay_tx(
            &mut tx,
            input.resource_id.as_ref(),
            input.operation_type.as_str(),
            volume_id,
            expected_generation,
            input.correlation_id.as_deref(),
        )
        .await?
        {
            ensure_replay_desired_generation(
                &receipt,
                recorded_generation,
                input.desired_generation,
                volume_id,
                "volume_snapshot_delete",
            )?;
            tx.rollback().await?;
            return Ok(receipt);
        }

        validate_delete_snapshot_expected_generation(&mut tx, volume_id, expected_generation)
            .await?;
        let insert = sqlx::query(INSERT_OPERATION_WITH_EXPECTED_GENERATION_SQL)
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
            // Core snapshot delete is volume-local: admission and dispatch
            // are the same durable node resolved from the volume record.
            // Persist it so a later volume-row change cannot redirect the
            // destructive dispatch. The generic legacy path leaves this NULL.
            .bind(Some(node_id))
            .bind(input.requested_unix_ms)
            .bind(generation_to_i64(expected_generation)?)
            .bind(Some(node_id))
            .execute(&mut *tx)
            .await?;

        if insert.rows_affected() == 0 {
            tx.rollback().await?;
            return Err(StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
            });
        }
        tx.commit().await?;
        Ok(OperationReceipt {
            operation_id: input.operation_id.clone(),
            status: input.status,
            operation_type: input.operation_type.clone(),
            resource_id: input.resource_id.clone(),
            created: true,
        })
    }

    /// Row 16: Core-managed `ResizeVolume` accept with an auto-reserved
    /// dispatch generation. The caller-observed `expected_generation` is
    /// validated against `volume_desired_state.desired_generation` and
    /// journaled in the same `BEGIN IMMEDIATE` transaction.
    pub async fn create_or_get_auto_generation_for_resize_volume(
        &self,
        input: &AutoOperationCreateInput,
        key: AutoOperationKey,
        node_id: &str,
        volume_id: &ResourceId,
        expected_generation: Generation,
    ) -> Result<(OperationReceipt, Generation), StoreError> {
        if expected_generation.get() == 0 {
            return Err(StoreError::Conflict {
                entity: "volume_resize",
                id: volume_id.to_string(),
                reason: "expected_generation must be greater than zero".to_string(),
            });
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;

        let (idempotency_key, generation) = match key {
            AutoOperationKey::Fixed(key) => {
                if let Some(row) = select_operation_by_key(&mut tx, &key).await? {
                    let (receipt, generation, recorded) = auto_replay_receipt_with_expected(row)?;
                    ensure_replay_identity(
                        &receipt,
                        &input.operation_type,
                        input.resource_id.as_ref(),
                    )?;
                    ensure_replay_expected_generation(
                        &receipt,
                        recorded,
                        expected_generation,
                        volume_id,
                        "volume_resize",
                    )?;
                    tx.rollback().await?;
                    return Ok((receipt, generation));
                }
                if let Some((receipt, generation)) = find_resize_natural_replay_tx(
                    &mut tx,
                    input.resource_id.as_ref(),
                    &input.operation_type,
                    volume_id,
                    expected_generation,
                    input.correlation_id.as_deref(),
                )
                .await?
                {
                    tx.rollback().await?;
                    return Ok((receipt, generation));
                }
                let generation = allocate_generation(&mut tx).await?;
                (key, generation)
            }
            AutoOperationKey::PerGeneration(build) => {
                if let Some((receipt, generation)) = find_resize_natural_replay_tx(
                    &mut tx,
                    input.resource_id.as_ref(),
                    &input.operation_type,
                    volume_id,
                    expected_generation,
                    input.correlation_id.as_deref(),
                )
                .await?
                {
                    tx.rollback().await?;
                    return Ok((receipt, generation));
                }
                let generation = allocate_generation(&mut tx).await?;
                (build(generation), generation)
            }
        };

        validate_resize_expected_generation(&mut tx, volume_id, expected_generation).await?;

        let insert = sqlx::query(INSERT_OPERATION_WITH_EXPECTED_GENERATION_SQL)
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
            .bind(Some(node_id))
            .bind(input.requested_unix_ms)
            .bind(generation_to_i64(expected_generation)?)
            .bind(Some(node_id))
            .execute(&mut *tx)
            .await?;

        if insert.rows_affected() == 0 {
            if let Some(row) = select_operation_by_key(&mut tx, &idempotency_key).await? {
                let (receipt, generation, recorded) = auto_replay_receipt_with_expected(row)?;
                ensure_replay_identity(
                    &receipt,
                    &input.operation_type,
                    input.resource_id.as_ref(),
                )?;
                ensure_replay_expected_generation(
                    &receipt,
                    recorded,
                    expected_generation,
                    volume_id,
                    "volume_resize",
                )?;
                tx.rollback().await?;
                return Ok((receipt, generation));
            }
            tx.rollback().await?;
            return Err(StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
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

    /// Row 16: explicit-generation counterpart of
    /// [`Self::create_or_get_auto_generation_for_resize_volume`].
    pub async fn create_or_get_for_resize_volume(
        &self,
        input: &OperationCreateInput,
        node_id: &str,
        volume_id: &ResourceId,
        expected_generation: Generation,
    ) -> Result<OperationReceipt, StoreError> {
        if expected_generation.get() == 0 {
            return Err(StoreError::Conflict {
                entity: "volume_resize",
                id: volume_id.to_string(),
                reason: "expected_generation must be greater than zero".to_string(),
            });
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;

        if let Some(row) = select_operation_by_key(&mut tx, &input.idempotency_key).await? {
            let (receipt, generation, recorded) = auto_replay_receipt_with_expected(row)?;
            ensure_replay_identity(&receipt, &input.operation_type, input.resource_id.as_ref())?;
            ensure_replay_expected_generation(
                &receipt,
                recorded,
                expected_generation,
                volume_id,
                "volume_resize",
            )?;
            ensure_replay_desired_generation(
                &receipt,
                generation,
                input.desired_generation,
                volume_id,
                "volume_resize",
            )?;
            tx.rollback().await?;
            return Ok(receipt);
        }

        if let Some((receipt, recorded_generation)) = find_resize_natural_replay_tx(
            &mut tx,
            input.resource_id.as_ref(),
            &input.operation_type,
            volume_id,
            expected_generation,
            input.correlation_id.as_deref(),
        )
        .await?
        {
            ensure_replay_desired_generation(
                &receipt,
                recorded_generation,
                input.desired_generation,
                volume_id,
                "volume_resize",
            )?;
            tx.rollback().await?;
            return Ok(receipt);
        }

        validate_resize_expected_generation(&mut tx, volume_id, expected_generation).await?;
        let insert = sqlx::query(INSERT_OPERATION_WITH_EXPECTED_GENERATION_SQL)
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
            .bind(Some(node_id))
            .bind(input.requested_unix_ms)
            .bind(generation_to_i64(expected_generation)?)
            .bind(Some(node_id))
            .execute(&mut *tx)
            .await?;

        if insert.rows_affected() == 0 {
            tx.rollback().await?;
            return Err(StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
            });
        }
        tx.commit().await?;
        Ok(OperationReceipt {
            operation_id: input.operation_id.clone(),
            status: input.status,
            operation_type: input.operation_type.clone(),
            resource_id: input.resource_id.clone(),
            created: true,
        })
    }

    /// Row 3: Core-managed `RestoreVolume` accept with an auto-reserved
    /// dispatch generation. The caller-observed `expected_generation` is
    /// validated against `volume_desired_state.desired_generation` and
    /// journaled in the same `BEGIN IMMEDIATE` transaction.
    pub async fn create_or_get_auto_generation_for_restore_volume(
        &self,
        input: &AutoOperationCreateInput,
        key: AutoOperationKey,
        node_id: &str,
        volume_id: &ResourceId,
        expected_generation: Generation,
    ) -> Result<(OperationReceipt, Generation), StoreError> {
        if expected_generation.get() == 0 {
            return Err(StoreError::Conflict {
                entity: "volume_restore",
                id: volume_id.to_string(),
                reason: "expected_generation must be greater than zero".to_string(),
            });
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;

        let (idempotency_key, generation) = match key {
            AutoOperationKey::Fixed(key) => {
                if let Some(row) = select_operation_by_key(&mut tx, &key).await? {
                    let (receipt, generation, recorded) = auto_replay_receipt_with_expected(row)?;
                    ensure_replay_identity(
                        &receipt,
                        &input.operation_type,
                        input.resource_id.as_ref(),
                    )?;
                    ensure_replay_expected_generation(
                        &receipt,
                        recorded,
                        expected_generation,
                        volume_id,
                        "volume_restore",
                    )?;
                    tx.rollback().await?;
                    return Ok((receipt, generation));
                }
                if let Some((receipt, generation)) = find_restore_natural_replay_tx(
                    &mut tx,
                    input.resource_id.as_ref(),
                    &input.operation_type,
                    volume_id,
                    expected_generation,
                    input.correlation_id.as_deref(),
                )
                .await?
                {
                    tx.rollback().await?;
                    return Ok((receipt, generation));
                }
                let generation = allocate_generation(&mut tx).await?;
                (key, generation)
            }
            AutoOperationKey::PerGeneration(build) => {
                if let Some((receipt, generation)) = find_restore_natural_replay_tx(
                    &mut tx,
                    input.resource_id.as_ref(),
                    &input.operation_type,
                    volume_id,
                    expected_generation,
                    input.correlation_id.as_deref(),
                )
                .await?
                {
                    tx.rollback().await?;
                    return Ok((receipt, generation));
                }
                let generation = allocate_generation(&mut tx).await?;
                (build(generation), generation)
            }
        };

        validate_restore_expected_generation(&mut tx, volume_id, expected_generation).await?;

        let insert = sqlx::query(INSERT_OPERATION_WITH_EXPECTED_GENERATION_SQL)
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
            .bind(Some(node_id))
            .bind(input.requested_unix_ms)
            .bind(generation_to_i64(expected_generation)?)
            .bind(Some(node_id))
            .execute(&mut *tx)
            .await?;

        if insert.rows_affected() == 0 {
            if let Some(row) = select_operation_by_key(&mut tx, &idempotency_key).await? {
                let (receipt, generation, recorded) = auto_replay_receipt_with_expected(row)?;
                ensure_replay_identity(
                    &receipt,
                    &input.operation_type,
                    input.resource_id.as_ref(),
                )?;
                ensure_replay_expected_generation(
                    &receipt,
                    recorded,
                    expected_generation,
                    volume_id,
                    "volume_restore",
                )?;
                tx.rollback().await?;
                return Ok((receipt, generation));
            }
            tx.rollback().await?;
            return Err(StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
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

    /// Row 3: explicit-generation counterpart of
    /// [`Self::create_or_get_auto_generation_for_restore_volume`].
    pub async fn create_or_get_for_restore_volume(
        &self,
        input: &OperationCreateInput,
        node_id: &str,
        volume_id: &ResourceId,
        expected_generation: Generation,
    ) -> Result<OperationReceipt, StoreError> {
        if expected_generation.get() == 0 {
            return Err(StoreError::Conflict {
                entity: "volume_restore",
                id: volume_id.to_string(),
                reason: "expected_generation must be greater than zero".to_string(),
            });
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;

        if let Some(row) = select_operation_by_key(&mut tx, &input.idempotency_key).await? {
            let (receipt, generation, recorded) = auto_replay_receipt_with_expected(row)?;
            ensure_replay_identity(&receipt, &input.operation_type, input.resource_id.as_ref())?;
            ensure_replay_expected_generation(
                &receipt,
                recorded,
                expected_generation,
                volume_id,
                "volume_restore",
            )?;
            ensure_replay_desired_generation(
                &receipt,
                generation,
                input.desired_generation,
                volume_id,
                "volume_restore",
            )?;
            tx.rollback().await?;
            return Ok(receipt);
        }

        if let Some((receipt, recorded_generation)) = find_restore_natural_replay_tx(
            &mut tx,
            input.resource_id.as_ref(),
            &input.operation_type,
            volume_id,
            expected_generation,
            input.correlation_id.as_deref(),
        )
        .await?
        {
            ensure_replay_desired_generation(
                &receipt,
                recorded_generation,
                input.desired_generation,
                volume_id,
                "volume_restore",
            )?;
            tx.rollback().await?;
            return Ok(receipt);
        }

        validate_restore_expected_generation(&mut tx, volume_id, expected_generation).await?;
        let insert = sqlx::query(INSERT_OPERATION_WITH_EXPECTED_GENERATION_SQL)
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
            .bind(Some(node_id))
            .bind(input.requested_unix_ms)
            .bind(generation_to_i64(expected_generation)?)
            .bind(Some(node_id))
            .execute(&mut *tx)
            .await?;

        if insert.rows_affected() == 0 {
            tx.rollback().await?;
            return Err(StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
            });
        }
        tx.commit().await?;
        Ok(OperationReceipt {
            operation_id: input.operation_id.clone(),
            status: input.status,
            operation_type: input.operation_type.clone(),
            resource_id: input.resource_id.clone(),
            created: true,
        })
    }

    /// Row 4: Core-managed `RestoreSnapshot` accept with an auto-reserved
    /// dispatch generation. The caller-observed `expected_generation` is
    /// validated against `vm_desired_state.desired_generation` and journaled
    /// in the same `BEGIN IMMEDIATE` transaction. VM desired state is never
    /// written or bumped by a restore.
    pub async fn create_or_get_auto_generation_for_restore_snapshot(
        &self,
        input: &AutoOperationCreateInput,
        key: AutoOperationKey,
        node_id: &str,
        vm_id: &ResourceId,
        expected_generation: Generation,
    ) -> Result<(OperationReceipt, Generation), StoreError> {
        if expected_generation.get() == 0 {
            return Err(StoreError::Conflict {
                entity: "vm_restore",
                id: vm_id.to_string(),
                reason: "expected_generation must be greater than zero".to_string(),
            });
        }
        validate_restore_snapshot_input(
            &input.operation_type,
            input.resource_kind,
            input.resource_id.as_ref(),
            vm_id,
            node_id,
            None,
        )?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;

        let (idempotency_key, generation) = match key {
            AutoOperationKey::Fixed(key) => {
                validate_restore_snapshot_idempotency_key(vm_id, &key)?;
                if let Some(record) =
                    select_restore_snapshot_replay_by_key_tx(&mut tx, &key).await?
                {
                    ensure_restore_snapshot_replay_identity(&record, vm_id, node_id, Some(&key))?;
                    let (receipt, generation, recorded) =
                        restore_snapshot_receipt_and_generations(&record)?;
                    ensure_replay_expected_generation(
                        &receipt,
                        recorded,
                        expected_generation,
                        vm_id,
                        "vm_restore",
                    )?;
                    tx.rollback().await?;
                    return Ok((receipt, generation));
                }
                if let Some((receipt, generation)) = find_restore_snapshot_natural_replay_tx(
                    &mut tx,
                    input.resource_kind,
                    input.resource_id.as_ref(),
                    &input.operation_type,
                    vm_id,
                    node_id,
                    expected_generation,
                    input.correlation_id.as_deref(),
                )
                .await?
                {
                    tx.rollback().await?;
                    return Ok((receipt, generation));
                }
                let generation = allocate_generation(&mut tx).await?;
                (key, generation)
            }
            AutoOperationKey::PerGeneration(build) => {
                if let Some((receipt, generation)) = find_restore_snapshot_natural_replay_tx(
                    &mut tx,
                    input.resource_kind,
                    input.resource_id.as_ref(),
                    &input.operation_type,
                    vm_id,
                    node_id,
                    expected_generation,
                    input.correlation_id.as_deref(),
                )
                .await?
                {
                    tx.rollback().await?;
                    return Ok((receipt, generation));
                }
                let generation = allocate_generation(&mut tx).await?;
                (build(generation), generation)
            }
        };
        validate_restore_snapshot_idempotency_key(vm_id, &idempotency_key)?;

        validate_restore_snapshot_expected_generation(&mut tx, vm_id, expected_generation).await?;

        let insert = sqlx::query(INSERT_OPERATION_WITH_EXPECTED_GENERATION_SQL)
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
            .bind(Some(node_id))
            .bind(input.requested_unix_ms)
            .bind(generation_to_i64(expected_generation)?)
            .bind(Some(node_id))
            .execute(&mut *tx)
            .await?;

        if insert.rows_affected() == 0 {
            if let Some(record) =
                select_restore_snapshot_replay_by_key_tx(&mut tx, &idempotency_key).await?
            {
                ensure_restore_snapshot_replay_identity(
                    &record,
                    vm_id,
                    node_id,
                    Some(&idempotency_key),
                )?;
                let (receipt, generation, recorded) =
                    restore_snapshot_receipt_and_generations(&record)?;
                ensure_replay_expected_generation(
                    &receipt,
                    recorded,
                    expected_generation,
                    vm_id,
                    "vm_restore",
                )?;
                tx.rollback().await?;
                return Ok((receipt, generation));
            }
            tx.rollback().await?;
            return Err(StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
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

    /// #1213: generation-fenced media/boot-order accept with an auto-reserved
    /// dispatch generation.
    ///
    /// The caller-observed `expected_generation` is the durable VM
    /// `vm_desired_state.desired_generation` precondition; it is validated
    /// inside the same `BEGIN IMMEDIATE` transaction that reserves and
    /// journals the dispatch generation. The two generations are independent:
    /// the auto-reserved generation is the operation/dispatch identity, while
    /// the expected generation only fences the caller's observation. When the
    /// additive wire field is absent (`None`), the same transaction still
    /// validates live VM desired-state presence, a positive current generation,
    /// and durable stopped state before journaling, binding NULL in
    /// `operations.expected_generation`.
    ///
    /// A replay of the same fixed key returns the original operation/generation
    /// only when its recorded `expected_generation` matches this request; a
    /// changed or missing observation is a conflict and never journals a
    /// duplicate operation. Legacy parent-shaped rows whose
    /// `operations.expected_generation` is NULL fall back to the positive
    /// `expected_generation` embedded in their media/boot-order correlation
    /// JSON (malformed legacy correlation fails closed).
    pub async fn create_or_get_auto_generation_for_media_boot(
        &self,
        input: &AutoOperationCreateInput,
        key: AutoOperationKey,
        node_id: &str,
        vm_id: &ResourceId,
        expected_generation: Option<Generation>,
    ) -> Result<(OperationReceipt, Generation), StoreError> {
        if expected_generation.is_some_and(|generation| generation.get() == 0) {
            return Err(StoreError::Conflict {
                entity: "vm_media",
                id: vm_id.to_string(),
                reason: "expected_generation must be greater than zero".to_string(),
            });
        }
        validate_media_boot_input(
            &input.operation_type,
            input.resource_kind,
            input.resource_id.as_ref(),
            vm_id,
            node_id,
        )?;
        if let AutoOperationKey::Fixed(key) = &key {
            if key.trim().is_empty() {
                return Err(StoreError::Conflict {
                    entity: "vm_media",
                    id: vm_id.to_string(),
                    reason: "media/boot-order store helper requires a non-empty \
                             idempotency_key"
                        .to_string(),
                });
            }
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;

        let (idempotency_key, generation) = match key {
            AutoOperationKey::Fixed(key) => {
                if let Some(row) = select_media_boot_operation_by_key(&mut tx, &key).await? {
                    let (receipt, generation, recorded, correlation_id) =
                        auto_media_boot_replay_receipt_with_expected(row)?;
                    ensure_replay_identity(
                        &receipt,
                        &input.operation_type,
                        input.resource_id.as_ref(),
                    )?;
                    let recorded = media_boot_replay_expected_generation(
                        &receipt,
                        recorded,
                        correlation_id.as_deref(),
                        vm_id,
                    )?;
                    ensure_media_boot_replay_expected_generation(
                        &receipt,
                        recorded,
                        expected_generation,
                        vm_id,
                    )?;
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
        if idempotency_key.trim().is_empty() {
            return Err(StoreError::Conflict {
                entity: "vm_media",
                id: vm_id.to_string(),
                reason: "media/boot-order store helper requires a non-empty idempotency_key"
                    .to_string(),
            });
        }

        // The expected-generation and stopped-state checks share one write
        // transaction with the operation INSERT: a concurrent mutation cannot
        // advance the VM generation or start the VM between the caller's
        // preflight and this journal write. A race or mismatch fails closed
        // with no operation journaled.
        validate_media_boot_expected_generation(&mut tx, vm_id, expected_generation).await?;

        let insert = sqlx::query(INSERT_OPERATION_WITH_EXPECTED_GENERATION_SQL)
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
            .bind(Some(node_id))
            .bind(input.requested_unix_ms)
            .bind(expected_generation.map(generation_to_i64).transpose()?)
            .bind(Some(node_id))
            .execute(&mut *tx)
            .await?;

        if insert.rows_affected() == 0 {
            // A racing replay is impossible under BEGIN IMMEDIATE, but keep
            // the same defensive re-select as the other generation-fenced
            // auto paths: a suppressed INSERT here means the node admission
            // guard failed.
            if let Some(row) = select_media_boot_operation_by_key(&mut tx, &idempotency_key).await?
            {
                let (receipt, generation, recorded, correlation_id) =
                    auto_media_boot_replay_receipt_with_expected(row)?;
                ensure_replay_identity(
                    &receipt,
                    &input.operation_type,
                    input.resource_id.as_ref(),
                )?;
                let recorded = media_boot_replay_expected_generation(
                    &receipt,
                    recorded,
                    correlation_id.as_deref(),
                    vm_id,
                )?;
                ensure_media_boot_replay_expected_generation(
                    &receipt,
                    recorded,
                    expected_generation,
                    vm_id,
                )?;
                tx.rollback().await?;
                return Ok((receipt, generation));
            }
            tx.rollback().await?;
            return Err(StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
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

    /// Row 4: explicit-generation counterpart of
    /// [`Self::create_or_get_auto_generation_for_restore_snapshot`].
    pub async fn create_or_get_for_restore_snapshot(
        &self,
        input: &OperationCreateInput,
        node_id: &str,
        vm_id: &ResourceId,
        expected_generation: Generation,
    ) -> Result<OperationReceipt, StoreError> {
        if expected_generation.get() == 0 {
            return Err(StoreError::Conflict {
                entity: "vm_restore",
                id: vm_id.to_string(),
                reason: "expected_generation must be greater than zero".to_string(),
            });
        }
        validate_restore_snapshot_input(
            &input.operation_type,
            input.resource_kind,
            input.resource_id.as_ref(),
            vm_id,
            node_id,
            Some(&input.idempotency_key),
        )?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;

        if let Some(record) =
            select_restore_snapshot_replay_by_key_tx(&mut tx, &input.idempotency_key).await?
        {
            ensure_restore_snapshot_replay_identity(
                &record,
                vm_id,
                node_id,
                Some(&input.idempotency_key),
            )?;
            let (receipt, generation, recorded) =
                restore_snapshot_receipt_and_generations(&record)?;
            ensure_replay_expected_generation(
                &receipt,
                recorded,
                expected_generation,
                vm_id,
                "vm_restore",
            )?;
            ensure_replay_desired_generation(
                &receipt,
                generation,
                input.desired_generation,
                vm_id,
                "vm_restore",
            )?;
            tx.rollback().await?;
            return Ok(receipt);
        }

        if let Some((receipt, recorded_generation)) = find_restore_snapshot_natural_replay_tx(
            &mut tx,
            input.resource_kind,
            input.resource_id.as_ref(),
            &input.operation_type,
            vm_id,
            node_id,
            expected_generation,
            input.correlation_id.as_deref(),
        )
        .await?
        {
            ensure_replay_desired_generation(
                &receipt,
                recorded_generation,
                input.desired_generation,
                vm_id,
                "vm_restore",
            )?;
            tx.rollback().await?;
            return Ok(receipt);
        }

        validate_restore_snapshot_expected_generation(&mut tx, vm_id, expected_generation).await?;
        let insert = sqlx::query(INSERT_OPERATION_WITH_EXPECTED_GENERATION_SQL)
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
            .bind(Some(node_id))
            .bind(input.requested_unix_ms)
            .bind(generation_to_i64(expected_generation)?)
            .bind(Some(node_id))
            .execute(&mut *tx)
            .await?;

        if insert.rows_affected() == 0 {
            tx.rollback().await?;
            return Err(StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
            });
        }
        tx.commit().await?;
        Ok(OperationReceipt {
            operation_id: input.operation_id.clone(),
            status: input.status,
            operation_type: input.operation_type.clone(),
            resource_id: input.resource_id.clone(),
            created: true,
        })
    }

    async fn create_or_get_auto_generation_inner(
        &self,
        input: &AutoOperationCreateInput,
        key: AutoOperationKey,
        admission_node_id: Option<&str>,
        dispatch_node_id: Option<&str>,
        placement: Option<&VolumePlacementGuard>,
    ) -> Result<(OperationReceipt, Generation), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;

        // A fixed key is known before allocation, so an idempotent replay is
        // detected without reserving (and then burning) a generation. A
        // `PerGeneration` key needs the reserved number, so allocate exactly
        // once here and use that same value for the key and the row.
        let (idempotency_key, generation) = match key {
            AutoOperationKey::Fixed(key) => {
                if let Some(row) = select_operation_by_key(&mut tx, &key).await? {
                    if row.2.is_none() {
                        // A legacy fixed-key (`request:<id>`) row can predate
                        // auto-generation and carry no recorded generation.
                        // Reserve and record one in the same BEGIN IMMEDIATE
                        // transaction while preserving the fixed key so later
                        // replays resolve the row instead of failing with
                        // InvalidConfiguration. A mismatched replay is refused
                        // before touching the unrelated row.
                        let (operation_id_raw, status_raw, _, operation_type, resource_id_raw, _) =
                            row;
                        let recorded_resource = resource_id_raw.as_deref();
                        let requested_resource = input.resource_id.as_ref().map(ResourceId::as_str);
                        if operation_type != input.operation_type
                            || recorded_resource != requested_resource
                        {
                            let reason = format!(
                                "already exists for {} on resource {}, not this {} on resource {}",
                                operation_type,
                                recorded_resource.unwrap_or("<none>"),
                                input.operation_type,
                                requested_resource.unwrap_or("<none>"),
                            );
                            tx.rollback().await?;
                            return Err(StoreError::Conflict {
                                entity: "operation",
                                id: operation_id_raw,
                                reason,
                            });
                        }
                        let generation = allocate_generation(&mut tx).await?;
                        sqlx::query(
                            "UPDATE operations SET desired_generation = $2 \
                             WHERE operation_id = $1 AND desired_generation IS NULL",
                        )
                        .bind(&operation_id_raw)
                        .bind(generation_to_i64(generation)?)
                        .execute(&mut *tx)
                        .await?;
                        let receipt = OperationReceipt {
                            operation_id: OperationId::new(operation_id_raw).map_err(|e| {
                                StoreError::InvalidConfiguration {
                                    reason: e.to_string(),
                                }
                            })?,
                            status: status_raw.parse().map_err(|e: _| {
                                StoreError::InvalidConfiguration {
                                    reason: format!("invalid operation status in database: {e}"),
                                }
                            })?,
                            operation_type,
                            resource_id: resource_id_raw.map(ResourceId::new).transpose().map_err(
                                |e| StoreError::InvalidConfiguration {
                                    reason: format!(
                                        "invalid operation resource id in database: {e}"
                                    ),
                                },
                            )?,
                            created: false,
                        };
                        tx.commit().await?;
                        return Ok((receipt, generation));
                    }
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

        // #1081: the guard runs under this same BEGIN IMMEDIATE transaction,
        // after the fixed-key replay check. A stale placement aborts before
        // the INSERT; dropping the transaction rolls back the reserved
        // generation too.
        if let Some(placement) = placement {
            ensure_volume_placement_guard(&mut tx, placement, &input.operation_type).await?;
        }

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
            .bind(dispatch_node_id)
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
        dispatch_node_id: Option<&str>,
        placement: Option<&VolumePlacementGuard>,
    ) -> Result<OperationReceipt, StoreError> {
        // #1081: only the attach accept path supplies a placement snapshot.
        // Keep the legacy statement-only path for every other operation.
        if let Some(placement) = placement {
            return self
                .create_or_get_guarded_inner(input, admission_node_id, dispatch_node_id, placement)
                .await;
        }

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
            .bind(dispatch_node_id)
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

    /// Transactional variant of [`Self::create_or_get_inner`] for #1081
    /// volume attach/detach admission. The placement guard and the operation
    /// INSERT share one `BEGIN IMMEDIATE`; an idempotent replay skips the
    /// guard because it writes nothing (matching the legacy admission-guard
    /// replay semantics).
    async fn create_or_get_guarded_inner(
        &self,
        input: &OperationCreateInput,
        admission_node_id: Option<&str>,
        dispatch_node_id: Option<&str>,
        placement: &VolumePlacementGuard,
    ) -> Result<OperationReceipt, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;

        let key_exists = select_operation_by_key(&mut tx, &input.idempotency_key)
            .await?
            .is_some();
        if !key_exists {
            ensure_volume_placement_guard(&mut tx, placement, &input.operation_type).await?;
        }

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
            .bind(dispatch_node_id)
            .bind(input.requested_unix_ms)
            .bind(admission_node_id)
            .execute(&mut *tx)
            .await?;
        let created = insert.rows_affected() > 0;

        let row =
            sqlx::query_as::<_, (String, String, String, Option<String>)>(SELECT_OPERATION_SQL)
                .bind(&input.idempotency_key)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(row) = row else {
            return Err(match admission_node_id {
                Some(node_id) => StoreError::NotFound {
                    entity: "node",
                    id: node_id.to_string(),
                },
                None => StoreError::InvalidConfiguration {
                    reason: "guarded operation insert produced no row and has no \
                             idempotency record"
                        .to_string(),
                },
            });
        };
        tx.commit().await?;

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

    /// P7-5: atomically journal and accept a Core-managed migration operation.
    ///
    /// The operation row is inserted directly as `Accepted`, together with the
    /// immutable Core migration row/fences, exactly one `OperationStarted`
    /// event, and the adopted audit row, inside one `BEGIN IMMEDIATE`
    /// transaction. There is no `Pending` window and no accepted-without-Core-
    /// row gap. Replays validate the persisted operation identity and Core
    /// fences and write nothing (no event, no audit, no status rewrite); a
    /// mismatched request or fence set is a typed fail-closed conflict.
    pub async fn create_and_accept_core_migration(
        &self,
        admission: CoreMigrationAdmission<'_>,
    ) -> Result<CoreMigrationAcceptance, StoreError> {
        let CoreMigrationAdmission { input, audit, core } = admission;
        if core.operation_id != input.operation_id.as_str() {
            return Err(StoreError::InvalidConfiguration {
                reason: "Core migration operation_id must match the accepted operation".to_string(),
            });
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;

        let resource_id_raw = input.resource_id.as_ref().map(ResourceId::as_str);
        let derived_key = |generation: Generation| {
            let base = match input.idempotency_discriminator.as_deref() {
                Some(discriminator) => format!(
                    "{}:{}:{}:{}:{}",
                    input.operation_type,
                    input.admission_node_id,
                    resource_id_raw.unwrap_or(""),
                    generation,
                    discriminator
                ),
                None => format!(
                    "{}:{}:{}:{}",
                    input.operation_type,
                    input.admission_node_id,
                    resource_id_raw.unwrap_or(""),
                    generation
                ),
            };
            base
        };

        let maybe_key = match (&input.idempotency_key, input.desired_generation) {
            (Some(key), _) => Some(key.clone()),
            (None, Some(generation)) => Some(derived_key(generation)),
            (None, None) => None,
        };

        // Resolve both uniqueness dimensions before INSERT: an existing
        // operation id must not fall through as a raw SQLite PRIMARY KEY
        // violation, and an existing idempotency key is a replay even when
        // the incoming operation id was freshly generated.
        if let Some(row) =
            select_core_migration_replay_by_id(&mut tx, input.operation_id.as_str()).await?
        {
            let acceptance = replay_core_migration_admission(
                &mut tx,
                row,
                &input,
                core,
                &derived_key,
                maybe_key.as_deref(),
            )
            .await?;
            tx.rollback().await?;
            return Ok(acceptance);
        }
        if let Some(key) = maybe_key.as_deref() {
            if let Some(row) = select_core_migration_replay_by_key(&mut tx, key).await? {
                let acceptance = replay_core_migration_admission(
                    &mut tx,
                    row,
                    &input,
                    core,
                    &derived_key,
                    Some(key),
                )
                .await?;
                tx.rollback().await?;
                return Ok(acceptance);
            }
        }

        let desired_generation = match input.desired_generation {
            Some(generation) => generation,
            None => allocate_generation(&mut tx).await?,
        };
        let idempotency_key = match maybe_key {
            Some(key) => key,
            None => derived_key(desired_generation),
        };

        let insert = sqlx::query(INSERT_OPERATION_SQL)
            .bind(input.operation_id.as_str())
            .bind(&idempotency_key)
            .bind(input.resource_kind.as_str())
            .bind(resource_id_raw)
            .bind(&input.operation_type)
            .bind(OperationStatus::Accepted.as_str())
            .bind(&input.requested_by)
            .bind(&input.updated_by)
            .bind(Some(generation_to_i64(desired_generation)?))
            .bind(None::<i64>)
            .bind(&input.correlation_id)
            .bind(&input.dispatch_node_id)
            .bind(input.requested_unix_ms)
            .bind(Some(input.admission_node_id.as_str()))
            .execute(&mut *tx)
            .await
            .map_err(|error| {
                if error
                    .as_database_error()
                    .is_some_and(|db| db.is_unique_violation())
                {
                    StoreError::Conflict {
                        entity: "operation",
                        id: input.operation_id.to_string(),
                        reason: "MIGRATION_CORE_FENCE_MISMATCH: operation identity already exists"
                            .to_string(),
                    }
                } else {
                    StoreError::Database(error)
                }
            })?;

        if insert.rows_affected() == 0 {
            return Err(StoreError::NotFound {
                entity: "node",
                id: input.admission_node_id,
            });
        }

        insert_core_migration_in_tx(&mut tx, core).await?;
        if let Some(event) = input.event.as_ref() {
            EventRepository::new(self.pool.clone())
                .append_on_tx(&mut tx, event)
                .await?;
        }
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(CoreMigrationAcceptance {
            operation_id: input.operation_id,
            desired_generation,
            status: OperationStatus::Accepted,
            created: true,
            enqueued: audit.is_some(),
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

    /// Transactional form of [`Self::complete_if_active`] used when a
    /// migration-row classification/park and the parent operation terminal
    /// write must commit atomically. Terminal rows are still never rewritten.
    pub async fn complete_if_active_in_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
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
            .execute(&mut **tx)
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

    /// Atomically write a terminal network attachment operation outcome and
    /// revert its optimistic `vm_nic_desired_state` write on failure.
    pub async fn complete_terminal_network_attachment_operation(
        &self,
        input: &OperationStatusUpdateInput,
        revert: Option<&NetworkAttachmentRevert>,
        guard: TerminalStatusGuard,
    ) -> Result<bool, StoreError> {
        let sql = match guard {
            TerminalStatusGuard::ActiveOnly => COMPLETE_OPERATION_IF_ACTIVE_SQL,
            TerminalStatusGuard::Unconditional => UPDATE_OPERATION_STATUS_SQL,
        };
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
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
            .execute(&mut *tx)
            .await?
            .rows_affected()
            > 0;
        if status_applied && input.status != OperationStatus::Succeeded {
            if let Some(revert) = revert {
                let _ = revert_network_attachment_in(&mut tx, revert).await?;
            }
        }
        tx.commit().await?;
        Ok(status_applied)
    }

    /// #1213: atomically write a terminal media/boot-order operation outcome
    /// and revert its optimistic desired-state write on failure.
    pub async fn complete_terminal_media_boot_operation(
        &self,
        input: &OperationStatusUpdateInput,
        revert: Option<&MediaBootRevert>,
        guard: TerminalStatusGuard,
    ) -> Result<bool, StoreError> {
        let sql = match guard {
            TerminalStatusGuard::ActiveOnly => COMPLETE_OPERATION_IF_ACTIVE_SQL,
            TerminalStatusGuard::Unconditional => UPDATE_OPERATION_STATUS_SQL,
        };
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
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
            .execute(&mut *tx)
            .await?
            .rows_affected()
            > 0;
        if status_applied && input.status != OperationStatus::Succeeded {
            if let Some(revert) = revert {
                let _ = revert_media_boot_in(&mut tx, revert).await?;
            }
        }
        tx.commit().await?;
        Ok(status_applied)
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
                let completion = complete_terminal_and_clear_snapshot_intent_in(
                    &mut tx,
                    input,
                    &operation_type,
                    volume_id,
                    snapshot_name,
                    guard,
                    None,
                )
                .await?;
                if completion.status_applied
                    && input.status != OperationStatus::Succeeded
                    && matches!(
                        operation_type.as_str(),
                        "AttachNetwork" | "DetachNetwork" | "ReplaceNetworkAttachment"
                    )
                {
                    let revert =
                        network_attachment_revert_from_correlation(correlation_id.as_deref())?;
                    let _ = revert_network_attachment_in(&mut tx, &revert).await?;
                }
                if completion.status_applied
                    && input.status != OperationStatus::Succeeded
                    && matches!(
                        operation_type.as_str(),
                        "AttachIsoMedia" | "DetachIsoMedia" | "UpdateBootOrder"
                    )
                {
                    let revert = media_boot_revert_from_correlation(correlation_id.as_deref())?;
                    let _ = revert_media_boot_in(&mut tx, &revert).await?;
                }
                completion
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
        self.complete_reclaimed_clone_target_with_audit(reclaim, None)
            .await
    }

    /// [`Self::complete_reclaimed_clone_target`] with the request's audit
    /// outbox row enqueued in the same transaction as the target delete and
    /// reclaim audit operation.
    pub async fn complete_reclaimed_clone_target_with_audit(
        &self,
        reclaim: &ReclaimCloneTarget<'_>,
        audit: Option<&AuditOutboxInsert>,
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

        let audit_operation_id = match reclaim.audit_operation_id {
            Some(id) if !id.trim().is_empty() => id.trim().to_string(),
            _ => format!("op-reclaim-{}", uuid::Uuid::new_v4()),
        };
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
            // dispatch_node_id: reclaim is a control-plane audit row.
            .bind(None::<&str>)
            .bind(reclaim.now_unix_ms)
            // admission_node_id: the reclaim transaction already guards
            // the volume/clone state; it is not node-dispatched work.
            .bind(None::<&str>)
            .execute(&mut *tx)
            .await?;

        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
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

    /// Terminal-complete a synchronous control-plane-only operation that was
    /// never dispatched to an agent. Active rows and legacy retryable
    /// `Failed` rows (including `DISPATCH_FAILED`, `INTENT_PERSISTENCE_FAILED`,
    /// and `DRAIN_BLOCKED`) may transition to `Succeeded`; every other
    /// terminal state, in particular `Failed/NODE_REMOVED`, stays immutable.
    pub async fn complete_node_control_succeeded(
        &self,
        operation_id: &OperationId,
        updated_by: Option<&str>,
        updated_unix_ms: i64,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(COMPLETE_NODE_CONTROL_SUCCEEDED_SQL)
            .bind(operation_id.as_str())
            .bind(updated_by)
            .bind(updated_unix_ms)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Guarded failure transition for a synchronous node-control row. See
    /// [`FAIL_NODE_CONTROL_RETRYABLE_SQL`]; returns `false` when the row is
    /// already strict terminal (`Succeeded`, `NODE_REMOVED`, etc.) or is a
    /// legacy retryable failure whose node is already tombstoned.
    pub async fn fail_node_control_retryable(
        &self,
        operation_id: &OperationId,
        error_code: &str,
        error_message: &str,
        updated_by: Option<&str>,
        updated_unix_ms: i64,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(FAIL_NODE_CONTROL_RETRYABLE_SQL)
            .bind(operation_id.as_str())
            .bind(error_code)
            .bind(error_message)
            .bind(updated_by)
            .bind(updated_unix_ms)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Fail every retryable node-control row for one node under a single
    /// `BEGIN IMMEDIATE` node-liveness fence.
    ///
    /// The write transaction serializes the reconciliation against the node
    /// removal transaction. If removal won before or during the scan (or the
    /// node row disappeared), every retryable row is terminalized
    /// `Failed/NODE_REMOVED` — never rewritten to the caller's failure code —
    /// and `node_removed` is reported even when the operation-id scan is
    /// empty. If the node stays live, each retryable row gets the guarded
    /// failure transition and its id is returned so the caller emits exactly
    /// one `OperationFailed` event for each real transition. Strict terminal
    /// rows stay untouched in both outcomes.
    pub async fn fail_node_control_operations_fenced(
        &self,
        operation_type: &str,
        node_id: &str,
        error_code: &str,
        error_message: &str,
        updated_by: Option<&str>,
        updated_unix_ms: i64,
    ) -> Result<NodeControlFailureReconciliation, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let mut node_removed = !node_is_live_on(&mut tx, node_id).await?;
        let mut failed_operation_ids = Vec::new();

        if !node_removed {
            let ids = sqlx::query_scalar::<_, String>(
                r#"
                SELECT operation_id
                FROM operations
                WHERE operation_type = $1
                  AND resource_kind = 'node'
                  AND resource_id = $2
                  AND (
                      status IN ('Pending', 'Accepted', 'Running', 'RetryPending')
                      OR (
                          status = 'Failed'
                          AND COALESCE(error_code, '') != 'NODE_REMOVED'
                      )
                  )
                ORDER BY rowid ASC
                "#,
            )
            .bind(operation_type)
            .bind(node_id)
            .fetch_all(&mut *tx)
            .await?;

            for id in ids {
                // Recheck under the fence before every row write so a removal
                // observed between the scan and this update wins instead of
                // rewriting a tombstoned row to DRAIN_BLOCKED.
                if !node_is_live_on(&mut tx, node_id).await? {
                    node_removed = true;
                    break;
                }
                let result = sqlx::query(FAIL_NODE_CONTROL_RETRYABLE_SQL)
                    .bind(&id)
                    .bind(error_code)
                    .bind(error_message)
                    .bind(updated_by)
                    .bind(updated_unix_ms)
                    .execute(&mut *tx)
                    .await?;
                if result.rows_affected() > 0 {
                    failed_operation_ids.push(id);
                }
                if !node_is_live_on(&mut tx, node_id).await? {
                    node_removed = true;
                    break;
                }
            }
        }

        if node_removed {
            let removed_message = format!("node {node_id} was removed");
            sqlx::query(FAIL_NODE_CONTROL_OPERATIONS_NODE_REMOVED_SQL)
                .bind(operation_type)
                .bind(node_id)
                .bind(&removed_message)
                .bind(updated_unix_ms)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            return Ok(NodeControlFailureReconciliation {
                failed_operation_ids: Vec::new(),
                node_removed: true,
            });
        }

        tx.commit().await?;
        Ok(NodeControlFailureReconciliation {
            failed_operation_ids,
            node_removed: false,
        })
    }

    /// Every node-control row for one resource that is still eligible for
    /// truthful synchronous completion (active or legacy retryable `Failed`).
    /// Used to reconcile stale sibling rows after the current request's
    /// required state writes and audit commit succeed.
    pub async fn completable_node_control_operation_ids(
        &self,
        operation_type: &str,
        resource_kind: &str,
        resource_id: &str,
    ) -> Result<Vec<String>, StoreError> {
        let ids = sqlx::query_scalar::<_, String>(
            r#"
            SELECT operation_id
            FROM operations
            WHERE operation_type = $1
              AND resource_kind = $2
              AND resource_id = $3
              AND (
                  status IN ('Pending', 'Accepted', 'Running', 'RetryPending')
                  OR (
                      status = 'Failed'
                      AND COALESCE(error_code, '') != 'NODE_REMOVED'
                  )
              )
            ORDER BY rowid ASC
            "#,
        )
        .bind(operation_type)
        .bind(resource_kind)
        .bind(resource_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(ids)
    }

    /// Newest recorded operation row (any status) for one node-control
    /// resource. Unlike [`Self::latest_completable_control_plane_operation_id`]
    /// this deliberately includes strict terminal rows (`Rejected`,
    /// `Cancelled`, `Stale`, `Conflict`, `Failed/NODE_REMOVED`) so an already
    /// applied retry can return the recorded operation id instead of a
    /// synthetic id.
    pub async fn latest_recorded_control_plane_operation(
        &self,
        operation_type: &str,
        resource_kind: &str,
        resource_id: &str,
    ) -> Result<Option<RecordedControlPlaneOperation>, StoreError> {
        let row = sqlx::query_as::<_, RecordedControlPlaneOperation>(
            r#"
            SELECT operation_id, status, error_code, desired_generation
            FROM operations
            WHERE operation_type = $1
              AND resource_kind = $2
              AND resource_id = $3
            ORDER BY rowid DESC
            LIMIT 1
            "#,
        )
        .bind(operation_type)
        .bind(resource_kind)
        .bind(resource_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// Newest recorded operation id (any status) for one node-control
    /// resource, used as the ack fallback when no completable row exists.
    pub async fn latest_recorded_control_plane_operation_id(
        &self,
        operation_type: &str,
        resource_kind: &str,
        resource_id: &str,
    ) -> Result<Option<String>, StoreError> {
        Ok(self
            .latest_recorded_control_plane_operation(operation_type, resource_kind, resource_id)
            .await?
            .map(|row| row.operation_id))
    }

    /// Recorded operation row for a caller-supplied idempotency key,
    /// restricted to the expected node-control type and resource so a replay
    /// of an unrelated operation id is never mistaken for this control.
    pub async fn recorded_control_plane_operation_by_key(
        &self,
        idempotency_key: &str,
        operation_type: &str,
        resource_kind: &str,
        resource_id: &str,
    ) -> Result<Option<RecordedControlPlaneOperation>, StoreError> {
        let row = sqlx::query_as::<_, RecordedControlPlaneOperation>(
            r#"
            SELECT operation_id, status, error_code, desired_generation
            FROM operations
            WHERE idempotency_key = $1
              AND operation_type = $2
              AND resource_kind = $3
              AND resource_id = $4
            LIMIT 1
            "#,
        )
        .bind(idempotency_key)
        .bind(operation_type)
        .bind(resource_kind)
        .bind(resource_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// Auto-generation node-control create that reuses a recorded row instead
    /// of minting a duplicate on a retry (the BFF/WebUI auto shape, or a
    /// caller-supplied operation id replayed with the auto sentinel).
    ///
    /// The liveness check, selection, replay and insert run inside one
    /// `BEGIN IMMEDIATE` transaction:
    /// - the node must still be live (`removed_at IS NULL`) when the
    ///   transaction runs; a removed/missing node is refused with
    ///   `NotFound` before any legacy row can be reactivated or reused.
    /// - a legacy retryable `Failed` row is transitioned back to active
    ///   `Pending` (clearing its error fields/completion timestamp) so a
    ///   concurrent removal terminalizes it `Failed/NODE_REMOVED` instead of
    ///   skipping an already-`Failed` legacy row.
    /// - the node's current durable `node_desired_state.desired_generation`
    ///   is read in this same transaction. If the reused row has no recorded
    ///   generation, or a retryable reused row's recorded generation is not
    ///   newer than the node's current durable generation, a fresh generation
    ///   is allocated and recorded on the reused row atomically; a stale
    ///   retry can therefore never lower
    ///   `node_desired_state.desired_generation` or be rejected by the guarded
    ///   desired-state patch. A strict terminal row keeps its recorded
    ///   generation on an idempotent replay (equal to the node generation) but
    ///   refreshes it if the node has advanced, while its terminal status and
    ///   failure fields stay immutable.
    /// - an existing active or legacy retryable (`Failed` except
    ///   `NODE_REMOVED`) row for the same node/control is reused so the
    ///   retry addresses the recorded operation instead of minting a
    ///   duplicate. Strict terminal rows (`Succeeded`, `Rejected`,
    ///   `Cancelled`, `Stale`, `Conflict`, `Failed/NODE_REMOVED`) are never
    ///   reused for a fresh transition; repeated transitions still journal a
    ///   new row.
    /// - a legacy row with no recorded generation reserves one in this
    ///   transaction and records it on the reused row while keeping the
    ///   legacy idempotency key resolvable; the sequence advance and row
    ///   update commit atomically.
    /// - with no reusable row, a fresh generation-derived key and `Pending`
    ///   row are inserted under the node admission guard.
    ///
    /// A [`AutoOperationKey::Fixed`] key (caller-supplied `meta.operation_id`,
    /// `request:<id>`) first resolves that exact key so the recorded operation
    /// id and key remain replayable; when the key is absent it inserts a new
    /// row under that key rather than reusing an unrelated sibling.
    pub async fn create_or_reuse_auto_node_control_operation(
        &self,
        input: &AutoOperationCreateInput,
        key: AutoOperationKey,
        node_id: &str,
    ) -> Result<(OperationReceipt, Generation), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;

        // Revalidate node liveness inside the reuse transaction. The service
        // checks liveness before entering this method, but removal can commit
        // between that check and this write transaction. A removed node must
        // never reuse/reactivate a legacy operation row.
        let removed_at: Option<Option<String>> =
            sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = ?")
                .bind(node_id)
                .fetch_optional(&mut *tx)
                .await?;
        match removed_at {
            Some(None) => {}
            _ => {
                tx.rollback().await?;
                return Err(StoreError::NotFound {
                    entity: "node",
                    id: node_id.to_string(),
                });
            }
        }

        let (existing, fixed_key) = match key {
            AutoOperationKey::Fixed(key) => {
                let row = sqlx::query_as::<_, NodeControlReuseRow>(
                    r#"
                    SELECT operation_id, status, desired_generation, operation_type,
                           resource_id, error_code
                    FROM operations
                    WHERE idempotency_key = $1
                    "#,
                )
                .bind(&key)
                .fetch_optional(&mut *tx)
                .await?;
                (row, Some(key))
            }
            AutoOperationKey::PerGeneration(build) => {
                let row = sqlx::query_as::<_, NodeControlReuseRow>(
                    r#"
                    SELECT operation_id, status, desired_generation, operation_type,
                           resource_id, error_code
                    FROM operations
                    WHERE operation_type = $1
                      AND resource_kind = $2
                      AND resource_id = $3
                      AND (
                          status IN ('Pending', 'Accepted', 'Running', 'RetryPending')
                          OR (
                              status = 'Failed'
                              AND COALESCE(error_code, '') != 'NODE_REMOVED'
                          )
                      )
                    ORDER BY rowid DESC
                    LIMIT 1
                    "#,
                )
                .bind(input.operation_type.as_str())
                .bind(input.resource_kind.as_str())
                .bind(input.resource_id.as_ref().map(ResourceId::as_str))
                .fetch_optional(&mut *tx)
                .await?;
                match row {
                    Some(row) => (Some(row), None),
                    None => {
                        let generation = allocate_generation(&mut tx).await?;
                        let generated_key = build(generation);
                        let result = Self::insert_node_control_operation_tx(
                            &mut tx,
                            input,
                            &generated_key,
                            generation,
                            node_id,
                        )
                        .await?;
                        tx.commit().await?;
                        return Ok(result);
                    }
                }
            }
        };

        if let Some(row) = existing {
            let recorded_resource = row.4.as_deref();
            let requested_resource = input.resource_id.as_ref().map(ResourceId::as_str);
            if row.3 != input.operation_type || recorded_resource != requested_resource {
                let reason = format!(
                    "already exists for {} on resource {}, not this {} on resource {}",
                    row.3,
                    recorded_resource.unwrap_or("<none>"),
                    input.operation_type,
                    requested_resource.unwrap_or("<none>"),
                );
                tx.rollback().await?;
                return Err(StoreError::Conflict {
                    entity: "operation",
                    id: row.0,
                    reason,
                });
            }
            let result = reuse_node_control_row_on(&mut tx, input, node_id, row).await?;
            tx.commit().await?;
            return Ok(result);
        }

        // Only the Fixed-key branch can find no existing row here; the
        // PerGeneration branch returned from its match above.
        let fixed_key = fixed_key.ok_or_else(|| StoreError::InvalidConfiguration {
            reason: "node-control auto create reached insert without a fixed key".into(),
        })?;
        let generation = allocate_generation(&mut tx).await?;
        let result =
            Self::insert_node_control_operation_tx(&mut tx, input, &fixed_key, generation, node_id)
                .await?;
        tx.commit().await?;
        Ok(result)
    }

    async fn insert_node_control_operation_tx(
        conn: &mut SqliteConnection,
        input: &AutoOperationCreateInput,
        idempotency_key: &str,
        generation: Generation,
        node_id: &str,
    ) -> Result<(OperationReceipt, Generation), StoreError> {
        let insert = sqlx::query(INSERT_OPERATION_SQL)
            .bind(input.operation_id.as_str())
            .bind(idempotency_key)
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
            .bind(Option::<&str>::None)
            .bind(input.requested_unix_ms)
            .bind(Some(node_id))
            .execute(&mut *conn)
            .await?;
        if insert.rows_affected() == 0 {
            if let Some(row) = select_operation_by_key(&mut *conn, idempotency_key).await? {
                return auto_replay_receipt(row);
            }
            return Err(StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
            });
        }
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

    /// Newest operation for one resource that is either already `Succeeded`
    /// or still eligible for truthful control-plane completion. Used to
    /// resolve the recorded operation on an idempotent node-control retry
    /// (including a legacy accepted or `Failed/DISPATCH_FAILED` row).
    pub async fn latest_completable_control_plane_operation_id(
        &self,
        operation_type: &str,
        resource_kind: &str,
        resource_id: &str,
    ) -> Result<Option<String>, StoreError> {
        let id = sqlx::query_scalar::<_, String>(
            r#"
            SELECT operation_id
            FROM operations
            WHERE operation_type = $1
              AND resource_kind = $2
              AND resource_id = $3
              AND (
                  status IN ('Pending', 'Accepted', 'Running', 'RetryPending', 'Succeeded')
                  OR (
                      status = 'Failed'
                      AND COALESCE(error_code, '') != 'NODE_REMOVED'
                  )
              )
            ORDER BY rowid DESC
            LIMIT 1
            "#,
        )
        .bind(operation_type)
        .bind(resource_kind)
        .bind(resource_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(id)
    }

    /// Current `(status, error_code)` for one operation, used to distinguish
    /// an idempotent replay from a tombstone's terminal `NODE_REMOVED`.
    pub async fn operation_outcome(
        &self,
        operation_id: &OperationId,
    ) -> Result<Option<(String, Option<String>)>, StoreError> {
        Ok(self
            .operation_outcome_details(operation_id)
            .await?
            .map(|(status, error_code, _)| (status, error_code)))
    }

    /// Current `(status, error_code, error_message)` for one operation. Used
    /// by idempotent replay acknowledgement paths that must propagate a
    /// recorded terminal failure truthfully instead of reporting success.
    pub async fn operation_outcome_details(
        &self,
        operation_id: &OperationId,
    ) -> Result<Option<(String, Option<String>, Option<String>)>, StoreError> {
        let row = sqlx::query_as::<_, (String, Option<String>, Option<String>)>(
            "SELECT status, error_code, error_message FROM operations WHERE operation_id = $1",
        )
        .bind(operation_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// Newest VMM power/lifecycle operation for one VM.
    ///
    /// The operation sequence is ordered by SQLite's insertion `rowid`, not
    /// by the human-readable timestamps (which have one-second resolution).
    /// This lets removal reject an ancient successful StopVm when a later
    /// StartVm/ApplyVmDesiredState/etc. may have created a new VMM
    /// incarnation.
    ///
    /// The list deliberately contains operations that can create, start,
    /// stop, reboot, migrate, or delete a VMM. Read-only or disk-only
    /// operations do not invalidate a valid teardown proof.
    pub async fn latest_vm_teardown_operation(
        &self,
        vm_id: &str,
    ) -> Result<Option<VmTeardownOperation>, StoreError> {
        let row = sqlx::query_as::<_, VmTeardownOperation>(
            r#"
            SELECT operation_id, resource_id AS vm_id, operation_type, status,
                   error_code, desired_generation, rowid AS journal_sequence
            FROM operations
            WHERE LOWER(resource_kind) = 'vm'
              AND resource_id = $1
              AND (
                  operation_type IN (
                      'ApplyVmDesiredState',
                      'CreateVm',
                      'DeleteVm',
                      'ForceStopVm',
                      'MigrateVm',
                      'PauseVm',
                      'PowerButtonVm',
                      'RebootVm',
                      'RecreateVm',
                      'ResizeVm',
                      'RestoreSnapshot',
                      'ResumeVm',
                      'StartVm',
                      'StopVm'
                  )
                  OR operation_type = 'create'
              )
            ORDER BY rowid DESC
            LIMIT 1
            "#,
        )
        .bind(vm_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// Newest VMM operation that expresses start/power intent for one VM.
    ///
    /// StopVm/ForceStopVm are deliberately excluded: they are teardown
    /// attempts, not intents that can create a fresh VMM incarnation. The
    /// sequence is the same `rowid` ordering used by
    /// [`Self::latest_vm_teardown_operation`], so removal can bind a StopVm
    /// idempotency key to the exact start/power intent it must supersede.
    pub async fn latest_vm_start_power_operation(
        &self,
        vm_id: &str,
    ) -> Result<Option<VmTeardownOperation>, StoreError> {
        let row = sqlx::query_as::<_, VmTeardownOperation>(
            r#"
            SELECT operation_id, resource_id AS vm_id, operation_type, status,
                   error_code, desired_generation, rowid AS journal_sequence
            FROM operations
            WHERE LOWER(resource_kind) = 'vm'
              AND resource_id = $1
              AND operation_type NOT IN ('StopVm', 'ForceStopVm')
              AND (
                  operation_type IN (
                      'ApplyVmDesiredState',
                      'CreateVm',
                      'DeleteVm',
                      'MigrateVm',
                      'PauseVm',
                      'PowerButtonVm',
                      'RebootVm',
                      'RecreateVm',
                      'ResizeVm',
                      'RestoreSnapshot',
                      'ResumeVm',
                      'StartVm'
                  )
                  OR operation_type = 'create'
              )
            ORDER BY rowid DESC
            LIMIT 1
            "#,
        )
        .bind(vm_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// Whether a terminal-successful StopVm carrying `stop_generation` fences
    /// every start/power operation journaled for `vm_id`.
    ///
    /// Core accepts equal generations, so a StopVm only fences start/power
    /// operations with a **strictly older** generation. A NULL stop generation
    /// cannot be ordered, and a start/power row with a NULL generation is
    /// treated as unfenced (fail closed). When the VM has no start/power
    /// operations the predicate is vacuously true: there is no delayed intent
    /// that could create a VMM after the stop.
    ///
    /// This is the lifecycle-side counterpart of the tombstone SQL's
    /// `stop.desired_generation > o.desired_generation` predicate; the two must
    /// stay in lockstep.
    pub async fn vm_start_power_fenced_by_stop_generation(
        &self,
        vm_id: &str,
        stop_generation: Option<i64>,
    ) -> Result<bool, StoreError> {
        let unfenced = sqlx::query_scalar::<_, i64>(
            r#"
            SELECT 1
            FROM operations
            WHERE LOWER(resource_kind) = 'vm'
              AND resource_id = $1
              AND operation_type NOT IN ('StopVm', 'ForceStopVm')
              AND (
                  operation_type IN (
                      'ApplyVmDesiredState',
                      'CreateVm',
                      'DeleteVm',
                      'MigrateVm',
                      'PauseVm',
                      'PowerButtonVm',
                      'RebootVm',
                      'RecreateVm',
                      'ResizeVm',
                      'RestoreSnapshot',
                      'ResumeVm',
                      'StartVm'
                  )
                  OR operation_type = 'create'
              )
              AND (
                  $2 IS NULL
                  OR desired_generation IS NULL
                  OR desired_generation >= $2
              )
            LIMIT 1
            "#,
        )
        .bind(vm_id)
        .bind(stop_generation)
        .fetch_optional(&self.pool)
        .await?;
        Ok(unfenced.is_none())
    }

    /// SQLite insertion sequence for one operation row.
    ///
    /// Re-accepting an idempotent operation updates its status but preserves
    /// its original `rowid`. Removal uses this to distinguish a newly
    /// journaled StopVm from a replayed old row.
    pub async fn operation_journal_sequence(
        &self,
        operation_id: &OperationId,
    ) -> Result<Option<i64>, StoreError> {
        let sequence =
            sqlx::query_scalar::<_, i64>("SELECT rowid FROM operations WHERE operation_id = $1")
                .bind(operation_id.as_str())
                .fetch_optional(&self.pool)
                .await?;
        Ok(sequence)
    }

    /// Every non-terminal StopVm/ForceStopVm operation that could still reach
    /// a VM associated with `node_id`.
    ///
    /// Node removal must wait for these barriers even when they are not the
    /// newest lifecycle operation (for example an old stop racing a newer
    /// start). The store's tombstone query intentionally leaves stop intents
    /// alone for the legacy removal workflow; core-managed removal uses this
    /// ledger scan so the same exclusion cannot hide an in-flight teardown.
    pub async fn active_vm_stop_operations_for_node(
        &self,
        node_id: &str,
    ) -> Result<Vec<VmTeardownOperation>, StoreError> {
        let rows = sqlx::query_as::<_, VmTeardownOperation>(
            r#"
            SELECT operation_id, resource_id AS vm_id, operation_type, status,
                   error_code, desired_generation, rowid AS journal_sequence
            FROM operations
            WHERE LOWER(resource_kind) = 'vm'
              AND operation_type IN ('StopVm', 'ForceStopVm')
              AND status NOT IN (
                  'Succeeded', 'Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict'
              )
              AND (
                  resource_id IN (
                      SELECT vm_id FROM vm_desired_state WHERE target_node_id = $1
                  )
                  OR resource_id IN (
                      SELECT vm_id FROM vm_observed_state WHERE node_id = $1
                  )
                  OR resource_id IN (
                      SELECT vm_id FROM vms WHERE node_id = $1
                  )
              )
            ORDER BY rowid
            "#,
        )
        .bind(node_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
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

        // #972: reserve one generation per affected volume and stamp it in
        // the same transaction. A row-local `+ 1` could land below a
        // concurrent attach/delete acceptance and be refused
        // `STALE_GENERATION` at the agent's #801 fence.
        //
        // A shareable volume can hold evidence for this VM while its VDS
        // pointer names another VM. Such volumes are still affected: retire
        // only this VM's evidence and leave the other VM's desired attachment
        // untouched.
        let volume_ids: Vec<String> = sqlx::query_scalar(DELETE_VM_AFFECTED_VOLUME_IDS_SQL)
            .bind(vm_id)
            .fetch_all(&mut *tx)
            .await?;
        let mut affected = Vec::with_capacity(volume_ids.len());
        let mut detached_count = 0u64;
        for volume_id in volume_ids {
            let desired_names_vm: bool = sqlx::query_scalar(
                "SELECT EXISTS (
                     SELECT 1 FROM volume_desired_state
                     WHERE volume_id = ?1 AND attached_vm_id = ?2
                 )",
            )
            .bind(&volume_id)
            .bind(vm_id)
            .fetch_one(&mut *tx)
            .await?;

            // #974: reclaim-before-delete ordering. When the exact #974
            // create-reclaim tombstone/operation already owns this volume,
            // DeleteVm completion must not overwrite its desired status or
            // generation, mint a competing detach generation, or duplicate
            // the DeleteVolume. It may still retire this VM's attachment
            // evidence below.
            let reclaim_tombstone_generation: Option<i64> = sqlx::query_scalar(
                r#"
                SELECT vds.desired_generation
                FROM volume_desired_state vds
                WHERE vds.volume_id = $1
                  AND vds.desired_status = 'Deleting'
                  AND vds.create_operation_id IS NOT NULL
                  AND EXISTS (
                      SELECT 1 FROM operations o
                      WHERE o.idempotency_key =
                            'create-reclaim:' || vds.create_operation_id || ':' || vds.volume_id
                        AND o.resource_kind = 'volume'
                        AND o.resource_id = vds.volume_id
                        AND o.operation_type = 'DeleteVolume'
                        AND o.desired_generation = vds.desired_generation
                        AND o.correlation_id =
                            'create-reclaim:op=' || vds.create_operation_id || ':vm=' || $2
                  )
                "#,
            )
            .bind(&volume_id)
            .bind(vm_id)
            .fetch_optional(&mut *tx)
            .await?;

            let (generation, cleared) =
                if let Some(tombstone_generation) = reclaim_tombstone_generation {
                    if desired_names_vm {
                        sqlx::query(
                            "UPDATE volume_desired_state \
                         SET attached_vm_id = NULL, attachment_id = NULL, updated_by = $3, \
                             updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $4 / 1000.0, 'unixepoch') \
                         WHERE volume_id = $1 AND attached_vm_id = $2 \
                           AND desired_status = 'Deleting' \
                           AND desired_generation = $5",
                        )
                        .bind(&volume_id)
                        .bind(vm_id)
                        .bind(&input.updated_by)
                        .bind(input.updated_unix_ms)
                        .bind(tombstone_generation)
                        .execute(&mut *tx)
                        .await?;
                    }
                    tracing::info!(
                        vm_id,
                        volume_id,
                        desired_generation = tombstone_generation,
                        "DeleteVm completion preserved the exact #974 create-reclaim tombstone"
                    );
                    (tombstone_generation, false)
                } else if desired_names_vm {
                    let generation = generation_to_i64(allocate_generation(&mut tx).await?)?;
                    let cleared = sqlx::query(CLEAR_VOLUME_ATTACHMENT_SQL)
                        .bind(&volume_id)
                        .bind(generation)
                        .bind(&input.updated_by)
                        .bind(input.updated_unix_ms)
                        .bind(vm_id)
                        .execute(&mut *tx)
                        .await?;
                    if cleared.rows_affected() > 0 {
                        detached_count += 1;
                    }
                    (generation, true)
                } else {
                    // The volume's desired attachment belongs to another VM.
                    // Retire this VM's evidence at the durable floor without
                    // modifying the surviving VM's desired generation.
                    (
                        volume_retirement_generation_floor_in(&mut tx, &volume_id).await?,
                        false,
                    )
                };

            // The delete is authoritative for this VM only. Preserve any
            // other VM's source evidence on a shareable volume, but fence
            // this VM's old reports and legacy baseline at the generation
            // minted for its detach (or the current floor for an
            // evidence-only volume).
            retire_volume_attachment_vm_in(
                &mut tx,
                &volume_id,
                vm_id,
                generation,
                Some(input.operation_id.as_str()),
                input.updated_unix_ms,
            )
            .await?;
            affected.push((volume_id, generation, cleared));
        }

        // #876: the agent drops detached volumes from every telemetry
        // source during the same delete, so the control plane must converge
        // their observed row to the generation the detach just minted.
        let observed = ObservedStateRepository::new(self.pool.clone());
        for (volume_id, generation, cleared) in &affected {
            if *cleared {
                sqlx::query(CONVERGE_VOLUME_OBSERVED_STATE_SQL)
                    .bind(volume_id)
                    .bind(generation)
                    // #876 review: `Available` is the steady runtime state the
                    // agent reports for a known, unattached volume. The desired
                    // status stays `Detached` above because that is the intent
                    // that was just applied.
                    .bind("Available")
                    .execute(&mut *tx)
                    .await?;

                // On a shareable volume another VM may still have
                // authoritative attachment evidence. Rebuild the compatibility
                // projection in this same transaction so the scalar immediately
                // reflects that surviving attachment instead of waiting for the
                // next report.
                observed
                    .project_volume_attachment_in(
                        &mut tx,
                        volume_id,
                        *generation,
                        "Available",
                        None,
                        None,
                    )
                    .await?;
            } else {
                // The desired attachment belongs to another VM. Do not touch
                // it; only retire this VM's evidence and rebuild the scalar
                // from the surviving source/legacy rows.
                let fallback: Option<(i64, String, Option<String>)> = sqlx::query_as(
                    "SELECT observed_generation, runtime_status, attached_vm_id \
                     FROM volume_observed_state WHERE volume_id = ?1",
                )
                .bind(volume_id)
                .fetch_optional(&mut *tx)
                .await?;
                let (fallback_generation, fallback_status, fallback_vm) =
                    fallback.unwrap_or_else(|| (*generation, "Available".to_string(), None));
                observed
                    .project_volume_attachment_in(
                        &mut tx,
                        volume_id,
                        fallback_generation,
                        &fallback_status,
                        fallback_vm.as_deref(),
                        None,
                    )
                    .await?;
            }
        }

        // #855: converge the retained tombstone's observed row so it cannot
        // leak `Running` and so the ADR-009 drift query sees the delete as
        // observed.
        sqlx::query(CONVERGE_DELETED_VM_OBSERVED_STATE_SQL)
            .bind(vm_id)
            .execute(&mut *tx)
            .await?;

        // #1256 slice 3b: the physical `vms` tombstone row is retained, so
        // the `vm_cpu_placement` FK ON DELETE CASCADE does not fire. Clear
        // the portable placement row in this same transaction so a reused
        // vm_id can never inherit stale placement semantics.
        sqlx::query("DELETE FROM vm_cpu_placement WHERE vm_id = ?")
            .bind(vm_id)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;
        Ok(detached_count)
    }

    /// #974: evaluate and apply the guarded create-reclaim path for a
    /// terminal failed create. Selection is by the immutable
    /// `volume_desired_state.create_operation_id` marker only; any guard
    /// veto leaves the marked volume and all lease/authority/observed/audit
    /// history untouched and returns a typed retention reason.
    async fn reclaim_marked_create_volume(
        conn: &mut SqliteConnection,
        create_operation_id: &str,
        vm_id: &str,
        error_code: Option<&str>,
        updated_by: Option<&str>,
        updated_unix_ms: i64,
    ) -> Result<(u64, CreateReclaimOutcome), StoreError> {
        let marker_volume_ids: Vec<String> = sqlx::query_scalar(
            "SELECT volume_id FROM volume_desired_state \
             WHERE create_operation_id = $1 ORDER BY volume_id",
        )
        .bind(create_operation_id)
        .fetch_all(&mut *conn)
        .await?;

        if marker_volume_ids.is_empty() {
            tracing::info!(
                create_operation_id,
                vm_id,
                marker = ?create_operation_id,
                outcome = "no_marker_legacy",
                "create-reclaim: no immutable create marker; preserving legacy release behavior"
            );
            return Ok((0, CreateReclaimOutcome::NoMarker));
        }

        if marker_volume_ids.len() != 1 {
            tracing::warn!(
                create_operation_id,
                vm_id,
                marker = ?create_operation_id,
                marker_count = marker_volume_ids.len(),
                reason = CreateReclaimRetentionReason::AmbiguousMarker.as_str(),
                outcome = "retained",
                "create-reclaim: multiple marked volume rows; fail closed"
            );
            return Ok((
                0,
                CreateReclaimOutcome::Retained(CreateReclaimRetentionReason::AmbiguousMarker),
            ));
        }

        let volume_id = marker_volume_ids[0].clone();
        let deterministic_key = create_reclaim_idempotency_key(create_operation_id, &volume_id);
        let expected_correlation = create_reclaim_correlation(create_operation_id, vm_id);
        let mut current_generation: Option<i64> = None;
        let mut next_generation: Option<i64> = None;

        macro_rules! retain {
            ($reason:expr) => {{
                let reason = $reason;
                tracing::warn!(
                    create_operation_id,
                    vm_id,
                    volume_id,
                    marker = ?create_operation_id,
                    current_generation = ?current_generation,
                    next_generation = ?next_generation,
                    deterministic_key,
                    reason = reason.as_str(),
                    outcome = "retained",
                    "create-reclaim: guard retained marked boot volume"
                );
                return Ok((0, CreateReclaimOutcome::Retained(reason)));
            }};
        }

        if !chv_common::is_safe_id(create_operation_id)
            || !chv_common::is_safe_id(vm_id)
            || !chv_common::is_safe_id(&volume_id)
        {
            retain!(CreateReclaimRetentionReason::UnprovenProvenance);
        }

        type CreateReclaimVdsRow = (
            Option<String>,
            i64,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let vds: Option<CreateReclaimVdsRow> = sqlx::query_as(
            "SELECT device_name, desired_generation, desired_status, attached_vm_id, \
                    clone_source_volume_id, clone_operation_id, snapshot_op, snapshot_name, \
                    snapshot_operation_id, attachment_operation_id, resize_operation_id, \
                    attachment_id \
             FROM volume_desired_state WHERE volume_id = $1 \
               AND create_operation_id = $2",
        )
        .bind(&volume_id)
        .bind(create_operation_id)
        .fetch_optional(&mut *conn)
        .await?;
        let Some((
            device_name,
            desired_generation,
            desired_status,
            attached_vm_id,
            clone_source_volume_id,
            clone_operation_id,
            snapshot_op,
            snapshot_name,
            snapshot_operation_id,
            attachment_operation_id,
            resize_operation_id,
            attachment_id,
        )) = vds
        else {
            retain!(CreateReclaimRetentionReason::MissingVolume);
        };
        current_generation = Some(desired_generation);

        if device_name.as_deref() != Some("vda") {
            retain!(CreateReclaimRetentionReason::MarkerMismatch);
        }

        type CreateReclaimVolumeRow = (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
            i64,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let volume: Option<CreateReclaimVolumeRow> = sqlx::query_as(
            "SELECT volume_id, owner_id, node_id, storage_class, image_type, migratable, \
                    export_ref, parent_volume_id, snapshot_chain, volume_kind \
             FROM volumes WHERE volume_id = $1",
        )
        .bind(&volume_id)
        .fetch_optional(&mut *conn)
        .await?;
        let Some((
            stored_volume_id,
            owner_id,
            node_id,
            storage_class,
            image_type,
            migratable,
            export_ref,
            parent_volume_id,
            snapshot_chain,
            volume_kind,
        )) = volume
        else {
            retain!(CreateReclaimRetentionReason::MissingVolume);
        };
        if stored_volume_id != volume_id {
            retain!(CreateReclaimRetentionReason::MarkerMismatch);
        }
        if !matches!(volume_kind.as_deref(), None | Some("") | Some("boot")) {
            retain!(CreateReclaimRetentionReason::UnprovenProvenance);
        }

        type CreateReclaimCreatingOperationRow =
            (String, String, Option<String>, String, Option<String>);
        let create_operation: Option<CreateReclaimCreatingOperationRow> = sqlx::query_as(
            "SELECT operation_type, resource_kind, resource_id, status, error_code \
             FROM operations WHERE operation_id = $1",
        )
        .bind(create_operation_id)
        .fetch_optional(&mut *conn)
        .await?;
        let Some((operation_type, resource_kind, resource_id, operation_status, stored_code)) =
            create_operation
        else {
            retain!(CreateReclaimRetentionReason::MarkerMismatch);
        };
        if !CREATE_RECLAIM_CREATE_FAMILY_OPERATION_TYPES.contains(&operation_type.as_str())
            || resource_kind != "vm"
            || resource_id.as_deref() != Some(vm_id)
            || operation_status != "Failed"
            || stored_code.as_deref() != error_code
        {
            retain!(CreateReclaimRetentionReason::MarkerMismatch);
        }

        // Replay: an exact deterministic create-reclaim operation already
        // exists. Never mint another generation or operation.
        type CreateReclaimExistingOperationRow = (
            String,
            String,
            Option<String>,
            String,
            String,
            Option<i64>,
            Option<String>,
        );
        let existing_reclaim: Option<CreateReclaimExistingOperationRow> =
            sqlx::query_as(SELECT_CREATE_RECLAIM_OPERATION_BY_KEY_SQL)
                .bind(&deterministic_key)
                .fetch_optional(&mut *conn)
                .await?;
        if let Some((
            existing_operation_id,
            existing_resource_kind,
            existing_resource_id,
            existing_operation_type,
            existing_status,
            existing_desired_generation,
            existing_correlation,
        )) = existing_reclaim
        {
            let exact = existing_resource_kind == "volume"
                && existing_resource_id.as_deref() == Some(volume_id.as_str())
                && existing_operation_type == "DeleteVolume"
                && existing_correlation.as_deref() == Some(expected_correlation.as_str())
                && existing_desired_generation == Some(desired_generation)
                && desired_status.as_deref() == Some("Deleting");
            if exact {
                tracing::info!(
                    create_operation_id,
                    vm_id,
                    volume_id,
                    marker = ?create_operation_id,
                    current_generation = desired_generation,
                    next_generation = desired_generation,
                    deterministic_key,
                    operation_id = %existing_operation_id,
                    status = %existing_status,
                    reason = "already_reclaimed",
                    outcome = "replayed",
                    "create-reclaim: exact deterministic DeleteVolume already exists; replay no-op"
                );
                return Ok((0, CreateReclaimOutcome::Replayed));
            }
            retain!(CreateReclaimRetentionReason::ExistingDeleteOperation);
        }

        let lease_rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM volume_lease WHERE volume_id = $1")
                .bind(&volume_id)
                .fetch_one(&mut *conn)
                .await?;
        if lease_rows > 0 {
            retain!(CreateReclaimRetentionReason::LeasePresent);
        }

        if error_code == Some(BOOT_DID_NOT_EXECUTE_ERROR_CODE) {
            retain!(CreateReclaimRetentionReason::BootDidNotExecute);
        }
        // Never-materialised classification: runtime_status authority states
        // (`Deleted` from `DeleteVm`, `Failed`, `Pending`) are non-materialised
        // outcomes; any explicit materialised/successful VM outcome vetoes.
        // Explicit observed power takes precedence over legacy runtime_status
        // when runtime_status carries no authority state. Unknown/absent
        // observations prove nothing either way and do not authorize reclaim
        // on their own; the other guards remain fail-closed.
        let vm_observed: Option<(String, Option<String>)> = sqlx::query_as(
            "SELECT runtime_status, observed_power_state \
             FROM vm_observed_state WHERE vm_id = $1",
        )
        .bind(vm_id)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some((runtime_status, observed_power_state)) = vm_observed {
            let runtime = runtime_status.trim();
            let authority_non_materialised = matches!(runtime, "Deleted" | "Failed" | "Pending");
            if !authority_non_materialised {
                let explicit = observed_power_state
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("unknown"));
                if let Some(power) = explicit {
                    if !matches!(power, "Failed" | "Pending" | "Deleted") {
                        retain!(CreateReclaimRetentionReason::MaterialisedOutcome);
                    }
                } else if !runtime.is_empty() && !runtime.eq_ignore_ascii_case("unknown") {
                    retain!(CreateReclaimRetentionReason::MaterialisedOutcome);
                }
            }
        }

        if clone_source_volume_id.is_some()
            || clone_operation_id.is_some()
            || snapshot_op.is_some()
            || snapshot_name.is_some()
            || snapshot_operation_id.is_some()
            || attachment_operation_id.is_some()
            || attachment_id.is_some()
            || resize_operation_id.is_some()
        {
            retain!(CreateReclaimRetentionReason::CompetingOperation);
        }
        if parent_volume_id.is_some()
            || snapshot_chain
                .as_deref()
                .is_some_and(|chain| !chain.trim().is_empty() && chain.trim() != "[]")
        {
            retain!(CreateReclaimRetentionReason::DependentVolume);
        }
        let child_or_dependent: bool = sqlx::query_scalar(
            "SELECT EXISTS ( \
                 SELECT 1 FROM volume_desired_state WHERE clone_source_volume_id = $1 \
             ) OR EXISTS ( \
                 SELECT 1 FROM operations \
                 WHERE resource_kind = 'volume' \
                   AND operation_type IN ('CloneVolume', 'SnapshotVolume', 'RestoreVolume') \
                   AND (correlation_id = 'source=' || $1 \
                        OR correlation_id LIKE '%;source=' || $1) \
                   AND ( \
                       status IN ('Pending', 'Accepted', 'Running', 'RetryPending') \
                       OR status = 'Succeeded' \
                   ) \
             )",
        )
        .bind(&volume_id)
        .fetch_one(&mut *conn)
        .await?;
        if child_or_dependent {
            retain!(CreateReclaimRetentionReason::DependentVolume);
        }
        let competing_operation: Option<String> = sqlx::query_scalar(
            "SELECT operation_id FROM operations \
             WHERE resource_kind = 'volume' \
               AND resource_id = $1 \
               AND idempotency_key <> $2 \
               AND ( \
                   operation_type = 'DeleteVolume' \
                   OR status NOT IN ('Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict') \
               ) \
             LIMIT 1",
        )
        .bind(&volume_id)
        .bind(&deterministic_key)
        .fetch_optional(&mut *conn)
        .await?;
        if competing_operation.is_some() {
            retain!(CreateReclaimRetentionReason::CompetingOperation);
        }
        if attached_vm_id
            .as_deref()
            .is_some_and(|attached| attached != vm_id)
        {
            retain!(CreateReclaimRetentionReason::OtherVmAttachment);
        }
        let other_vm_attachment: bool = sqlx::query_scalar(
            "SELECT EXISTS ( \
                 SELECT 1 FROM volume_observed_state \
                 WHERE volume_id = $1 \
                   AND ( \
                       (attached_vm_id IS NOT NULL AND attached_vm_id <> $2) \
                       OR (legacy_attached_vm_id IS NOT NULL AND legacy_attached_vm_id <> $2) \
                   ) \
             ) OR EXISTS ( \
                 SELECT 1 FROM volume_attachment_observed_state \
                 WHERE volume_id = $1 \
                   AND attached_vm_id IS NOT NULL \
                   AND attached_vm_id <> $2 \
             )",
        )
        .bind(&volume_id)
        .bind(vm_id)
        .fetch_one(&mut *conn)
        .await?;
        if other_vm_attachment {
            retain!(CreateReclaimRetentionReason::OtherVmAttachment);
        }
        let backup_reference: bool = sqlx::query_scalar(
            "SELECT EXISTS ( \
                 SELECT 1 FROM backup_schedules WHERE volume_id = $1 AND enabled = 1 \
             ) OR EXISTS ( \
                 SELECT 1 FROM backup_jobs \
                 WHERE volume_id = $1 AND status IN ('Pending', 'Running') \
             ) OR EXISTS ( \
                 SELECT 1 FROM backup_restores \
                 WHERE target_volume_id = $1 AND status IN ('Pending', 'Running') \
             )",
        )
        .bind(&volume_id)
        .fetch_one(&mut *conn)
        .await?;
        if backup_reference {
            retain!(CreateReclaimRetentionReason::EnabledBackupSchedule);
        }

        let Some(owner_id) = owner_id.filter(|owner| chv_common::is_safe_id(owner)) else {
            retain!(CreateReclaimRetentionReason::UnprovenProvenance);
        };
        let _ = owner_id;
        let Some(node_id) = node_id.filter(|node| chv_common::is_safe_id(node)) else {
            retain!(CreateReclaimRetentionReason::UnprovenProvenance);
        };
        let backend_class = match storage_class.as_deref() {
            None | Some("local") => "local",
            Some("lvm") => "lvm",
            Some("nfs") => "nfs",
            Some(_) => retain!(CreateReclaimRetentionReason::UnsupportedBackend),
        };
        if !matches!(image_type.as_str(), "raw" | "qcow2")
            || !matches!(migratable, 0 | 1)
            || (migratable == 1 && image_type == "qcow2")
        {
            retain!(CreateReclaimRetentionReason::UnprovenProvenance);
        }
        if let Some(export_ref) = export_ref.as_deref() {
            if backend_class != "nfs"
                || export_ref.is_empty()
                || export_ref.trim() != export_ref
                || export_ref.contains('\0')
            {
                retain!(CreateReclaimRetentionReason::UnprovenProvenance);
            }
        }
        let node_removed: Option<Option<String>> =
            sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = $1")
                .bind(&node_id)
                .fetch_optional(&mut *conn)
                .await?;
        match node_removed {
            Some(None) => {}
            _ => retain!(CreateReclaimRetentionReason::NodeUnavailable),
        }
        if backend_class == "nfs" {
            if let Some(export_ref) = export_ref.as_deref() {
                let node =
                    chv_controlplane_types::domain::NodeId::new(node_id.clone()).map_err(|_| {
                        StoreError::InvalidConfiguration {
                            reason: format!("create-reclaim node id {node_id:?} is invalid"),
                        }
                    })?;
                if StorageExportRepository::resolve_for_node_on_in_mode(
                    &mut *conn,
                    export_ref,
                    &node,
                    "create-reclaim volume delete",
                    crate::ExportResolveMode::Cleanup,
                )
                .await
                .is_err()
                {
                    retain!(CreateReclaimRetentionReason::UnprovenProvenance);
                }
            }
        }

        if desired_generation <= 0 {
            retain!(CreateReclaimRetentionReason::GenerationFailure);
        }
        let new_generation = generation_to_i64(allocate_generation(&mut *conn).await?)?;
        if new_generation <= desired_generation {
            return Err(StoreError::InvalidConfiguration {
                reason: format!(
                    "create-reclaim allocated generation {new_generation} not above current \
                     generation {desired_generation} for volume {volume_id}"
                ),
            });
        }
        next_generation = Some(new_generation);

        let actor = updated_by.unwrap_or(CREATE_RECLAIM_REQUESTED_BY);
        let updated = sqlx::query(
            "UPDATE volume_desired_state SET \
                 desired_status = 'Deleting', \
                 desired_generation = $2, \
                 attached_vm_id = CASE WHEN attached_vm_id = $3 THEN NULL ELSE attached_vm_id END, \
                 attachment_id = CASE WHEN attached_vm_id = $3 THEN NULL ELSE attachment_id END, \
                 updated_by = $4, \
                 updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $5 / 1000.0, 'unixepoch') \
             WHERE volume_id = $1 \
               AND create_operation_id = $6 \
               AND desired_generation = $7 \
               AND (attached_vm_id IS NULL OR attached_vm_id = $3)",
        )
        .bind(&volume_id)
        .bind(new_generation)
        .bind(vm_id)
        .bind(actor)
        .bind(updated_unix_ms)
        .bind(create_operation_id)
        .bind(desired_generation)
        .execute(&mut *conn)
        .await?;
        if updated.rows_affected() != 1 {
            retain!(CreateReclaimRetentionReason::ReclaimUpdateLost);
        }

        let reclaim_operation_id = format!("op-create-reclaim-{}", uuid::Uuid::new_v4());
        let inserted = sqlx::query(INSERT_CREATE_RECLAIM_OPERATION_SQL)
            .bind(&reclaim_operation_id)
            .bind(&deterministic_key)
            .bind(&volume_id)
            .bind(CREATE_RECLAIM_REQUESTED_BY)
            .bind(actor)
            .bind(new_generation)
            .bind(&expected_correlation)
            .bind(updated_unix_ms)
            .bind(desired_generation)
            .execute(&mut *conn)
            .await?;
        if inserted.rows_affected() != 1 {
            return Err(StoreError::Conflict {
                entity: "create_reclaim",
                id: volume_id,
                reason: format!(
                    "deterministic create-reclaim operation key {deterministic_key} appeared \
                     inside the serialized completion transaction"
                ),
            });
        }

        tracing::info!(
            create_operation_id,
            vm_id,
            volume_id,
            marker = ?create_operation_id,
            current_generation = desired_generation,
            next_generation = new_generation,
            deterministic_key,
            reclaim_operation_id = %reclaim_operation_id,
            reason = "eligible",
            outcome = "reclaimed",
            "create-reclaim: journaled deterministic DeleteVolume and tombstoned boot volume"
        );
        Ok((1, CreateReclaimOutcome::Reclaimed))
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
                reclaimed_volumes: 0,
                create_reclaim: CreateReclaimOutcome::NoMarker,
            });
        }

        // #974: immutable-marker boot rows use the guarded create-reclaim
        // path. Only when no marker at all exists does the unchanged #1015
        // legacy release apply; a marked row that fails a guard never falls
        // back to blind detach/delete.
        let (reclaimed_volumes, create_reclaim) = Self::reclaim_marked_create_volume(
            &mut tx,
            input.operation_id.as_str(),
            vm_id,
            input.error_code.as_deref(),
            input.updated_by.as_deref(),
            input.updated_unix_ms,
        )
        .await?;
        let detached_volumes = if create_reclaim == CreateReclaimOutcome::NoMarker
            && create_may_release_boot_volumes(input.error_code.as_deref())
        {
            Self::release_unmaterialized_create_volumes(
                &mut tx,
                vm_id,
                input.updated_by.as_deref(),
                input.updated_unix_ms,
            )
            .await?
        } else {
            // #1036: post-materialisation boot failure or a marked row that
            // was retained/reclaimed. The agent retains the VMM and its open
            // volume sessions, so never detach behind it.
            0
        };

        tx.commit().await?;
        Ok(CreateVmFailureCompletion {
            status_applied: true,
            detached_volumes,
            reclaimed_volumes,
            create_reclaim,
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
                reclaimed_volumes: 0,
                create_reclaim: CreateReclaimOutcome::NoMarker,
            });
        }

        let (reclaimed_volumes, create_reclaim) = Self::reclaim_marked_create_volume(
            &mut tx,
            input.operation_id.as_str(),
            vm_id,
            input.error_code.as_deref(),
            input.updated_by.as_deref(),
            input.updated_unix_ms,
        )
        .await?;
        let detached_volumes = if create_reclaim == CreateReclaimOutcome::NoMarker
            && create_may_release_boot_volumes(input.error_code.as_deref())
        {
            Self::release_unmaterialized_create_volumes(
                &mut tx,
                vm_id,
                input.updated_by.as_deref(),
                input.updated_unix_ms,
            )
            .await?
        } else {
            // #1036: the boot ran after the VMM and storage were materialised
            // and failed, or a marked row was retained/reclaimed. The agent
            // retains the handles; do not detach the boot volume behind it.
            0
        };

        tx.commit().await?;
        Ok(CreateVmFailureCompletion {
            status_applied: true,
            detached_volumes,
            reclaimed_volumes,
            create_reclaim,
        })
    }

    /// Row 16: terminalize a `ResizeVolume` operation and converge its
    /// operation-owned resize marker and capacity in ONE `BEGIN IMMEDIATE`
    /// transaction.
    ///
    /// - The status write is the same active-only guarded transition used by
    ///   the other volume-mutation completions; a stale/late ack that loses
    ///   the transition changes nothing.
    /// - Core-managed rows own `volume_desired_state.resize_operation_id` (the
    ///   operation id). Capacity is updated and the marker cleared only while
    ///   that exact owner still owns the row, so a late ack cannot overwrite a
    ///   newer resize marker/capacity.
    /// - Legacy rows journal `expected_generation = NULL` and keep the
    ///   historical NULL `resize_operation_id` marker. They are fenced by the
    ///   accepted generation, the requested size and a NULL owner marker, which
    ///   preserves legacy behavior while still refusing to clobber a newer
    ///   resize (legacy or Core).
    /// - A successful completion advances `volumes.capacity_bytes` (never
    ///   shrinking an already-larger capacity); every terminal outcome clears
    ///   only this operation's owned marker so a failed Core resize does not
    ///   strand the volume.
    ///
    /// Returns `true` when this call applied the terminal status transition.
    pub async fn complete_volume_resize(
        &self,
        input: &OperationStatusUpdateInput,
        volume_id: &str,
        new_size_bytes: Option<i64>,
    ) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let operation: Option<(Option<String>, Option<i64>, String)> = sqlx::query_as(
            "SELECT correlation_id, desired_generation, idempotency_key \
             FROM operations WHERE operation_id = $1 AND operation_type = 'ResizeVolume' \
               AND resource_id = $2",
        )
        .bind(input.operation_id.as_str())
        .bind(volume_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((correlation_id, operation_generation, idempotency_key)) = operation else {
            tx.rollback().await?;
            return Ok(false);
        };
        let updated = sqlx::query(COMPLETE_VOLUME_OPERATION_STATUS_SQL)
            .bind(input.operation_id.as_str())
            .bind("ResizeVolume")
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

        // Authority is proven only by the durable Core marker, never by the
        // mere presence of `expected_generation`: pre-fix legacy rows and
        // replayed legacy rows can also carry a non-NULL expected_generation.
        fn marker_authority(value: &str) -> Option<&str> {
            value
                .split_once(';')
                .and_then(|(_, marker)| marker.strip_prefix(crate::VOLUME_RESIZE_AUTHORITY_PREFIX))
                .map(|authority| authority.split(';').next().unwrap_or(authority))
                .filter(|authority| !authority.is_empty())
        }
        let correlation_authority = correlation_id.as_deref().and_then(marker_authority);
        let key_authority = idempotency_key
            .rsplit_once(':')
            .and_then(|(_, discriminator)| marker_authority(discriminator));
        let core_managed =
            correlation_authority.or(key_authority) == Some(crate::AUTHORITY_MODE_CORE_MANAGED);

        let marker: Option<(i64, Option<String>, Option<i64>)> = sqlx::query_as(
            "SELECT desired_generation, resize_operation_id, resize_to_bytes \
             FROM volume_desired_state WHERE volume_id = $1",
        )
        .bind(volume_id)
        .fetch_optional(&mut *tx)
        .await?;
        let owned = match marker {
            None => false,
            Some((vds_generation, resize_owner, resize_to_bytes)) => {
                if core_managed {
                    resize_owner.as_deref() == Some(input.operation_id.as_str())
                        && (new_size_bytes.is_none() || resize_to_bytes == new_size_bytes)
                } else {
                    resize_owner.is_none()
                        && operation_generation == Some(vds_generation)
                        && (new_size_bytes.is_none() || resize_to_bytes == new_size_bytes)
                }
            }
        };

        let partial_resize_pending = input.status == OperationStatus::Failed
            && input.error_code.as_deref() == Some("RESIZE_STORAGE_GROWN_DEVICE_PENDING");
        if owned {
            if input.status == OperationStatus::Succeeded {
                if let Some(new_size) = new_size_bytes {
                    // Growth-only and monotonic: a stale completion must never
                    // shrink a capacity another operation already advanced.
                    sqlx::query(
                        "UPDATE volumes SET capacity_bytes = $1 \
                         WHERE volume_id = $2 AND capacity_bytes <= $1",
                    )
                    .bind(new_size)
                    .bind(volume_id)
                    .execute(&mut *tx)
                    .await?;
                }
            }
            if partial_resize_pending {
                // ADR-053 O2a: a proven-not-applied device resize after
                // durable storage growth is a typed partial, not a plain
                // failure: keep the owning resize marker so the same
                // operation id can retry the device step and a new operation
                // is refused until resolution.
            } else if core_managed {
                // A terminal Core resize (success or failure) releases only
                // the marker it owns; a newer operation's marker/capacity is
                // never touched.
                if let Some(new_size) = new_size_bytes {
                    sqlx::query(
                        "UPDATE volume_desired_state \
                         SET resize_to_bytes = NULL, resize_operation_id = NULL \
                         WHERE volume_id = $1 AND resize_operation_id = $2 \
                           AND resize_to_bytes = $3",
                    )
                    .bind(volume_id)
                    .bind(input.operation_id.as_str())
                    .bind(new_size)
                    .execute(&mut *tx)
                    .await?;
                } else {
                    sqlx::query(
                        "UPDATE volume_desired_state \
                         SET resize_to_bytes = NULL, resize_operation_id = NULL \
                         WHERE volume_id = $1 AND resize_operation_id = $2",
                    )
                    .bind(volume_id)
                    .bind(input.operation_id.as_str())
                    .execute(&mut *tx)
                    .await?;
                }
            } else if input.status == OperationStatus::Succeeded {
                // Legacy historical behavior clears the marker only on
                // success, fenced to the exact generation/marker it wrote.
                if let Some(new_size) = new_size_bytes {
                    sqlx::query(
                        "UPDATE volume_desired_state \
                         SET resize_to_bytes = NULL \
                         WHERE volume_id = $1 AND resize_operation_id IS NULL \
                           AND desired_generation = $2 AND resize_to_bytes = $3",
                    )
                    .bind(volume_id)
                    .bind(operation_generation)
                    .bind(new_size)
                    .execute(&mut *tx)
                    .await?;
                }
            }
        }

        tx.commit().await?;
        Ok(true)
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

        if operation_type == "DetachVolume" {
            // The detach is authoritative for its target VM only. Fence that
            // VM's pre-detach source/legacy evidence without touching another
            // VM's attachment on a shareable volume.
            let target_vm =
                detach_operation_target_vm_in(&mut tx, input.operation_id.as_str(), volume_id)
                    .await?;
            if let (Some(target_vm), Some(generation)) = (target_vm, observed_generation) {
                retire_volume_attachment_vm_in(
                    &mut tx,
                    volume_id,
                    &target_vm,
                    generation_to_i64(generation)?,
                    Some(input.operation_id.as_str()),
                    input.updated_unix_ms,
                )
                .await?;
            }
        } else if operation_type == "DeleteVolume" {
            // The volume itself is now a tombstone. Source/legacy attachment
            // evidence has no live subject and must not be retained as a
            // fallback for a later projection.
            sqlx::query("DELETE FROM volume_attachment_observed_state WHERE volume_id = ?1")
                .bind(volume_id)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "UPDATE volume_observed_state
                 SET legacy_observed_generation = NULL,
                     legacy_runtime_status = NULL,
                     legacy_attached_vm_id = NULL
                 WHERE volume_id = ?1",
            )
            .bind(volume_id)
            .execute(&mut *tx)
            .await?;
        }

        if let Some(generation) = observed_generation {
            let generation = generation_to_i64(generation)?;
            sqlx::query(CONVERGE_VOLUME_OBSERVED_STATE_SQL)
                .bind(volume_id)
                .bind(generation)
                .bind(runtime_status)
                .execute(&mut *tx)
                .await?;

            if operation_type == "DetachVolume" {
                // A shareable volume can retain another VM's authoritative
                // attachment. Converge through that remaining evidence in the
                // same transaction rather than leaving the scalar at
                // Available until the next telemetry report.
                ObservedStateRepository::new(self.pool.clone())
                    .project_volume_attachment_in(
                        &mut tx,
                        volume_id,
                        generation,
                        runtime_status,
                        None,
                        None,
                    )
                    .await?;
            }
        }

        tx.commit().await?;
        Ok(true)
    }

    /// #1256 Wave 9 L4a: terminalize a succeeded Core-managed `StartVm` and
    /// converge its VM observed state to `Running` in one transaction.
    ///
    /// The Core runtime only terminalizes `StartVm` `Succeeded` after the
    /// adapter start succeeded (a refused/failed/ambiguous start stays
    /// non-terminal or terminal `Failed` and never calls this method), so the
    /// winner's `Running` observation is truthful without waiting for the next
    /// telemetry tick. When the desired-state fence still authorizes
    /// convergence, the status transition and observed convergence commit
    /// together; a superseded start still terminalizes truthfully but stamps
    /// nothing, and a racing writer that already terminalized the row makes
    /// this call a no-op (returns `false`) and stamps nothing.
    ///
    /// A missing/non-positive desired generation still terminalizes the
    /// operation but stamps no observed generation, rather than inventing
    /// one. The observed upsert remains monotonic, tombstone-fenced, and
    /// fenced to current lifecycle authority (`desired_power_state =
    /// 'Running'`, no delete intent, no newer superseding VM lifecycle
    /// operation), so a superseded start cannot stamp `Running` over a newer
    /// StopVm/PauseVm/DeleteVm acceptance while a non-lifecycle generation
    /// bump does not suppress a still-winning start.
    pub async fn complete_start_vm_succeeded(
        &self,
        input: &OperationStatusUpdateInput,
        vm_id: &str,
        observed_generation: Option<Generation>,
    ) -> Result<bool, StoreError> {
        if input.status != OperationStatus::Succeeded {
            return Err(StoreError::InvalidConfiguration {
                reason: format!(
                    "complete_start_vm_succeeded requires Succeeded, got {}",
                    input.status.as_str()
                ),
            });
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let updated = sqlx::query(COMPLETE_START_VM_STATUS_SQL)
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
            // Already terminal, not a StartVm for this VM, or another writer
            // won the transition: do not stamp the observed row.
            tx.rollback().await?;
            return Ok(false);
        }

        if let Some(generation) = observed_generation.filter(|generation| generation.get() > 0) {
            let generation = generation_to_i64(generation)?;
            sqlx::query(CONVERGE_STARTED_VM_OBSERVED_STATE_SQL)
                .bind(vm_id)
                .bind(generation)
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

    /// #1249: persist a non-terminal Core observation for a running operation
    /// without making it claimable.
    ///
    /// Core-managed `InjectNmiVm` rows are reconciled directly against their
    /// durable Core journal and must never re-enter the claimable
    /// `RetryPending`/`Accepted` re-dispatch path. This write changes only the
    /// operator-visible observation message and `updated_at`; `status`,
    /// `retry_count`, and `next_retry_at` are left untouched. An unchanged
    /// observation message performs no write (no `updated_at` churn on every
    /// poll). Returns `None` when no live `Running` row matched, or
    /// `Some(message_changed)` when it did.
    pub async fn record_running_core_observation(
        &self,
        operation_id: &OperationId,
        error_message: &str,
        updated_unix_ms: i64,
    ) -> Result<Option<bool>, StoreError> {
        let previous_message: Option<Option<String>> = sqlx::query_scalar(
            "SELECT error_message FROM operations \
             WHERE operation_id = ?1 AND status = 'Running'",
        )
        .bind(operation_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        let Some(previous_message) = previous_message else {
            return Ok(None);
        };
        let message_changed = previous_message.as_deref() != Some(error_message);
        if !message_changed {
            return Ok(Some(false));
        }
        let result = sqlx::query(
            r#"UPDATE operations SET
                error_message = ?2,
                updated_by = 'orchestrator',
                updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', ?3 / 1000.0, 'unixepoch')
            WHERE operation_id = ?1 AND status = 'Running'"#,
        )
        .bind(operation_id.as_str())
        .bind(error_message)
        .bind(updated_unix_ms)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 0 {
            return Ok(None);
        }
        Ok(Some(message_changed))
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
                // #1081: both detach targets and attach `prev=` are optimistic
                // desired-state values. Validate them against the runtime
                // evidence so a failed operation cannot restore an
                // attachment that was never established. An attach with an
                // unestablished `prev=` restores detached (apply = Some(None))
                // because its accept already overwrote the prior pointer.
                let restore = volume_topology_revert_attachment_in(
                    &mut *conn,
                    operation_type,
                    revert.volume_id,
                    revert.attached_vm_id,
                    input.operation_id.as_str(),
                    revert.desired_generation,
                )
                .await?;
                if let Some(attached_vm_id) = restore {
                    // #1081 review: a sibling resize/snapshot may have
                    // advanced the shared generation while preserving this
                    // operation's attachment marker. Fence by the
                    // operation-specific marker when present, with the
                    // generation CAS only for legacy NULL markers.
                    revert_volume_attachment_in(
                        &mut *conn,
                        revert.volume_id,
                        input.operation_id.as_str(),
                        revert.desired_generation,
                        attached_vm_id.as_deref(),
                    )
                    .await?;
                }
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

/// Recorded node-control operation snapshot for an already-applied retry.
/// `status` and `error_code` are raw database values so callers can preserve
/// strict terminal outcomes while still returning the recorded operation id.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct RecordedControlPlaneOperation {
    pub operation_id: String,
    pub status: String,
    pub error_code: Option<String>,
    pub desired_generation: Option<i64>,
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

/// Failure-only revert for an optimistic network attachment write.
///
/// `expected` is the exact durable NIC row this operation wrote at accept
/// time (`None` for a detach, which deleted the row). The revert only applies
/// while the current row still equals `expected`, so a newer attachment
/// operation that already owns the row is never clobbered.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NetworkAttachmentRevert {
    pub vm_id: String,
    pub nic_id: String,
    pub prior: Option<crate::desired_state::VmNicDesiredStateRow>,
    pub expected: Option<crate::desired_state::VmNicDesiredStateRow>,
}

/// Extract the network attachment failure-revert payload from an operation's
/// `correlation_id` JSON envelope.
///
/// This is deliberately fail-closed: a missing, malformed, or revert-less
/// correlation envelope is a typed [`StoreError::InvalidConfiguration`], not
/// an implicit no-op, because skipping the revert would strand optimistic
/// `vm_nic_desired_state` under a terminal failed or removed-node operation.
pub fn network_attachment_revert_from_correlation(
    correlation_id: Option<&str>,
) -> Result<NetworkAttachmentRevert, StoreError> {
    let raw = correlation_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| StoreError::InvalidConfiguration {
            reason: "network attachment operation is missing correlation JSON".to_string(),
        })?;
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|error| StoreError::InvalidConfiguration {
            reason: format!("network attachment correlation JSON is malformed: {error}"),
        })?;
    let revert = value
        .get("revert")
        .ok_or_else(|| StoreError::InvalidConfiguration {
            reason: "network attachment correlation JSON has no revert payload".to_string(),
        })?;
    serde_json::from_value(revert.clone()).map_err(|error| StoreError::InvalidConfiguration {
        reason: format!("network attachment correlation revert payload is malformed: {error}"),
    })
}

async fn read_vm_nic_desired_state_in(
    conn: &mut SqliteConnection,
    vm_id: &str,
    nic_id: &str,
) -> Result<Option<crate::desired_state::VmNicDesiredStateRow>, StoreError> {
    Ok(
        sqlx::query_as::<_, crate::desired_state::VmNicDesiredStateRow>(
            "SELECT nic_id, vm_id, network_id, mac_address, ip_address, nic_model \
         FROM vm_nic_desired_state WHERE vm_id = ? AND nic_id = ?",
        )
        .bind(vm_id)
        .bind(nic_id)
        .fetch_optional(&mut *conn)
        .await?,
    )
}

pub(crate) async fn revert_network_attachment_in(
    conn: &mut SqliteConnection,
    revert: &NetworkAttachmentRevert,
) -> Result<bool, StoreError> {
    let current = read_vm_nic_desired_state_in(&mut *conn, &revert.vm_id, &revert.nic_id).await?;
    if current != revert.expected {
        return Ok(false);
    }
    match &revert.prior {
        Some(prior) => {
            let owner: Option<String> =
                sqlx::query_scalar("SELECT vm_id FROM vm_nic_desired_state WHERE nic_id = ?")
                    .bind(&prior.nic_id)
                    .fetch_optional(&mut *conn)
                    .await?;
            if owner.as_deref().is_some_and(|owner| owner != revert.vm_id) {
                return Ok(false);
            }
            // A failure revert must not resurrect a prior MAC or same-network
            // IP that another NIC took while the optimistic row was in place.
            // Colliding prior addressing returns typed `StoreError::Conflict`
            // below so the caller's terminal-failure or node-removal
            // transaction rolls back instead of stranding the failed
            // attachment's optimistic row. Same-nic row replacement is
            // excluded so equal values on the reverted attachment remain valid.
            if let Some(mac) = prior
                .mac_address
                .as_deref()
                .map(str::trim)
                .filter(|mac| !mac.is_empty())
            {
                let conflict: Option<String> = sqlx::query_scalar(
                    r#"
                    SELECT nic_id FROM vm_nic_desired_state
                    WHERE vm_id = ?
                      AND nic_id != ?
                      AND mac_address IS NOT NULL
                      AND trim(mac_address) != ''
                      AND lower(trim(mac_address)) = lower(?)
                    LIMIT 1
                    "#,
                )
                .bind(&revert.vm_id)
                .bind(&prior.nic_id)
                .bind(mac)
                .fetch_optional(&mut *conn)
                .await?;
                if let Some(conflict_nic) = conflict {
                    return Err(StoreError::Conflict {
                        entity: "vm_nic",
                        id: prior.nic_id.clone(),
                        reason: format!(
                            "cannot restore prior MAC address {mac:?} for vm {}: \
                             already used by NIC {conflict_nic}; refusing to strand the \
                             failed attachment's optimistic row",
                            revert.vm_id
                        ),
                    });
                }
            }
            if let Some(ip) = prior
                .ip_address
                .as_deref()
                .map(str::trim)
                .filter(|ip| !ip.is_empty())
            {
                let conflict: Option<String> = sqlx::query_scalar(
                    r#"
                    SELECT nic_id FROM vm_nic_desired_state
                    WHERE vm_id = ?
                      AND nic_id != ?
                      AND network_id = ?
                      AND ip_address IS NOT NULL
                      AND trim(ip_address) != ''
                      AND trim(ip_address) = ?
                    LIMIT 1
                    "#,
                )
                .bind(&revert.vm_id)
                .bind(&prior.nic_id)
                .bind(&prior.network_id)
                .bind(ip)
                .fetch_optional(&mut *conn)
                .await?;
                if let Some(conflict_nic) = conflict {
                    return Err(StoreError::Conflict {
                        entity: "vm_nic",
                        id: prior.nic_id.clone(),
                        reason: format!(
                            "cannot restore prior IP address {ip:?} on network {} for vm {}: \
                             already used by NIC {conflict_nic}; refusing to strand the \
                             failed attachment's optimistic row",
                            prior.network_id, revert.vm_id
                        ),
                    });
                }
            }
            let insert_result = sqlx::query(
                r#"
                INSERT INTO vm_nic_desired_state (
                    nic_id, vm_id, network_id, mac_address, ip_address, nic_model,
                    created_at, updated_at
                )
                VALUES (
                    ?, ?, ?, ?, ?, ?,
                    strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                    strftime('%Y-%m-%dT%H:%M:%SZ','now')
                )
                ON CONFLICT (nic_id) DO UPDATE SET
                    vm_id = EXCLUDED.vm_id,
                    network_id = EXCLUDED.network_id,
                    mac_address = EXCLUDED.mac_address,
                    ip_address = EXCLUDED.ip_address,
                    nic_model = EXCLUDED.nic_model,
                    updated_at = EXCLUDED.updated_at
                "#,
            )
            .bind(&prior.nic_id)
            .bind(&prior.vm_id)
            .bind(&prior.network_id)
            .bind(&prior.mac_address)
            .bind(&prior.ip_address)
            .bind(&prior.nic_model)
            .execute(&mut *conn)
            .await;
            match insert_result {
                Ok(_) => {}
                Err(sqlx::Error::Database(db_err)) if db_err.is_unique_violation() => {
                    return Err(StoreError::Conflict {
                        entity: "vm_nic",
                        id: prior.nic_id.clone(),
                        reason: format!(
                            "cannot restore prior attachment for vm {}: unique addressing \
                             constraint conflicted while reverting failed network operation",
                            revert.vm_id
                        ),
                    });
                }
                Err(other) => return Err(StoreError::from(other)),
            }
        }
        None => {
            sqlx::query("DELETE FROM vm_nic_desired_state WHERE vm_id = ? AND nic_id = ?")
                .bind(&revert.vm_id)
                .bind(&revert.nic_id)
                .execute(&mut *conn)
                .await?;
        }
    }
    Ok(true)
}

/// Apply failure reverts for a set of queued network attachment operations.
///
/// `reverts` must be ordered newest-first (the node-removal query orders by
/// `requested_at DESC, operation_id DESC`). Reverts for the same
/// `(vm_id, nic_id)` are folded into one effective revert so chained queued
/// mutations (for example attach then detach, or attach then replace) undo
/// chronologically to their original prior state instead of leaving an
/// intermediate optimistic row behind. A CAS mismatch on the folded expected
/// row preserves a newer owner; addressing collisions surface as typed
/// [`StoreError::Conflict`] and abort the caller's transaction.
pub(crate) async fn revert_network_attachments_in(
    conn: &mut SqliteConnection,
    reverts: &[NetworkAttachmentRevert],
) -> Result<(), StoreError> {
    let mut groups: Vec<((String, String), Vec<&NetworkAttachmentRevert>)> = Vec::new();
    for revert in reverts {
        let key = (revert.vm_id.clone(), revert.nic_id.clone());
        if let Some((_, group)) = groups.iter_mut().find(|(existing, _)| *existing == key) {
            group.push(revert);
        } else {
            groups.push((key, vec![revert]));
        }
    }
    for (_, group) in groups {
        let Some(newest) = group.first() else {
            continue;
        };
        let mut folded = (*newest).clone();
        for older in group.iter().skip(1) {
            if folded.prior == older.expected {
                folded.prior = older.prior.clone();
            } else {
                // A terminal operation (or another owner) intervened between
                // these queued intents; only the contiguous newest chain may
                // be undone.
                break;
            }
        }
        let _ = revert_network_attachment_in(conn, &folded).await?;
    }
    Ok(())
}

/// #1213: failure-revert payload for one optimistic media desired-state write.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MediaDesiredRevert {
    pub vm_id: String,
    pub attachment_id: String,
    pub prior: Option<crate::desired_state::VmMediaDesiredStateRow>,
    pub expected: Option<crate::desired_state::VmMediaDesiredStateRow>,
}

/// #1213: failure-revert payload for one optimistic boot-order write.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BootOrderDesiredRevert {
    pub vm_id: String,
    pub prior: Option<Vec<String>>,
    pub expected: Option<Vec<String>>,
}

/// #1213: combined failure-revert envelope carried in
/// `operations.correlation_id` for AttachIsoMedia/DetachIsoMedia/UpdateBootOrder.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MediaBootRevert {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<MediaDesiredRevert>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_order: Option<BootOrderDesiredRevert>,
}

/// Extract the legacy caller-observed `expected_generation` embedded in the
/// media/boot-order correlation JSON. Pre-#1213 rows overloaded
/// `meta.desired_state_version` instead of populating
/// `operations.expected_generation`, leaving the column NULL while the JSON
/// recorded the positive observation. This helper only parses that field:
/// callers must restrict fallback to media/boot-order operation types whose
/// expected_generation column is NULL. Missing/null/blank correlation or JSON
/// without the field means no recorded observation (`None`); malformed JSON,
/// non-object payloads, and non-positive/non-integer/overflowing values fail
/// closed.
pub fn media_boot_expected_generation_from_correlation(
    correlation_id: Option<&str>,
) -> Result<Option<i64>, StoreError> {
    let Some(raw) = correlation_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Ok(None);
    };
    let malformed = |reason: String| StoreError::InvalidConfiguration { reason };
    let value: serde_json::Value = serde_json::from_str(raw).map_err(|error| {
        malformed(format!(
            "media/boot-order correlation JSON is malformed: {error}"
        ))
    })?;
    let serde_json::Value::Object(map) = value else {
        return Err(malformed(
            "media/boot-order correlation JSON must be an object".to_string(),
        ));
    };
    match map.get("expected_generation") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(value) => {
            let Some(generation) = value.as_u64() else {
                return Err(malformed(format!(
                    "legacy media/boot-order correlation expected_generation {value} must be a \
                     positive integer"
                )));
            };
            if generation == 0 || i64::try_from(generation).is_err() {
                return Err(malformed(format!(
                    "legacy media/boot-order correlation expected_generation {generation} must \
                     be a positive signed 64-bit integer"
                )));
            }
            Ok(Some(generation as i64))
        }
    }
}

/// Extract the media/boot-order failure-revert payload from an operation's
/// `correlation_id` JSON envelope. Fail-closed like network reverts.
pub fn media_boot_revert_from_correlation(
    correlation_id: Option<&str>,
) -> Result<MediaBootRevert, StoreError> {
    let raw = correlation_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| StoreError::InvalidConfiguration {
            reason: "media/boot-order operation is missing correlation JSON".to_string(),
        })?;
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|error| StoreError::InvalidConfiguration {
            reason: format!("media/boot-order correlation JSON is malformed: {error}"),
        })?;
    let revert = value
        .get("revert")
        .ok_or_else(|| StoreError::InvalidConfiguration {
            reason: "media/boot-order correlation JSON has no revert payload".to_string(),
        })?;
    serde_json::from_value(revert.clone()).map_err(|error| StoreError::InvalidConfiguration {
        reason: format!("media/boot-order correlation revert payload is malformed: {error}"),
    })
}

async fn read_vm_media_desired_state_in(
    conn: &mut SqliteConnection,
    vm_id: &str,
    attachment_id: &str,
) -> Result<Option<crate::desired_state::VmMediaDesiredStateRow>, StoreError> {
    Ok(
        sqlx::query_as::<_, crate::desired_state::VmMediaDesiredStateRow>(
            "SELECT vm_id, attachment_id, source_path, desired_status \
             FROM vm_media_desired_state WHERE vm_id = ? AND attachment_id = ?",
        )
        .bind(vm_id)
        .bind(attachment_id)
        .fetch_optional(&mut *conn)
        .await?,
    )
}

async fn read_vm_boot_order_in(
    conn: &mut SqliteConnection,
    vm_id: &str,
) -> Result<Option<Vec<String>>, StoreError> {
    let raw: Option<Option<String>> =
        sqlx::query_scalar("SELECT boot_order_json FROM vm_desired_state WHERE vm_id = ?")
            .bind(vm_id)
            .fetch_optional(&mut *conn)
            .await?;
    match raw.flatten() {
        None => Ok(None),
        Some(text) => serde_json::from_str::<Vec<String>>(&text)
            .map(Some)
            .map_err(|error| StoreError::InvalidConfiguration {
                reason: format!("stored vm_desired_state.boot_order_json is malformed: {error}"),
            }),
    }
}

/// #1213: apply one media/boot-order failure revert inside the caller's
/// transaction. Each half is CAS-checked against the optimistic value it
/// wrote, so a newer accepted mutation is never clobbered.
pub(crate) async fn revert_media_boot_in(
    conn: &mut SqliteConnection,
    revert: &MediaBootRevert,
) -> Result<bool, StoreError> {
    let mut applied = false;
    if let Some(media) = &revert.media {
        let current =
            read_vm_media_desired_state_in(&mut *conn, &media.vm_id, &media.attachment_id).await?;
        if current == media.expected {
            match &media.prior {
                Some(prior) => {
                    sqlx::query(
                        "INSERT INTO vm_media_desired_state \
                         (vm_id, attachment_id, source_path, desired_status, \
                          created_at, updated_at) \
                         VALUES (?, ?, ?, ?, \
                          strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                          strftime('%Y-%m-%dT%H:%M:%SZ','now')) \
                         ON CONFLICT (vm_id, attachment_id) DO UPDATE SET \
                          source_path = excluded.source_path, \
                          desired_status = excluded.desired_status, \
                          updated_at = excluded.updated_at",
                    )
                    .bind(&prior.vm_id)
                    .bind(&prior.attachment_id)
                    .bind(&prior.source_path)
                    .bind(&prior.desired_status)
                    .execute(&mut *conn)
                    .await?;
                }
                None => {
                    sqlx::query(
                        "DELETE FROM vm_media_desired_state \
                         WHERE vm_id = ? AND attachment_id = ?",
                    )
                    .bind(&media.vm_id)
                    .bind(&media.attachment_id)
                    .execute(&mut *conn)
                    .await?;
                }
            }
            applied = true;
        }
    }
    if let Some(order) = &revert.boot_order {
        let current = read_vm_boot_order_in(&mut *conn, &order.vm_id).await?;
        if current == order.expected {
            let encoded = order
                .prior
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|error| StoreError::InvalidConfiguration {
                    reason: format!("failed to encode boot_order revert: {error}"),
                })?;
            sqlx::query("UPDATE vm_desired_state SET boot_order_json = ? WHERE vm_id = ?")
                .bind(encoded.as_deref())
                .bind(&order.vm_id)
                .execute(&mut *conn)
                .await?;
            applied = true;
        }
    }
    Ok(applied)
}

/// Current durable generation floor for retiring evidence on a volume whose
/// desired attachment belongs to another VM.
///
/// Such a volume is not being detached, so minting a fresh generation would
/// needlessly advance (and potentially fence) the surviving VM's attachment.
/// The floor still covers every accepted operation and observed source for
/// this volume, so a delayed pre-delete report cannot slip above it.
async fn volume_retirement_generation_floor_in(
    conn: &mut SqliteConnection,
    volume_id: &str,
) -> Result<i64, StoreError> {
    let floor = sqlx::query_scalar(
        "SELECT COALESCE(MAX(generation), 0) FROM (
             SELECT last_generation AS generation
             FROM generation_sequence WHERE singleton = 1
             UNION ALL
             SELECT desired_generation AS generation
             FROM volume_desired_state WHERE volume_id = ?1
             UNION ALL
             SELECT observed_generation AS generation
             FROM volume_observed_state WHERE volume_id = ?1
             UNION ALL
             SELECT legacy_observed_generation AS generation
             FROM volume_observed_state WHERE volume_id = ?1
             UNION ALL
             SELECT observed_generation AS generation
             FROM volume_attachment_observed_state WHERE volume_id = ?1
             UNION ALL
             SELECT desired_generation AS generation
             FROM operations WHERE resource_id = ?1
         )",
    )
    .bind(volume_id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(floor)
}

/// Every identity-less source row that may belong to the VM being retired.
///
/// The folded live journal decides whether the VM still has an attachment,
/// but source attribution must also remember historical attachment nodes:
/// a VM can attach on A, detach there, move to B, attach, and detach again.
/// The old A row remains durable evidence and must stay retired after the
/// second retirement. Pre-0096 successful attaches have no dispatch node, so
/// they cannot identify their former node; while such an attach is live, every
/// identity-less source row for the volume is a fail-closed candidate for that
/// VM. The wildcard is scoped by `vm_id`, so an unrelated co-located VM does
/// not inherit it.
pub(crate) async fn identity_less_source_nodes_for_vm_in(
    conn: &mut SqliteConnection,
    volume_id: &str,
    vm_id: &str,
) -> Result<Vec<String>, StoreError> {
    let nodes = sqlx::query_scalar(
        r#"
        WITH folded_journal AS (
            SELECT
                o.resource_id AS volume_id,
                o.operation_type,
                o.status,
                o.dispatch_attempts,
                o.dispatch_node_id,
                o.desired_generation,
                o.rowid AS operation_rowid,
                CASE
                    WHEN o.correlation_id LIKE 'vm=%'
                    THEN substr(
                        o.correlation_id,
                        4,
                        instr(o.correlation_id || ':', ':') - 4
                    )
                END AS vm_id
            FROM operations o
            WHERE LOWER(o.resource_kind) = 'volume'
              AND o.operation_type IN ('AttachVolume', 'DetachVolume')
        ),
historical_attribution_evidence AS (
            -- Source rows outlive the operation that produced them. Include
            -- superseded attaches (and dispatched detaches) so a later
            -- retirement can still attribute every old source node.
            SELECT e.*
            FROM folded_journal e
            WHERE (
                e.operation_type = 'AttachVolume'
                AND (e.status = 'Succeeded' OR e.dispatch_attempts > 0)
            )
            OR (
                e.operation_type = 'DetachVolume'
                AND (e.status = 'Succeeded' OR e.dispatch_attempts > 0)
            )
        ),
live_journal_evidence AS (
            SELECT e.*
            FROM folded_journal e
            WHERE (
                (
                    e.operation_type = 'AttachVolume'
                    AND (e.status = 'Succeeded' OR e.dispatch_attempts > 0)
                )
                OR (
                    e.operation_type = 'DetachVolume'
                    AND e.status != 'Succeeded'
                    AND e.dispatch_attempts > 0
                )
            )
            AND NOT EXISTS (
                SELECT 1
                FROM folded_journal later
                WHERE later.volume_id = e.volume_id
                  AND later.vm_id = e.vm_id
                  AND later.operation_type = 'DetachVolume'
                  AND later.status = 'Succeeded'
                  AND (
                      (
                          e.desired_generation IS NULL
                          AND later.desired_generation IS NOT NULL
                      )
                      OR (
                          e.desired_generation IS NULL
                          AND later.desired_generation IS NULL
                          AND later.operation_rowid > e.operation_rowid
                      )
                      OR (
                          e.desired_generation IS NOT NULL
                          AND later.desired_generation IS NOT NULL
                          AND (
                              later.desired_generation > e.desired_generation
                              OR (
                                  later.desired_generation = e.desired_generation
                                  AND later.operation_rowid > e.operation_rowid
                              )
                          )
                      )
                  )
            )
        ),
pre_0096_live_attach AS (
            SELECT 1
            FROM live_journal_evidence e
            WHERE e.volume_id = ?1
              AND e.vm_id = ?2
              AND e.operation_type = 'AttachVolume'
              AND e.status = 'Succeeded'
              AND e.dispatch_node_id IS NULL
        )
        SELECT src.source_node_id
        FROM volume_attachment_observed_state src
        WHERE src.volume_id = ?1
          AND src.runtime_status = 'Attached'
          AND src.attached_vm_id IS NULL
          AND (
              EXISTS (
                  SELECT 1
                  FROM historical_attribution_evidence e
                  WHERE e.volume_id = src.volume_id
                    AND e.vm_id = ?2
                    AND e.dispatch_node_id = src.source_node_id
              )
              OR EXISTS (
                  SELECT 1
                  FROM live_journal_evidence e
                  WHERE e.volume_id = src.volume_id
                    AND e.vm_id = ?2
                    AND src.source_node_id = (
                        SELECT COALESCE(vds.target_node_id, v.node_id)
                        FROM vms v
                        LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
                        WHERE v.vm_id = ?2
                    )
              )
              OR EXISTS (SELECT 1 FROM pre_0096_live_attach)
              OR EXISTS (
                  SELECT 1
                  FROM volume_attachment_retirement r
                  WHERE r.volume_id = src.volume_id
                    AND r.vm_id = ?2
                    AND r.source_node_id = src.source_node_id
              )
              OR EXISTS (
                  SELECT 1
                  FROM volume_attachment_retirement_source r
                  WHERE r.volume_id = src.volume_id
                    AND r.vm_id = ?2
                    AND r.source_node_id = src.source_node_id
              )
          )
        ORDER BY src.observed_generation DESC, src.rowid DESC
        "#,
    )
    .bind(volume_id)
    .bind(vm_id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(nodes)
}

/// Resolve the primary source node and the complete source history for one
/// retirement. The parent row keeps one newest/compatibility node; the child
/// table receives every candidate so later movement cannot erase an old
/// node's identity-less evidence.
async fn volume_attachment_retirement_sources_in(
    conn: &mut SqliteConnection,
    volume_id: &str,
    vm_id: &str,
    operation_id: Option<&str>,
) -> Result<(Option<String>, Vec<String>), StoreError> {
    let operation: Option<(String, Option<String>)> = match operation_id {
        Some(operation_id) => {
            sqlx::query_as(
                "SELECT operation_type, dispatch_node_id
                 FROM operations WHERE operation_id = ?1",
            )
            .bind(operation_id)
            .fetch_optional(&mut *conn)
            .await?
        }
        None => None,
    };
    let dispatch_node = operation
        .as_ref()
        .and_then(|(_, node)| node.as_deref())
        .map(str::trim)
        .filter(|node| !node.is_empty())
        .map(str::to_string);
    let vm_node = sqlx::query_scalar::<_, Option<String>>(
        "SELECT COALESCE(vds.target_node_id, v.node_id)
         FROM vms v
         LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
         WHERE v.vm_id = ?1",
    )
    .bind(vm_id)
    .fetch_optional(&mut *conn)
    .await?
    .flatten();
    let source_row_nodes =
        identity_less_source_nodes_for_vm_in(&mut *conn, volume_id, vm_id).await?;
    // A VM with unknown placement may still have durable attachment-journal
    // evidence naming the node that reported its identity-less attachment.
    // This is the final fallback for both DeleteVm (which often has no
    // dispatch node) and a detach whose operation row predates durable
    // dispatch attribution.
    let journal_node =
        if vm_node.is_none() && dispatch_node.is_none() && source_row_nodes.is_empty() {
            let rows: Vec<(String, Option<String>)> = sqlx::query_as(
                "SELECT dispatch_node_id, correlation_id
             FROM operations
             WHERE LOWER(resource_kind) = 'volume'
               AND resource_id = ?1
               AND operation_type IN ('AttachVolume', 'DetachVolume')
               AND dispatch_attempts > 0
               AND dispatch_node_id IS NOT NULL
               AND TRIM(dispatch_node_id) != ''
             ORDER BY
               CASE WHEN desired_generation IS NULL THEN 0 ELSE 1 END DESC,
               desired_generation DESC,
               rowid DESC",
            )
            .bind(volume_id)
            .fetch_all(&mut *conn)
            .await?;
            rows.into_iter()
                .find_map(|(dispatch_node, correlation_id)| {
                    (correlation_target_vm(correlation_id.as_deref()) == Some(vm_id))
                        .then_some(dispatch_node)
                })
        } else {
            None
        };
    let is_delete = operation
        .as_ref()
        .is_some_and(|(operation_type, _)| operation_type == "DeleteVm");
    let primary = if is_delete {
        source_row_nodes
            .first()
            .cloned()
            .or(vm_node)
            .or(dispatch_node)
            .or(journal_node)
    } else {
        dispatch_node
            .or_else(|| source_row_nodes.first().cloned())
            .or(vm_node)
            .or(journal_node)
    };
    let mut all_sources = Vec::new();
    if let Some(primary) = primary.as_ref() {
        all_sources.push(primary.clone());
    }
    for node in source_row_nodes {
        if !all_sources.iter().any(|existing| existing == &node) {
            all_sources.push(node);
        }
    }
    Ok((primary, all_sources))
}

/// Record that `vm_id`'s attachment evidence for `volume_id` has been
/// authoritatively consumed through `generation` by a successful operation.
///
/// The retirement fence is per-VM because shareable volumes may hold
/// attachments for several VMs; a successful detach of one must not erase
/// another's evidence. `vm_id` deliberately has no foreign key in either the
/// fence or its source-attribution child so the evidence outlives VM
/// tombstones and hard cleanup. Source attribution is recorded separately
/// for every node, while the generation fence remains per `(volume, VM)`.
async fn retire_volume_attachment_vm_in(
    conn: &mut SqliteConnection,
    volume_id: &str,
    vm_id: &str,
    generation: i64,
    operation_id: Option<&str>,
    updated_unix_ms: i64,
) -> Result<(), StoreError> {
    let (source_node_id, all_source_node_ids) =
        volume_attachment_retirement_sources_in(&mut *conn, volume_id, vm_id, operation_id).await?;
    sqlx::query(
        "INSERT INTO volume_attachment_retirement (
             volume_id, vm_id, retired_through_generation, source_node_id,
             operation_id, retired_at, updated_at
         )
         VALUES (
             ?1, ?2, ?3, ?4, ?5,
             strftime('%Y-%m-%dT%H:%M:%SZ', ?6 / 1000.0, 'unixepoch'),
             strftime('%Y-%m-%dT%H:%M:%SZ', ?6 / 1000.0, 'unixepoch')
         )
         ON CONFLICT (volume_id, vm_id) DO UPDATE SET
             retired_through_generation = MAX(
                 volume_attachment_retirement.retired_through_generation,
                 excluded.retired_through_generation
             ),
             source_node_id = CASE
                 WHEN excluded.retired_through_generation
                      >= volume_attachment_retirement.retired_through_generation
                      AND excluded.source_node_id IS NOT NULL
                 THEN excluded.source_node_id
                 ELSE COALESCE(
                     volume_attachment_retirement.source_node_id,
                     excluded.source_node_id
                 )
             END,
             operation_id = CASE
                 WHEN excluded.retired_through_generation
                      >= volume_attachment_retirement.retired_through_generation
                 THEN excluded.operation_id
                 ELSE volume_attachment_retirement.operation_id
             END,
             updated_at = CASE
                 WHEN excluded.retired_through_generation
                      >= volume_attachment_retirement.retired_through_generation
                 THEN excluded.updated_at
                 ELSE volume_attachment_retirement.updated_at
             END",
    )
    .bind(volume_id)
    .bind(vm_id)
    .bind(generation)
    .bind(source_node_id.as_deref())
    .bind(operation_id)
    .bind(updated_unix_ms)
    .execute(&mut *conn)
    .await?;

    // A VM may be retired on node A, move, re-attach, and retire again on
    // node B. Keep every source attribution even though the parent generation
    // fence remains a single per-VM value.
    for source_node_id in &all_source_node_ids {
        sqlx::query(
            "INSERT INTO volume_attachment_retirement_source (
                 volume_id, vm_id, source_node_id, retired_through_generation,
                 operation_id, retired_at, updated_at
             )
             VALUES (
                 ?1, ?2, ?3, ?4, ?5,
                 strftime('%Y-%m-%dT%H:%M:%SZ', ?6 / 1000.0, 'unixepoch'),
                 strftime('%Y-%m-%dT%H:%M:%SZ', ?6 / 1000.0, 'unixepoch')
             )
             ON CONFLICT (volume_id, vm_id, source_node_id) DO UPDATE SET
                 retired_through_generation = MAX(
                     volume_attachment_retirement_source.retired_through_generation,
                     excluded.retired_through_generation
                 ),
                 operation_id = CASE
                     WHEN excluded.retired_through_generation
                          >= volume_attachment_retirement_source.retired_through_generation
                     THEN excluded.operation_id
                     ELSE volume_attachment_retirement_source.operation_id
                 END,
                 updated_at = CASE
                     WHEN excluded.retired_through_generation
                          >= volume_attachment_retirement_source.retired_through_generation
                     THEN excluded.updated_at
                     ELSE volume_attachment_retirement_source.updated_at
                 END",
        )
        .bind(volume_id)
        .bind(vm_id)
        .bind(source_node_id)
        .bind(generation)
        .bind(operation_id)
        .bind(updated_unix_ms)
        .execute(&mut *conn)
        .await?;
    }

    // Retire the matching pre-source baseline too. The legacy columns are a
    // frozen pre-0098 baseline: unlike source rows, they cannot represent a
    // post-migration re-attach, so a matching identity is retired even when
    // its generation is above the detach generation. Preserve a higher
    // baseline generation rather than moving it backwards.
    sqlx::query(
        "UPDATE volume_observed_state
         SET legacy_observed_generation = MAX(
                 COALESCE(legacy_observed_generation, ?3),
                 ?3
             ),
             legacy_runtime_status = 'Available',
             legacy_attached_vm_id = NULL
         WHERE volume_id = ?1
           AND legacy_attached_vm_id = ?2",
    )
    .bind(volume_id)
    .bind(vm_id)
    .bind(generation)
    .execute(&mut *conn)
    .await?;

    Ok(())
}

/// The VM named by a volume-attachment correlation id's leading `vm=`
/// segment (`vm=<id>:prev=...` for attach, `vm=<id>:force=...` for detach).
pub(crate) fn correlation_target_vm(correlation_id: Option<&str>) -> Option<&str> {
    correlation_id?
        .strip_prefix("vm=")
        .and_then(|rest| rest.split(':').next())
        .filter(|vm_id| !vm_id.is_empty())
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
        "DetachVolume" => Some(correlation_target_vm(Some(correlation))),
        _ => None,
    }
}

/// The effect an attempted attachment operation has on `vm_id`'s attachment.
///
/// A shareable volume may be attached to several VMs at once, so an operation
/// targeting another VM has no effect on the queried VM and must not be
/// treated as a detach. `None` means the effect is unknown (a missing or
/// malformed `vm=` correlation), which must fail closed rather than being
/// assumed to establish, clear, or be irrelevant.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AttachmentEffect {
    Establish,
    Clear,
    Irrelevant,
}

fn attachment_effect_for_vm(
    operation_type: &str,
    correlation_id: Option<&str>,
    vm_id: &str,
) -> Option<AttachmentEffect> {
    let target = correlation_target_vm(correlation_id)?;
    let applies_to_vm = target == vm_id;
    match operation_type {
        "AttachVolume" => Some(if applies_to_vm {
            AttachmentEffect::Establish
        } else {
            AttachmentEffect::Irrelevant
        }),
        "DetachVolume" => Some(if applies_to_vm {
            AttachmentEffect::Clear
        } else {
            AttachmentEffect::Irrelevant
        }),
        _ => None,
    }
}

/// Resolve the VM a successful detach consumed.
///
/// New operations carry `vm=<id>` in their correlation id. Legacy/in-flight
/// rows may predate that marker, so fall back to the current source/legacy
/// evidence only when it names exactly one attached VM; ambiguity must never
/// turn into a volume-wide retirement.
async fn detach_operation_target_vm_in(
    conn: &mut SqliteConnection,
    operation_id: &str,
    volume_id: &str,
) -> Result<Option<String>, StoreError> {
    let correlation_id: Option<String> =
        sqlx::query_scalar("SELECT correlation_id FROM operations WHERE operation_id = ?1")
            .bind(operation_id)
            .fetch_optional(&mut *conn)
            .await?
            .flatten();
    if let Some(vm_id) = correlation_target_vm(correlation_id.as_deref()) {
        return Ok(Some(vm_id.to_string()));
    }

    let mut identities: Vec<String> = sqlx::query_scalar(
        "SELECT attached_vm_id FROM (
             SELECT attached_vm_id
             FROM volume_attachment_observed_state
             WHERE volume_id = ?1
               AND runtime_status = 'Attached'
               AND attached_vm_id IS NOT NULL
             UNION
             SELECT attached_vm_id
             FROM volume_observed_state
             WHERE volume_id = ?1
               AND runtime_status = 'Attached'
               AND attached_vm_id IS NOT NULL
             UNION
             SELECT legacy_attached_vm_id
             FROM volume_observed_state
             WHERE volume_id = ?1
               AND legacy_runtime_status = 'Attached'
               AND legacy_attached_vm_id IS NOT NULL
         )",
    )
    .bind(volume_id)
    .fetch_all(&mut *conn)
    .await?;
    if identities.len() == 1 {
        Ok(identities.pop())
    } else {
        Ok(None)
    }
}

/// Decide whether the attachment a failed attachment-topology operation is
/// about to restore was actually established at the runtime.
///
/// The accept paths write `volume_desired_state.attached_vm_id`
/// optimistically, so a terminal failure can only restore a pointer the
/// runtime really held. Without this guard, an attach that was accepted but
/// superseded before it ever dispatched would be resurrected as a phantom
/// attachment by a later failed operation (#1081).
///
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AttachmentObservationKind {
    /// The scalar report names the queried VM.
    Established,
    /// An authoritative report says the VM is not attached.
    Cleared,
    /// `Attached` with no identity: the attachment exists, but its VM is
    /// unknown (an old agent's additive-empty field).
    UnknownIdentity,
    /// The scalar report names a different VM. On a shareable volume this
    /// cannot prove the queried VM is detached.
    OtherIdentity,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct AttachmentObservation {
    pub(crate) generation: i64,
    pub(crate) kind: AttachmentObservationKind,
}

fn classify_attachment_observation(
    runtime_status: &str,
    attached_vm_id: Option<&str>,
    vm_id: &str,
) -> AttachmentObservationKind {
    if !runtime_status.eq_ignore_ascii_case("Attached") {
        return AttachmentObservationKind::Cleared;
    }
    match attached_vm_id {
        Some(attached) if attached == vm_id => AttachmentObservationKind::Established,
        Some(_) => AttachmentObservationKind::OtherIdentity,
        None => AttachmentObservationKind::UnknownIdentity,
    }
}

/// Apply a successful operation's per-VM retirement fence to one observation.
///
/// Evidence at or below the fence cannot establish the queried VM, and an
/// identity-less report at or below it cannot keep that VM's attachment
/// ambiguous. A report naming a different VM stays inconclusive: a shareable
/// volume may still hold that other attachment. Evidence above the fence is a
/// later re-attach and remains valid.
fn apply_attachment_retirement(
    kind: AttachmentObservationKind,
    generation: i64,
    retired_through: Option<i64>,
) -> AttachmentObservationKind {
    if retired_through.is_some_and(|retired| generation <= retired) {
        match kind {
            AttachmentObservationKind::Established | AttachmentObservationKind::UnknownIdentity => {
                AttachmentObservationKind::Cleared
            }
            AttachmentObservationKind::OtherIdentity | AttachmentObservationKind::Cleared => kind,
        }
    } else {
        kind
    }
}

/// Per-VM evidence shared by all source and legacy classifications for one
/// attachment-establishment query.
struct AttachmentObservationScope<'a> {
    vm_id: &'a str,
    retirements: &'a VolumeAttachmentRetirements,
    claimants: &'a VolumeAttachmentClaimants,
    retired_through: Option<i64>,
    /// Newest authoritative non-`Attached` report for this VM, including the
    /// durable 0099 clear. It fences observations exactly as it fences scalar
    /// survivor reconstruction.
    authoritative_clear_generation: Option<i64>,
}

/// Classify one source-aware telemetry row for a queried VM.
///
/// An old-agent `Attached`/NULL row is identity-less, so it is classified
/// through the same active-claimant model as the scalar projection. The
/// scalar asks whether *any* live VM keeps the row; this per-VM view asks
/// whether the queried VM is one of those claimants. That distinction is
/// required on a shareable volume: when VM A is retired but VM B keeps the
/// row alive, A must not be re-established by B's evidence.
///
/// A placed VM claims the row only with active attachment evidence
/// (journal/desired/named/legacy); mere placement on the reporting node is
/// not ownership. An unplaced VM keeps the existing fail-closed semantics.
/// This matches the scalar projection's identity-less authority, so a row
/// that cannot keep the volume attached cannot establish one VM either.
///
/// Named rows keep the per-VM generation fence.
fn source_attachment_observation_kind(
    source_node_id: &str,
    generation: i64,
    runtime_status: &str,
    attached_vm_id: Option<&str>,
    scope: &AttachmentObservationScope<'_>,
) -> AttachmentObservationKind {
    let kind = classify_attachment_observation(runtime_status, attached_vm_id, scope.vm_id);
    match kind {
        AttachmentObservationKind::UnknownIdentity => {
            if scope.claimants.vm_claims_source(
                scope.vm_id,
                source_node_id,
                generation,
                scope.retirements,
            ) {
                AttachmentObservationKind::UnknownIdentity
            } else {
                AttachmentObservationKind::Cleared
            }
        }
        AttachmentObservationKind::OtherIdentity => {
            // The source row names at most one VM. Once that identity is
            // retired, the row must not block a different VM whose own
            // journal/desired/source evidence proves a surviving attachment.
            // A live other identity remains the existing inconclusive
            // `OtherIdentity` observation.
            let named_vm_retired = attached_vm_id
                .is_some_and(|vm_id| scope.retirements.retired_at_or_below(vm_id, generation));
            if named_vm_retired
                && scope
                    .claimants
                    .vm_is_attachment_survivor(scope.vm_id, scope.retirements)
            {
                AttachmentObservationKind::Established
            } else {
                apply_attachment_retirement(kind, generation, scope.retired_through)
            }
        }
        _ => apply_attachment_retirement(kind, generation, scope.retired_through),
    }
}

/// Apply the per-VM durable authoritative clear to one observation.
///
/// Evidence strictly above the clear is a genuine re-attach. At or below it,
/// the clear is the authoritative observation even when a stale source row or
/// scalar projection still says `Attached`. Returning the clear generation
/// also lets failed-operation revert compare the clear against its attempt.
fn apply_authoritative_clear_to_observation(
    observation: Option<AttachmentObservation>,
    clear_generation: Option<i64>,
) -> Option<AttachmentObservation> {
    let Some(clear_generation) = clear_generation else {
        return observation;
    };
    match observation {
        Some(observation) if observation.generation > clear_generation => Some(observation),
        Some(observation) => Some(AttachmentObservation {
            generation: observation.generation.max(clear_generation),
            kind: AttachmentObservationKind::Cleared,
        }),
        None => Some(AttachmentObservation {
            generation: clear_generation,
            kind: AttachmentObservationKind::Cleared,
        }),
    }
}

/// Classify the frozen pre-source legacy baseline for a queried VM.
///
/// The identity-less baseline uses the same retirement/claimant model as the
/// scalar projection, but with the queried VM's claim: the scalar consumes
/// the baseline when no live claimant remains, while establishment must not
/// let a retired VM borrow a surviving VM's claim. With no retirement at all
/// the frozen `Attached`/NULL report is still an unknown identity, not proof
/// of detachment. The frozen baseline generation cannot fence this decision.
/// A named legacy identity keeps the existing rule that any retirement of the
/// named VM consumes the snapshot.
fn legacy_attachment_observation_kind(
    runtime_status: &str,
    attached_vm_id: Option<&str>,
    generation: i64,
    legacy_source_superseded: bool,
    frozen_baseline: bool,
    scope: &AttachmentObservationScope<'_>,
) -> AttachmentObservationKind {
    let kind = classify_attachment_observation(runtime_status, attached_vm_id, scope.vm_id);
    // The frozen pre-source baseline cannot represent a post-clear re-attach.
    // A source-derived scalar compatibility row, by contrast, may legitimately
    // be newer than the clear and is handled by generation below.
    let clear_consumes_frozen_baseline =
        frozen_baseline && scope.authoritative_clear_generation.is_some();
    if matches!(kind, AttachmentObservationKind::UnknownIdentity) {
        if !legacy_source_superseded
            && !clear_consumes_frozen_baseline
            && (scope.retirements.is_empty()
                || scope
                    .claimants
                    .vm_claims_legacy(scope.vm_id, scope.retirements))
        {
            AttachmentObservationKind::UnknownIdentity
        } else {
            AttachmentObservationKind::Cleared
        }
    } else if attached_vm_id == Some(scope.vm_id)
        && (scope.retired_through.is_some() || clear_consumes_frozen_baseline)
    {
        // The legacy baseline is frozen before source-aware telemetry and
        // cannot prove a post-migration re-attach. A successful detach or an
        // authoritative clear of the VM it names consumes it even if its
        // generation is above the fence.
        AttachmentObservationKind::Cleared
    } else {
        apply_attachment_retirement(kind, generation, scope.retired_through)
    }
}

/// Read attachment evidence for one VM from the source-aware telemetry
/// projection, falling back to the pre-source legacy scalar snapshot when the
/// VM's authoritative node has not reported.
///
/// The scalar `volume_observed_state.observed_generation` is volume-wide; the
/// source rows carry the generation of the report that actually speaks to the
/// attachment. A VM's authoritative source is its placement node. A source
/// row for that node supersedes the legacy snapshot even when it clears the
/// attachment, while an unrelated home-node row does not. When legacy rows
/// have no placement, a positive identity from any source wins over a
/// negative from another node, but an `Attached`+empty report stays unknown
/// rather than becoming proof of detachment.
pub(crate) async fn volume_attachment_observation_in(
    conn: &mut SqliteConnection,
    volume_id: &str,
    vm_id: &str,
    excluded_attachment_operation_id: Option<&str>,
) -> Result<Option<AttachmentObservation>, StoreError> {
    let retired_through: Option<i64> = sqlx::query_scalar(
        "SELECT retired_through_generation FROM volume_attachment_retirement \
         WHERE volume_id = ?1 AND vm_id = ?2",
    )
    .bind(volume_id)
    .bind(vm_id)
    .fetch_optional(&mut *conn)
    .await?;
    if vm_is_delete_tombstone_in(&mut *conn, vm_id).await? {
        // A successful DeleteVm is authoritative for the deleted VM. Do not
        // feed its source rows through the unplaced-VM merge below: a late
        // home-node report (including one above the retirement fence) must
        // not resurrect it. The explicit clear also lets revert resolution
        // observe that the runtime attachment is gone.
        return Ok(Some(AttachmentObservation {
            generation: retired_through.unwrap_or(i64::MAX),
            kind: AttachmentObservationKind::Cleared,
        }));
    }
    let retirements = VolumeAttachmentRetirements::load(&mut *conn, volume_id).await?;
    // Revert/establishment queries are operation-scoped: the current
    // operation's own optimistic desired write must not become the evidence
    // that makes its revert target look established.
    let claimants =
        VolumeAttachmentClaimants::load(&mut *conn, volume_id, excluded_attachment_operation_id)
            .await?;
    let scope = AttachmentObservationScope {
        vm_id,
        retirements: &retirements,
        claimants: &claimants,
        retired_through,
        authoritative_clear_generation: claimants.vm_authoritative_clear_generation(vm_id),
    };
    let legacy_source_superseded =
        ObservedStateRepository::vm_nodes_have_source_in(&mut *conn, volume_id).await?;

    let scalar: Option<(i64, String, Option<String>)> = sqlx::query_as(
        "SELECT observed_generation, runtime_status, attached_vm_id \
         FROM volume_observed_state WHERE volume_id = ?1",
    )
    .bind(volume_id)
    .fetch_optional(&mut *conn)
    .await?;

    let has_source_rows: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM volume_attachment_observed_state WHERE volume_id = ?1)",
    )
    .bind(volume_id)
    .fetch_one(&mut *conn)
    .await?;

    if !has_source_rows {
        // The scalar may itself be the compatibility projection of the
        // current operation's optimistic desired write (for example when all
        // source rows have since been cleaned up). Do not let that write
        // establish its own revert target. The ownership check is deliberately
        // narrower than the source-row path: with no source rows the scalar
        // can also be genuine pre-source legacy evidence, which must survive
        // exclusion of an unrelated operation's desired pointer.
        let current_operation_owns_scalar_vm =
            match (excluded_attachment_operation_id, scalar.as_ref()) {
                (Some(operation_id), Some((_, runtime_status, Some(attached_vm_id))))
                    if runtime_status.eq_ignore_ascii_case("Attached") =>
                {
                    sqlx::query_scalar(
                        "SELECT EXISTS (
                         SELECT 1 FROM volume_desired_state
                         WHERE volume_id = ?1
                           AND attached_vm_id = ?2
                           AND attachment_operation_id = ?3
                     )",
                    )
                    .bind(volume_id)
                    .bind(attached_vm_id)
                    .bind(operation_id)
                    .fetch_one(&mut *conn)
                    .await?
                }
                _ => false,
            };
        let observation = scalar.map(|(generation, runtime_status, attached_vm_id)| {
            let mut kind = legacy_attachment_observation_kind(
                &runtime_status,
                attached_vm_id.as_deref(),
                generation,
                false,
                false,
                &scope,
            );
            if current_operation_owns_scalar_vm
                && attached_vm_id
                    .as_deref()
                    .is_some_and(|vm_id| !claimants.vm_is_attachment_survivor(vm_id, &retirements))
            {
                kind = AttachmentObservationKind::Cleared;
            }
            AttachmentObservation { generation, kind }
        });
        return Ok(apply_authoritative_clear_to_observation(
            observation,
            scope.authoritative_clear_generation,
        ));
    }

    // Once source-aware telemetry exists, the scalar row is a compatibility
    // projection and cannot be the legacy baseline by itself. Use the
    // pre-source snapshot captured in the legacy columns; the scalar fallback
    // only covers rows that predate the capture mechanism.
    let legacy_observation =
        match legacy_volume_attachment_observation_in(&mut *conn, volume_id).await? {
            Some(legacy) => {
                let legacy_attached_vm_id = legacy.attached_vm_id;
                Some(AttachmentObservation {
                    generation: legacy.generation,
                    kind: legacy_attachment_observation_kind(
                        &legacy.runtime_status,
                        legacy_attached_vm_id.as_deref(),
                        legacy.generation,
                        legacy_source_superseded,
                        true,
                        &scope,
                    ),
                })
            }
            None => scalar.map(|(generation, runtime_status, attached_vm_id)| {
                let mut kind = legacy_attachment_observation_kind(
                    &runtime_status,
                    attached_vm_id.as_deref(),
                    generation,
                    legacy_source_superseded,
                    false,
                    &scope,
                );
                // With no true pre-source baseline, the scalar is the
                // source-derived compatibility projection. It must not feed
                // the current operation's own optimistic desired pointer back
                // into its revert decision. The projection itself remains
                // fail-closed; this operation-scoped read validates the named
                // survivor against evidence that excludes the caller.
                if excluded_attachment_operation_id.is_some()
                    && runtime_status.eq_ignore_ascii_case("Attached")
                    && attached_vm_id.as_deref().is_some_and(|vm_id| {
                        !claimants.vm_is_attachment_survivor(vm_id, &retirements)
                    })
                {
                    kind = AttachmentObservationKind::Cleared;
                }
                AttachmentObservation { generation, kind }
            }),
        };
    let legacy_observation = apply_authoritative_clear_to_observation(
        legacy_observation,
        scope.authoritative_clear_generation,
    );

    let vm_node_id = volume_vm_placement_node_in(&mut *conn, vm_id).await?;
    if let Some(vm_node_id) = vm_node_id {
        let row: Option<(i64, String, Option<String>)> = sqlx::query_as(
            "SELECT observed_generation, runtime_status, attached_vm_id \
             FROM volume_attachment_observed_state \
             WHERE volume_id = ?1 AND source_node_id = ?2",
        )
        .bind(volume_id)
        .bind(&vm_node_id)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some((generation, runtime_status, attached_vm_id)) = row {
            // The VM's own node has spoken after the upgrade. Its report
            // supersedes the legacy scalar even when it clears the
            // attachment.
            return Ok(apply_authoritative_clear_to_observation(
                Some(AttachmentObservation {
                    generation,
                    kind: source_attachment_observation_kind(
                        &vm_node_id,
                        generation,
                        &runtime_status,
                        attached_vm_id.as_deref(),
                        &scope,
                    ),
                }),
                scope.authoritative_clear_generation,
            ));
        }

        // A source row for an unrelated node (for example the volume home)
        // must not suppress the legacy scalar fallback for this VM.
        return Ok(legacy_observation);
    }

    // No placement authority: merge source rows with the legacy baseline.
    // Positive evidence wins over a negative from another node, and an
    // unknown identity remains inconclusive rather than detached.
    let rows: Vec<(String, i64, String, Option<String>)> = sqlx::query_as(
        "SELECT source_node_id, observed_generation, runtime_status, attached_vm_id \
         FROM volume_attachment_observed_state WHERE volume_id = ?1",
    )
    .bind(volume_id)
    .fetch_all(&mut *conn)
    .await?;
    let mut established: Option<i64> = None;
    let mut unknown: Option<i64> = None;
    let mut other: Option<i64> = None;
    let mut cleared: Option<i64> = None;
    {
        let mut merge = |observation: AttachmentObservation| {
            let slot = match observation.kind {
                AttachmentObservationKind::Established => &mut established,
                AttachmentObservationKind::UnknownIdentity => &mut unknown,
                AttachmentObservationKind::OtherIdentity => &mut other,
                AttachmentObservationKind::Cleared => &mut cleared,
            };
            if slot.is_none_or(|current| observation.generation > current) {
                *slot = Some(observation.generation);
            }
        };
        // The durable clear is itself an observation for the queried VM. Add
        // it before source/legacy rows so an older OtherIdentity cannot win
        // the kind-priority merge over an authoritative clear.
        if let Some(observation) =
            apply_authoritative_clear_to_observation(None, scope.authoritative_clear_generation)
        {
            merge(observation);
        }
        for (source_node_id, generation, runtime_status, attached_vm_id) in rows {
            let observation = AttachmentObservation {
                generation,
                kind: source_attachment_observation_kind(
                    &source_node_id,
                    generation,
                    &runtime_status,
                    attached_vm_id.as_deref(),
                    &scope,
                ),
            };
            if let Some(observation) = apply_authoritative_clear_to_observation(
                Some(observation),
                scope.authoritative_clear_generation,
            ) {
                merge(observation);
            }
        }
        if let Some(observation) = legacy_observation {
            merge(observation);
        }
    }

    let (generation, kind) = if let Some(generation) = established {
        (generation, AttachmentObservationKind::Established)
    } else if let Some(generation) = unknown {
        (generation, AttachmentObservationKind::UnknownIdentity)
    } else if let Some(generation) = other {
        (generation, AttachmentObservationKind::OtherIdentity)
    } else if let Some(generation) = cleared {
        (generation, AttachmentObservationKind::Cleared)
    } else {
        return Ok(None);
    };
    Ok(Some(AttachmentObservation { generation, kind }))
}

/// Evidence, in order:
///
/// 1. **Successful operations are the per-VM topology baseline.** The
///    newest `Succeeded` Attach/Detach relevant to `vm_id` before
///    `current_generation` decides whether its attachment was established.
///    A successful attach of `vm_id` establishes it; a successful detach of
///    `vm_id` disestablishes it. On a shareable volume an attach/detach
///    targeting another VM is irrelevant and is skipped, not treated as a
///    detachment. A non-successful row never changes this baseline, even
///    when its RPC was attempted: the agent may have applied it before the
///    ack was lost, so its outcome is ambiguous, not proof.
/// 2. **The newest same-effect ambiguous run may consult a fresh
///    observation.** For the queried VM, an attempted attach targeting it
///    has the effect "established" and an attempted detach targeting it has
///    the effect "not established"; operations targeting another VM are
///    skipped without breaking the run. An observation at or above the run's
///    newest generation covers every attempt in it. An observation between
///    the oldest and newest generation is used only when it already shows
///    the run's effect: later same-effect attempts are idempotent and cannot
///    undo it. A partial-run observation of the opposite effect, or one
///    older than the whole run, must not override the baseline.
/// 3. **The scalar observation is only positive evidence for the VM it
///    names.** `attached_vm_id = vm_id` proves the queried attachment is
///    live and NULL proves it is not. A different VM name is inconclusive
///    (telemetry reports only one identity for a multi-VM shareable
///    volume), so the successful baseline stands.
/// 4. **Legacy fallback.** When the journal contains no successful
///    attachment operation relevant to `vm_id` (an embedded/pre-journal
///    attachment, or only other-VM operations), the observed
///    `attached_vm_id` remains the baseline. This preserves the pre-#1081
///    behavior for attachments that have no successful AttachVolume row.
///
/// The operation whose revert is being resolved is excluded by id: a legacy
/// row with a NULL `desired_generation` must not become its own evidence.
/// Operations at or after `current_generation` are excluded as well; the
/// generation-CAS on the desired-state write already prevents an older
/// terminal failure from clobbering a newer intent.
pub async fn volume_attachment_established_in(
    conn: &mut SqliteConnection,
    volume_id: &str,
    vm_id: &str,
    current_operation_id: &str,
    current_generation: i64,
) -> Result<bool, StoreError> {
    // A succeeded DeleteVm is terminal for this VM even if a late telemetry
    // row names it. This must not depend on whether the delete discovered a
    // retirement row for this particular volume.
    if vm_is_delete_tombstone_in(&mut *conn, vm_id).await? {
        return Ok(false);
    }

    // (operation_type, status, dispatch_attempts, correlation_id,
    //  desired_generation)
    type AttachmentJournalRow = (String, String, i64, Option<String>, Option<i64>);

    // Newest first. Generation-bearing rows sort after legacy NULL-generation
    // rows in the DESC ordering, and rowid breaks same-generation ties.
    let rows: Vec<AttachmentJournalRow> = sqlx::query_as(
        r#"
        SELECT operation_type, status, dispatch_attempts, correlation_id,
               desired_generation
        FROM operations
        WHERE LOWER(resource_kind) = 'volume'
          AND resource_id = ?1
          AND operation_id != ?2
          AND operation_type IN ('AttachVolume', 'DetachVolume')
          AND (desired_generation IS NULL OR desired_generation < ?3)
        ORDER BY
          CASE WHEN desired_generation IS NULL THEN 0 ELSE 1 END DESC,
          desired_generation DESC,
          rowid DESC
        "#,
    )
    .bind(volume_id)
    .bind(current_operation_id)
    .bind(current_generation)
    .fetch_all(&mut *conn)
    .await?;

    // The first Succeeded row relevant to this VM is the topology baseline.
    // Other-VM operations on a shareable volume are skipped. A malformed
    // correlation cannot be classified safely, so stop and use the legacy
    // observed fallback instead of guessing which VM it targeted.
    let mut baseline_index = None;
    let mut successful_baseline = None;
    for (index, (operation_type, status, _, correlation_id, _)) in rows.iter().enumerate() {
        if status != "Succeeded" {
            continue;
        }
        match attachment_effect_for_vm(operation_type, correlation_id.as_deref(), vm_id) {
            Some(AttachmentEffect::Establish) => {
                baseline_index = Some(index);
                successful_baseline = Some(true);
                break;
            }
            Some(AttachmentEffect::Clear) => {
                baseline_index = Some(index);
                successful_baseline = Some(false);
                break;
            }
            Some(AttachmentEffect::Irrelevant) => continue,
            None => break,
        }
    }

    let observation =
        volume_attachment_observation_in(&mut *conn, volume_id, vm_id, Some(current_operation_id))
            .await?;
    let authoritative_clear_generation =
        volume_vm_authoritative_clear_generation_in(&mut *conn, volume_id, vm_id).await?;

    // With no relevant successful journal entry, the observed projection is
    // the legacy baseline (it may describe an attachment that predates the
    // journal). Once a relevant successful operation exists it is
    // authoritative and an older observation must not override it.
    //
    // An unknown identity is deliberately not treated as detachment: an old
    // agent's additive-empty field cannot say which VM is attached. A scalar
    // naming another VM is also inconclusive, but with no baseline at all it
    // must not manufacture an attachment for the queried VM (the
    // never-dispatched/phantom guard).
    let (Some(baseline_index), Some(successful_baseline)) = (baseline_index, successful_baseline)
    else {
        return Ok(match observation.map(|observation| observation.kind) {
            Some(AttachmentObservationKind::Established) => true,
            Some(AttachmentObservationKind::UnknownIdentity) => true,
            Some(AttachmentObservationKind::Cleared)
            | Some(AttachmentObservationKind::OtherIdentity)
            | None => false,
        });
    };

    // A successful attach is only a baseline while it is above the durable
    // authoritative clear. An older successful journal row is exactly the
    // stale evidence 0099 fences; a newer successful attach remains a genuine
    // re-attach. A NULL generation cannot prove it is above the clear.
    let baseline_fenced_by_clear = successful_baseline
        && authoritative_clear_generation.is_some_and(|clear| {
            rows[baseline_index]
                .4
                .is_none_or(|generation| generation <= clear)
        });
    let baseline_after_clear = successful_baseline && !baseline_fenced_by_clear;

    // Only attempted non-successful operations newer than the successful
    // baseline can make the runtime state ambiguous. Never-dispatched
    // (dispatch_attempts = 0) rows are not evidence of anything.
    let ambiguous: Vec<&AttachmentJournalRow> = rows[..baseline_index]
        .iter()
        .filter(|(_, status, dispatch_attempts, ..)| {
            status != "Succeeded" && *dispatch_attempts > 0
        })
        .collect();

    // Find the newest ambiguous operation that actually targets the queried
    // VM. Other-VM operations are irrelevant on a shareable volume: skip them
    // without breaking the run. An unknown correlation fails closed.
    let mut run = None;
    for (index, row) in ambiguous.iter().enumerate() {
        match attachment_effect_for_vm(&row.0, row.3.as_deref(), vm_id) {
            Some(AttachmentEffect::Irrelevant) => continue,
            Some(effect) => {
                let Some(generation) = row.4 else {
                    return Ok(baseline_after_clear);
                };
                run = Some((effect, index, generation));
                break;
            }
            None => return Ok(baseline_after_clear),
        }
    }
    let Some((run_effect, run_index, newest_generation)) = run else {
        // A successful operation is the topology baseline, but a later
        // successful DetachVolume/DeleteVm may have consumed that exact
        // attachment through the per-VM retirement fence. DeleteVm does not
        // write a DetachVolume journal row, so without this check its
        // retirement would leave the old successful AttachVolume baseline
        // authoritative forever. A successful operation above the fence is a
        // genuine re-attach; otherwise the post-retirement observation is
        // authoritative, and it applies the same active-claimant/retirement
        // model as the scalar projection (including the source-scoped and
        // frozen-legacy identity-less decisions).
        let retired_through: Option<i64> = sqlx::query_scalar(
            "SELECT retired_through_generation
             FROM volume_attachment_retirement
             WHERE volume_id = ?1 AND vm_id = ?2",
        )
        .bind(volume_id)
        .bind(vm_id)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(retired_through) = retired_through {
            // Retirement and the durable authoritative clear are independent
            // per-VM fences. The baseline must be strictly above both; when it
            // is not, only a post-fence positive observation can establish.
            let fence = authoritative_clear_generation
                .map_or(retired_through, |clear| clear.max(retired_through));
            let baseline_after_fence = successful_baseline
                && rows[baseline_index]
                    .4
                    .is_some_and(|generation| generation > fence);
            if !baseline_after_fence {
                return Ok(observation.is_some_and(|observation| {
                    observation.generation > fence
                        && matches!(
                            observation.kind,
                            AttachmentObservationKind::Established
                                | AttachmentObservationKind::UnknownIdentity
                        )
                }));
            }
        } else if baseline_fenced_by_clear {
            let Some(clear) = authoritative_clear_generation else {
                return Ok(false);
            };
            return Ok(observation.is_some_and(|observation| {
                observation.generation > clear
                    && matches!(
                        observation.kind,
                        AttachmentObservationKind::Established
                            | AttachmentObservationKind::UnknownIdentity
                    )
            }));
        } else if !successful_baseline {
            return Ok(false);
        }
        return Ok(successful_baseline);
    };
    let mut oldest_generation = newest_generation;

    // Extend the run backwards across attempted operations with the same
    // effect. Irrelevant other-VM operations are skipped; an opposite effect
    // or unknown correlation breaks the run.
    for row in ambiguous.iter().skip(run_index + 1) {
        match attachment_effect_for_vm(&row.0, row.3.as_deref(), vm_id) {
            Some(AttachmentEffect::Irrelevant) => continue,
            Some(effect) if effect == run_effect => {
                let Some(generation) = row.4 else {
                    // A legacy row has no generation to compare against the
                    // observation. Do not let it poison the newer, known run.
                    break;
                };
                oldest_generation = generation;
            }
            Some(_) | None => break,
        }
    }

    let Some(observation) = observation else {
        return Ok(baseline_after_clear);
    };
    if observation.generation < oldest_generation {
        return Ok(baseline_after_clear);
    }
    match observation.kind {
        AttachmentObservationKind::Established => {
            // A same-effect run is idempotent. An observation that already
            // shows the run's effect at any covered generation proves the
            // final state: a later same-effect operation cannot undo it.
            if run_effect == AttachmentEffect::Establish {
                Ok(true)
            } else if observation.generation >= newest_generation {
                // The opposite observation is authoritative only when it
                // covers the whole run.
                Ok(true)
            } else {
                Ok(baseline_after_clear)
            }
        }
        AttachmentObservationKind::Cleared => {
            if run_effect == AttachmentEffect::Clear || observation.generation >= newest_generation
            {
                Ok(false)
            } else {
                Ok(baseline_after_clear)
            }
        }
        // #1081: an old agent's empty identity and a scalar naming another
        // VM are both inconclusive for the queried VM. Once a fresh
        // ambiguous run exists, clearing the attachment could destroy a
        // runtime effect the scalar cannot see. Fail safe toward keeping the
        // possible attachment; never-dispatched operations are already
        // filtered out of `ambiguous`.
        AttachmentObservationKind::UnknownIdentity | AttachmentObservationKind::OtherIdentity => {
            Ok(true)
        }
    }
}

/// Resolve the desired attachment a failed/removed topology operation should
/// restore, validating optimistic correlation against the runtime evidence.
///
/// Returns `Ok(None)` when no desired-state write is needed,
/// `Ok(Some(None))` to restore "detached", and `Ok(Some(Some(vm)))` to restore
/// that VM. An Attach's `prev=` is read from optimistic desired state at
/// accept time, so it needs the same establishment proof as a Detach target;
/// an unestablished `prev=` restores detached instead of manufacturing the
/// prior intent.
pub async fn volume_topology_revert_attachment_in(
    conn: &mut SqliteConnection,
    operation_type: &str,
    volume_id: &str,
    revert_target: Option<&str>,
    operation_id: &str,
    desired_generation: i64,
) -> Result<Option<Option<String>>, StoreError> {
    match operation_type {
        "AttachVolume" => {
            // An attach that was actually dispatched may have reached the
            // runtime even though its terminal ack is a failure. Unless a
            // fresh authoritative observation proves the target is absent,
            // clearing the optimistic pointer could destroy that effect.
            // A never-dispatched attach has no such ambiguity and still
            // restores `prev=` (including the empty-`prev=` detached case).
            let current: Option<(i64, Option<String>, Option<String>)> = sqlx::query_as(
                "SELECT dispatch_attempts, correlation_id, error_code \
                 FROM operations WHERE operation_id = ?1",
            )
            .bind(operation_id)
            .fetch_optional(&mut *conn)
            .await?;
            if let Some((dispatch_attempts, correlation_id, error_code)) = current {
                // These terminal refusals are produced before the agent can
                // apply the attach: a journaled-generation fence, a spec-level
                // InvalidArgument, an AlreadyExists admission refusal, and the
                // deterministic online-attach validation/authority/conflict
                // refusals (#1203). They are not ambiguous runtime outcomes
                // and must still restore the optimistic topology and clear the
                // durable attachment identity.
                let refused_before_runtime = matches!(
                    error_code.as_deref(),
                    Some(
                        "STALE_GENERATION"
                            | "INVALID_ARGUMENT"
                            | "ALREADY_EXISTS"
                            | "ATTACH_ONLINE_FIELDS_INVALID"
                            | "ATTACH_ONLINE_AUTHORITY_REFUSED"
                            | "ATTACH_ONLINE_VOLUME_UNQUALIFIED"
                            | "ATTACH_LEGACY_ID_FORBIDDEN"
                            | "ATTACH_ATTACHMENT_CONFLICT"
                            | "ATTACH_VM_NOT_FOUND"
                            | "ATTACH_VM_NOT_RUNNING"
                            | "ATTACH_VM_STATE_UNOBSERVED"
                            | "ATTACH_VOLUME_ATTACHED"
                            | "FEATURE_UNAVAILABLE"
                    )
                );
                if dispatch_attempts > 0 && !refused_before_runtime {
                    if let Some(target_vm) = correlation_target_vm(correlation_id.as_deref()) {
                        let observation = volume_attachment_observation_in(
                            &mut *conn,
                            volume_id,
                            target_vm,
                            Some(operation_id),
                        )
                        .await?;
                        let cleared_after_attempt = observation.is_some_and(|observation| {
                            observation.kind == AttachmentObservationKind::Cleared
                                && observation.generation >= desired_generation
                        });
                        if !cleared_after_attempt {
                            return Ok(None);
                        }
                    }
                }
            }

            let Some(vm_id) = revert_target else {
                return Ok(Some(None));
            };
            let established = volume_attachment_established_in(
                &mut *conn,
                volume_id,
                vm_id,
                operation_id,
                desired_generation,
            )
            .await?;
            Ok(Some(established.then(|| vm_id.to_string())))
        }
        "DetachVolume" => {
            let Some(vm_id) = revert_target else {
                return Ok(None);
            };
            let established = volume_attachment_established_in(
                &mut *conn,
                volume_id,
                vm_id,
                operation_id,
                desired_generation,
            )
            .await?;
            Ok(established.then(|| Some(vm_id.to_string())))
        }
        _ => Ok(Some(revert_target.map(str::to_string))),
    }
}

/// Restore a failed topology operation's optimistic attachment pointer with
/// operation-specific ownership.
///
/// `volume_desired_state.desired_generation` is shared with resize/snapshot
/// accepts, so it cannot fence this write after a sibling verb advanced the
/// row. When the accept wrote `attachment_operation_id`, that marker is the
/// ownership proof and the generation is deliberately ignored: a sibling
/// resize preserves the marker, while a later attachment accept replaces it.
/// Legacy rows with a NULL marker fall back to the original generation CAS.
///
/// Returns whether the desired row was updated.
pub async fn revert_volume_attachment_in(
    conn: &mut SqliteConnection,
    volume_id: &str,
    operation_id: &str,
    desired_generation: i64,
    attached_vm_id: Option<&str>,
) -> Result<bool, StoreError> {
    let result = sqlx::query(
        "UPDATE volume_desired_state SET attached_vm_id = ?1, attachment_id = NULL \
         WHERE volume_id = ?2 \
           AND (\
               (attachment_operation_id IS NOT NULL \
                AND attachment_operation_id = ?3)\
               OR (attachment_operation_id IS NULL \
                   AND desired_generation = ?4)\
           )",
    )
    .bind(attached_vm_id)
    .bind(volume_id)
    .bind(operation_id)
    .bind(desired_generation)
    .execute(&mut *conn)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Pool-backed form of [`volume_attachment_established_in`] for callers that
/// do not already hold a transaction (the orchestrator's test-only direct
/// revert helper).
pub async fn volume_attachment_established(
    pool: &StorePool,
    volume_id: &str,
    vm_id: &str,
    detach_operation_id: &str,
    detach_generation: i64,
) -> Result<bool, StoreError> {
    let mut conn = pool.acquire().await?;
    volume_attachment_established_in(
        &mut conn,
        volume_id,
        vm_id,
        detach_operation_id,
        detach_generation,
    )
    .await
}

#[derive(Clone, Debug)]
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

/// Full operation row used to validate a Core migration admission replay.
#[derive(Debug, sqlx::FromRow)]
struct CoreMigrationReplayRow {
    operation_id: String,
    idempotency_key: String,
    resource_kind: String,
    resource_id: Option<String>,
    operation_type: String,
    status: String,
    requested_by: Option<String>,
    updated_by: Option<String>,
    desired_generation: Option<i64>,
    correlation_id: Option<String>,
    dispatch_node_id: Option<String>,
}

const SELECT_CORE_MIGRATION_REPLAY_SQL: &str = "SELECT operation_id, idempotency_key, \
        resource_kind, resource_id, operation_type, status, requested_by, updated_by, \
        desired_generation, correlation_id, dispatch_node_id \
 FROM operations ";

async fn select_core_migration_replay_by_key(
    conn: &mut SqliteConnection,
    idempotency_key: &str,
) -> Result<Option<CoreMigrationReplayRow>, StoreError> {
    Ok(
        sqlx::query_as::<_, CoreMigrationReplayRow>(sqlx::AssertSqlSafe(format!(
            "{SELECT_CORE_MIGRATION_REPLAY_SQL}WHERE idempotency_key = ?"
        )))
        .bind(idempotency_key)
        .fetch_optional(conn)
        .await?,
    )
}

async fn select_core_migration_replay_by_id(
    conn: &mut SqliteConnection,
    operation_id: &str,
) -> Result<Option<CoreMigrationReplayRow>, StoreError> {
    Ok(
        sqlx::query_as::<_, CoreMigrationReplayRow>(sqlx::AssertSqlSafe(format!(
            "{SELECT_CORE_MIGRATION_REPLAY_SQL}WHERE operation_id = ?"
        )))
        .bind(operation_id)
        .fetch_optional(conn)
        .await?,
    )
}

/// Look up a recorded operation by idempotency key inside the allocator's
/// transaction (#972). The final column is the caller-observed
/// `expected_generation` journaled by the snapshot-delete and DeleteVolume
/// paths (NULL for every other operation).
async fn select_operation_by_key(
    conn: &mut SqliteConnection,
    idempotency_key: &str,
) -> Result<
    Option<(
        String,
        String,
        Option<i64>,
        String,
        Option<String>,
        Option<i64>,
    )>,
    StoreError,
> {
    Ok(sqlx::query_as(
        "SELECT operation_id, status, desired_generation, operation_type, resource_id, \
                expected_generation \
         FROM operations WHERE idempotency_key = $1",
    )
    .bind(idempotency_key)
    .fetch_optional(conn)
    .await?)
}

/// Media/boot-order replay row including the `correlation_id` payload.
type MediaBootReplayRow = (
    String,
    String,
    Option<i64>,
    String,
    Option<String>,
    Option<i64>,
    Option<String>,
);

/// Media/boot-order variant of [`select_operation_by_key`] that also reads
/// `correlation_id` so legacy rows can recover their recorded expected
/// generation fallback (only when `expected_generation` is NULL).
async fn select_media_boot_operation_by_key(
    conn: &mut SqliteConnection,
    idempotency_key: &str,
) -> Result<Option<MediaBootReplayRow>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT operation_id, status, desired_generation, operation_type, resource_id, \
                expected_generation, correlation_id \
         FROM operations WHERE idempotency_key = $1",
    )
    .bind(idempotency_key)
    .fetch_optional(conn)
    .await?)
}

/// Validate a replay of a Core-managed migration admission against the
/// persisted operation identity, request metadata, and immutable Core fences.
/// Writes nothing; a mismatch is a typed conflict.
async fn replay_core_migration_admission<F>(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    row: CoreMigrationReplayRow,
    input: &CoreMigrationOperationInput,
    core: &NewCoreMigration<'_>,
    derived_key: &F,
    looked_up_key: Option<&str>,
) -> Result<CoreMigrationAcceptance, StoreError>
where
    F: Fn(Generation) -> String,
{
    let conflict = |reason: &str| StoreError::Conflict {
        entity: "operation",
        id: row.operation_id.clone(),
        reason: format!("MIGRATION_CORE_FENCE_MISMATCH: {reason}"),
    };
    let requested_resource = input.resource_id.as_ref().map(ResourceId::as_str);
    if row.operation_id != input.operation_id.as_str() {
        return Err(conflict(
            "idempotency key already names a different operation id",
        ));
    }
    if let Some(looked_up_key) = looked_up_key {
        if row.idempotency_key != looked_up_key {
            return Err(conflict(
                "replayed operation has a different idempotency key",
            ));
        }
    }
    if row.resource_kind != input.resource_kind.as_str()
        || row.operation_type != input.operation_type
        || row.resource_id.as_deref() != requested_resource
    {
        return Err(conflict(
            "existing operation is a different request type/resource",
        ));
    }
    if row.requested_by != input.requested_by || row.updated_by != input.updated_by {
        return Err(conflict(
            "existing operation carries a different requested_by/updated_by",
        ));
    }
    if row.correlation_id != input.correlation_id {
        return Err(conflict(
            "existing operation carries a different migration configuration",
        ));
    }
    if row.dispatch_node_id != input.dispatch_node_id {
        return Err(conflict(
            "existing operation carries a different dispatch node",
        ));
    }
    let generation_raw =
        row.desired_generation
            .ok_or_else(|| StoreError::InvalidConfiguration {
                reason: format!(
                    "Core migration operation {} has no recorded desired_generation",
                    row.operation_id
                ),
            })?;
    let generation_value =
        u64::try_from(generation_raw).map_err(|_| StoreError::InvalidConfiguration {
            reason: format!(
                "Core migration operation {} has negative desired_generation {generation_raw}",
                row.operation_id
            ),
        })?;
    let recorded_generation = Generation::new(generation_value);
    if let Some(expected) = input.desired_generation {
        if expected != recorded_generation {
            return Err(conflict(
                "existing operation carries a different desired_generation",
            ));
        }
    }
    let expected_key = match input.idempotency_key.as_deref() {
        Some(key) => key.to_string(),
        None => derived_key(recorded_generation),
    };
    if row.idempotency_key != expected_key {
        return Err(conflict(
            "replayed operation does not match the request idempotency key",
        ));
    }
    let fence = load_core_fence_in_tx(tx, core.migration_id).await?;
    let Some(fence) = fence else {
        return Err(StoreError::Conflict {
            entity: "migration",
            id: core.migration_id.to_string(),
            reason: "MIGRATION_CORE_ROW_MISSING: accepted operation has no durable Core \
                     migration row"
                .to_string(),
        });
    };
    verify_core_fence(&fence, core)?;
    // A Core row must carry the complete lane/mode/fence contract even if a
    // bug or manual edit bypassed the insert path.
    if fence.migration_lane != "core"
        || fence.source_expected_vm_version.is_none_or(|v| v <= 0)
        || fence.destination_expected_vm_version.is_none_or(|v| v <= 0)
        || fence.core_placement_generation.is_none_or(|v| v <= 0)
        || fence.core_handoff_epoch.is_none_or(|v| v <= 0)
        || fence.source_core_operation_id.is_none()
        || fence.destination_core_operation_id.is_none()
        || fence.cancel_source_core_operation_id.is_none()
        || fence.cancel_destination_core_operation_id.is_none()
    {
        return Err(conflict(
            "persisted Core migration row lacks required lane/fence fields",
        ));
    }
    if row.status == "Pending" {
        return Err(conflict(
            "Core migration operation is still Pending; refusing to fabricate acceptance",
        ));
    }
    let status: OperationStatus =
        row.status
            .parse()
            .map_err(|e: _| StoreError::InvalidConfiguration {
                reason: format!("invalid operation status in database: {e}"),
            })?;
    Ok(CoreMigrationAcceptance {
        operation_id: OperationId::new(row.operation_id).map_err(|e| {
            StoreError::InvalidConfiguration {
                reason: e.to_string(),
            }
        })?,
        desired_generation: recorded_generation,
        status,
        created: false,
        enqueued: false,
    })
}

type NodeControlReuseRow = (
    String,
    String,
    Option<i64>,
    String,
    Option<String>,
    Option<String>,
);

/// Apply the node-control reuse rules to an existing operation row inside the
/// caller's `BEGIN IMMEDIATE` transaction: backfill/reserve a strictly newer
/// generation when the recorded generation is missing or not newer than the
/// node's durable desired-state generation, and reactivate a retryable legacy
/// `Failed` row to active `Pending` so removal terminalizes it.
async fn reuse_node_control_row_on(
    conn: &mut SqliteConnection,
    input: &AutoOperationCreateInput,
    node_id: &str,
    row: NodeControlReuseRow,
) -> Result<(OperationReceipt, Generation), StoreError> {
    let (operation_id_raw, status_raw, recorded_i64, operation_type, resource_id_raw, error_code) =
        row;
    let operation_id =
        OperationId::new(operation_id_raw).map_err(|e| StoreError::InvalidConfiguration {
            reason: e.to_string(),
        })?;
    let status: OperationStatus =
        status_raw
            .parse()
            .map_err(|e: _| StoreError::InvalidConfiguration {
                reason: format!("invalid operation status in database: {e}"),
            })?;
    let resource_id = resource_id_raw
        .map(ResourceId::new)
        .transpose()
        .map_err(|e| StoreError::InvalidConfiguration {
            reason: format!("invalid operation resource id in database: {e}"),
        })?;
    let recorded = match recorded_i64 {
        Some(value) => {
            let value = u64::try_from(value).map_err(|_| StoreError::InvalidConfiguration {
                reason: format!(
                    "recorded generation for operation '{}' is negative",
                    operation_id
                ),
            })?;
            Some(Generation::new(value))
        }
        None => None,
    };
    let retryable = matches!(
        status_raw.as_str(),
        "Pending" | "Accepted" | "Running" | "RetryPending"
    ) || (status_raw == "Failed" && error_code.as_deref() != Some("NODE_REMOVED"));

    let current_generation_i64: Option<i64> =
        sqlx::query_scalar("SELECT desired_generation FROM node_desired_state WHERE node_id = ?")
            .bind(node_id)
            .fetch_optional(&mut *conn)
            .await?;
    let current_generation = match current_generation_i64 {
        Some(value) => {
            Some(
                u64::try_from(value).map_err(|_| StoreError::InvalidConfiguration {
                    reason: format!(
                        "node_desired_state generation for node '{node_id}' is negative"
                    ),
                })?,
            )
        }
        None => None,
    };

    let missing_generation = recorded.is_none();
    let recorded_not_newer = match (recorded, current_generation) {
        (Some(recorded), Some(current)) => recorded.get() <= current,
        _ => false,
    };
    let recorded_older = match (recorded, current_generation) {
        (Some(recorded), Some(current)) => recorded.get() < current,
        _ => false,
    };
    // Backfill a legacy row with no recorded generation even when it is
    // strict terminal (a fixed-key replay must stay resolvable instead of
    // failing InvalidConfiguration). A retryable row being reused for a new
    // transition needs a strictly newer generation whenever its recorded value
    // is not newer than the node's durable generation. A strict terminal
    // replay keeps its recorded generation when it is equal to the node's
    // generation (idempotent replay), but refreshes it when the node has
    // advanced past it so the guarded desired-state patch cannot regress or
    // refuse the replay.
    let should_allocate = missing_generation || (retryable && recorded_not_newer) || recorded_older;
    let generation = if should_allocate {
        allocate_generation(conn).await?
    } else {
        recorded.ok_or_else(|| StoreError::InvalidConfiguration {
            reason: format!(
                "reused operation '{}' has no recorded generation after reuse decided not to allocate",
                operation_id
            ),
        })?
    };
    let reactivate = retryable && status_raw == "Failed";

    if should_allocate || reactivate {
        let desired_generation_bind = if should_allocate {
            Some(generation_to_i64(generation)?)
        } else {
            None
        };
        let reactivate_bind = i64::from(reactivate);
        sqlx::query(
            r#"
            UPDATE operations SET
                desired_generation = COALESCE($2, desired_generation),
                status = CASE
                    WHEN $3 = 1 AND status = 'Failed' THEN 'Pending'
                    ELSE status
                END,
                error_code = CASE
                    WHEN $3 = 1 AND status = 'Failed' THEN NULL
                    ELSE error_code
                END,
                error_message = CASE
                    WHEN $3 = 1 AND status = 'Failed' THEN NULL
                    ELSE error_message
                END,
                completed_at = CASE
                    WHEN $3 = 1 AND status = 'Failed' THEN NULL
                    ELSE completed_at
                END,
                updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $4 / 1000.0, 'unixepoch')
            WHERE operation_id = $1
            "#,
        )
        .bind(operation_id.as_str())
        .bind(desired_generation_bind)
        .bind(reactivate_bind)
        .bind(input.requested_unix_ms)
        .execute(&mut *conn)
        .await?;
    }

    Ok((
        OperationReceipt {
            operation_id,
            status: if reactivate {
                OperationStatus::Pending
            } else {
                status
            },
            operation_type,
            resource_id,
            created: false,
        },
        generation,
    ))
}

/// Description of an already-recorded auto-generation operation.
fn auto_replay_receipt(
    row: (
        String,
        String,
        Option<i64>,
        String,
        Option<String>,
        Option<i64>,
    ),
) -> Result<(OperationReceipt, Generation), StoreError> {
    let (operation_id, status, desired_generation, operation_type, resource_id, _) = row;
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

/// Auto-generation replay plus the recorded caller-observed generation.
fn auto_replay_receipt_with_expected(
    row: (
        String,
        String,
        Option<i64>,
        String,
        Option<String>,
        Option<i64>,
    ),
) -> Result<(OperationReceipt, Generation, Option<i64>), StoreError> {
    let recorded_expected = row.5;
    let (receipt, generation) = auto_replay_receipt(row)?;
    Ok((receipt, generation, recorded_expected))
}

/// Auto-generation media/boot-order replay plus the recorded caller-observed
/// generation and correlation payload.
fn auto_media_boot_replay_receipt_with_expected(
    row: MediaBootReplayRow,
) -> Result<(OperationReceipt, Generation, Option<i64>, Option<String>), StoreError> {
    let correlation_id = row.6;
    let (receipt, generation, recorded_expected) =
        auto_replay_receipt_with_expected((row.0, row.1, row.2, row.3, row.4, row.5))?;
    Ok((receipt, generation, recorded_expected, correlation_id))
}

/// Resolve the effective recorded expected generation for a media/boot-order
/// replay. New rows use the populated column exactly. Parent-shaped legacy
/// rows (column NULL) fall back to the positive generation in their
/// correlation JSON; malformed legacy payloads fail closed as a conflict.
fn media_boot_replay_expected_generation(
    receipt: &OperationReceipt,
    recorded: Option<i64>,
    correlation_id: Option<&str>,
    vm_id: &ResourceId,
) -> Result<Option<i64>, StoreError> {
    if recorded.is_some() {
        return Ok(recorded);
    }
    // Fallback is strictly limited to media/boot-order operation types. The
    // helper only admits these types, but keep the guard local so non-media
    // rows can never inherit correlation fallback semantics.
    if !matches!(
        receipt.operation_type.as_str(),
        "AttachIsoMedia" | "DetachIsoMedia" | "UpdateBootOrder"
    ) {
        return Ok(None);
    }
    media_boot_expected_generation_from_correlation(correlation_id).map_err(|error| {
        StoreError::Conflict {
            entity: "vm_media",
            id: vm_id.to_string(),
            reason: format!(
                "operation {} has malformed legacy media/boot-order correlation: {error}",
                receipt.operation_id
            ),
        }
    })
}

fn ensure_media_boot_replay_expected_generation(
    receipt: &OperationReceipt,
    recorded: Option<i64>,
    expected: Option<Generation>,
    vm_id: &ResourceId,
) -> Result<(), StoreError> {
    let expected_i64 = expected.map(generation_to_i64).transpose()?;
    if recorded == expected_i64 {
        return Ok(());
    }
    Err(StoreError::Conflict {
        entity: "vm_media",
        id: vm_id.to_string(),
        reason: format!(
            "operation {} was journaled with expected_generation {:?}, not {:?}; \
             a replay must repeat the original observed generation",
            receipt.operation_id, recorded, expected_i64
        ),
    })
}

/// A caller-supplied `meta.operation_id` is a type-agnostic idempotency key,
/// so a replay must still prove it names the same RPC on the same resource.
fn ensure_replay_identity(
    receipt: &OperationReceipt,
    expected_operation_type: &str,
    expected_resource_id: Option<&ResourceId>,
) -> Result<(), StoreError> {
    let recorded_resource = receipt.resource_id.as_ref();
    if receipt.operation_type != expected_operation_type
        || recorded_resource != expected_resource_id
    {
        return Err(StoreError::Conflict {
            entity: "operation",
            id: receipt.operation_id.to_string(),
            reason: format!(
                "already exists for {} on resource {}, not this {} on resource {}",
                receipt.operation_type,
                recorded_resource
                    .map(ResourceId::as_str)
                    .unwrap_or("<none>"),
                expected_operation_type,
                expected_resource_id
                    .map(ResourceId::as_str)
                    .unwrap_or("<none>"),
            ),
        });
    }
    Ok(())
}

/// A snapshot-delete replay is only the same request when the caller-observed
/// generation matches. An old row with NULL expected_generation cannot prove
/// the caller's observation and must not be replayed as a destructive no-op.
fn ensure_replay_expected_generation(
    receipt: &OperationReceipt,
    recorded: Option<i64>,
    expected: Generation,
    volume_id: &ResourceId,
    entity: &'static str,
) -> Result<(), StoreError> {
    let expected_i64 = generation_to_i64(expected)?;
    if recorded == Some(expected_i64) {
        return Ok(());
    }
    Err(StoreError::Conflict {
        entity,
        id: volume_id.to_string(),
        reason: format!(
            "operation {} was journaled with expected_generation {:?}, not {}; \
             a replay must repeat the original observed generation",
            receipt.operation_id, recorded, expected_i64
        ),
    })
}

/// The auto-reserved dispatch generation is also part of a snapshot-delete
/// replay's identity. A caller-supplied operation id fixes the idempotency
/// key, so without this check a retry could rewrite the accepted operation's
/// marker with a different G (or terminalize it when the VDS generation guard
/// rejects the replay) while the journal still records the original G.
fn ensure_replay_desired_generation(
    receipt: &OperationReceipt,
    recorded: Generation,
    requested: Option<Generation>,
    volume_id: &ResourceId,
    entity: &'static str,
) -> Result<(), StoreError> {
    if recorded.get() > 0 && requested == Some(recorded) {
        return Ok(());
    }
    Err(StoreError::Conflict {
        entity,
        id: volume_id.to_string(),
        reason: format!(
            "operation {} was journaled with desired_generation {}, not {:?}; \
             a replay must repeat the original dispatch generation",
            receipt.operation_id, recorded, requested
        ),
    })
}

/// Find at most two existing Core snapshot-delete rows for the caller-observed
/// natural identity under the caller's write transaction.
///
/// The query runs before a new operation INSERT so concurrent accepts cannot
/// allocate distinct auto generations and journal duplicate rows for the same
/// `(volume, snapshot, E)` observation. A duplicate match is a fail-closed
/// conflict rather than an arbitrary choice.
async fn find_snapshot_delete_natural_replay_tx(
    conn: &mut SqliteConnection,
    resource_id: Option<&ResourceId>,
    operation_type: &str,
    volume_id: &ResourceId,
    expected_generation: Generation,
    correlation_id: Option<&str>,
) -> Result<Option<(OperationReceipt, Generation)>, StoreError> {
    if operation_type != "DeleteVolumeSnapshot" {
        return Ok(None);
    }
    let Some(resource_id) = resource_id else {
        return Ok(None);
    };
    if resource_id != volume_id {
        return Err(StoreError::Conflict {
            entity: "volume_snapshot_delete",
            id: volume_id.to_string(),
            reason: format!("operation subject {resource_id} does not match volume {volume_id}"),
        });
    }
    let Some(snapshot_name) = snapshot_name_from_correlation(correlation_id) else {
        return Ok(None);
    };
    let expected = generation_to_i64(expected_generation)?;
    let prefixed_name = format!("snapshot_name={snapshot_name}");
    let rows: Vec<SnapshotDeleteReplayRow> = sqlx::query_as(
        "SELECT operation_id, idempotency_key, status, operation_type, resource_id, \
                desired_generation, expected_generation, correlation_id, \
                dispatch_node_id, error_code \
         FROM operations \
         WHERE operation_type = 'DeleteVolumeSnapshot' \
           AND resource_id = $1 \
           AND expected_generation = $2 \
           AND (correlation_id = $3 OR correlation_id = $4) \
         ORDER BY requested_at ASC, operation_id ASC \
         LIMIT 2",
    )
    .bind(volume_id.as_str())
    .bind(expected)
    .bind(snapshot_name)
    .bind(prefixed_name)
    .fetch_all(&mut *conn)
    .await?;
    let mut matches = rows
        .into_iter()
        .map(snapshot_delete_replay_from_row)
        .collect::<Result<Vec<_>, _>>()?;
    match matches.len() {
        0 => Ok(None),
        1 => {
            let Some(record) = matches.pop() else {
                return Ok(None);
            };
            let generation = record
                .desired_generation
                .filter(|generation| generation.get() > 0)
                .ok_or_else(|| StoreError::Conflict {
                    entity: "volume_snapshot_delete",
                    id: volume_id.to_string(),
                    reason: format!(
                        "operation {} has no positive durable desired_generation; replay \
                         authority cannot be proven",
                        record.operation_id
                    ),
                })?;
            let expected_i64 = generation_to_i64(expected_generation)?;
            if record.expected_generation.map(Generation::get) != Some(expected_i64 as u64) {
                return Err(StoreError::Conflict {
                    entity: "volume_snapshot_delete",
                    id: volume_id.to_string(),
                    reason: format!(
                        "operation {} was journaled with expected_generation {:?}, not {}",
                        record.operation_id, record.expected_generation, expected_i64
                    ),
                });
            }
            Ok(Some((
                OperationReceipt {
                    operation_id: record.operation_id,
                    status: record.status,
                    operation_type: record.operation_type,
                    resource_id: record.resource_id,
                    created: false,
                },
                generation,
            )))
        }
        _ => Err(StoreError::Conflict {
            entity: "volume_snapshot_delete",
            id: volume_id.to_string(),
            reason: format!(
                "multiple DeleteVolumeSnapshot operations for volume {volume_id} and \
                 snapshot '{snapshot_name}' were journaled with expected_generation \
                 {expected}; refusing an ambiguous replay"
            ),
        }),
    }
}

/// Validate the caller's observation against the durable volume generation
/// under the caller's `BEGIN IMMEDIATE` transaction.
async fn validate_delete_snapshot_expected_generation(
    conn: &mut SqliteConnection,
    volume_id: &ResourceId,
    expected: Generation,
) -> Result<(), StoreError> {
    if expected.get() == 0 {
        return Err(StoreError::Conflict {
            entity: "volume_snapshot_delete",
            id: volume_id.to_string(),
            reason: "expected_generation must be greater than zero".to_string(),
        });
    }
    let expected_i64 = generation_to_i64(expected)?;
    let current: Option<i64> = sqlx::query_scalar(
        "SELECT desired_generation FROM volume_desired_state WHERE volume_id = $1",
    )
    .bind(volume_id.as_str())
    .fetch_optional(conn)
    .await?;
    match current {
        Some(current) if current > 0 && current == expected_i64 => Ok(()),
        Some(current) => Err(StoreError::Conflict {
            entity: "volume_snapshot_delete",
            id: volume_id.to_string(),
            reason: format!(
                "expected_generation {} does not match the current volume generation {}",
                expected_i64, current
            ),
        }),
        None => Err(StoreError::NotFound {
            entity: "volume_desired_state",
            id: volume_id.to_string(),
        }),
    }
}

async fn find_restore_natural_replay_tx(
    conn: &mut SqliteConnection,
    resource_id: Option<&ResourceId>,
    operation_type: &str,
    volume_id: &ResourceId,
    expected_generation: Generation,
    correlation_id: Option<&str>,
) -> Result<Option<(OperationReceipt, Generation)>, StoreError> {
    if operation_type != "RestoreVolume" {
        return Ok(None);
    }
    let Some(resource_id) = resource_id else {
        return Ok(None);
    };
    if resource_id != volume_id {
        return Err(StoreError::Conflict {
            entity: "volume_restore",
            id: volume_id.to_string(),
            reason: format!("operation subject {resource_id} does not match volume {volume_id}"),
        });
    }
    let Some(snapshot_name) = snapshot_name_from_correlation(correlation_id) else {
        return Ok(None);
    };
    let expected = generation_to_i64(expected_generation)?;
    let prefixed_name = format!("snapshot_name={snapshot_name}");
    let rows: Vec<SnapshotDeleteReplayRow> = sqlx::query_as(
        "SELECT operation_id, idempotency_key, status, operation_type, resource_id, \
                desired_generation, expected_generation, correlation_id, \
                dispatch_node_id, error_code \
         FROM operations \
         WHERE operation_type = 'RestoreVolume' \
           AND resource_id = $1 \
           AND expected_generation = $2 \
           AND (correlation_id = $3 OR correlation_id = $4) \
         ORDER BY requested_at ASC, operation_id ASC \
         LIMIT 2",
    )
    .bind(volume_id.as_str())
    .bind(expected)
    .bind(snapshot_name)
    .bind(prefixed_name)
    .fetch_all(&mut *conn)
    .await?;
    let mut matches = rows
        .into_iter()
        .map(restore_volume_replay_from_row)
        .collect::<Result<Vec<_>, _>>()?;
    match matches.len() {
        0 => Ok(None),
        1 => {
            let Some(record) = matches.pop() else {
                return Ok(None);
            };
            let generation = record
                .desired_generation
                .filter(|generation| generation.get() > 0)
                .ok_or_else(|| StoreError::Conflict {
                    entity: "volume_restore",
                    id: volume_id.to_string(),
                    reason: format!(
                        "operation {} has no positive durable desired_generation; replay \
                         authority cannot be proven",
                        record.operation_id
                    ),
                })?;
            let expected_i64 = generation_to_i64(expected_generation)?;
            if record.expected_generation.map(Generation::get) != Some(expected_i64 as u64) {
                return Err(StoreError::Conflict {
                    entity: "volume_restore",
                    id: volume_id.to_string(),
                    reason: format!(
                        "operation {} was journaled with expected_generation {:?}, not {}",
                        record.operation_id, record.expected_generation, expected_i64
                    ),
                });
            }
            Ok(Some((
                OperationReceipt {
                    operation_id: record.operation_id,
                    status: record.status,
                    operation_type: record.operation_type,
                    resource_id: record.resource_id,
                    created: false,
                },
                generation,
            )))
        }
        _ => Err(StoreError::Conflict {
            entity: "volume_restore",
            id: volume_id.to_string(),
            reason: format!(
                "multiple RestoreVolume operations for volume {volume_id} and snapshot \
                 '{snapshot_name}' were journaled with expected_generation {expected}; \
                 refusing an ambiguous replay"
            ),
        }),
    }
}

async fn validate_restore_expected_generation(
    conn: &mut SqliteConnection,
    volume_id: &ResourceId,
    expected: Generation,
) -> Result<(), StoreError> {
    if expected.get() == 0 {
        return Err(StoreError::Conflict {
            entity: "volume_restore",
            id: volume_id.to_string(),
            reason: "expected_generation must be greater than zero".to_string(),
        });
    }
    let expected_i64 = generation_to_i64(expected)?;
    let current: Option<i64> = sqlx::query_scalar(
        "SELECT desired_generation FROM volume_desired_state WHERE volume_id = $1",
    )
    .bind(volume_id.as_str())
    .fetch_optional(conn)
    .await?;
    match current {
        Some(current) if current > 0 && current == expected_i64 => Ok(()),
        Some(current) => Err(StoreError::Conflict {
            entity: "volume_restore",
            id: volume_id.to_string(),
            reason: format!(
                "expected_generation {} does not match the current volume generation {}",
                expected_i64, current
            ),
        }),
        None => Err(StoreError::NotFound {
            entity: "volume_desired_state",
            id: volume_id.to_string(),
        }),
    }
}

fn restore_snapshot_source_from_correlation(correlation_id: Option<&str>) -> Option<&str> {
    chv_common::restore_options::decode_restore_correlation_source(correlation_id)
}

#[allow(clippy::too_many_arguments)] // mirrors the restore replay identity tuple
async fn find_restore_snapshot_natural_replay_tx(
    conn: &mut SqliteConnection,
    resource_kind: ResourceKind,
    resource_id: Option<&ResourceId>,
    operation_type: &str,
    vm_id: &ResourceId,
    node_id: &str,
    expected_generation: Generation,
    correlation_id: Option<&str>,
) -> Result<Option<(OperationReceipt, Generation)>, StoreError> {
    if operation_type != "RestoreSnapshot" {
        return Err(StoreError::Conflict {
            entity: "vm_restore",
            id: vm_id.to_string(),
            reason: format!(
                "RestoreSnapshot natural replay requires operation_type 'RestoreSnapshot', got \
                 '{operation_type}'"
            ),
        });
    }
    if resource_kind != ResourceKind::Vm {
        return Err(StoreError::Conflict {
            entity: "vm_restore",
            id: vm_id.to_string(),
            reason: format!(
                "RestoreSnapshot natural replay requires resource_kind 'vm', got '{}'",
                resource_kind.as_str()
            ),
        });
    }
    let Some(resource_id) = resource_id else {
        return Err(StoreError::Conflict {
            entity: "vm_restore",
            id: vm_id.to_string(),
            reason: format!(
                "RestoreSnapshot natural replay requires VM subject {vm_id}, got no subject"
            ),
        });
    };
    if resource_id != vm_id {
        return Err(StoreError::Conflict {
            entity: "vm_restore",
            id: vm_id.to_string(),
            reason: format!("operation subject {resource_id} does not match vm {vm_id}"),
        });
    }
    let (source, requested_options) =
        chv_common::restore_options::decode_restore_correlation(correlation_id)
            .map_err(|error| StoreError::Conflict {
                entity: "vm_restore",
                id: vm_id.to_string(),
                reason: format!("malformed RestoreSnapshot correlation payload: {error}"),
            })?
            .ok_or_else(|| StoreError::Conflict {
                entity: "vm_restore",
                id: vm_id.to_string(),
                reason: "RestoreSnapshot natural replay requires a non-empty source".to_string(),
            })?;
    let expected = generation_to_i64(expected_generation)?;
    let prefixed_source = format!("source={source}");
    let encoded_source_suffix = format!(";source={source}");
    let rows: Vec<RestoreSnapshotReplayRow> = sqlx::query_as(
        "SELECT operation_id, idempotency_key, status, operation_type, resource_kind, \
                resource_id, desired_generation, expected_generation, correlation_id, \
                dispatch_node_id, error_code \
         FROM operations \
         WHERE operation_type = 'RestoreSnapshot' \
           AND resource_id = $1 \
           AND expected_generation = $2 \
           AND (correlation_id = $3 OR correlation_id = $4 \
                OR (correlation_id LIKE 'restore_options_v1=%' \
                    AND substr(correlation_id, -length($5)) = $5)) \
         ORDER BY requested_at ASC, operation_id ASC \
         LIMIT 2",
    )
    .bind(vm_id.as_str())
    .bind(expected)
    .bind(source)
    .bind(prefixed_source)
    .bind(&encoded_source_suffix)
    .fetch_all(&mut *conn)
    .await?;
    let mut matches = rows
        .into_iter()
        .map(restore_snapshot_replay_from_row)
        .collect::<Result<Vec<_>, _>>()?;
    match matches.len() {
        0 => Ok(None),
        1 => {
            let Some(record) = matches.pop() else {
                return Ok(None);
            };
            validate_restore_snapshot_replay_record(&record)?;
            validate_restore_snapshot_replay_subject(&record, vm_id)?;
            validate_restore_snapshot_replay_node(&record, vm_id, node_id)?;
            let (recorded_source, recorded_options) =
                chv_common::restore_options::decode_restore_correlation(
                    record.correlation_id.as_deref(),
                )
                .map_err(|error| StoreError::Conflict {
                    entity: "vm_restore",
                    id: vm_id.to_string(),
                    reason: format!(
                        "operation {} has a malformed RestoreSnapshot correlation payload: \
                         {error}",
                        record.operation_id
                    ),
                })?
                .ok_or_else(|| StoreError::Conflict {
                    entity: "vm_restore",
                    id: vm_id.to_string(),
                    reason: format!(
                        "operation {} has no RestoreSnapshot source",
                        record.operation_id
                    ),
                })?;
            if recorded_source != source {
                return Err(StoreError::Conflict {
                    entity: "vm_restore",
                    id: vm_id.to_string(),
                    reason: format!(
                        "operation {} was journaled for a different RestoreSnapshot source \
                         than '{source}'",
                        record.operation_id
                    ),
                });
            }
            if recorded_options != requested_options {
                return Err(StoreError::Conflict {
                    entity: "vm_restore",
                    id: vm_id.to_string(),
                    reason: format!(
                        "operation {} was journaled with restore options {}, not {}",
                        record.operation_id,
                        recorded_options.canonical_token(),
                        requested_options.canonical_token()
                    ),
                });
            }
            let (receipt, generation, recorded_expected) =
                restore_snapshot_receipt_and_generations(&record)?;
            if recorded_expected != Some(expected) {
                return Err(StoreError::Conflict {
                    entity: "vm_restore",
                    id: vm_id.to_string(),
                    reason: format!(
                        "operation {} was journaled with expected_generation {:?}, not {}",
                        record.operation_id, recorded_expected, expected
                    ),
                });
            }
            Ok(Some((receipt, generation)))
        }
        _ => Err(StoreError::Conflict {
            entity: "vm_restore",
            id: vm_id.to_string(),
            reason: format!(
                "multiple RestoreSnapshot operations for vm {vm_id} and source \
                 '{source}' were journaled with expected_generation {expected}; \
                 refusing an ambiguous replay"
            ),
        }),
    }
}

async fn validate_media_boot_expected_generation(
    conn: &mut SqliteConnection,
    vm_id: &ResourceId,
    expected: Option<Generation>,
) -> Result<(), StoreError> {
    let expected_i64 = match expected {
        Some(generation) if generation.get() == 0 => {
            return Err(StoreError::Conflict {
                entity: "vm_media",
                id: vm_id.to_string(),
                reason: "expected_generation must be greater than zero".to_string(),
            })
        }
        Some(generation) => Some(generation_to_i64(generation)?),
        None => None,
    };
    // Recheck the live VM's desired generation and stopped state inside the
    // same `BEGIN IMMEDIATE` transaction as the fresh insert. The lifecycle
    // admission check runs outside this transaction, so a concurrent state
    // or generation change between that read and this write must not let a
    // stale or non-stopped media/boot-order mutation be journaled. Replay
    // branches return before this validation, so replaying an already-
    // journaled operation still succeeds after state changes. The legacy
    // absent/zero expected_generation path still enforces live desired-state
    // presence, a positive current generation, and durable stopped state in
    // this transaction, skipping only the exact generation equality check.
    type MediaBootAcceptRow = (i64, Option<String>, Option<String>, Option<String>);
    let current: Option<MediaBootAcceptRow> = sqlx::query_as(
        r#"
        SELECT vds.desired_generation,
               vds.desired_power_state,
               vos.runtime_status,
               vos.observed_power_state
        FROM live_vms v
        JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
        LEFT JOIN vm_observed_state vos ON vos.vm_id = v.vm_id
        WHERE v.vm_id = $1
        "#,
    )
    .bind(vm_id.as_str())
    .fetch_optional(conn)
    .await?;
    let (current_generation, desired_power_state, runtime_status, observed_power_state) =
        match current {
            Some(row) => row,
            None => {
                return Err(StoreError::Conflict {
                    entity: "vm_media",
                    id: vm_id.to_string(),
                    reason: match expected_i64 {
                        Some(expected_i64) => format!(
                            "vm has no durable desired state row for expected_generation \
                             {expected_i64}"
                        ),
                        None => "vm has no durable desired state row for media/boot-order \
                                 admission"
                            .to_string(),
                    },
                })
            }
        };
    if let Some(expected_i64) = expected_i64 {
        if current_generation <= 0 || current_generation != expected_i64 {
            return Err(StoreError::Conflict {
                entity: "vm_media",
                id: vm_id.to_string(),
                reason: format!(
                    "expected_generation {} does not match the current vm generation {}",
                    expected_i64, current_generation
                ),
            });
        }
    } else if current_generation <= 0 {
        return Err(StoreError::Conflict {
            entity: "vm_media",
            id: vm_id.to_string(),
            reason: format!(
                "vm has no positive durable desired_generation ({current_generation}) for \
                 media/boot-order admission"
            ),
        });
    }
    // Same stopped-state precedence as the lifecycle media/boot admission:
    // a missing observed row fails closed, authority runtime
    // `Failed`/`Pending` fails closed, otherwise explicit observed power
    // overrides legacy runtime_status.
    let durably_stopped = (|| {
        let runtime_status = runtime_status.as_deref()?;
        let runtime = runtime_status.trim();
        if matches!(runtime, "Failed" | "Pending") {
            return None;
        }
        let explicit_observed = observed_power_state
            .as_deref()
            .map(str::trim)
            .filter(|state| !state.is_empty() && !state.eq_ignore_ascii_case("unknown"));
        let observed = match explicit_observed {
            Some(state) => Some(state),
            None => (!runtime.is_empty()).then_some(runtime),
        };
        let desired_stopped = desired_power_state
            .as_deref()
            .map(str::trim)
            .is_some_and(|state| matches!(state, "Stopped" | "Created"));
        let observed_stopped =
            observed.is_some_and(|state| matches!(state, "Stopped" | "Created" | "Shutdown"));
        Some(desired_stopped && observed_stopped)
    })()
    .unwrap_or(false);
    if !durably_stopped {
        return Err(StoreError::Conflict {
            entity: "vm_media",
            id: vm_id.to_string(),
            reason: format!(
                "vm must be durably stopped before media/boot-order admission \
                 (desired_power_state={desired_power_state:?}, \
                 runtime_status={runtime_status:?}, \
                 observed_power_state={observed_power_state:?})"
            ),
        });
    }
    Ok(())
}

async fn validate_restore_snapshot_expected_generation(
    conn: &mut SqliteConnection,
    vm_id: &ResourceId,
    expected: Generation,
) -> Result<(), StoreError> {
    if expected.get() == 0 {
        return Err(StoreError::Conflict {
            entity: "vm_restore",
            id: vm_id.to_string(),
            reason: "expected_generation must be greater than zero".to_string(),
        });
    }
    let expected_i64 = generation_to_i64(expected)?;
    // Recheck the stopped-VM gate inside the same `BEGIN IMMEDIATE`
    // transaction as the fresh insert. The lifecycle admission check runs
    // outside this transaction, so an asynchronous observed-state update
    // between that read and this write must not let a live VM's restore be
    // journaled. Replay branches return before this validation, so a replay
    // of an already-journaled operation still succeeds after state changes.
    type RestoreSnapshotAcceptRow = (i64, Option<String>, Option<String>);
    let current: Option<RestoreSnapshotAcceptRow> = sqlx::query_as(
        r#"
        SELECT vds.desired_generation, vds.desired_power_state, vos.runtime_status
        FROM vm_desired_state vds
        LEFT JOIN vm_observed_state vos ON vos.vm_id = vds.vm_id
        WHERE vds.vm_id = $1
        "#,
    )
    .bind(vm_id.as_str())
    .fetch_optional(conn)
    .await?;
    let (current_generation, desired_power_state, runtime_status) = match current {
        Some(row) => row,
        None => {
            return Err(StoreError::NotFound {
                entity: "vm_desired_state",
                id: vm_id.to_string(),
            })
        }
    };
    if current_generation <= 0 || current_generation != expected_i64 {
        return Err(StoreError::Conflict {
            entity: "vm_restore",
            id: vm_id.to_string(),
            reason: format!(
                "expected_generation {} does not match the current vm generation {}",
                expected_i64, current_generation
            ),
        });
    }
    let desired_stopped = matches!(desired_power_state.as_deref(), Some("Stopped" | "Created"));
    let observed_stopped = matches!(
        runtime_status.as_deref(),
        None | Some("Stopped" | "Created" | "Shutdown")
    );
    if !desired_stopped || !observed_stopped {
        return Err(StoreError::Conflict {
            entity: "vm_restore",
            id: vm_id.to_string(),
            reason: format!(
                "vm must be stopped before restore snapshot \
                 (desired_power_state={desired_power_state:?}, \
                 runtime_status={runtime_status:?})"
            ),
        });
    }
    Ok(())
}

async fn find_resize_natural_replay_tx(
    conn: &mut SqliteConnection,
    resource_id: Option<&ResourceId>,
    operation_type: &str,
    volume_id: &ResourceId,
    expected_generation: Generation,
    correlation_id: Option<&str>,
) -> Result<Option<(OperationReceipt, Generation)>, StoreError> {
    if operation_type != "ResizeVolume" {
        return Ok(None);
    }
    let Some(resource_id) = resource_id else {
        return Ok(None);
    };
    if resource_id != volume_id {
        return Err(StoreError::Conflict {
            entity: "volume_resize",
            id: volume_id.to_string(),
            reason: format!("operation subject {resource_id} does not match volume {volume_id}"),
        });
    }
    let expected = generation_to_i64(expected_generation)?;
    let rows: Vec<ResizeVolumeReplayRow> = sqlx::query_as(
        "SELECT operation_id, idempotency_key, status, operation_type, resource_id, \
                desired_generation, expected_generation, correlation_id, \
                dispatch_node_id, error_code \
         FROM operations \
         WHERE operation_type = 'ResizeVolume' \
           AND resource_id = $1 \
           AND expected_generation = $2 \
         ORDER BY requested_at ASC, operation_id ASC \
         LIMIT 2",
    )
    .bind(volume_id.as_str())
    .bind(expected)
    .fetch_all(&mut *conn)
    .await?;
    let mut matches = rows
        .into_iter()
        .map(resize_replay_from_row)
        .collect::<Result<Vec<_>, _>>()?;
    match matches.len() {
        0 => Ok(None),
        1 => {
            let Some(record) = matches.pop() else {
                return Ok(None);
            };
            let requested_correlation = correlation_id.unwrap_or_default();
            let recorded_correlation = record.correlation_id.as_deref().unwrap_or_default();
            if recorded_correlation != requested_correlation {
                return Err(StoreError::Conflict {
                    entity: "volume_resize",
                    id: volume_id.to_string(),
                    reason: format!(
                        "operation {} was journaled with a different resize payload/authority; \
                         refusing a changed replay",
                        record.operation_id
                    ),
                });
            }
            let generation = record
                .desired_generation
                .filter(|generation| generation.get() > 0)
                .ok_or_else(|| StoreError::Conflict {
                    entity: "volume_resize",
                    id: volume_id.to_string(),
                    reason: format!(
                        "operation {} has no positive durable desired_generation; replay \
                         authority cannot be proven",
                        record.operation_id
                    ),
                })?;
            let expected_i64 = generation_to_i64(expected_generation)?;
            if record.expected_generation.map(Generation::get) != Some(expected_i64 as u64) {
                return Err(StoreError::Conflict {
                    entity: "volume_resize",
                    id: volume_id.to_string(),
                    reason: format!(
                        "operation {} was journaled with expected_generation {:?}, not {}",
                        record.operation_id, record.expected_generation, expected_i64
                    ),
                });
            }
            Ok(Some((
                OperationReceipt {
                    operation_id: record.operation_id,
                    status: record.status,
                    operation_type: record.operation_type,
                    resource_id: record.resource_id,
                    created: false,
                },
                generation,
            )))
        }
        _ => Err(StoreError::Conflict {
            entity: "volume_resize",
            id: volume_id.to_string(),
            reason: format!(
                "multiple ResizeVolume operations for volume {volume_id} were journaled \
                 with expected_generation {expected}; refusing an ambiguous replay"
            ),
        }),
    }
}

async fn validate_resize_expected_generation(
    conn: &mut SqliteConnection,
    volume_id: &ResourceId,
    expected: Generation,
) -> Result<(), StoreError> {
    if expected.get() == 0 {
        return Err(StoreError::Conflict {
            entity: "volume_resize",
            id: volume_id.to_string(),
            reason: "expected_generation must be greater than zero".to_string(),
        });
    }
    let expected_i64 = generation_to_i64(expected)?;
    let current: Option<i64> = sqlx::query_scalar(
        "SELECT desired_generation FROM volume_desired_state WHERE volume_id = $1",
    )
    .bind(volume_id.as_str())
    .fetch_optional(conn)
    .await?;
    match current {
        Some(current) if current > 0 && current == expected_i64 => Ok(()),
        Some(current) => Err(StoreError::Conflict {
            entity: "volume_resize",
            id: volume_id.to_string(),
            reason: format!(
                "expected_generation {} does not match the current volume generation {}",
                expected_i64, current
            ),
        }),
        None => Err(StoreError::NotFound {
            entity: "volume_desired_state",
            id: volume_id.to_string(),
        }),
    }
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
    async fn delete_completion_stamps_the_delete_generation_and_clears_attachment_evidence() {
        let pool = create_test_pool().await;
        seed_volume_operation(&pool, "op-delete-complete", "DeleteVolume", 9).await;
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) \
             VALUES ('node-delete-complete', 'node-delete-complete', 'node')",
        )
        .execute(&pool)
        .await
        .expect("seed node");
        sqlx::query(
            "INSERT INTO volume_observed_state \
             (volume_id, observed_generation, runtime_status, health_status, attached_vm_id, \
              legacy_observed_generation, legacy_runtime_status, legacy_attached_vm_id) \
             VALUES ('vol-complete', 8, 'Attached', 'healthy', NULL, 8, 'Attached', NULL)",
        )
        .execute(&pool)
        .await
        .expect("seed observed state with legacy fallback");
        sqlx::query(
            "INSERT INTO volume_attachment_observed_state \
             (volume_id, source_node_id, observed_generation, runtime_status, attached_vm_id) \
             VALUES ('vol-complete', 'node-delete-complete', 8, 'Attached', NULL)",
        )
        .execute(&pool)
        .await
        .expect("seed per-source attachment observation");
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
        let legacy: (Option<i64>, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT legacy_observed_generation, legacy_runtime_status, legacy_attached_vm_id \
             FROM volume_observed_state WHERE volume_id = 'vol-complete'",
        )
        .fetch_one(&pool)
        .await
        .expect("read legacy observed fallback");
        assert_eq!(
            legacy,
            (None, None, None),
            "the tombstone must clear legacy observed fallback fields"
        );
        let attachment_rows: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM volume_attachment_observed_state WHERE volume_id = 'vol-complete'",
        )
        .fetch_one(&pool)
        .await
        .expect("count per-source attachment observations");
        assert_eq!(
            attachment_rows, 0,
            "the tombstone must remove per-source attachment evidence"
        );
    }

    const START_VM_ID: &str = "vm-start-complete";
    const START_NODE_ID: &str = "node-start-complete";

    async fn seed_start_case(
        pool: &StorePool,
        operation_id: &str,
        desired_generation: i64,
        operation_status: &str,
    ) {
        sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ($1, $1, $1)")
            .bind(START_NODE_ID)
            .execute(pool)
            .await
            .expect("seed start node");
        sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES ($1, $2, $1)")
            .bind(START_VM_ID)
            .bind(START_NODE_ID)
            .execute(pool)
            .await
            .expect("seed start vm");
        sqlx::query(
            "INSERT INTO vm_desired_state \
             (vm_id, desired_generation, desired_power_state, target_node_id) \
             VALUES ($1, $2, 'Running', $3)",
        )
        .bind(START_VM_ID)
        .bind(desired_generation)
        .bind(START_NODE_ID)
        .execute(pool)
        .await
        .expect("seed start vm desired state");
        sqlx::query(
            r#"INSERT INTO operations
               (operation_id, idempotency_key, resource_kind, resource_id,
                operation_type, status, requested_by, desired_generation,
                requested_at, created_at, updated_at)
               VALUES ($1, $1, 'vm', $2, 'StartVm', $3, 'tester', $4,
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .bind(operation_id)
        .bind(START_VM_ID)
        .bind(operation_status)
        .bind(desired_generation)
        .execute(pool)
        .await
        .expect("seed start operation");
    }

    async fn start_observed_row(
        pool: &StorePool,
        vm_id: &str,
    ) -> Option<(
        i64,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    )> {
        sqlx::query_as(
            "SELECT observed_generation, runtime_status, health_status, last_error, \
                    observed_power_state, node_id \
             FROM vm_observed_state WHERE vm_id = $1",
        )
        .bind(vm_id)
        .fetch_optional(pool)
        .await
        .expect("read start observed state")
    }

    #[tokio::test]
    async fn start_completion_converges_stale_stopped_observation_to_running() {
        let pool = create_test_pool().await;
        let operation_id = "op-start-converge";
        seed_start_case(&pool, operation_id, 42, "Running").await;
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, health_status, node_id, \
              cloud_hypervisor_pid, api_socket_path, last_transition_at, last_error, \
              observed_power_state, memory_actual_bytes) \
             VALUES ($1, 41, 'Stopped', 'Unhealthy', $2, 123, '/run/chv/vm.sock', \
                     'old-transition', 'stale pre-start error', 'Stopped', 512)",
        )
        .bind(START_VM_ID)
        .bind(START_NODE_ID)
        .execute(&pool)
        .await
        .expect("seed stale stopped observation");
        let repo = OperationRepository::new(pool.clone());

        let converged = repo
            .complete_start_vm_succeeded(
                &completion_input_with(operation_id),
                START_VM_ID,
                Some(Generation::new(42)),
            )
            .await
            .expect("start completion");
        assert!(converged, "the active StartVm row must terminalize");
        let status: String =
            sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = $1")
                .bind(operation_id)
                .fetch_one(&pool)
                .await
                .expect("read start status");
        assert_eq!(status, "Succeeded");
        let completed_at: Option<String> =
            sqlx::query_scalar("SELECT completed_at FROM operations WHERE operation_id = $1")
                .bind(operation_id)
                .fetch_one(&pool)
                .await
                .expect("read completed_at");
        assert!(completed_at.is_some(), "terminal write stamps completed_at");

        let row = start_observed_row(&pool, START_VM_ID)
            .await
            .expect("converged observed row");
        assert_eq!(
            row,
            (
                42,
                "Running".to_string(),
                None,
                None,
                Some("Running".to_string()),
                Some(START_NODE_ID.to_string())
            ),
            "immediate winner convergence must replace stale Stopped with Running at the desired generation"
        );
        let preserved: (Option<i64>, Option<String>, Option<String>, Option<i64>) = sqlx::query_as(
            "SELECT cloud_hypervisor_pid, api_socket_path, last_transition_at, \
                        memory_actual_bytes \
                 FROM vm_observed_state WHERE vm_id = $1",
        )
        .bind(START_VM_ID)
        .fetch_one(&pool)
        .await
        .expect("read preserved runtime details");
        assert_eq!(
            preserved,
            (
                Some(123),
                Some("/run/chv/vm.sock".to_string()),
                Some("old-transition".to_string()),
                Some(512)
            ),
            "convergence must preserve existing runtime details it did not measure"
        );
    }

    #[tokio::test]
    async fn start_completion_inserts_running_observation_when_none_existed() {
        let pool = create_test_pool().await;
        let operation_id = "op-start-insert";
        seed_start_case(&pool, operation_id, 42, "Accepted").await;
        let repo = OperationRepository::new(pool.clone());

        assert!(repo
            .complete_start_vm_succeeded(
                &completion_input_with(operation_id),
                START_VM_ID,
                Some(Generation::new(42)),
            )
            .await
            .expect("start completion"));
        assert_eq!(
            start_observed_row(&pool, START_VM_ID).await,
            Some((
                42,
                "Running".to_string(),
                None,
                None,
                Some("Running".to_string()),
                Some(START_NODE_ID.to_string())
            )),
            "an absent observed row must be created Running from the winner's terminal success"
        );
    }

    #[tokio::test]
    async fn start_completion_without_positive_generation_terminalizes_without_fabricating_observation(
    ) {
        for (operation_id, generation) in [
            ("op-start-no-gen", None),
            ("op-start-zero-gen", Some(Generation::new(0))),
        ] {
            let pool = create_test_pool().await;
            seed_start_case(&pool, operation_id, 0, "Accepted").await;
            let repo = OperationRepository::new(pool.clone());
            assert!(
                repo.complete_start_vm_succeeded(
                    &completion_input_with(operation_id),
                    START_VM_ID,
                    generation,
                )
                .await
                .expect("start completion"),
                "{operation_id}: operation must still terminalize"
            );
            let status: String =
                sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = $1")
                    .bind(operation_id)
                    .fetch_one(&pool)
                    .await
                    .expect("read status");
            assert_eq!(status, "Succeeded", "{operation_id}");
            assert_eq!(
                start_observed_row(&pool, START_VM_ID).await,
                None,
                "{operation_id}: no positive desired generation means no invented observation"
            );
        }
    }

    #[tokio::test]
    async fn start_completion_does_not_rewind_newer_observation_or_resurrect_tombstone() {
        // Newer observation at generation 99 wins over the older StartVm (42):
        // the operation terminalizes but the monotonic guard keeps the row.
        let pool = create_test_pool().await;
        let operation_id = "op-start-newer-observed";
        seed_start_case(&pool, operation_id, 42, "Running").await;
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, health_status, node_id, \
              observed_power_state) \
             VALUES ($1, 99, 'Stopped', 'Unknown', $2, 'Stopped')",
        )
        .bind(START_VM_ID)
        .bind(START_NODE_ID)
        .execute(&pool)
        .await
        .expect("seed newer observation");
        let repo = OperationRepository::new(pool.clone());
        assert!(repo
            .complete_start_vm_succeeded(
                &completion_input_with(operation_id),
                START_VM_ID,
                Some(Generation::new(42)),
            )
            .await
            .expect("start completion"));
        assert_eq!(
            start_observed_row(&pool, START_VM_ID).await,
            Some((
                99,
                "Stopped".to_string(),
                Some("Unknown".to_string()),
                None,
                Some("Stopped".to_string()),
                Some(START_NODE_ID.to_string())
            )),
            "a stale StartVm generation must not rewind a newer observation"
        );

        // A succeeded DeleteVm makes the VM a tombstone; StartVm convergence
        // must not resurrect it.
        let tomb_pool = create_test_pool().await;
        let tomb_op = "op-start-tombstone";
        seed_start_case(&tomb_pool, tomb_op, 42, "Running").await;
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status) \
             VALUES ($1, 42, 'Deleted')",
        )
        .bind(START_VM_ID)
        .execute(&tomb_pool)
        .await
        .expect("seed deleted observation");
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
              status, desired_generation) \
             VALUES ('op-delete-tombstone', 'op-delete-tombstone', 'vm', $1, 'DeleteVm', \
                     'Succeeded', 42)",
        )
        .bind(START_VM_ID)
        .execute(&tomb_pool)
        .await
        .expect("seed succeeded delete tombstone");
        let tomb_repo = OperationRepository::new(tomb_pool.clone());
        assert!(tomb_repo
            .complete_start_vm_succeeded(
                &completion_input_with(tomb_op),
                START_VM_ID,
                Some(Generation::new(42)),
            )
            .await
            .expect("start completion"));
        assert_eq!(
            start_observed_row(&tomb_pool, START_VM_ID).await,
            Some((42, "Deleted".to_string(), None, None, None, None)),
            "tombstone observed state must never be overwritten by StartVm convergence"
        );
    }

    #[tokio::test]
    async fn start_completion_is_fenced_by_newer_lifecycle_intent_and_current_desired_state() {
        for (case, newer_type, desired_generation, desired_power_state, desired_status) in [
            ("stop", Some("StopVm"), 43_i64, "Stopped", None::<&str>),
            ("pause", Some("PauseVm"), 43_i64, "Paused", None),
            ("delete", Some("DeleteVm"), 43_i64, "Deleted", None),
            // BFF delete sets desired_status='Deleting' at a new generation
            // while leaving desired_power_state unchanged.
            (
                "bff-delete",
                Some("DeleteVm"),
                43_i64,
                "Running",
                Some("Deleting"),
            ),
            // Defense in depth for the independent desired-state predicates.
            ("same-gen-non-running", None, 42_i64, "Stopped", None),
            (
                "same-gen-deleting",
                None,
                42_i64,
                "Running",
                Some("Deleting"),
            ),
        ] {
            let pool = create_test_pool().await;
            let operation_id = format!("op-start-fenced-{case}");
            seed_start_case(&pool, &operation_id, 42, "Running").await;
            sqlx::query(
                "INSERT INTO vm_observed_state \
                 (vm_id, observed_generation, runtime_status, health_status, node_id, \
                  last_error, observed_power_state) \
                 VALUES ($1, 41, 'Stopped', 'Unknown', $2, \
                         'stale pre-start observation', 'Stopped')",
            )
            .bind(START_VM_ID)
            .bind(START_NODE_ID)
            .execute(&pool)
            .await
            .expect("seed stale pre-start observation");
            sqlx::query(
                "UPDATE vm_desired_state \
                 SET desired_generation = ?, desired_power_state = ?, desired_status = ? \
                 WHERE vm_id = ?",
            )
            .bind(desired_generation)
            .bind(desired_power_state)
            .bind(desired_status)
            .bind(START_VM_ID)
            .execute(&pool)
            .await
            .expect("accept newer desired intent");
            if let Some(newer_type) = newer_type {
                sqlx::query(
                    "INSERT INTO operations \
                     (operation_id, idempotency_key, resource_kind, resource_id, \
                      operation_type, status, desired_generation) \
                     VALUES (?, ?, 'vm', ?, ?, 'Accepted', ?)",
                )
                .bind(format!("op-newer-{case}"))
                .bind(format!("idem-op-newer-{case}"))
                .bind(START_VM_ID)
                .bind(newer_type)
                .bind(desired_generation)
                .execute(&pool)
                .await
                .expect("seed newer accepted lifecycle operation");
            }
            let repo = OperationRepository::new(pool.clone());

            assert!(
                repo.complete_start_vm_succeeded(
                    &completion_input_with(&operation_id),
                    START_VM_ID,
                    Some(Generation::new(42)),
                )
                .await
                .expect("start completion"),
                "{case}: the superseded active StartVm still terminalizes truthfully"
            );
            assert_eq!(
                operation_status_from(&pool, &operation_id).await,
                "Succeeded",
                "{case}: the old operation's own status is still terminal"
            );
            assert_eq!(
                start_observed_row(&pool, START_VM_ID).await,
                Some((
                    41,
                    "Stopped".to_string(),
                    Some("Unknown".to_string()),
                    Some("stale pre-start observation".to_string()),
                    Some("Stopped".to_string()),
                    Some(START_NODE_ID.to_string())
                )),
                "{case}: a superseded or non-Running desired state must not stamp observed Running"
            );
            let desired: (i64, String, Option<String>) = sqlx::query_as(
                "SELECT desired_generation, desired_power_state, desired_status \
                 FROM vm_desired_state WHERE vm_id = ?",
            )
            .bind(START_VM_ID)
            .fetch_one(&pool)
            .await
            .expect("read authoritative desired state");
            assert_eq!(
                desired,
                (
                    desired_generation,
                    desired_power_state.to_string(),
                    desired_status.map(str::to_string)
                ),
                "{case}: StartVm completion must not rewrite the newer desired intent"
            );
            if let Some(newer_type) = newer_type {
                let newer_status: String =
                    sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
                        .bind(format!("op-newer-{case}"))
                        .fetch_one(&pool)
                        .await
                        .expect("read newer operation status");
                assert_eq!(
                    newer_status, "Accepted",
                    "{case}: the newer {newer_type} operation must remain authoritative"
                );
            }
        }
    }

    #[tokio::test]
    async fn start_completion_converges_despite_newer_non_lifecycle_generation_bump() {
        for (case, newer_type, newer_status) in [
            ("metadata", "UpdateVmMetadata", "Accepted"),
            ("resize", "ResizeVm", "Accepted"),
            ("balloon-resize", "ResizeVm", "Succeeded"),
        ] {
            let pool = create_test_pool().await;
            let operation_id = format!("op-start-non-lifecycle-{case}");
            let newer_operation_id = format!("op-newer-non-lifecycle-{case}");
            seed_start_case(&pool, &operation_id, 42, "Running").await;
            sqlx::query(
                "INSERT INTO vm_observed_state \
                 (vm_id, observed_generation, runtime_status, health_status, node_id, \
                  last_error, observed_power_state) \
                 VALUES ($1, 41, 'Stopped', 'Unknown', $2, \
                         'stale pre-start observation', 'Stopped')",
            )
            .bind(START_VM_ID)
            .bind(START_NODE_ID)
            .execute(&pool)
            .await
            .expect("seed stale pre-start observation");
            sqlx::query(
                "INSERT INTO operations \
                 (operation_id, idempotency_key, resource_kind, resource_id, \
                  operation_type, status, desired_generation) \
                 VALUES (?, ?, 'vm', ?, ?, ?, 43)",
            )
            .bind(&newer_operation_id)
            .bind(format!("idem-{newer_operation_id}"))
            .bind(START_VM_ID)
            .bind(newer_type)
            .bind(newer_status)
            .execute(&pool)
            .await
            .expect("seed newer non-lifecycle operation");
            sqlx::query("UPDATE vm_desired_state SET desired_generation = 43 WHERE vm_id = ?")
                .bind(START_VM_ID)
                .execute(&pool)
                .await
                .expect("advance desired generation without changing power intent");
            let repo = OperationRepository::new(pool.clone());

            assert!(
                repo.complete_start_vm_succeeded(
                    &completion_input_with(&operation_id),
                    START_VM_ID,
                    Some(Generation::new(42)),
                )
                .await
                .expect("start completion"),
                "{case}: the still-winning active StartVm must terminalize"
            );
            assert_eq!(
                operation_status_from(&pool, &operation_id).await,
                "Succeeded",
                "{case}: the start operation must succeed"
            );
            assert_eq!(
                start_observed_row(&pool, START_VM_ID).await,
                Some((
                    42,
                    "Running".to_string(),
                    None,
                    None,
                    Some("Running".to_string()),
                    Some(START_NODE_ID.to_string())
                )),
                "{case}: a non-lifecycle generation bump must not suppress convergence, and the observed generation remains the start's truthful generation"
            );
            assert_eq!(
                operation_status_from(&pool, &newer_operation_id).await,
                newer_status,
                "{case}: completion must not rewrite the unrelated operation"
            );
            let desired: (i64, String, Option<String>) = sqlx::query_as(
                "SELECT desired_generation, desired_power_state, desired_status \
                 FROM vm_desired_state WHERE vm_id = ?",
            )
            .bind(START_VM_ID)
            .fetch_one(&pool)
            .await
            .expect("read desired state");
            assert_eq!(
                desired,
                (43, "Running".to_string(), None),
                "{case}: completion must not rewind the newer desired generation"
            );
        }
    }

    #[tokio::test]
    async fn start_completion_guard_is_noop_for_already_terminal_operation() {
        for terminal in ["Failed", "Succeeded"] {
            let pool = create_test_pool().await;
            let operation_id = format!("op-start-terminal-{terminal}");
            seed_start_case(&pool, &operation_id, 42, terminal).await;
            sqlx::query(
                "INSERT INTO vm_observed_state \
                 (vm_id, observed_generation, runtime_status, observed_power_state) \
                 VALUES ($1, 41, 'Stopped', 'Stopped')",
            )
            .bind(START_VM_ID)
            .execute(&pool)
            .await
            .expect("seed stale observation");
            let repo = OperationRepository::new(pool.clone());
            assert!(
                !repo
                    .complete_start_vm_succeeded(
                        &completion_input_with(&operation_id),
                        START_VM_ID,
                        Some(Generation::new(42)),
                    )
                    .await
                    .expect("guarded completion is a no-op"),
                "{terminal}: a terminal row must not be rewritten"
            );
            assert_eq!(
                start_observed_row(&pool, START_VM_ID).await,
                Some((
                    41,
                    "Stopped".to_string(),
                    None,
                    None,
                    Some("Stopped".to_string()),
                    None
                )),
                "{terminal}: losing the guard must not stamp observed state"
            );
            assert_eq!(operation_status_from(&pool, &operation_id).await, terminal);
        }
    }

    async fn operation_status_from(pool: &StorePool, operation_id: &str) -> String {
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = $1")
            .bind(operation_id)
            .fetch_one(pool)
            .await
            .expect("read operation status")
    }

    fn snapshot_delete_operation_input(
        operation_id: &str,
        idempotency_key: &str,
        desired_generation: u64,
    ) -> OperationCreateInput {
        OperationCreateInput {
            operation_id: OperationId::new(operation_id).expect("operation id"),
            idempotency_key: idempotency_key.to_string(),
            resource_kind: ResourceKind::Volume,
            resource_id: Some(ResourceId::new("vol-snapshot-g-replay").unwrap()),
            operation_type: "DeleteVolumeSnapshot".to_string(),
            status: OperationStatus::Pending,
            requested_by: Some("tester".into()),
            updated_by: None,
            desired_generation: Some(Generation::new(desired_generation)),
            observed_generation: None,
            correlation_id: Some("snap-1".into()),
            requested_unix_ms: 1_700_000_000_000,
        }
    }

    /// The lifecycle layer rejects a forged explicit replay G before probing or
    /// marker writes. The store must enforce the same identity at the journal
    /// boundary so a future caller cannot reintroduce the marker/operation
    /// split by reaching the specialized create path directly.
    #[tokio::test]
    async fn snapshot_delete_replay_rejects_mismatched_explicit_generation_in_store() {
        let pool = create_test_pool().await;
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) \
             VALUES ('node-snapshot-g', 'node-snapshot-g', 'node')",
        )
        .execute(&pool)
        .await
        .expect("seed node");
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) \
             VALUES ('vol-snapshot-g-replay', 'node-snapshot-g', 'vol', 1024)",
        )
        .execute(&pool)
        .await
        .expect("seed volume");
        sqlx::query(
            "INSERT INTO volume_desired_state (volume_id, desired_generation) \
             VALUES ('vol-snapshot-g-replay', 1)",
        )
        .execute(&pool)
        .await
        .expect("seed generation");
        let repo = OperationRepository::new(pool.clone());
        let volume_id = ResourceId::new("vol-snapshot-g-replay").unwrap();
        let key = "request:op-snapshot-g-replay";

        let created = repo
            .create_or_get_for_delete_volume_snapshot(
                &snapshot_delete_operation_input("op-snapshot-g-replay", key, 5),
                "node-snapshot-g",
                &volume_id,
                Generation::new(1),
            )
            .await
            .expect("initial explicit-G snapshot delete");
        assert!(created.created);

        for forged_generation in [4, 6] {
            let result = repo
                .create_or_get_for_delete_volume_snapshot(
                    &snapshot_delete_operation_input(
                        "op-snapshot-g-forged",
                        key,
                        forged_generation,
                    ),
                    "node-snapshot-g",
                    &volume_id,
                    Generation::new(1),
                )
                .await;
            let error = match result {
                Ok(_) => panic!("a replay with a different explicit G must conflict"),
                Err(error) => error,
            };
            assert!(
                matches!(error, StoreError::Conflict { ref reason, .. }
                    if reason.contains("desired_generation")),
                "unexpected replay error for G={forged_generation}: {error:?}"
            );
        }

        let replay = repo
            .create_or_get_for_delete_volume_snapshot(
                &snapshot_delete_operation_input("op-snapshot-g-second", key, 5),
                "node-snapshot-g",
                &volume_id,
                Generation::new(1),
            )
            .await
            .expect("the original explicit G remains an idempotent replay");
        assert!(!replay.created);
        assert_eq!(replay.operation_id.as_str(), "op-snapshot-g-replay");

        let row: (String, Option<i64>, Option<i64>, String) = sqlx::query_as(
            "SELECT operation_id, desired_generation, expected_generation, status \
             FROM operations WHERE idempotency_key = ?",
        )
        .bind(key)
        .fetch_one(&pool)
        .await
        .expect("read journaled operation");
        assert_eq!(
            row,
            (
                "op-snapshot-g-replay".to_string(),
                Some(5),
                Some(1),
                "Pending".to_string()
            )
        );
        let operation_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .expect("count operations");
        assert_eq!(operation_count, 1);
    }

    async fn seed_snapshot_delete_natural_key_case(
        pool: &StorePool,
        volume_id: &str,
        node_id: &str,
    ) {
        sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ($1, $1, 'node')")
            .bind(node_id)
            .execute(pool)
            .await
            .expect("seed node");
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) \
             VALUES ($1, $2, 'vol', 1024)",
        )
        .bind(volume_id)
        .bind(node_id)
        .execute(pool)
        .await
        .expect("seed volume");
        sqlx::query(
            "INSERT INTO volume_desired_state (volume_id, desired_generation) \
             VALUES ($1, 1)",
        )
        .bind(volume_id)
        .execute(pool)
        .await
        .expect("seed generation");
    }

    fn auto_snapshot_delete_input(
        operation_id: &str,
        volume_id: &str,
        snapshot_name: &str,
    ) -> AutoOperationCreateInput {
        AutoOperationCreateInput {
            operation_id: OperationId::new(operation_id).expect("operation id"),
            resource_kind: ResourceKind::Volume,
            resource_id: Some(ResourceId::new(volume_id).expect("volume id")),
            operation_type: "DeleteVolumeSnapshot".to_string(),
            status: OperationStatus::Pending,
            requested_by: Some("tester".into()),
            updated_by: None,
            observed_generation: None,
            correlation_id: Some(snapshot_name.to_string()),
            requested_unix_ms: 1_700_000_000_000,
        }
    }

    #[tokio::test]
    async fn auto_snapshot_delete_duplicate_natural_key_converges_without_second_row() {
        let pool = create_test_pool().await;
        seed_snapshot_delete_natural_key_case(&pool, "vol-natural-auto", "node-natural-auto").await;
        let repo = OperationRepository::new(pool.clone());
        let volume_id = ResourceId::new("vol-natural-auto").unwrap();
        let key = || {
            AutoOperationKey::PerGeneration(Box::new(|generation| {
                format!(
                    "DeleteVolumeSnapshot:node-natural-auto:vol-natural-auto:{generation}:snapshot_name=snap-1"
                )
            }))
        };

        let (first_receipt, first_generation) = repo
            .create_or_get_auto_generation_for_delete_volume_snapshot(
                &auto_snapshot_delete_input(
                    "DeleteVolumeSnapshot-first",
                    "vol-natural-auto",
                    "snap-1",
                ),
                key(),
                "node-natural-auto",
                &volume_id,
                Generation::new(1),
            )
            .await
            .expect("first auto snapshot delete");
        assert!(first_receipt.created);

        let (second_receipt, second_generation) = repo
            .create_or_get_auto_generation_for_delete_volume_snapshot(
                &auto_snapshot_delete_input(
                    "DeleteVolumeSnapshot-second",
                    "vol-natural-auto",
                    "snap-1",
                ),
                key(),
                "node-natural-auto",
                &volume_id,
                Generation::new(1),
            )
            .await
            .expect("concurrent natural-key replay converges");
        assert!(!second_receipt.created);
        assert_eq!(second_receipt.operation_id, first_receipt.operation_id);
        assert_eq!(second_generation, first_generation);

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .expect("count operations");
        assert_eq!(count, 1, "duplicate natural accepts must journal one row");

        let replay = repo
            .find_snapshot_delete_replay_by_operation_id(&first_receipt.operation_id)
            .await
            .expect("read replay by operation id")
            .expect("journaled replay row");
        assert_eq!(replay.expected_generation, Some(Generation::new(1)));
        assert_eq!(replay.desired_generation, Some(first_generation));
        assert_eq!(replay.correlation_id.as_deref(), Some("snap-1"));
    }

    #[tokio::test]
    async fn explicit_snapshot_delete_duplicate_natural_key_converges_or_conflicts_on_generation() {
        let pool = create_test_pool().await;
        seed_snapshot_delete_natural_key_case(&pool, "vol-snapshot-g-replay", "node-snapshot-g")
            .await;
        let repo = OperationRepository::new(pool.clone());
        let volume_id = ResourceId::new("vol-snapshot-g-replay").unwrap();

        let first = repo
            .create_or_get_for_delete_volume_snapshot(
                &snapshot_delete_operation_input("op-natural-first", "request:op-natural-first", 5),
                "node-snapshot-g",
                &volume_id,
                Generation::new(1),
            )
            .await
            .expect("initial explicit snapshot delete");
        assert!(first.created);

        let converged = repo
            .create_or_get_for_delete_volume_snapshot(
                &snapshot_delete_operation_input(
                    "op-natural-second",
                    "request:op-natural-second",
                    5,
                ),
                "node-snapshot-g",
                &volume_id,
                Generation::new(1),
            )
            .await
            .expect("different explicit key with same natural identity converges");
        assert!(!converged.created);
        assert_eq!(converged.operation_id.as_str(), "op-natural-first");

        let conflict = match repo
            .create_or_get_for_delete_volume_snapshot(
                &snapshot_delete_operation_input(
                    "op-natural-forged-g",
                    "request:op-natural-forged-g",
                    6,
                ),
                "node-snapshot-g",
                &volume_id,
                Generation::new(1),
            )
            .await
        {
            Ok(_) => panic!("different requested dispatch generation must conflict"),
            Err(error) => error,
        };
        assert!(
            matches!(conflict, StoreError::Conflict { ref reason, .. }
                if reason.contains("desired_generation")),
            "unexpected conflict: {conflict:?}"
        );

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .expect("count operations");
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn snapshot_delete_natural_key_duplicate_journal_rows_fail_closed() {
        let pool = create_test_pool().await;
        seed_snapshot_delete_natural_key_case(
            &pool,
            "vol-natural-ambiguous",
            "node-natural-ambiguous",
        )
        .await;
        for (operation_id, idempotency_key, requested_at) in [
            ("op-ambiguous-a", "key-ambiguous-a", 1_700_000_000_000_i64),
            ("op-ambiguous-b", "key-ambiguous-b", 1_700_000_000_001_i64),
        ] {
            sqlx::query(
                r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_by, desired_generation,
                    expected_generation, correlation_id, dispatch_node_id,
                    requested_at, updated_at)
                   VALUES ($1, $2, 'volume', 'vol-natural-ambiguous',
                           'DeleteVolumeSnapshot', 'Pending', 'tester', 5,
                           1, 'snap-1', 'node-natural-ambiguous',
                           strftime('%Y-%m-%dT%H:%M:%SZ', $3 / 1000.0, 'unixepoch'),
                           strftime('%Y-%m-%dT%H:%M:%SZ', $3 / 1000.0, 'unixepoch'))"#,
            )
            .bind(operation_id)
            .bind(idempotency_key)
            .bind(requested_at)
            .execute(&pool)
            .await
            .expect("seed duplicate journal row");
        }

        let repo = OperationRepository::new(pool.clone());
        let volume_id = ResourceId::new("vol-natural-ambiguous").unwrap();
        let mut input =
            snapshot_delete_operation_input("op-ambiguous-third", "request:op-ambiguous-third", 5);
        input.resource_id = Some(volume_id.clone());
        let conflict = match repo
            .create_or_get_for_delete_volume_snapshot(
                &input,
                "node-natural-ambiguous",
                &volume_id,
                Generation::new(1),
            )
            .await
        {
            Ok(receipt) => panic!(
                "duplicate natural-key rows must conflict, got operation {}",
                receipt.operation_id
            ),
            Err(error) => error,
        };
        assert!(
            matches!(conflict, StoreError::Conflict { ref reason, .. }
                if reason.contains("multiple DeleteVolumeSnapshot")),
            "duplicate natural-key rows must fail closed: {conflict:?}"
        );
    }

    fn snapshot_restore_operation_input(
        operation_id: &str,
        idempotency_key: &str,
        desired_generation: u64,
        volume_id: &str,
        snapshot_name: &str,
    ) -> OperationCreateInput {
        OperationCreateInput {
            operation_id: OperationId::new(operation_id).expect("operation id"),
            idempotency_key: idempotency_key.to_string(),
            resource_kind: ResourceKind::Volume,
            resource_id: Some(ResourceId::new(volume_id).unwrap()),
            operation_type: "RestoreVolume".to_string(),
            status: OperationStatus::Pending,
            requested_by: Some("tester".into()),
            updated_by: None,
            desired_generation: Some(Generation::new(desired_generation)),
            observed_generation: None,
            correlation_id: Some(snapshot_name.into()),
            requested_unix_ms: 1_700_000_000_000,
        }
    }

    fn auto_snapshot_restore_input(
        operation_id: &str,
        volume_id: &str,
        snapshot_name: &str,
    ) -> AutoOperationCreateInput {
        AutoOperationCreateInput {
            operation_id: OperationId::new(operation_id).expect("operation id"),
            resource_kind: ResourceKind::Volume,
            resource_id: Some(ResourceId::new(volume_id).expect("volume id")),
            operation_type: "RestoreVolume".to_string(),
            status: OperationStatus::Pending,
            requested_by: Some("tester".into()),
            updated_by: None,
            observed_generation: None,
            correlation_id: Some(snapshot_name.to_string()),
            requested_unix_ms: 1_700_000_000_000,
        }
    }

    #[tokio::test]
    async fn restore_volume_replay_rejects_mismatched_explicit_generation_in_store() {
        let pool = create_test_pool().await;
        seed_snapshot_delete_natural_key_case(&pool, "vol-restore-g", "node-restore-g").await;
        let repo = OperationRepository::new(pool.clone());
        let volume_id = ResourceId::new("vol-restore-g").unwrap();
        let key = "request:op-restore-g";

        let created = repo
            .create_or_get_for_restore_volume(
                &snapshot_restore_operation_input(
                    "op-restore-g",
                    key,
                    5,
                    "vol-restore-g",
                    "snap-1",
                ),
                "node-restore-g",
                &volume_id,
                Generation::new(1),
            )
            .await
            .expect("initial explicit-G restore");
        assert!(created.created);

        for forged_generation in [4, 6] {
            let result = repo
                .create_or_get_for_restore_volume(
                    &snapshot_restore_operation_input(
                        "op-restore-g-forged",
                        key,
                        forged_generation,
                        "vol-restore-g",
                        "snap-1",
                    ),
                    "node-restore-g",
                    &volume_id,
                    Generation::new(1),
                )
                .await;
            let error = match result {
                Ok(_) => panic!("a replay with a different explicit G must conflict"),
                Err(error) => error,
            };
            assert!(
                matches!(error, StoreError::Conflict { ref reason, .. }
                    if reason.contains("desired_generation")),
                "unexpected replay error for G={forged_generation}: {error:?}"
            );
        }

        let replay = repo
            .create_or_get_for_restore_volume(
                &snapshot_restore_operation_input(
                    "op-restore-g-second",
                    key,
                    5,
                    "vol-restore-g",
                    "snap-1",
                ),
                "node-restore-g",
                &volume_id,
                Generation::new(1),
            )
            .await
            .expect("the original explicit G remains an idempotent replay");
        assert!(!replay.created);
        assert_eq!(replay.operation_id.as_str(), "op-restore-g");

        let row: (String, Option<i64>, Option<i64>, String) = sqlx::query_as(
            "SELECT operation_id, desired_generation, expected_generation, status \
             FROM operations WHERE idempotency_key = ?",
        )
        .bind(key)
        .fetch_one(&pool)
        .await
        .expect("read journaled operation");
        assert_eq!(
            row,
            (
                "op-restore-g".to_string(),
                Some(5),
                Some(1),
                "Pending".to_string()
            )
        );
        let operation_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .expect("count operations");
        assert_eq!(operation_count, 1);
    }

    #[tokio::test]
    async fn auto_restore_duplicate_natural_key_converges_without_second_row() {
        let pool = create_test_pool().await;
        seed_snapshot_delete_natural_key_case(&pool, "vol-restore-auto", "node-restore-auto").await;
        let repo = OperationRepository::new(pool.clone());
        let volume_id = ResourceId::new("vol-restore-auto").unwrap();
        let key = || {
            AutoOperationKey::PerGeneration(Box::new(|generation| {
                format!(
                    "RestoreVolume:node-restore-auto:vol-restore-auto:{generation}:snapshot_name=snap-1"
                )
            }))
        };

        let (first_receipt, first_generation) = repo
            .create_or_get_auto_generation_for_restore_volume(
                &auto_snapshot_restore_input("RestoreVolume-first", "vol-restore-auto", "snap-1"),
                key(),
                "node-restore-auto",
                &volume_id,
                Generation::new(1),
            )
            .await
            .expect("first auto restore");
        assert!(first_receipt.created);

        let (second_receipt, second_generation) = repo
            .create_or_get_auto_generation_for_restore_volume(
                &auto_snapshot_restore_input("RestoreVolume-second", "vol-restore-auto", "snap-1"),
                key(),
                "node-restore-auto",
                &volume_id,
                Generation::new(1),
            )
            .await
            .expect("concurrent natural-key replay converges");
        assert!(!second_receipt.created);
        assert_eq!(second_receipt.operation_id, first_receipt.operation_id);
        assert_eq!(second_generation, first_generation);

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .expect("count operations");
        assert_eq!(count, 1, "duplicate natural accepts must journal one row");

        let replay = repo
            .find_restore_volume_replay_by_operation_id(&first_receipt.operation_id)
            .await
            .expect("read restore replay by operation id")
            .expect("journaled restore replay row");
        assert_eq!(replay.expected_generation, Some(Generation::new(1)));
        assert_eq!(replay.desired_generation, Some(first_generation));
        assert_eq!(replay.correlation_id.as_deref(), Some("snap-1"));

        let by_observation = repo
            .find_restore_volume_replays_by_observation(&volume_id, "snap-1", Generation::new(1))
            .await
            .expect("lookup restore observations");
        assert_eq!(by_observation, vec![replay]);

        let by_key = repo
            .find_restore_volume_replay_by_key(&format!("request:{}", first_receipt.operation_id))
            .await;
        // The key was per-generation, not request:<id>; just assert the lookup
        // is well-formed and returns None rather than a foreign row.
        assert!(by_key.expect("lookup missing key").is_none());
    }

    #[tokio::test]
    async fn explicit_restore_duplicate_natural_key_converges_or_conflicts_on_generation() {
        let pool = create_test_pool().await;
        seed_snapshot_delete_natural_key_case(&pool, "vol-restore-explicit", "node-restore-exp")
            .await;
        let repo = OperationRepository::new(pool.clone());
        let volume_id = ResourceId::new("vol-restore-explicit").unwrap();

        let first = repo
            .create_or_get_for_restore_volume(
                &snapshot_restore_operation_input(
                    "op-restore-natural-first",
                    "request:op-restore-natural-first",
                    5,
                    "vol-restore-explicit",
                    "snap-1",
                ),
                "node-restore-exp",
                &volume_id,
                Generation::new(1),
            )
            .await
            .expect("initial explicit restore");
        assert!(first.created);

        let converged = repo
            .create_or_get_for_restore_volume(
                &snapshot_restore_operation_input(
                    "op-restore-natural-second",
                    "request:op-restore-natural-second",
                    5,
                    "vol-restore-explicit",
                    "snap-1",
                ),
                "node-restore-exp",
                &volume_id,
                Generation::new(1),
            )
            .await
            .expect("different explicit key with same natural identity converges");
        assert!(!converged.created);
        assert_eq!(converged.operation_id.as_str(), "op-restore-natural-first");

        let conflict = match repo
            .create_or_get_for_restore_volume(
                &snapshot_restore_operation_input(
                    "op-restore-natural-forged-g",
                    "request:op-restore-natural-forged-g",
                    6,
                    "vol-restore-explicit",
                    "snap-1",
                ),
                "node-restore-exp",
                &volume_id,
                Generation::new(1),
            )
            .await
        {
            Ok(_) => panic!("different requested dispatch generation must conflict"),
            Err(error) => error,
        };
        assert!(
            matches!(conflict, StoreError::Conflict { ref reason, .. }
                if reason.contains("desired_generation")),
            "unexpected conflict: {conflict:?}"
        );

        // A stale expected_generation conflicts inside the transaction too.
        let stale = repo
            .create_or_get_for_restore_volume(
                &snapshot_restore_operation_input(
                    "op-restore-stale",
                    "request:op-restore-stale",
                    5,
                    "vol-restore-explicit",
                    "snap-1",
                ),
                "node-restore-exp",
                &volume_id,
                Generation::new(2),
            )
            .await;
        match stale {
            Err(StoreError::Conflict { ref reason, .. })
                if reason.contains("expected_generation") => {}
            Err(error) => panic!("stale expected_generation must conflict: {error:?}"),
            Ok(_) => panic!("stale expected_generation must conflict"),
        }
        assert!(matches!(
            repo.create_or_get_auto_generation_for_restore_volume(
                &auto_snapshot_restore_input("op-restore-zero", "vol-restore-explicit", "snap-1",),
                AutoOperationKey::Fixed("request:op-restore-zero".into()),
                "node-restore-exp",
                &volume_id,
                Generation::new(0),
            )
            .await,
            Err(StoreError::Conflict { .. })
        ));

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .expect("count operations");
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn restore_natural_key_duplicate_journal_rows_fail_closed() {
        let pool = create_test_pool().await;
        seed_snapshot_delete_natural_key_case(
            &pool,
            "vol-restore-ambiguous",
            "node-restore-ambiguous",
        )
        .await;
        for (operation_id, idempotency_key, requested_at) in [
            (
                "op-restore-ambiguous-a",
                "key-restore-a",
                1_700_000_000_000_i64,
            ),
            (
                "op-restore-ambiguous-b",
                "key-restore-b",
                1_700_000_000_001_i64,
            ),
        ] {
            sqlx::query(
                r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_by, desired_generation,
                    expected_generation, correlation_id, dispatch_node_id,
                    requested_at, updated_at)
                   VALUES ($1, $2, 'volume', 'vol-restore-ambiguous',
                           'RestoreVolume', 'Pending', 'tester', 5,
                           1, 'snap-1', 'node-restore-ambiguous',
                           strftime('%Y-%m-%dT%H:%M:%SZ', $3 / 1000.0, 'unixepoch'),
                           strftime('%Y-%m-%dT%H:%M:%SZ', $3 / 1000.0, 'unixepoch'))"#,
            )
            .bind(operation_id)
            .bind(idempotency_key)
            .bind(requested_at)
            .execute(&pool)
            .await
            .expect("seed duplicate restore journal row");
        }

        let repo = OperationRepository::new(pool.clone());
        let volume_id = ResourceId::new("vol-restore-ambiguous").unwrap();
        let input = snapshot_restore_operation_input(
            "op-restore-ambiguous-third",
            "request:op-restore-ambiguous-third",
            5,
            "vol-restore-ambiguous",
            "snap-1",
        );
        let conflict = match repo
            .create_or_get_for_restore_volume(
                &input,
                "node-restore-ambiguous",
                &volume_id,
                Generation::new(1),
            )
            .await
        {
            Ok(receipt) => panic!(
                "duplicate natural-key rows must conflict, got operation {}",
                receipt.operation_id
            ),
            Err(error) => error,
        };
        assert!(
            matches!(conflict, StoreError::Conflict { ref reason, .. }
                if reason.contains("multiple RestoreVolume")),
            "duplicate natural-key rows must fail closed: {conflict:?}"
        );
    }

    async fn seed_restore_snapshot_natural_key_case(pool: &StorePool, vm_id: &str, node_id: &str) {
        sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ($1, $1, 'node')")
            .bind(node_id)
            .execute(pool)
            .await
            .expect("seed node");
        sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES ($1, $2, 'vm')")
            .bind(vm_id)
            .bind(node_id)
            .execute(pool)
            .await
            .expect("seed vm");
        sqlx::query(
            "INSERT INTO vm_desired_state (vm_id, desired_generation, desired_power_state) \
             VALUES ($1, 1, 'Stopped')",
        )
        .bind(vm_id)
        .execute(pool)
        .await
        .expect("seed vm generation");
    }

    fn restore_snapshot_operation_input(
        operation_id: &str,
        idempotency_key: &str,
        desired_generation: u64,
        vm_id: &str,
        source: &str,
    ) -> OperationCreateInput {
        OperationCreateInput {
            operation_id: OperationId::new(operation_id).expect("operation id"),
            idempotency_key: idempotency_key.to_string(),
            resource_kind: ResourceKind::Vm,
            resource_id: Some(ResourceId::new(vm_id).unwrap()),
            operation_type: "RestoreSnapshot".to_string(),
            status: OperationStatus::Pending,
            requested_by: Some("tester".into()),
            updated_by: None,
            desired_generation: Some(Generation::new(desired_generation)),
            observed_generation: None,
            correlation_id: Some(source.into()),
            requested_unix_ms: 1_700_000_000_000,
        }
    }

    fn auto_restore_snapshot_input(
        operation_id: &str,
        vm_id: &str,
        source: &str,
    ) -> AutoOperationCreateInput {
        AutoOperationCreateInput {
            operation_id: OperationId::new(operation_id).expect("operation id"),
            resource_kind: ResourceKind::Vm,
            resource_id: Some(ResourceId::new(vm_id).expect("vm id")),
            operation_type: "RestoreSnapshot".to_string(),
            status: OperationStatus::Pending,
            requested_by: Some("tester".into()),
            updated_by: None,
            observed_generation: None,
            correlation_id: Some(source.to_string()),
            requested_unix_ms: 1_700_000_000_000,
        }
    }

    #[tokio::test]
    async fn restore_snapshot_replay_rejects_mismatched_explicit_generation_in_store() {
        let pool = create_test_pool().await;
        seed_restore_snapshot_natural_key_case(&pool, "vm-restore-g", "node-restore-g").await;
        let repo = OperationRepository::new(pool.clone());
        let vm_id = ResourceId::new("vm-restore-g").unwrap();
        let key = "request:op-restore-snap-g";

        let created = repo
            .create_or_get_for_restore_snapshot(
                &restore_snapshot_operation_input(
                    "op-restore-snap-g",
                    key,
                    5,
                    "vm-restore-g",
                    "snap-source",
                ),
                "node-restore-g",
                &vm_id,
                Generation::new(1),
            )
            .await
            .expect("initial explicit-G restore snapshot");
        assert!(created.created);

        for forged_generation in [4, 6] {
            let result = repo
                .create_or_get_for_restore_snapshot(
                    &restore_snapshot_operation_input(
                        "op-restore-snap-g-forged",
                        key,
                        forged_generation,
                        "vm-restore-g",
                        "snap-source",
                    ),
                    "node-restore-g",
                    &vm_id,
                    Generation::new(1),
                )
                .await;
            let error = match result {
                Ok(_) => panic!("a replay with a different explicit G must conflict"),
                Err(error) => error,
            };
            assert!(
                matches!(error, StoreError::Conflict { ref reason, .. }
                    if reason.contains("desired_generation")),
                "unexpected replay error for G={forged_generation}: {error:?}"
            );
        }

        let replay = repo
            .create_or_get_for_restore_snapshot(
                &restore_snapshot_operation_input(
                    "op-restore-snap-g-second",
                    key,
                    5,
                    "vm-restore-g",
                    "snap-source",
                ),
                "node-restore-g",
                &vm_id,
                Generation::new(1),
            )
            .await
            .expect("the original explicit G remains an idempotent replay");
        assert!(!replay.created);
        assert_eq!(replay.operation_id.as_str(), "op-restore-snap-g");

        let row: (String, Option<i64>, Option<i64>, String) = sqlx::query_as(
            "SELECT operation_id, desired_generation, expected_generation, status \
             FROM operations WHERE idempotency_key = ?",
        )
        .bind(key)
        .fetch_one(&pool)
        .await
        .expect("read journaled operation");
        assert_eq!(
            row,
            (
                "op-restore-snap-g".to_string(),
                Some(5),
                Some(1),
                "Pending".to_string()
            )
        );
        let operation_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .expect("count operations");
        assert_eq!(operation_count, 1);
    }

    #[tokio::test]
    async fn auto_restore_snapshot_duplicate_natural_key_converges_without_second_row() {
        let pool = create_test_pool().await;
        seed_restore_snapshot_natural_key_case(&pool, "vm-restore-auto", "node-restore-auto").await;
        let repo = OperationRepository::new(pool.clone());
        let vm_id = ResourceId::new("vm-restore-auto").unwrap();
        let key = || {
            AutoOperationKey::PerGeneration(Box::new(|generation| {
                format!(
                    "RestoreSnapshot:node-restore-auto:vm-restore-auto:{generation}:source=snap-source"
                )
            }))
        };

        let (first_receipt, first_generation) = repo
            .create_or_get_auto_generation_for_restore_snapshot(
                &auto_restore_snapshot_input(
                    "RestoreSnapshot-first",
                    "vm-restore-auto",
                    "source=snap-source",
                ),
                key(),
                "node-restore-auto",
                &vm_id,
                Generation::new(1),
            )
            .await
            .expect("first auto restore snapshot");
        assert!(first_receipt.created);

        let (second_receipt, second_generation) = repo
            .create_or_get_auto_generation_for_restore_snapshot(
                &auto_restore_snapshot_input(
                    "RestoreSnapshot-second",
                    "vm-restore-auto",
                    "source=snap-source",
                ),
                key(),
                "node-restore-auto",
                &vm_id,
                Generation::new(1),
            )
            .await
            .expect("concurrent natural-key replay converges");
        assert!(!second_receipt.created);
        assert_eq!(second_receipt.operation_id, first_receipt.operation_id);
        assert_eq!(second_generation, first_generation);

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .expect("count operations");
        assert_eq!(count, 1, "duplicate natural accepts must journal one row");

        let replay = repo
            .find_restore_snapshot_replay_by_operation_id(&first_receipt.operation_id)
            .await
            .expect("read restore snapshot replay by operation id")
            .expect("journaled restore snapshot replay row");
        assert_eq!(replay.expected_generation, Some(Generation::new(1)));
        assert_eq!(replay.desired_generation, Some(first_generation));
        assert_eq!(replay.correlation_id.as_deref(), Some("source=snap-source"));

        let by_observation = repo
            .find_restore_snapshot_replays_by_observation(&vm_id, "snap-source", Generation::new(1))
            .await
            .expect("lookup restore snapshot observations");
        assert_eq!(by_observation, vec![replay]);

        let by_key = repo
            .find_restore_snapshot_replay_by_key(&format!("request:{}", first_receipt.operation_id))
            .await;
        assert!(by_key.expect("lookup missing key").is_none());
    }

    #[tokio::test]
    async fn explicit_restore_snapshot_duplicate_natural_key_converges_or_conflicts_on_generation()
    {
        let pool = create_test_pool().await;
        seed_restore_snapshot_natural_key_case(&pool, "vm-restore-explicit", "node-restore-exp")
            .await;
        let repo = OperationRepository::new(pool.clone());
        let vm_id = ResourceId::new("vm-restore-explicit").unwrap();

        let first = repo
            .create_or_get_for_restore_snapshot(
                &restore_snapshot_operation_input(
                    "op-restore-snap-natural-first",
                    "request:op-restore-snap-natural-first",
                    5,
                    "vm-restore-explicit",
                    "snap-source",
                ),
                "node-restore-exp",
                &vm_id,
                Generation::new(1),
            )
            .await
            .expect("initial explicit restore snapshot");
        assert!(first.created);

        let converged = repo
            .create_or_get_for_restore_snapshot(
                &restore_snapshot_operation_input(
                    "op-restore-snap-natural-second",
                    "request:op-restore-snap-natural-second",
                    5,
                    "vm-restore-explicit",
                    "source=snap-source",
                ),
                "node-restore-exp",
                &vm_id,
                Generation::new(1),
            )
            .await
            .expect("different explicit key with same natural identity converges");
        assert!(!converged.created);
        assert_eq!(
            converged.operation_id.as_str(),
            "op-restore-snap-natural-first"
        );

        let conflict = match repo
            .create_or_get_for_restore_snapshot(
                &restore_snapshot_operation_input(
                    "op-restore-snap-natural-forged-g",
                    "request:op-restore-snap-natural-forged-g",
                    6,
                    "vm-restore-explicit",
                    "snap-source",
                ),
                "node-restore-exp",
                &vm_id,
                Generation::new(1),
            )
            .await
        {
            Ok(_) => panic!("different requested dispatch generation must conflict"),
            Err(error) => error,
        };
        assert!(
            matches!(conflict, StoreError::Conflict { ref reason, .. }
                if reason.contains("desired_generation")),
            "unexpected conflict: {conflict:?}"
        );

        // A stale expected_generation conflicts inside the transaction too.
        let stale = repo
            .create_or_get_for_restore_snapshot(
                &restore_snapshot_operation_input(
                    "op-restore-snap-stale",
                    "request:op-restore-snap-stale",
                    5,
                    "vm-restore-explicit",
                    "snap-source",
                ),
                "node-restore-exp",
                &vm_id,
                Generation::new(2),
            )
            .await;
        match stale {
            Err(StoreError::Conflict { ref reason, .. })
                if reason.contains("expected_generation") => {}
            Err(error) => panic!("stale expected_generation must conflict: {error:?}"),
            Ok(_) => panic!("stale expected_generation must conflict"),
        }
        assert!(matches!(
            repo.create_or_get_auto_generation_for_restore_snapshot(
                &auto_restore_snapshot_input(
                    "op-restore-snap-zero",
                    "vm-restore-explicit",
                    "snap-source",
                ),
                AutoOperationKey::Fixed("request:op-restore-snap-zero".into()),
                "node-restore-exp",
                &vm_id,
                Generation::new(0),
            )
            .await,
            Err(StoreError::Conflict { .. })
        ));

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .expect("count operations");
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn restore_snapshot_encoded_options_match_by_observation_and_reject_changes() {
        use chv_common::restore_options::{
            encode_restore_correlation, MemoryRestoreMode, RestoreOptions,
        };

        let pool = create_test_pool().await;
        seed_restore_snapshot_natural_key_case(&pool, "vm-restore-opts", "node-restore-opts").await;
        let repo = OperationRepository::new(pool.clone());
        let vm_id = ResourceId::new("vm-restore-opts").unwrap();
        let options = RestoreOptions {
            prefault: Some(false),
            memory_restore_mode: Some(MemoryRestoreMode::OnDemand),
        };
        let encoded = encode_restore_correlation("snap-source", options);
        let first = repo
            .create_or_get_for_restore_snapshot(
                &restore_snapshot_operation_input(
                    "op-restore-opts",
                    "request:op-restore-opts",
                    5,
                    "vm-restore-opts",
                    &encoded,
                ),
                "node-restore-opts",
                &vm_id,
                Generation::new(1),
            )
            .await
            .expect("initial restore with encoded options");
        assert!(first.created);

        let by_observation = repo
            .find_restore_snapshot_replays_by_observation(&vm_id, "snap-source", Generation::new(1))
            .await
            .expect("encoded options row must be observable by its source suffix");
        assert_eq!(by_observation.len(), 1);
        assert_eq!(
            by_observation[0].correlation_id.as_deref(),
            Some(encoded.as_str())
        );

        let same = repo
            .create_or_get_for_restore_snapshot(
                &restore_snapshot_operation_input(
                    "op-restore-opts-replay",
                    "request:op-restore-opts-replay",
                    5,
                    "vm-restore-opts",
                    &encoded,
                ),
                "node-restore-opts",
                &vm_id,
                Generation::new(1),
            )
            .await
            .expect("identical explicit options replay converges");
        assert!(!same.created);
        assert_eq!(same.operation_id.as_str(), "op-restore-opts");

        let changed_options = RestoreOptions {
            prefault: Some(true),
            memory_restore_mode: Some(MemoryRestoreMode::Copy),
        };
        let changed = encode_restore_correlation("snap-source", changed_options);
        let conflict = match repo
            .create_or_get_for_restore_snapshot(
                &restore_snapshot_operation_input(
                    "op-restore-opts-changed",
                    "request:op-restore-opts-changed",
                    5,
                    "vm-restore-opts",
                    &changed,
                ),
                "node-restore-opts",
                &vm_id,
                Generation::new(1),
            )
            .await
        {
            Ok(_) => panic!("changed restore options must conflict"),
            Err(error) => error,
        };
        assert!(
            matches!(conflict, StoreError::Conflict { ref reason, .. }
                if reason.contains("restore options")),
            "unexpected changed-options conflict: {conflict:?}"
        );

        sqlx::query("UPDATE operations SET correlation_id = ? WHERE operation_id = ?")
            .bind("restore_options_v1=garbage;source=snap-source")
            .bind("op-restore-opts")
            .execute(&pool)
            .await
            .expect("corrupt encoded correlation");
        let malformed_observation = repo
            .find_restore_snapshot_replays_by_observation(&vm_id, "snap-source", Generation::new(1))
            .await;
        assert!(
            matches!(malformed_observation, Err(StoreError::Conflict { .. })),
            "malformed encoded observation must fail closed: {malformed_observation:?}"
        );
        let malformed_replay = repo
            .create_or_get_for_restore_snapshot(
                &restore_snapshot_operation_input(
                    "op-restore-opts-malformed",
                    "request:op-restore-opts-malformed",
                    5,
                    "vm-restore-opts",
                    "snap-source",
                ),
                "node-restore-opts",
                &vm_id,
                Generation::new(1),
            )
            .await;
        assert!(
            matches!(malformed_replay, Err(StoreError::Conflict { ref reason, .. })
                if reason.contains("malformed RestoreSnapshot correlation payload")),
            "malformed encoded replay must fail closed: {malformed_replay:?}"
        );
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .expect("count operations");
        assert_eq!(
            count, 1,
            "no option change or malformed row may add operations"
        );
    }

    #[tokio::test]
    async fn restore_snapshot_fresh_accept_rechecks_stopped_gate_inside_transaction() {
        let pool = create_test_pool().await;
        seed_restore_snapshot_natural_key_case(&pool, "vm-restore-gate", "node-restore-gate").await;
        let repo = OperationRepository::new(pool.clone());
        let vm_id = ResourceId::new("vm-restore-gate").unwrap();

        // Desired state still Running: the store transaction must refuse a
        // fresh insert even if the lifecycle pre-check raced past it.
        sqlx::query("UPDATE vm_desired_state SET desired_power_state = 'Running' WHERE vm_id = $1")
            .bind("vm-restore-gate")
            .execute(&pool)
            .await
            .expect("mark VM desired running");
        let error = match repo
            .create_or_get_for_restore_snapshot(
                &restore_snapshot_operation_input(
                    "op-restore-gate-desired-live",
                    "request:op-restore-gate-desired-live",
                    5,
                    "vm-restore-gate",
                    "snap-source",
                ),
                "node-restore-gate",
                &vm_id,
                Generation::new(1),
            )
            .await
        {
            Ok(receipt) => panic!(
                "fresh restore accept must refuse desired Running, got {}",
                receipt.operation_id
            ),
            Err(error) => error,
        };
        assert!(
            matches!(error, StoreError::Conflict { ref reason, .. }
                if reason.contains("stopped") && reason.contains("desired_power_state")),
            "desired-running refusal must name the stopped gate: {error:?}"
        );

        // Desired stopped but observed still Running (an asynchronous
        // observation arriving after admission read it as stopped): refuse.
        sqlx::query("UPDATE vm_desired_state SET desired_power_state = 'Stopped' WHERE vm_id = $1")
            .bind("vm-restore-gate")
            .execute(&pool)
            .await
            .expect("mark VM desired stopped");
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, health_status, last_error) \
             VALUES ('vm-restore-gate', 1, 'Running', 'Healthy', NULL)",
        )
        .execute(&pool)
        .await
        .expect("seed live observed state");
        let error = match repo
            .create_or_get_auto_generation_for_restore_snapshot(
                &auto_restore_snapshot_input(
                    "op-restore-gate-auto-live",
                    "vm-restore-gate",
                    "snap-source",
                ),
                AutoOperationKey::Fixed("request:op-restore-gate-auto-live".into()),
                "node-restore-gate",
                &vm_id,
                Generation::new(1),
            )
            .await
        {
            Ok((receipt, _)) => panic!(
                "fresh auto restore accept must refuse observed Running, got {}",
                receipt.operation_id
            ),
            Err(error) => error,
        };
        assert!(
            matches!(error, StoreError::Conflict { ref reason, .. }
                if reason.contains("stopped") && reason.contains("runtime_status")),
            "observed-running refusal must name the stopped gate: {error:?}"
        );
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .expect("count refused operations");
        assert_eq!(count, 0, "refused accepts must journal nothing");

        // Stopped/Created desired and absent/stopped observed still accept.
        sqlx::query("UPDATE vm_observed_state SET runtime_status = 'Stopped' WHERE vm_id = $1")
            .bind("vm-restore-gate")
            .execute(&pool)
            .await
            .expect("mark VM observed stopped");
        let created = repo
            .create_or_get_for_restore_snapshot(
                &restore_snapshot_operation_input(
                    "op-restore-gate-accepted",
                    "request:op-restore-gate-accepted",
                    5,
                    "vm-restore-gate",
                    "snap-source",
                ),
                "node-restore-gate",
                &vm_id,
                Generation::new(1),
            )
            .await
            .expect("stopped VM restore accepts");
        assert!(created.created);

        // A replay of the already-journaled operation is exempt from the
        // fresh-insert gate even after the VM changes state again.
        sqlx::query("UPDATE vm_desired_state SET desired_power_state = 'Running' WHERE vm_id = $1")
            .bind("vm-restore-gate")
            .execute(&pool)
            .await
            .expect("mark VM desired running after accept");
        sqlx::query("UPDATE vm_observed_state SET runtime_status = 'Running' WHERE vm_id = $1")
            .bind("vm-restore-gate")
            .execute(&pool)
            .await
            .expect("mark VM observed running after accept");
        let replay = repo
            .create_or_get_for_restore_snapshot(
                &restore_snapshot_operation_input(
                    "op-restore-gate-replay",
                    "request:op-restore-gate-accepted",
                    5,
                    "vm-restore-gate",
                    "snap-source",
                ),
                "node-restore-gate",
                &vm_id,
                Generation::new(1),
            )
            .await
            .expect("replay of journaled restore is exempt from the state gate");
        assert!(!replay.created);
        assert_eq!(replay.operation_id.as_str(), "op-restore-gate-accepted");
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .expect("count accepted operations");
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn restore_snapshot_natural_key_duplicate_journal_rows_fail_closed() {
        let pool = create_test_pool().await;
        seed_restore_snapshot_natural_key_case(
            &pool,
            "vm-restore-ambiguous",
            "node-restore-ambiguous",
        )
        .await;
        for (operation_id, idempotency_key, requested_at) in [
            (
                "op-restore-snap-ambiguous-a",
                "key-restore-snap-a",
                1_700_000_000_000_i64,
            ),
            (
                "op-restore-snap-ambiguous-b",
                "key-restore-snap-b",
                1_700_000_000_001_i64,
            ),
        ] {
            sqlx::query(
                r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_by, desired_generation,
                    expected_generation, correlation_id, dispatch_node_id,
                    requested_at, updated_at)
                   VALUES ($1, $2, 'vm', 'vm-restore-ambiguous',
                           'RestoreSnapshot', 'Pending', 'tester', 5,
                           1, 'snap-source', 'node-restore-ambiguous',
                           strftime('%Y-%m-%dT%H:%M:%SZ', $3 / 1000.0, 'unixepoch'),
                           strftime('%Y-%m-%dT%H:%M:%SZ', $3 / 1000.0, 'unixepoch'))"#,
            )
            .bind(operation_id)
            .bind(idempotency_key)
            .bind(requested_at)
            .execute(&pool)
            .await
            .expect("seed duplicate restore snapshot journal row");
        }

        let repo = OperationRepository::new(pool.clone());
        let vm_id = ResourceId::new("vm-restore-ambiguous").unwrap();
        let input = restore_snapshot_operation_input(
            "op-restore-snap-ambiguous-third",
            "request:op-restore-snap-ambiguous-third",
            5,
            "vm-restore-ambiguous",
            "snap-source",
        );
        let conflict = match repo
            .create_or_get_for_restore_snapshot(
                &input,
                "node-restore-ambiguous",
                &vm_id,
                Generation::new(1),
            )
            .await
        {
            Ok(receipt) => panic!(
                "duplicate natural-key rows must conflict, got operation {}",
                receipt.operation_id
            ),
            Err(error) => error,
        };
        assert!(
            matches!(conflict, StoreError::Conflict { ref reason, .. }
                if reason.contains("multiple RestoreSnapshot")),
            "duplicate natural-key rows must fail closed: {conflict:?}"
        );
    }

    async fn in_transaction_count(pool: &StorePool) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(pool)
            .await
            .expect("count operations")
    }

    #[tokio::test]
    async fn restore_snapshot_replay_lookups_reject_wrong_type_kind_and_node() {
        let pool = create_test_pool().await;
        seed_restore_snapshot_natural_key_case(&pool, "vm-restore-inv", "node-restore-inv").await;
        let repo = OperationRepository::new(pool.clone());

        for (operation_id, key, kind, operation_type, source, dispatch_node) in [
            (
                "op-inv-wrong-type",
                "key-inv-wrong-type",
                "vm",
                "StopVm",
                "source=snap-type",
                Some("node-restore-inv"),
            ),
            (
                "op-inv-wrong-kind",
                "key-inv-wrong-kind",
                "volume",
                "RestoreSnapshot",
                "source=snap-kind",
                Some("node-restore-inv"),
            ),
            (
                "op-inv-no-node",
                "key-inv-no-node",
                "vm",
                "RestoreSnapshot",
                "source=snap-node",
                None,
            ),
            (
                "op-inv-empty-key",
                "",
                "vm",
                "RestoreSnapshot",
                "source=snap-key",
                Some("node-restore-inv"),
            ),
        ] {
            sqlx::query(
                "INSERT INTO operations \
                 (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
                  status, requested_by, desired_generation, expected_generation, correlation_id, \
                  dispatch_node_id) \
                 VALUES (?, ?, ?, 'vm-restore-inv', ?, 'Pending', 'tester', 5, 1, ?, ?)",
            )
            .bind(operation_id)
            .bind(key)
            .bind(kind)
            .bind(operation_type)
            .bind(source)
            .bind(dispatch_node)
            .execute(&pool)
            .await
            .expect("seed forged restore snapshot row");
        }

        let wrong_type = repo
            .find_restore_snapshot_replay_by_key("key-inv-wrong-type")
            .await
            .expect_err("wrong operation type must fail closed");
        assert!(
            matches!(wrong_type, StoreError::Conflict { ref reason, .. }
                if reason.contains("operation_type")),
            "unexpected wrong-type error: {wrong_type:?}"
        );

        let wrong_kind_key = repo
            .find_restore_snapshot_replay_by_key("key-inv-wrong-kind")
            .await
            .expect_err("wrong resource kind by key must fail closed");
        assert!(
            matches!(wrong_kind_key, StoreError::Conflict { ref reason, .. }
                if reason.contains("resource_kind")),
            "unexpected wrong-kind key error: {wrong_kind_key:?}"
        );

        let wrong_kind_obs = repo
            .find_restore_snapshot_replays_by_observation(
                &ResourceId::new("vm-restore-inv").unwrap(),
                "snap-kind",
                Generation::new(1),
            )
            .await
            .expect_err("wrong resource kind by observation must fail closed");
        assert!(
            matches!(wrong_kind_obs, StoreError::Conflict { ref reason, .. }
                if reason.contains("resource_kind")),
            "unexpected wrong-kind observation error: {wrong_kind_obs:?}"
        );

        let wrong_kind_id = repo
            .find_restore_snapshot_replay_by_operation_id(
                &OperationId::new("op-inv-wrong-kind").unwrap(),
            )
            .await
            .expect_err("wrong resource kind by operation id must fail closed");
        assert!(
            matches!(wrong_kind_id, StoreError::Conflict { ref reason, .. }
                if reason.contains("resource_kind")),
            "unexpected wrong-kind operation-id error: {wrong_kind_id:?}"
        );

        for operation_id in ["op-inv-no-node", "op-inv-empty-key"] {
            let error = repo
                .find_restore_snapshot_replay_by_operation_id(
                    &OperationId::new(operation_id).unwrap(),
                )
                .await
                .expect_err("missing node/key must fail closed");
            assert!(
                matches!(error, StoreError::Conflict { ref reason, .. }
                    if reason.contains("dispatch node") || reason.contains("idempotency_key")),
                "unexpected missing-node/key error for {operation_id}: {error:?}"
            );
        }

        let empty_key = repo
            .find_restore_snapshot_replay_by_key("")
            .await
            .expect_err("empty key must fail closed");
        assert!(
            matches!(empty_key, StoreError::Conflict { ref reason, .. }
                if reason.contains("idempotency_key")),
            "unexpected empty-key error: {empty_key:?}"
        );
        assert_eq!(in_transaction_count(&pool).await, 4);
    }

    #[tokio::test]
    async fn restore_snapshot_helpers_reject_invalid_subject_kind_node_and_key() {
        let pool = create_test_pool().await;
        seed_restore_snapshot_natural_key_case(&pool, "vm-restore-invalid", "node-restore-inv2")
            .await;
        let repo = OperationRepository::new(pool.clone());
        let vm_id = ResourceId::new("vm-restore-invalid").unwrap();
        let other_vm = ResourceId::new("vm-restore-other").unwrap();

        let cases: Vec<(&str, &str, OperationCreateInput)> = vec![
            (
                "operation_type",
                "operation_type",
                OperationCreateInput {
                    operation_type: "StopVm".into(),
                    ..restore_snapshot_operation_input(
                        "op-inv-input-type",
                        "request:op-inv-input-type",
                        5,
                        "vm-restore-invalid",
                        "snap-source",
                    )
                },
            ),
            (
                "resource_kind",
                "resource_kind",
                OperationCreateInput {
                    resource_kind: ResourceKind::Volume,
                    ..restore_snapshot_operation_input(
                        "op-inv-input-kind",
                        "request:op-inv-input-kind",
                        5,
                        "vm-restore-invalid",
                        "snap-source",
                    )
                },
            ),
            (
                "subject",
                "subject",
                OperationCreateInput {
                    resource_id: Some(other_vm.clone()),
                    ..restore_snapshot_operation_input(
                        "op-inv-input-subject",
                        "request:op-inv-input-subject",
                        5,
                        "vm-restore-invalid",
                        "snap-source",
                    )
                },
            ),
            (
                "empty key",
                "idempotency_key",
                OperationCreateInput {
                    idempotency_key: " ".into(),
                    ..restore_snapshot_operation_input(
                        "op-inv-input-key",
                        "request:op-inv-input-key",
                        5,
                        "vm-restore-invalid",
                        "snap-source",
                    )
                },
            ),
        ];
        for (label, needle, input) in cases {
            let error = repo
                .create_or_get_for_restore_snapshot(
                    &input,
                    "node-restore-inv2",
                    &vm_id,
                    Generation::new(1),
                )
                .await
                .expect_err(&format!("{label} must be refused"));
            assert!(
                matches!(error, StoreError::Conflict { ref reason, .. }
                    if reason.contains(needle)),
                "{label}: unexpected error {error:?}"
            );
        }

        let empty_node = repo
            .create_or_get_for_restore_snapshot(
                &restore_snapshot_operation_input(
                    "op-inv-input-node",
                    "request:op-inv-input-node",
                    5,
                    "vm-restore-invalid",
                    "snap-source",
                ),
                "   ",
                &vm_id,
                Generation::new(1),
            )
            .await
            .expect_err("empty dispatch node must be refused");
        assert!(
            matches!(empty_node, StoreError::Conflict { ref reason, .. }
                if reason.contains("dispatch node")),
            "unexpected empty-node error: {empty_node:?}"
        );

        let mut auto_kind =
            auto_restore_snapshot_input("op-inv-auto-kind", "vm-restore-invalid", "snap-source");
        auto_kind.resource_kind = ResourceKind::Node;
        let auto_kind_error = repo
            .create_or_get_auto_generation_for_restore_snapshot(
                &auto_kind,
                AutoOperationKey::Fixed("request:op-inv-auto-kind".into()),
                "node-restore-inv2",
                &vm_id,
                Generation::new(1),
            )
            .await
            .expect_err("auto wrong kind must be refused");
        assert!(
            matches!(auto_kind_error, StoreError::Conflict { ref reason, .. }
                if reason.contains("resource_kind")),
            "unexpected auto-kind error: {auto_kind_error:?}"
        );

        let mut auto_subject =
            auto_restore_snapshot_input("op-inv-auto-subject", "vm-restore-invalid", "snap-source");
        auto_subject.resource_id = None;
        let auto_subject_error = repo
            .create_or_get_auto_generation_for_restore_snapshot(
                &auto_subject,
                AutoOperationKey::Fixed("request:op-inv-auto-subject".into()),
                "node-restore-inv2",
                &vm_id,
                Generation::new(1),
            )
            .await
            .expect_err("auto missing subject must be refused");
        assert!(
            matches!(auto_subject_error, StoreError::Conflict { ref reason, .. }
                if reason.contains("subject")),
            "unexpected auto-subject error: {auto_subject_error:?}"
        );

        let auto_empty_key = repo
            .create_or_get_auto_generation_for_restore_snapshot(
                &auto_restore_snapshot_input(
                    "op-inv-auto-empty-key",
                    "vm-restore-invalid",
                    "snap-source",
                ),
                AutoOperationKey::Fixed("  ".into()),
                "node-restore-inv2",
                &vm_id,
                Generation::new(1),
            )
            .await
            .expect_err("auto empty key must be refused");
        assert!(
            matches!(auto_empty_key, StoreError::Conflict { ref reason, .. }
                if reason.contains("idempotency_key")),
            "unexpected auto-key error: {auto_empty_key:?}"
        );
        assert_eq!(in_transaction_count(&pool).await, 0);
    }

    #[tokio::test]
    async fn restore_snapshot_natural_replay_helper_fails_closed_on_mismatched_identity() {
        let pool = create_test_pool().await;
        seed_restore_snapshot_natural_key_case(&pool, "vm-restore-natural", "node-restore-nat")
            .await;
        let vm_id = ResourceId::new("vm-restore-natural").unwrap();
        let other_vm = ResourceId::new("vm-restore-other-nat").unwrap();
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE;")
            .await
            .expect("begin immediate");

        let wrong_type = find_restore_snapshot_natural_replay_tx(
            &mut tx,
            ResourceKind::Vm,
            Some(&vm_id),
            "StopVm",
            &vm_id,
            "node-restore-nat",
            Generation::new(1),
            Some("snap-source"),
        )
        .await
        .expect_err("wrong operation type must fail closed");
        assert!(
            matches!(wrong_type, StoreError::Conflict { ref reason, .. }
                if reason.contains("operation_type")),
            "unexpected wrong-type error: {wrong_type:?}"
        );

        let wrong_kind = find_restore_snapshot_natural_replay_tx(
            &mut tx,
            ResourceKind::Volume,
            Some(&vm_id),
            "RestoreSnapshot",
            &vm_id,
            "node-restore-nat",
            Generation::new(1),
            Some("snap-source"),
        )
        .await
        .expect_err("wrong resource kind must fail closed");
        assert!(
            matches!(wrong_kind, StoreError::Conflict { ref reason, .. }
                if reason.contains("resource_kind")),
            "unexpected wrong-kind error: {wrong_kind:?}"
        );

        for (label, subject) in [("missing", None), ("other", Some(&other_vm))] {
            let error = find_restore_snapshot_natural_replay_tx(
                &mut tx,
                ResourceKind::Vm,
                subject,
                "RestoreSnapshot",
                &vm_id,
                "node-restore-nat",
                Generation::new(1),
                Some("snap-source"),
            )
            .await
            .expect_err("mismatched subject must fail closed");
            assert!(
                matches!(error, StoreError::Conflict { ref reason, .. }
                    if reason.contains("subject")),
                "{label} subject: unexpected error {error:?}"
            );
        }

        let missing_source = find_restore_snapshot_natural_replay_tx(
            &mut tx,
            ResourceKind::Vm,
            Some(&vm_id),
            "RestoreSnapshot",
            &vm_id,
            "node-restore-nat",
            Generation::new(1),
            None,
        )
        .await
        .expect_err("missing source must fail closed");
        assert!(
            matches!(missing_source, StoreError::Conflict { ref reason, .. }
                if reason.contains("source")),
            "unexpected missing-source error: {missing_source:?}"
        );

        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
              status, requested_by, desired_generation, expected_generation, correlation_id, \
              dispatch_node_id) \
             VALUES ('op-natural-wrong-node', 'key-natural-wrong-node', 'vm', \
                     'vm-restore-natural', 'RestoreSnapshot', 'Pending', 'tester', 5, 1, \
                     'source=snap-node', 'node-other')",
        )
        .execute(&mut *tx)
        .await
        .expect("seed wrong-node restore row");

        let wrong_node = find_restore_snapshot_natural_replay_tx(
            &mut tx,
            ResourceKind::Vm,
            Some(&vm_id),
            "RestoreSnapshot",
            &vm_id,
            "node-restore-nat",
            Generation::new(1),
            Some("snap-node"),
        )
        .await
        .expect_err("wrong dispatch node must fail closed");
        assert!(
            matches!(wrong_node, StoreError::Conflict { ref reason, .. }
                if reason.contains("dispatch node")),
            "unexpected wrong-node error: {wrong_node:?}"
        );
        tx.rollback().await.expect("rollback");
    }

    #[tokio::test]
    async fn restore_snapshot_helpers_reject_replay_rows_with_wrong_kind_or_node() {
        let pool = create_test_pool().await;
        seed_restore_snapshot_natural_key_case(&pool, "vm-restore-replay", "node-restore-rp").await;
        let repo = OperationRepository::new(pool.clone());
        let vm_id = ResourceId::new("vm-restore-replay").unwrap();

        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
              status, requested_by, desired_generation, expected_generation, correlation_id, \
              dispatch_node_id) \
             VALUES ('op-replay-kind', 'request:op-replay-kind', 'volume', \
                     'vm-restore-replay', 'RestoreSnapshot', 'Pending', 'tester', 5, 1, \
                     'snap-source', 'node-restore-rp')",
        )
        .execute(&pool)
        .await
        .expect("seed wrong-kind key row");
        let wrong_kind = repo
            .create_or_get_for_restore_snapshot(
                &restore_snapshot_operation_input(
                    "op-replay-kind",
                    "request:op-replay-kind",
                    5,
                    "vm-restore-replay",
                    "snap-source",
                ),
                "node-restore-rp",
                &vm_id,
                Generation::new(1),
            )
            .await
            .expect_err("key replay with wrong kind must conflict");
        assert!(
            matches!(wrong_kind, StoreError::Conflict { ref reason, .. }
                if reason.contains("resource_kind")),
            "unexpected wrong-kind replay error: {wrong_kind:?}"
        );

        let created = repo
            .create_or_get_for_restore_snapshot(
                &restore_snapshot_operation_input(
                    "op-replay-node",
                    "request:op-replay-node",
                    5,
                    "vm-restore-replay",
                    "snap-node",
                ),
                "node-restore-rp",
                &vm_id,
                Generation::new(1),
            )
            .await
            .expect("seed valid restore row");
        assert!(created.created);

        let key_node_mismatch = repo
            .create_or_get_for_restore_snapshot(
                &restore_snapshot_operation_input(
                    "op-replay-node",
                    "request:op-replay-node",
                    5,
                    "vm-restore-replay",
                    "snap-node",
                ),
                "node-other",
                &vm_id,
                Generation::new(1),
            )
            .await
            .expect_err("key replay on another node must conflict");
        assert!(
            matches!(key_node_mismatch, StoreError::Conflict { ref reason, .. }
                if reason.contains("dispatch node")),
            "unexpected key-node error: {key_node_mismatch:?}"
        );

        let natural_node_mismatch = repo
            .create_or_get_for_restore_snapshot(
                &restore_snapshot_operation_input(
                    "op-replay-node-natural",
                    "request:op-replay-node-natural",
                    5,
                    "vm-restore-replay",
                    "snap-node",
                ),
                "node-other",
                &vm_id,
                Generation::new(1),
            )
            .await
            .expect_err("natural replay on another node must conflict");
        assert!(
            matches!(natural_node_mismatch, StoreError::Conflict { ref reason, .. }
                if reason.contains("dispatch node")),
            "unexpected natural-node error: {natural_node_mismatch:?}"
        );
        assert_eq!(in_transaction_count(&pool).await, 2);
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

    async fn seed_resize_volume(pool: &StorePool, volume_id: &str, capacity: i64) {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) \
             VALUES ('node-resize-store', 'host', 'host')",
        )
        .execute(pool)
        .await
        .ok();
        sqlx::query(
            "INSERT INTO volumes (volume_id, display_name, capacity_bytes) VALUES ($1, $1, $2)",
        )
        .bind(volume_id)
        .bind(capacity)
        .execute(pool)
        .await
        .expect("seed volume");
        sqlx::query(
            "INSERT INTO volume_desired_state (volume_id, desired_generation, desired_status) \
             VALUES ($1, 2, 'Available')",
        )
        .bind(volume_id)
        .execute(pool)
        .await
        .expect("seed vds");
    }

    #[allow(clippy::too_many_arguments)] // mirrors the resize replay tuple
    async fn seed_resize_operation(
        pool: &StorePool,
        operation_id: &str,
        volume_id: &str,
        status: &str,
        generation: i64,
        expected_generation: Option<i64>,
        correlation_id: Option<&str>,
        idempotency_key: &str,
    ) {
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
              status, requested_by, desired_generation, expected_generation, correlation_id, \
              requested_at, created_at, updated_at) \
             VALUES (?1, ?2, 'volume', ?3, 'ResizeVolume', ?4, 'tester', ?5, ?6, ?7, \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(operation_id)
        .bind(idempotency_key)
        .bind(volume_id)
        .bind(status)
        .bind(generation)
        .bind(expected_generation)
        .bind(correlation_id)
        .execute(pool)
        .await
        .expect("seed resize operation");
    }

    fn auto_resize_input(
        operation_id: &str,
        volume_id: &str,
        correlation: &str,
    ) -> AutoOperationCreateInput {
        AutoOperationCreateInput {
            operation_id: OperationId::new(operation_id.to_string()).expect("operation id"),
            resource_kind: ResourceKind::Volume,
            resource_id: Some(ResourceId::new(volume_id).unwrap()),
            operation_type: "ResizeVolume".to_string(),
            status: OperationStatus::Accepted,
            requested_by: Some("tester".to_string()),
            updated_by: Some("tester".to_string()),
            observed_generation: None,
            correlation_id: Some(correlation.to_string()),
            requested_unix_ms: 1_700_000_000_000,
        }
    }

    #[tokio::test]
    async fn resize_volume_auto_generation_persists_expected_generation_and_replays() {
        let pool = create_test_pool().await;
        let repo = OperationRepository::new(pool.clone());
        let volume_id = ResourceId::new("vol-resize-store").unwrap();
        seed_resize_volume(&pool, volume_id.as_str(), 4096).await;

        let input = auto_resize_input(
            "op-resize-store",
            volume_id.as_str(),
            "size=8192;volume-resize-authority=core-managed",
        );
        let (receipt, generation) = repo
            .create_or_get_auto_generation_for_resize_volume(
                &input,
                AutoOperationKey::Fixed("request:op-resize-store".to_string()),
                "node-resize-store",
                &volume_id,
                Generation::new(2),
            )
            .await
            .expect("core resize accepted");
        assert!(receipt.created);
        assert_eq!(receipt.operation_id.as_str(), "op-resize-store");

        let (recorded_expected, recorded_desired): (Option<i64>, Option<i64>) = sqlx::query_as(
            "SELECT expected_generation, desired_generation FROM operations \
             WHERE operation_id = 'op-resize-store'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(recorded_expected, Some(2));
        assert_eq!(recorded_desired, Some(generation.get() as i64));

        // Exact fixed-key replay returns the same row/generation, no duplicate.
        let (replay, replay_generation) = repo
            .create_or_get_auto_generation_for_resize_volume(
                &input,
                AutoOperationKey::Fixed("request:op-resize-store".to_string()),
                "node-resize-store",
                &volume_id,
                Generation::new(2),
            )
            .await
            .expect("exact replay");
        assert!(!replay.created);
        assert_eq!(replay.operation_id.as_str(), "op-resize-store");
        assert_eq!(replay_generation, generation);

        // A fixed-key replay repeating a different expected_generation is
        // refused rather than silently re-bound.
        let changed = repo
            .create_or_get_auto_generation_for_resize_volume(
                &input,
                AutoOperationKey::Fixed("request:op-resize-store".to_string()),
                "node-resize-store",
                &volume_id,
                Generation::new(3),
            )
            .await;
        assert!(matches!(changed, Err(StoreError::Conflict { .. })));

        // A new operation id with the same natural observation replays the
        // original journal row instead of creating a duplicate.
        let natural = auto_resize_input(
            "op-resize-store-natural",
            volume_id.as_str(),
            "size=8192;volume-resize-authority=core-managed",
        );
        let (natural_receipt, natural_generation) = repo
            .create_or_get_auto_generation_for_resize_volume(
                &natural,
                AutoOperationKey::Fixed("request:op-resize-store-natural".to_string()),
                "node-resize-store",
                &volume_id,
                Generation::new(2),
            )
            .await
            .expect("natural replay");
        assert!(!natural_receipt.created);
        assert_eq!(natural_receipt.operation_id.as_str(), "op-resize-store");
        assert_eq!(natural_generation, generation);

        // A fresh operation with stale expected_generation fails admission.
        let stale = auto_resize_input(
            "op-resize-store-stale",
            volume_id.as_str(),
            "size=16384;volume-resize-authority=core-managed",
        );
        let stale_result = repo
            .create_or_get_auto_generation_for_resize_volume(
                &stale,
                AutoOperationKey::Fixed("request:op-resize-store-stale".to_string()),
                "node-resize-store",
                &volume_id,
                Generation::new(1),
            )
            .await;
        assert!(matches!(stale_result, Err(StoreError::Conflict { .. })));

        let key_lookup = repo
            .find_resize_volume_replay_by_key("request:op-resize-store")
            .await
            .unwrap()
            .expect("replay record by key");
        assert_eq!(key_lookup.operation_id.as_str(), "op-resize-store");
        assert_eq!(key_lookup.expected_generation, Some(Generation::new(2)));
        assert_eq!(key_lookup.desired_generation, Some(generation));

        let by_observation = repo
            .find_resize_volume_replays_by_observation(&volume_id, 8192, Generation::new(2))
            .await
            .unwrap();
        assert_eq!(by_observation.len(), 1);
        assert_eq!(by_observation[0].operation_id.as_str(), "op-resize-store");

        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'ResizeVolume'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 1, "replays must never journal duplicate rows");
    }

    #[tokio::test]
    async fn complete_volume_resize_owner_guards_capacity_and_marker() {
        let pool = create_test_pool().await;
        let repo = OperationRepository::new(pool.clone());
        seed_resize_volume(&pool, "vol-resize-complete", 4096).await;
        sqlx::query(
            "UPDATE volume_desired_state SET resize_to_bytes = 8192, \
             resize_operation_id = 'op-core-old' WHERE volume_id = 'vol-resize-complete'",
        )
        .execute(&pool)
        .await
        .unwrap();
        seed_resize_operation(
            &pool,
            "op-core-old",
            "vol-resize-complete",
            "Running",
            9,
            Some(2),
            Some("size=8192;volume-resize-authority=core-managed"),
            "request:op-core-old",
        )
        .await;

        // A newer operation takes ownership before the old ack arrives.
        sqlx::query(
            "UPDATE volume_desired_state SET resize_to_bytes = 16384, \
             resize_operation_id = 'op-core-new' WHERE volume_id = 'vol-resize-complete'",
        )
        .execute(&pool)
        .await
        .unwrap();
        seed_resize_operation(
            &pool,
            "op-core-new",
            "vol-resize-complete",
            "Running",
            10,
            Some(2),
            Some("size=16384;volume-resize-authority=core-managed"),
            "request:op-core-new",
        )
        .await;

        let stale = repo
            .complete_volume_resize(
                &completion_input_with("op-core-old"),
                "vol-resize-complete",
                Some(8192),
            )
            .await
            .unwrap();
        assert!(stale, "the old operation's status still transitions");
        let (capacity, marker, owner, old_status): (i64, Option<i64>, Option<String>, String) =
            sqlx::query_as(
                "SELECT v.capacity_bytes, vds.resize_to_bytes, vds.resize_operation_id, o.status \
                 FROM volumes v \
                 JOIN volume_desired_state vds ON vds.volume_id = v.volume_id \
                 JOIN operations o ON o.operation_id = 'op-core-old' \
                 WHERE v.volume_id = 'vol-resize-complete'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(old_status, "Succeeded");
        assert_eq!(capacity, 4096, "stale ack must not advance capacity");
        assert_eq!(marker, Some(16384), "stale ack must not clear newer marker");
        assert_eq!(owner.as_deref(), Some("op-core-new"));

        // The current owner's successful ack advances capacity once and
        // releases only its own marker.
        let applied = repo
            .complete_volume_resize(
                &completion_input_with("op-core-new"),
                "vol-resize-complete",
                Some(16384),
            )
            .await
            .unwrap();
        assert!(applied);
        let (capacity, marker, owner): (i64, Option<i64>, Option<String>) = sqlx::query_as(
            "SELECT v.capacity_bytes, vds.resize_to_bytes, vds.resize_operation_id \
             FROM volumes v JOIN volume_desired_state vds ON vds.volume_id = v.volume_id \
             WHERE v.volume_id = 'vol-resize-complete'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(capacity, 16384);
        assert_eq!(marker, None);
        assert_eq!(owner, None);

        // A late duplicate completion for the terminal operation is a no-op,
        // even with a different size.
        let replay = repo
            .complete_volume_resize(
                &completion_input_with("op-core-new"),
                "vol-resize-complete",
                Some(32768),
            )
            .await
            .unwrap();
        assert!(!replay);
        let capacity: i64 = sqlx::query_scalar(
            "SELECT capacity_bytes FROM volumes WHERE volume_id = 'vol-resize-complete'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(capacity, 16384);

        // A terminal Core failure releases only the marker it owns and leaves
        // capacity untouched.
        sqlx::query(
            "UPDATE volume_desired_state SET resize_to_bytes = 32768, \
             resize_operation_id = 'op-core-fail' WHERE volume_id = 'vol-resize-complete'",
        )
        .execute(&pool)
        .await
        .unwrap();
        seed_resize_operation(
            &pool,
            "op-core-fail",
            "vol-resize-complete",
            "Running",
            11,
            Some(2),
            Some("size=32768;volume-resize-authority=core-managed"),
            "request:op-core-fail",
        )
        .await;
        let mut failure = completion_input_with("op-core-fail");
        failure.status = OperationStatus::Failed;
        failure.error_code = Some("BACKEND_FAILED".to_string());
        assert!(repo
            .complete_volume_resize(&failure, "vol-resize-complete", Some(32768))
            .await
            .unwrap());
        let (capacity, marker, owner): (i64, Option<i64>, Option<String>) = sqlx::query_as(
            "SELECT v.capacity_bytes, vds.resize_to_bytes, vds.resize_operation_id \
             FROM volumes v JOIN volume_desired_state vds ON vds.volume_id = v.volume_id \
             WHERE v.volume_id = 'vol-resize-complete'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(capacity, 16384);
        assert_eq!(marker, None);
        assert_eq!(owner, None);
    }

    #[tokio::test]
    async fn set_volume_resize_fences_core_owner_and_terminal_replays() {
        use crate::desired_state::{DesiredStateRepository, VolumeResizePatchInput};

        let pool = create_test_pool().await;
        seed_resize_volume(&pool, "vol-resize-patch", 4096).await;
        seed_resize_operation(
            &pool,
            "op-patch-owner",
            "vol-resize-patch",
            "Running",
            9,
            Some(2),
            Some("size=8192;volume-resize-authority=core-managed"),
            "request:op-patch-owner",
        )
        .await;
        seed_resize_operation(
            &pool,
            "op-patch-done",
            "vol-resize-patch",
            "Succeeded",
            10,
            Some(2),
            Some("size=16384;volume-resize-authority=core-managed"),
            "request:op-patch-done",
        )
        .await;
        let repo = DesiredStateRepository::new(pool.clone());
        let patch = |generation: u64, owner: Option<&str>, bytes: i64| VolumeResizePatchInput {
            volume_id: ResourceId::new("vol-resize-patch").unwrap(),
            desired_generation: Generation::new(generation),
            desired_status: Some("Available".to_string()),
            requested_by: Some("tester".to_string()),
            updated_by: Some("tester".to_string()),
            resize_to_bytes: Some(bytes),
            resize_operation_id: owner.map(str::to_string),
            requested_unix_ms: 1_700_000_000_000,
        };

        assert!(repo
            .set_volume_resize(&patch(3, Some("op-patch-owner"), 8192), None)
            .await
            .unwrap());

        // Legacy NULL-owner patch cannot clobber a Core marker.
        let legacy = repo.set_volume_resize(&patch(4, None, 12288), None).await;
        assert!(matches!(legacy, Err(StoreError::Conflict { .. })));

        // Another operation cannot take over the live marker.
        let competing = repo
            .set_volume_resize(&patch(4, Some("op-patch-other"), 16384), None)
            .await;
        assert!(matches!(competing, Err(StoreError::Conflict { .. })));

        // Same-owner rewrite is idempotent.
        assert!(repo
            .set_volume_resize(&patch(4, Some("op-patch-owner"), 8192), None)
            .await
            .unwrap());
        let (generation, bytes, owner): (i64, Option<i64>, Option<String>) = sqlx::query_as(
            "SELECT desired_generation, resize_to_bytes, resize_operation_id \
             FROM volume_desired_state WHERE volume_id = 'vol-resize-patch'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            (generation, bytes, owner.as_deref()),
            (4, Some(8192), Some("op-patch-owner"))
        );

        // A non-retryable terminal operation replay writes nothing.
        let terminal = repo
            .set_volume_resize(&patch(5, Some("op-patch-done"), 16384), None)
            .await
            .unwrap();
        assert!(!terminal);
        let (generation, bytes, owner): (i64, Option<i64>, Option<String>) = sqlx::query_as(
            "SELECT desired_generation, resize_to_bytes, resize_operation_id \
             FROM volume_desired_state WHERE volume_id = 'vol-resize-patch'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            (generation, bytes, owner.as_deref()),
            (4, Some(8192), Some("op-patch-owner"))
        );
    }

    async fn seed_media_boot_store_case(
        pool: &StorePool,
        vm_id: &str,
        node_id: &str,
        desired_generation: i64,
        desired_power_state: &str,
        runtime_status: &str,
        observed_power_state: &str,
    ) {
        sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ($1, $1, 'node')")
            .bind(node_id)
            .execute(pool)
            .await
            .expect("seed node");
        sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES ($1, $2, 'vm')")
            .bind(vm_id)
            .bind(node_id)
            .execute(pool)
            .await
            .expect("seed vm");
        sqlx::query(
            "INSERT INTO vm_desired_state \
             (vm_id, desired_generation, desired_power_state, target_node_id) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(vm_id)
        .bind(desired_generation)
        .bind(desired_power_state)
        .bind(node_id)
        .execute(pool)
        .await
        .expect("seed desired vm state");
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, health_status, node_id, \
              observed_power_state) \
             VALUES ($1, $2, $3, 'healthy', $4, $5)",
        )
        .bind(vm_id)
        .bind(desired_generation)
        .bind(runtime_status)
        .bind(node_id)
        .bind(observed_power_state)
        .execute(pool)
        .await
        .expect("seed observed vm state");
    }

    fn auto_media_boot_input(
        operation_id: &str,
        operation_type: &str,
        vm_id: &str,
        correlation_id: Option<&str>,
    ) -> AutoOperationCreateInput {
        AutoOperationCreateInput {
            operation_id: OperationId::new(operation_id).expect("operation id"),
            resource_kind: ResourceKind::Vm,
            resource_id: Some(ResourceId::new(vm_id).expect("vm id")),
            operation_type: operation_type.to_string(),
            status: OperationStatus::Pending,
            requested_by: Some("tester".into()),
            updated_by: None,
            observed_generation: None,
            correlation_id: correlation_id.map(str::to_string),
            requested_unix_ms: 1_700_000_000_000,
        }
    }

    #[tokio::test]
    async fn media_boot_auto_generation_accept_fences_expected_generation_and_replays() {
        let pool = create_test_pool().await;
        seed_media_boot_store_case(
            &pool,
            "vm-media-store",
            "node-media-store",
            1,
            "Stopped",
            "Stopped",
            "Stopped",
        )
        .await;
        let repo = OperationRepository::new(pool.clone());
        let vm_id = ResourceId::new("vm-media-store").unwrap();
        let key = "request:op-media-store-attach";

        let (receipt, generation) = repo
            .create_or_get_auto_generation_for_media_boot(
                &auto_media_boot_input(
                    "op-media-store-attach",
                    "AttachIsoMedia",
                    "vm-media-store",
                    Some("attachment_id=media-a"),
                ),
                AutoOperationKey::Fixed(key.into()),
                "node-media-store",
                &vm_id,
                Some(Generation::new(1)),
            )
            .await
            .expect("generation-fenced media attach accepts");
        assert!(receipt.created);
        assert!(generation.get() > 1);

        let row: (String, Option<i64>, Option<i64>, String) = sqlx::query_as(
            "SELECT operation_id, desired_generation, expected_generation, status \
             FROM operations WHERE idempotency_key = ?",
        )
        .bind(key)
        .fetch_one(&pool)
        .await
        .expect("read media operation");
        assert_eq!(
            row,
            (
                "op-media-store-attach".to_string(),
                Some(generation.get() as i64),
                Some(1),
                "Pending".to_string()
            )
        );

        // Exact fixed-key replay returns the same operation/generation.
        let (replay, replay_generation) = repo
            .create_or_get_auto_generation_for_media_boot(
                &auto_media_boot_input(
                    "op-media-store-attach-second",
                    "AttachIsoMedia",
                    "vm-media-store",
                    Some("attachment_id=media-a"),
                ),
                AutoOperationKey::Fixed(key.into()),
                "node-media-store",
                &vm_id,
                Some(Generation::new(1)),
            )
            .await
            .expect("exact replay succeeds");
        assert!(!replay.created);
        assert_eq!(replay.operation_id.as_str(), "op-media-store-attach");
        assert_eq!(replay_generation, generation);

        // Changed expected_generation on the same explicit key conflicts
        // without journaling a duplicate operation.
        let changed = repo
            .create_or_get_auto_generation_for_media_boot(
                &auto_media_boot_input(
                    "op-media-store-attach-changed",
                    "AttachIsoMedia",
                    "vm-media-store",
                    Some("attachment_id=media-a"),
                ),
                AutoOperationKey::Fixed(key.into()),
                "node-media-store",
                &vm_id,
                Some(Generation::new(2)),
            )
            .await;
        let error = match changed {
            Ok(_) => panic!("changed expected_generation replay must conflict"),
            Err(error) => error,
        };
        assert!(
            matches!(error, StoreError::Conflict { ref reason, .. }
                if reason.contains("expected_generation")),
            "unexpected changed replay error: {error:?}"
        );

        // A fresh key with a stale expected_generation conflicts inside the
        // write transaction and journals nothing.
        let stale = repo
            .create_or_get_auto_generation_for_media_boot(
                &auto_media_boot_input(
                    "op-media-store-stale",
                    "AttachIsoMedia",
                    "vm-media-store",
                    Some("attachment_id=media-b"),
                ),
                AutoOperationKey::Fixed("request:op-media-store-stale".into()),
                "node-media-store",
                &vm_id,
                Some(Generation::new(2)),
            )
            .await;
        let error = match stale {
            Ok(_) => panic!("stale expected_generation must conflict"),
            Err(error) => error,
        };
        assert!(
            matches!(error, StoreError::Conflict { ref reason, .. }
                if reason.contains("expected_generation")),
            "unexpected stale error: {error:?}"
        );

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .expect("count operations");
        assert_eq!(count, 1);

        // Zero expected_generation and non-stopped VM both fail closed.
        let zero = repo
            .create_or_get_auto_generation_for_media_boot(
                &auto_media_boot_input(
                    "op-media-store-zero",
                    "AttachIsoMedia",
                    "vm-media-store",
                    None,
                ),
                AutoOperationKey::Fixed("request:op-media-store-zero".into()),
                "node-media-store",
                &vm_id,
                Some(Generation::new(0)),
            )
            .await;
        assert!(matches!(zero, Err(StoreError::Conflict { .. })));

        sqlx::query(
            "UPDATE vm_observed_state SET runtime_status = 'Running', \
             observed_power_state = 'Running' WHERE vm_id = 'vm-media-store'",
        )
        .execute(&pool)
        .await
        .expect("mark vm running");
        let running = repo
            .create_or_get_auto_generation_for_media_boot(
                &auto_media_boot_input(
                    "op-media-store-running",
                    "UpdateBootOrder",
                    "vm-media-store",
                    None,
                ),
                AutoOperationKey::Fixed("request:op-media-store-running".into()),
                "node-media-store",
                &vm_id,
                Some(Generation::new(1)),
            )
            .await;
        assert!(matches!(
            running,
            Err(StoreError::Conflict { ref reason, .. }) if reason.contains("stopped")
        ));
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .expect("count operations");
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn media_boot_auto_key_allocates_distinct_generations_and_journals_expected() {
        let pool = create_test_pool().await;
        seed_media_boot_store_case(
            &pool,
            "vm-media-auto-store",
            "node-media-auto-store",
            1,
            "Stopped",
            "Stopped",
            "Stopped",
        )
        .await;
        let repo = OperationRepository::new(pool.clone());
        let vm_id = ResourceId::new("vm-media-auto-store").unwrap();
        let key = || {
            AutoOperationKey::PerGeneration(Box::new(|generation| {
                format!("UpdateBootOrder:node-media-auto-store:vm-media-auto-store:{generation}")
            }))
        };

        let (first, first_generation) = repo
            .create_or_get_auto_generation_for_media_boot(
                &auto_media_boot_input(
                    "op-media-auto-first",
                    "UpdateBootOrder",
                    "vm-media-auto-store",
                    None,
                ),
                key(),
                "node-media-auto-store",
                &vm_id,
                Some(Generation::new(1)),
            )
            .await
            .expect("first auto-key media operation");
        assert!(first.created);
        let (second, second_generation) = repo
            .create_or_get_auto_generation_for_media_boot(
                &auto_media_boot_input(
                    "op-media-auto-second",
                    "UpdateBootOrder",
                    "vm-media-auto-store",
                    None,
                ),
                key(),
                "node-media-auto-store",
                &vm_id,
                Some(Generation::new(1)),
            )
            .await
            .expect("second auto-key media operation");
        assert!(second.created);
        assert_ne!(first.operation_id, second.operation_id);
        assert!(second_generation.get() > first_generation.get());

        let rows: Vec<(String, Option<i64>, Option<i64>)> = sqlx::query_as(
            "SELECT operation_id, desired_generation, expected_generation \
             FROM operations ORDER BY desired_generation",
        )
        .fetch_all(&pool)
        .await
        .expect("read journaled operations");
        assert_eq!(
            rows,
            vec![
                (
                    "op-media-auto-first".to_string(),
                    Some(first_generation.get() as i64),
                    Some(1)
                ),
                (
                    "op-media-auto-second".to_string(),
                    Some(second_generation.get() as i64),
                    Some(1)
                ),
            ]
        );
    }

    #[tokio::test]
    async fn media_boot_legacy_rows_fall_back_to_correlation_expected_generation() {
        let pool = create_test_pool().await;
        seed_media_boot_store_case(
            &pool,
            "vm-media-legacy",
            "node-media-legacy",
            7,
            "Stopped",
            "Stopped",
            "Stopped",
        )
        .await;
        let repo = OperationRepository::new(pool.clone());
        let vm_id = ResourceId::new("vm-media-legacy").unwrap();

        for (index, operation_type) in ["AttachIsoMedia", "DetachIsoMedia", "UpdateBootOrder"]
            .into_iter()
            .enumerate()
        {
            let operation_id = format!("op-legacy-media-{index}");
            let key = format!("request:{operation_id}");
            let correlation = r#"{"attachment_id":"media-a","revert":{"media":{"vm_id":"vm-media-legacy","attachment_id":"media-a","prior":null,"expected":null}},"expected_generation":7}"#.to_string();
            sqlx::query(
                "INSERT INTO operations \
                 (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
                  status, desired_generation, correlation_id, dispatch_node_id, requested_by) \
                 VALUES (?, ?, 'vm', 'vm-media-legacy', ?, 'Pending', 100, ?, \
                         'node-media-legacy', 'tester')",
            )
            .bind(&operation_id)
            .bind(&key)
            .bind(operation_type)
            .bind(&correlation)
            .execute(&pool)
            .await
            .expect("seed legacy parent-shaped media operation");

            let (receipt, generation) = repo
                .create_or_get_auto_generation_for_media_boot(
                    &auto_media_boot_input(
                        &format!("{operation_id}-replay"),
                        operation_type,
                        "vm-media-legacy",
                        Some("attachment_id=media-a"),
                    ),
                    AutoOperationKey::Fixed(key.clone()),
                    "node-media-legacy",
                    &vm_id,
                    Some(Generation::new(7)),
                )
                .await
                .expect("legacy replay with correlation expected_generation 7 succeeds");
            assert!(!receipt.created);
            assert_eq!(receipt.operation_id.as_str(), operation_id);
            assert_eq!(generation, Generation::new(100));

            for expected in [Some(Generation::new(8)), None] {
                let conflict = repo
                    .create_or_get_auto_generation_for_media_boot(
                        &auto_media_boot_input(
                            &format!("{operation_id}-changed"),
                            operation_type,
                            "vm-media-legacy",
                            Some("attachment_id=media-a"),
                        ),
                        AutoOperationKey::Fixed(key.clone()),
                        "node-media-legacy",
                        &vm_id,
                        expected,
                    )
                    .await;
                let error = match conflict {
                    Ok(_) => panic!("changed/absent replay must conflict"),
                    Err(error) => error,
                };
                assert!(
                    matches!(error, StoreError::Conflict { ref reason, .. }
                        if reason.contains("expected_generation")),
                    "unexpected replay conflict for {operation_type}: {error:?}"
                );
            }

            let row: (Option<i64>, Option<String>) = sqlx::query_as(
                "SELECT expected_generation, correlation_id FROM operations \
                 WHERE operation_id = ?",
            )
            .bind(&operation_id)
            .fetch_one(&pool)
            .await
            .expect("read legacy row");
            assert_eq!(
                row,
                (None, Some(correlation)),
                "legacy replay must not backfill or mutate the row"
            );
        }

        // Malformed legacy correlation fails closed as a conflict, never an
        // internal error or silent fallback.
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
              status, desired_generation, correlation_id, dispatch_node_id, requested_by) \
             VALUES ('op-legacy-malformed', 'request:op-legacy-malformed', 'vm', \
                     'vm-media-legacy', 'AttachIsoMedia', 'Pending', 101, '{not-json', \
                     'node-media-legacy', 'tester')",
        )
        .execute(&pool)
        .await
        .expect("seed malformed legacy row");
        let malformed = repo
            .create_or_get_auto_generation_for_media_boot(
                &auto_media_boot_input(
                    "op-legacy-malformed-replay",
                    "AttachIsoMedia",
                    "vm-media-legacy",
                    None,
                ),
                AutoOperationKey::Fixed("request:op-legacy-malformed".into()),
                "node-media-legacy",
                &vm_id,
                Some(Generation::new(7)),
            )
            .await;
        let error = match malformed {
            Ok(_) => panic!("malformed legacy correlation must conflict"),
            Err(error) => error,
        };
        assert!(
            matches!(error, StoreError::Conflict { ref reason, .. }
                if reason.contains("malformed legacy")),
            "unexpected malformed correlation error: {error:?}"
        );

        // Legacy rows whose correlation recorded no expected_generation remain
        // compatible with absent/None requests.
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
              status, desired_generation, correlation_id, dispatch_node_id, requested_by) \
             VALUES ('op-legacy-none', 'request:op-legacy-none', 'vm', 'vm-media-legacy', \
                     'UpdateBootOrder', 'Pending', 102, \
                     '{\"attachment_id\":\"media-a\",\"revert\":{\"boot_order\":{\"vm_id\":\"vm-media-legacy\",\"prior\":null,\"expected\":null}}}', \
                     'node-media-legacy', 'tester')",
        )
        .execute(&pool)
        .await
        .expect("seed legacy no-generation row");
        let (receipt, generation) = repo
            .create_or_get_auto_generation_for_media_boot(
                &auto_media_boot_input(
                    "op-legacy-none-replay",
                    "UpdateBootOrder",
                    "vm-media-legacy",
                    None,
                ),
                AutoOperationKey::Fixed("request:op-legacy-none".into()),
                "node-media-legacy",
                &vm_id,
                None,
            )
            .await
            .expect("legacy row without recorded expected_generation matches None");
        assert!(!receipt.created);
        assert_eq!(receipt.operation_id.as_str(), "op-legacy-none");
        assert_eq!(generation, Generation::new(102));
    }

    #[test]
    fn media_boot_legacy_correlation_parser_is_strict_and_non_media_skips_fallback() {
        assert_eq!(
            media_boot_expected_generation_from_correlation(None).unwrap(),
            None
        );
        assert_eq!(
            media_boot_expected_generation_from_correlation(Some("")).unwrap(),
            None
        );
        assert_eq!(
            media_boot_expected_generation_from_correlation(Some("  ")).unwrap(),
            None
        );
        assert_eq!(
            media_boot_expected_generation_from_correlation(Some(r#"{"attachment_id":"media-a"}"#))
                .unwrap(),
            None
        );
        assert_eq!(
            media_boot_expected_generation_from_correlation(Some(
                r#"{"expected_generation":null}"#
            ))
            .unwrap(),
            None
        );
        assert_eq!(
            media_boot_expected_generation_from_correlation(Some(r#"{"expected_generation":7}"#))
                .unwrap(),
            Some(7)
        );
        for malformed in [
            "not-json",
            "[]",
            "\"text\"",
            r#"{"expected_generation":0}"#,
            r#"{"expected_generation":-1}"#,
            r#"{"expected_generation":1.5}"#,
            r#"{"expected_generation":"7"}"#,
            r#"{"expected_generation":18446744073709551616}"#,
        ] {
            assert!(
                matches!(
                    media_boot_expected_generation_from_correlation(Some(malformed)),
                    Err(StoreError::InvalidConfiguration { .. })
                ),
                "malformed legacy correlation must fail closed: {malformed}"
            );
        }

        let vm_id = ResourceId::new("vm-media-legacy").unwrap();
        let receipt = OperationReceipt {
            operation_id: OperationId::new("op-non-media").unwrap(),
            status: OperationStatus::Pending,
            operation_type: "AttachVolume".to_string(),
            resource_id: Some(vm_id.clone()),
            created: false,
        };
        assert_eq!(
            media_boot_replay_expected_generation(
                &receipt,
                None,
                Some(r#"{"expected_generation":7}"#),
                &vm_id,
            )
            .unwrap(),
            None,
            "non-media replay must never use correlation fallback"
        );
    }

    #[tokio::test]
    async fn media_boot_absent_expected_generation_enforces_transactional_stopped_fence_and_replay()
    {
        let pool = create_test_pool().await;
        seed_media_boot_store_case(
            &pool,
            "vm-media-none",
            "node-media-none",
            5,
            "Stopped",
            "Stopped",
            "Stopped",
        )
        .await;
        let repo = OperationRepository::new(pool.clone());
        let vm_id = ResourceId::new("vm-media-none").unwrap();
        let key = "request:op-media-none";

        let (receipt, generation) = repo
            .create_or_get_auto_generation_for_media_boot(
                &auto_media_boot_input(
                    "op-media-none",
                    "AttachIsoMedia",
                    "vm-media-none",
                    Some(r#"{"attachment_id":"media-a"}"#),
                ),
                AutoOperationKey::Fixed(key.into()),
                "node-media-none",
                &vm_id,
                None,
            )
            .await
            .expect("absent expected_generation accepts on a stopped VM");
        assert!(receipt.created);
        assert_eq!(receipt.operation_id.as_str(), "op-media-none");
        assert!(generation.get() > 5);
        let row: (Option<i64>, Option<i64>) = sqlx::query_as(
            "SELECT desired_generation, expected_generation FROM operations \
             WHERE operation_id = 'op-media-none'",
        )
        .fetch_one(&pool)
        .await
        .expect("read absent-generation operation");
        assert_eq!(
            row,
            (Some(generation.get() as i64), None,),
            "None must bind NULL in operations.expected_generation"
        );

        // Replay branches return before stopped/generation validation, so the
        // exact replay still succeeds after the VM starts running.
        sqlx::query(
            "UPDATE vm_observed_state SET runtime_status = 'Running', \
             observed_power_state = 'Running' WHERE vm_id = 'vm-media-none'",
        )
        .execute(&pool)
        .await
        .expect("mark vm running");
        let (replay, replay_generation) = repo
            .create_or_get_auto_generation_for_media_boot(
                &auto_media_boot_input(
                    "op-media-none-replay",
                    "AttachIsoMedia",
                    "vm-media-none",
                    Some(r#"{"attachment_id":"media-a"}"#),
                ),
                AutoOperationKey::Fixed(key.into()),
                "node-media-none",
                &vm_id,
                None,
            )
            .await
            .expect("exact None replay succeeds after state change");
        assert!(!replay.created);
        assert_eq!(replay.operation_id.as_str(), "op-media-none");
        assert_eq!(replay_generation, generation);

        // Replaying the same key with a different observation still conflicts
        // before validation because the recorded value is NULL.
        let changed = repo
            .create_or_get_auto_generation_for_media_boot(
                &auto_media_boot_input(
                    "op-media-none-changed",
                    "AttachIsoMedia",
                    "vm-media-none",
                    Some(r#"{"attachment_id":"media-a"}"#),
                ),
                AutoOperationKey::Fixed(key.into()),
                "node-media-none",
                &vm_id,
                Some(Generation::new(5)),
            )
            .await;
        assert!(
            matches!(changed, Err(StoreError::Conflict { ref reason, .. })
                if reason.contains("expected_generation")),
            "changed expected_generation must conflict: {changed:?}"
        );

        // A fresh None accept on the running VM must be rejected by the
        // transactional stopped fence rather than journaling.
        let running = repo
            .create_or_get_auto_generation_for_media_boot(
                &auto_media_boot_input(
                    "op-media-none-running",
                    "UpdateBootOrder",
                    "vm-media-none",
                    None,
                ),
                AutoOperationKey::Fixed("request:op-media-none-running".into()),
                "node-media-none",
                &vm_id,
                None,
            )
            .await;
        assert!(
            matches!(running, Err(StoreError::Conflict { ref reason, .. })
                if reason.contains("stopped")),
            "fresh None accept on running VM must fail stopped fence: {running:?}"
        );
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .expect("count operations");
        assert_eq!(count, 1);

        // Some(0) retains the explicit positive-generation refusal.
        let zero = repo
            .create_or_get_auto_generation_for_media_boot(
                &auto_media_boot_input("op-media-zero", "AttachIsoMedia", "vm-media-none", None),
                AutoOperationKey::Fixed("request:op-media-zero".into()),
                "node-media-none",
                &vm_id,
                Some(Generation::new(0)),
            )
            .await;
        assert!(
            matches!(zero, Err(StoreError::Conflict { ref reason, .. })
                if reason.contains("greater than zero")),
            "Some(0) must conflict: {zero:?}"
        );

        // None still requires a positive durable desired_generation even when
        // the VM is durably stopped.
        sqlx::query(
            "UPDATE vm_observed_state SET runtime_status = 'Stopped', \
             observed_power_state = 'Stopped' WHERE vm_id = 'vm-media-none'",
        )
        .execute(&pool)
        .await
        .expect("mark vm stopped");
        sqlx::query(
            "UPDATE vm_desired_state SET desired_generation = 0 WHERE vm_id = 'vm-media-none'",
        )
        .execute(&pool)
        .await
        .expect("zero desired generation");
        let nonpositive = repo
            .create_or_get_auto_generation_for_media_boot(
                &auto_media_boot_input(
                    "op-media-nonpositive",
                    "UpdateBootOrder",
                    "vm-media-none",
                    None,
                ),
                AutoOperationKey::Fixed("request:op-media-nonpositive".into()),
                "node-media-none",
                &vm_id,
                None,
            )
            .await;
        assert!(
            matches!(nonpositive, Err(StoreError::Conflict { ref reason, .. })
                if reason.contains("positive durable desired_generation")),
            "None must require positive durable desired_generation: {nonpositive:?}"
        );
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .expect("count operations");
        assert_eq!(count, 1);
    }

    // ---- #974 immutable-marker never-materialised boot-volume reclaim ----

    const MARKED_VM_ID: &str = "vm-marked-974";
    const MARKED_OP_ID: &str = "op-create-marked-974";
    const MARKED_VOLUME_ID: &str = "vol-boot-marked-974";
    const MARKED_NODE_ID: &str = "node-marked-974";

    async fn seed_marked_create_case(pool: &StorePool, operation_status: &str) {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'host-974', 'Node 974')",
        )
        .bind(MARKED_NODE_ID)
        .execute(pool)
        .await
        .expect("seed node");
        sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?, ?, ?)")
            .bind(MARKED_VM_ID)
            .bind(MARKED_NODE_ID)
            .bind(MARKED_VM_ID)
            .execute(pool)
            .await
            .expect("seed vm");
        sqlx::query(
            r#"INSERT INTO operations
               (operation_id, idempotency_key, resource_kind, resource_id,
                operation_type, status, requested_by, desired_generation,
                requested_at, created_at, updated_at)
               VALUES (?, ?, 'vm', ?, 'CreateVm', ?, 'tester', 1,
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .bind(MARKED_OP_ID)
        .bind(MARKED_OP_ID)
        .bind(MARKED_VM_ID)
        .bind(operation_status)
        .execute(pool)
        .await
        .expect("seed create operation");
        sqlx::query(
            "INSERT INTO volumes \
             (volume_id, node_id, display_name, owner_id, capacity_bytes, \
              storage_class, image_type, migratable) \
             VALUES (?, ?, 'boot', 'owner-974', 2147483648, 'local', 'raw', 0)",
        )
        .bind(MARKED_VOLUME_ID)
        .bind(MARKED_NODE_ID)
        .execute(pool)
        .await
        .expect("seed marked boot volume");
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, requested_by, \
              attached_vm_id, device_name, read_only, create_operation_id) \
             VALUES (?, 5, 'Pending', 'tester', ?, 'vda', 0, ?)",
        )
        .bind(MARKED_VOLUME_ID)
        .bind(MARKED_VM_ID)
        .bind(MARKED_OP_ID)
        .execute(pool)
        .await
        .expect("seed marked volume desired state");
    }

    fn marked_failure_input(error_code: &str) -> OperationStatusUpdateInput {
        OperationStatusUpdateInput {
            operation_id: OperationId::new(MARKED_OP_ID.to_string()).expect("operation id"),
            status: OperationStatus::Failed,
            error_code: Some(error_code.to_string()),
            error_message: Some("marked boot create failed".to_string()),
            observed_generation: None,
            updated_by: Some("tester".to_string()),
            updated_unix_ms: 2_000,
        }
    }

    async fn marked_vds_row(
        pool: &StorePool,
        volume_id: &str,
    ) -> (Option<String>, String, i64, Option<String>) {
        sqlx::query_as(
            "SELECT attached_vm_id, desired_status, desired_generation, create_operation_id \
             FROM volume_desired_state WHERE volume_id = ?",
        )
        .bind(volume_id)
        .fetch_one(pool)
        .await
        .expect("read volume desired state")
    }

    async fn reclaim_operations(
        pool: &StorePool,
        volume_id: &str,
    ) -> Vec<(
        String,
        String,
        String,
        String,
        Option<i64>,
        Option<i64>,
        Option<String>,
    )> {
        sqlx::query_as(
            "SELECT operation_id, resource_kind, operation_type, status, \
                    desired_generation, expected_generation, correlation_id \
             FROM operations WHERE resource_kind = 'volume' AND resource_id = ? \
               AND operation_type = 'DeleteVolume' ORDER BY operation_id",
        )
        .bind(volume_id)
        .fetch_all(pool)
        .await
        .expect("read reclaim operations")
    }

    #[tokio::test]
    async fn marked_create_failure_both_completions_reclaim_to_tombstone_and_deterministic_delete()
    {
        for (label, completion_kind, initial_status) in [
            ("complete_create_vm_failed", "vm", "Running"),
            ("complete_create_effect_failed", "effect", "Succeeded"),
        ] {
            let pool = create_test_pool().await;
            seed_marked_create_case(&pool, initial_status).await;
            // An unrelated unmarked Pending/unobserved attached boot row must
            // never be swept by the VM-wide legacy query once a marker exists.
            sqlx::query(
                "INSERT INTO volumes (volume_id, display_name, capacity_bytes) \
                 VALUES ('vol-unmarked-sibling', 'sibling', 1024)",
            )
            .execute(&pool)
            .await
            .expect("seed sibling volume");
            sqlx::query(
                "INSERT INTO volume_desired_state \
                 (volume_id, desired_generation, desired_status, attached_vm_id, device_name) \
                 VALUES ('vol-unmarked-sibling', 5, 'Pending', ?, 'vda')",
            )
            .bind(MARKED_VM_ID)
            .execute(&pool)
            .await
            .expect("seed sibling desired state");
            let repo = OperationRepository::new(pool.clone());
            let input = marked_failure_input("INVALID_REQUEST");
            let completion = if completion_kind == "vm" {
                repo.complete_create_vm_failed(&input, MARKED_VM_ID).await
            } else {
                repo.complete_create_effect_failed(&input, MARKED_VM_ID)
                    .await
            }
            .expect("create failure completion");
            assert!(completion.status_applied, "{label}: transition won");
            assert_eq!(completion.detached_volumes, 0, "{label}: no blind detach");
            assert_eq!(
                completion.reclaimed_volumes, 1,
                "{label}: marked row reclaimed"
            );
            assert_eq!(
                completion.create_reclaim,
                CreateReclaimOutcome::Reclaimed,
                "{label}: typed reclaimed outcome"
            );

            let (attached, status, generation, marker) =
                marked_vds_row(&pool, MARKED_VOLUME_ID).await;
            assert_eq!(attached, None, "{label}: failed VM attachment retired");
            assert_eq!(status, "Deleting", "{label}: Option A tombstone status");
            assert!(
                generation > 5,
                "{label}: fresh generation reserved: {generation}"
            );
            assert_eq!(
                marker.as_deref(),
                Some(MARKED_OP_ID),
                "{label}: marker kept"
            );

            let sibling = marked_vds_row(&pool, "vol-unmarked-sibling").await;
            assert_eq!(
                (sibling.0.as_deref(), sibling.1.as_str(), sibling.2),
                (Some(MARKED_VM_ID), "Pending", 5),
                "{label}: unmarked sibling survives untouched"
            );
            assert!(
                reclaim_operations(&pool, "vol-unmarked-sibling")
                    .await
                    .is_empty(),
                "{label}: no VM-wide delete"
            );

            let ops = reclaim_operations(&pool, MARKED_VOLUME_ID).await;
            assert_eq!(ops.len(), 1, "{label}: exactly one deterministic delete");
            let (op_id, kind, op_type, op_status, desired, expected, correlation) = &ops[0];
            assert_eq!(kind, "volume");
            assert_eq!(op_type, "DeleteVolume");
            assert_eq!(op_status, "Accepted");
            assert_eq!(*desired, Some(generation));
            assert_eq!(*expected, Some(5));
            assert_eq!(
                correlation.as_deref(),
                Some("create-reclaim:op=op-create-marked-974:vm=vm-marked-974")
            );
            let (key, requested_by): (String, Option<String>) = sqlx::query_as(
                "SELECT idempotency_key, requested_by FROM operations WHERE operation_id = ?",
            )
            .bind(op_id)
            .fetch_one(&pool)
            .await
            .expect("read reclaim op identity");
            assert_eq!(
                key,
                "create-reclaim:op-create-marked-974:vol-boot-marked-974"
            );
            assert_eq!(requested_by.as_deref(), Some(CREATE_RECLAIM_REQUESTED_BY));
            let (create_status, create_code): (String, Option<String>) =
                sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                    .bind(MARKED_OP_ID)
                    .fetch_one(&pool)
                    .await
                    .expect("read create operation");
            assert_eq!(create_status, "Failed");
            assert_eq!(create_code.as_deref(), Some("INVALID_REQUEST"));

            // Replay: no new generation, no second operation, no status rewrite.
            let replay = if completion_kind == "vm" {
                repo.complete_create_vm_failed(&input, MARKED_VM_ID).await
            } else {
                repo.complete_create_effect_failed(&input, MARKED_VM_ID)
                    .await
            }
            .expect("replay completion");
            assert!(!replay.status_applied, "{label}: replay is a status no-op");
            assert_eq!(replay.reclaimed_volumes, 0);
            assert_eq!(replay.detached_volumes, 0);
            let after = marked_vds_row(&pool, MARKED_VOLUME_ID).await;
            assert_eq!(
                after.2, generation,
                "{label}: replay does not bump generation"
            );
            assert_eq!(
                reclaim_operations(&pool, MARKED_VOLUME_ID).await.len(),
                1,
                "{label}: replay inserts no second delete"
            );
        }
    }

    /// Temp-file SQLite pool with the production pragma profile. An in-memory
    /// pool cannot exercise the cross-connection `BEGIN IMMEDIATE` lock that
    /// serializes two concurrent create-failure completions.
    async fn marked_reclaim_race_pool() -> (tempfile::TempDir, StorePool) {
        use std::str::FromStr as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let url = format!(
            "sqlite://{}",
            dir.path().join("marked-reclaim.db").display()
        );
        let options = sqlx::sqlite::SqliteConnectOptions::from_str(&url)
            .expect("sqlite options")
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
            .pragma("foreign_keys", "ON")
            .busy_timeout(std::time::Duration::from_secs(5));
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(2)
            .acquire_timeout(std::time::Duration::from_secs(10))
            .connect_with(options)
            .await
            .expect("race pool");
        crate::run_migrations(&pool, None)
            .await
            .expect("migrations");
        (dir, pool)
    }

    /// #974 lost-race regression: two real connections race to terminalize the
    /// same failed create and reclaim its marked boot volume. SQLite's
    /// `BEGIN IMMEDIATE` write lock plus the guarded status transition must let
    /// exactly one writer win; the loser must be a pure no-op that mints no
    /// generation, journals no second DeleteVolume, never detaches the row into
    /// a `Detached` orphan, and leaves one retained tombstone/delete operation.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn marked_reclaim_concurrent_create_failure_writers_serialize_single_reclaim() {
        const GENERATION_SEQUENCE_FLOOR: i64 = 9_000_000_000_000;
        let expected_generation = GENERATION_SEQUENCE_FLOOR + 1;

        for (label, completion_kind, initial_status) in [
            ("complete_create_vm_failed", "vm", "Running"),
            ("complete_create_effect_failed", "effect", "Succeeded"),
        ] {
            let (_dir, pool) = marked_reclaim_race_pool().await;
            seed_marked_create_case(&pool, initial_status).await;
            // Keep the durable sequence above wall-clock time so each
            // allocation is exactly +1; a duplicate reclaim bump would be
            // observable as +2.
            sqlx::query("UPDATE generation_sequence SET last_generation = ? WHERE singleton = 1")
                .bind(GENERATION_SEQUENCE_FLOOR)
                .execute(&pool)
                .await
                .expect("seed generation floor");

            let repo = OperationRepository::new(pool.clone());
            let input = marked_failure_input("INVALID_REQUEST");
            let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
            let mut handles = Vec::new();
            for _ in 0..2 {
                let repo = repo.clone();
                let input = input.clone();
                let barrier = std::sync::Arc::clone(&barrier);
                handles.push(tokio::spawn(async move {
                    barrier.wait().await;
                    // Rely on the pool's busy_timeout and transaction
                    // serialization: any database/commit error is a hard test
                    // failure, never an ambiguous whole-call retry.
                    if completion_kind == "vm" {
                        repo.complete_create_vm_failed(&input, MARKED_VM_ID)
                            .await
                            .expect("complete_create_vm_failed")
                    } else {
                        repo.complete_create_effect_failed(&input, MARKED_VM_ID)
                            .await
                            .expect("complete_create_effect_failed")
                    }
                }));
            }

            let mut completions = Vec::new();
            for handle in handles {
                completions.push(handle.await.expect("completion task"));
            }

            let winners: Vec<_> = completions
                .iter()
                .filter(|completion| completion.status_applied)
                .collect();
            let losers: Vec<_> = completions
                .iter()
                .filter(|completion| !completion.status_applied)
                .collect();
            assert_eq!(
                winners.len(),
                1,
                "{label}: exactly one terminal transition may win: {completions:?}"
            );
            assert_eq!(
                losers.len(),
                1,
                "{label}: exactly one writer observes replay/no-op: {completions:?}"
            );

            let winner = winners[0];
            assert_eq!(winner.detached_volumes, 0, "{label}: no blind detach");
            assert_eq!(
                winner.reclaimed_volumes, 1,
                "{label}: the winner journals the reclaim"
            );
            assert_eq!(
                winner.create_reclaim,
                CreateReclaimOutcome::Reclaimed,
                "{label}: winner outcome"
            );

            let loser = losers[0];
            assert_eq!(loser.detached_volumes, 0, "{label}: loser detaches nothing");
            assert_eq!(
                loser.reclaimed_volumes, 0,
                "{label}: loser journals no reclaim"
            );
            assert_eq!(
                loser.create_reclaim,
                CreateReclaimOutcome::NoMarker,
                "{label}: a losing writer observes only the guarded status no-op"
            );

            let (attached, status, generation, marker) =
                marked_vds_row(&pool, MARKED_VOLUME_ID).await;
            assert_eq!(
                attached, None,
                "{label}: failed VM attachment retired on the tombstone"
            );
            assert_eq!(
                status, "Deleting",
                "{label}: Option A tombstone retained, not Detached"
            );
            assert_eq!(
                marker.as_deref(),
                Some(MARKED_OP_ID),
                "{label}: immutable create marker kept"
            );
            assert_eq!(
                generation, expected_generation,
                "{label}: exactly one fresh generation bump, no second bump"
            );
            let detached_orphans: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM volume_desired_state \
                 WHERE volume_id = ? AND desired_status = 'Detached'",
            )
            .bind(MARKED_VOLUME_ID)
            .fetch_one(&pool)
            .await
            .expect("count detached rows");
            assert_eq!(
                detached_orphans, 0,
                "{label}: concurrent losers must not create a Detached orphan"
            );

            let ops = reclaim_operations(&pool, MARKED_VOLUME_ID).await;
            assert_eq!(
                ops.len(),
                1,
                "{label}: exactly one deterministic DeleteVolume operation"
            );
            let (op_id, kind, op_type, op_status, desired, expected, correlation) = &ops[0];
            assert_eq!(kind, "volume", "{label}: reclaim resource kind");
            assert_eq!(op_type, "DeleteVolume", "{label}: reclaim operation type");
            assert_eq!(op_status, "Accepted", "{label}: reclaim starts Accepted");
            assert_eq!(
                *desired,
                Some(expected_generation),
                "{label}: reclaim consumes the one fresh generation"
            );
            assert_eq!(
                *expected,
                Some(5),
                "{label}: reclaim anchors the pre-reclaim generation"
            );
            assert_eq!(
                correlation.as_deref(),
                Some("create-reclaim:op=op-create-marked-974:vm=vm-marked-974"),
                "{label}: deterministic reclaim correlation"
            );
            let (key, requested_by): (String, Option<String>) = sqlx::query_as(
                "SELECT idempotency_key, requested_by FROM operations WHERE operation_id = ?",
            )
            .bind(op_id)
            .fetch_one(&pool)
            .await
            .expect("read reclaim identity");
            assert_eq!(
                key,
                create_reclaim_idempotency_key(MARKED_OP_ID, MARKED_VOLUME_ID),
                "{label}: stable deterministic reclaim key"
            );
            assert_eq!(
                requested_by.as_deref(),
                Some(CREATE_RECLAIM_REQUESTED_BY),
                "{label}: reclaim audit requester"
            );
            let duplicate_keys: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE idempotency_key = ?")
                    .bind(&key)
                    .fetch_one(&pool)
                    .await
                    .expect("count deterministic key");
            assert_eq!(
                duplicate_keys, 1,
                "{label}: no duplicate deterministic key/orphan operation"
            );

            let sequence_after: i64 = sqlx::query_scalar(
                "SELECT last_generation FROM generation_sequence WHERE singleton = 1",
            )
            .fetch_one(&pool)
            .await
            .expect("read generation sequence");
            assert_eq!(
                sequence_after, expected_generation,
                "{label}: no second generation was reserved"
            );
            let (create_status, create_code): (String, Option<String>) =
                sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                    .bind(MARKED_OP_ID)
                    .fetch_one(&pool)
                    .await
                    .expect("read create operation");
            assert_eq!(create_status, "Failed", "{label}: create terminal status");
            assert_eq!(
                create_code.as_deref(),
                Some("INVALID_REQUEST"),
                "{label}: create failure code"
            );

            // Complete the journaled DeleteVolume through the existing
            // lifecycle; the Option A row remains a tombstone and the view
            // excludes it while the physical row is retained (no hard delete).
            let reclaim_desired = ops[0].4.expect("reclaim desired generation");
            let mutated = repo
                .complete_volume_mutation_succeeded(
                    &OperationStatusUpdateInput {
                        operation_id: OperationId::new(op_id.clone()).expect("op id"),
                        status: OperationStatus::Succeeded,
                        error_code: None,
                        error_message: None,
                        observed_generation: Some(Generation::new(
                            u64::try_from(reclaim_desired).expect("positive"),
                        )),
                        updated_by: Some("tester".to_string()),
                        updated_unix_ms: 5_000,
                    },
                    "DeleteVolume",
                    MARKED_VOLUME_ID,
                    Some(Generation::new(
                        u64::try_from(reclaim_desired).expect("positive"),
                    )),
                    "Available",
                )
                .await
                .expect("complete DeleteVolume");
            assert!(mutated, "{label}: DeleteVolume completion applied");
            let tombstone = marked_vds_row(&pool, MARKED_VOLUME_ID).await;
            assert_eq!(
                tombstone.1, "Deleting",
                "{label}: Option A tombstone status retained"
            );
            assert_eq!(
                tombstone.2, expected_generation,
                "{label}: tombstone generation retained"
            );
            let volume_exists: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = ?")
                    .bind(MARKED_VOLUME_ID)
                    .fetch_one(&pool)
                    .await
                    .expect("count volume row");
            assert_eq!(
                volume_exists, 1,
                "{label}: tombstone row retained, not hard-deleted"
            );
            let live: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM live_volumes WHERE volume_id = ?")
                    .bind(MARKED_VOLUME_ID)
                    .fetch_one(&pool)
                    .await
                    .expect("count live volumes");
            assert_eq!(
                live, 0,
                "{label}: succeeded DeleteVolume excludes tombstone from live_volumes"
            );
        }
    }

    #[tokio::test]
    async fn marked_reclaim_existing_exact_operation_replays_without_bump() {
        let pool = create_test_pool().await;
        seed_marked_create_case(&pool, "Running").await;
        sqlx::query(
            "UPDATE volume_desired_state \
             SET desired_generation = 9, desired_status = 'Deleting', attached_vm_id = NULL \
             WHERE volume_id = ?",
        )
        .bind(MARKED_VOLUME_ID)
        .execute(&pool)
        .await
        .expect("seed tombstone");
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
              status, requested_by, desired_generation, expected_generation, correlation_id) \
             VALUES ('op-existing-reclaim', 'create-reclaim:op-create-marked-974:vol-boot-marked-974', \
                     'volume', ?, 'DeleteVolume', 'Accepted', 'orchestrator', 9, 5, \
                     'create-reclaim:op=op-create-marked-974:vm=vm-marked-974')",
        )
        .bind(MARKED_VOLUME_ID)
        .execute(&pool)
        .await
        .expect("seed existing reclaim operation");
        let repo = OperationRepository::new(pool.clone());
        let completion = repo
            .complete_create_vm_failed(&marked_failure_input("INVALID_REQUEST"), MARKED_VM_ID)
            .await
            .expect("completion replay");
        assert!(completion.status_applied);
        assert_eq!(completion.detached_volumes, 0);
        assert_eq!(completion.reclaimed_volumes, 0);
        assert_eq!(completion.create_reclaim, CreateReclaimOutcome::Replayed);
        let row = marked_vds_row(&pool, MARKED_VOLUME_ID).await;
        assert_eq!(row.1, "Deleting");
        assert_eq!(
            row.2, 9,
            "existing exact operation replay must not bump generation"
        );
        assert_eq!(reclaim_operations(&pool, MARKED_VOLUME_ID).await.len(), 1);
    }

    #[tokio::test]
    async fn marked_reclaim_marker_trigger_is_immutable_and_rollback_writes_no_marker() {
        let pool = create_test_pool().await;
        seed_marked_create_case(&pool, "Running").await;
        for (label, sql) in [
            ("update", "UPDATE volume_desired_state SET create_operation_id = 'op-other' WHERE volume_id = 'vol-boot-marked-974'"),
            ("clear", "UPDATE volume_desired_state SET create_operation_id = NULL WHERE volume_id = 'vol-boot-marked-974'"),
        ] {
            let result = sqlx::query(sql).execute(&pool).await;
            assert!(result.is_err(), "{label}: marker mutation must abort");
        }
        sqlx::query(
            "INSERT INTO volumes (volume_id, display_name, capacity_bytes) \
             VALUES ('vol-legacy-null', 'legacy', 1024)",
        )
        .execute(&pool)
        .await
        .expect("seed legacy volume");
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, device_name) \
             VALUES ('vol-legacy-null', 5, 'Pending', 'vda')",
        )
        .execute(&pool)
        .await
        .expect("seed legacy desired state");
        let backfill = sqlx::query(
            "UPDATE volume_desired_state SET create_operation_id = 'op-backfill' \
             WHERE volume_id = 'vol-legacy-null'",
        )
        .execute(&pool)
        .await;
        assert!(backfill.is_err(), "NULL -> non-NULL backfill must abort");

        // Same-transaction rollback: a marker written then rolled back leaves no row.
        let mut tx = pool.begin().await.expect("begin");
        sqlx::query(
            "INSERT INTO volumes (volume_id, display_name, capacity_bytes) \
             VALUES ('vol-rolled-back', 'rolled', 1024)",
        )
        .execute(&mut *tx)
        .await
        .expect("insert rollback volume");
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, device_name, create_operation_id) \
             VALUES ('vol-rolled-back', 1, 'Pending', 'vda', 'op-rolled-back')",
        )
        .execute(&mut *tx)
        .await
        .expect("insert rollback marked desired state");
        tx.rollback().await.expect("rollback");
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM volume_desired_state WHERE create_operation_id = 'op-rolled-back'",
        )
        .fetch_one(&pool)
        .await
        .expect("count rolled back marker");
        assert_eq!(count, 0, "rolled-back create writes no marker");
    }

    #[tokio::test]
    async fn marked_reclaim_any_lease_state_vetoes_and_remains_untouched() {
        let cases: [(&str, &str, bool, Option<i64>); 8] = [
            ("held", "held", false, None),
            ("expired_held", "held", false, Some(1)),
            ("handoff_prepared", "handoff_prepared", false, None),
            ("handoff_active", "handoff_active", false, None),
            ("fenced", "fenced", false, None),
            ("suspect", "suspect", false, None),
            ("released", "held", true, None),
            ("historical", "fenced", true, None),
        ];
        for (label, state, released, expires_override) in cases {
            let pool = create_test_pool().await;
            seed_marked_create_case(&pool, "Running").await;
            sqlx::query(
                "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-lease-dest', 'h2', 'Dest')",
            )
            .execute(&pool)
            .await
            .expect("seed destination node");
            let expires = expires_override.unwrap_or(9_999_999_999_999);
            let handoff_dest: Option<&str> = if state == "handoff_prepared" {
                Some("node-lease-dest")
            } else {
                None
            };
            let handoff_epoch: Option<i64> = if state == "handoff_prepared" {
                Some(2)
            } else {
                None
            };
            let released_ms: Option<i64> = if released { Some(3) } else { None };
            sqlx::query(
                "INSERT INTO volume_lease \
                 (volume_id, owner_node_id, epoch, state, operation_id, purpose, \
                  acquired_unix_ms, renewed_unix_ms, expires_unix_ms, released_unix_ms, \
                  release_reason, handoff_destination_node_id, handoff_epoch) \
                 VALUES (?, ?, 1, ?, 'op-lease-974', 'write', 1, 1, ?, ?, ?, ?, ?)",
            )
            .bind(MARKED_VOLUME_ID)
            .bind(MARKED_NODE_ID)
            .bind(state)
            .bind(expires)
            .bind(released_ms)
            .bind(if released { Some("history") } else { None })
            .bind(handoff_dest)
            .bind(handoff_epoch)
            .execute(&pool)
            .await
            .expect("seed lease row");
            let lease_before: (String, i64, Option<i64>, Option<String>) = sqlx::query_as(
                "SELECT state, epoch, released_unix_ms, release_reason \
                 FROM volume_lease WHERE volume_id = ?",
            )
            .bind(MARKED_VOLUME_ID)
            .fetch_one(&pool)
            .await
            .expect("read lease before");
            let repo = OperationRepository::new(pool.clone());
            let completion = repo
                .complete_create_vm_failed(&marked_failure_input("INVALID_REQUEST"), MARKED_VM_ID)
                .await
                .expect("completion");
            assert_eq!(
                completion.create_reclaim,
                CreateReclaimOutcome::Retained(CreateReclaimRetentionReason::LeasePresent),
                "{label}: any lease row vetoes automatic reclaim"
            );
            assert_eq!(completion.detached_volumes, 0, "{label}: no blind detach");
            assert_eq!(completion.reclaimed_volumes, 0);
            let row = marked_vds_row(&pool, MARKED_VOLUME_ID).await;
            assert_eq!(
                (row.0.as_deref(), row.1.as_str(), row.2),
                (Some(MARKED_VM_ID), "Pending", 5),
                "{label}: veto leaves VDS untouched"
            );
            assert!(
                reclaim_operations(&pool, MARKED_VOLUME_ID).await.is_empty(),
                "{label}: no delete operation"
            );
            let lease_after: (String, i64, Option<i64>, Option<String>) = sqlx::query_as(
                "SELECT state, epoch, released_unix_ms, release_reason \
                 FROM volume_lease WHERE volume_id = ?",
            )
            .bind(MARKED_VOLUME_ID)
            .fetch_one(&pool)
            .await
            .expect("read lease after");
            assert_eq!(lease_after, lease_before, "{label}: lease row untouched");
        }
    }

    #[tokio::test]
    async fn marked_reclaim_retention_and_provenance_guards_fail_closed() {
        // BOOT_DID_NOT_EXECUTE retention.
        {
            let pool = create_test_pool().await;
            seed_marked_create_case(&pool, "Running").await;
            let repo = OperationRepository::new(pool.clone());
            let completion = repo
                .complete_create_vm_failed(
                    &marked_failure_input(BOOT_DID_NOT_EXECUTE_ERROR_CODE),
                    MARKED_VM_ID,
                )
                .await
                .expect("completion");
            assert_eq!(
                completion.create_reclaim,
                CreateReclaimOutcome::Retained(CreateReclaimRetentionReason::BootDidNotExecute)
            );
            assert_eq!(completion.detached_volumes, 0);
            let row = marked_vds_row(&pool, MARKED_VOLUME_ID).await;
            assert_eq!((row.1.as_str(), row.2), ("Pending", 5));
            assert!(reclaim_operations(&pool, MARKED_VOLUME_ID).await.is_empty());
        }

        // Materialised VM outcome veto.
        for (label, runtime, power) in [
            ("running-runtime", "Running", None),
            ("completed-power", "Stopped", Some("Stopped")),
            ("deleted-runtime-allows", "Deleted", Some("Stopped")),
        ] {
            let pool = create_test_pool().await;
            seed_marked_create_case(&pool, "Running").await;
            sqlx::query(
                "INSERT INTO vm_observed_state \
                 (vm_id, observed_generation, runtime_status, health_status, observed_power_state) \
                 VALUES (?, 1, ?, 'Healthy', ?)",
            )
            .bind(MARKED_VM_ID)
            .bind(runtime)
            .bind(power)
            .execute(&pool)
            .await
            .expect("seed vm observed");
            let repo = OperationRepository::new(pool.clone());
            let completion = repo
                .complete_create_vm_failed(&marked_failure_input("INVALID_REQUEST"), MARKED_VM_ID)
                .await
                .expect("completion");
            if label == "deleted-runtime-allows" {
                assert_eq!(completion.create_reclaim, CreateReclaimOutcome::Reclaimed);
            } else {
                assert_eq!(
                    completion.create_reclaim,
                    CreateReclaimOutcome::Retained(
                        CreateReclaimRetentionReason::MaterialisedOutcome
                    ),
                    "{label}"
                );
                assert_eq!(
                    completion.detached_volumes, 0,
                    "{label}: no fallback detach"
                );
                assert!(reclaim_operations(&pool, MARKED_VOLUME_ID).await.is_empty());
            }
        }

        // Guard failures retain without falling back to blind detach/delete.
        for (label, setup_sql, expected) in [
            (
                "unsupported-backend",
                "UPDATE volumes SET storage_class = 'ceph' WHERE volume_id = 'vol-boot-marked-974'",
                CreateReclaimRetentionReason::UnsupportedBackend,
            ),
            (
                "unsafe-owner",
                "UPDATE volumes SET owner_id = NULL WHERE volume_id = 'vol-boot-marked-974'",
                CreateReclaimRetentionReason::UnprovenProvenance,
            ),
            (
                "non-boot-kind",
                "UPDATE volumes SET volume_kind = 'data' WHERE volume_id = 'vol-boot-marked-974'",
                CreateReclaimRetentionReason::UnprovenProvenance,
            ),
            (
                "wrong-device",
                "UPDATE volume_desired_state SET device_name = 'vdb' WHERE volume_id = 'vol-boot-marked-974'",
                CreateReclaimRetentionReason::MarkerMismatch,
            ),
            (
                "missing-node",
                "UPDATE nodes SET removed_at = '2026-01-01T00:00:00Z' WHERE node_id = 'node-marked-974'",
                CreateReclaimRetentionReason::NodeUnavailable,
            ),
            (
                "enabled-backup-schedule",
                "INSERT INTO backup_schedules \
                 (schedule_id, vm_id, volume_id, name, cron_expression, enabled) \
                 VALUES ('sched-974', 'vm-marked-974', 'vol-boot-marked-974', 'daily', '0 0 * * *', 1)",
                CreateReclaimRetentionReason::EnabledBackupSchedule,
            ),
            (
                "competing-operation",
                "INSERT INTO operations \
                 (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status) \
                 VALUES ('op-competing-974', 'op-competing-974', 'volume', 'vol-boot-marked-974', \
                         'SnapshotVolume', 'Running')",
                CreateReclaimRetentionReason::CompetingOperation,
            ),
            (
                "other-vm-attachment",
                "INSERT INTO volume_observed_state \
                 (volume_id, observed_generation, runtime_status, health_status, attached_vm_id) \
                 VALUES ('vol-boot-marked-974', 5, 'Attached', 'healthy', 'vm-other')",
                CreateReclaimRetentionReason::OtherVmAttachment,
            ),
        ] {
            let pool = create_test_pool().await;
            seed_marked_create_case(&pool, "Running").await;
            if label == "other-vm-attachment" {
                sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-other', 'other')")
                    .execute(&pool)
                    .await
                    .expect("seed other vm");
            }
            sqlx::query(setup_sql).execute(&pool).await.expect("mutate guard case");
            let repo = OperationRepository::new(pool.clone());
            let completion = repo
                .complete_create_vm_failed(&marked_failure_input("INVALID_REQUEST"), MARKED_VM_ID)
                .await
                .expect("completion");
            assert_eq!(
                completion.create_reclaim,
                CreateReclaimOutcome::Retained(expected),
                "{label}: expected typed retention"
            );
            assert_eq!(completion.detached_volumes, 0, "{label}: no blind detach");
            assert_eq!(completion.reclaimed_volumes, 0, "{label}: no delete row");
            let row = marked_vds_row(&pool, MARKED_VOLUME_ID).await;
            assert_eq!(
                (row.1.as_str(), row.2),
                ("Pending", 5),
                "{label}: VDS untouched"
            );
            assert!(
                reclaim_operations(&pool, MARKED_VOLUME_ID).await.is_empty(),
                "{label}: no delete operation"
            );
        }

        // A completion for a different VM (or a mutated creating-operation
        // resource) never wins the guarded status transition and therefore
        // performs no reclaim/detach side effect.
        {
            let pool = create_test_pool().await;
            seed_marked_create_case(&pool, "Running").await;
            sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-other', 'other')")
                .execute(&pool)
                .await
                .expect("seed other vm");
            let repo = OperationRepository::new(pool.clone());
            let completion = repo
                .complete_create_vm_failed(&marked_failure_input("INVALID_REQUEST"), "vm-other")
                .await
                .expect("wrong vm completion");
            assert!(!completion.status_applied);
            assert_eq!(completion.reclaimed_volumes, 0);
            assert_eq!(completion.detached_volumes, 0);
            assert!(reclaim_operations(&pool, MARKED_VOLUME_ID).await.is_empty());
            let row = marked_vds_row(&pool, MARKED_VOLUME_ID).await;
            assert_eq!((row.1.as_str(), row.2), ("Pending", 5));
        }

        // Ambiguous marker (two rows share the create marker) fails closed.
        {
            let pool = create_test_pool().await;
            seed_marked_create_case(&pool, "Running").await;
            sqlx::query(
                "INSERT INTO volumes (volume_id, display_name, capacity_bytes) \
                 VALUES ('vol-second-marked', 'second', 1024)",
            )
            .execute(&pool)
            .await
            .expect("seed second volume");
            sqlx::query(
                "INSERT INTO volume_desired_state \
                 (volume_id, desired_generation, desired_status, attached_vm_id, device_name, create_operation_id) \
                 VALUES ('vol-second-marked', 5, 'Pending', ?, 'vda', ?)",
            )
            .bind(MARKED_VM_ID)
            .bind(MARKED_OP_ID)
            .execute(&pool)
            .await
            .expect("seed second marker");
            let repo = OperationRepository::new(pool.clone());
            let completion = repo
                .complete_create_vm_failed(&marked_failure_input("INVALID_REQUEST"), MARKED_VM_ID)
                .await
                .expect("completion");
            assert_eq!(
                completion.create_reclaim,
                CreateReclaimOutcome::Retained(CreateReclaimRetentionReason::AmbiguousMarker)
            );
            assert_eq!(completion.detached_volumes, 0);
            assert!(reclaim_operations(&pool, MARKED_VOLUME_ID).await.is_empty());
            assert!(reclaim_operations(&pool, "vol-second-marked")
                .await
                .is_empty());
        }
    }

    #[tokio::test]
    async fn marked_reclaim_delete_vm_ordering_and_live_volume_tombstone() {
        // DeleteVm-first: #792 detaches at a new generation, marker survives,
        // later correction journals once from the detached current generation.
        {
            let pool = create_test_pool().await;
            seed_marked_create_case(&pool, "Running").await;
            sqlx::query(
                "INSERT INTO operations \
                 (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
                  status, requested_by, desired_generation) \
                 VALUES ('op-delete-vm-first', 'op-delete-vm-first', 'vm', ?, 'DeleteVm', \
                         'Running', 'tester', 1)",
            )
            .bind(MARKED_VM_ID)
            .execute(&pool)
            .await
            .expect("seed DeleteVm operation");
            let repo = OperationRepository::new(pool.clone());
            let delete_input = OperationStatusUpdateInput {
                operation_id: OperationId::new("op-delete-vm-first".to_string())
                    .expect("operation id"),
                status: OperationStatus::Succeeded,
                error_code: None,
                error_message: None,
                observed_generation: None,
                updated_by: Some("tester".to_string()),
                updated_unix_ms: 3_000,
            };
            let detached = repo
                .complete_delete_vm_succeeded(&delete_input, MARKED_VM_ID)
                .await
                .expect("DeleteVm completion");
            assert_eq!(detached, 1, "DeleteVm #792 detach-and-retain");
            let detached_row = marked_vds_row(&pool, MARKED_VOLUME_ID).await;
            assert_eq!(detached_row.0, None);
            assert_eq!(detached_row.1, "Detached");
            assert!(detached_row.2 > 5);
            assert_eq!(
                detached_row.3.as_deref(),
                Some(MARKED_OP_ID),
                "marker survives #792 detach"
            );
            let detached_generation = detached_row.2;

            let completion = repo
                .complete_create_vm_failed(&marked_failure_input("INVALID_REQUEST"), MARKED_VM_ID)
                .await
                .expect("create correction after DeleteVm");
            assert_eq!(completion.create_reclaim, CreateReclaimOutcome::Reclaimed);
            let row = marked_vds_row(&pool, MARKED_VOLUME_ID).await;
            assert_eq!(row.1, "Deleting");
            assert!(row.2 > detached_generation);
            let ops = reclaim_operations(&pool, MARKED_VOLUME_ID).await;
            assert_eq!(ops.len(), 1);
            assert_eq!(
                ops[0].5,
                Some(detached_generation),
                "reclaim uses DeleteVm's current detached generation as expected_generation"
            );
        }

        // Reclaim-first: an observed attachment still makes DeleteVm touch the
        // row, but it must recognize the exact create-reclaim tombstone and
        // never overwrite status/generation or duplicate DeleteVolume.
        {
            let pool = create_test_pool().await;
            seed_marked_create_case(&pool, "Running").await;
            sqlx::query(
                "INSERT INTO volume_observed_state \
                 (volume_id, observed_generation, runtime_status, health_status, attached_vm_id) \
                 VALUES (?, 5, 'Attached', 'healthy', ?)",
            )
            .bind(MARKED_VOLUME_ID)
            .bind(MARKED_VM_ID)
            .execute(&pool)
            .await
            .expect("seed same-VM observed attachment evidence");
            let repo = OperationRepository::new(pool.clone());
            let completion = repo
                .complete_create_vm_failed(&marked_failure_input("INVALID_REQUEST"), MARKED_VM_ID)
                .await
                .expect("create correction before DeleteVm");
            assert_eq!(completion.create_reclaim, CreateReclaimOutcome::Reclaimed);
            let before = marked_vds_row(&pool, MARKED_VOLUME_ID).await;
            assert_eq!(before.1, "Deleting");
            let ops_before = reclaim_operations(&pool, MARKED_VOLUME_ID).await;
            assert_eq!(ops_before.len(), 1);

            sqlx::query(
                "INSERT INTO operations \
                 (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
                  status, requested_by, desired_generation) \
                 VALUES ('op-delete-vm-after', 'op-delete-vm-after', 'vm', ?, 'DeleteVm', \
                         'Running', 'tester', 1)",
            )
            .bind(MARKED_VM_ID)
            .execute(&pool)
            .await
            .expect("seed DeleteVm operation");
            let delete_input = OperationStatusUpdateInput {
                operation_id: OperationId::new("op-delete-vm-after".to_string())
                    .expect("operation id"),
                status: OperationStatus::Succeeded,
                error_code: None,
                error_message: None,
                observed_generation: None,
                updated_by: Some("tester".to_string()),
                updated_unix_ms: 4_000,
            };
            let detached = repo
                .complete_delete_vm_succeeded(&delete_input, MARKED_VM_ID)
                .await
                .expect("DeleteVm after reclaim");
            assert_eq!(detached, 0, "tombstone is recognized, not re-detached");
            let after = marked_vds_row(&pool, MARKED_VOLUME_ID).await;
            assert_eq!(
                after.1, "Deleting",
                "DeleteVm must not overwrite tombstone status"
            );
            assert_eq!(
                after.2, before.2,
                "DeleteVm must not bump or overwrite tombstone generation"
            );
            assert_eq!(
                reclaim_operations(&pool, MARKED_VOLUME_ID).await.len(),
                1,
                "DeleteVm must not duplicate DeleteVolume"
            );

            // Complete the journaled DeleteVolume through the existing
            // lifecycle; Option A retains the row as tombstone and excludes it
            // from live_volumes.
            let op_id = ops_before[0].0.clone();
            let reclaim_desired = ops_before[0].4.expect("desired generation");
            let mutated = repo
                .complete_volume_mutation_succeeded(
                    &OperationStatusUpdateInput {
                        operation_id: OperationId::new(op_id).expect("op id"),
                        status: OperationStatus::Succeeded,
                        error_code: None,
                        error_message: None,
                        observed_generation: Some(Generation::new(
                            u64::try_from(reclaim_desired).expect("positive"),
                        )),
                        updated_by: Some("tester".to_string()),
                        updated_unix_ms: 5_000,
                    },
                    "DeleteVolume",
                    MARKED_VOLUME_ID,
                    Some(Generation::new(
                        u64::try_from(reclaim_desired).expect("positive"),
                    )),
                    "Available",
                )
                .await
                .expect("complete DeleteVolume");
            assert!(mutated);
            let tombstone = marked_vds_row(&pool, MARKED_VOLUME_ID).await;
            assert_eq!(
                tombstone.1, "Deleting",
                "Option A tombstone status retained"
            );
            let volume_exists: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = ?")
                    .bind(MARKED_VOLUME_ID)
                    .fetch_one(&pool)
                    .await
                    .expect("count volumes row");
            assert_eq!(volume_exists, 1, "volumes row retained, not hard-deleted");
            let live: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM live_volumes WHERE volume_id = ?")
                    .bind(MARKED_VOLUME_ID)
                    .fetch_one(&pool)
                    .await
                    .expect("count live volumes");
            assert_eq!(
                live, 0,
                "succeeded DeleteVolume excludes tombstone from live_volumes"
            );
        }
    }

    #[tokio::test]
    async fn partial_materialisation_routes_through_journaled_delete_and_failed_delete_retains_repair_signal(
    ) {
        let pool = create_test_pool().await;
        seed_marked_create_case(&pool, "Running").await;
        sqlx::query(
            "INSERT INTO volume_observed_state \
             (volume_id, observed_generation, runtime_status, health_status, attached_vm_id, device_path) \
             VALUES (?, 5, 'Attached', 'healthy', ?, '/run/chv/vol-boot-marked-974.img')",
        )
        .bind(MARKED_VOLUME_ID)
        .bind(MARKED_VM_ID)
        .execute(&pool)
        .await
        .expect("seed partial materialisation observation");
        let repo = OperationRepository::new(pool.clone());
        let completion = repo
            .complete_create_vm_failed(&marked_failure_input("RESOURCE_EXHAUSTED"), MARKED_VM_ID)
            .await
            .expect("completion");
        assert_eq!(
            completion.create_reclaim,
            CreateReclaimOutcome::Reclaimed,
            "same-VM observed/handle evidence still journals the destroy"
        );
        let row = marked_vds_row(&pool, MARKED_VOLUME_ID).await;
        assert_eq!(row.1, "Deleting");
        let ops = reclaim_operations(&pool, MARKED_VOLUME_ID).await;
        assert_eq!(ops.len(), 1);

        // A refused/failed destroy leaves the tombstone and failed operation
        // visible for retry/repair; no row is hard-deleted or marked Succeeded.
        let failed = repo
            .complete_if_active(&OperationStatusUpdateInput {
                operation_id: OperationId::new(ops[0].0.clone()).expect("op id"),
                status: OperationStatus::Failed,
                error_code: Some("LEASED".to_string()),
                error_message: Some("open session refused".to_string()),
                observed_generation: None,
                updated_by: Some("tester".to_string()),
                updated_unix_ms: 6_000,
            })
            .await
            .expect("mark failed");
        assert!(failed);
        let after = marked_vds_row(&pool, MARKED_VOLUME_ID).await;
        assert_eq!(
            after.1, "Deleting",
            "failed destroy retains repair-visible tombstone"
        );
        let volume_exists: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = ?")
                .bind(MARKED_VOLUME_ID)
                .fetch_one(&pool)
                .await
                .expect("count volume");
        assert_eq!(volume_exists, 1);
        let live: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM live_volumes WHERE volume_id = ?")
            .bind(MARKED_VOLUME_ID)
            .fetch_one(&pool)
            .await
            .expect("count live");
        assert_eq!(
            live, 1,
            "failed DeleteVolume does not hide the repair-visible volume"
        );
    }

    #[tokio::test]
    async fn pre_marker_legacy_boot_volume_keeps_1015_release_without_delete_operation() {
        let pool = create_test_pool().await;
        seed_create_failed_case(&pool, "Running").await;
        seed_create_attached_volume(&pool, "vol-boot-failed", "Pending").await;
        let repo = OperationRepository::new(pool.clone());
        let completion = repo
            .complete_create_vm_failed(&create_failure_input(), CREATE_VM_ID)
            .await
            .expect("completion");
        assert_eq!(completion.create_reclaim, CreateReclaimOutcome::NoMarker);
        assert_eq!(
            completion.detached_volumes, 1,
            "legacy #1015 release unchanged"
        );
        assert_eq!(completion.reclaimed_volumes, 0);
        assert!(
            reclaim_operations(&pool, "vol-boot-failed")
                .await
                .is_empty(),
            "pre-marker row never uses the new delete path"
        );
        let row = marked_vds_row(&pool, "vol-boot-failed").await;
        assert_eq!(row.1, "Detached");
        assert_eq!(row.3, None, "no marker backfilled");
    }
}
