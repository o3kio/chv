use crate::audit_outbox::{enqueue_adopted_row, AuditOutboxInsert};
use crate::operations::{correlation_target_vm, identity_less_source_nodes_for_vm_in};
use crate::{StoreError, StorePool};
use chv_controlplane_types::domain::{Generation, NodeId, NodeState, OperationStatus, ResourceId};
use sqlx::Row;
use std::collections::HashMap;

const UPSERT_NODE_OBSERVED_STATE_SQL: &str = r#"
INSERT INTO node_observed_state (
    node_id,
    observed_generation,
    observed_state,
    health_status,
    runtime_status,
    state_reason,
    entered_at,
    observed_at,
    updated_at,
    last_seen_at
)
VALUES (
    $1,
    $2,
    $3,
    $4,
    $5,
    $6,
    CASE WHEN $7 IS NULL THEN NULL ELSE strftime('%Y-%m-%dT%H:%M:%SZ', $7 / 1000.0, 'unixepoch') END,
    strftime('%Y-%m-%dT%H:%M:%SZ', $8 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $8 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
)
ON CONFLICT (node_id) DO UPDATE SET
    observed_generation = EXCLUDED.observed_generation,
    observed_state = EXCLUDED.observed_state,
    health_status = EXCLUDED.health_status,
    runtime_status = EXCLUDED.runtime_status,
    state_reason = EXCLUDED.state_reason,
    entered_at = EXCLUDED.entered_at,
    observed_at = EXCLUDED.observed_at,
    updated_at = EXCLUDED.updated_at,
    last_seen_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
"#;

const UPSERT_VM_OBSERVED_STATE_SQL: &str = r#"
INSERT INTO vm_observed_state (
    vm_id,
    observed_generation,
    runtime_status,
    health_status,
    node_id,
    cloud_hypervisor_pid,
    api_socket_path,
    last_transition_at,
    last_error,
    observed_at,
    updated_at,
    observed_power_state,
    memory_actual_bytes
)
SELECT
    $1,
    $2,
    $3,
    $4,
    $5,
    $6,
    $7,
    CASE WHEN $8 IS NULL THEN NULL ELSE strftime('%Y-%m-%dT%H:%M:%SZ', $8 / 1000.0, 'unixepoch') END,
    $9,
    strftime('%Y-%m-%dT%H:%M:%SZ', $10 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $10 / 1000.0, 'unixepoch'),
    $11,
    $12
WHERE NOT EXISTS (
    -- #855: a succeeded `DeleteVm` is an internal tombstone whose observed
    -- row was stamped `Deleted` when the delete completed. Agent telemetry
    -- is at-least-once and may report state captured before the delete, so
    -- a report arriving after completion must not resurrect the tombstone
    -- (or create a fresh `Running` row when none existed). The condition is
    -- the `live_vms` (migration 0072) succeeded-delete predicate, but with
    -- the `vms` row required so an unknown vm_id still reaches the INSERT
    -- and surfaces the FK/`NotFound` error asserted by
    -- `test_telemetry_no_fabrication`.
    SELECT 1
    FROM vms v
    WHERE v.vm_id = $1
      AND NOT EXISTS (SELECT 1 FROM live_vms lv WHERE lv.vm_id = v.vm_id)
)
ON CONFLICT (vm_id) DO UPDATE SET
    observed_generation = EXCLUDED.observed_generation,
    runtime_status = EXCLUDED.runtime_status,
    health_status = EXCLUDED.health_status,
    node_id = EXCLUDED.node_id,
    cloud_hypervisor_pid = EXCLUDED.cloud_hypervisor_pid,
    api_socket_path = EXCLUDED.api_socket_path,
    last_transition_at = EXCLUDED.last_transition_at,
    last_error = EXCLUDED.last_error,
    observed_at = EXCLUDED.observed_at,
    updated_at = EXCLUDED.updated_at,
    -- #1249 review: an unavailable/unknown adapter probe arrives as NULL
    -- (or empty/unknown, normalized to NULL by telemetry) and must clear the
    -- explicit observation so a stale Running can never authorize NMI.
    observed_power_state = EXCLUDED.observed_power_state,
    -- #1254: absent live actual-memory reports clear the stale observation
    -- (readback null when absent), matching observed_power_state semantics.
    memory_actual_bytes = EXCLUDED.memory_actual_bytes
WHERE EXISTS (
    -- #855: never overwrite the `Deleted` stamp on a succeeded-delete
    -- tombstone, even for a report whose generation is newer.
    SELECT 1 FROM live_vms lv WHERE lv.vm_id = $1
)
-- #876 review: observed generations are monotonic, exactly like volumes.
-- Operations on one VM are dispatched concurrently, so a newer intent may
-- report first; an older completion must not rewind the row to a stale
-- generation the agent would then keep echoing. Equal generations still
-- refresh status.
AND vm_observed_state.observed_generation <= EXCLUDED.observed_generation
"#;

/// #1246: converge the migrated VM's observed state onto the destination in
/// the same transaction that moves placement.
///
/// The destination activation promotes the live Core row to Running/Running,
/// but the control plane's `vm_observed_state` row is a separate projection:
/// a source-node report may still be the newest row (or may race in at an
/// older global lifecycle generation). Completion stamps the destination node
/// and Running/Running at `$2` (the global migration lifecycle generation for
/// Core-managed migrations; the new placement generation only on the legacy
/// lane) and fences every stale source report below it. The lifecycle guard
/// compares superseding VM operations against `$4` (the same global migration
/// lifecycle generation on Core, or the legacy lifecycle fence), never
/// against the unrelated placement generation. The guards mirror
/// StartVm/telemetry convergence: only a live VM whose desired state is still
/// Running (not Deleting), with no newer superseding VM lifecycle operation,
/// may be converged; source-cleared runtime details are dropped because they
/// described the old node.
const CONVERGE_MIGRATED_VM_OBSERVED_STATE_SQL: &str = r#"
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
    $3,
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
      AND o.desired_generation > $4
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
    node_id = EXCLUDED.node_id,
    cloud_hypervisor_pid = NULL,
    api_socket_path = NULL,
    last_transition_at = NULL,
    last_error = NULL,
    observed_at = EXCLUDED.observed_at,
    updated_at = EXCLUDED.updated_at,
    observed_power_state = EXCLUDED.observed_power_state,
    memory_actual_bytes = NULL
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
        AND o.desired_generation > $4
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

const UPSERT_VOLUME_ATTACHMENT_SOURCE_SQL: &str = r#"
INSERT INTO volume_attachment_observed_state (
    volume_id,
    source_node_id,
    observed_generation,
    runtime_status,
    attached_vm_id,
    observed_unix_ms,
    observed_at,
    updated_at
)
SELECT
    $1,
    $2,
    $3,
    $4,
    $5,
    $6,
    strftime('%Y-%m-%dT%H:%M:%SZ', $6 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $6 / 1000.0, 'unixepoch')
WHERE NOT EXISTS (
    -- Match the scalar tombstone rule: a late report must not create
    -- attachment evidence for a volume whose delete already succeeded.
    SELECT 1
    FROM volumes v
    WHERE v.volume_id = $1
      AND NOT EXISTS (SELECT 1 FROM live_volumes lv WHERE lv.volume_id = v.volume_id)
)
ON CONFLICT (volume_id, source_node_id) DO UPDATE SET
    observed_generation = EXCLUDED.observed_generation,
    runtime_status = EXCLUDED.runtime_status,
    attached_vm_id = EXCLUDED.attached_vm_id,
    observed_unix_ms = EXCLUDED.observed_unix_ms,
    observed_at = EXCLUDED.observed_at,
    updated_at = EXCLUDED.updated_at
WHERE volume_attachment_observed_state.observed_generation <= EXCLUDED.observed_generation
  AND EXISTS (SELECT 1 FROM live_volumes lv WHERE lv.volume_id = $1)
"#;

const UPSERT_VOLUME_OBSERVED_STATE_SQL: &str = r#"
INSERT INTO volume_observed_state (
    volume_id,
    observed_generation,
    runtime_status,
    health_status,
    attached_vm_id,
    device_path,
    export_path,
    last_transition_at,
    observed_at,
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
    CASE WHEN $8 IS NULL THEN NULL ELSE strftime('%Y-%m-%dT%H:%M:%SZ', $8 / 1000.0, 'unixepoch') END,
    strftime('%Y-%m-%dT%H:%M:%SZ', $9 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $9 / 1000.0, 'unixepoch')
WHERE NOT EXISTS (
    -- #887/#876: a volume whose DeleteVolume reached Succeeded is an
    -- internal tombstone. Agent telemetry is at-least-once, so a report
    -- captured before the delete must not recreate a `Running`/`Available`
    -- row (or add one when none existed). The `volumes` row is required so
    -- an unknown id still reaches the INSERT and surfaces the FK error.
    SELECT 1
    FROM volumes v
    WHERE v.volume_id = $1
      AND NOT EXISTS (SELECT 1 FROM live_volumes lv WHERE lv.volume_id = v.volume_id)
)
ON CONFLICT (volume_id) DO UPDATE SET
    observed_generation = EXCLUDED.observed_generation,
    runtime_status = EXCLUDED.runtime_status,
    health_status = EXCLUDED.health_status,
    attached_vm_id = EXCLUDED.attached_vm_id,
    device_path = EXCLUDED.device_path,
    export_path = EXCLUDED.export_path,
    last_transition_at = EXCLUDED.last_transition_at,
    observed_at = EXCLUDED.observed_at,
    updated_at = EXCLUDED.updated_at
-- #876: observed generations are monotonic. A telemetry report already in
-- flight when a delete/detach completes must not rewind the converged
-- terminal row (the agent stops reporting that volume afterwards, so the
-- rewind would be permanent drift). Equal generations still refresh status.
WHERE volume_observed_state.observed_generation <= EXCLUDED.observed_generation
  -- #887: never overwrite the terminal stamp on a succeeded-delete
  -- tombstone, even for a newer generation.
  AND EXISTS (SELECT 1 FROM live_volumes lv WHERE lv.volume_id = $1)
"#;

const INSERT_VM_METRICS_SQL: &str = r#"
INSERT INTO vm_metrics (
    vm_id,
    collected_at,
    cpu_percent,
    memory_bytes_used,
    memory_bytes_total,
    memory_actual_bytes,
    disk_bytes_read,
    disk_bytes_written,
    net_bytes_rx,
    net_bytes_tx
)
VALUES (
    $1,
    strftime('%Y-%m-%dT%H:%M:%SZ', $2 / 1000.0, 'unixepoch'),
    $3,
    $4,
    $5,
    $6,
    $7,
    $8,
    $9,
    $10
)
"#;

const UPSERT_NETWORK_OBSERVED_STATE_SQL: &str = r#"
INSERT INTO network_observed_state (
    network_id,
    observed_generation,
    runtime_status,
    health_status,
    exposure_status,
    applied_at,
    observed_at,
    updated_at
)
VALUES (
    $1,
    $2,
    $3,
    $4,
    $5,
    CASE WHEN $6 IS NULL THEN NULL ELSE strftime('%Y-%m-%dT%H:%M:%SZ', $6 / 1000.0, 'unixepoch') END,
    strftime('%Y-%m-%dT%H:%M:%SZ', $7 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $7 / 1000.0, 'unixepoch')
)
ON CONFLICT (network_id) DO UPDATE SET
    -- Generation 0 means "the agent has no fragment/ack" (core-managed
    -- topology reports). It must never erase a generation previously acked
    -- by the legacy fragment path; runtime/health still refresh.
    observed_generation = CASE
        WHEN EXCLUDED.observed_generation = 0
            THEN network_observed_state.observed_generation
        ELSE EXCLUDED.observed_generation
    END,
    runtime_status = EXCLUDED.runtime_status,
    health_status = EXCLUDED.health_status,
    exposure_status = EXCLUDED.exposure_status,
    applied_at = EXCLUDED.applied_at,
    observed_at = EXCLUDED.observed_at,
    updated_at = EXCLUDED.updated_at
WHERE EXCLUDED.observed_generation = 0
   OR network_observed_state.observed_generation <= EXCLUDED.observed_generation
"#;

const ACK_NODE_OBSERVED_GENERATION_SQL: &str = r#"
UPDATE node_observed_state SET
    observed_generation = $2,
    observed_at = strftime('%Y-%m-%dT%H:%M:%SZ', $3 / 1000.0, 'unixepoch'),
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $3 / 1000.0, 'unixepoch')
WHERE node_id = $1 AND observed_generation <= $2
"#;

const ACK_VM_OBSERVED_GENERATION_SQL: &str = r#"
INSERT INTO vm_observed_state (
    vm_id,
    observed_generation,
    runtime_status,
    observed_at,
    updated_at
)
SELECT
    $1,
    $2,
    COALESCE((SELECT runtime_status FROM vm_observed_state WHERE vm_id = $1), ''),
    strftime('%Y-%m-%dT%H:%M:%SZ', $3 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $3 / 1000.0, 'unixepoch')
WHERE NOT EXISTS (
    -- #855: do not create or advance observed state for a succeeded-delete
    -- tombstone. The delete completion already converged/froze it.
    SELECT 1
    FROM vms v
    WHERE v.vm_id = $1
      AND NOT EXISTS (SELECT 1 FROM live_vms lv WHERE lv.vm_id = v.vm_id)
)
ON CONFLICT (vm_id) DO UPDATE SET
    observed_generation = EXCLUDED.observed_generation,
    -- #1249 review: a desired-generation acknowledgement proves the agent
    -- converged a generation, NOT that the VM's power state was observed at
    -- this instant. Refreshing observed_at here would make an old Running row
    -- look freshly observed and reopen the NMI freshness gate. Preserve the
    -- prior power-observation timestamp; only an actual telemetry upsert
    -- refreshes it together with observed_power_state.
    updated_at = EXCLUDED.updated_at
WHERE vm_observed_state.observed_generation <= EXCLUDED.observed_generation
  AND EXISTS (SELECT 1 FROM live_vms lv WHERE lv.vm_id = $1)
"#;

const ACK_VOLUME_OBSERVED_GENERATION_SQL: &str = r#"
INSERT INTO volume_observed_state (
    volume_id,
    observed_generation,
    runtime_status,
    observed_at,
    updated_at
)
VALUES (
    $1,
    $2,
    COALESCE((SELECT runtime_status FROM volume_observed_state WHERE volume_id = $1), ''),
    strftime('%Y-%m-%dT%H:%M:%SZ', $3 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $3 / 1000.0, 'unixepoch')
)
ON CONFLICT (volume_id) DO UPDATE SET
    observed_generation = EXCLUDED.observed_generation,
    observed_at = EXCLUDED.observed_at,
    updated_at = EXCLUDED.updated_at
WHERE volume_observed_state.observed_generation <= EXCLUDED.observed_generation
"#;

const ACK_NETWORK_OBSERVED_GENERATION_SQL: &str = r#"
INSERT INTO network_observed_state (
    network_id,
    observed_generation,
    runtime_status,
    observed_at,
    updated_at
)
VALUES (
    $1,
    $2,
    COALESCE((SELECT runtime_status FROM network_observed_state WHERE network_id = $1), ''),
    strftime('%Y-%m-%dT%H:%M:%SZ', $3 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $3 / 1000.0, 'unixepoch')
)
ON CONFLICT (network_id) DO UPDATE SET
    observed_generation = EXCLUDED.observed_generation,
    observed_at = EXCLUDED.observed_at,
    updated_at = EXCLUDED.updated_at
WHERE network_observed_state.observed_generation <= EXCLUDED.observed_generation
"#;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum VmSourceAuthority {
    /// The report came from the node where the named VM is placed.
    Authoritative,
    /// The report names a VM that has no recorded placement (legacy data).
    NoPlacement,
    /// The report names a VM placed on a different node.
    NotAuthoritative,
}

/// The scalar attachment evidence captured before source-aware telemetry
/// first wrote this volume. It is the upgrade/embedded-attachment fallback;
/// once an authoritative VM-node source row exists, that row supersedes it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LegacyVolumeAttachmentObservation {
    pub(crate) generation: i64,
    pub(crate) runtime_status: String,
    pub(crate) attached_vm_id: Option<String>,
}

/// Read the legacy scalar attachment snapshot. `None` means no pre-source
/// scalar was captured (or the row was created after source telemetry began).
pub(crate) async fn legacy_volume_attachment_observation_in(
    conn: &mut sqlx::SqliteConnection,
    volume_id: &str,
) -> Result<Option<LegacyVolumeAttachmentObservation>, StoreError> {
    let row: Option<(Option<i64>, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT legacy_observed_generation, legacy_runtime_status, legacy_attached_vm_id \
         FROM volume_observed_state WHERE volume_id = ?1",
    )
    .bind(volume_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(match row {
        Some((Some(generation), Some(runtime_status), attached_vm_id)) => {
            Some(LegacyVolumeAttachmentObservation {
                generation,
                runtime_status,
                attached_vm_id,
            })
        }
        _ => None,
    })
}

/// Whether `vm_id` is a successfully deleted VM with no live incarnation.
///
/// The operation journal is the durable lifecycle authority: the physical
/// `vms` row may already have been hard-deleted, and a retirement row may
/// never have been written for this volume. `live_vms` deliberately retains
/// the identity-reuse rule, so a genuinely reused id becomes live again once
/// the old successful-delete history is gone.
pub(crate) async fn vm_is_delete_tombstone_in(
    conn: &mut sqlx::SqliteConnection,
    vm_id: &str,
) -> Result<bool, StoreError> {
    let tombstoned: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1
             FROM operations o
             WHERE o.resource_kind = 'vm'
               AND o.resource_id = ?1
               AND o.operation_type = 'DeleteVm'
               AND o.status = 'Succeeded'
               AND NOT EXISTS (
                   SELECT 1 FROM live_vms lv WHERE lv.vm_id = o.resource_id
               )
         )",
    )
    .bind(vm_id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(tombstoned)
}

/// Strip a terminal DeleteVm identity from a late telemetry report.
///
/// Source rows keep an FK to `vms` for ordinary unknown-id validation, but a
/// durable tombstone may already have been hard-deleted. The successful
/// DeleteVm journal remains authoritative, so persisting the stale identity
/// would both violate that FK and resurrect the attachment in projection.
/// Unknown ids without a successful DeleteVm still take the normal FK error.
async fn sanitize_tombstoned_attachment_in(
    conn: &mut sqlx::SqliteConnection,
    input: &VolumeObservedStateInput,
) -> Result<VolumeObservedStateInput, StoreError> {
    let Some(vm_id) = input.attached_vm_id.as_ref() else {
        return Ok(input.clone());
    };
    if !vm_is_delete_tombstone_in(&mut *conn, vm_id.as_str()).await? {
        return Ok(input.clone());
    }
    let mut sanitized = input.clone();
    sanitized.attached_vm_id = None;
    Ok(sanitized)
}

/// Resolve the node whose source report is authoritative for `vm_id`.
pub(crate) async fn volume_vm_placement_node_in(
    conn: &mut sqlx::SqliteConnection,
    vm_id: &str,
) -> Result<Option<String>, StoreError> {
    let node = sqlx::query_scalar::<_, Option<String>>(
        "SELECT COALESCE(vds.target_node_id, v.node_id) \
         FROM live_vms v \
         LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id \
         WHERE v.vm_id = ?1",
    )
    .bind(vm_id)
    .fetch_optional(&mut *conn)
    .await?
    .flatten();
    Ok(node)
}

/// Whether the authoritative VM-node source row exists. The row's contents
/// are irrelevant: once the VM's own node has reported after the legacy
/// baseline was captured, it supersedes that baseline even when it reports
/// `Available` or names a different VM on a shareable volume.
pub(crate) async fn volume_vm_authoritative_source_exists_in(
    conn: &mut sqlx::SqliteConnection,
    volume_id: &str,
    vm_id: &str,
) -> Result<bool, StoreError> {
    let Some(vm_node_id) = volume_vm_placement_node_in(&mut *conn, vm_id).await? else {
        return Ok(false);
    };
    let exists = sqlx::query_scalar(
        "SELECT EXISTS (\
             SELECT 1 FROM volume_attachment_observed_state \
             WHERE volume_id = ?1 AND source_node_id = ?2\
         )",
    )
    .bind(volume_id)
    .bind(vm_node_id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(exists)
}

/// Newest authoritative non-`Attached` report for `vm_id`, including both the
/// durable 0099 clear and a current source row that has not yet been folded
/// into it. The source generation is compared with the source-local evidence
/// fences; the frozen legacy baseline is instead superseded by any clear.
pub(crate) async fn volume_vm_authoritative_clear_generation_in(
    conn: &mut sqlx::SqliteConnection,
    volume_id: &str,
    vm_id: &str,
) -> Result<Option<i64>, StoreError> {
    let durable: Option<i64> = sqlx::query_scalar(
        "SELECT MAX(cleared_through_generation)
         FROM volume_attachment_authoritative_clear
         WHERE volume_id = ?1 AND vm_id = ?2",
    )
    .bind(volume_id)
    .bind(vm_id)
    .fetch_one(&mut *conn)
    .await?;
    let current = match volume_vm_placement_node_in(&mut *conn, vm_id).await? {
        Some(vm_node_id) => {
            sqlx::query_scalar::<_, Option<i64>>(
                "SELECT MAX(observed_generation)
                 FROM volume_attachment_observed_state
                 WHERE volume_id = ?1
                   AND source_node_id = ?2
                   AND LOWER(runtime_status) <> 'attached'",
            )
            .bind(volume_id)
            .bind(vm_node_id)
            .fetch_one(&mut *conn)
            .await?
        }
        None => None,
    };
    Ok(match (durable, current) {
        (Some(durable), Some(current)) => Some(durable.max(current)),
        (Some(durable), None) => Some(durable),
        (None, Some(current)) => Some(current),
        (None, None) => None,
    })
}

/// Persist the per-VM authoritative clears currently visible in source rows.
///
/// Source rows are cleaned up with their node/identity, but a clear that has
/// already fenced older journal/desired/legacy evidence must outlive the row.
/// This is the write side of that durable fence. Only the VM's own placement
/// node may create it; a non-authoritative home-node `Available` is ignored.
///
/// The generation is monotonic. A later report that re-attaches the VM above
/// the clear simply becomes newer evidence in the claimant model; the clear
/// itself need not be deleted.
pub(crate) async fn persist_authoritative_volume_clears_in(
    conn: &mut sqlx::SqliteConnection,
    volume_id: &str,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO volume_attachment_authoritative_clear (
             volume_id, vm_id, cleared_through_generation, source_node_id
         )
         SELECT s.volume_id, v.vm_id, s.observed_generation, s.source_node_id
         FROM volume_attachment_observed_state s
         JOIN live_vms v
         LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
         WHERE s.volume_id = ?1
           AND LOWER(s.runtime_status) <> 'attached'
           AND COALESCE(vds.target_node_id, v.node_id) = s.source_node_id
         ON CONFLICT (volume_id, vm_id) DO UPDATE SET
             cleared_through_generation = MAX(
                 volume_attachment_authoritative_clear.cleared_through_generation,
                 excluded.cleared_through_generation
             ),
             source_node_id = CASE
                 WHEN excluded.cleared_through_generation
                      > volume_attachment_authoritative_clear.cleared_through_generation
                 THEN excluded.source_node_id
                 ELSE volume_attachment_authoritative_clear.source_node_id
             END,
             updated_at = CASE
                 WHEN excluded.cleared_through_generation
                      > volume_attachment_authoritative_clear.cleared_through_generation
                 THEN strftime('%Y-%m-%dT%H:%M:%SZ','now')
                 ELSE volume_attachment_authoritative_clear.updated_at
             END
         WHERE excluded.cleared_through_generation
               > volume_attachment_authoritative_clear.cleared_through_generation",
    )
    .bind(volume_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Durable per-VM proof that a successful detach/delete consumed the VM's
/// attachment evidence through a generation. `source_node_id` preserves the
/// node whose identity-less (old-agent) report the retired VM could own.
#[derive(Clone, Debug)]
pub(crate) struct VolumeAttachmentRetirement {
    pub(crate) retired_through_generation: i64,
    /// Every source node whose identity-less report this retirement consumed.
    /// The parent row keeps the newest node for compatibility; the child
    /// history is authoritative across VM movement.
    pub(crate) source_node_ids: Vec<String>,
}

/// All retirement fences for one volume, keyed by VM.
#[derive(Clone, Debug, Default)]
pub(crate) struct VolumeAttachmentRetirements {
    by_vm: HashMap<String, VolumeAttachmentRetirement>,
}

impl VolumeAttachmentRetirements {
    pub(crate) async fn load(
        conn: &mut sqlx::SqliteConnection,
        volume_id: &str,
    ) -> Result<Self, StoreError> {
        let rows = sqlx::query(
            "SELECT vm_id, retired_through_generation, source_node_id
             FROM volume_attachment_retirement
             WHERE volume_id = ?1",
        )
        .bind(volume_id)
        .fetch_all(&mut *conn)
        .await?;
        let mut by_vm: HashMap<String, VolumeAttachmentRetirement> =
            HashMap::with_capacity(rows.len());
        for row in rows {
            let source_node_id: Option<String> = row.get("source_node_id");
            by_vm.insert(
                row.get("vm_id"),
                VolumeAttachmentRetirement {
                    retired_through_generation: row.get("retired_through_generation"),
                    source_node_ids: source_node_id.into_iter().collect(),
                },
            );
        }

        // A VM can retire on A, move, re-attach, and retire on B. The parent
        // row only keeps the newest source; the child history prevents the old
        // node's identity-less evidence from becoming live again.
        let source_rows = sqlx::query(
            "SELECT vm_id, source_node_id
             FROM volume_attachment_retirement_source
             WHERE volume_id = ?1",
        )
        .bind(volume_id)
        .fetch_all(&mut *conn)
        .await?;
        for row in source_rows {
            let vm_id: String = row.get("vm_id");
            let source_node_id: String = row.get("source_node_id");
            if let Some(retirement) = by_vm.get_mut(&vm_id) {
                if !retirement
                    .source_node_ids
                    .iter()
                    .any(|node| node == &source_node_id)
                {
                    retirement.source_node_ids.push(source_node_id);
                }
            }
        }

        // A successful DeleteVm remains authoritative even when no retirement
        // row was written (pre-0098 history, source-only discovery misses, or
        // hard cleanup). Fold only tombstones with volume-scoped association
        // evidence into the in-memory model; an unrelated VM's DeleteVm must
        // never consume this volume's identity-less evidence.
        Self::load_delete_tombstones(&mut *conn, volume_id, &mut by_vm).await?;
        Ok(Self { by_vm })
    }

    /// Add durable DeleteVm tombstones that are associated with this volume.
    ///
    /// Association is evidence-based: current desired/scalar/legacy identity,
    /// a named source row, or the attachment journal. The physical VM row is
    /// optional because hard cleanup may already have removed it.
    async fn load_delete_tombstones(
        conn: &mut sqlx::SqliteConnection,
        volume_id: &str,
        by_vm: &mut HashMap<String, VolumeAttachmentRetirement>,
    ) -> Result<(), StoreError> {
        let tombstoned_vm_ids: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT o.resource_id
             FROM operations o
             WHERE o.resource_kind = 'vm'
               AND o.resource_id IS NOT NULL
               AND o.operation_type = 'DeleteVm'
               AND o.status = 'Succeeded'
               AND NOT EXISTS (
                   SELECT 1 FROM live_vms lv WHERE lv.vm_id = o.resource_id
               )",
        )
        .fetch_all(&mut *conn)
        .await?;
        if tombstoned_vm_ids.is_empty() {
            return Ok(());
        }
        fn is_tombstoned(tombstoned_vm_ids: &[String], vm_id: &str) -> bool {
            tombstoned_vm_ids.iter().any(|candidate| candidate == vm_id)
        }
        fn add_association(
            associated: &mut HashMap<String, Vec<String>>,
            tombstoned_vm_ids: &[String],
            vm_id: String,
            source_node_id: Option<String>,
        ) {
            if !is_tombstoned(tombstoned_vm_ids, &vm_id) {
                return;
            }
            let source_nodes = associated.entry(vm_id).or_default();
            if let Some(source_node_id) = source_node_id {
                if !source_nodes.iter().any(|node| node == &source_node_id) {
                    source_nodes.push(source_node_id);
                }
            }
        }

        // vm_id -> source nodes that can attribute identity-less evidence.
        let mut associated: HashMap<String, Vec<String>> = HashMap::new();

        let direct_rows = sqlx::query(
            "SELECT vm_id, source_node_id FROM (
                 SELECT attached_vm_id AS vm_id, NULL AS source_node_id
                 FROM volume_desired_state
                 WHERE volume_id = ?1 AND attached_vm_id IS NOT NULL
                 UNION ALL
                 SELECT attached_vm_id AS vm_id, source_node_id
                 FROM volume_attachment_observed_state
                 WHERE volume_id = ?1 AND attached_vm_id IS NOT NULL
                 UNION ALL
                 SELECT attached_vm_id AS vm_id, NULL AS source_node_id
                 FROM volume_observed_state
                 WHERE volume_id = ?1 AND attached_vm_id IS NOT NULL
                 UNION ALL
                 SELECT legacy_attached_vm_id AS vm_id, NULL AS source_node_id
                 FROM volume_observed_state
                 WHERE volume_id = ?1 AND legacy_attached_vm_id IS NOT NULL
             )",
        )
        .bind(volume_id)
        .fetch_all(&mut *conn)
        .await?;
        for row in direct_rows {
            add_association(
                &mut associated,
                &tombstoned_vm_ids,
                row.get("vm_id"),
                row.get::<Option<String>, _>("source_node_id"),
            );
        }

        // The journal survives VM tombstones and hard cleanup. Parse the
        // correlation with the same strict helper used by retirement and
        // establishment; malformed rows are not attribution evidence.
        let journal_rows = sqlx::query(
            "SELECT operation_type, status, dispatch_attempts, correlation_id,
                    dispatch_node_id
             FROM operations
             WHERE LOWER(resource_kind) = 'volume'
               AND resource_id = ?1
               AND operation_type IN ('AttachVolume', 'DetachVolume')",
        )
        .bind(volume_id)
        .fetch_all(&mut *conn)
        .await?;
        for row in journal_rows {
            let correlation_id: Option<String> = row.get("correlation_id");
            let Some(vm_id) = correlation_target_vm(correlation_id.as_deref()) else {
                continue;
            };
            if !is_tombstoned(&tombstoned_vm_ids, vm_id) {
                continue;
            }
            let operation_type: String = row.get("operation_type");
            let status: String = row.get("status");
            let dispatch_attempts: i64 = row.get("dispatch_attempts");
            let attachment_evidence = match operation_type.as_str() {
                "AttachVolume" => status == "Succeeded" || dispatch_attempts > 0,
                "DetachVolume" => status == "Succeeded" || dispatch_attempts > 0,
                _ => false,
            };
            if !attachment_evidence {
                continue;
            }
            let dispatch_node_id: Option<String> = row.get("dispatch_node_id");
            add_association(
                &mut associated,
                &tombstoned_vm_ids,
                vm_id.to_string(),
                dispatch_node_id
                    .map(|node| node.trim().to_string())
                    .filter(|node| !node.is_empty()),
            );
        }

        // A tombstoned (not yet hard-deleted) VM row still carries its last
        // placement, matching the legacy fallback in attributable_to_source_in.
        let placement_rows = sqlx::query(
            "SELECT v.vm_id, COALESCE(vds.target_node_id, v.node_id) AS placement_node
             FROM vms v
             LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id",
        )
        .fetch_all(&mut *conn)
        .await?;
        for row in placement_rows {
            let vm_id: String = row.get("vm_id");
            if associated.contains_key(&vm_id) {
                add_association(
                    &mut associated,
                    &tombstoned_vm_ids,
                    vm_id,
                    row.get::<Option<String>, _>("placement_node"),
                );
            }
        }

        // Reuse the same source-attribution semantics as terminal retirement.
        // In particular, a pre-0096 successful attach has no dispatch node:
        // while it is the VM's live journal evidence, every identity-less
        // source row is a fail-closed candidate for that VM. Without this,
        // hard cleanup would erase the only node attribution and let a
        // co-located VM keep the deleted VM's old-agent evidence alive.
        for (vm_id, source_node_ids) in associated.iter_mut() {
            for source_node_id in
                identity_less_source_nodes_for_vm_in(&mut *conn, volume_id, vm_id).await?
            {
                if !source_node_ids.iter().any(|node| node == &source_node_id) {
                    source_node_ids.push(source_node_id);
                }
            }
        }

        for (vm_id, source_node_ids) in associated {
            let retirement = by_vm.entry(vm_id).or_insert(VolumeAttachmentRetirement {
                retired_through_generation: i64::MAX,
                source_node_ids: Vec::new(),
            });
            retirement.retired_through_generation = i64::MAX;
            for source_node_id in source_node_ids {
                if !retirement
                    .source_node_ids
                    .iter()
                    .any(|node| node == &source_node_id)
                {
                    retirement.source_node_ids.push(source_node_id);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn get(&self, vm_id: &str) -> Option<&VolumeAttachmentRetirement> {
        self.by_vm.get(vm_id)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.by_vm.is_empty()
    }

    pub(crate) fn retired_at_or_below(&self, vm_id: &str, generation: i64) -> bool {
        self.get(vm_id)
            .is_some_and(|retirement| generation <= retirement.retired_through_generation)
    }

    /// Whether at least one retirement is attributable to `source_node_id`.
    ///
    /// Rows carry durable source history. Rows written before that attribution
    /// existed fall back to the VM's recorded placement (including a delete
    /// tombstone), which is the same authority used when the retirement was
    /// written.
    pub(crate) async fn attributable_to_source_in(
        &self,
        conn: &mut sqlx::SqliteConnection,
        source_node_id: &str,
    ) -> Result<bool, StoreError> {
        let mut legacy_vm_ids = Vec::new();
        for (vm_id, retirement) in &self.by_vm {
            if retirement
                .source_node_ids
                .iter()
                .any(|node| node == source_node_id)
            {
                return Ok(true);
            }
            if retirement.source_node_ids.is_empty() {
                legacy_vm_ids.push(vm_id.as_str());
            }
        }
        for vm_id in legacy_vm_ids {
            let node: Option<String> = sqlx::query_scalar(
                "SELECT COALESCE(vds.target_node_id, v.node_id)
                 FROM vms v
                 LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
                 WHERE v.vm_id = ?1",
            )
            .bind(vm_id)
            .fetch_optional(&mut *conn)
            .await?
            .flatten();
            if node.as_deref() == Some(source_node_id) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// One live VM's attachment evidence for a volume.
///
/// `evidence_generations` holds desired-state and source-row evidence.
/// `journal_evidence_generations` holds the result of folding the attachment
/// journal: a successful detach cancels earlier attach evidence even when the
/// operations predate the retirement table. Legacy identity is tracked
/// separately because the frozen pre-source baseline cannot represent a
/// post-migration re-attach: any retirement consumes it regardless of
/// generation.
#[derive(Clone, Debug)]
struct VmAttachmentClaim {
    vm_id: String,
    placement_node: Option<String>,
    /// Desired-state and source-row evidence. This is the non-journal part of
    /// the broad claimant view used to keep an identity-less report owned.
    evidence_generations: Vec<i64>,
    /// Journal evidence remaining after folding successful detach operations
    /// over earlier attaches. This is the observed attachment evidence used
    /// when a source row's single identity names a different VM.
    journal_evidence_generations: Vec<i64>,
    has_legacy_identity: bool,
    /// A non-terminal DetachVolume targets this VM. During a terminal revert,
    /// the non-successful detach currently being resolved supplies the same
    /// context after its status has changed. This is not positive attachment
    /// evidence by itself, but it gives an identity-less old-agent
    /// `Attached`/NULL report a plausible owner when the report comes from
    /// the VM's own placement node and no durable detachment fence exists.
    /// Without this context, every unrelated co-located VM could claim such
    /// a row.
    has_detach_ownership_context: bool,
    /// Newest non-`Attached` report from this VM's own placement node. Such a
    /// report is authoritative for the VM and clears older journal/desired
    /// evidence; only evidence above this generation can reactivate it.
    authoritative_clear_generation: Option<i64>,
}

impl VmAttachmentClaim {
    fn generations_active_after(generations: &[i64], fence: Option<i64>) -> bool {
        match fence {
            None => !generations.is_empty(),
            Some(fence) => generations.iter().any(|generation| *generation > fence),
        }
    }

    /// Combined retirement/authoritative-clear fence for ordinary attachment
    /// evidence. Both fences are monotonic and a strictly newer report is a
    /// genuine re-attach.
    fn evidence_fence(&self, retirement: Option<&VolumeAttachmentRetirement>) -> Option<i64> {
        match (
            retirement.map(|retirement| retirement.retired_through_generation),
            self.authoritative_clear_generation,
        ) {
            (Some(retired), Some(clear)) => Some(retired.max(clear)),
            (Some(retired), None) => Some(retired),
            (None, Some(clear)) => Some(clear),
            (None, None) => None,
        }
    }

    /// A frozen pre-source legacy baseline cannot cross either fence. New
    /// evidence may still establish a post-clear re-attach, but it cannot
    /// make the old baseline live again.
    fn has_active_legacy_claim(&self, retirement: Option<&VolumeAttachmentRetirement>) -> bool {
        if self.authoritative_clear_generation.is_some() {
            return false;
        }
        match self.placement_node {
            Some(_) => self.has_active_attachment_claim(retirement),
            None => retirement.is_none(),
        }
    }

    /// Whether this VM still has attachment evidence not covered by its
    /// retirement or authoritative clear. Evidence strictly above both fences
    /// is a genuine re-attach and reactivates the claim.
    fn has_active_attachment_claim(&self, retirement: Option<&VolumeAttachmentRetirement>) -> bool {
        let fence = self.evidence_fence(retirement);
        let legacy_active = self.has_legacy_identity
            && retirement.is_none()
            && self.authoritative_clear_generation.is_none();
        legacy_active
            || Self::generations_active_after(&self.evidence_generations, fence)
            || self.has_active_journal_claim(retirement)
    }

    /// Whether this VM is a globally reconstructable attachment survivor.
    ///
    /// This is deliberately broader than a journal-only view: desired-state
    /// and named source evidence can be the only surviving proof on a
    /// shareable volume. A non-`Attached` report from the VM's own placement
    /// node is authoritative, however, and fences all older evidence. Newer
    /// desired/journal evidence remains a genuine re-attach. The frozen legacy
    /// baseline cannot cross such a clear.
    fn has_active_survivor_claim(&self, retirement: Option<&VolumeAttachmentRetirement>) -> bool {
        let fence = self.evidence_fence(retirement);
        let legacy_active = self.has_legacy_identity
            && retirement.is_none()
            && self.authoritative_clear_generation.is_none();
        legacy_active
            || Self::generations_active_after(&self.evidence_generations, fence)
            || Self::generations_active_after(&self.journal_evidence_generations, fence)
    }

    /// Whether the folded journal still contains an observed attachment for
    /// this VM. A successful detach cancels an earlier successful attach even
    /// when the operations predate the retirement table.
    fn has_active_journal_claim(&self, retirement: Option<&VolumeAttachmentRetirement>) -> bool {
        Self::generations_active_after(
            &self.journal_evidence_generations,
            self.evidence_fence(retirement),
        )
    }

    fn source_generation_is_cleared(&self, generation: i64) -> bool {
        self.authoritative_clear_generation
            .is_some_and(|clear| generation <= clear)
    }

    /// Whether an identity-less source row is fresh evidence above every
    /// authoritative fence for this VM. Named source rows carry their own
    /// identity and are loaded directly as claimant evidence; an old-agent row
    /// needs this ownership bridge. Requiring the durable clear keeps the
    /// pre-0099 retirement behavior unchanged while allowing a genuine
    /// post-clear report on the VM's own node to re-attach.
    fn source_is_post_clear_evidence(
        &self,
        retirement: Option<&VolumeAttachmentRetirement>,
        source_generation: i64,
    ) -> bool {
        self.authoritative_clear_generation
            .is_some_and(|clear| source_generation > clear)
            && retirement
                .is_none_or(|retirement| source_generation > retirement.retired_through_generation)
    }

    /// Whether an in-flight detach supplies ownership context for an
    /// identity-less old-agent report from this VM's own node.
    ///
    /// The detach is not positive runtime evidence, so it is deliberately
    /// absent from `evidence_generations`/`journal_evidence_generations`.
    /// It only makes the runtime's `Attached`/NULL observation attributable
    /// to its target when no durable retirement or authoritative clear has
    /// already proved that target detached. This preserves embedded/
    /// pre-journal attachments across a detach that has not reached the
    /// runtime yet, without letting an unrelated co-located VM claim the row.
    fn has_unfenced_embedded_identity_less_context(
        &self,
        retirement: Option<&VolumeAttachmentRetirement>,
    ) -> bool {
        self.has_detach_ownership_context
            && retirement.is_none()
            && self.authoritative_clear_generation.is_none()
    }

    /// Whether this VM can own an identity-less source row at
    /// `(source_node_id, generation)`. Named rows carry their own identity;
    /// old-agent rows need this authority/evidence bridge.
    fn claims_identity_less_source(
        &self,
        source_node_id: &str,
        generation: i64,
        retirement: Option<&VolumeAttachmentRetirement>,
    ) -> bool {
        match self.placement_node.as_deref() {
            Some(node) if node == source_node_id => {
                !self.source_generation_is_cleared(generation)
                    && (self.has_active_attachment_claim(retirement)
                        || self.source_is_post_clear_evidence(retirement, generation)
                        || self.has_unfenced_embedded_identity_less_context(retirement))
            }
            Some(_) => false,
            None => self.has_unplaced_identity_less_claim(retirement, generation),
        }
    }

    /// Fail-closed claim used for an unplaced VM and an identity-less source
    /// row. Without a retirement, unknown placement means the report could
    /// belong to this VM even without journal evidence. Once a retirement
    /// exists, only genuine post-retirement attachment evidence reactivates
    /// the claim; a newer volume-wide report generation does not. An
    /// authoritative clear fences the old row itself even when the VM has
    /// since become unplaced.
    fn has_unplaced_identity_less_claim(
        &self,
        retirement: Option<&VolumeAttachmentRetirement>,
        source_generation: i64,
    ) -> bool {
        if self.source_generation_is_cleared(source_generation) {
            return false;
        }
        match retirement {
            None => true,
            Some(_) => self.has_active_attachment_claim(retirement),
        }
    }
}

/// Live VMs that could own an identity-less attachment report for a volume.
///
/// Tombstoned/hard-deleted VMs are deliberately absent: they do not actively
/// block retirement. Their durable retirement rows remain the attribution
/// evidence for old-agent source rows.
#[derive(Clone, Debug, Default)]
pub(crate) struct VolumeAttachmentClaimants {
    vms: Vec<VmAttachmentClaim>,
}

impl VolumeAttachmentClaimants {
    pub(crate) async fn load(
        conn: &mut sqlx::SqliteConnection,
        volume_id: &str,
        excluded_attachment_operation_id: Option<&str>,
    ) -> Result<Self, StoreError> {
        let vm_rows = sqlx::query(
            "SELECT v.vm_id, COALESCE(vds.target_node_id, v.node_id) AS placement_node
             FROM live_vms v
             LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id",
        )
        .fetch_all(&mut *conn)
        .await?;
        let mut claims: HashMap<String, VmAttachmentClaim> = HashMap::with_capacity(vm_rows.len());
        for row in vm_rows {
            let vm_id: String = row.get("vm_id");
            claims.insert(
                vm_id.clone(),
                VmAttachmentClaim {
                    vm_id,
                    placement_node: row.get("placement_node"),
                    evidence_generations: Vec::new(),
                    journal_evidence_generations: Vec::new(),
                    has_legacy_identity: false,
                    has_detach_ownership_context: false,
                    authoritative_clear_generation: None,
                },
            );
        }
        if claims.is_empty() {
            return Ok(Self { vms: Vec::new() });
        }

        // Operation-scoped callers (failed-operation revert/establishment) must not
        // treat their own optimistic desired write as independent evidence.
        // Projection passes NULL and remains fail-closed across all desired
        // evidence, which is what keeps the compatibility scalar conservative.
        let desired_rows = sqlx::query(
            "SELECT attached_vm_id AS vm_id, desired_generation AS generation
             FROM volume_desired_state
             WHERE volume_id = ?1
               AND attached_vm_id IS NOT NULL
               AND (
                   ?2 IS NULL
                   OR attachment_operation_id IS NULL
                   OR attachment_operation_id != ?2
               )",
        )
        .bind(volume_id)
        .bind(excluded_attachment_operation_id)
        .fetch_all(&mut *conn)
        .await?;
        for row in desired_rows {
            let vm_id: String = row.get("vm_id");
            if let Some(claim) = claims.get_mut(&vm_id) {
                claim.evidence_generations.push(row.get("generation"));
            }
        }

        let legacy_rows = sqlx::query(
            "SELECT legacy_attached_vm_id AS vm_id
             FROM volume_observed_state
             WHERE volume_id = ?1
               AND legacy_runtime_status = 'Attached'
               AND legacy_attached_vm_id IS NOT NULL",
        )
        .bind(volume_id)
        .fetch_all(&mut *conn)
        .await?;
        for row in legacy_rows {
            let vm_id: String = row.get("vm_id");
            if let Some(claim) = claims.get_mut(&vm_id) {
                claim.has_legacy_identity = true;
            }
        }

        let source_rows = sqlx::query(
            "SELECT s.attached_vm_id AS vm_id, s.observed_generation AS generation
             FROM volume_attachment_observed_state s
             JOIN live_vms v ON v.vm_id = s.attached_vm_id
             LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
             WHERE s.volume_id = ?1
               AND s.runtime_status = 'Attached'
               AND s.attached_vm_id IS NOT NULL
               AND (
                    COALESCE(vds.target_node_id, v.node_id) IS NULL
                    OR COALESCE(vds.target_node_id, v.node_id) = s.source_node_id
               )",
        )
        .bind(volume_id)
        .fetch_all(&mut *conn)
        .await?;
        for row in source_rows {
            // A named source row is claimant evidence only for the VM's own
            // placement node. An unplaced VM has no placement authority, so
            // its positive identity remains valid from any source. Joining
            // live_vms also drops rows naming a terminal DeleteVm tombstone.
            let vm_id: String = row.get("vm_id");
            if let Some(claim) = claims.get_mut(&vm_id) {
                claim.evidence_generations.push(row.get("generation"));
            }
        }

        // A non-Attached report from the VM's own placement node is an
        // authoritative clear for that VM, even when another node still has a
        // stale positive row. Non-authoritative home reports never enter this
        // map, so they cannot fence a cross-node survivor.
        let clear_rows = sqlx::query(
            "SELECT v.vm_id AS vm_id, s.observed_generation AS generation
             FROM volume_attachment_observed_state s
             JOIN live_vms v
             LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
             WHERE s.volume_id = ?1
               AND LOWER(s.runtime_status) <> 'attached'
               AND COALESCE(vds.target_node_id, v.node_id) = s.source_node_id",
        )
        .bind(volume_id)
        .fetch_all(&mut *conn)
        .await?;
        for row in clear_rows {
            let vm_id: String = row.get("vm_id");
            let generation: i64 = row.get("generation");
            if let Some(claim) = claims.get_mut(&vm_id) {
                claim.authoritative_clear_generation = Some(
                    claim
                        .authoritative_clear_generation
                        .map_or(generation, |current| current.max(generation)),
                );
            }
        }

        // Source rows can be cleaned up after they have superseded older
        // evidence. Merge the durable clear fence so survivor reconstruction
        // does not resurrect that evidence when the row disappears.
        let durable_clear_rows = sqlx::query(
            "SELECT vm_id, cleared_through_generation AS generation
             FROM volume_attachment_authoritative_clear
             WHERE volume_id = ?1",
        )
        .bind(volume_id)
        .fetch_all(&mut *conn)
        .await?;
        for row in durable_clear_rows {
            let vm_id: String = row.get("vm_id");
            let generation: i64 = row.get("generation");
            if let Some(claim) = claims.get_mut(&vm_id) {
                claim.authoritative_clear_generation = Some(
                    claim
                        .authoritative_clear_generation
                        .map_or(generation, |current| current.max(generation)),
                );
            }
        }

        // Fold the journal per VM in topology order. A successful detach consumes
        // every earlier attach for that VM, including pre-0098 operations that
        // cannot have a retirement row. A dispatched non-successful operation
        // is ambiguous and remains fail-closed evidence; a never-dispatched
        // row proves nothing.
        let operation_rows = sqlx::query(
            "SELECT operation_id, operation_type, status, dispatch_attempts, correlation_id,
                    desired_generation
             FROM operations
             WHERE LOWER(resource_kind) = 'volume'
               AND resource_id = ?1
               AND operation_type IN ('AttachVolume', 'DetachVolume')
             ORDER BY
               CASE WHEN desired_generation IS NULL THEN 0 ELSE 1 END,
               desired_generation,
               rowid",
        )
        .bind(volume_id)
        .fetch_all(&mut *conn)
        .await?;
        let mut journal_evidence: HashMap<String, Vec<i64>> = HashMap::new();
        for row in operation_rows {
            let operation_id: String = row.get("operation_id");
            let operation_type: String = row.get("operation_type");
            let status: String = row.get("status");
            let dispatch_attempts: i64 = row.get("dispatch_attempts");
            let correlation_id: Option<String> = row.get("correlation_id");
            let Some(vm_id) = correlation_target_vm(correlation_id.as_deref()) else {
                continue;
            };
            if !claims.contains_key(vm_id) {
                continue;
            }
            let parsed_status = status.parse::<OperationStatus>().ok();
            // The terminal revert path updates the operation status before it
            // validates the runtime observation. Keep the current failed
            // detach as ownership context for that one read, while all
            // historical terminal detaches remain irrelevant to projection.
            let current_failed_detach = excluded_attachment_operation_id
                .is_some_and(|current| current == operation_id)
                && parsed_status.is_some_and(|status| {
                    status.is_terminal() && status != OperationStatus::Succeeded
                });
            if operation_type == "DetachVolume"
                && (parsed_status.is_some_and(|status| status.is_active()) || current_failed_detach)
            {
                if let Some(claim) = claims.get_mut(vm_id) {
                    claim.has_detach_ownership_context = true;
                }
            }
            let generation = row.get::<Option<i64>, _>("desired_generation").unwrap_or(0);
            let evidence = journal_evidence.entry(vm_id.to_string()).or_default();
            match operation_type.as_str() {
                "AttachVolume" => {
                    if status == "Succeeded" || dispatch_attempts > 0 {
                        evidence.push(generation);
                    }
                }
                "DetachVolume" => {
                    if status == "Succeeded" {
                        evidence.clear();
                    } else if dispatch_attempts > 0 {
                        evidence.push(generation);
                    }
                }
                _ => {}
            }
        }
        for (vm_id, generations) in journal_evidence {
            if let Some(claim) = claims.get_mut(&vm_id) {
                claim.journal_evidence_generations = generations;
            }
        }

        Ok(Self {
            vms: claims.into_values().collect(),
        })
    }

    /// The authoritative clear fence for `vm_id`, including both the current
    /// source row and the durable 0099 record.
    pub(crate) fn vm_authoritative_clear_generation(&self, vm_id: &str) -> Option<i64> {
        self.vms
            .iter()
            .find(|claim| claim.vm_id == vm_id)
            .and_then(|claim| claim.authoritative_clear_generation)
    }

    /// Whether `generation` is an observation at or below the VM's
    /// authoritative clear. Such a report is stale even if it is still the
    /// newest row on its source node.
    pub(crate) fn vm_source_generation_is_cleared(&self, vm_id: &str, generation: i64) -> bool {
        self.vms
            .iter()
            .find(|claim| claim.vm_id == vm_id)
            .is_some_and(|claim| claim.source_generation_is_cleared(generation))
    }

    fn has_authoritative_clear(&self) -> bool {
        self.vms
            .iter()
            .any(|claim| claim.authoritative_clear_generation.is_some())
    }

    /// Whether any live VM can claim an identity-less source row at
    /// `(source_node_id, generation)`.
    ///
    /// Placed VMs claim with attachment evidence not covered by their
    /// retirement or authoritative clear. A non-terminal detach targeting the
    /// VM also supplies ownership context for an embedded/pre-journal
    /// old-agent `Attached`/NULL report from its own node, but only while no
    /// durable detachment fence exists. The row itself must be newer than the
    /// clear: an old-agent row written before the VM's own node reported
    /// `Available` cannot become live again just because the VM moved back.
    /// Unplaced VMs keep fail-closed semantics above the clear.
    fn source_has_active_claimant(
        &self,
        source_node_id: &str,
        generation: i64,
        retirements: &VolumeAttachmentRetirements,
    ) -> bool {
        self.vms.iter().any(|claim| {
            claim.claims_identity_less_source(
                source_node_id,
                generation,
                retirements.get(&claim.vm_id),
            )
        })
    }

    /// Live VMs with globally reconstructable attachment evidence.
    ///
    /// An agent reports only one VM identity per source row (the
    /// lexicographically smallest). The survivor may be on the reporting node,
    /// on another node, or temporarily unplaced, so reconstruction is global:
    /// the source row's node is not an authority boundary for attachment
    /// evidence. Journal, desired-state, named-source, and legacy evidence all
    /// participate. A per-VM retirement fence and the VM's own authoritative
    /// non-`Attached` source row still apply, so retired identities and stale
    /// journal/desired evidence cannot be resurrected.
    fn attachment_survivors(&self, retirements: &VolumeAttachmentRetirements) -> Vec<String> {
        self.vms
            .iter()
            .filter(|claim| claim.has_active_survivor_claim(retirements.get(&claim.vm_id)))
            .map(|claim| claim.vm_id.clone())
            .collect()
    }

    /// Per-VM form of [`Self::attachment_survivors`] for establishment and
    /// revert checks. This lets a source row that names a retired VM avoid
    /// blocking a different VM's independently proven attachment.
    pub(crate) fn vm_is_attachment_survivor(
        &self,
        vm_id: &str,
        retirements: &VolumeAttachmentRetirements,
    ) -> bool {
        self.vms
            .iter()
            .find(|claim| claim.vm_id == vm_id)
            .is_some_and(|claim| claim.has_active_survivor_claim(retirements.get(&claim.vm_id)))
    }

    /// Whether any live VM blocks retirement of the identity-less frozen
    /// legacy baseline.
    ///
    /// The baseline has no reporting node. Live placed VMs block only with an
    /// active attachment claim; live unplaced VMs block unless they have any
    /// retirement at all (the baseline generation cannot fence a frozen
    /// pre-source snapshot).
    fn legacy_has_active_claimant(&self, retirements: &VolumeAttachmentRetirements) -> bool {
        self.vms
            .iter()
            .any(|claim| claim.has_active_legacy_claim(retirements.get(&claim.vm_id)))
    }

    /// Whether `vm_id` is an active claimant of an identity-less source row
    /// at `(source_node_id, generation)`. The scalar projection decides
    /// whether the row has any claimant; establishment uses this per-VM view
    /// so a retired VM without post-retirement re-attach evidence cannot be
    /// re-established by a row that belongs to a surviving claimant.
    pub(crate) fn vm_claims_source(
        &self,
        vm_id: &str,
        source_node_id: &str,
        generation: i64,
        retirements: &VolumeAttachmentRetirements,
    ) -> bool {
        let Some(claim) = self.vms.iter().find(|claim| claim.vm_id == vm_id) else {
            return false;
        };
        claim.claims_identity_less_source(source_node_id, generation, retirements.get(vm_id))
    }

    /// Whether `vm_id` is an active claimant of the identity-less frozen
    /// legacy baseline. Mirrors [`Self::vm_claims_source`] for a baseline that
    /// has no reporting node and whose generation cannot fence retirement.
    pub(crate) fn vm_claims_legacy(
        &self,
        vm_id: &str,
        retirements: &VolumeAttachmentRetirements,
    ) -> bool {
        let Some(claim) = self.vms.iter().find(|claim| claim.vm_id == vm_id) else {
            return false;
        };
        claim.has_active_legacy_claim(retirements.get(vm_id))
    }
}

/// Whether an identity-less (old-agent) source row at
/// `(source_node_id, generation)` can be retired.
///
/// The report has no VM identity, so ownership is inferred from active
/// attachment claims rather than every VM that was ever placed on the node.
/// Retirement requires durable attribution to the reporting node and no
/// surviving claimant. A retired VM without post-retirement re-attach evidence
/// does not block a newer identity-less row, even when its retirement
/// generation is below the report generation.
pub(crate) async fn identity_less_source_retired_in(
    conn: &mut sqlx::SqliteConnection,
    source_node_id: &str,
    generation: i64,
    retirements: &VolumeAttachmentRetirements,
    claimants: &VolumeAttachmentClaimants,
) -> Result<bool, StoreError> {
    if !retirements
        .attributable_to_source_in(conn, source_node_id)
        .await?
    {
        return Ok(false);
    }
    Ok(!claimants.source_has_active_claimant(source_node_id, generation, retirements))
}

/// Whether an identity-less frozen legacy baseline can be retired.
///
/// The baseline generation cannot fence this decision: the legacy columns are
/// a frozen pre-source snapshot and cannot represent a later re-attach. Any
/// retirement proves consumption. With no live VMs, any retirement suffices;
/// otherwise live unplaced VMs need a retirement and live placed VMs block
/// only with an active attachment claim.
pub(crate) fn identity_less_legacy_retired_in(
    retirements: &VolumeAttachmentRetirements,
    claimants: &VolumeAttachmentClaimants,
) -> bool {
    if claimants.legacy_has_active_claimant(retirements) {
        return false;
    }
    // Without a retirement, only a durable authoritative clear proves that
    // the frozen identity-less baseline was consumed. Preserve the old
    // fail-closed behavior when neither kind of evidence exists.
    !retirements.is_empty() || claimants.has_authoritative_clear()
}

#[derive(Clone)]
pub struct ObservedStateRepository {
    pool: StorePool,
}

impl ObservedStateRepository {
    pub fn new(pool: StorePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &StorePool {
        &self.pool
    }

    pub async fn upsert_node(&self, input: &NodeObservedStateInput) -> Result<(), StoreError> {
        sqlx::query(UPSERT_NODE_OBSERVED_STATE_SQL)
            .bind(input.node_id.as_str())
            .bind(generation_to_i64(input.observed_generation)?)
            .bind(input.observed_state.as_str())
            .bind(&input.health_status)
            .bind(&input.runtime_status)
            .bind(&input.state_reason)
            .bind(input.entered_unix_ms)
            .bind(input.observed_unix_ms)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Record a node's acknowledged desired-state generation.
    ///
    /// `audit` is the request's pre-minted audit-outbox row (#706). When
    /// present, the acknowledgement and the outbox enqueue share one
    /// transaction, so a missing observed-state row commits neither.
    pub async fn acknowledge_node_generation(
        &self,
        node_id: &NodeId,
        observed_generation: Generation,
        observed_unix_ms: i64,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        match audit {
            None => {
                let mut conn = self.pool.acquire().await?;
                Self::acknowledge_node_generation_on(
                    &mut conn,
                    node_id,
                    observed_generation,
                    observed_unix_ms,
                )
                .await
            }
            Some(audit) => {
                let mut tx = self.pool.begin().await?;
                Self::acknowledge_node_generation_on(
                    &mut tx,
                    node_id,
                    observed_generation,
                    observed_unix_ms,
                )
                .await?;
                enqueue_adopted_row(&mut tx, audit).await?;
                tx.commit().await?;
                Ok(())
            }
        }
    }

    async fn acknowledge_node_generation_on(
        conn: &mut sqlx::SqliteConnection,
        node_id: &NodeId,
        observed_generation: Generation,
        observed_unix_ms: i64,
    ) -> Result<(), StoreError> {
        let result = sqlx::query(ACK_NODE_OBSERVED_GENERATION_SQL)
            .bind(node_id.as_str())
            .bind(generation_to_i64(observed_generation)?)
            .bind(observed_unix_ms)
            .execute(&mut *conn)
            .await?;

        if result.rows_affected() == 0 {
            return Err(StoreError::NotFound {
                entity: "node_observed_state",
                id: node_id.to_string(),
            });
        }

        Ok(())
    }

    /// The node a VM is currently observed running on (its placement
    /// authority for ingestion contract v1): `None` when the VM is
    /// unknown or has no observed node. The monitoring ingest path uses
    /// this to reject batches claiming VM samples for VMs the
    /// authenticated sender does not own — a node may never write
    /// another node's VM telemetry.
    pub async fn vm_reporting_node(
        &self,
        vm_id: &ResourceId,
    ) -> Result<Option<NodeId>, StoreError> {
        let node: Option<String> =
            sqlx::query_scalar("SELECT node_id FROM vm_observed_state WHERE vm_id = ? LIMIT 1")
                .bind(vm_id.as_str())
                .fetch_optional(&self.pool)
                .await?
                .flatten();
        match node {
            None => Ok(None),
            Some(raw) => match NodeId::new(&raw) {
                Ok(id) => Ok(Some(id)),
                // A malformed node_id is store corruption, not a
                // placement decision: surface it loudly and fail the
                // ownership check closed (None ⇒ the sender cannot
                // prove ownership).
                Err(e) => {
                    tracing::warn!(
                        vm_id = vm_id.as_str(),
                        error = %e,
                        "vm_observed_state carries a malformed node_id; failing ownership closed"
                    );
                    Ok(None)
                }
            },
        }
    }

    pub async fn upsert_vm(&self, input: &VmObservedStateInput) -> Result<(), StoreError> {
        let result = sqlx::query(UPSERT_VM_OBSERVED_STATE_SQL)
            .bind(input.vm_id.as_str())
            .bind(generation_to_i64(input.observed_generation)?)
            .bind(&input.runtime_status)
            .bind(&input.health_status)
            .bind(input.node_id.as_ref().map(NodeId::as_str))
            .bind(input.cloud_hypervisor_pid)
            .bind(&input.api_socket_path)
            .bind(input.last_transition_unix_ms)
            .bind(&input.last_error)
            .bind(input.observed_unix_ms)
            .bind(&input.observed_power_state)
            .bind(input.memory_actual_bytes)
            .execute(&self.pool)
            .await;

        match result {
            Ok(_) => Ok(()),
            Err(sqlx::Error::Database(db_err)) if db_err.is_foreign_key_violation() => {
                Err(self.classify_vm_foreign_key_violation(input).await)
            }
            Err(e) => Err(StoreError::from(e)),
        }
    }

    /// #1246: converge a completed migration's VM observed state onto the
    /// destination node in the migration's global lifecycle generation (or
    /// the placement generation on the documented legacy lane).
    ///
    /// Runs inside the migration completion transaction, after placement has
    /// moved and `vms.placement_generation` has advanced. A stale source
    /// report below the convergence generation is fenced by the monotonic
    /// upsert guard; a newer observation already present is never rewound.
    /// `lifecycle_generation` is the global migration operation generation
    /// used to fence newer VM lifecycle operations. Returns whether the
    /// convergence row was written (the lifecycle/desired-state guards can
    /// intentionally make it a no-op).
    pub async fn converge_migrated_vm_observed_state_on(
        conn: &mut sqlx::SqliteConnection,
        vm_id: &str,
        node_id: &str,
        observed_generation: Generation,
        lifecycle_generation: Generation,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(CONVERGE_MIGRATED_VM_OBSERVED_STATE_SQL)
            .bind(vm_id)
            .bind(generation_to_i64(observed_generation)?)
            .bind(node_id)
            .bind(generation_to_i64(lifecycle_generation)?)
            .execute(&mut *conn)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// SQLite does not report which constraint an FK violation came from, so
    /// resolve the actual missing parent by existence instead of guessing from
    /// which optional column happened to be populated. In particular, a
    /// `VmStateReport` that still carries a `node_id` for a VM whose `vms` row
    /// was deleted must be reported as `entity = "vm"`, not `"node"`.
    async fn classify_vm_foreign_key_violation(&self, input: &VmObservedStateInput) -> StoreError {
        let vm_exists = self
            .row_exists(
                "SELECT EXISTS(SELECT 1 FROM vms WHERE vm_id = $1)",
                input.vm_id.as_str(),
            )
            .await;
        if vm_exists == Some(false) {
            return StoreError::NotFound {
                entity: "vm",
                id: input.vm_id.to_string(),
            };
        }

        if let Some(node_id) = &input.node_id {
            let node_exists = self
                .row_exists(
                    "SELECT EXISTS(SELECT 1 FROM nodes WHERE node_id = $1)",
                    node_id.as_str(),
                )
                .await;
            if node_exists == Some(false) {
                return StoreError::NotFound {
                    entity: "node",
                    id: node_id.to_string(),
                };
            }
        }

        // The classification queries failed (or the FK target is not one of
        // the two parents above): keep the historical guess rather than
        // inventing a different entity.
        match &input.node_id {
            Some(node_id) => StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
            },
            None => StoreError::NotFound {
                entity: "vm",
                id: input.vm_id.to_string(),
            },
        }
    }

    async fn row_exists(&self, sql: &'static str, id: &str) -> Option<bool> {
        sqlx::query_scalar::<_, i64>(sql)
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .ok()
            .map(|value| value != 0)
    }

    fn acknowledge_generation_error(
        error: sqlx::Error,
        entity: &'static str,
        id: &str,
    ) -> StoreError {
        match &error {
            sqlx::Error::Database(db_err) if db_err.is_foreign_key_violation() => {
                StoreError::NotFound {
                    entity,
                    id: id.to_string(),
                }
            }
            _ => StoreError::from(error),
        }
    }

    /// Record a VM's acknowledged desired-state generation (`audit`
    /// follows [`Self::acknowledge_node_generation`]).
    pub async fn acknowledge_vm_generation(
        &self,
        vm_id: &ResourceId,
        observed_generation: Generation,
        observed_unix_ms: i64,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        match audit {
            None => {
                let mut conn = self.pool.acquire().await?;
                Self::acknowledge_vm_generation_on(
                    &mut conn,
                    vm_id,
                    observed_generation,
                    observed_unix_ms,
                )
                .await
            }
            Some(audit) => {
                let mut tx = self.pool.begin().await?;
                Self::acknowledge_vm_generation_on(
                    &mut tx,
                    vm_id,
                    observed_generation,
                    observed_unix_ms,
                )
                .await?;
                enqueue_adopted_row(&mut tx, audit).await?;
                tx.commit().await?;
                Ok(())
            }
        }
    }

    async fn acknowledge_vm_generation_on(
        conn: &mut sqlx::SqliteConnection,
        vm_id: &ResourceId,
        observed_generation: Generation,
        observed_unix_ms: i64,
    ) -> Result<(), StoreError> {
        sqlx::query(ACK_VM_OBSERVED_GENERATION_SQL)
            .bind(vm_id.as_str())
            .bind(generation_to_i64(observed_generation)?)
            .bind(observed_unix_ms)
            .execute(&mut *conn)
            .await
            .map_err(|e| Self::acknowledge_generation_error(e, "vm", vm_id.as_str()))?;
        Ok(())
    }

    pub async fn upsert_volume(&self, input: &VolumeObservedStateInput) -> Result<(), StoreError> {
        let Some(reporting_node_id) = input.reporting_node_id.as_ref() else {
            // Pre-#1081 callers (and tests that seed a scalar row directly)
            // keep the original single-row behavior.
            return self.upsert_volume_scalar(input).await;
        };
        self.upsert_volume_from_source(input, reporting_node_id)
            .await
    }

    async fn upsert_volume_scalar(
        &self,
        input: &VolumeObservedStateInput,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        let input = sanitize_tombstoned_attachment_in(&mut tx, input).await?;
        sqlx::query(UPSERT_VOLUME_OBSERVED_STATE_SQL)
            .bind(input.volume_id.as_str())
            .bind(generation_to_i64(input.observed_generation)?)
            .bind(&input.runtime_status)
            .bind(&input.health_status)
            .bind(input.attached_vm_id.as_ref().map(ResourceId::as_str))
            .bind(&input.device_path)
            .bind(&input.export_path)
            .bind(input.last_transition_unix_ms)
            .bind(input.observed_unix_ms)
            .execute(&mut *tx)
            .await
            .map_err(|e| volume_observed_fk_error(&input, e))?;
        // A caller that explicitly uses the legacy scalar path is supplying
        // legacy evidence, so keep the fallback baseline in sync with it.
        sqlx::query(
            "UPDATE volume_observed_state
             SET legacy_observed_generation = observed_generation,
                 legacy_runtime_status = runtime_status,
                 legacy_attached_vm_id = attached_vm_id
             WHERE volume_id = ?1",
        )
        .bind(input.volume_id.as_str())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Persist the report's attachment claim under its reporting node, then
    /// rebuild the scalar compatibility row.
    ///
    /// The source-local generation and the volume-wide generation are
    /// deliberately independent: a home-node resize can advance the volume
    /// row while a VM node's older attachment report is still the only
    /// evidence that the cross-node attachment exists.
    async fn upsert_volume_from_source(
        &self,
        input: &VolumeObservedStateInput,
        reporting_node_id: &NodeId,
    ) -> Result<(), StoreError> {
        let generation = generation_to_i64(input.observed_generation)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        // A report captured before DeleteVm completed may still name the
        // deleted VM. Persist it as identity-less evidence instead of
        // violating the VM FK after hard cleanup or reviving the attachment.
        let input = sanitize_tombstoned_attachment_in(&mut tx, input).await?;

        // The first source report is the upgrade boundary for this volume.
        // Capture the pre-source scalar row before the compatibility upsert
        // below can overwrite it. The NOT EXISTS guard makes later reports
        // leave the baseline alone: a source-derived projection must never
        // be promoted to legacy evidence.
        sqlx::query(
            "UPDATE volume_observed_state
             SET legacy_observed_generation = observed_generation,
                 legacy_runtime_status = runtime_status,
                 legacy_attached_vm_id = attached_vm_id
             WHERE volume_id = ?1
               AND legacy_observed_generation IS NULL
               AND NOT EXISTS (
                   SELECT 1 FROM volume_attachment_observed_state
                   WHERE volume_id = ?1
               )",
        )
        .bind(input.volume_id.as_str())
        .execute(&mut *tx)
        .await?;

        sqlx::query(UPSERT_VOLUME_ATTACHMENT_SOURCE_SQL)
            .bind(input.volume_id.as_str())
            .bind(reporting_node_id.as_str())
            .bind(generation)
            .bind(&input.runtime_status)
            .bind(input.attached_vm_id.as_ref().map(ResourceId::as_str))
            .bind(input.observed_unix_ms)
            .execute(&mut *tx)
            .await
            .map_err(|e| volume_observed_fk_error(&input, e))?;

        // Preserve the existing monotonic volume-row behavior for the
        // volume-wide generation, health, paths, and timestamps.
        sqlx::query(UPSERT_VOLUME_OBSERVED_STATE_SQL)
            .bind(input.volume_id.as_str())
            .bind(generation)
            .bind(&input.runtime_status)
            .bind(&input.health_status)
            .bind(input.attached_vm_id.as_ref().map(ResourceId::as_str))
            .bind(&input.device_path)
            .bind(&input.export_path)
            .bind(input.last_transition_unix_ms)
            .bind(input.observed_unix_ms)
            .execute(&mut *tx)
            .await
            .map_err(|e| volume_observed_fk_error(&input, e))?;

        self.refresh_volume_attachment_projection(&mut tx, &input)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Rebuild the scalar `runtime_status`/`attached_vm_id` projection from
    /// the per-source attachment evidence.
    ///
    /// A known identity is authoritative only when the reporting node is the
    /// VM's placement node. A home-node negative cannot speak for a VM that
    /// runs elsewhere. When placement is unknown (legacy rows), a positive
    /// identity wins over a negative from another node: the positive report
    /// is the only evidence that names the attachment.
    async fn refresh_volume_attachment_projection(
        &self,
        conn: &mut sqlx::SqliteConnection,
        input: &VolumeObservedStateInput,
    ) -> Result<(), StoreError> {
        self.project_volume_attachment_in(
            conn,
            input.volume_id.as_str(),
            generation_to_i64(input.observed_generation)?,
            &input.runtime_status,
            input.attached_vm_id.as_ref().map(ResourceId::as_str),
            input.reporting_node_id.as_ref().map(NodeId::as_str),
        )
        .await
    }

    /// Store-internal projection entry point for terminal operation
    /// transactions.
    ///
    /// Callers must first persist any per-VM retirement and converge the
    /// scalar generation. This rebuilds only the attachment status/identity,
    /// so a successful detach of one VM on a shareable volume leaves the
    /// scalar pointing at another VM's still-live authoritative evidence in
    /// the same transaction.
    pub(crate) async fn project_volume_attachment_in(
        &self,
        conn: &mut sqlx::SqliteConnection,
        volume_id: &str,
        fallback_generation: i64,
        fallback_runtime_status: &str,
        fallback_attached_vm_id: Option<&str>,
        fallback_source_node_id: Option<&str>,
    ) -> Result<(), StoreError> {
        let volume_node_id: Option<String> =
            sqlx::query_scalar("SELECT node_id FROM volumes WHERE volume_id = ?1")
                .bind(volume_id)
                .fetch_optional(&mut *conn)
                .await?
                .flatten();

        // Preserve authoritative clears before reading the claimant model. The
        // source row may later be cleaned up with its node; the clear must
        // continue fencing the older journal/desired/legacy evidence it already
        // superseded.
        persist_authoritative_volume_clears_in(&mut *conn, volume_id).await?;
        let retirements = VolumeAttachmentRetirements::load(&mut *conn, volume_id).await?;
        // Scalar projection is fail-closed: it must include every desired
        // claimant, including an in-flight operation's optimistic pointer.
        let claimants = VolumeAttachmentClaimants::load(&mut *conn, volume_id, None).await?;
        let retired_at_or_below =
            |vm_id: &str, generation: i64| retirements.retired_at_or_below(vm_id, generation);

        let rows = sqlx::query(
            "SELECT source_node_id, observed_generation, runtime_status, attached_vm_id,
                    observed_unix_ms
             FROM volume_attachment_observed_state
             WHERE volume_id = ?1",
        )
        .bind(volume_id)
        .fetch_all(&mut *conn)
        .await?;

        let mut known_positive: Vec<String> = Vec::new();
        let mut unplaced_positive: Vec<String> = Vec::new();
        let mut unknown_positive = false;
        let mut saw_retired_unknown = false;
        let mut base_status: Option<(i64, i64, String, String)> = None;

        for row in &rows {
            let source_node_id: String = row.get("source_node_id");
            let generation: i64 = row.get("observed_generation");
            let runtime_status: String = row.get("runtime_status");
            let attached_vm_id: Option<String> = row.get("attached_vm_id");
            let observed_unix_ms: i64 = row.get("observed_unix_ms");
            let is_attached = runtime_status.eq_ignore_ascii_case("Attached");
            let retired_named_vm = is_attached
                && attached_vm_id
                    .as_deref()
                    .is_some_and(|vm_id| retired_at_or_below(vm_id, generation));
            // A per-VM authoritative clear fences source evidence just like a
            // retirement fence, but it can be written by a telemetry report
            // without any terminal operation. The durable 0099 row is merged
            // into the claimant model, so this remains true after the source
            // row itself has been cleaned up.
            let cleared_named_vm = is_attached
                && attached_vm_id.as_deref().is_some_and(|vm_id| {
                    claimants.vm_source_generation_is_cleared(vm_id, generation)
                });
            let named_evidence_fenced = retired_named_vm || cleared_named_vm;
            // An old-agent report has no VM identity. It is retired only when
            // durable retirement is attributable to this source node and no
            // live VM has an active attachment claim for it. A retired VM
            // without post-retirement re-attach evidence does not keep the
            // row alive, even when the report generation is newer than the
            // retirement.
            let retired_unknown = is_attached
                && attached_vm_id.is_none()
                && identity_less_source_retired_in(
                    &mut *conn,
                    &source_node_id,
                    generation,
                    &retirements,
                    &claimants,
                )
                .await?;
            saw_retired_unknown |= retired_unknown;

            // Resolve the row's authority once. A named positive is
            // authoritative only on the VM's placement node; an identity-less
            // positive requires a node that could actually host the owner.
            let named_authority = if is_attached {
                match attached_vm_id.as_deref() {
                    Some(vm_id) => Some(
                        self.vm_source_authority(
                            &mut *conn,
                            &source_node_id,
                            volume_node_id.as_deref(),
                            vm_id,
                        )
                        .await?,
                    ),
                    None => None,
                }
            } else {
                None
            };
            let unknown_allowed = is_attached
                && attached_vm_id.is_none()
                && Self::source_can_report_unknown_attachment(
                    &source_node_id,
                    generation,
                    &retirements,
                    &claimants,
                );

            // A retired attachment is not a status candidate. A stale
            // Attached row from before the successful detach must not become
            // the projection's fallback after its positive evidence is
            // filtered out. A non-authoritative positive (for example a
            // home-node report naming a VM that runs elsewhere) is not a
            // status candidate either: the VM node's authoritative clear must
            // survive it.
            let base_candidate = if !is_attached {
                true
            } else if attached_vm_id.is_some() {
                named_authority != Some(VmSourceAuthority::NotAuthoritative)
            } else {
                unknown_allowed
            };
            if !named_evidence_fenced && !retired_unknown && base_candidate {
                let base_key = (
                    generation,
                    observed_unix_ms,
                    source_node_id.clone(),
                    runtime_status.clone(),
                );
                if base_status.as_ref().is_none_or(|current| {
                    (&base_key.0, &base_key.1, &base_key.2) > (&current.0, &current.1, &current.2)
                }) {
                    base_status = Some(base_key);
                }
            }

            if !is_attached || named_evidence_fenced || retired_unknown {
                continue;
            }
            match attached_vm_id {
                Some(vm_id) => {
                    match named_authority.unwrap_or(VmSourceAuthority::NoPlacement) {
                        VmSourceAuthority::Authoritative => known_positive.push(vm_id),
                        // Legacy/embedded rows may predate VM placement.
                        // Their positive identity is the only evidence that
                        // the attachment exists; a home-node negative cannot
                        // erase it.
                        VmSourceAuthority::NoPlacement => unplaced_positive.push(vm_id),
                        VmSourceAuthority::NotAuthoritative => {}
                    }
                }
                None => {
                    if unknown_allowed {
                        unknown_positive = true;
                    }
                }
            }
        }

        // Merge the pre-source scalar baseline. A VM-node source row or a
        // successful per-VM retirement supersedes the baseline; an unrelated
        // home-node report must not erase it. For an identity-less legacy
        // report, source rows from every VM-hosting node are the more
        // specific post-upgrade evidence and supersede it.
        let mut legacy_positive: Vec<String> = Vec::new();
        let mut legacy_unknown = false;
        let mut retire_legacy_to_projection = false;
        if let Some(legacy) = legacy_volume_attachment_observation_in(&mut *conn, volume_id).await?
        {
            if legacy.runtime_status.eq_ignore_ascii_case("Attached") {
                match legacy.attached_vm_id {
                    Some(vm_id) => {
                        if retirements.get(&vm_id).is_some()
                            || claimants
                                .vm_authoritative_clear_generation(&vm_id)
                                .is_some()
                        {
                            // A successful detach or an authoritative clear
                            // already consumed this legacy identity. The
                            // legacy columns are a frozen pre-source baseline
                            // and cannot represent a later re-attach, so
                            // generation does not make them valid again.
                            // Persist the supersession so source cleanup
                            // cannot resurrect it.
                            retire_legacy_to_projection = true;
                        } else if volume_vm_authoritative_source_exists_in(
                            &mut *conn, volume_id, &vm_id,
                        )
                        .await?
                        {
                            // The VM's own node has superseded the legacy
                            // baseline. Retire it into the current
                            // projection so a later source-row cleanup
                            // cannot resurrect the pre-upgrade identity.
                            retire_legacy_to_projection = true;
                        } else {
                            legacy_positive.push(vm_id);
                        }
                    }
                    None => {
                        if Self::vm_nodes_have_source_in(&mut *conn, volume_id).await?
                            || identity_less_legacy_retired_in(&retirements, &claimants)
                        {
                            retire_legacy_to_projection = true;
                        } else {
                            legacy_unknown = true;
                        }
                    }
                }
            }
        }

        known_positive.sort();
        known_positive.dedup();
        unplaced_positive.extend(legacy_positive);
        unplaced_positive.sort();
        unplaced_positive.dedup();
        // Reconstruction is global rather than tied to the rows that happened
        // to name a retired VM. A successful detach can leave zero source rows,
        // only a home-node Available row, or a late identity-less home row; the
        // surviving VM's own journal/desired evidence must still be projected.
        let mut attachment_survivors = claimants.attachment_survivors(&retirements);
        attachment_survivors.sort();
        attachment_survivors.dedup();
        let (runtime_status, attached_vm_id) =
            if let Some(vm_id) = known_positive.first().or_else(|| unplaced_positive.first()) {
                ("Attached".to_string(), Some(vm_id.clone()))
            } else if unknown_positive || legacy_unknown {
                // A live identity-less source row keeps its additive-empty
                // identity. Attachment survivors are the fallback only when no
                // such row survives; naming a journal-proven VM must not
                // replace the old-agent identity-less projection.
                ("Attached".to_string(), None)
            } else if let Some(vm_id) = attachment_survivors.first() {
                // No admissible positive row names a survivor, but journal or
                // desired/source evidence proves one independently. Project it
                // instead of falling through to the stale/negative fallback.
                ("Attached".to_string(), Some(vm_id.clone()))
            } else {
                // Never let the raw report that produced a filtered source row
                // become the fallback. Non-authoritative named rows and
                // identity-less rows with no possible owner are not attachment
                // evidence just because they are the newest report.
                let fallback_is_attached = fallback_runtime_status.eq_ignore_ascii_case("Attached");
                let mut fallback_admissible = true;
                if fallback_is_attached {
                    if let Some(vm_id) = fallback_attached_vm_id {
                        if retired_at_or_below(vm_id, fallback_generation)
                            || claimants.vm_source_generation_is_cleared(vm_id, fallback_generation)
                            || vm_is_delete_tombstone_in(&mut *conn, vm_id).await?
                        {
                            fallback_admissible = false;
                        } else if let Some(source_node_id) = fallback_source_node_id {
                            if self
                                .vm_source_authority(
                                    &mut *conn,
                                    source_node_id,
                                    volume_node_id.as_deref(),
                                    vm_id,
                                )
                                .await?
                                == VmSourceAuthority::NotAuthoritative
                            {
                                fallback_admissible = false;
                            }
                        }
                    } else {
                        match fallback_source_node_id {
                            Some(source_node_id) => {
                                if identity_less_source_retired_in(
                                    &mut *conn,
                                    source_node_id,
                                    fallback_generation,
                                    &retirements,
                                    &claimants,
                                )
                                .await?
                                    || !Self::source_can_report_unknown_attachment(
                                        source_node_id,
                                        fallback_generation,
                                        &retirements,
                                        &claimants,
                                    )
                                {
                                    fallback_admissible = false;
                                }
                            }
                            None => {
                                if saw_retired_unknown {
                                    fallback_admissible = false;
                                }
                            }
                        }
                    }
                }
                let fallback_status = if fallback_is_attached && !fallback_admissible {
                    "Available"
                } else {
                    fallback_runtime_status
                };
                (
                    base_status
                        .map(|(_, _, _, status)| status)
                        .unwrap_or_else(|| fallback_status.to_string()),
                    None,
                )
            };

        sqlx::query(
            "UPDATE volume_observed_state
             SET runtime_status = ?2,
                 attached_vm_id = ?3,
                 updated_at = updated_at
             WHERE volume_id = ?1
               AND EXISTS (
                   SELECT 1 FROM live_volumes lv WHERE lv.volume_id = ?1
               )",
        )
        .bind(volume_id)
        .bind(&runtime_status)
        .bind(&attached_vm_id)
        .execute(&mut *conn)
        .await?;

        if retire_legacy_to_projection {
            // Persist the supersession. The legacy columns now describe the
            // last authoritative projection, not the pre-upgrade scalar, so
            // deleting the source row cannot bring the old identity back.
            sqlx::query(
                "UPDATE volume_observed_state
                 SET legacy_observed_generation = observed_generation,
                     legacy_runtime_status = ?2,
                     legacy_attached_vm_id = ?3
                 WHERE volume_id = ?1",
            )
            .bind(volume_id)
            .bind(runtime_status)
            .bind(attached_vm_id)
            .execute(&mut *conn)
            .await?;
        }
        Ok(())
    }

    async fn vm_source_authority(
        &self,
        conn: &mut sqlx::SqliteConnection,
        source_node_id: &str,
        volume_node_id: Option<&str>,
        vm_id: &str,
    ) -> Result<VmSourceAuthority, StoreError> {
        let placement: Option<(Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT v.node_id, vds.target_node_id \
             FROM live_vms v \
             LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id \
             WHERE v.vm_id = ?1",
        )
        .bind(vm_id)
        .fetch_optional(&mut *conn)
        .await?;
        let Some((vm_node_id, target_node_id)) = placement else {
            return Ok(VmSourceAuthority::NoPlacement);
        };
        let vm_node_id = target_node_id.or(vm_node_id);
        Ok(match vm_node_id.as_deref() {
            Some(vm_node_id) if vm_node_id == source_node_id => VmSourceAuthority::Authoritative,
            Some(_) => VmSourceAuthority::NotAuthoritative,
            // Legacy rows may have no VM placement. A positive identity is
            // still evidence; a home-node negative cannot erase it. When the
            // volume has a distinct home, only that home may speak for an
            // unplaced VM's scalar projection.
            None if volume_node_id.is_none() || volume_node_id == Some(source_node_id) => {
                VmSourceAuthority::Authoritative
            }
            None => VmSourceAuthority::NoPlacement,
        })
    }

    fn source_can_report_unknown_attachment(
        source_node_id: &str,
        generation: i64,
        retirements: &VolumeAttachmentRetirements,
        claimants: &VolumeAttachmentClaimants,
    ) -> bool {
        // An identity-less report can only be positive evidence when a live
        // VM actually claims it. A placed VM needs active attachment evidence
        // (journal/desired/named/legacy) on this node; mere co-location is not
        // ownership, and an unrelated VM on the volume home must not revive a
        // detached/deleted VM's old-agent row. An unplaced VM keeps the
        // existing fail-closed semantics because its location is unknown.
        claimants.source_has_active_claimant(source_node_id, generation, retirements)
    }

    /// Whether source rows cover every node that currently hosts a VM.
    ///
    /// Such rows are the post-upgrade authority that supersedes an
    /// identity-less legacy scalar report. Requiring all VM nodes keeps a
    /// home-node negative (or one VM's clear) from erasing an unknown
    /// attachment that may belong to a VM on another node. Any live VM with
    /// unknown placement fails closed: an empty placed-node set must never
    /// make this vacuously true and retire identity-less legacy evidence.
    pub(crate) async fn vm_nodes_have_source_in(
        conn: &mut sqlx::SqliteConnection,
        volume_id: &str,
    ) -> Result<bool, StoreError> {
        let exists = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM live_vms
             )
             AND NOT EXISTS (
                 SELECT 1
                 FROM live_vms v
                 LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
                 WHERE COALESCE(vds.target_node_id, v.node_id) IS NULL
             )
             AND NOT EXISTS (
                 SELECT 1
                 FROM (
                     SELECT DISTINCT COALESCE(vds.target_node_id, v.node_id) AS node_id
                     FROM live_vms v
                     LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
                     WHERE COALESCE(vds.target_node_id, v.node_id) IS NOT NULL
                 ) vm_nodes
                 WHERE NOT EXISTS (
                     SELECT 1
                     FROM volume_attachment_observed_state s
                     WHERE s.volume_id = ?1
                       AND s.source_node_id = vm_nodes.node_id
                 )
             )",
        )
        .bind(volume_id)
        .fetch_one(&mut *conn)
        .await?;
        Ok(exists)
    }

    /// Record a volume's acknowledged desired-state generation (`audit`
    /// follows [`Self::acknowledge_node_generation`]).
    pub async fn acknowledge_volume_generation(
        &self,
        volume_id: &ResourceId,
        observed_generation: Generation,
        observed_unix_ms: i64,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        match audit {
            None => {
                let mut conn = self.pool.acquire().await?;
                Self::acknowledge_volume_generation_on(
                    &mut conn,
                    volume_id,
                    observed_generation,
                    observed_unix_ms,
                )
                .await
            }
            Some(audit) => {
                let mut tx = self.pool.begin().await?;
                Self::acknowledge_volume_generation_on(
                    &mut tx,
                    volume_id,
                    observed_generation,
                    observed_unix_ms,
                )
                .await?;
                enqueue_adopted_row(&mut tx, audit).await?;
                tx.commit().await?;
                Ok(())
            }
        }
    }

    async fn acknowledge_volume_generation_on(
        conn: &mut sqlx::SqliteConnection,
        volume_id: &ResourceId,
        observed_generation: Generation,
        observed_unix_ms: i64,
    ) -> Result<(), StoreError> {
        sqlx::query(ACK_VOLUME_OBSERVED_GENERATION_SQL)
            .bind(volume_id.as_str())
            .bind(generation_to_i64(observed_generation)?)
            .bind(observed_unix_ms)
            .execute(&mut *conn)
            .await
            .map_err(|e| Self::acknowledge_generation_error(e, "volume", volume_id.as_str()))?;
        Ok(())
    }

    pub async fn insert_vm_metrics(&self, input: &VmMetricsInput) -> Result<(), StoreError> {
        sqlx::query(INSERT_VM_METRICS_SQL)
            .bind(input.vm_id.as_str())
            .bind(input.collected_unix_ms)
            .bind(input.cpu_percent)
            .bind(input.memory_bytes_used)
            .bind(input.memory_bytes_total)
            .bind(input.memory_actual_bytes)
            .bind(input.disk_bytes_read)
            .bind(input.disk_bytes_written)
            .bind(input.net_bytes_rx)
            .bind(input.net_bytes_tx)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn upsert_network(
        &self,
        input: &NetworkObservedStateInput,
    ) -> Result<(), StoreError> {
        sqlx::query(UPSERT_NETWORK_OBSERVED_STATE_SQL)
            .bind(input.network_id.as_str())
            .bind(generation_to_i64(input.observed_generation)?)
            .bind(&input.runtime_status)
            .bind(&input.health_status)
            .bind(&input.exposure_status)
            .bind(input.applied_unix_ms)
            .bind(input.observed_unix_ms)
            .execute(&self.pool)
            .await
            .map_err(|e| match &e {
                sqlx::Error::Database(db_err) if db_err.is_foreign_key_violation() => {
                    StoreError::NotFound {
                        entity: "network",
                        id: input.network_id.to_string(),
                    }
                }
                _ => StoreError::from(e),
            })?;
        Ok(())
    }

    /// Record a network's acknowledged desired-state generation (`audit`
    /// follows [`Self::acknowledge_node_generation`]).
    pub async fn acknowledge_network_generation(
        &self,
        network_id: &ResourceId,
        observed_generation: Generation,
        observed_unix_ms: i64,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(), StoreError> {
        match audit {
            None => {
                let mut conn = self.pool.acquire().await?;
                Self::acknowledge_network_generation_on(
                    &mut conn,
                    network_id,
                    observed_generation,
                    observed_unix_ms,
                )
                .await
            }
            Some(audit) => {
                let mut tx = self.pool.begin().await?;
                Self::acknowledge_network_generation_on(
                    &mut tx,
                    network_id,
                    observed_generation,
                    observed_unix_ms,
                )
                .await?;
                enqueue_adopted_row(&mut tx, audit).await?;
                tx.commit().await?;
                Ok(())
            }
        }
    }

    async fn acknowledge_network_generation_on(
        conn: &mut sqlx::SqliteConnection,
        network_id: &ResourceId,
        observed_generation: Generation,
        observed_unix_ms: i64,
    ) -> Result<(), StoreError> {
        sqlx::query(ACK_NETWORK_OBSERVED_GENERATION_SQL)
            .bind(network_id.as_str())
            .bind(generation_to_i64(observed_generation)?)
            .bind(observed_unix_ms)
            .execute(&mut *conn)
            .await
            .map_err(|e| Self::acknowledge_generation_error(e, "network", network_id.as_str()))?;
        Ok(())
    }
}

#[derive(Clone)]
pub struct NodeObservedStateInput {
    pub node_id: NodeId,
    pub observed_generation: Generation,
    pub observed_state: NodeState,
    pub health_status: Option<String>,
    pub runtime_status: Option<String>,
    pub state_reason: Option<String>,
    pub entered_unix_ms: Option<i64>,
    pub observed_unix_ms: i64,
}

#[derive(Clone)]
pub struct VmObservedStateInput {
    pub vm_id: ResourceId,
    pub observed_generation: Generation,
    pub runtime_status: String,
    pub health_status: Option<String>,
    /// Explicit observed power state (`Running`, `Stopped`, ...). `None`
    /// means no explicit observation was available; it is never derived from
    /// `runtime_status`/desired projection.
    pub observed_power_state: Option<String>,
    /// Truthful live actual guest memory in bytes when reported by the runtime
    /// (`vm.info` top-level `memory_actual_size`). `None` means absent and
    /// clears any stale observation; never derived from configured memory.
    pub memory_actual_bytes: Option<i64>,
    pub node_id: Option<NodeId>,
    pub cloud_hypervisor_pid: Option<i32>,
    pub api_socket_path: Option<String>,
    pub last_error: Option<String>,
    pub last_transition_unix_ms: Option<i64>,
    pub observed_unix_ms: i64,
}

fn volume_observed_fk_error(input: &VolumeObservedStateInput, error: sqlx::Error) -> StoreError {
    match &error {
        sqlx::Error::Database(db_err) if db_err.is_foreign_key_violation() => {
            // SQLite does not report the violated FK. When an attachment
            // identity was supplied it is the VM FK; otherwise it is the
            // volume FK.
            let (entity, id) = if input.attached_vm_id.is_some() {
                (
                    "vm",
                    input
                        .attached_vm_id
                        .as_ref()
                        .map(|v| v.to_string())
                        .unwrap_or_default(),
                )
            } else {
                ("volume", input.volume_id.to_string())
            };
            StoreError::NotFound { entity, id }
        }
        _ => StoreError::from(error),
    }
}

#[derive(Clone)]
pub struct VolumeObservedStateInput {
    pub volume_id: ResourceId,
    pub observed_generation: Generation,
    pub runtime_status: String,
    pub health_status: Option<String>,
    pub attached_vm_id: Option<ResourceId>,
    pub device_path: Option<String>,
    pub export_path: Option<String>,
    pub last_transition_unix_ms: Option<i64>,
    pub observed_unix_ms: i64,
    /// Node that produced this report. `Some` enables source-specific
    /// attachment evidence; `None` retains the legacy scalar-only path.
    pub reporting_node_id: Option<NodeId>,
}

#[derive(Clone)]
pub struct NetworkObservedStateInput {
    pub network_id: ResourceId,
    pub observed_generation: Generation,
    pub runtime_status: String,
    pub health_status: Option<String>,
    pub exposure_status: Option<String>,
    pub applied_unix_ms: Option<i64>,
    pub observed_unix_ms: i64,
}

#[derive(Clone)]
pub struct VmMetricsInput {
    pub vm_id: ResourceId,
    pub collected_unix_ms: i64,
    pub cpu_percent: f64,
    pub memory_bytes_used: i64,
    pub memory_bytes_total: i64,
    pub memory_actual_bytes: Option<i64>,
    pub disk_bytes_read: i64,
    pub disk_bytes_written: i64,
    pub net_bytes_rx: i64,
    pub net_bytes_tx: i64,
}

fn generation_to_i64(generation: Generation) -> Result<i64, StoreError> {
    i64::try_from(generation.get()).map_err(|source| StoreError::InvalidConfiguration {
        reason: format!("generation out of range for bigint column: {source}"),
    })
}
