//! Shared per-resource idempotency-key handling for BFF operation rows
//! (issue #406).
//!
//! Several BFF handlers derive a per-resource idempotency key
//! (`delete-vm-<vm_id>`, `resize-vm-<vm_id>-<cpu>-<mem>`, ...) and record
//! it as a UNIQUE row in the shared `operations` table. The
//! authority-side retention model (M2.5) keeps the `vms`/
//! `vm_desired_state` rows after a delete, so a retried operation on the
//! same resource re-enters the handler and re-derives the same key.
//! Before #406, the plain `INSERT INTO operations` collided on the
//! UNIQUE constraint and the error surfaced as an unhandled
//! `BffError::Internal` → HTTP 500.
//!
//! The contract here: a key collision means the operation was already
//! recorded by a previous (accepted) request, so the retry must REPLAY
//! the recorded outcome class — the original 2xx with the recorded
//! `task_id`/`next_refresh_path` — and must NOT re-execute the
//! underlying mutation. This mirrors the controlplane store's own
//! `OperationRepository::create_or_get` (`ON CONFLICT (idempotency_key)
//! DO NOTHING` + re-select), which the raw handler SQL bypassed.
//!
//! Nothing in this module changes first-operation semantics, key
//! derivation, or retention behavior.
//!
//! Not every key collision is a replay: contract §6.1 scopes a replay to
//! the *same payload*. Callers whose request carries a precondition (the
//! volume delete's `expected_generation`) must compare it with the
//! journaled `operations.expected_generation` and refuse a changed payload
//! as `CONFLICT` instead of replaying.

use crate::BffError;

/// Highest generation already durably recorded, across every table a
/// generation can order (#664, #970).
///
/// The control plane mints wall-clock milliseconds, but a caller that
/// bumps a resource's own generation by one (the pre-#970 delete path)
/// can mint a value below an operation already accepted for a related
/// subject. `AttachVolume`/`DetachVolume` journal their generation
/// against the VM on the agent while writing only `volume_desired_state`
/// in the control plane, so a delete that only reads
/// `vm_desired_state.desired_generation` can be refused
/// `STALE_GENERATION` forever. Any handler-side mint must start from
/// this floor, which includes `operations`.
///
/// This is the single source for the query; the control-plane mutation
/// adapter uses the same constant for its `build_meta` floor.
pub const GENERATION_FLOOR_SQL: &str = r#"
    SELECT MAX(generation) FROM (
        SELECT MAX(desired_generation) AS generation FROM vm_desired_state
        UNION ALL
        SELECT MAX(desired_generation) FROM volume_desired_state
        UNION ALL
        SELECT MAX(desired_generation) FROM network_desired_state
        UNION ALL
        SELECT MAX(desired_generation) FROM node_desired_state
        UNION ALL
        SELECT MAX(desired_generation) FROM operations
    ) WHERE generation IS NOT NULL
"#;

/// Read [`GENERATION_FLOOR_SQL`] through a handler transaction.
pub async fn generation_floor(conn: &mut sqlx::SqliteConnection) -> Result<i64, BffError> {
    let floor: Option<i64> = sqlx::query_scalar(GENERATION_FLOOR_SQL)
        .fetch_one(conn)
        .await
        .map_err(|e| BffError::Internal(format!("failed to read generation floor: {e}")))?;
    Ok(floor.unwrap_or(0).max(0))
}

/// Terminal statuses that mean the recorded operation will never make
/// progress on its own (#970).
///
/// A retry that finds one of these under a per-resource idempotency key
/// must not replay it as an accepted operation: that reported success
/// for a delete that had permanently failed. `Succeeded` is terminal but
/// is a valid replay; it is deliberately excluded.
pub fn is_terminal_failure(status: &str) -> bool {
    matches!(
        status,
        "Failed" | "Rejected" | "Cancelled" | "Stale" | "Conflict"
    )
}

/// An operation row previously recorded under a per-resource
/// idempotency key.
pub struct RecordedOperation {
    pub operation_id: String,
    pub status: String,
    /// The caller-supplied precondition journaled with the operation
    /// (`operations.expected_generation`, migration `0084`). A retry is
    /// only a replay when it repeats the same precondition; callers that
    /// gate on one must compare this value. `None` means the row was
    /// recorded before the column existed.
    pub expected_generation: Option<i64>,
}

/// Look up the operation recorded under `idempotency_key`, if any.
///
/// Callers must invoke this inside the same write transaction
/// (`BEGIN IMMEDIATE`) that later performs the operation INSERT, and
/// BEFORE executing any mutation: a hit means the request is a retry of
/// an already-recorded operation and must replay the recorded outcome
/// instead of re-running the mutation. The `BEGIN IMMEDIATE`
/// serialization makes this check-then-insert pair race-free against
/// concurrent writers of the same key.
pub async fn find_recorded_operation(
    conn: &mut sqlx::SqliteConnection,
    idempotency_key: &str,
) -> Result<Option<RecordedOperation>, BffError> {
    let row: Option<(String, String, Option<i64>)> = sqlx::query_as(
        "SELECT operation_id, status, expected_generation FROM operations WHERE idempotency_key = ?",
    )
    .bind(idempotency_key)
    .fetch_optional(conn)
    .await
    .map_err(|e| {
        BffError::Internal(format!(
            "failed to look up idempotency key {}: {}",
            idempotency_key, e
        ))
    })?;
    Ok(row.map(
        |(operation_id, status, expected_generation)| RecordedOperation {
            operation_id,
            status,
            expected_generation,
        },
    ))
}

/// Fail-closed mapping for a failed operation INSERT (#406).
///
/// The replay pre-check plus `BEGIN IMMEDIATE` make an
/// idempotency-key collision at INSERT time unreachable; this guard
/// keeps the collision class from ever regressing to an opaque 500 if
/// a future call site skips the pre-check or the serialization. If the
/// INSERT failed because a row already exists under the key, surface a
/// 409 that names the idempotent-retry condition — the caller's
/// transaction rolls back, so the mutation is not re-executed either
/// way. Anything else is a genuine internal error.
/// Classify an operation-INSERT failure for the per-resource key
/// surfaces: if a row is now recorded under `idempotency_key`, surface a
/// 409 naming the idempotent-retry condition; anything else is a genuine
/// internal error (500).
///
/// Classification is by RE-SELECT heuristic, not by inspecting the
/// sqlx error's constraint: a failed INSERT plus a row found under the
/// key is treated as a collision. Under the handlers' `BEGIN IMMEDIATE`
/// tx + in-tx pre-check this arm is unreachable defense-in-depth, so
/// the heuristic's theoretical imprecision (a non-collision insert
/// failure while a row happens to exist) has no reachable impact.
pub async fn map_operation_insert_error(
    conn: &mut sqlx::SqliteConnection,
    idempotency_key: &str,
    err: sqlx::Error,
) -> BffError {
    match find_recorded_operation(conn, idempotency_key).await {
        Ok(Some(recorded)) => BffError::Conflict(format!(
            "an operation is already recorded under idempotency key {} (operation {}, status {}); \
             the retry must replay that recorded outcome",
            idempotency_key, recorded.operation_id, recorded.status
        )),
        _ => BffError::Internal(format!("failed to insert operation: {}", err)),
    }
}
