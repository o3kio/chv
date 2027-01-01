//! Repository for the control-plane `migrations` table (#656).
//!
//! The table is the durable record of a live migration; the migration state
//! machine itself runs as an in-process future. A control-plane restart
//! therefore leaves any non-terminal row behind with no task attached to it.
//! [`MigrationRepository::reconcile_interrupted`] is the guarded transition
//! that records such a row as interrupted in a way an operator (or the
//! migration reaper) can act on.

use crate::{StoreError, StorePool};

/// A row from the `migrations` table, including the restart-recovery columns
/// added by migration `0065` and the agent-cancel bookkeeping added by `0070`.
#[derive(Debug, Clone, sqlx::FromRow, PartialEq, Eq)]
pub struct MigrationRecord {
    pub migration_id: String,
    pub operation_id: String,
    pub vm_id: String,
    pub source_node_id: String,
    pub destination_node_id: String,
    pub phase: String,
    pub started_at: String,
    pub updated_at: String,
    pub completed_at: Option<String>,
    pub error_message: Option<String>,
    pub cancel_requested_at: Option<String>,
    pub reaper_resume_state: Option<String>,
    pub interrupted_from_phase: Option<String>,
    pub interrupted_at: Option<String>,
    /// 1 while a detached source-agent migration task still needs to be
    /// signalled through `MigrationControlService.CancelMigration` (#656).
    pub agent_cancel_pending: i64,
    /// When the agent confirmed the task was signalled (or was already gone).
    pub agent_cancel_confirmed_at: Option<String>,
    /// Drain attempts so far (reset when a cleared row is re-marked).
    pub agent_cancel_attempts: i64,
    /// Why a permanently refused cancel was parked (operator-visible).
    pub agent_cancel_last_error: Option<String>,
    /// E09 (ADR-033): `local_precopy` (legacy default) or
    /// `shared_storage_memory`. Every pre-E09 row reads `local_precopy`.
    pub mode: String,
    /// Successful cutover (`send_migration`) instant, when observed.
    pub cutover_at: Option<String>,
    /// Guest-probe blackout, NULL until measured.
    pub blackout_guest_ms: Option<i64>,
    /// 1 only when the host clocks were verified before trusting the
    /// blackout interval.
    pub blackout_clock_verified: i64,
    /// Snapshot of the side-effect-free preflight evidence.
    pub preflight_report_json: Option<String>,
    /// When the durable migration intent was recorded, before cutover.
    pub intent_recorded_at: Option<String>,
    /// E09 §9.1/§9.2: when the source `MigrateVm` dispatch was released and
    /// the agent may have invoked Cloud Hypervisor `send_migration`. Set
    /// immediately before that dispatch; `NULL` means the control plane could
    /// still prove the send path was never entered. Every automatic rollback
    /// and source resume must refuse a non-NULL value (the source may own no
    /// VM state any more).
    pub send_invoked_at: Option<String>,
    /// P7-5: explicit durable orchestration lane (`legacy` default, `core`
    /// explicit). Written at creation and immutable for the life of the row.
    pub migration_lane: String,
    /// P7-5: selected Core source/destination resource versions, CP placement
    /// generation, and uniform handoff epoch. Required on `core` rows.
    pub source_expected_vm_version: Option<i64>,
    pub destination_expected_vm_version: Option<i64>,
    pub core_placement_generation: Option<i64>,
    pub core_handoff_epoch: Option<i64>,
    /// Deterministic Core role/cancel operation identities persisted at
    /// creation.
    pub source_core_operation_id: Option<String>,
    pub destination_core_operation_id: Option<String>,
    pub cancel_source_core_operation_id: Option<String>,
    pub cancel_destination_core_operation_id: Option<String>,
    /// Durable server-observed Core proof markers.
    pub source_observed_at_ms: Option<i64>,
    pub destination_observed_at_ms: Option<i64>,
    pub destination_receiver_ready_at: Option<String>,
    pub destination_activation_observed_at: Option<String>,
    pub destination_promoted_at: Option<String>,
    /// Owner-scoped pre-send cleanup bookkeeping and Core cancellation state.
    pub core_cleanup_pending: i64,
    pub core_cleanup_error: Option<String>,
    pub core_cancel_state: String,
    pub core_cancel_observed_at: Option<String>,
}

impl MigrationRecord {
    /// True once any durable post-send boundary proof exists on this Core
    /// row. `Cutover`/`Activating` and any unexpected phase are fail-closed
    /// post-send even when a marker is somehow missing.
    ///
    /// This is shared by the reaper and dispatch parking so both apply the
    /// exact same pre-send vs post-send classification.
    pub fn core_post_send_boundary_reached(&self) -> bool {
        !(self.send_invoked_at.is_none()
            && self.destination_receiver_ready_at.is_none()
            && self.cutover_at.is_none()
            && self.destination_activation_observed_at.is_none()
            && self.destination_promoted_at.is_none()
            && matches!(
                self.phase.as_str(),
                "Pending" | "PreflightPassed" | "Prepared" | "Transferring"
            ))
    }
}

/// Outcome of atomically classifying and parking a Core dispatch failure.
///
/// Every row-bearing variant carries the fresh row observed inside the
/// transaction so callers derive operation status/code from what was actually
/// persisted, never from a stale pre-park snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreDispatchParkOutcome {
    /// No migration row exists for the id.
    Missing,
    /// The row is not on the Core lane and was left untouched.
    Unchanged(MigrationRecord),
    /// The row was already terminal and was left untouched.
    Terminal(MigrationRecord),
    /// The non-terminal pre-send Core row is now `NeedsAttention` with
    /// `core_cleanup_pending=1`.
    ParkedPreSend(MigrationRecord),
    /// The non-terminal post-send Core row is now `NeedsAttention` with
    /// `core_cancel_state='needs_attention'` and no cleanup marker.
    ParkedPostSend(MigrationRecord),
}

/// Result of restart recovery for persisted Core migration operations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoreMigrationRecoveryOutcome {
    /// Exact `MigrateVm` operations CAS-transitioned from `Running` to
    /// `Accepted` by this pass.
    pub requeued_operation_ids: Vec<String>,
    /// Exact `core` migration rows whose `updated_at` freshness was refreshed
    /// for claimable/recoverable parent operations (`Accepted`, `Running`,
    /// `RetryPending`), including already-`Accepted` rows across repeated
    /// restarts before claim.
    pub refreshed_core_rows: usize,
}

/// Input for journaling an immutable Core-managed migration row (P7-5).
///
/// Every value here is a durable fence or server-observed proof captured by
/// synchronous read-only preflight. The lane and fences are written once and
/// protected by `trg_migrations_core_fences_immutable`.
#[derive(Debug, Clone)]
pub struct NewCoreMigration<'a> {
    pub migration_id: &'a str,
    pub operation_id: &'a str,
    pub vm_id: &'a str,
    pub source_node_id: &'a str,
    pub destination_node_id: &'a str,
    pub source_expected_vm_version: u64,
    pub destination_expected_vm_version: u64,
    pub placement_generation: u64,
    pub handoff_epoch: u64,
    pub source_core_operation_id: &'a str,
    pub destination_core_operation_id: &'a str,
    pub cancel_source_core_operation_id: &'a str,
    pub cancel_destination_core_operation_id: &'a str,
    pub source_observed_at_ms: i64,
    pub destination_observed_at_ms: i64,
    pub preflight_report_json: Option<&'a str>,
}

/// A terminal migration row whose detached agent task may still be alive.
#[derive(Debug, Clone, sqlx::FromRow, PartialEq, Eq)]
pub struct PendingAgentCancel {
    pub migration_id: String,
    pub operation_id: String,
    pub source_node_id: String,
    pub destination_node_id: String,
    /// Failed drain attempts so far (reset when a cleared row is re-marked).
    pub agent_cancel_attempts: i64,
}

/// P7-5: one assertion of cancellation control to drain for a Core-managed
/// migration row. All identity/fence fields are the immutable persisted row
/// values; the reaper must derive Core operation/cancel ids from them and
/// never from caller input.
#[derive(Debug, Clone, sqlx::FromRow, PartialEq, Eq)]
pub struct PendingCoreCancel {
    pub migration_id: String,
    pub operation_id: String,
    pub vm_id: String,
    pub source_node_id: String,
    pub destination_node_id: String,
    pub phase: String,
    pub source_expected_vm_version: Option<i64>,
    pub destination_expected_vm_version: Option<i64>,
    pub core_placement_generation: Option<i64>,
    pub core_handoff_epoch: Option<i64>,
    pub source_core_operation_id: Option<String>,
    pub destination_core_operation_id: Option<String>,
    pub cancel_source_core_operation_id: Option<String>,
    pub cancel_destination_core_operation_id: Option<String>,
    pub send_invoked_at: Option<String>,
    pub destination_receiver_ready_at: Option<String>,
    pub core_cancel_state: String,
}

/// P7-5: one pre-send Core cleanup row parked for retry/operator visibility.
#[derive(Debug, Clone, sqlx::FromRow, PartialEq, Eq)]
pub struct PendingCoreCleanup {
    pub migration_id: String,
    pub operation_id: String,
    pub vm_id: String,
    pub source_node_id: String,
    pub destination_node_id: String,
    pub phase: String,
    pub source_expected_vm_version: Option<i64>,
    pub destination_expected_vm_version: Option<i64>,
    pub core_placement_generation: Option<i64>,
    pub core_handoff_epoch: Option<i64>,
    pub source_core_operation_id: Option<String>,
    pub destination_core_operation_id: Option<String>,
    pub cancel_source_core_operation_id: Option<String>,
    pub cancel_destination_core_operation_id: Option<String>,
    pub core_cleanup_error: Option<String>,
}

/// Result of writing the durable "source send may have been invoked" marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendInvocation {
    /// This caller wrote the marker; it may dispatch the source send.
    Marked,
    /// The marker already existed on a non-terminal row. Another writer (or
    /// an earlier incarnation of this task) may have entered the send path;
    /// a second dispatch is forbidden.
    AlreadyMarked,
    /// The row is terminal or missing; nothing may be dispatched.
    TerminalOrMissing,
}

/// Outcome of one guarded interrupt transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterruptedMigrationOutcome {
    /// The row was non-terminal when observed and is now terminal.
    Reconciled,
    /// The row is already terminal; nothing was written (never resurrect it).
    AlreadyTerminal,
    /// The row moved to another non-terminal phase (or was refreshed by a late
    /// progress report) between observation and update. The caller may retry
    /// with a fresh record.
    PhaseChanged,
    /// The row disappeared between observation and update.
    Missing,
}

/// Input for a single guarded interrupt transition.
#[derive(Debug, Clone)]
pub struct InterruptedMigrationUpdate {
    pub migration_id: String,
    pub operation_id: String,
    /// The non-terminal phase the caller observed.
    pub observed_phase: String,
    /// The `updated_at` value the caller observed. Guarding on it prevents a
    /// concurrent progress report from being overwritten by the recovery pass.
    pub observed_updated_at: String,
    /// Terminal phase to write: `Failed` or `RolledBack`.
    pub terminal_phase: String,
    /// Operator-facing reason, stored on both the migration and its operation.
    pub error_message: String,
}

const MARK_AGENT_CANCEL_PENDING_SQL: &str = r#"
UPDATE migrations
   SET agent_cancel_pending = 1,
       -- A row that was already queued keeps its retry history; a
       -- row re-marked after a confirmed cancel starts fresh.
       agent_cancel_attempts = CASE
           WHEN agent_cancel_pending = 1 THEN agent_cancel_attempts
           ELSE 0
       END,
       agent_cancel_last_attempt_at = CASE
           WHEN agent_cancel_pending = 1 THEN agent_cancel_last_attempt_at
           ELSE NULL
       END,
       -- A row re-marked after a previous confirmed or abandoned
       -- cancel has not been confirmed yet. Leaving the old
       -- timestamp would make a resume gate treat it as done.
       agent_cancel_confirmed_at = CASE
           WHEN agent_cancel_pending = 1 THEN agent_cancel_confirmed_at
           ELSE NULL
       END,
       agent_cancel_last_error = CASE
           WHEN agent_cancel_pending = 1 THEN agent_cancel_last_error
           ELSE NULL
       END
 WHERE migration_id = ?
   AND migration_lane = 'legacy'
   AND phase IN ('Failed', 'RolledBack')
"#;

fn validate_new_core_migration(input: &NewCoreMigration<'_>) -> Result<(), StoreError> {
    let positive = [
        (
            "source_expected_vm_version",
            input.source_expected_vm_version,
        ),
        (
            "destination_expected_vm_version",
            input.destination_expected_vm_version,
        ),
        ("core_placement_generation", input.placement_generation),
        ("core_handoff_epoch", input.handoff_epoch),
    ];
    for (field, value) in positive {
        if value == 0 {
            return Err(StoreError::InvalidConfiguration {
                reason: format!("Core migration {field} must be positive"),
            });
        }
    }
    if input.source_observed_at_ms <= 0 || input.destination_observed_at_ms <= 0 {
        return Err(StoreError::InvalidConfiguration {
            reason: "Core migration requires positive server observations".to_string(),
        });
    }
    let ids = [
        ("migration_id", input.migration_id),
        ("operation_id", input.operation_id),
        ("vm_id", input.vm_id),
        ("source_node_id", input.source_node_id),
        ("destination_node_id", input.destination_node_id),
        ("source_core_operation_id", input.source_core_operation_id),
        (
            "destination_core_operation_id",
            input.destination_core_operation_id,
        ),
        (
            "cancel_source_core_operation_id",
            input.cancel_source_core_operation_id,
        ),
        (
            "cancel_destination_core_operation_id",
            input.cancel_destination_core_operation_id,
        ),
    ];
    for (field, value) in ids {
        if value.trim().is_empty() {
            return Err(StoreError::InvalidConfiguration {
                reason: format!("Core migration {field} must not be empty"),
            });
        }
    }
    Ok(())
}

const SELECT_MIGRATION_RECORD_SQL: &str = r#"
    SELECT migration_id, operation_id, vm_id, source_node_id,
           destination_node_id, phase, started_at, updated_at,
           completed_at, error_message, cancel_requested_at,
           reaper_resume_state, interrupted_from_phase, interrupted_at,
           agent_cancel_pending, agent_cancel_confirmed_at,
           agent_cancel_attempts, agent_cancel_last_error,
           mode, cutover_at, blackout_guest_ms,
           blackout_clock_verified, preflight_report_json,
           intent_recorded_at, send_invoked_at,
           migration_lane,
           source_expected_vm_version, destination_expected_vm_version,
           core_placement_generation, core_handoff_epoch,
           source_core_operation_id, destination_core_operation_id,
           cancel_source_core_operation_id,
           cancel_destination_core_operation_id,
           source_observed_at_ms, destination_observed_at_ms,
           destination_receiver_ready_at,
           destination_activation_observed_at,
           destination_promoted_at,
           core_cleanup_pending, core_cleanup_error,
           core_cancel_state, core_cancel_observed_at
    FROM migrations
    WHERE migration_id = ?
    "#;

async fn fetch_migration_record_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    migration_id: &str,
) -> Result<Option<MigrationRecord>, StoreError> {
    let row = sqlx::query_as::<_, MigrationRecord>(SELECT_MIGRATION_RECORD_SQL)
        .bind(migration_id)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(row)
}

const INSERT_CORE_MIGRATION_SQL: &str = r#"INSERT INTO migrations (
       migration_id, operation_id, vm_id, source_node_id,
       destination_node_id, phase, mode, migration_lane,
       source_expected_vm_version, destination_expected_vm_version,
       core_placement_generation, core_handoff_epoch,
       source_core_operation_id, destination_core_operation_id,
       cancel_source_core_operation_id,
       cancel_destination_core_operation_id,
       source_observed_at_ms, destination_observed_at_ms,
       preflight_report_json
   )
   SELECT ?, ?, ?, ?, ?, 'PreflightPassed', 'shared_storage_memory', 'core',
          ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?
    WHERE NOT EXISTS (
        SELECT 1 FROM migrations
         WHERE vm_id = ?
           AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
           AND migration_id != ?
    )"#;

async fn insert_core_migration_bind<'e, E>(
    executor: E,
    input: &NewCoreMigration<'_>,
) -> Result<(), StoreError>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    let result = sqlx::query(INSERT_CORE_MIGRATION_SQL)
        .bind(input.migration_id)
        .bind(input.operation_id)
        .bind(input.vm_id)
        .bind(input.source_node_id)
        .bind(input.destination_node_id)
        .bind(input.source_expected_vm_version as i64)
        .bind(input.destination_expected_vm_version as i64)
        .bind(input.placement_generation as i64)
        .bind(input.handoff_epoch as i64)
        .bind(input.source_core_operation_id)
        .bind(input.destination_core_operation_id)
        .bind(input.cancel_source_core_operation_id)
        .bind(input.cancel_destination_core_operation_id)
        .bind(input.source_observed_at_ms)
        .bind(input.destination_observed_at_ms)
        .bind(input.preflight_report_json)
        .bind(input.vm_id)
        .bind(input.migration_id)
        .execute(executor)
        .await
        .map_err(|error| {
            if error
                .as_database_error()
                .is_some_and(|db| db.is_unique_violation())
            {
                StoreError::Conflict {
                    entity: "migration",
                    id: input.migration_id.to_string(),
                    reason: format!(
                        "MIGRATION_IN_PROGRESS: vm {} already has a non-terminal migration",
                        input.vm_id
                    ),
                }
            } else {
                StoreError::Database(error)
            }
        })?;
    if result.rows_affected() != 1 {
        return Err(StoreError::Conflict {
            entity: "migration",
            id: input.migration_id.to_string(),
            reason: format!(
                "MIGRATION_IN_PROGRESS: vm {} already has a non-terminal migration",
                input.vm_id
            ),
        });
    }
    Ok(())
}

async fn insert_core_migration_on(
    pool: &StorePool,
    input: &NewCoreMigration<'_>,
) -> Result<(), StoreError> {
    insert_core_migration_bind(pool, input).await
}

/// Insert a validated Core migration row inside the caller's `BEGIN IMMEDIATE`
/// transaction (used by atomic operation acceptance in `operations.rs`).
pub(crate) async fn insert_core_migration_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    input: &NewCoreMigration<'_>,
) -> Result<(), StoreError> {
    validate_new_core_migration(input)?;
    insert_core_migration_bind(&mut **tx, input).await
}

#[derive(Debug, sqlx::FromRow)]
pub(crate) struct CoreFenceRow {
    pub migration_id: String,
    pub operation_id: String,
    pub vm_id: String,
    pub source_node_id: String,
    pub destination_node_id: String,
    pub migration_lane: String,
    pub source_expected_vm_version: Option<i64>,
    pub destination_expected_vm_version: Option<i64>,
    pub core_placement_generation: Option<i64>,
    pub core_handoff_epoch: Option<i64>,
    pub source_core_operation_id: Option<String>,
    pub destination_core_operation_id: Option<String>,
    pub cancel_source_core_operation_id: Option<String>,
    pub cancel_destination_core_operation_id: Option<String>,
    pub source_observed_at_ms: Option<i64>,
    pub destination_observed_at_ms: Option<i64>,
    pub preflight_report_json: Option<String>,
}

pub(crate) async fn load_core_fence_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    migration_id: &str,
) -> Result<Option<CoreFenceRow>, StoreError> {
    let row = sqlx::query_as::<_, CoreFenceRow>(
        r#"SELECT migration_id, operation_id, vm_id, source_node_id,
                  destination_node_id, migration_lane,
                  source_expected_vm_version, destination_expected_vm_version,
                  core_placement_generation, core_handoff_epoch,
                  source_core_operation_id, destination_core_operation_id,
                  cancel_source_core_operation_id,
                  cancel_destination_core_operation_id,
                  source_observed_at_ms, destination_observed_at_ms,
                  preflight_report_json
             FROM migrations WHERE migration_id = ?"#,
    )
    .bind(migration_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row)
}

/// Verify that an existing row carries exactly the immutable Core fences the
/// caller is about to accept. Mismatch is a typed fail-closed refusal: never
/// overwrite or recreate a Core row on replay/retry.
pub(crate) fn verify_core_fence(
    row: &CoreFenceRow,
    input: &NewCoreMigration<'_>,
) -> Result<(), StoreError> {
    let matches = row.migration_lane == "core"
        && row.migration_id == input.migration_id
        && row.operation_id == input.operation_id
        && row.vm_id == input.vm_id
        && row.source_node_id == input.source_node_id
        && row.destination_node_id == input.destination_node_id
        && row.source_expected_vm_version == Some(input.source_expected_vm_version as i64)
        && row.destination_expected_vm_version
            == Some(input.destination_expected_vm_version as i64)
        && row.core_placement_generation == Some(input.placement_generation as i64)
        && row.core_handoff_epoch == Some(input.handoff_epoch as i64)
        && row.source_core_operation_id.as_deref() == Some(input.source_core_operation_id)
        && row.destination_core_operation_id.as_deref()
            == Some(input.destination_core_operation_id)
        && row.cancel_source_core_operation_id.as_deref()
            == Some(input.cancel_source_core_operation_id)
        && row.cancel_destination_core_operation_id.as_deref()
            == Some(input.cancel_destination_core_operation_id)
        && row.source_observed_at_ms == Some(input.source_observed_at_ms)
        && row.destination_observed_at_ms == Some(input.destination_observed_at_ms)
        && row.preflight_report_json.as_deref() == input.preflight_report_json;
    if !matches {
        return Err(StoreError::Conflict {
            entity: "migration",
            id: input.migration_id.to_string(),
            reason: "MIGRATION_CORE_FENCE_MISMATCH: persisted Core migration fences do not match the request"
                .to_string(),
        });
    }
    Ok(())
}

#[derive(Clone)]
pub struct MigrationRepository {
    pool: StorePool,
}

impl MigrationRepository {
    pub fn new(pool: StorePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &StorePool {
        &self.pool
    }

    /// P7-5: journal an explicit Core-managed shared-storage migration row.
    ///
    /// The row carries the complete immutable fence set: lane, expected Core
    /// VM versions, CP placement generation, uniform handoff epoch, and the
    /// deterministic Core source/destination/cancel operation ids. The active
    /// row guard mirrors the legacy `create_migration_record` admission.
    pub async fn create_core_migration(
        &self,
        input: &NewCoreMigration<'_>,
    ) -> Result<(), StoreError> {
        validate_new_core_migration(input)?;
        insert_core_migration_on(&self.pool, input).await
    }

    /// All rows that are not in a terminal phase, oldest first.
    pub async fn list_non_terminal(&self) -> Result<Vec<MigrationRecord>, StoreError> {
        let rows = sqlx::query_as::<_, MigrationRecord>(
            r#"
            SELECT migration_id, operation_id, vm_id, source_node_id,
                   destination_node_id, phase, started_at, updated_at,
                   completed_at, error_message, cancel_requested_at,
                   reaper_resume_state, interrupted_from_phase, interrupted_at,
                   agent_cancel_pending, agent_cancel_confirmed_at,
                   agent_cancel_attempts, agent_cancel_last_error,
                   mode, cutover_at, blackout_guest_ms,
                   blackout_clock_verified, preflight_report_json,
                   intent_recorded_at, send_invoked_at,
                   migration_lane,
                   source_expected_vm_version, destination_expected_vm_version,
                   core_placement_generation, core_handoff_epoch,
                   source_core_operation_id, destination_core_operation_id,
                   cancel_source_core_operation_id,
                   cancel_destination_core_operation_id,
                   source_observed_at_ms, destination_observed_at_ms,
                   destination_receiver_ready_at,
                   destination_activation_observed_at,
                   destination_promoted_at,
                   core_cleanup_pending, core_cleanup_error,
                   core_cancel_state, core_cancel_observed_at
            FROM migrations
            WHERE phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
            ORDER BY started_at ASC, migration_id ASC
            "#,
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// P7-5: make persisted Core migration operations recoverable
    /// after a control-plane restart.
    ///
    /// Startup recovery runs before any worker (orchestrator or reaper). In one
    /// `BEGIN IMMEDIATE` transaction it:
    ///
    /// * CAS-transitions only `Running` parent `MigrateVm` operations of exact
    ///   explicit `core` rows to `Accepted` so the normal orchestrator
    ///   claim/dispatch path drives them through the idempotent Core executor;
    /// * refreshes `updated_at` on every exact explicit `core` migration row
    ///   whose parent `MigrateVm` operation is in a claimable/recoverable
    ///   non-terminal state: `Accepted` and `RetryPending` (claimable by the
    ///   orchestrator) as well as `Running`. This covers Core operations that
    ///   were admitted as `Accepted` and left unclaimed across downtime and
    ///   repeated crashes between requeue and claim, not only rows requeued in
    ///   this pass. Core admission never creates `Pending`; Core dispatch
    ///   failures are failed truthfully rather than entering legacy retry, but
    ///   `RetryPending` is refreshed defensively because the orchestrator
    ///   claims it. `AwaitingOperatorInput` and terminal operations are not
    ///   claimable/recoverable and are left untouched.
    ///
    /// There is no commit window where an operation is claimable while its
    /// migration freshness is stale. The only migration field changed is
    /// `updated_at`; phases, markers, retry counters, fences, and preflight
    /// reports are untouched. Legacy, unknown-lane, and non-`MigrateVm`
    /// operations are never selected or touched.
    pub async fn recover_core_migration_operations_after_restart(
        &self,
    ) -> Result<CoreMigrationRecoveryOutcome, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let rows = sqlx::query_as::<_, (String,)>(
            r#"
            UPDATE operations
               SET status = 'Accepted',
                   updated_by = 'migration_registry',
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
             WHERE status = 'Running'
               AND operation_type = 'MigrateVm'
               AND operation_id IN (
                   SELECT m.operation_id
                     FROM migrations m
                     JOIN operations o ON o.operation_id = m.operation_id
                    WHERE m.migration_lane = 'core'
                      AND o.operation_type = 'MigrateVm'
                      AND o.status = 'Running'
               )
            RETURNING operation_id
            "#,
        )
        .fetch_all(&mut *tx)
        .await?;
        let requeued_operation_ids: Vec<String> = rows.into_iter().map(|(id,)| id).collect();

        let refreshed = sqlx::query(
            r#"
            UPDATE migrations
               SET updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
             WHERE migration_lane = 'core'
               AND operation_id IN (
                   SELECT operation_id
                     FROM operations
                    WHERE operation_type = 'MigrateVm'
                      AND status IN ('Accepted', 'Running', 'RetryPending')
               )
            "#,
        )
        .execute(&mut *tx)
        .await?;
        let refreshed_core_rows = usize::try_from(refreshed.rows_affected()).unwrap_or(0);
        tx.commit().await?;
        Ok(CoreMigrationRecoveryOutcome {
            requeued_operation_ids,
            refreshed_core_rows,
        })
    }

    pub async fn get(&self, migration_id: &str) -> Result<Option<MigrationRecord>, StoreError> {
        let row = sqlx::query_as::<_, MigrationRecord>(SELECT_MIGRATION_RECORD_SQL)
            .bind(migration_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row)
    }

    /// Read a migration row inside the caller's `BEGIN IMMEDIATE`
    /// transaction so classification and the following write cannot observe
    /// two different versions of the row.
    pub async fn get_in_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        migration_id: &str,
    ) -> Result<Option<MigrationRecord>, StoreError> {
        fetch_migration_record_in_tx(tx, migration_id).await
    }

    /// Atomically classify and park a non-terminal Core dispatch failure.
    ///
    /// Pre-send rows get `core_cleanup_pending=1`; post-send rows get
    /// `core_cancel_state='needs_attention'` and never a cleanup marker.
    /// Terminal/unknown-lane rows are left untouched. The returned fresh row
    /// identifies the actual outcome.
    pub async fn park_core_dispatch_failure(
        &self,
        migration_id: &str,
        pre_send_reason: &str,
        post_send_reason: &str,
    ) -> Result<CoreDispatchParkOutcome, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let outcome = self
            .park_core_dispatch_failure_in_tx(
                &mut tx,
                migration_id,
                pre_send_reason,
                post_send_reason,
            )
            .await?;
        tx.commit().await?;
        Ok(outcome)
    }

    /// Transactional form of [`Self::park_core_dispatch_failure`] used when
    /// the parent operation terminal write must commit atomically with the
    /// row classification/park.
    pub async fn park_core_dispatch_failure_in_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        migration_id: &str,
        pre_send_reason: &str,
        post_send_reason: &str,
    ) -> Result<CoreDispatchParkOutcome, StoreError> {
        let Some(fresh) = fetch_migration_record_in_tx(tx, migration_id).await? else {
            return Ok(CoreDispatchParkOutcome::Missing);
        };
        if fresh.migration_lane != "core" {
            return Ok(CoreDispatchParkOutcome::Unchanged(fresh));
        }
        if is_terminal_phase(&fresh.phase) {
            return Ok(CoreDispatchParkOutcome::Terminal(fresh));
        }

        let post_send = fresh.core_post_send_boundary_reached();
        let updated = if post_send {
            sqlx::query(
                r#"UPDATE migrations
                      SET phase = 'NeedsAttention',
                          error_message = COALESCE(error_message, ?),
                          completed_at = COALESCE(
                              completed_at,
                              strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                          ),
                          updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                          agent_cancel_pending = 0,
                          core_cleanup_pending = 0,
                          core_cleanup_error = NULL,
                          core_cancel_state = CASE
                              WHEN core_cancel_state = 'confirmed' THEN 'confirmed'
                              ELSE 'needs_attention'
                          END
                    WHERE migration_id = ?
                      AND migration_lane = 'core'
                      AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
                      AND (
                            send_invoked_at IS NOT NULL
                         OR destination_receiver_ready_at IS NOT NULL
                         OR cutover_at IS NOT NULL
                         OR destination_activation_observed_at IS NOT NULL
                         OR destination_promoted_at IS NOT NULL
                         OR phase NOT IN (
                                'Pending', 'PreflightPassed', 'Prepared', 'Transferring'
                            )
                      )"#,
            )
            .bind(post_send_reason)
            .bind(migration_id)
            .execute(&mut **tx)
            .await?
            .rows_affected()
                == 1
        } else {
            sqlx::query(
                r#"UPDATE migrations
                      SET phase = 'NeedsAttention',
                          error_message = COALESCE(error_message, ?),
                          completed_at = COALESCE(
                              completed_at,
                              strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                          ),
                          updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                          agent_cancel_pending = 0,
                          core_cleanup_pending = 1,
                          core_cleanup_error = ?
                    WHERE migration_id = ?
                      AND migration_lane = 'core'
                      AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
                      AND phase IN ('Pending', 'PreflightPassed', 'Prepared', 'Transferring')
                      AND send_invoked_at IS NULL
                      AND destination_receiver_ready_at IS NULL
                      AND cutover_at IS NULL
                      AND destination_activation_observed_at IS NULL
                      AND destination_promoted_at IS NULL"#,
            )
            .bind(pre_send_reason)
            .bind(pre_send_reason)
            .bind(migration_id)
            .execute(&mut **tx)
            .await?
            .rows_affected()
                == 1
        };

        let Some(current) = fetch_migration_record_in_tx(tx, migration_id).await? else {
            return Ok(CoreDispatchParkOutcome::Missing);
        };
        if !updated {
            return Ok(if is_terminal_phase(&current.phase) {
                CoreDispatchParkOutcome::Terminal(current)
            } else {
                CoreDispatchParkOutcome::Unchanged(current)
            });
        }
        Ok(if post_send {
            CoreDispatchParkOutcome::ParkedPostSend(current)
        } else {
            CoreDispatchParkOutcome::ParkedPreSend(current)
        })
    }

    /// Record a non-terminal migration as interrupted by a control-plane
    /// restart.
    ///
    /// The update is optimistic: it matches only the exact `migration_id`,
    /// `phase`, and `updated_at` the caller observed, and only while the row is
    /// still non-terminal. A racing progress report or terminal transition
    /// therefore wins and this call reports it instead of overwriting it.
    ///
    /// The parent operation is failed in the same transaction so the operator
    /// does not see a migration Failed while its operation stays Running. A
    /// terminal operation (for example one an operator already cancelled) is
    /// left untouched.
    ///
    /// Restart recovery never queues an automatic source-VM resume. After a
    /// restart the control plane cannot prove the agent-side migration task
    /// stopped: the row is immediately terminal, so any progress the agent
    /// still sends is dropped by the normal progress path. Waiting for
    /// "silence" would therefore be self-fulfilling. The resume bookkeeping is
    /// cleared so the reaper cannot act on a stale intent; an operator must
    /// inspect placement and resume explicitly.
    ///
    /// Terminalizing here also sets `agent_cancel_pending`: the detached
    /// `MigrateVm` task on the source agent may still be alive, and the
    /// control plane no longer has an owner for it. The migration reaper
    /// drains that flag through `CancelMigration` (see
    /// [`MigrationRepository::list_pending_agent_cancels`]).
    pub async fn reconcile_interrupted(
        &self,
        update: &InterruptedMigrationUpdate,
    ) -> Result<InterruptedMigrationOutcome, StoreError> {
        if !matches!(
            update.terminal_phase.as_str(),
            "Failed" | "RolledBack" | "NeedsAttention"
        ) {
            return Err(StoreError::InvalidConfiguration {
                reason: format!(
                    "migration interrupt terminal phase must be Failed, RolledBack or NeedsAttention, got {:?}",
                    update.terminal_phase
                ),
            });
        }

        let mut tx = self.pool.begin().await?;

        // `updated_at` has one-second resolution. Two writes in the same
        // second therefore share a guard value, and this optimistic check
        // cannot distinguish them; the later one wins as long as both still
        // observe the same phase. Terminal-state protection is unaffected
        // because every UPDATE re-checks `phase NOT IN (...)`.
        let result = sqlx::query(
            r#"
            UPDATE migrations
               SET phase = ?,
                   error_message = ?,
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   interrupted_from_phase = ?,
                   interrupted_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   reaper_resume_state = NULL,
                   reaper_resume_attempts = 0,
                   reaper_stalled_secs = NULL,
                   -- E09 §9.2: `NeedsAttention` is post-send ambiguity; the
                   -- runbook forbids aborting a possibly-live receiver, so it
                   -- never queues an agent cancel. Only the rollback-safe
                   -- terminals do.
                   agent_cancel_pending = CASE
                       WHEN migration_lane = 'legacy'
                            AND ? IN ('Failed', 'RolledBack') THEN 1
                       ELSE 0
                   END
             WHERE migration_id = ?
               AND phase = ?
               AND updated_at = ?
               AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
            "#,
        )
        .bind(&update.terminal_phase)
        .bind(&update.error_message)
        .bind(&update.observed_phase)
        .bind(&update.terminal_phase)
        .bind(&update.migration_id)
        .bind(&update.observed_phase)
        .bind(&update.observed_updated_at)
        .execute(&mut *tx)
        .await?;

        if result.rows_affected() == 0 {
            let phase: Option<(String,)> =
                sqlx::query_as("SELECT phase FROM migrations WHERE migration_id = ?")
                    .bind(&update.migration_id)
                    .fetch_optional(&mut *tx)
                    .await?;
            tx.commit().await?;
            return Ok(match phase {
                None => InterruptedMigrationOutcome::Missing,
                Some((phase,)) if is_terminal_phase(&phase) => {
                    InterruptedMigrationOutcome::AlreadyTerminal
                }
                Some(_) => InterruptedMigrationOutcome::PhaseChanged,
            });
        }

        sqlx::query(
            r#"
            UPDATE operations
               SET status = 'Failed',
                   error_code = 'MIGRATION_INTERRUPTED',
                   error_message = ?,
                   updated_by = 'migration_registry',
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
             WHERE operation_id = ?
               AND status NOT IN ('Succeeded', 'Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict')
            "#,
        )
        .bind(&update.error_message)
        .bind(&update.operation_id)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(InterruptedMigrationOutcome::Reconciled)
    }

    /// Mark a still-non-terminal row as observed by restart recovery when the
    /// row could not be terminalized because progress kept racing the scan.
    ///
    /// `phase`, `updated_at`, and the resume bookkeeping are intentionally left
    /// untouched: the migration may still be alive, so recovery only records
    /// what it saw. The reaper consults `interrupted_from_phase` later and
    /// refuses to auto-resume ambiguous (`MemoryMigration`/`Paused`) phases.
    ///
    /// Returns `true` when the observation matched, `false` when the row moved
    /// on again (in which case the caller still reports it unresolved).
    pub async fn record_restart_observed(
        &self,
        migration_id: &str,
        observed_phase: &str,
        observed_updated_at: &str,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            r#"
            UPDATE migrations
               SET interrupted_from_phase = ?,
                   interrupted_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
             WHERE migration_id = ?
               AND phase = ?
               AND updated_at = ?
               AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
            "#,
        )
        .bind(observed_phase)
        .bind(migration_id)
        .bind(observed_phase)
        .bind(observed_updated_at)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// E09 §9.1/§9.2: durably record that the source `MigrateVm` dispatch is
    /// about to be released. Written immediately before the RPC, so recovery
    /// and the reaper can prove that "the send path was never entered" only
    /// while this never returned [`SendInvocation::Marked`].
    ///
    /// The first writer wins and a replay leaves the original instant intact
    /// (the marker's meaning is "at or before this moment"). A replay is
    /// **not** permission to dispatch again: it means another writer, or an
    /// earlier incarnation of this task, may already have entered the send
    /// path. The caller must fail closed to `NeedsAttention` instead of
    /// sending a second memory stream.
    pub async fn mark_send_invoked(
        &self,
        migration_id: &str,
    ) -> Result<SendInvocation, StoreError> {
        // This transition also refreshes `updated_at`. The reaper re-checks
        // staleness in its guarded UPDATE, so a marker written after the
        // candidate scan must make the row look fresh; the marker predicate in
        // the reaper (`send_invoked_at IS NULL`) is the second half of the
        // guard that keeps a pre-send classification from racing the send.
        let result = sqlx::query(
            r#"
            UPDATE migrations
               SET send_invoked_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
             WHERE migration_id = ?
               AND migration_lane = 'legacy'
               AND send_invoked_at IS NULL
               AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
            "#,
        )
        .bind(migration_id)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 1 {
            return Ok(SendInvocation::Marked);
        }
        let present: Option<(String, Option<String>, String)> = sqlx::query_as(
            "SELECT migration_lane, send_invoked_at, phase FROM migrations WHERE migration_id = ?",
        )
        .bind(migration_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(match present {
            Some((lane, Some(_), phase))
                if lane == "legacy"
                    && !matches!(
                        phase.as_str(),
                        "Completed" | "Failed" | "RolledBack" | "NeedsAttention"
                    ) =>
            {
                SendInvocation::AlreadyMarked
            }
            _ => SendInvocation::TerminalOrMissing,
        })
    }

    /// P7-5: Core-safe source send marker. The source dispatch may only be
    /// released after the destination receiver-readiness proof is durable,
    /// never on lane `legacy` rows, and first-writer-wins preserves replay
    /// detection.
    pub async fn mark_core_send_invoked(
        &self,
        migration_id: &str,
    ) -> Result<SendInvocation, StoreError> {
        let result = sqlx::query(
            r#"
            UPDATE migrations
               SET send_invoked_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
             WHERE migration_id = ?
               AND migration_lane = 'core'
               AND destination_receiver_ready_at IS NOT NULL
               AND send_invoked_at IS NULL
               AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
            "#,
        )
        .bind(migration_id)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 1 {
            return Ok(SendInvocation::Marked);
        }
        let present: Option<(String, Option<String>, Option<String>, String)> = sqlx::query_as(
            "SELECT migration_lane, destination_receiver_ready_at, send_invoked_at, phase \
             FROM migrations WHERE migration_id = ?",
        )
        .bind(migration_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(match present {
            Some((lane, Some(_), Some(_), phase))
                if lane == "core"
                    && !matches!(
                        phase.as_str(),
                        "Completed" | "Failed" | "RolledBack" | "NeedsAttention"
                    ) =>
            {
                SendInvocation::AlreadyMarked
            }
            _ => SendInvocation::TerminalOrMissing,
        })
    }

    /// E09: record the control-plane-observed cutover instant (the source
    /// agent's successful `send_migration` report). Kept separate from the
    /// terminal transition so the activation window is measurable. A terminal
    /// row is left untouched.
    pub async fn record_cutover(&self, migration_id: &str) -> Result<bool, StoreError> {
        let result = sqlx::query(
            r#"
            UPDATE migrations
               SET cutover_at = COALESCE(
                       cutover_at,
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                   )
             WHERE migration_id = ?
               AND migration_lane = 'legacy'
               AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
            "#,
        )
        .bind(migration_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// P7-5: Core-safe cutover marker. Requires a durable source send marker
    /// and receiver-readiness proof on lane `core`; never touches legacy rows.
    pub async fn record_core_cutover(&self, migration_id: &str) -> Result<bool, StoreError> {
        let result = sqlx::query(
            r#"
            UPDATE migrations
               SET cutover_at = COALESCE(
                       cutover_at,
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                   )
             WHERE migration_id = ?
               AND migration_lane = 'core'
               AND send_invoked_at IS NOT NULL
               AND destination_receiver_ready_at IS NOT NULL
               AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
            "#,
        )
        .bind(migration_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Queue an idempotent agent-side cancel for a terminal migration row.
    ///
    /// Only `Failed`/`RolledBack` rows are eligible. A `Completed` migration's
    /// source task has already finished, and a non-terminal row is still owned
    /// by the in-process state machine, which cancels through the cooperative
    /// `cancel_requested_at` path instead. Returns `true` when the row is (now)
    /// marked.
    pub async fn mark_agent_cancel_pending(&self, migration_id: &str) -> Result<bool, StoreError> {
        let result = sqlx::query(MARK_AGENT_CANCEL_PENDING_SQL)
            .bind(migration_id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Transaction-participating form of [`Self::mark_agent_cancel_pending`].
    pub async fn mark_agent_cancel_pending_in_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        migration_id: &str,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(MARK_AGENT_CANCEL_PENDING_SQL)
            .bind(migration_id)
            .execute(&mut **tx)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Terminal rows whose detached agent tasks have not been signalled.
    ///
    /// Both endpoints of the migration are returned: `MigrateVm` registers a
    /// detached task on the source *and* the destination agent, and the
    /// reaper must abort both. The `phase` guard is deliberate — a row that a
    /// zombie in-process task moved back to a non-terminal phase must never
    /// have its live task aborted by this drain.
    ///
    /// Least-recently-attempted first so a persistently unreachable node
    /// cannot starve newer rows; the reaper bounds each tick.
    pub async fn list_pending_agent_cancels(
        &self,
        limit: i64,
    ) -> Result<Vec<PendingAgentCancel>, StoreError> {
        let rows = sqlx::query_as::<_, PendingAgentCancel>(
            r#"
            SELECT migration_id, operation_id, source_node_id, destination_node_id,
                   agent_cancel_attempts
            FROM migrations
            WHERE agent_cancel_pending = 1
              AND migration_lane = 'legacy'
              AND phase IN ('Failed', 'RolledBack')
            ORDER BY COALESCE(agent_cancel_last_attempt_at, '') ASC,
                     updated_at ASC,
                     migration_id ASC
            LIMIT ?
            "#,
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Record one drain attempt, whether or not the agents answered.
    ///
    /// The timestamp rotates the row behind untouched pending rows, which is
    /// what makes a bounded batch fair when one node stays unreachable.
    pub async fn record_agent_cancel_attempt(&self, migration_id: &str) -> Result<(), StoreError> {
        sqlx::query(
            r#"
            UPDATE migrations
               SET agent_cancel_attempts = agent_cancel_attempts + 1,
                   agent_cancel_last_attempt_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
             WHERE migration_id = ?
               AND migration_lane = 'legacy'
               AND agent_cancel_pending = 1
               AND phase IN ('Failed', 'RolledBack')
            "#,
        )
        .bind(migration_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Clear the pending flag after every participating agent accepted (or no
    /// longer tracks) the cancel.
    ///
    /// A `not_tracked` response also lands here: it means the agent has no
    /// task for this operation (already finished or the agent restarted), so
    /// retrying can never succeed. The phase guard keeps a resurrected
    /// non-terminal row from losing its pending marker silently.
    pub async fn confirm_agent_cancel(&self, migration_id: &str) -> Result<(), StoreError> {
        sqlx::query(
            r#"
            UPDATE migrations
               SET agent_cancel_pending = 0,
                   agent_cancel_confirmed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   agent_cancel_last_error = NULL
             WHERE migration_id = ?
               AND migration_lane = 'legacy'
               AND agent_cancel_pending = 1
               AND phase IN ('Failed', 'RolledBack')
            "#,
        )
        .bind(migration_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Refresh the liveness timestamp of a non-terminal Core row while its
    /// owning executor is actively waiting on a bounded Core observation or
    /// promotion proof. This is executor liveness, not fabricated migration
    /// progress: terminal, legacy, and unknown-lane rows are never touched, and
    /// a crashed or absent executor stops refreshing so the reaper still sees a
    /// genuinely stalled row.
    pub async fn touch_core_migration_progress(
        &self,
        migration_id: &str,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            r#"UPDATE migrations
                  SET updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                WHERE migration_id = ?
                  AND migration_lane = 'core'
                  AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')"#,
        )
        .bind(migration_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// P7-5: durably record that the destination agent's receiver became
    /// ready. Once this marker exists (or the source send marker exists) the
    /// destination staging is no longer cleanup-eligible: the receiver may own
    /// the only live copy of the guest.
    pub async fn mark_core_destination_receiver_ready(
        &self,
        migration_id: &str,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            r#"UPDATE migrations
                  SET destination_receiver_ready_at = COALESCE(
                          destination_receiver_ready_at,
                          strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                      ),
                      updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                WHERE migration_id = ?
                  AND migration_lane = 'core'
                  AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
                  AND send_invoked_at IS NULL
                  AND destination_receiver_ready_at IS NULL"#,
        )
        .bind(migration_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// P7-5: durable destination activation proof observed from Core state.
    pub async fn mark_core_destination_activation_observed(
        &self,
        migration_id: &str,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            r#"UPDATE migrations
                  SET destination_activation_observed_at = COALESCE(
                          destination_activation_observed_at,
                          strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                      ),
                      updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                WHERE migration_id = ?
                  AND migration_lane = 'core'
                  AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
                  AND send_invoked_at IS NOT NULL
                  AND destination_receiver_ready_at IS NOT NULL
                  AND destination_activation_observed_at IS NULL"#,
        )
        .bind(migration_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// P7-5: durable destination handoff-promotion proof observed from the
    /// lease row. Requires the earlier activation proof marker.
    pub async fn mark_core_destination_promoted(
        &self,
        migration_id: &str,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            r#"UPDATE migrations
                  SET destination_promoted_at = COALESCE(
                          destination_promoted_at,
                          strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                      ),
                      updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                WHERE migration_id = ?
                  AND migration_lane = 'core'
                  AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
                  AND send_invoked_at IS NOT NULL
                  AND destination_activation_observed_at IS NOT NULL
                  AND destination_promoted_at IS NULL"#,
        )
        .bind(migration_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Park an owner-scoped pre-send cleanup failure. Refuses to record the
    /// marker once any post-send boundary proof exists: post-send cleanup is
    /// forbidden.
    pub async fn mark_core_cleanup_pending(
        &self,
        migration_id: &str,
        error: &str,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            r#"UPDATE migrations
                  SET core_cleanup_pending = 1,
                      core_cleanup_error = ?,
                      updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                WHERE migration_id = ?
                  AND migration_lane = 'core'
                  AND phase IN (
                        'Pending', 'PreflightPassed', 'Prepared', 'Transferring',
                        'Failed', 'RolledBack', 'NeedsAttention'
                  )
                  AND send_invoked_at IS NULL
                  AND destination_receiver_ready_at IS NULL
                  AND cutover_at IS NULL
                  AND destination_activation_observed_at IS NULL
                  AND destination_promoted_at IS NULL"#,
        )
        .bind(error)
        .bind(migration_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Clear the cleanup-pending marker after the owner-scoped cleanup
    /// succeeded. Only pre-send/pre-receiver-ready rows are eligible.
    pub async fn clear_core_cleanup_pending(&self, migration_id: &str) -> Result<bool, StoreError> {
        let result = sqlx::query(
            r#"UPDATE migrations
                  SET core_cleanup_pending = 0,
                      core_cleanup_error = NULL,
                      updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                WHERE migration_id = ?
                  AND migration_lane = 'core'
                  AND send_invoked_at IS NULL
                  AND destination_receiver_ready_at IS NULL"#,
        )
        .bind(migration_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// P7-5: record a Core cancellation state transition without ever
    /// fabricating durable observation. `confirmed` can only be written via
    /// [`Self::confirm_core_cancel_from_observation`].
    pub async fn set_core_cancel_state(
        &self,
        migration_id: &str,
        state: &str,
    ) -> Result<bool, StoreError> {
        if !matches!(state, "requested" | "blocked" | "needs_attention") {
            return Err(StoreError::InvalidConfiguration {
                reason: format!("invalid Core cancel state {state:?}"),
            });
        }
        let result = sqlx::query(
            r#"UPDATE migrations
                  SET core_cancel_state = ?,
                      updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                WHERE migration_id = ?
                  AND migration_lane = 'core'
                  AND core_cancel_state != 'confirmed'"#,
        )
        .bind(state)
        .bind(migration_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Confirm a Core cancellation only from a durable pre-send observation
    /// supplied by the caller. Refused once the destination receiver-ready
    /// marker or source send marker exists.
    pub async fn confirm_core_cancel_from_observation(
        &self,
        migration_id: &str,
        observed_at: &str,
    ) -> Result<bool, StoreError> {
        if observed_at.trim().is_empty() {
            return Err(StoreError::InvalidConfiguration {
                reason: "Core cancel confirmation requires an observation".to_string(),
            });
        }
        let result = sqlx::query(
            r#"UPDATE migrations
                  SET core_cancel_state = 'confirmed',
                      core_cancel_observed_at = ?,
                      updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                WHERE migration_id = ?
                  AND migration_lane = 'core'
                  AND core_cancel_state IN ('requested', 'blocked')
                  AND send_invoked_at IS NULL
                  AND destination_receiver_ready_at IS NULL"#,
        )
        .bind(observed_at)
        .bind(migration_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Record that a strictly validated Core role observation proved this
    /// migration is at or past the durable send/receiver-ready boundary.
    ///
    /// This is the observed-proof parking path used by the reaper before it
    /// would otherwise issue a pre-send Core cancel/cleanup. It parks the row
    /// `NeedsAttention` with `MIGRATION_CUTOVER_UNKNOWN` (supplied in
    /// `error_message`), `core_cancel_state='needs_attention'`, clears all
    /// pre-send cleanup bookkeeping (`core_cleanup_pending`/`error`), clears
    /// `agent_cancel_pending`, and blocks legacy source resume. It applies to
    /// already-terminal non-`Completed` rows (`NeedsAttention`/`Failed`/
    /// `RolledBack`) as well as non-terminal rows, but never touches a
    /// `Completed` row or a legacy row.
    ///
    /// `send_invoked_at` and `destination_receiver_ready_at` are optional
    /// server-observed marker timestamps. They are recorded with `COALESCE`
    /// against the existing columns, so an existing marker is preserved and a
    /// missing observation never fabricates a timestamp. Supplied timestamps
    /// must be valid RFC3339; `completed_at` is preserved if already set.
    pub async fn record_core_observed_post_boundary(
        &self,
        migration_id: &str,
        error_message: &str,
        send_invoked_at: Option<&str>,
        destination_receiver_ready_at: Option<&str>,
    ) -> Result<bool, StoreError> {
        let canonical_reason = error_message
            .trim()
            .strip_prefix("MIGRATION_CUTOVER_UNKNOWN:")
            .is_some_and(|detail| !detail.trim().is_empty());
        if !canonical_reason {
            return Err(StoreError::InvalidConfiguration {
                reason: "Core observed post-boundary park requires a canonical \
                         MIGRATION_CUTOVER_UNKNOWN error message"
                    .to_string(),
            });
        }
        let normalize_timestamp =
            |field: &str, value: Option<&str>| -> Result<Option<String>, StoreError> {
                let Some(value) = value else {
                    return Ok(None);
                };
                if value.trim().is_empty() {
                    return Err(StoreError::InvalidConfiguration {
                        reason: format!(
                            "Core observed post-boundary {field} must be a valid RFC3339 timestamp"
                        ),
                    });
                }
                let parsed = chv_common::datetime::parse_rfc3339(value).map_err(|_| {
                    StoreError::InvalidConfiguration {
                        reason: format!(
                            "Core observed post-boundary {field} must be a valid RFC3339 timestamp"
                        ),
                    }
                })?;
                Ok(Some(chv_common::datetime::format_rfc3339(parsed)))
            };
        let send_invoked_at = normalize_timestamp("send_invoked_at", send_invoked_at)?;
        let destination_receiver_ready_at = normalize_timestamp(
            "destination_receiver_ready_at",
            destination_receiver_ready_at,
        )?;
        let result = sqlx::query(
            r#"UPDATE migrations
                  SET phase = 'NeedsAttention',
                      error_message = ?,
                      completed_at = COALESCE(
                          completed_at,
                          strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                      ),
                      updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                      core_cancel_state = 'needs_attention',
                      core_cleanup_pending = 0,
                      core_cleanup_error = NULL,
                      agent_cancel_pending = 0,
                      reaper_resume_state = 'blocked',
                      send_invoked_at = COALESCE(send_invoked_at, ?),
                      destination_receiver_ready_at = COALESCE(
                          destination_receiver_ready_at,
                          ?
                      )
                WHERE migration_id = ?
                  AND migration_lane = 'core'
                  AND phase != 'Completed'"#,
        )
        .bind(error_message)
        .bind(send_invoked_at.as_deref())
        .bind(destination_receiver_ready_at.as_deref())
        .bind(migration_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Pending Core cancellation assertions (requested or blocked), bounded
    /// for one reaper tick. This query is lane-gated so legacy rows are never
    /// drained through Core role/fence control. It never mutates `updated_at`:
    /// draining a cancel must not hide a genuinely stalled migration from the
    /// stall detector.
    pub async fn list_pending_core_cancels(
        &self,
        limit: i64,
    ) -> Result<Vec<PendingCoreCancel>, StoreError> {
        let rows = sqlx::query_as::<_, PendingCoreCancel>(
            r#"
            SELECT migration_id, operation_id, vm_id, source_node_id,
                   destination_node_id, phase,
                   source_expected_vm_version, destination_expected_vm_version,
                   core_placement_generation, core_handoff_epoch,
                   source_core_operation_id, destination_core_operation_id,
                   cancel_source_core_operation_id,
                   cancel_destination_core_operation_id,
                   send_invoked_at, destination_receiver_ready_at,
                   core_cancel_state
            FROM migrations
            WHERE migration_lane = 'core'
              AND core_cancel_state IN ('requested', 'blocked')
              AND phase != 'Completed'
            ORDER BY COALESCE(core_cancel_observed_at, cancel_requested_at, updated_at) ASC,
                     migration_id ASC
            LIMIT ?
            "#,
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Park a Core cancellation that raced past the pre-send/pre-receiver-ready
    /// boundary. It can never be confirmed from observation and must remain
    /// visible for operator resolution. `updated_at` is deliberately left
    /// untouched so the stall detector still sees the row's true liveness.
    pub async fn mark_core_cancel_needs_attention(
        &self,
        migration_id: &str,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            r#"UPDATE migrations
                  SET core_cancel_state = 'needs_attention'
                WHERE migration_id = ?
                  AND migration_lane = 'core'
                  AND core_cancel_state IN ('requested', 'blocked')
                  AND (send_invoked_at IS NOT NULL
                       OR destination_receiver_ready_at IS NOT NULL)"#,
        )
        .bind(migration_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Park a Core cancellation the agent permanently refused before the
    /// pre-send boundary was ever crossed. Never claims confirmation and
    /// never refreshes `updated_at`.
    pub async fn mark_core_cancel_blocked(&self, migration_id: &str) -> Result<bool, StoreError> {
        let result = sqlx::query(
            r#"UPDATE migrations
                  SET core_cancel_state = 'blocked'
                WHERE migration_id = ?
                  AND migration_lane = 'core'
                  AND core_cancel_state IN ('requested', 'blocked')
                  AND send_invoked_at IS NULL
                  AND destination_receiver_ready_at IS NULL"#,
        )
        .bind(migration_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Pre-send Core cleanup rows parked for retry/operator visibility.
    pub async fn list_core_cleanup_pending(
        &self,
        limit: i64,
    ) -> Result<Vec<PendingCoreCleanup>, StoreError> {
        let rows = sqlx::query_as::<_, PendingCoreCleanup>(
            r#"
            SELECT migration_id, operation_id, vm_id, source_node_id,
                   destination_node_id, phase,
                   source_expected_vm_version, destination_expected_vm_version,
                   core_placement_generation, core_handoff_epoch,
                   source_core_operation_id, destination_core_operation_id,
                   cancel_source_core_operation_id,
                   cancel_destination_core_operation_id,
                   core_cleanup_error
            FROM migrations
            WHERE migration_lane = 'core'
              AND core_cleanup_pending = 1
              AND send_invoked_at IS NULL
              AND destination_receiver_ready_at IS NULL
            ORDER BY updated_at ASC, migration_id ASC
            LIMIT ?
            "#,
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Park a cancel that the agent refused permanently.
    ///
    /// `Unimplemented` (core-managed or pre-#656 agent) and `InvalidArgument`
    /// (misrouted node) can never succeed on retry. Clearing the flag stops an
    /// unbounded retry/log/metric loop while `agent_cancel_last_error` keeps
    /// the reason operator-visible; `agent_cancel_confirmed_at` stays NULL so
    /// the row is not misreported as successfully cancelled.
    pub async fn abandon_agent_cancel(
        &self,
        migration_id: &str,
        reason: &str,
    ) -> Result<(), StoreError> {
        sqlx::query(
            r#"
            UPDATE migrations
               SET agent_cancel_pending = 0,
                   agent_cancel_last_error = ?
             WHERE migration_id = ?
               AND migration_lane = 'legacy'
               AND agent_cancel_pending = 1
               AND phase IN ('Failed', 'RolledBack')
            "#,
        )
        .bind(reason)
        .bind(migration_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

/// Complete durable `migrations.phase` vocabulary (legacy live-orchestrator
/// phases plus the E09 shared-storage/Core phases). SQL predicate builders in
/// the CP and BFF derive active/terminal sets from this list and
/// [`is_terminal_phase`] so a new terminal phase cannot be omitted by one
/// caller.
pub const ALL_MIGRATION_PHASES: &[&str] = &[
    "Pending",
    "PreCopyDisk",
    "ConvergingDisk",
    "MemoryMigration",
    "Paused",
    "PreflightPassed",
    "Prepared",
    "Transferring",
    "Cutover",
    "Activating",
    "Completed",
    "Failed",
    "RolledBack",
    "NeedsAttention",
];

pub fn is_terminal_phase(phase: &str) -> bool {
    matches!(
        phase,
        "Completed" | "Failed" | "RolledBack" | "NeedsAttention"
    )
}

/// SQL string literal list of every terminal durable migration phase. SQL
/// predicates use `phase NOT IN (<terminal>)` so any new or unexpected phase
/// stays active/fail-closed until the shared vocabulary classifies it.
pub fn terminal_migration_phases_sql() -> String {
    all_migration_phases_sql(is_terminal_phase)
}

fn all_migration_phases_sql(predicate: impl Fn(&str) -> bool) -> String {
    ALL_MIGRATION_PHASES
        .iter()
        .copied()
        .filter(|phase| predicate(phase))
        .map(|phase| format!("'{phase}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TestDb;

    async fn seed_migration(pool: &StorePool, id: &str, phase: &str, updated_at: &str) {
        let vm_id = format!("vm-{id}");
        let operation_id = format!("op-{id}");
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
            .bind(&vm_id)
            .bind(&vm_id)
            .execute(pool)
            .await
            .expect("insert vm");
        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_at)
               VALUES (?, ?, 'vm', ?, 'Migrate', 'Running',
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"#,
        )
        .bind(&operation_id)
        .bind(format!("idem-{id}"))
        .bind(&vm_id)
        .execute(pool)
        .await
        .expect("insert operation");
        sqlx::query(
            r#"INSERT INTO migrations
                   (migration_id, operation_id, vm_id, source_node_id,
                    destination_node_id, phase, updated_at)
               VALUES (?, ?, ?, 'node-a', 'node-b', ?, ?)"#,
        )
        .bind(id)
        .bind(&operation_id)
        .bind(&vm_id)
        .bind(phase)
        .bind(updated_at)
        .execute(pool)
        .await
        .expect("insert migration");
    }

    fn update(
        id: &str,
        observed_phase: &str,
        observed_updated_at: &str,
    ) -> InterruptedMigrationUpdate {
        InterruptedMigrationUpdate {
            migration_id: id.to_string(),
            operation_id: format!("op-{id}"),
            observed_phase: observed_phase.to_string(),
            observed_updated_at: observed_updated_at.to_string(),
            terminal_phase: "RolledBack".to_string(),
            error_message: "control-plane restarted".to_string(),
        }
    }

    /// Review L1: the send marker is first-writer-wins, and a replay must be
    /// distinguishable from the fresh write so a duplicate dispatch fails
    /// closed instead of sending a second memory stream.
    #[tokio::test]
    async fn mark_send_invoked_separates_fresh_from_replay_and_terminal() {
        let test_db = TestDb::new().await;
        let repo = MigrationRepository::new(test_db.pool.clone());
        seed_migration(
            &test_db.pool,
            "send",
            "Transferring",
            "2026-01-01T00:00:00Z",
        )
        .await;
        assert_eq!(
            repo.mark_send_invoked("send").await.unwrap(),
            SendInvocation::Marked
        );
        assert_eq!(
            repo.mark_send_invoked("send").await.unwrap(),
            SendInvocation::AlreadyMarked,
            "a replay must not be treated as permission to dispatch"
        );
        let marked_at: Option<String> = sqlx::query_scalar(
            "SELECT send_invoked_at FROM migrations WHERE migration_id = 'send'",
        )
        .fetch_one(&test_db.pool)
        .await
        .unwrap();
        assert!(marked_at.is_some(), "the first write is durable");

        seed_migration(&test_db.pool, "done", "Completed", "2026-01-01T00:00:00Z").await;
        assert_eq!(
            repo.mark_send_invoked("done").await.unwrap(),
            SendInvocation::TerminalOrMissing,
            "a terminal row is never marked"
        );
        assert_eq!(
            repo.mark_send_invoked("absent").await.unwrap(),
            SendInvocation::TerminalOrMissing
        );
    }

    /// The guarded transition must never rewrite a terminal row, and must not
    /// overwrite a row that moved (or received fresh progress) after it was
    /// observed.
    #[tokio::test]
    async fn reconcile_interrupted_is_optimistic_and_never_resurrects_terminal() {
        let test_db = TestDb::new().await;
        let repo = MigrationRepository::new(test_db.pool.clone());

        seed_migration(
            &test_db.pool,
            "terminal",
            "Completed",
            "2026-01-01T00:00:00Z",
        )
        .await;
        let outcome = repo
            .reconcile_interrupted(&update("terminal", "Completed", "2026-01-01T00:00:00Z"))
            .await
            .expect("terminal lookup should succeed");
        assert_eq!(outcome, InterruptedMigrationOutcome::AlreadyTerminal);
        let row = repo.get("terminal").await.unwrap().unwrap();
        assert_eq!(row.phase, "Completed");
        assert_eq!(row.interrupted_from_phase, None);
        assert_eq!(row.interrupted_at, None);

        seed_migration(
            &test_db.pool,
            "moved",
            "ConvergingDisk",
            "2026-01-01T00:00:00Z",
        )
        .await;
        let outcome = repo
            .reconcile_interrupted(&update(
                "moved",
                "ConvergingDisk",
                // The row's actual updated_at is one second newer: a progress
                // report won the race.
                "2025-12-31T23:59:59Z",
            ))
            .await
            .expect("stale observation should be classified");
        assert_eq!(outcome, InterruptedMigrationOutcome::PhaseChanged);
        let row = repo.get("moved").await.unwrap().unwrap();
        assert_eq!(row.phase, "ConvergingDisk");
        assert_eq!(row.interrupted_from_phase, None);
    }

    #[tokio::test]
    async fn reconcile_interrupted_records_phase_clears_resume_and_fails_operation() {
        let test_db = TestDb::new().await;
        let repo = MigrationRepository::new(test_db.pool.clone());
        seed_migration(
            &test_db.pool,
            "precopy",
            "PreCopyDisk",
            "2026-01-01T00:00:00Z",
        )
        .await;
        // Even a pre-existing resume intent must not survive recovery: after a
        // restart the reaper cannot prove the agent-side sender stopped.
        sqlx::query(
            r#"UPDATE migrations
               SET reaper_resume_state = 'pending',
                   reaper_resume_attempts = 4,
                   reaper_stalled_secs = 30
               WHERE migration_id = 'precopy'"#,
        )
        .execute(&test_db.pool)
        .await
        .expect("seed stale resume intent");

        let outcome = repo
            .reconcile_interrupted(&update("precopy", "PreCopyDisk", "2026-01-01T00:00:00Z"))
            .await
            .expect("reconcile should succeed");
        assert_eq!(outcome, InterruptedMigrationOutcome::Reconciled);

        let row = repo.get("precopy").await.unwrap().unwrap();
        assert_eq!(row.phase, "RolledBack");
        assert_eq!(row.interrupted_from_phase.as_deref(), Some("PreCopyDisk"));
        assert!(row.interrupted_at.is_some());
        assert_eq!(row.reaper_resume_state, None);
        assert_eq!(
            row.agent_cancel_pending, 1,
            "recovery leaves a detached agent task behind; the reaper must be able to cancel it"
        );

        let (attempts, stalled_secs): (i64, Option<i64>) = sqlx::query_as(
            "SELECT reaper_resume_attempts, reaper_stalled_secs \
             FROM migrations WHERE migration_id = 'precopy'",
        )
        .fetch_one(&test_db.pool)
        .await
        .expect("read resume bookkeeping");
        assert_eq!(attempts, 0);
        assert_eq!(stalled_secs, None);

        let (status, error_code, updated_by): (String, Option<String>, Option<String>) =
            sqlx::query_as(
                "SELECT status, error_code, updated_by FROM operations WHERE operation_id = 'op-precopy'",
            )
            .fetch_one(&test_db.pool)
            .await
            .expect("read operation");
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("MIGRATION_INTERRUPTED"));
        assert_eq!(updated_by.as_deref(), Some("migration_registry"));
    }

    /// Recovery may only observe a row it could not terminalize. That marker
    /// must not move the phase or touch resume bookkeeping, so a live agent
    /// task is not disturbed; it only lets the reaper fail safe later.
    #[tokio::test]
    async fn record_restart_observed_marks_without_changing_phase() {
        let test_db = TestDb::new().await;
        let repo = MigrationRepository::new(test_db.pool.clone());
        seed_migration(
            &test_db.pool,
            "unresolved",
            "MemoryMigration",
            "2026-01-01T00:00:00Z",
        )
        .await;
        sqlx::query("UPDATE migrations SET reaper_resume_state = 'pending' WHERE migration_id = 'unresolved'")
            .execute(&test_db.pool)
            .await
            .expect("seed resume state");

        assert!(repo
            .record_restart_observed("unresolved", "MemoryMigration", "2026-01-01T00:00:00Z")
            .await
            .expect("record observation"));
        let row = repo.get("unresolved").await.unwrap().unwrap();
        assert_eq!(row.phase, "MemoryMigration");
        assert_eq!(
            row.interrupted_from_phase.as_deref(),
            Some("MemoryMigration")
        );
        assert!(row.interrupted_at.is_some());
        assert_eq!(row.reaper_resume_state.as_deref(), Some("pending"));

        // A row that moved on after the observation must not be marked stale.
        assert!(!repo
            .record_restart_observed("unresolved", "MemoryMigration", "2025-12-31T23:59:59Z")
            .await
            .expect("stale observation is a no-op"));
    }

    /// Only terminal (non-Completed) rows queue an agent cancel. Draining is
    /// idempotent and confirmation clears the flag permanently.
    #[tokio::test]
    async fn pending_agent_cancel_is_terminal_only_and_drains_once() {
        let test_db = TestDb::new().await;
        let repo = MigrationRepository::new(test_db.pool.clone());
        seed_migration(
            &test_db.pool,
            "running",
            "ConvergingDisk",
            "2026-01-01T00:00:00Z",
        )
        .await;
        seed_migration(&test_db.pool, "failed", "Failed", "2026-01-01T00:00:00Z").await;
        seed_migration(&test_db.pool, "done", "Completed", "2026-01-01T00:00:00Z").await;

        // A row still owned by the in-process state machine (or a successful
        // migration whose task already finished) is never queued.
        assert!(!repo
            .mark_agent_cancel_pending("running")
            .await
            .expect("non-terminal mark"));
        assert!(!repo
            .mark_agent_cancel_pending("done")
            .await
            .expect("completed mark"));
        assert!(repo
            .mark_agent_cancel_pending("failed")
            .await
            .expect("terminal mark"));

        let pending = repo
            .list_pending_agent_cancels(10)
            .await
            .expect("list pending cancels");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].migration_id, "failed");
        assert_eq!(pending[0].operation_id, "op-failed");
        assert_eq!(pending[0].source_node_id, "node-a");
        assert_eq!(pending[0].destination_node_id, "node-b");
        assert_eq!(pending[0].agent_cancel_attempts, 0);

        // Marking twice is harmless and still yields one drain entry.
        assert!(repo
            .mark_agent_cancel_pending("failed")
            .await
            .expect("idempotent mark"));
        assert_eq!(
            repo.list_pending_agent_cancels(10)
                .await
                .expect("list after re-mark")
                .len(),
            1
        );

        // An attempt rotates the row but keeps it pending; a re-mark while
        // pending preserves that retry history.
        repo.record_agent_cancel_attempt("failed")
            .await
            .expect("record attempt");
        assert_eq!(
            repo.list_pending_agent_cancels(10)
                .await
                .expect("list after attempt")[0]
                .agent_cancel_attempts,
            1
        );
        assert!(repo
            .mark_agent_cancel_pending("failed")
            .await
            .expect("re-mark pending row"));
        assert_eq!(
            repo.list_pending_agent_cancels(10)
                .await
                .expect("list after pending re-mark")[0]
                .agent_cancel_attempts,
            1,
            "an already-pending row must keep its retry history"
        );

        repo.confirm_agent_cancel("failed")
            .await
            .expect("confirm cancel");
        assert!(repo
            .list_pending_agent_cancels(10)
            .await
            .expect("list after confirm")
            .is_empty());
        let row = repo.get("failed").await.unwrap().unwrap();
        assert_eq!(row.agent_cancel_pending, 0);
        assert!(row.agent_cancel_confirmed_at.is_some());

        // A later terminal write can re-mark the row. That is a fresh cancel:
        // the old confirmation/attempt history must not leak into it, or a
        // resume gate would think the new task was already signalled.
        assert!(repo
            .mark_agent_cancel_pending("failed")
            .await
            .expect("re-mark after confirmation"));
        let row = repo.get("failed").await.unwrap().unwrap();
        assert_eq!(row.agent_cancel_pending, 1);
        assert!(row.agent_cancel_confirmed_at.is_none());
        assert_eq!(row.agent_cancel_attempts, 0);
    }

    /// The phase guard keeps a resurrected non-terminal row out of the drain,
    /// and the batch/rotation ordering is what prevents starvation.
    #[tokio::test]
    async fn pending_agent_cancel_drain_is_bounded_and_fair() {
        let test_db = TestDb::new().await;
        let repo = MigrationRepository::new(test_db.pool.clone());

        for i in 0..10 {
            let id = format!("row-{i:02}");
            seed_migration(&test_db.pool, &id, "Failed", "2026-01-01T00:00:00Z").await;
            assert!(repo.mark_agent_cancel_pending(&id).await.expect("mark"));
        }
        // A resurrected non-terminal row must not be drained even if its
        // pending bit was left behind by a racing writer.
        seed_migration(
            &test_db.pool,
            "resurrected",
            "ConvergingDisk",
            "2026-01-01T00:00:00Z",
        )
        .await;
        sqlx::query(
            "UPDATE migrations SET agent_cancel_pending = 1 WHERE migration_id = 'resurrected'",
        )
        .execute(&test_db.pool)
        .await
        .expect("force stale pending bit");

        let first = repo
            .list_pending_agent_cancels(8)
            .await
            .expect("bounded list");
        assert_eq!(first.len(), 8, "the batch bound must be honoured");
        assert!(
            first.iter().all(|row| row.migration_id != "resurrected"),
            "non-terminal rows must never be drained"
        );
        let first_id = first[0].migration_id.clone();

        // Attempting a row rotates it behind untouched rows.
        repo.record_agent_cancel_attempt(&first_id)
            .await
            .expect("record attempt");
        let second = repo
            .list_pending_agent_cancels(8)
            .await
            .expect("list after attempt");
        assert_eq!(second.len(), 8);
        assert!(
            second.iter().all(|row| row.migration_id != first_id),
            "an attempted row must rotate behind untouched pending rows"
        );

        // A permanent refusal parks the row with an operator-visible reason
        // and is never misreported as confirmed.
        repo.abandon_agent_cancel("row-00", "agent does not implement CancelMigration")
            .await
            .expect("abandon");
        let (pending, confirmed_at, last_error): (i64, Option<String>, Option<String>) =
            sqlx::query_as(
                "SELECT agent_cancel_pending, agent_cancel_confirmed_at, agent_cancel_last_error \
                 FROM migrations WHERE migration_id = 'row-00'",
            )
            .fetch_one(&test_db.pool)
            .await
            .expect("read abandoned state");
        assert_eq!(pending, 0);
        assert!(confirmed_at.is_none());
        assert_eq!(
            last_error.as_deref(),
            Some("agent does not implement CancelMigration")
        );

        // An operator requeue after abandonment is a fresh cancel: the parked
        // error must clear, otherwise the resume gate would stay blocked even
        // after a retry confirms.
        assert!(repo
            .mark_agent_cancel_pending("row-00")
            .await
            .expect("requeue abandoned row"));
        let row = repo.get("row-00").await.unwrap().unwrap();
        assert_eq!(row.agent_cancel_pending, 1);
        assert!(row.agent_cancel_last_error.is_none());
    }

    async fn seed_core_migration(pool: &StorePool, id: &str, phase: &str) {
        let vm_id = format!("vm-{id}");
        let operation_id = format!("op-{id}");
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
            .bind(&vm_id)
            .bind(&vm_id)
            .execute(pool)
            .await
            .expect("insert vm");
        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_at)
               VALUES (?, ?, 'vm', ?, 'MigrateVm', 'Running',
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"#,
        )
        .bind(&operation_id)
        .bind(format!("idem-{id}"))
        .bind(&vm_id)
        .execute(pool)
        .await
        .expect("insert operation");
        let migration_id = id;
        let source_op = format!("migration:{migration_id}:source");
        let destination_op = format!("migration:{migration_id}:destination");
        let cancel_source = format!("migration:{migration_id}:cancel:source");
        let cancel_destination = format!("migration:{migration_id}:cancel:destination");
        let repo = MigrationRepository::new(pool.clone());
        repo.create_core_migration(&NewCoreMigration {
            migration_id,
            operation_id: &operation_id,
            vm_id: &vm_id,
            source_node_id: "node-a",
            destination_node_id: "node-b",
            source_expected_vm_version: 2,
            destination_expected_vm_version: 1,
            placement_generation: 3,
            handoff_epoch: 4,
            source_core_operation_id: &source_op,
            destination_core_operation_id: &destination_op,
            cancel_source_core_operation_id: &cancel_source,
            cancel_destination_core_operation_id: &cancel_destination,
            source_observed_at_ms: 1_700_000_000_000,
            destination_observed_at_ms: 1_700_000_000_000,
            preflight_report_json: None,
        })
        .await
        .expect("insert core migration");
        if phase != "Pending" {
            sqlx::query("UPDATE migrations SET phase = ? WHERE migration_id = ?")
                .bind(phase)
                .bind(migration_id)
                .execute(pool)
                .await
                .expect("set core phase");
        }
    }

    async fn operation_recovery_state(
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
        .expect("read operation recovery state")
    }

    #[tokio::test]
    async fn restart_recovery_refreshes_only_recoverable_core_lane_rows() {
        let test_db = TestDb::new().await;
        let pool = &test_db.pool;
        let repo = MigrationRepository::new(pool.clone());
        let stale = "2026-01-01T00:00:00Z";

        seed_core_migration(pool, "core-accepted", "Prepared").await;
        seed_core_migration(pool, "core-running", "Transferring").await;
        seed_core_migration(pool, "core-retry", "Activating").await;
        seed_core_migration(pool, "core-failed-op", "Prepared").await;
        seed_core_migration(pool, "core-pending-op", "Prepared").await;

        sqlx::query(
            "UPDATE operations SET status = 'Accepted' WHERE operation_id = 'op-core-accepted'",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE operations SET retry_count = 1, next_retry_at = '2030-01-01T00:00:00Z', \
                    error_code = 'PREVIOUS', error_message = 'previous failure' \
             WHERE operation_id = 'op-core-running'",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE operations SET status = 'RetryPending', retry_count = 3, \
                    next_retry_at = '2030-01-01T00:00:00Z', error_code = 'AGENT_UNAVAILABLE', \
                    error_message = 'retry later', updated_by = 'orchestrator' \
             WHERE operation_id = 'op-core-retry'",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE operations SET status = 'Failed' WHERE operation_id = 'op-core-failed-op'",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE operations SET status = 'Pending' WHERE operation_id = 'op-core-pending-op'",
        )
        .execute(pool)
        .await
        .unwrap();

        seed_migration(pool, "legacy-accepted", "Prepared", stale).await;
        sqlx::query(
            "UPDATE operations SET operation_type = 'MigrateVm', status = 'Accepted' \
             WHERE operation_id = 'op-legacy-accepted'",
        )
        .execute(pool)
        .await
        .unwrap();

        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-unknown-accepted', 'vm-unknown-accepted')")
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_at)
               VALUES ('op-unknown-accepted', 'idem-unknown-accepted', 'vm',
                       'vm-unknown-accepted', 'MigrateVm', 'Accepted',
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"#,
        )
        .execute(pool)
        .await
        .unwrap();
        let mut conn = pool.acquire().await.unwrap();
        sqlx::query("PRAGMA ignore_check_constraints = ON")
            .execute(&mut *conn)
            .await
            .unwrap();
        sqlx::query(
            r#"INSERT INTO migrations
                   (migration_id, operation_id, vm_id, source_node_id,
                    destination_node_id, phase, updated_at, migration_lane)
               VALUES ('unknown-accepted', 'op-unknown-accepted', 'vm-unknown-accepted',
                       'node-a', 'node-b', 'Transferring', ?, 'mystery')"#,
        )
        .bind(stale)
        .execute(&mut *conn)
        .await
        .unwrap();
        sqlx::query("PRAGMA ignore_check_constraints = OFF")
            .execute(&mut *conn)
            .await
            .unwrap();
        drop(conn);

        for id in [
            "core-accepted",
            "core-running",
            "core-retry",
            "core-failed-op",
            "core-pending-op",
        ] {
            sqlx::query("UPDATE migrations SET updated_at = ? WHERE migration_id = ?")
                .bind(stale)
                .bind(id)
                .execute(pool)
                .await
                .unwrap();
        }

        let accepted_before = repo.get("core-accepted").await.unwrap().unwrap();
        let running_before = repo.get("core-running").await.unwrap().unwrap();
        let retry_before = repo.get("core-retry").await.unwrap().unwrap();
        let failed_op_before = repo.get("core-failed-op").await.unwrap().unwrap();
        let pending_op_before = repo.get("core-pending-op").await.unwrap().unwrap();
        let legacy_before = repo.get("legacy-accepted").await.unwrap().unwrap();
        let unknown_before = repo.get("unknown-accepted").await.unwrap().unwrap();
        let accepted_op_before = operation_recovery_state(pool, "op-core-accepted").await;
        let running_op_before = operation_recovery_state(pool, "op-core-running").await;
        let retry_op_before = operation_recovery_state(pool, "op-core-retry").await;
        let failed_op_op_before = operation_recovery_state(pool, "op-core-failed-op").await;
        let pending_op_op_before = operation_recovery_state(pool, "op-core-pending-op").await;
        let legacy_op_before = operation_recovery_state(pool, "op-legacy-accepted").await;
        let unknown_op_before = operation_recovery_state(pool, "op-unknown-accepted").await;

        let first = repo
            .recover_core_migration_operations_after_restart()
            .await
            .expect("first recovery");
        assert_eq!(first.requeued_operation_ids, vec!["op-core-running"]);
        assert_eq!(first.refreshed_core_rows, 3);

        for (id, before) in [
            ("core-accepted", &accepted_before),
            ("core-running", &running_before),
            ("core-retry", &retry_before),
        ] {
            let after = repo.get(id).await.unwrap().unwrap();
            assert!(
                after.updated_at.as_str() > stale,
                "{id}: freshness must be refreshed"
            );
            let mut expected = before.clone();
            expected.updated_at = after.updated_at.clone();
            assert_eq!(after, expected, "{id}: only updated_at may change");
        }
        for (id, before) in [
            ("core-failed-op", &failed_op_before),
            ("core-pending-op", &pending_op_before),
            ("legacy-accepted", &legacy_before),
            ("unknown-accepted", &unknown_before),
        ] {
            assert_eq!(
                repo.get(id).await.unwrap().unwrap(),
                *before,
                "{id}: unrecoverable/non-Core row must remain untouched"
            );
        }

        assert_eq!(
            operation_recovery_state(pool, "op-core-accepted").await,
            accepted_op_before,
            "already-Accepted operation row must not be rewritten"
        );
        assert_eq!(
            operation_recovery_state(pool, "op-core-retry").await,
            retry_op_before,
            "RetryPending status/retry accounting must not be rewritten"
        );
        let running_op_after = operation_recovery_state(pool, "op-core-running").await;
        assert_eq!(running_op_after.0, "Accepted");
        assert_eq!(running_op_after.1, running_op_before.1);
        assert_eq!(running_op_after.2, running_op_before.2);
        assert_eq!(running_op_after.3, running_op_before.3);
        assert_eq!(running_op_after.4, running_op_before.4);
        assert_eq!(running_op_after.5.as_deref(), Some("migration_registry"));
        assert_eq!(running_op_after.7, running_op_before.7);
        assert_eq!(
            operation_recovery_state(pool, "op-core-failed-op").await,
            failed_op_op_before
        );
        assert_eq!(
            operation_recovery_state(pool, "op-core-pending-op").await,
            pending_op_op_before
        );
        assert_eq!(
            operation_recovery_state(pool, "op-legacy-accepted").await,
            legacy_op_before
        );
        assert_eq!(
            operation_recovery_state(pool, "op-unknown-accepted").await,
            unknown_op_before
        );

        // Repeated restart after requeue but before claim: every Core row is
        // already associated with an Accepted/RetryPending parent, so no
        // operation is requeued again while all three freshness bounds refresh.
        for id in ["core-accepted", "core-running", "core-retry"] {
            sqlx::query("UPDATE migrations SET updated_at = ? WHERE migration_id = ?")
                .bind(stale)
                .bind(id)
                .execute(pool)
                .await
                .unwrap();
        }
        let accepted_op_before_second = operation_recovery_state(pool, "op-core-accepted").await;
        let running_op_before_second = operation_recovery_state(pool, "op-core-running").await;
        let retry_op_before_second = operation_recovery_state(pool, "op-core-retry").await;

        let second = repo
            .recover_core_migration_operations_after_restart()
            .await
            .expect("second recovery");
        assert!(second.requeued_operation_ids.is_empty());
        assert_eq!(second.refreshed_core_rows, 3);
        for id in ["core-accepted", "core-running", "core-retry"] {
            let after = repo.get(id).await.unwrap().unwrap();
            assert!(
                after.updated_at.as_str() > stale,
                "{id}: repeated restart before claim must refresh freshness"
            );
        }
        for (id, before) in [
            ("op-core-accepted", accepted_op_before_second),
            ("op-core-running", running_op_before_second),
            ("op-core-retry", retry_op_before_second),
        ] {
            assert_eq!(
                operation_recovery_state(pool, id).await,
                before,
                "{id}: repeated restart must not rewrite operation state"
            );
        }
        for (id, before) in [
            ("core-failed-op", &failed_op_before),
            ("core-pending-op", &pending_op_before),
            ("legacy-accepted", &legacy_before),
            ("unknown-accepted", &unknown_before),
        ] {
            assert_eq!(repo.get(id).await.unwrap().unwrap(), *before, "{id}");
        }
    }

    #[tokio::test]
    async fn core_markers_are_lane_gated_and_require_receiver_ready_before_send() {
        let test_db = TestDb::new().await;
        let repo = MigrationRepository::new(test_db.pool.clone());
        seed_core_migration(&test_db.pool, "core-markers", "Prepared").await;
        seed_migration(
            &test_db.pool,
            "legacy-markers",
            "Transferring",
            "2026-01-01T00:00:00Z",
        )
        .await;

        // Source send cannot be marked before durable receiver readiness.
        assert_eq!(
            repo.mark_core_send_invoked("core-markers").await.unwrap(),
            SendInvocation::TerminalOrMissing
        );
        assert!(!repo
            .mark_core_destination_receiver_ready("legacy-markers")
            .await
            .unwrap());
        assert!(repo
            .mark_core_destination_receiver_ready("core-markers")
            .await
            .unwrap());
        assert!(!repo
            .mark_core_destination_receiver_ready("core-markers")
            .await
            .unwrap());
        assert!(!repo.record_core_cutover("core-markers").await.unwrap());
        assert_eq!(
            repo.mark_core_send_invoked("core-markers").await.unwrap(),
            SendInvocation::Marked
        );
        assert_eq!(
            repo.mark_core_send_invoked("core-markers").await.unwrap(),
            SendInvocation::AlreadyMarked
        );
        assert!(repo.record_core_cutover("core-markers").await.unwrap());

        // Legacy markers never touch Core rows; Core markers never touch
        // legacy rows.
        assert_eq!(
            repo.mark_send_invoked("core-markers").await.unwrap(),
            SendInvocation::TerminalOrMissing
        );
        assert_eq!(
            repo.mark_core_send_invoked("legacy-markers").await.unwrap(),
            SendInvocation::TerminalOrMissing
        );
        assert!(!repo.record_cutover("core-markers").await.unwrap());
        assert!(!repo.record_core_cutover("legacy-markers").await.unwrap());
        assert_eq!(
            repo.mark_send_invoked("legacy-markers").await.unwrap(),
            SendInvocation::Marked
        );
        assert!(repo.record_cutover("legacy-markers").await.unwrap());
    }

    #[tokio::test]
    async fn touch_core_progress_only_refreshes_non_terminal_core_rows() {
        let test_db = TestDb::new().await;
        let repo = MigrationRepository::new(test_db.pool.clone());
        seed_core_migration(&test_db.pool, "core-touch", "Prepared").await;
        seed_core_migration(&test_db.pool, "core-touch-done", "Completed").await;
        seed_migration(
            &test_db.pool,
            "legacy-touch",
            "Transferring",
            "2026-01-01T00:00:00Z",
        )
        .await;
        for id in ["core-touch", "core-touch-done"] {
            sqlx::query(
                "UPDATE migrations SET updated_at = '2026-01-01T00:00:00Z' WHERE migration_id = ?",
            )
            .bind(id)
            .execute(&test_db.pool)
            .await
            .expect("age migration row");
        }
        let terminal_before = repo.get("core-touch-done").await.unwrap().unwrap();
        let legacy_before = repo.get("legacy-touch").await.unwrap().unwrap();

        assert!(repo
            .touch_core_migration_progress("core-touch")
            .await
            .unwrap());
        let core_after = repo.get("core-touch").await.unwrap().unwrap();
        assert!(core_after.updated_at.as_str() > "2026-01-01T00:00:00Z");
        assert_eq!(core_after.phase, "Prepared");
        assert!(!repo
            .touch_core_migration_progress("core-touch-done")
            .await
            .unwrap());
        assert!(!repo
            .touch_core_migration_progress("legacy-touch")
            .await
            .unwrap());
        assert!(!repo
            .touch_core_migration_progress("missing-touch")
            .await
            .unwrap());
        assert_eq!(
            repo.get("core-touch-done").await.unwrap().unwrap(),
            terminal_before
        );
        assert_eq!(
            repo.get("legacy-touch").await.unwrap().unwrap(),
            legacy_before
        );
    }

    #[tokio::test]
    async fn core_cancel_confirm_requires_observation_and_pre_send_boundary() {
        let test_db = TestDb::new().await;
        let repo = MigrationRepository::new(test_db.pool.clone());
        seed_core_migration(&test_db.pool, "core-cancel", "Prepared").await;
        seed_core_migration(&test_db.pool, "core-cancel-post", "Prepared").await;

        assert!(repo.list_pending_core_cancels(10).await.unwrap().is_empty());
        assert!(repo
            .set_core_cancel_state("core-cancel", "requested")
            .await
            .unwrap());
        let pending = repo.list_pending_core_cancels(10).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].migration_id, "core-cancel");
        assert_eq!(pending[0].core_placement_generation, Some(3));
        assert_eq!(pending[0].core_handoff_epoch, Some(4));
        assert!(repo
            .set_core_cancel_state("core-cancel", "confirmed")
            .await
            .is_err());
        assert!(repo
            .confirm_core_cancel_from_observation("core-cancel", "")
            .await
            .is_err());
        assert!(repo
            .confirm_core_cancel_from_observation("core-cancel", "2026-01-01T00:00:00Z")
            .await
            .unwrap());
        let row = repo.get("core-cancel").await.unwrap().unwrap();
        assert_eq!(row.core_cancel_state, "confirmed");
        assert_eq!(
            row.core_cancel_observed_at.as_deref(),
            Some("2026-01-01T00:00:00Z")
        );
        assert!(!repo
            .set_core_cancel_state("core-cancel", "blocked")
            .await
            .unwrap());

        // Once receiver-ready is durable, observation can never confirm a
        // pre-send cancel; it parks for operator attention instead.
        assert!(repo
            .set_core_cancel_state("core-cancel-post", "requested")
            .await
            .unwrap());
        assert!(repo
            .mark_core_destination_receiver_ready("core-cancel-post")
            .await
            .unwrap());
        assert!(!repo
            .confirm_core_cancel_from_observation("core-cancel-post", "2026-01-01T00:00:00Z")
            .await
            .unwrap());
        assert!(repo
            .mark_core_cancel_needs_attention("core-cancel-post")
            .await
            .unwrap());
        let row = repo.get("core-cancel-post").await.unwrap().unwrap();
        assert_eq!(row.core_cancel_state, "needs_attention");
    }

    #[tokio::test]
    async fn core_cleanup_markers_refuse_post_boundary() {
        let test_db = TestDb::new().await;
        let repo = MigrationRepository::new(test_db.pool.clone());
        seed_core_migration(&test_db.pool, "core-cleanup", "Prepared").await;
        assert!(repo
            .mark_core_cleanup_pending("core-cleanup", "staging cleanup pending")
            .await
            .unwrap());
        let pending = repo.list_core_cleanup_pending(10).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(
            pending[0].core_cleanup_error.as_deref(),
            Some("staging cleanup pending")
        );
        assert!(repo
            .mark_core_destination_receiver_ready("core-cleanup")
            .await
            .unwrap());
        assert!(!repo
            .mark_core_cleanup_pending("core-cleanup", "late")
            .await
            .unwrap());
        assert!(!repo
            .clear_core_cleanup_pending("core-cleanup")
            .await
            .unwrap());
        assert!(repo.list_core_cleanup_pending(10).await.unwrap().is_empty());

        // Every pre-send boundary proof is checked, not only send/receiver.
        seed_core_migration(&test_db.pool, "core-cleanup-cutover-at", "Prepared").await;
        sqlx::query(
            "UPDATE migrations SET cutover_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
             WHERE migration_id = 'core-cleanup-cutover-at'",
        )
        .execute(&test_db.pool)
        .await
        .expect("set cutover marker");
        assert!(!repo
            .mark_core_cleanup_pending("core-cleanup-cutover-at", "late cutover marker")
            .await
            .unwrap());
        seed_core_migration(&test_db.pool, "core-cleanup-cutover-phase", "Cutover").await;
        assert!(!repo
            .mark_core_cleanup_pending("core-cleanup-cutover-phase", "late cutover phase")
            .await
            .unwrap());
        assert!(repo.list_core_cleanup_pending(10).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn record_core_observed_post_boundary_parks_terminal_rows_and_preserves_markers() {
        let test_db = TestDb::new().await;
        let repo = MigrationRepository::new(test_db.pool.clone());
        for (id, phase) in [
            ("core-observed-needs-attention", "NeedsAttention"),
            ("core-observed-failed", "Failed"),
            ("core-observed-rolled-back", "RolledBack"),
        ] {
            seed_core_migration(&test_db.pool, id, phase).await;
            sqlx::query(
                r#"UPDATE migrations
                      SET core_cleanup_pending = 1,
                          core_cleanup_error = 'prior cleanup failure',
                          core_cancel_state = 'blocked',
                          agent_cancel_pending = 1,
                          reaper_resume_state = 'pending',
                          completed_at = '2026-01-01T00:00:00Z'
                    WHERE migration_id = ?"#,
            )
            .bind(id)
            .execute(&test_db.pool)
            .await
            .expect("seed parked terminal row");
        }
        // Pre-existing markers must never be overwritten by COALESCE.
        sqlx::query(
            r#"UPDATE migrations
                  SET send_invoked_at = '2026-01-01T00:00:01Z',
                      destination_receiver_ready_at = '2026-01-01T00:00:02Z'
                WHERE migration_id = 'core-observed-failed'"#,
        )
        .execute(&test_db.pool)
        .await
        .expect("seed existing markers");

        let reason = "MIGRATION_CUTOVER_UNKNOWN: observed post-boundary";
        assert!(repo
            .record_core_observed_post_boundary(
                "core-observed-needs-attention",
                reason,
                None,
                Some("2026-01-01T00:00:05Z"),
            )
            .await
            .unwrap());
        let row = repo
            .get("core-observed-needs-attention")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.phase, "NeedsAttention");
        assert_eq!(row.error_message.as_deref(), Some(reason));
        assert_eq!(row.completed_at.as_deref(), Some("2026-01-01T00:00:00Z"));
        assert_eq!(row.core_cancel_state, "needs_attention");
        assert_eq!(row.core_cleanup_pending, 0);
        assert_eq!(row.core_cleanup_error, None);
        assert_eq!(row.agent_cancel_pending, 0);
        assert_eq!(row.reaper_resume_state.as_deref(), Some("blocked"));
        assert_eq!(row.send_invoked_at, None);
        assert_eq!(
            row.destination_receiver_ready_at.as_deref(),
            Some("2026-01-01T00:00:05Z")
        );

        assert!(repo
            .record_core_observed_post_boundary(
                "core-observed-failed",
                reason,
                Some("2026-01-01T00:00:09Z"),
                Some("2026-01-01T00:00:10Z"),
            )
            .await
            .unwrap());
        let row = repo.get("core-observed-failed").await.unwrap().unwrap();
        assert_eq!(row.send_invoked_at.as_deref(), Some("2026-01-01T00:00:01Z"));
        assert_eq!(
            row.destination_receiver_ready_at.as_deref(),
            Some("2026-01-01T00:00:02Z")
        );

        assert!(repo
            .record_core_observed_post_boundary(
                "core-observed-rolled-back",
                reason,
                Some("2026-01-01T00:00:07Z"),
                None,
            )
            .await
            .unwrap());
        let row = repo
            .get("core-observed-rolled-back")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.phase, "NeedsAttention");
        assert_eq!(row.send_invoked_at.as_deref(), Some("2026-01-01T00:00:07Z"));
        assert_eq!(row.destination_receiver_ready_at, None);

        // A Completed row is never touched, even with a stale cleanup marker.
        seed_core_migration(&test_db.pool, "core-observed-completed", "Completed").await;
        sqlx::query(
            r#"UPDATE migrations
                  SET core_cleanup_pending = 1,
                      core_cleanup_error = 'stale',
                      core_cancel_state = 'blocked'
                WHERE migration_id = 'core-observed-completed'"#,
        )
        .execute(&test_db.pool)
        .await
        .expect("seed completed row marker");
        let completed_before = repo.get("core-observed-completed").await.unwrap().unwrap();
        assert!(!repo
            .record_core_observed_post_boundary(
                "core-observed-completed",
                reason,
                Some("2026-01-01T00:00:07Z"),
                Some("2026-01-01T00:00:08Z"),
            )
            .await
            .unwrap());
        assert_eq!(
            repo.get("core-observed-completed").await.unwrap().unwrap(),
            completed_before
        );

        // Legacy rows are lane-gated out.
        seed_migration(
            &test_db.pool,
            "legacy-observed",
            "NeedsAttention",
            "2026-01-01T00:00:00Z",
        )
        .await;
        let legacy_before = repo.get("legacy-observed").await.unwrap().unwrap();
        assert!(!repo
            .record_core_observed_post_boundary(
                "legacy-observed",
                reason,
                Some("2026-01-01T00:00:07Z"),
                None,
            )
            .await
            .unwrap());
        assert_eq!(
            repo.get("legacy-observed").await.unwrap().unwrap(),
            legacy_before
        );

        // Supplied timestamps are validated rather than recorded blindly.
        for bad in ["not-a-timestamp", "2026-01-01T00:00:00"] {
            assert!(repo
                .record_core_observed_post_boundary(
                    "core-observed-needs-attention",
                    reason,
                    Some(bad),
                    None,
                )
                .await
                .is_err());
        }
        // Empty or non-canonical error messages are refused.
        for bad_reason in [
            "",
            "observed post-boundary",
            "MIGRATION_CUTOVER_UNKNOWN",
            "MIGRATION_CUTOVER_UNKNOWN:",
        ] {
            assert!(repo
                .record_core_observed_post_boundary(
                    "core-observed-needs-attention",
                    bad_reason,
                    None,
                    None,
                )
                .await
                .is_err());
        }
        // Non-UTC RFC3339 timestamps are normalized to the schema's UTC Z
        // form instead of being stored lexicographically misordered.
        seed_core_migration(&test_db.pool, "core-observed-offset", "NeedsAttention").await;
        assert!(repo
            .record_core_observed_post_boundary(
                "core-observed-offset",
                reason,
                Some("2026-01-01T02:00:07+02:00"),
                Some("2026-01-01T05:00:05-05:00"),
            )
            .await
            .unwrap());
        let row = repo.get("core-observed-offset").await.unwrap().unwrap();
        assert_eq!(row.send_invoked_at.as_deref(), Some("2026-01-01T00:00:07Z"));
        assert_eq!(
            row.destination_receiver_ready_at.as_deref(),
            Some("2026-01-01T10:00:05Z")
        );
    }

    /// E09 migration `0085` applies to a fresh database (every `TestDb`
    /// runs the full migrator) and a row inserted without the new columns
    /// reads the legacy shape: `mode='local_precopy'`, all shared-only
    /// columns NULL, and the clock-verification flag 0.
    #[tokio::test]
    async fn migration_0085_defaults_legacy_rows_to_local_precopy() {
        let test_db = TestDb::new().await;
        let repo = MigrationRepository::new(test_db.pool.clone());

        seed_migration(
            &test_db.pool,
            "legacy-e09",
            "Pending",
            "2026-01-01T00:00:00Z",
        )
        .await;

        let row = repo.get("legacy-e09").await.unwrap().unwrap();
        assert_eq!(row.mode, "local_precopy");
        assert!(row.cutover_at.is_none());
        assert!(row.blackout_guest_ms.is_none());
        assert_eq!(row.blackout_clock_verified, 0);
        assert!(row.preflight_report_json.is_none());
        assert!(row.intent_recorded_at.is_none());

        let listed = repo.list_non_terminal().await.unwrap();
        let listed = listed
            .iter()
            .find(|row| row.migration_id == "legacy-e09")
            .expect("legacy row must be listed");
        assert_eq!(listed.mode, "local_precopy");
    }
}
