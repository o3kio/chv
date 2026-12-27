use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use axum::{extract::State, response::Json};
use serde_json::{json, Value};

use super::power_state::{
    explicit_observed_power, is_authority_state, is_live_power_state, is_running_power_state,
};
use crate::audit::{commit_adopted_mutation, AuditTicket};
use crate::auth::BearerToken;
use crate::router::AppState;
use crate::BffError;
use chv_controlplane_types::OperationStatus;

const SNAPSHOT_ERROR_CODE_MAX_BYTES: usize = 128;
const SNAPSHOT_ERROR_MESSAGE_MAX_BYTES: usize = 1024;
const SNAPSHOT_AMBIGUOUS_DISPATCH_CODE: &str = "DISPATCH_AMBIGUOUS";
const SNAPSHOT_AMBIGUOUS_DISPATCH_MESSAGE: &str =
    "snapshot dispatch outcome is ambiguous; the operation may have been accepted and artifact may exist";
const SNAPSHOT_DISPATCH_UNLINKED_CODE: &str = "DISPATCH_UNLINKED";
const SNAPSHOT_DISPATCH_UNLINKED_MESSAGE: &str =
    "snapshot dispatch has no matching SnapshotVm operation; artifact status is unproven and the row is retained as failed for cleanup";

/// Snapshot creates that are actively dispatching inside this process.
///
/// A `creating` row with `dispatch_correlation_id` is written before the
/// control-plane call, so there is a short window where no `SnapshotVm`
/// operation exists yet. Reads in the same process must not mistake that
/// in-flight row for an orphaned/rejected dispatch. CHV control-plane/BFF is
/// a single-writer process (no automatic HA/failover), so after a crash the
/// set is empty and the next read reconciles the durable row immediately.
static ACTIVE_SNAPSHOT_DISPATCHES: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

struct SnapshotDispatchGuard {
    snapshot_id: String,
}

impl SnapshotDispatchGuard {
    fn acquire(snapshot_id: &str) -> Self {
        let mut active = ACTIVE_SNAPSHOT_DISPATCHES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        active.insert(snapshot_id.to_string());
        Self {
            snapshot_id: snapshot_id.to_string(),
        }
    }
}

impl Drop for SnapshotDispatchGuard {
    fn drop(&mut self) {
        let mut active = ACTIVE_SNAPSHOT_DISPATCHES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        active.remove(&self.snapshot_id);
    }
}

fn snapshot_dispatch_is_active(snapshot_id: &str) -> bool {
    ACTIVE_SNAPSHOT_DISPATCHES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(snapshot_id)
}

#[derive(sqlx::FromRow)]
struct SnapshotRow {
    snapshot_id: String,
    vm_id: String,
    name: String,
    description: String,
    size_bytes: i64,
    includes_memory: i64,
    snapshot_path: String,
    status: String,
    created_at: String,
    operation_id: Option<String>,
    dispatch_correlation_id: Option<String>,
    error_code: Option<String>,
    error_message: Option<String>,
}

#[derive(sqlx::FromRow)]
struct SnapshotOperationRow {
    operation_id: String,
    status: String,
    operation_type: String,
    resource_kind: String,
    resource_id: Option<String>,
    error_code: Option<String>,
    error_message: Option<String>,
}

/// The bounded, idempotent lifecycle transition derived from an accepted
/// `SnapshotVm` operation row.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SnapshotLifecycleTransition {
    Unchanged,
    Ready,
    Failed {
        error_code: String,
        error_message: String,
    },
}

/// Bound and sanitize optional operation error metadata before it is copied
/// onto `vm_snapshots`. Control characters are folded to spaces and the value
/// is truncated at a UTF-8 boundary; an empty result becomes `None` so the
/// schema's non-empty CHECK constraints are never violated by whitespace.
fn sanitize_snapshot_error(raw: Option<&str>, max_bytes: usize) -> Option<String> {
    let raw = raw?;
    let mut out = String::new();
    for ch in raw.chars() {
        let ch = if ch.is_control() { ' ' } else { ch };
        if out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

async fn fetch_snapshot_row(
    pool: &sqlx::SqlitePool,
    snapshot_id: &str,
) -> Result<Option<SnapshotRow>, sqlx::Error> {
    sqlx::query_as::<_, SnapshotRow>(
        r#"
        SELECT snapshot_id, vm_id, name, description, size_bytes,
               includes_memory, snapshot_path, status, created_at,
               operation_id, dispatch_correlation_id, error_code, error_message
        FROM vm_snapshots
        WHERE snapshot_id = ?
        "#,
    )
    .bind(snapshot_id)
    .fetch_optional(pool)
    .await
}

async fn fetch_snapshot_rows_for_vm(
    pool: &sqlx::SqlitePool,
    vm_id: &str,
) -> Result<Vec<SnapshotRow>, sqlx::Error> {
    sqlx::query_as::<_, SnapshotRow>(
        r#"
        SELECT snapshot_id, vm_id, name, description, size_bytes,
               includes_memory, snapshot_path, status, created_at,
               operation_id, dispatch_correlation_id, error_code, error_message
        FROM vm_snapshots
        WHERE vm_id = ?
        ORDER BY created_at DESC
        "#,
    )
    .bind(vm_id)
    .fetch_all(pool)
    .await
}

/// Derive the truthful terminal snapshot transition from the exact linked
/// operation row. Missing rows, malformed statuses, and operations that do
/// not prove they are this VM's `SnapshotVm` operation all leave the row
/// `creating` (fail closed, never `ready`).
async fn snapshot_operation_transition(
    pool: &sqlx::SqlitePool,
    snapshot: &SnapshotRow,
) -> Result<SnapshotLifecycleTransition, sqlx::Error> {
    let Some(operation_id) = snapshot
        .operation_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return Ok(SnapshotLifecycleTransition::Unchanged);
    };
    let Some(operation) = sqlx::query_as::<_, SnapshotOperationRow>(
        r#"
        SELECT operation_id, status, operation_type, resource_kind, resource_id,
               error_code, error_message
        FROM operations
        WHERE operation_id = ?
        "#,
    )
    .bind(operation_id)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(SnapshotLifecycleTransition::Unchanged);
    };
    Ok(snapshot_transition_for_operation(
        &operation,
        &snapshot.vm_id,
    ))
}

fn snapshot_transition_for_operation(
    operation: &SnapshotOperationRow,
    vm_id: &str,
) -> SnapshotLifecycleTransition {
    if operation.operation_type != "SnapshotVm"
        || operation.resource_kind != "vm"
        || operation.resource_id.as_deref() != Some(vm_id)
    {
        return SnapshotLifecycleTransition::Unchanged;
    }
    let Ok(status) = operation.status.parse::<OperationStatus>() else {
        return SnapshotLifecycleTransition::Unchanged;
    };
    if status == OperationStatus::Succeeded {
        return SnapshotLifecycleTransition::Ready;
    }
    if !status.is_terminal() {
        return SnapshotLifecycleTransition::Unchanged;
    }
    let error_code = sanitize_snapshot_error(
        operation.error_code.as_deref(),
        SNAPSHOT_ERROR_CODE_MAX_BYTES,
    )
    .unwrap_or_else(|| status.as_str().to_ascii_uppercase());
    let error_message = sanitize_snapshot_error(
        operation.error_message.as_deref(),
        SNAPSHOT_ERROR_MESSAGE_MAX_BYTES,
    )
    .unwrap_or_else(|| format!("snapshot operation ended with status {}", status.as_str()));
    SnapshotLifecycleTransition::Failed {
        error_code,
        error_message,
    }
}

async fn apply_snapshot_lifecycle_transition(
    pool: &sqlx::SqlitePool,
    snapshot_id: &str,
    operation_id: &str,
    transition: &SnapshotLifecycleTransition,
) -> Result<(), sqlx::Error> {
    match transition {
        SnapshotLifecycleTransition::Unchanged => {}
        SnapshotLifecycleTransition::Ready => {
            sqlx::query(
                r#"
                UPDATE vm_snapshots
                SET status = 'ready', error_code = NULL, error_message = NULL
                WHERE snapshot_id = ? AND status = 'creating' AND operation_id = ?
                "#,
            )
            .bind(snapshot_id)
            .bind(operation_id)
            .execute(pool)
            .await?;
        }
        SnapshotLifecycleTransition::Failed {
            error_code,
            error_message,
        } => {
            sqlx::query(
                r#"
                UPDATE vm_snapshots
                SET status = 'failed', error_code = ?, error_message = ?
                WHERE snapshot_id = ? AND status = 'creating' AND operation_id = ?
                "#,
            )
            .bind(error_code)
            .bind(error_message)
            .bind(snapshot_id)
            .bind(operation_id)
            .execute(pool)
            .await?;
        }
    }
    Ok(())
}

async fn mark_unlinked_snapshot_dispatch_failed(
    pool: &sqlx::SqlitePool,
    snapshot: &SnapshotRow,
    correlation_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        UPDATE vm_snapshots
        SET status = 'failed', error_code = ?, error_message = ?
        WHERE snapshot_id = ? AND status = 'creating' AND operation_id IS NULL
          AND dispatch_correlation_id = ?
        "#,
    )
    .bind(SNAPSHOT_DISPATCH_UNLINKED_CODE)
    .bind(SNAPSHOT_DISPATCH_UNLINKED_MESSAGE)
    .bind(&snapshot.snapshot_id)
    .bind(correlation_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Apply a lifecycle transition to one snapshot row, guarded by the exact
/// row id, exact operation link, and `status = 'creating'`. Concurrent or
/// repeated reconciliation therefore converges idempotently and can never
/// regress a terminal `ready`/`failed` row.
///
/// New rows persist `dispatch_correlation_id = snapshot_path` atomically with
/// the initial `creating` insert. While that dispatch is still active in this
/// process reads leave the unlinked row to the request handler. The control
/// plane writes the same unique destination into `operations.correlation_id`
/// atomically with `SnapshotVm` operation creation, so an unlinked row left by
/// a crash after acceptance recovers its exact operation without guessing from
/// vm/type. A row whose durable correlation has no matching operation after its
/// in-process dispatch guard is gone (for example a crash after a control-plane
/// rejection before rollback) is failed with bounded metadata and remains
/// deletable, never ready. Duplicate/malformed/mismatched candidate operations
/// and legacy rows without a correlation stay fail-closed as `creating`.
async fn reconcile_snapshot_lifecycle(
    pool: &sqlx::SqlitePool,
    snapshot: &SnapshotRow,
) -> Result<(), sqlx::Error> {
    if snapshot.status != "creating" {
        return Ok(());
    }
    if let Some(linked_operation_id) = snapshot.operation_id.as_deref() {
        if linked_operation_id.trim().is_empty() {
            return Ok(());
        }
        let transition = snapshot_operation_transition(pool, snapshot).await?;
        apply_snapshot_lifecycle_transition(
            pool,
            &snapshot.snapshot_id,
            linked_operation_id,
            &transition,
        )
        .await?;
        return Ok(());
    }

    if snapshot_dispatch_is_active(&snapshot.snapshot_id) {
        // The request handler owns linkage/rollback while in flight. This
        // prevents a concurrent read in the same process from racing the
        // handler's post-dispatch UPDATE or misclassifying the pre-accept
        // window as an orphaned rejection.
        return Ok(());
    }

    let Some(correlation_id) = snapshot.dispatch_correlation_id.as_deref() else {
        // Legacy NULL-link row without a durable dispatch correlation: leave
        // historical rows untouched and fail closed.
        return Ok(());
    };
    if correlation_id != snapshot.snapshot_path {
        // A corrupt/mismatched marker cannot prove which operation it owns.
        return Ok(());
    }
    let mut candidates = sqlx::query_as::<_, SnapshotOperationRow>(
        r#"
        SELECT operation_id, status, operation_type, resource_kind, resource_id,
               error_code, error_message
        FROM operations
        WHERE operation_type = 'SnapshotVm' AND resource_kind = 'vm'
          AND resource_id = ? AND correlation_id = ?
        ORDER BY operation_id
        LIMIT 2
        "#,
    )
    .bind(&snapshot.vm_id)
    .bind(correlation_id)
    .fetch_all(pool)
    .await?;
    match candidates.len() {
        0 => {
            // The marker is present but no operation proves this exact
            // SnapshotVm identity. If any operation row has the same
            // correlation, the mismatch is corruption/ambiguity rather than
            // proof that the control plane rejected the dispatch: leave the
            // row creating and never ready.
            let correlation_owner = sqlx::query_scalar::<_, i64>(
                "SELECT 1 FROM operations WHERE correlation_id = ? LIMIT 1",
            )
            .bind(correlation_id)
            .fetch_optional(pool)
            .await?;
            if correlation_owner.is_some() {
                tracing::warn!(
                    snapshot_id = %snapshot.snapshot_id,
                    vm_id = %snapshot.vm_id,
                    "operation with matching correlation does not match the snapshot identity; leaving row creating"
                );
                return Ok(());
            }
            mark_unlinked_snapshot_dispatch_failed(pool, snapshot, correlation_id).await?;
        }
        1 => {
            let operation = candidates.remove(0);
            sqlx::query(
                r#"
                UPDATE vm_snapshots
                SET operation_id = ?
                WHERE snapshot_id = ? AND status = 'creating' AND operation_id IS NULL
                  AND dispatch_correlation_id = ?
                "#,
            )
            .bind(&operation.operation_id)
            .bind(&snapshot.snapshot_id)
            .bind(correlation_id)
            .execute(pool)
            .await?;
            let current = fetch_snapshot_row(pool, &snapshot.snapshot_id).await?;
            let Some(current) = current else {
                return Ok(());
            };
            if current.status != "creating"
                || current.operation_id.as_deref() != Some(operation.operation_id.as_str())
            {
                return Ok(());
            }
            let transition = snapshot_transition_for_operation(&operation, &snapshot.vm_id);
            apply_snapshot_lifecycle_transition(
                pool,
                &snapshot.snapshot_id,
                &operation.operation_id,
                &transition,
            )
            .await?;
        }
        _ => {
            tracing::warn!(
                snapshot_id = %snapshot.snapshot_id,
                vm_id = %snapshot.vm_id,
                "multiple SnapshotVm operations match one snapshot correlation; leaving row creating"
            );
        }
    }
    Ok(())
}

async fn mark_ambiguous_snapshot_row(
    pool: &sqlx::SqlitePool,
    snapshot_id: &str,
    error_code: &str,
    error_message: &str,
) -> Result<(), sqlx::Error> {
    let error_code = sanitize_snapshot_error(Some(error_code), SNAPSHOT_ERROR_CODE_MAX_BYTES)
        .unwrap_or_else(|| SNAPSHOT_AMBIGUOUS_DISPATCH_CODE.to_string());
    let error_message =
        sanitize_snapshot_error(Some(error_message), SNAPSHOT_ERROR_MESSAGE_MAX_BYTES)
            .unwrap_or_else(|| SNAPSHOT_AMBIGUOUS_DISPATCH_MESSAGE.to_string());
    sqlx::query(
        r#"
        UPDATE vm_snapshots
        SET status = 'failed', error_code = ?, error_message = ?
        WHERE snapshot_id = ? AND status = 'creating' AND operation_id IS NULL
        "#,
    )
    .bind(error_code)
    .bind(error_message)
    .bind(snapshot_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// How a failed snapshot dispatch leaves the pre-inserted `creating` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SnapshotDispatchFailure {
    /// The control plane definitively refused the request (not found, invalid
    /// request, state conflict, auth). It never accepted the mutation, so no
    /// artifact can be produced at `snapshot_path`; the row can be deleted.
    DefiniteRejection,
    /// Transport-level ambiguity (`BffError::Internal` and any unexpected
    /// error): the control plane may have accepted the dispatch before the
    /// failure surfaced (for example a timeout after accept). The agent may
    /// still materialize the artifact, so the row is kept — marked `failed` —
    /// as the only discoverable pointer to that path for cleanup.
    Ambiguous,
}

/// Resolve whether a snapshot created now includes guest memory/device state.
///
/// Authority `Failed`/`Pending` wins over stale observations; otherwise an
/// explicit observed power state wins, and without one a legacy unknown-health
/// projection stays conservative (includes memory). Paused and other live VMM
/// states include memory even though restore's running-state gate differs.
fn snapshot_includes_memory(
    runtime_status: Option<&str>,
    health_status: Option<&str>,
    observed_power_state: Option<&str>,
) -> bool {
    if is_authority_state(runtime_status) {
        return false;
    }
    match explicit_observed_power(observed_power_state) {
        Some(observed) => is_live_power_state(observed),
        None => health_status == Some("Unknown") || runtime_status.is_some_and(is_live_power_state),
    }
}

fn classify_snapshot_dispatch_failure(error: &BffError) -> SnapshotDispatchFailure {
    match error {
        BffError::NotFound(_)
        | BffError::BadRequest(_)
        | BffError::Conflict(_)
        | BffError::Unauthorized(_)
        | BffError::Forbidden(_) => SnapshotDispatchFailure::DefiniteRejection,
        _ => SnapshotDispatchFailure::Ambiguous,
    }
}

/// Apply the rollback policy to the `creating` row after dispatch failed.
///
/// A definite rejection never reached operation acceptance and deletes the
/// row. An ambiguous failure may have materialized an artifact, so the row is
/// kept as `failed` with bounded static classification and its `snapshot_path`
/// stays discoverable for cleanup.
async fn reconcile_failed_snapshot_dispatch(
    pool: &sqlx::SqlitePool,
    snapshot_id: &str,
    failure: SnapshotDispatchFailure,
) -> Result<(), sqlx::Error> {
    match failure {
        SnapshotDispatchFailure::DefiniteRejection => {
            sqlx::query(
                r#"
                DELETE FROM vm_snapshots
                WHERE snapshot_id = ? AND status = 'creating' AND operation_id IS NULL
                "#,
            )
            .bind(snapshot_id)
            .execute(pool)
            .await?;
        }
        SnapshotDispatchFailure::Ambiguous => {
            mark_ambiguous_snapshot_row(
                pool,
                snapshot_id,
                SNAPSHOT_AMBIGUOUS_DISPATCH_CODE,
                SNAPSHOT_AMBIGUOUS_DISPATCH_MESSAGE,
            )
            .await?;
        }
    }
    Ok(())
}

/// Restore is allowed only for a `ready` snapshot. `creating` (pending or
/// legacy/unlinked), `failed`, and any unrecognized status fail closed.
fn ensure_snapshot_restore_ready(snapshot: &SnapshotRow) -> Result<(), BffError> {
    if snapshot.status == "ready" {
        return Ok(());
    }
    let detail = match snapshot.status.as_str() {
        "creating" => "is still creating".to_string(),
        "failed" => match (
            snapshot.error_code.as_deref(),
            snapshot.error_message.as_deref(),
        ) {
            (Some(code), Some(message)) => format!("failed ({code}: {message})"),
            (Some(code), None) => format!("failed ({code})"),
            (None, Some(message)) => format!("failed ({message})"),
            (None, None) => "failed".to_string(),
        },
        other => format!("has unrecognized status '{other}'"),
    };
    Err(BffError::Conflict(format!(
        "snapshot {} {}; only ready snapshots can be restored",
        snapshot.snapshot_id, detail
    )))
}

/// Delete is allowed for terminal `ready` snapshots and for `failed` rows
/// (the cleanup path for ambiguous/failed attempts). A `creating` row may
/// still be written by a live SnapshotVm operation, and an unrecognized
/// status cannot be proven terminal, so both fail closed.
fn ensure_snapshot_deletable(snapshot: &SnapshotRow) -> Result<(), BffError> {
    match snapshot.status.as_str() {
        "ready" | "failed" => Ok(()),
        "creating" => Err(BffError::Conflict(format!(
            "snapshot {} is still creating; refusing delete until its operation is terminal",
            snapshot.snapshot_id
        ))),
        other => Err(BffError::Conflict(format!(
            "snapshot {} has unrecognized status '{}'; refusing delete",
            snapshot.snapshot_id, other
        ))),
    }
}

pub async fn list_vm_snapshots(
    BearerToken(claims): BearerToken,
    State(state): State<AppState>,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    let vm_id = payload
        .get("vm_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing vm_id".into()))?;

    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|e| BffError::Internal(format!("db connection: {e}")))?;
    super::vms::require_vm_owner(&mut conn, vm_id, &claims.sub, claims.role == "admin").await?;
    // Do not hold a connection across the snapshot query; a single-connection
    // pool would otherwise self-block.
    drop(conn);

    let rows = fetch_snapshot_rows_for_vm(&state.pool, vm_id)
        .await
        .map_err(|e| BffError::Internal(format!("failed to list snapshots: {}", e)))?;

    // Read-time convergence: a creating row with an exact operation link (or
    // a durable dispatch correlation whose accepted operation can be
    // recovered after a crash before the link UPDATE) becomes truthful before
    // the response is built. Missing, malformed, mismatched, or non-terminal
    // operations remain `creating`; an orphaned correlated dispatch becomes
    // `failed` with bounded metadata.
    let mut reconciled = false;
    for row in &rows {
        if row.status == "creating"
            && (row.operation_id.is_some() || row.dispatch_correlation_id.is_some())
        {
            reconcile_snapshot_lifecycle(&state.pool, row)
                .await
                .map_err(|e| {
                    BffError::Internal(format!("failed to reconcile snapshot lifecycle: {}", e))
                })?;
            reconciled = true;
        }
    }
    let rows = if reconciled {
        fetch_snapshot_rows_for_vm(&state.pool, vm_id)
            .await
            .map_err(|e| BffError::Internal(format!("failed to list snapshots: {}", e)))?
    } else {
        rows
    };

    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.snapshot_id,
                "snapshot_id": r.snapshot_id,
                "vm_id": r.vm_id,
                "name": r.name,
                "description": r.description,
                "size_bytes": r.size_bytes,
                "includes_memory": r.includes_memory != 0,
                "snapshot_path": r.snapshot_path,
                "status": r.status,
                "created_at": r.created_at,
                "operation_id": r.operation_id,
                "error_code": r.error_code,
                "error_message": r.error_message,
            })
        })
        .collect();

    Ok(Json(json!({ "items": items })))
}

pub async fn create_snapshot(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let vm_id = payload
        .get("vm_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing vm_id".into()))?
        .to_string();

    if !chv_common::validate_id(&vm_id) {
        return Err(BffError::BadRequest("invalid vm_id format".into()));
    }

    let name = payload
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing name".into()))?
        .to_string();

    let description = payload
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    // Verify the VM exists and the caller owns it
    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|e| BffError::Internal(format!("db connection: {e}")))?;
    super::vms::require_vm_owner(&mut conn, &vm_id, &claims.sub, claims.role == "admin").await?;
    // Do not hold a pool connection across the dispatch and the snapshot-row
    // writes; a single-connection pool would otherwise self-block.
    drop(conn);

    // Derive snapshot memory metadata from the VM's observed state at
    // snapshot time, never from the client payload.
    let (runtime_status, health_status, observed_power_state): (
        Option<String>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT runtime_status, health_status, observed_power_state \
         FROM vm_observed_state WHERE vm_id = ?",
    )
    .bind(&vm_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to get vm power state: {}", e)))?
    .unwrap_or((None, None, None));

    let includes_memory = snapshot_includes_memory(
        runtime_status.as_deref(),
        health_status.as_deref(),
        observed_power_state.as_deref(),
    );

    let snapshot_id = chv_common::gen_resource_id();
    ticket.set_resource(Some("snapshot"), Some(&snapshot_id));
    let snapshot_path = state
        .agent_runtime_dir
        .join("vms")
        .join(&vm_id)
        .join("snapshots")
        .join(&snapshot_id);
    let snapshot_path = snapshot_path.to_string_lossy().to_string();

    // Mark this snapshot as an in-process dispatch before its creating row
    // becomes visible so a concurrent read never confuses the short
    // pre-accept window with an orphaned/rejected dispatch. The guard is
    // memory-only and therefore disappears after a crash, allowing the next
    // read to reconcile the durable correlation immediately.
    let _active_dispatch = SnapshotDispatchGuard::acquire(&snapshot_id);

    // The BFF's tracking row and this request's audit evidence commit in
    // one transaction before dispatch (#1056). The durable
    // dispatch_correlation_id equals the unique snapshot_path and matches the
    // control plane's SnapshotVm operations.correlation_id exactly, so a
    // crash after CP accept but before the post-response link UPDATE still
    // recovers the exact operation on the next read. A definite rejection
    // below deletes the row while the middleware patches the committed
    // pending row to failed/500.
    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin snapshot create: {e}")))?;
    sqlx::query(
        r#"
        INSERT INTO vm_snapshots
            (snapshot_id, vm_id, name, description, includes_memory, snapshot_path,
             status, dispatch_correlation_id)
        VALUES (?, ?, ?, ?, ?, ?, 'creating', ?)
        "#,
    )
    .bind(&snapshot_id)
    .bind(&vm_id)
    .bind(&name)
    .bind(&description)
    .bind(includes_memory as i64)
    .bind(&snapshot_path)
    .bind(&snapshot_path)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to insert snapshot: {}", e)))?;
    commit_adopted_mutation(tx, ticket.as_ref()).await?;

    // Dispatch snapshot operation through control plane. A failed dispatch must
    // not leave a permanent `creating` zombie (nothing reaps it), but the
    // rollback differs by failure class: only a definite rejection proves the
    // control plane never accepted the mutation. On an ambiguous transport
    // failure (timeout after accept) the agent may still materialize the
    // artifact, so keep the row — marked `failed` — along with the committed
    // outbox row the middleware patches to failed/500 as the discoverable
    // pointer to `snapshot_path` for cleanup.
    let response = match state
        .mutations
        .snapshot_vm_with_audit(
            vm_id.clone(),
            snapshot_path.clone(),
            claims.sub.clone(),
            None,
        )
        .await
    {
        Ok(response) => response,
        Err(e) => {
            let failure = classify_snapshot_dispatch_failure(&e);
            if let Err(cleanup) =
                reconcile_failed_snapshot_dispatch(&state.pool, &snapshot_id, failure).await
            {
                tracing::warn!(
                    snapshot_id = %snapshot_id,
                    failure = ?failure,
                    error = %cleanup,
                    "failed to reconcile snapshot row after dispatch failure"
                );
            }
            return Err(BffError::Internal(format!(
                "failed to dispatch snapshot: {:?}",
                e
            )));
        }
    };

    // Durable exact-operation linkage. The snapshot row already exists from
    // before dispatch with its unique dispatch_correlation_id; link it to the
    // accepted operation id now with a single guarded update so future
    // reconciliations need no lookup. A concurrent read may already have
    // recovered and linked the exact same correlation after the control plane
    // committed the operation, which is success rather than a link failure.
    // A missing operation id or failed link write must not leave a silently
    // unreconcilable `creating` row: move it to `failed` with bounded static
    // metadata (the accepted artifact may still exist) and surface an error.
    let operation_id = response.task_id.trim();
    if operation_id.is_empty() {
        let warning = mark_ambiguous_snapshot_row(
            &state.pool,
            &snapshot_id,
            "MISSING_OPERATION_ID",
            "snapshot dispatch response omitted an operation id; artifact may exist and cannot be reconciled",
        )
        .await;
        if let Err(cleanup) = warning {
            tracing::warn!(
                snapshot_id = %snapshot_id,
                error = %cleanup,
                "failed to mark snapshot row after missing operation id"
            );
        }
        return Err(BffError::Internal(
            "snapshot dispatch accepted without an operation id".into(),
        ));
    }
    let linked = sqlx::query(
        "UPDATE vm_snapshots SET operation_id = ? \
         WHERE snapshot_id = ? AND status = 'creating' AND operation_id IS NULL",
    )
    .bind(operation_id)
    .bind(&snapshot_id)
    .execute(&state.pool)
    .await;
    match linked {
        Ok(result) if result.rows_affected() == 1 => {}
        Ok(result) => {
            let already_linked_to_same = match fetch_snapshot_row(&state.pool, &snapshot_id).await {
                Ok(Some(row)) => row.operation_id.as_deref() == Some(operation_id),
                Ok(None) => false,
                Err(error) => {
                    tracing::warn!(
                        snapshot_id = %snapshot_id,
                        task_id = %operation_id,
                        error = %error,
                        "failed to inspect snapshot linkage after guarded update"
                    );
                    false
                }
            };
            if already_linked_to_same {
                tracing::info!(
                    snapshot_id = %snapshot_id,
                    task_id = %operation_id,
                    "snapshot row was already linked to the accepted operation by reconciliation"
                );
            } else {
                tracing::warn!(
                    snapshot_id = %snapshot_id,
                    task_id = %operation_id,
                    rows_affected = result.rows_affected(),
                    "snapshot row was not linked to the accepted operation"
                );
                if let Err(cleanup) = mark_ambiguous_snapshot_row(
                    &state.pool,
                    &snapshot_id,
                    "OPERATION_LINK_FAILED",
                    "snapshot operation was accepted but the snapshot row could not be linked; artifact may exist",
                )
                .await
                {
                    tracing::warn!(
                        snapshot_id = %snapshot_id,
                        task_id = %operation_id,
                        error = %cleanup,
                        "failed to mark unlinked snapshot row after linkage mismatch"
                    );
                }
                return Err(BffError::Internal(format!(
                    "failed to link snapshot {} to operation {}",
                    snapshot_id, operation_id
                )));
            }
        }
        Err(error) => {
            tracing::warn!(
                snapshot_id = %snapshot_id,
                task_id = %operation_id,
                error = %error,
                "failed to persist snapshot operation linkage"
            );
            if let Err(cleanup) = mark_ambiguous_snapshot_row(
                &state.pool,
                &snapshot_id,
                "OPERATION_LINK_FAILED",
                "snapshot operation was accepted but the snapshot row could not be linked; artifact may exist",
            )
            .await
            {
                tracing::warn!(
                    snapshot_id = %snapshot_id,
                    task_id = %operation_id,
                    error = %cleanup,
                    "failed to mark unlinked snapshot row after linkage error"
                );
            }
            return Err(BffError::Internal(format!(
                "failed to persist snapshot operation linkage: {}",
                error
            )));
        }
    }

    // Evidence was committed with the row above. Keep the tracing-only
    // compatibility log; the durable row comes from the outbox.
    crate::audit::log_mutation(&claims.sub, "create_snapshot", "vm", &vm_id);

    tracing::info!(
        snapshot_id = %snapshot_id,
        vm_id = %vm_id,
        task_id = %response.task_id,
        "snapshot dispatched"
    );
    state.cache.invalidate("vms:").await;
    state.cache.invalidate("overview").await;

    Ok(Json(json!({
        "accepted": true,
        "task_id": response.task_id,
        "snapshot_id": snapshot_id,
        "vm_id": vm_id,
        "summary": format!("Snapshot '{}' creation accepted for VM {}", name, vm_id),
        "next_refresh_path": format!("/v1/tasks/{}", response.task_id),
        "warning": null,
    })))
}

/// Validate and resolve a snapshot artifact path.
///
/// The path is produced by `create_snapshot`, but treat the stored value as
/// untrusted on the way out: refuse `..` components, anything outside the VM's
/// own `snapshots/` directory, the snapshots directory itself, and any
/// symlinked ancestor from the artifact up to the agent runtime dir (including
/// `<root>/vms` and `<root>/vms/<vm_id>`). A corrupt row therefore cannot turn
/// a delete into an arbitrary filesystem removal or redirect it through a
/// symlink. For delete, a final-component symlink is allowed: removal uses
/// `symlink_metadata` + `remove_file`, which unlinks the link itself rather
/// than following it. Restore uses [`snapshot_artifact_path_for_restore`],
/// which additionally rejects a final-component symlink because the agent
/// will consume the artifact rather than unlink it.
///
/// Validation failures are about the STORED row, not the caller's request, so
/// they surface as [`BffError::Internal`] (the client asked to delete or
/// restore a real snapshot; the server's stored path is corrupt).
fn snapshot_artifact_path(
    root: &std::path::Path,
    vm_id: &str,
    snapshot_path: &str,
) -> Result<std::path::PathBuf, BffError> {
    snapshot_artifact_path_with_leaf_policy(root, vm_id, snapshot_path, true)
}

/// Restore-specific artifact path validation. Shares the delete path's lexical
/// confinement and ancestor-symlink rejection, but also rejects a symlink at
/// the final leaf so a corrupt row cannot redirect the restore consumer
/// through a link. Leaf absence is allowed: remote-agent artifacts may not be
/// locally present on the BFF host, and the agent runtime performs the full
/// artifact validation.
///
/// The stored path and VM id are also checked against the same strict shape
/// rules the Core journal accept boundary enforces (see
/// `cellhv_core_operations::validate_restore_snapshot_path` and the control
/// plane's mirrored copy). Without this, a corrupt stored row with a
/// backslash, dot segment, trailing slash, NUL, over-long value, or unsafe
/// leaf/VM id could pass the BFF when the leaf happens to be missing and then
/// be rejected later as an `InvalidArgument` (HTTP 400), even though the
/// caller did nothing wrong: this is a server-side corrupt-row error.
fn snapshot_artifact_path_for_restore(
    root: &std::path::Path,
    vm_id: &str,
    snapshot_path: &str,
) -> Result<std::path::PathBuf, BffError> {
    require_strict_safe_restore_id(vm_id, "vm_id")?;
    validate_restore_snapshot_path(snapshot_path)?;
    snapshot_artifact_path_with_leaf_policy(root, vm_id, snapshot_path, false)
}

/// Mirror of the Core/control-plane strict safe identifier predicate.
fn require_strict_safe_restore_id(value: &str, field: &str) -> Result<(), BffError> {
    if !chv_common::is_safe_id(value) {
        return Err(BffError::Internal(format!(
            "stored snapshot {field} must be a safe ASCII identifier \
             (letters, digits, '.', '_', '-'; no '..')"
        )));
    }
    Ok(())
}

/// Mirror of `validate_restore_snapshot_path` at the Core journal and
/// control-plane accept boundaries so BFF stored-row validation cannot drift.
/// Every failure describes the stored row, so it is a server-side
/// [`BffError::Internal`] rather than a caller 400.
fn validate_restore_snapshot_path(snapshot_path: &str) -> Result<(), BffError> {
    use std::path::{Component, Path};

    fn invalid(reason: &str) -> BffError {
        BffError::Internal(format!("stored snapshot artifact path {reason}"))
    }

    if snapshot_path.is_empty() {
        return Err(invalid("must not be empty"));
    }
    if snapshot_path.len() > 4096 {
        return Err(invalid("must be at most 4096 bytes"));
    }
    if snapshot_path.contains('\0') {
        return Err(invalid("must not contain NUL bytes"));
    }
    if snapshot_path.contains('\\') {
        return Err(invalid("must not contain backslash separators"));
    }
    if snapshot_path.ends_with('/') {
        return Err(invalid("must not end with a slash"));
    }
    let path = Path::new(snapshot_path);
    let absolute = path.is_absolute();
    // Reject raw dot segments and malformed separators that `Components`
    // would otherwise normalize away (for example `/a/./b` or `/a//b`).
    for (index, segment) in snapshot_path.split('/').enumerate() {
        if absolute && index == 0 && segment.is_empty() {
            continue;
        }
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(invalid(
                "must contain only non-empty non-dot path components",
            ));
        }
    }
    let mut normal_components = 0usize;
    for component in path.components() {
        match component {
            Component::Prefix(_) => {
                return Err(invalid("must not contain a path prefix"));
            }
            Component::ParentDir => {
                return Err(invalid("must not contain '..'"));
            }
            Component::CurDir => {
                return Err(invalid("must not contain '.' components"));
            }
            Component::RootDir => {
                if !absolute {
                    return Err(invalid("root component is inconsistent"));
                }
            }
            Component::Normal(part) => {
                let Some(part) = part.to_str() else {
                    return Err(invalid("must be valid UTF-8"));
                };
                if part.is_empty() || part == "." || part == ".." {
                    return Err(invalid("must contain only normal components"));
                }
                normal_components += 1;
            }
        }
    }
    if normal_components == 0 {
        return Err(invalid("must name a snapshot file"));
    }
    if !absolute && normal_components != 1 {
        return Err(invalid("relative path must be a single file name"));
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("must end in a file name"))?;
    if file_name.is_empty() || file_name == "." || file_name == ".." {
        return Err(invalid("final filename must be a safe ASCII identifier"));
    }
    require_strict_safe_restore_id(file_name, "artifact path")?;
    Ok(())
}

fn snapshot_artifact_path_with_leaf_policy(
    root: &std::path::Path,
    vm_id: &str,
    snapshot_path: &str,
    allow_leaf_symlink: bool,
) -> Result<std::path::PathBuf, BffError> {
    use std::path::Component;

    let path = std::path::PathBuf::from(snapshot_path);
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        tracing::warn!(
            snapshot_path = %snapshot_path,
            "refusing to remove snapshot artifact containing '..'"
        );
        return Err(BffError::Internal(
            "stored snapshot artifact path contains '..'".into(),
        ));
    }

    let expected_root = root.join("vms").join(vm_id).join("snapshots");
    if path == expected_root || !path.starts_with(&expected_root) {
        tracing::warn!(
            snapshot_path = %snapshot_path,
            root = %expected_root.display(),
            "refusing to remove snapshot artifact outside the VM snapshot directory"
        );
        return Err(BffError::Internal(
            "stored snapshot artifact path is outside the VM snapshot directory".into(),
        ));
    }

    // Lexical confinement is not enough: an attacker-controlled symlink at an
    // ancestor (inside the snapshots tree, or the `<vm_id>` component above it)
    // would make `remove_dir_all`/`remove_file` operate outside the intended
    // tree. Walk every ancestor up to (but not including) the trusted agent
    // runtime dir and reject symlinked components. A missing ancestor is fine
    // (the artifact cannot exist through it).
    let mut current = path.parent();
    while let Some(dir) = current {
        if dir == root || !dir.starts_with(root) {
            break;
        }
        match std::fs::symlink_metadata(dir) {
            Ok(meta) if meta.file_type().is_symlink() => {
                tracing::warn!(
                    snapshot_path = %snapshot_path,
                    symlink = %dir.display(),
                    "refusing to remove snapshot artifact through a symlinked directory"
                );
                return Err(BffError::Internal(
                    "stored snapshot artifact path traverses a symlinked directory".into(),
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(BffError::Internal(format!(
                    "failed to inspect snapshot artifact ancestor: {e}"
                )))
            }
        }
        current = dir.parent();
    }

    if !allow_leaf_symlink {
        // Normalize trailing/redundant separators before the leaf `lstat`:
        // on Unix `lstat("link/")` resolves through the symlink because the
        // trailing slash forces directory traversal.
        let leaf_path: std::path::PathBuf = path.components().collect();
        match std::fs::symlink_metadata(&leaf_path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                tracing::warn!(
                    snapshot_path = %snapshot_path,
                    "refusing to restore snapshot artifact through a final symlink"
                );
                return Err(BffError::Internal(
                    "stored snapshot artifact path is a symlink".into(),
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(BffError::Internal(format!(
                    "failed to inspect snapshot artifact: {e}"
                )));
            }
        }
    }

    Ok(path)
}

/// Remove a validated artifact path. A missing artifact is success (an earlier
/// create may have failed before materializing it). A final-component symlink
/// is unlinked, never followed.
async fn remove_snapshot_artifact_path(path: &std::path::Path) -> Result<(), BffError> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(meta) if meta.is_dir() => tokio::fs::remove_dir_all(path)
            .await
            .map_err(|e| BffError::Internal(format!("failed to remove snapshot directory: {e}"))),
        Ok(_) => tokio::fs::remove_file(path)
            .await
            .map_err(|e| BffError::Internal(format!("failed to remove snapshot file: {e}"))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(BffError::Internal(format!(
            "failed to inspect snapshot artifact: {e}"
        ))),
    }
}

/// Remove a snapshot's backing artifact before its row is deleted.
///
/// A refused/unsafe path is an error, not a silent success: the row is kept so
/// the leak is visible and retryable instead of leaving an orphan artifact
/// forever. A missing artifact remains success.
async fn remove_snapshot_artifact(
    state: &AppState,
    vm_id: &str,
    snapshot_path: &str,
) -> Result<(), BffError> {
    if snapshot_path.is_empty() {
        return Ok(());
    }
    let path = snapshot_artifact_path(&state.agent_runtime_dir, vm_id, snapshot_path)?;
    remove_snapshot_artifact_path(&path).await
}

/// Acquire the shared restore/snapshot-delete guard lock for the snapshot's
/// VM runtime directory. The runtime holds the same lock from before restore
/// pin validation/staging through durable pin creation, so the delete guard
/// check and artifact removal cannot interleave with a restore start.
async fn acquire_snapshot_delete_restore_guard(
    state: &AppState,
    vm_id: &str,
) -> Result<Option<chv_common::restore_pin::RestoreGuardLock>, BffError> {
    let runtime_dir = state.agent_runtime_dir.clone();
    let vm_id_owned = vm_id.to_string();
    let acquired = tokio::task::spawn_blocking(move || {
        chv_common::restore_pin::acquire_restore_guard_lock_if_vm_dir_exists(
            &runtime_dir,
            &vm_id_owned,
        )
    })
    .await
    .map_err(|error| {
        BffError::Internal(format!("snapshot restore guard lock task failed: {error}"))
    })?;
    acquired.map_err(|error| BffError::ClusterApi {
        status: 409,
        code: "SNAPSHOT_RESTORE_GUARD_INVALID".to_string(),
        message: format!(
            "cannot acquire the OnDemand restore guard lock for VM {vm_id}: {error}; \
             refusing snapshot delete"
        ),
    })
}

/// Refuse snapshot deletion while an active OnDemand restore pin protects the
/// snapshot backing file. Runs before any artifact/row/audit side effect and
/// fails closed on malformed/unreadable pin state.
fn ensure_snapshot_not_pinned_for_delete(
    state: &AppState,
    snapshot: &SnapshotRow,
) -> Result<(), BffError> {
    let pin = chv_common::restore_pin::read_restore_pin(&state.agent_runtime_dir, &snapshot.vm_id)
        .map_err(|error| BffError::ClusterApi {
            status: 409,
            code: "SNAPSHOT_RESTORE_GUARD_INVALID".to_string(),
            message: format!(
                "cannot verify the OnDemand restore guard for VM {}: {error}; \
                 refusing snapshot delete",
                snapshot.vm_id
            ),
        })?;
    let Some(pin) = pin else {
        return Ok(());
    };
    let protects = chv_common::restore_pin::pin_protects_snapshot(
        &pin,
        &state.agent_runtime_dir,
        &snapshot.vm_id,
        &snapshot.snapshot_path,
    )
    .map_err(|error| BffError::ClusterApi {
        status: 409,
        code: "SNAPSHOT_RESTORE_GUARD_INVALID".to_string(),
        message: format!(
            "cannot compare the OnDemand restore guard for VM {} with snapshot {}: {error}; \
             refusing snapshot delete",
            snapshot.vm_id, snapshot.snapshot_id
        ),
    })?;
    if protects {
        return Err(BffError::ClusterApi {
            status: 409,
            code: "SNAPSHOT_IN_USE_BY_ONDEMAND_RESTORE".to_string(),
            message: format!(
                "snapshot {} is backing an active OnDemand restore of VM {}; \
                 stop or delete the VM before deleting this snapshot",
                snapshot.snapshot_id, snapshot.vm_id
            ),
        });
    }
    Ok(())
}

pub async fn delete_snapshot(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let snapshot_id = payload
        .get("snapshot_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing snapshot_id".into()))?
        .to_string();
    ticket.set_resource(Some("snapshot"), Some(&snapshot_id));

    // Fetch the snapshot to get its vm_id and verify it exists before deleting
    let snapshot = fetch_snapshot_row(&state.pool, &snapshot_id)
        .await
        .map_err(|e| BffError::Internal(format!("failed to look up snapshot: {}", e)))?
        .ok_or_else(|| BffError::NotFound(format!("snapshot {} not found", snapshot_id)))?;

    // Verify the user owns the VM this snapshot belongs to
    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|e| BffError::Internal(format!("db connection: {e}")))?;
    super::vms::require_vm_owner(
        &mut conn,
        &snapshot.vm_id,
        &claims.sub,
        claims.role == "admin",
    )
    .await?;
    drop(conn);

    // Converge a linked `creating` row before checking terminal status.
    reconcile_snapshot_lifecycle(&state.pool, &snapshot)
        .await
        .map_err(|e| {
            BffError::Internal(format!("failed to reconcile snapshot lifecycle: {}", e))
        })?;
    let snapshot = fetch_snapshot_row(&state.pool, &snapshot_id)
        .await
        .map_err(|e| BffError::Internal(format!("failed to look up snapshot: {}", e)))?
        .ok_or_else(|| BffError::NotFound(format!("snapshot {} not found", snapshot_id)))?;
    ensure_snapshot_deletable(&snapshot)?;

    // Serialize the guard check and artifact removal with runtime restore
    // pin acquisition/staging via the shared cross-process lock. The lock is
    // held across both steps so a restore cannot stage/write a pin after the
    // check but before the canonical artifact is unlinked.
    let restore_guard = acquire_snapshot_delete_restore_guard(&state, &snapshot.vm_id).await?;

    // Fail closed before any destructive side effect when an active OnDemand
    // restore depends on this snapshot backing file.
    ensure_snapshot_not_pinned_for_delete(&state, &snapshot)?;

    // Remove the backing artifact before the row that points at it. If the
    // removal fails, keep the row so a retry is possible; deleting the row
    // first would orphan the artifact with no way to find it again.
    remove_snapshot_artifact(&state, &snapshot.vm_id, &snapshot.snapshot_path).await?;
    drop(restore_guard);

    crate::audit::log_mutation(&claims.sub, "delete_snapshot", "snapshot", &snapshot_id);

    // #706: the row delete and its audit evidence share one commit. The
    // artifact removal above is external work that precedes the transaction;
    // a crash between them leaves the row (and its pointer) intact, which is
    // the retryable shape this handler already had.
    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin snapshot delete: {}", e)))?;
    sqlx::query("DELETE FROM vm_snapshots WHERE snapshot_id = ?")
        .bind(&snapshot_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("failed to delete snapshot: {}", e)))?;
    commit_adopted_mutation(tx, ticket.as_ref()).await?;
    state.cache.invalidate("vms:").await;
    state.cache.invalidate("overview").await;

    Ok(Json(json!({
        "accepted": true,
        "snapshot_id": snapshot_id,
        "summary": format!("Snapshot {} deleted", snapshot_id),
    })))
}

/// Parse the optional caller-observed VM desired generation for restore.
///
/// Absence and explicit JSON null mean "not supplied" (`None`, legacy
/// compatible). Any other value must be a JSON unsigned integer that fits the
/// durable signed 64-bit journal column; malformed or unrepresentable values
/// are caller errors rejected before any lookup or dispatch.
fn parse_expected_generation(payload: &Value) -> Result<Option<u64>, BffError> {
    let value = match payload.get("expected_generation") {
        None | Some(Value::Null) => return Ok(None),
        Some(value) => value.as_u64().ok_or_else(|| {
            BffError::BadRequest(
                "expected_generation must be an unsigned integer when supplied".into(),
            )
        })?,
    };
    if i64::try_from(value).is_err() {
        return Err(BffError::BadRequest(format!(
            "expected_generation {value} must fit in a signed 64-bit integer"
        )));
    }
    Ok(Some(value))
}

/// Parse optional CH v53 restore overrides from the BFF restore payload.
///
/// Absent/null fields mean "omitted" and preserve the pre-#1259 defaults.
/// Explicit values are validated before any lookup, authorization, audit, or
/// dispatch side effect.
fn parse_restore_options(
    payload: &Value,
) -> Result<chv_common::restore_options::RestoreOptions, BffError> {
    let prefault = match payload.get("prefault") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => {
            return Err(BffError::BadRequest(
                "prefault must be a JSON boolean when supplied".into(),
            ))
        }
    };
    let memory_restore_mode = match payload.get("memory_restore_mode") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => {
            let mode = chv_common::restore_options::MemoryRestoreMode::parse(raw.trim())
                .ok_or_else(|| {
                    BffError::BadRequest("memory_restore_mode must be 'Copy' or 'OnDemand'".into())
                })?;
            Some(mode)
        }
        Some(_) => {
            return Err(BffError::BadRequest(
                "memory_restore_mode must be a string ('Copy' or 'OnDemand') when supplied".into(),
            ))
        }
    };
    let options = chv_common::restore_options::RestoreOptions {
        prefault,
        memory_restore_mode,
    };
    options
        .validate()
        .map_err(|error| BffError::BadRequest(format!("invalid restore options: {error}")))?;
    Ok(options)
}

pub async fn restore_snapshot(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let snapshot_id = payload
        .get("snapshot_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing snapshot_id".into()))?
        .to_string();
    ticket.set_resource(Some("snapshot"), Some(&snapshot_id));
    let expected_generation = parse_expected_generation(&payload)?;
    let restore_options = parse_restore_options(&payload)?;

    let row = fetch_snapshot_row(&state.pool, &snapshot_id)
        .await
        .map_err(|e| BffError::Internal(format!("failed to look up snapshot: {}", e)))?;

    let snapshot =
        row.ok_or_else(|| BffError::NotFound(format!("snapshot {} not found", snapshot_id)))?;

    // Verify the caller owns the VM this snapshot belongs to
    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|e| BffError::Internal(format!("db connection: {e}")))?;
    super::vms::require_vm_owner(
        &mut conn,
        &snapshot.vm_id,
        &claims.sub,
        claims.role == "admin",
    )
    .await?;
    drop(conn);

    // Converge a linked `creating` row before admitting restore; only a
    // `ready` snapshot may be restored and every other state fails closed.
    reconcile_snapshot_lifecycle(&state.pool, &snapshot)
        .await
        .map_err(|e| {
            BffError::Internal(format!("failed to reconcile snapshot lifecycle: {}", e))
        })?;
    let snapshot = fetch_snapshot_row(&state.pool, &snapshot_id)
        .await
        .map_err(|e| BffError::Internal(format!("failed to look up snapshot: {}", e)))?
        .ok_or_else(|| BffError::NotFound(format!("snapshot {} not found", snapshot_id)))?;
    ensure_snapshot_restore_ready(&snapshot)?;

    // Validate the stored artifact path before dispatch. The agent runtime
    // performs full availability/artifact validation; this BFF check rejects
    // corrupt rows (lexical escape, symlinked ancestors, or a final symlink)
    // without requiring the artifact to be locally present.
    snapshot_artifact_path_for_restore(
        &state.agent_runtime_dir,
        &snapshot.vm_id,
        &snapshot.snapshot_path,
    )?;

    // Check VM power state — must be stopped before restoring a snapshot
    let (runtime_status, health_status, observed_power_state): (
        Option<String>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT runtime_status, health_status, observed_power_state \
         FROM vm_observed_state WHERE vm_id = ?",
    )
    .bind(&snapshot.vm_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to get vm power state: {}", e)))?
    .unwrap_or((None, None, None));

    // Authority Failed/Pending is not a confirmed stopped observation: fail
    // closed even when a stale explicit observed power says Stopped.
    if is_authority_state(runtime_status.as_deref()) {
        return Err(BffError::BadRequest(format!(
            "VM power state is authoritative {} (not confirmed stopped); restore refused",
            runtime_status.as_deref().unwrap_or("Unknown")
        )));
    }

    let explicit_observed = explicit_observed_power(observed_power_state.as_deref());
    // Fail closed when no explicit observation exists and the legacy signal
    // is an unknown-health projection: a restore must never proceed on an
    // unverified power state (a desired-Stopped fragment while the guest
    // genuinely runs would otherwise pass).
    if explicit_observed.is_none() && health_status.as_deref() == Some("Unknown") {
        return Err(BffError::BadRequest(
            "VM observed power state is unknown (core-managed); verify the VM is stopped before restoring a snapshot".into(),
        ));
    }

    let is_running = match explicit_observed {
        Some(observed) => is_running_power_state(observed),
        None => runtime_status
            .as_deref()
            .is_some_and(is_running_power_state),
    };

    if is_running {
        return Err(BffError::BadRequest(
            "VM must be stopped before restoring a snapshot".into(),
        ));
    }

    crate::audit::log_mutation(&claims.sub, "restore_snapshot", "snapshot", &snapshot_id);

    // Dispatch restore operation through control plane
    let response = state
        .mutations
        .restore_snapshot_with_options_and_audit(
            snapshot.vm_id.clone(),
            snapshot.snapshot_path.clone(),
            expected_generation,
            restore_options,
            claims.sub.clone(),
            ticket.as_ref(),
        )
        .await?;

    tracing::info!(
        snapshot_id = %snapshot_id,
        vm_id = %snapshot.vm_id,
        task_id = %response.task_id,
        restore_options = %restore_options.canonical_token(),
        "restore dispatched"
    );
    state.cache.invalidate("vms:").await;
    state.cache.invalidate("overview").await;

    let mut body = json!({
        "accepted": true,
        "task_id": response.task_id,
        "snapshot_id": snapshot_id,
        "vm_id": snapshot.vm_id,
        "summary": format!("Snapshot restore accepted for VM {}", snapshot.vm_id),
        "next_refresh_path": format!("/v1/tasks/{}", response.task_id),
    });
    if restore_options.memory_restore_mode
        == Some(chv_common::restore_options::MemoryRestoreMode::OnDemand)
    {
        body["warning"] = json!(format!(
            "OnDemand restore: keep snapshot {} until VM {} is stopped or deleted; \
             deleting this snapshot is refused while the restore is active",
            snapshot_id, snapshot.vm_id
        ));
    }
    Ok(Json(body))
}

#[cfg(test)]
mod tests {
    use super::{
        classify_snapshot_dispatch_failure, ensure_snapshot_deletable,
        ensure_snapshot_restore_ready, fetch_snapshot_row, fetch_snapshot_rows_for_vm,
        parse_expected_generation, reconcile_failed_snapshot_dispatch,
        reconcile_snapshot_lifecycle, remove_snapshot_artifact_path, sanitize_snapshot_error,
        snapshot_artifact_path, snapshot_artifact_path_for_restore, snapshot_includes_memory,
        SnapshotDispatchFailure, SnapshotDispatchGuard, SNAPSHOT_DISPATCH_UNLINKED_CODE,
        SNAPSHOT_DISPATCH_UNLINKED_MESSAGE, SNAPSHOT_ERROR_CODE_MAX_BYTES,
        SNAPSHOT_ERROR_MESSAGE_MAX_BYTES,
    };
    use crate::BffError;
    use serde_json::json;
    use std::path::Path;

    fn snapshots_root(root: &Path, vm_id: &str) -> std::path::PathBuf {
        root.join("vms").join(vm_id).join("snapshots")
    }

    fn assert_internal(result: Result<std::path::PathBuf, BffError>, context: &str) {
        match result {
            Err(BffError::Internal(_)) => {}
            other => panic!("{context} must be a server-side corrupt-row error, got {other:?}"),
        }
    }

    #[test]
    fn artifact_path_rejects_parent_dir_components() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let err = snapshot_artifact_path(root, "vm-1", "vms/vm-1/snapshots/../../escape")
            .expect_err("'..' must be rejected");
        assert!(
            format!("{err:?}").contains(".."),
            "unexpected error: {err:?}"
        );
        assert!(
            matches!(err, BffError::Internal(_)),
            "a corrupt stored path is a server error, not a client 400: {err:?}"
        );
    }

    #[test]
    fn artifact_path_rejects_paths_outside_the_vm_snapshot_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        let other_vm = snapshots_root(root, "vm-2").join("snap-1");
        assert_internal(
            snapshot_artifact_path(root, "vm-1", &other_vm.to_string_lossy()),
            "another VM's snapshot tree",
        );

        let outside = root.join("elsewhere").join("snap-1");
        assert_internal(
            snapshot_artifact_path(root, "vm-1", &outside.to_string_lossy()),
            "a path outside the runtime dir",
        );

        let tree_root = snapshots_root(root, "vm-1");
        assert_internal(
            snapshot_artifact_path(root, "vm-1", &tree_root.to_string_lossy()),
            "the snapshots directory itself",
        );

        assert_internal(
            snapshot_artifact_path(root, "vm-1", "relative/snap-1"),
            "a relative path",
        );
    }

    #[test]
    fn artifact_path_accepts_a_valid_snapshot_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let valid = snapshots_root(root, "vm-1").join("snap-1");
        assert_eq!(
            snapshot_artifact_path(root, "vm-1", &valid.to_string_lossy()).unwrap(),
            valid
        );
    }

    #[test]
    fn artifact_path_rejects_a_symlinked_intermediate_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let inside_elsewhere = root.join("outside-target");
        std::fs::create_dir_all(&inside_elsewhere).unwrap();

        let snapshots = snapshots_root(root, "vm-1");
        std::fs::create_dir_all(&snapshots).unwrap();
        let link = snapshots.join("linked-dir");
        std::os::unix::fs::symlink(&inside_elsewhere, &link).unwrap();

        let through_link = link.join("snap-1");
        let err = snapshot_artifact_path(root, "vm-1", &through_link.to_string_lossy())
            .expect_err("a symlinked intermediate directory must be rejected");
        assert!(
            format!("{err:?}").contains("symlink"),
            "unexpected error: {err:?}"
        );
        assert!(
            matches!(err, BffError::Internal(_)),
            "a symlinked stored path is a server error, not a client 400: {err:?}"
        );
    }

    /// A symlink ABOVE the snapshots directory (`<root>/vms/<vm_id>`) is just
    /// as dangerous as one inside it: `remove_dir_all` on the artifact would
    /// operate through the link. The walk must cover the whole ancestor chain
    /// up to the agent runtime dir, not stop at `<root>/vms/<vm_id>/snapshots`.
    #[test]
    fn artifact_path_rejects_a_symlinked_vm_id_ancestor() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("vms")).unwrap();

        // `<root>/vms/vm-1` is a symlink to an attacker-controlled directory
        // containing a real `snapshots/` subtree.
        let outside_vm = root.join("outside-vm");
        std::fs::create_dir_all(outside_vm.join("snapshots")).unwrap();
        std::os::unix::fs::symlink(&outside_vm, root.join("vms").join("vm-1")).unwrap();

        let through_vm_link = snapshots_root(root, "vm-1").join("snap-1");
        let err = snapshot_artifact_path(root, "vm-1", &through_vm_link.to_string_lossy())
            .expect_err("a symlinked <vm_id> ancestor must be rejected");
        assert!(
            format!("{err:?}").contains("symlink"),
            "unexpected error: {err:?}"
        );
        assert!(
            matches!(err, BffError::Internal(_)),
            "a symlinked stored path is a server error, not a client 400: {err:?}"
        );
    }

    #[tokio::test]
    async fn removes_a_file_artifact() {
        let tmp = tempfile::tempdir().unwrap();
        let snapshots = snapshots_root(tmp.path(), "vm-1");
        std::fs::create_dir_all(&snapshots).unwrap();
        let file = snapshots.join("snap-1");
        std::fs::write(&file, b"data").unwrap();

        remove_snapshot_artifact_path(&file).await.unwrap();
        assert!(!file.exists());
    }

    #[tokio::test]
    async fn removes_a_directory_artifact() {
        let tmp = tempfile::tempdir().unwrap();
        let snapshots = snapshots_root(tmp.path(), "vm-1");
        let dir = snapshots.join("snap-1");
        std::fs::create_dir_all(dir.join("nested")).unwrap();
        std::fs::write(dir.join("nested").join("state"), b"data").unwrap();

        remove_snapshot_artifact_path(&dir).await.unwrap();
        assert!(!dir.exists());
    }

    #[tokio::test]
    async fn missing_artifact_is_success() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = snapshots_root(tmp.path(), "vm-1").join("never-created");
        remove_snapshot_artifact_path(&missing).await.unwrap();
    }

    #[tokio::test]
    async fn final_component_symlink_is_unlinked_not_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let snapshots = snapshots_root(tmp.path(), "vm-1");
        std::fs::create_dir_all(&snapshots).unwrap();

        let target = tmp.path().join("target-file");
        std::fs::write(&target, b"must survive").unwrap();
        let link = snapshots.join("snap-link");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let validated = snapshot_artifact_path(tmp.path(), "vm-1", &link.to_string_lossy())
            .expect("a final-component symlink is allowed");
        remove_snapshot_artifact_path(&validated).await.unwrap();

        assert!(
            std::fs::symlink_metadata(&link).is_err(),
            "the symlink itself must be removed"
        );
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"must survive",
            "removal must not follow the final symlink"
        );
    }

    #[test]
    fn restore_artifact_path_rejects_leaf_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let snapshots = snapshots_root(root, "vm-1");
        std::fs::create_dir_all(&snapshots).unwrap();

        let target_file = root.join("target-file");
        std::fs::write(&target_file, b"data").unwrap();
        let file_link = snapshots.join("snap-file-link");
        std::os::unix::fs::symlink(&target_file, &file_link).unwrap();

        let target_dir = root.join("target-dir");
        std::fs::create_dir_all(&target_dir).unwrap();
        let dir_link = snapshots.join("snap-dir-link");
        std::os::unix::fs::symlink(&target_dir, &dir_link).unwrap();

        for candidate in [
            file_link.to_string_lossy().into_owned(),
            dir_link.to_string_lossy().into_owned(),
        ] {
            let err = snapshot_artifact_path_for_restore(root, "vm-1", &candidate)
                .expect_err("restore must reject a final-component symlink");
            assert!(
                format!("{err:?}").contains("symlink"),
                "unexpected error: {err:?}"
            );
            assert!(
                matches!(err, BffError::Internal(_)),
                "a corrupt stored path is a server error, not a client 400: {err:?}"
            );
            assert!(
                snapshot_artifact_path(root, "vm-1", &candidate).is_ok(),
                "delete retains its final-symlink allowance"
            );
        }

        let dir_link_trailing = format!("{}/", dir_link.to_string_lossy());
        assert_internal(
            snapshot_artifact_path_for_restore(root, "vm-1", &dir_link_trailing),
            "restore trailing-slash stored path",
        );
        assert!(
            snapshot_artifact_path(root, "vm-1", &dir_link_trailing).is_ok(),
            "delete retains its historical trailing-slash allowance"
        );
    }

    #[test]
    fn restore_artifact_path_rejects_unsafe_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        let traversal = snapshots_root(root, "vm-1").join("../../escape");
        assert_internal(
            snapshot_artifact_path_for_restore(root, "vm-1", &traversal.to_string_lossy()),
            "restore path traversal",
        );

        let other_vm = snapshots_root(root, "vm-2").join("snap-1");
        assert_internal(
            snapshot_artifact_path_for_restore(root, "vm-1", &other_vm.to_string_lossy()),
            "restore path in another VM's snapshot tree",
        );

        let outside = root.join("elsewhere").join("snap-1");
        assert_internal(
            snapshot_artifact_path_for_restore(root, "vm-1", &outside.to_string_lossy()),
            "restore path outside the runtime dir",
        );

        let tree_root = snapshots_root(root, "vm-1");
        assert_internal(
            snapshot_artifact_path_for_restore(root, "vm-1", &tree_root.to_string_lossy()),
            "restore path at the snapshots directory itself",
        );

        assert_internal(
            snapshot_artifact_path_for_restore(root, "vm-1", "relative/snap-1"),
            "restore relative path",
        );

        let inside_elsewhere = root.join("outside-target");
        std::fs::create_dir_all(&inside_elsewhere).unwrap();
        let snapshots = snapshots_root(root, "vm-1");
        std::fs::create_dir_all(&snapshots).unwrap();
        let link = snapshots.join("linked-dir");
        std::os::unix::fs::symlink(&inside_elsewhere, &link).unwrap();
        let through_link = link.join("snap-1");
        assert_internal(
            snapshot_artifact_path_for_restore(root, "vm-1", &through_link.to_string_lossy()),
            "restore path through a symlinked ancestor",
        );
    }

    /// Core/control-plane parity: the stored restore path and VM id must pass
    /// the strict structural rules even when the leaf is absent. These are
    /// corrupt stored-row errors (`Internal`), not caller 400s.
    #[test]
    fn restore_artifact_path_rejects_malformed_stored_shapes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let snapshots = snapshots_root(root, "vm-1");
        let valid = snapshots.join("snap-1");

        let backslash = format!("{}\\snap-1", snapshots.to_string_lossy());
        let trailing_slash = format!("{}/", valid.to_string_lossy());
        let dot_segment = format!("{}/./snap-1", snapshots.to_string_lossy());
        let double_slash = format!("{}//snap-1", snapshots.to_string_lossy());
        let dotdot_leaf = snapshots.join("bad..leaf");
        let nul = format!("{}/snap\0-1", snapshots.to_string_lossy());
        let too_long = format!("{}/{}", snapshots.to_string_lossy(), "a".repeat(4097));

        for (label, candidate) in [
            ("backslash separator", backslash),
            ("trailing slash", trailing_slash),
            ("dot segment", dot_segment),
            ("double slash", double_slash),
            (
                "unsafe leaf identifier",
                dotdot_leaf.to_string_lossy().into_owned(),
            ),
            ("NUL byte", nul),
            ("over 4096 bytes", too_long),
        ] {
            assert_internal(
                snapshot_artifact_path_for_restore(root, "vm-1", &candidate),
                label,
            );
        }

        for (label, unsafe_vm_id) in [
            ("empty vm id", ""),
            ("vm id traversal", "../vm-1"),
            ("vm id separator", "vm/1"),
            ("vm id dotdot", "vm..1"),
        ] {
            assert_internal(
                snapshot_artifact_path_for_restore(root, unsafe_vm_id, &valid.to_string_lossy()),
                label,
            );
        }
    }

    #[test]
    fn restore_artifact_path_accepts_absent_or_regular_leaf() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let snapshots = snapshots_root(root, "vm-1");
        std::fs::create_dir_all(&snapshots).unwrap();

        let missing = snapshots.join("never-created");
        assert_eq!(
            snapshot_artifact_path_for_restore(root, "vm-1", &missing.to_string_lossy()).unwrap(),
            missing,
            "a missing leaf is allowed for remote-agent paths"
        );

        let file = snapshots.join("snap-file");
        std::fs::write(&file, b"data").unwrap();
        assert_eq!(
            snapshot_artifact_path_for_restore(root, "vm-1", &file.to_string_lossy()).unwrap(),
            file
        );

        let dir = snapshots.join("snap-dir");
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(
            snapshot_artifact_path_for_restore(root, "vm-1", &dir.to_string_lossy()).unwrap(),
            dir
        );
    }

    #[test]
    fn expected_generation_is_optional_for_legacy_callers() {
        for (payload, expected) in [
            (json!({}), None),
            (json!({ "expected_generation": null }), None),
            (json!({ "expected_generation": 0 }), Some(0)),
            (json!({ "expected_generation": 1 }), Some(1)),
            (
                json!({ "expected_generation": i64::MAX }),
                Some(i64::MAX as u64),
            ),
        ] {
            assert_eq!(
                parse_expected_generation(&payload).unwrap(),
                expected,
                "payload {payload}"
            );
        }
    }

    #[test]
    fn expected_generation_rejects_malformed_values() {
        for malformed in [
            json!("7"),
            json!(-1),
            json!(1.5),
            json!(true),
            json!({}),
            json!([]),
            serde_json::from_str::<serde_json::Value>("18446744073709551616").unwrap(),
        ] {
            let payload = json!({ "expected_generation": malformed });
            let err = parse_expected_generation(&payload)
                .expect_err("malformed expected_generation must be a caller error");
            match err {
                BffError::BadRequest(message) => assert!(
                    message.contains("expected_generation") && message.contains("unsigned integer"),
                    "unexpected message: {message}"
                ),
                other => panic!("expected BadRequest, got {other:?}"),
            }
        }
    }

    #[test]
    fn expected_generation_rejects_values_that_do_not_fit_i64() {
        for too_large in [i64::MAX as u64 + 1, u64::MAX] {
            let payload = json!({ "expected_generation": too_large });
            let err = parse_expected_generation(&payload)
                .expect_err("values beyond i64 must be rejected before dispatch");
            match err {
                BffError::BadRequest(message) => assert!(
                    message.contains("signed 64-bit"),
                    "unexpected message: {message}"
                ),
                other => panic!("expected BadRequest, got {other:?}"),
            }
        }
    }

    #[test]
    fn snapshot_includes_memory_tracks_live_observed_state_and_precedence() {
        // Live observed states (including paused) include memory.
        for (runtime, health, observed) in [
            (Some("Running"), Some("Healthy"), None),
            (Some("Paused"), Some("Healthy"), None),
            (Some("Stopped"), Some("Healthy"), Some("Paused")),
            (Some("Stopped"), Some("Healthy"), Some("Running")),
            (Some("Stopped"), Some("Healthy"), Some("Starting")),
            (Some("Stopped"), Some("Healthy"), Some("Resuming")),
            // Legacy unknown-health projection stays conservative.
            (Some("Stopped"), Some("Unknown"), None),
            (None, Some("Unknown"), None),
        ] {
            assert!(
                snapshot_includes_memory(runtime, health, observed),
                "{runtime:?}/{health:?}/{observed:?} must include memory"
            );
        }

        // Stopped observations and authority Failed/Pending exclude memory
        // even when a stale explicit observation claims a live state.
        for (runtime, health, observed) in [
            (Some("Stopped"), Some("Healthy"), Some("Stopped")),
            (Some("Stopped"), Some("Healthy"), None),
            (Some("Failed"), Some("Healthy"), Some("Running")),
            (Some("Pending"), Some("Healthy"), Some("Paused")),
            (Some("Failed"), Some("Unknown"), None),
            (Some("Pending"), Some("Unknown"), None),
        ] {
            assert!(
                !snapshot_includes_memory(runtime, health, observed),
                "{runtime:?}/{health:?}/{observed:?} must not include memory"
            );
        }
    }

    #[test]
    fn dispatch_failure_classification_splits_rejection_from_ambiguity() {
        for error in [
            BffError::NotFound("snapshot target missing".into()),
            BffError::BadRequest("invalid request".into()),
            BffError::Conflict("state conflict".into()),
            BffError::Unauthorized("no token".into()),
            BffError::Forbidden("wrong role".into()),
        ] {
            assert_eq!(
                classify_snapshot_dispatch_failure(&error),
                SnapshotDispatchFailure::DefiniteRejection,
                "{error:?} must delete the creating row: the mutation never happened"
            );
        }

        for error in [
            BffError::Internal("dispatch timeout after accept".into()),
            BffError::TooManyRequests("retry later".into()),
        ] {
            assert_eq!(
                classify_snapshot_dispatch_failure(&error),
                SnapshotDispatchFailure::Ambiguous,
                "{error:?} must keep the row: the artifact may have materialized"
            );
        }
    }

    async fn migrated_pool() -> sqlx::SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("connect in-memory sqlite");
        chv_controlplane_store::run_migrations(&pool, None)
            .await
            .expect("run migrations");
        pool
    }

    async fn seed_creating_snapshot(pool: &sqlx::SqlitePool, snapshot_id: &str) {
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-1', 'vm 1')")
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO vm_snapshots \
                 (snapshot_id, vm_id, name, includes_memory, snapshot_path, status) \
             VALUES (?, 'vm-1', 'snap', 0, ?, 'creating')",
        )
        .bind(snapshot_id)
        .bind(format!("/var/lib/chv/vms/vm-1/snapshots/{snapshot_id}"))
        .execute(pool)
        .await
        .unwrap();
    }

    /// A definite rejection means the control plane never accepted the
    /// mutation, so no artifact exists and the zombie `creating` row must go.
    #[tokio::test]
    async fn definite_rejection_removes_the_creating_row() {
        let pool = migrated_pool().await;
        seed_creating_snapshot(&pool, "snap-definite").await;

        reconcile_failed_snapshot_dispatch(
            &pool,
            "snap-definite",
            SnapshotDispatchFailure::DefiniteRejection,
        )
        .await
        .unwrap();

        let count: (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM vm_snapshots WHERE snapshot_id = 'snap-definite'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count.0, 0, "a definite rejection must delete the row");
    }

    /// An ambiguous (transport) failure may have been accepted by the control
    /// plane; the row is kept as `failed` so its `snapshot_path` stays
    /// discoverable for cleanup, but it is no longer an in-flight zombie.
    #[tokio::test]
    async fn ambiguous_dispatch_failure_keeps_the_row_as_failed() {
        let pool = migrated_pool().await;
        seed_creating_snapshot(&pool, "snap-ambiguous").await;

        reconcile_failed_snapshot_dispatch(
            &pool,
            "snap-ambiguous",
            SnapshotDispatchFailure::Ambiguous,
        )
        .await
        .unwrap();

        let (status, path): (String, String) = sqlx::query_as(
            "SELECT status, snapshot_path FROM vm_snapshots WHERE snapshot_id = 'snap-ambiguous'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            status, "failed",
            "an ambiguous failure must stop the row looking in-flight"
        );
        assert_eq!(
            path, "/var/lib/chv/vms/vm-1/snapshots/snap-ambiguous",
            "the artifact path must survive for discovery/cleanup"
        );
        let (error_code, error_message): (Option<String>, Option<String>) = sqlx::query_as(
            "SELECT error_code, error_message FROM vm_snapshots WHERE snapshot_id = 'snap-ambiguous'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(error_code.as_deref(), Some("DISPATCH_AMBIGUOUS"));
        assert!(
            error_message
                .as_deref()
                .is_some_and(|message| message.contains("ambiguous")),
            "ambiguous dispatch must carry bounded classification metadata"
        );
    }

    async fn seed_vm(pool: &sqlx::SqlitePool, vm_id: &str) {
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
            .bind(vm_id)
            .bind(vm_id)
            .execute(pool)
            .await
            .unwrap();
    }

    async fn seed_snapshot_row(
        pool: &sqlx::SqlitePool,
        snapshot_id: &str,
        vm_id: &str,
        status: &str,
        operation_id: Option<&str>,
    ) {
        sqlx::query(
            "INSERT INTO vm_snapshots \
                 (snapshot_id, vm_id, name, includes_memory, snapshot_path, status, operation_id) \
             VALUES (?, ?, 'snap', 0, ?, ?, ?)",
        )
        .bind(snapshot_id)
        .bind(vm_id)
        .bind(format!("/var/lib/chv/vms/{vm_id}/snapshots/{snapshot_id}"))
        .bind(status)
        .bind(operation_id)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn seed_correlated_snapshot_row(
        pool: &sqlx::SqlitePool,
        snapshot_id: &str,
        vm_id: &str,
        dispatch_correlation_id: Option<&str>,
    ) {
        sqlx::query(
            "INSERT INTO vm_snapshots \
                 (snapshot_id, vm_id, name, includes_memory, snapshot_path, status, \
                  dispatch_correlation_id) \
             VALUES (?, ?, 'snap', 0, ?, 'creating', ?)",
        )
        .bind(snapshot_id)
        .bind(vm_id)
        .bind(format!("/var/lib/chv/vms/{vm_id}/snapshots/{snapshot_id}"))
        .bind(dispatch_correlation_id)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn correlate_operation(
        pool: &sqlx::SqlitePool,
        operation_id: &str,
        correlation_id: &str,
    ) {
        sqlx::query("UPDATE operations SET correlation_id = ? WHERE operation_id = ?")
            .bind(correlation_id)
            .bind(operation_id)
            .execute(pool)
            .await
            .unwrap();
    }

    #[allow(clippy::too_many_arguments)]
    async fn seed_operation(
        pool: &sqlx::SqlitePool,
        operation_id: &str,
        operation_type: &str,
        resource_kind: &str,
        resource_id: Option<&str>,
        status: &str,
        error_code: Option<&str>,
        error_message: Option<&str>,
    ) {
        sqlx::query(
            "INSERT INTO operations \
                 (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
                  status, error_code, error_message) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(operation_id)
        .bind(format!("idem-{operation_id}"))
        .bind(resource_kind)
        .bind(resource_id)
        .bind(operation_type)
        .bind(status)
        .bind(error_code)
        .bind(error_message)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn snapshot_status(
        pool: &sqlx::SqlitePool,
        snapshot_id: &str,
    ) -> (String, Option<String>, Option<String>) {
        sqlx::query_as(
            "SELECT status, error_code, error_message FROM vm_snapshots WHERE snapshot_id = ?",
        )
        .bind(snapshot_id)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    /// A fresh file-backed pool allows real concurrent reconciliation while
    /// every connection sees the same migrated database.
    async fn migrated_file_pool(db_name: &str) -> (tempfile::TempDir, sqlx::SqlitePool) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(db_name);
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await
            .expect("connect file sqlite");
        chv_controlplane_store::run_migrations(&pool, None)
            .await
            .expect("run migrations");
        (dir, pool)
    }

    #[tokio::test]
    async fn accepted_succeeded_operation_converges_creating_row_to_ready() {
        let pool = migrated_pool().await;
        seed_vm(&pool, "vm-1").await;
        seed_snapshot_row(&pool, "snap-ok", "vm-1", "creating", Some("op-ok")).await;
        seed_operation(
            &pool,
            "op-ok",
            "SnapshotVm",
            "vm",
            Some("vm-1"),
            "Succeeded",
            None,
            None,
        )
        .await;

        let row = fetch_snapshot_row(&pool, "snap-ok").await.unwrap().unwrap();
        reconcile_snapshot_lifecycle(&pool, &row).await.unwrap();
        let (status, code, message) = snapshot_status(&pool, "snap-ok").await;
        assert_eq!(status, "ready");
        assert!(code.is_none());
        assert!(message.is_none());
        let size_bytes: i64 =
            sqlx::query_scalar("SELECT size_bytes FROM vm_snapshots WHERE snapshot_id = 'snap-ok'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            size_bytes, 0,
            "reconciliation must not fabricate artifact size"
        );

        // Repeated reconciliation is idempotent and never regresses terminal state.
        reconcile_snapshot_lifecycle(&pool, &row).await.unwrap();
        reconcile_snapshot_lifecycle(&pool, &row).await.unwrap();
        assert_eq!(snapshot_status(&pool, "snap-ok").await.0, "ready");
    }

    #[tokio::test]
    async fn terminal_failure_converges_to_failed_with_bounded_sanitized_metadata() {
        let pool = migrated_pool().await;
        seed_vm(&pool, "vm-1").await;
        seed_snapshot_row(&pool, "snap-fail", "vm-1", "creating", Some("op-fail")).await;
        let raw_code = format!("  FAIL\nCODE\t{}", "x".repeat(400));
        let raw_message = format!("bad\r\nthing\\{}", "y".repeat(3000));
        seed_operation(
            &pool,
            "op-fail",
            "SnapshotVm",
            "vm",
            Some("vm-1"),
            "Failed",
            Some(&raw_code),
            Some(&raw_message),
        )
        .await;

        let row = fetch_snapshot_row(&pool, "snap-fail")
            .await
            .unwrap()
            .unwrap();
        reconcile_snapshot_lifecycle(&pool, &row).await.unwrap();
        let (status, code, message) = snapshot_status(&pool, "snap-fail").await;
        assert_eq!(status, "failed");
        let code = code.expect("failed row carries bounded error code");
        let message = message.expect("failed row carries bounded error message");
        assert!(code.len() <= SNAPSHOT_ERROR_CODE_MAX_BYTES);
        assert!(message.len() <= SNAPSHOT_ERROR_MESSAGE_MAX_BYTES);
        assert!(!code.chars().any(char::is_control), "{code:?}");
        assert!(!message.chars().any(char::is_control), "{message:?}");
        assert!(code.starts_with("FAIL CODE"), "{code:?}");
        assert!(message.contains("bad"), "{message:?}");

        // The row/path remains discoverable for cleanup and a repeated pass
        // does not rewrite the terminal state.
        let path: String = sqlx::query_scalar(
            "SELECT snapshot_path FROM vm_snapshots WHERE snapshot_id = 'snap-fail'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(path, "/var/lib/chv/vms/vm-1/snapshots/snap-fail");
        reconcile_snapshot_lifecycle(&pool, &row).await.unwrap();
        assert_eq!(
            snapshot_status(&pool, "snap-fail").await,
            (status, Some(code), Some(message))
        );
    }

    #[tokio::test]
    async fn terminal_failure_without_metadata_records_bounded_classification() {
        let pool = migrated_pool().await;
        seed_vm(&pool, "vm-1").await;
        seed_snapshot_row(
            &pool,
            "snap-rejected",
            "vm-1",
            "creating",
            Some("op-rejected"),
        )
        .await;
        seed_operation(
            &pool,
            "op-rejected",
            "SnapshotVm",
            "vm",
            Some("vm-1"),
            "Rejected",
            None,
            None,
        )
        .await;

        let row = fetch_snapshot_row(&pool, "snap-rejected")
            .await
            .unwrap()
            .unwrap();
        reconcile_snapshot_lifecycle(&pool, &row).await.unwrap();
        let (status, code, message) = snapshot_status(&pool, "snap-rejected").await;
        assert_eq!(status, "failed");
        assert_eq!(code.as_deref(), Some("REJECTED"));
        assert!(
            message
                .as_deref()
                .is_some_and(|message| message.contains("Rejected")),
            "{message:?}"
        );
    }

    #[tokio::test]
    async fn nonterminal_operations_stay_creating_and_never_become_ready() {
        let pool = migrated_pool().await;
        seed_vm(&pool, "vm-1").await;
        for status in [
            "Pending",
            "Accepted",
            "Running",
            "RetryPending",
            "AwaitingOperatorInput",
        ] {
            let snapshot_id = format!("snap-{status}");
            let operation_id = format!("op-{status}");
            seed_snapshot_row(&pool, &snapshot_id, "vm-1", "creating", Some(&operation_id)).await;
            seed_operation(
                &pool,
                &operation_id,
                "SnapshotVm",
                "vm",
                Some("vm-1"),
                status,
                None,
                None,
            )
            .await;
            let row = fetch_snapshot_row(&pool, &snapshot_id)
                .await
                .unwrap()
                .unwrap();
            reconcile_snapshot_lifecycle(&pool, &row).await.unwrap();
            assert_eq!(
                snapshot_status(&pool, &snapshot_id).await.0,
                "creating",
                "{status} must stay creating"
            );
        }
    }

    #[tokio::test]
    async fn missing_malformed_and_mismatched_operations_fail_closed_as_creating() {
        let pool = migrated_pool().await;
        seed_vm(&pool, "vm-1").await;
        type MissingOperationCase<'a> = (
            &'a str,
            Option<&'a str>,
            Option<(&'a str, &'a str, Option<&'a str>, &'a str)>,
        );
        let cases: Vec<MissingOperationCase<'_>> = vec![
            ("missing-op", Some("op-does-not-exist"), None),
            (
                "malformed-status",
                Some("op-bogus"),
                Some(("op-bogus", "SnapshotVm", Some("vm-1"), "Bogus")),
            ),
            (
                "wrong-type",
                Some("op-restore"),
                Some(("op-restore", "RestoreSnapshot", Some("vm-1"), "Succeeded")),
            ),
            (
                "wrong-kind",
                Some("op-volume"),
                Some(("op-volume", "SnapshotVm", Some("vm-1"), "Succeeded")),
            ),
            (
                "wrong-resource",
                Some("op-other-vm"),
                Some(("op-other-vm", "SnapshotVm", Some("vm-2"), "Succeeded")),
            ),
            (
                "null-resource",
                Some("op-null-resource"),
                Some(("op-null-resource", "SnapshotVm", None, "Succeeded")),
            ),
            ("empty-link", Some("   "), None),
            ("legacy-null-link", None, None),
        ];
        for (snapshot_id, link, operation) in &cases {
            if let Some((op_id, op_type, resource_id, status)) = operation {
                let kind = if *snapshot_id == "wrong-kind" {
                    "volume"
                } else {
                    "vm"
                };
                seed_operation(
                    &pool,
                    op_id,
                    op_type,
                    kind,
                    *resource_id,
                    status,
                    None,
                    None,
                )
                .await;
            }
            seed_snapshot_row(&pool, snapshot_id, "vm-1", "creating", *link).await;
            let row = fetch_snapshot_row(&pool, snapshot_id)
                .await
                .unwrap()
                .unwrap();
            reconcile_snapshot_lifecycle(&pool, &row).await.unwrap();
            assert_eq!(
                snapshot_status(&pool, snapshot_id).await.0,
                "creating",
                "{snapshot_id} must fail closed as creating"
            );
        }
    }

    #[tokio::test]
    async fn restart_between_accept_and_terminal_update_converges_on_next_read() {
        let pool = migrated_file_pool("restart-0115.db").await;
        seed_vm(&pool.1, "vm-1").await;
        seed_snapshot_row(
            &pool.1,
            "snap-restart",
            "vm-1",
            "creating",
            Some("op-restart"),
        )
        .await;
        seed_operation(
            &pool.1,
            "op-restart",
            "SnapshotVm",
            "vm",
            Some("vm-1"),
            "Running",
            None,
            None,
        )
        .await;

        // First process reconciles while the operation is still non-terminal.
        let rows = fetch_snapshot_rows_for_vm(&pool.1, "vm-1").await.unwrap();
        reconcile_snapshot_lifecycle(&pool.1, &rows[0])
            .await
            .unwrap();
        assert_eq!(snapshot_status(&pool.1, "snap-restart").await.0, "creating");

        // Operation reaches terminal state and the process restarts: a fresh
        // read/reconcile from durable linkage converges with no in-memory state.
        sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE operation_id = 'op-restart'")
            .execute(&pool.1)
            .await
            .unwrap();
        let rows = fetch_snapshot_rows_for_vm(&pool.1, "vm-1").await.unwrap();
        reconcile_snapshot_lifecycle(&pool.1, &rows[0])
            .await
            .unwrap();
        assert_eq!(snapshot_status(&pool.1, "snap-restart").await.0, "ready");
    }

    #[tokio::test]
    async fn concurrent_reconciliation_and_concurrent_snapshots_link_correct_task() {
        let (_dir, pool) = migrated_file_pool("concurrent-0115.db").await;
        seed_vm(&pool, "vm-1").await;
        seed_snapshot_row(&pool, "snap-a", "vm-1", "creating", Some("op-a")).await;
        seed_snapshot_row(&pool, "snap-b", "vm-1", "creating", Some("op-b")).await;
        seed_operation(
            &pool,
            "op-a",
            "SnapshotVm",
            "vm",
            Some("vm-1"),
            "Succeeded",
            None,
            None,
        )
        .await;
        seed_operation(
            &pool,
            "op-b",
            "SnapshotVm",
            "vm",
            Some("vm-1"),
            "Failed",
            Some("SNAPSHOT_FAILED"),
            Some("ch v53 destination failed"),
        )
        .await;

        let row_a = fetch_snapshot_row(&pool, "snap-a").await.unwrap().unwrap();
        let row_b = fetch_snapshot_row(&pool, "snap-b").await.unwrap().unwrap();
        let (a1, a2, b1, b2) = tokio::join!(
            reconcile_snapshot_lifecycle(&pool, &row_a),
            reconcile_snapshot_lifecycle(&pool, &row_a),
            reconcile_snapshot_lifecycle(&pool, &row_b),
            reconcile_snapshot_lifecycle(&pool, &row_b),
        );
        a1.unwrap();
        a2.unwrap();
        b1.unwrap();
        b2.unwrap();

        let (status_a, code_a, _) = snapshot_status(&pool, "snap-a").await;
        let (status_b, code_b, message_b) = snapshot_status(&pool, "snap-b").await;
        assert_eq!(status_a, "ready");
        assert!(code_a.is_none());
        assert_eq!(status_b, "failed");
        assert_eq!(code_b.as_deref(), Some("SNAPSHOT_FAILED"));
        assert_eq!(message_b.as_deref(), Some("ch v53 destination failed"));
    }

    #[tokio::test]
    async fn crash_after_accept_before_link_recovers_exact_operation_without_fabricating_size() {
        let (_dir, pool) = migrated_file_pool("accept-before-link-0115.db").await;
        let pool = &pool;
        seed_vm(pool, "vm-1").await;
        let snapshot_id = "snap-crash-accept-before-link";
        let path = format!("/var/lib/chv/vms/vm-1/snapshots/{snapshot_id}");
        seed_correlated_snapshot_row(pool, snapshot_id, "vm-1", Some(&path)).await;
        seed_operation(
            pool,
            "op-accepted-before-link",
            "SnapshotVm",
            "vm",
            Some("vm-1"),
            "Running",
            None,
            None,
        )
        .await;
        correlate_operation(pool, "op-accepted-before-link", &path).await;
        // An unrelated operation for the same VM must never be selected.
        seed_operation(
            pool,
            "op-unrelated-same-vm",
            "SnapshotVm",
            "vm",
            Some("vm-1"),
            "Succeeded",
            None,
            None,
        )
        .await;
        correlate_operation(
            pool,
            "op-unrelated-same-vm",
            "/var/lib/chv/vms/vm-1/snapshots/unrelated",
        )
        .await;

        // Simulate a process that committed the creating row and whose control
        // plane accepted the operation, then crashed before the link UPDATE.
        let row = fetch_snapshot_row(pool, snapshot_id)
            .await
            .unwrap()
            .unwrap();
        reconcile_snapshot_lifecycle(pool, &row).await.unwrap();
        let linked: (String, Option<String>, Option<String>, Option<String>, i64) = sqlx::query_as(
            "SELECT status, operation_id, error_code, error_message, size_bytes \
                 FROM vm_snapshots WHERE snapshot_id = ?",
        )
        .bind(snapshot_id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(linked.0, "creating");
        assert_eq!(linked.1.as_deref(), Some("op-accepted-before-link"));
        assert!(linked.2.is_none());
        assert!(linked.3.is_none());
        assert_eq!(linked.4, 0, "recovery must not fabricate artifact size");

        sqlx::query(
            "UPDATE operations SET status = 'Succeeded' \
             WHERE operation_id = 'op-accepted-before-link'",
        )
        .execute(pool)
        .await
        .unwrap();
        let row = fetch_snapshot_row(pool, snapshot_id)
            .await
            .unwrap()
            .unwrap();
        reconcile_snapshot_lifecycle(pool, &row).await.unwrap();
        let ready: (String, Option<String>, i64) = sqlx::query_as(
            "SELECT status, operation_id, size_bytes FROM vm_snapshots WHERE snapshot_id = ?",
        )
        .bind(snapshot_id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(ready.0, "ready");
        assert_eq!(ready.1.as_deref(), Some("op-accepted-before-link"));
        assert_eq!(ready.2, 0);
    }

    #[tokio::test]
    async fn crash_after_rejection_before_rollback_fails_closed_to_deletable_failed_row() {
        let pool = migrated_pool().await;
        seed_vm(&pool, "vm-1").await;
        let snapshot_id = "snap-crash-rejected-before-rollback";
        let path = format!("/var/lib/chv/vms/vm-1/snapshots/{snapshot_id}");
        seed_correlated_snapshot_row(&pool, snapshot_id, "vm-1", Some(&path)).await;
        let row = fetch_snapshot_row(&pool, snapshot_id)
            .await
            .unwrap()
            .unwrap();

        // While the dispatch is still in flight in this process, a read must
        // not mistake the pre-accept window for an orphaned rejection.
        let guard = SnapshotDispatchGuard::acquire(snapshot_id);
        reconcile_snapshot_lifecycle(&pool, &row).await.unwrap();
        assert_eq!(snapshot_status(&pool, snapshot_id).await.0, "creating");
        drop(guard);

        // After a crash no guard remains; the durable correlated row has no
        // operation (for example the control plane rejected it before rollback)
        // and must become bounded, deletable cleanup metadata, never ready.
        reconcile_snapshot_lifecycle(&pool, &row).await.unwrap();
        let (status, operation_id, code, message, size_bytes): (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            i64,
        ) = sqlx::query_as(
            "SELECT status, operation_id, error_code, error_message, size_bytes \
             FROM vm_snapshots WHERE snapshot_id = ?",
        )
        .bind(snapshot_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, "failed");
        assert!(operation_id.is_none());
        assert_eq!(code.as_deref(), Some(SNAPSHOT_DISPATCH_UNLINKED_CODE));
        assert_eq!(message.as_deref(), Some(SNAPSHOT_DISPATCH_UNLINKED_MESSAGE));
        assert!(message.as_ref().unwrap().len() <= SNAPSHOT_ERROR_MESSAGE_MAX_BYTES);
        assert_eq!(size_bytes, 0);

        let failed = fetch_snapshot_row(&pool, snapshot_id)
            .await
            .unwrap()
            .unwrap();
        assert!(ensure_snapshot_restore_ready(&failed).is_err());
        ensure_snapshot_deletable(&failed).expect("failed unlinked row is the cleanup path");

        // Repeated reconciliation never rewrites the terminal outcome.
        reconcile_snapshot_lifecycle(&pool, &failed).await.unwrap();
        assert_eq!(
            snapshot_status(&pool, snapshot_id).await,
            (status, Some(code.unwrap()), Some(message.unwrap()))
        );
    }

    #[tokio::test]
    async fn unlinked_recovery_fails_closed_for_ambiguous_or_corrupt_operations() {
        let pool = migrated_pool().await;
        seed_vm(&pool, "vm-1").await;

        // Two exact SnapshotVm candidates for one correlation are ambiguous:
        // link nothing and never become ready.
        let dup_id = "snap-ambiguous-duplicate-correlation";
        let dup_path = format!("/var/lib/chv/vms/vm-1/snapshots/{dup_id}");
        seed_correlated_snapshot_row(&pool, dup_id, "vm-1", Some(&dup_path)).await;
        for op_id in ["op-dup-a", "op-dup-b"] {
            seed_operation(
                &pool,
                op_id,
                "SnapshotVm",
                "vm",
                Some("vm-1"),
                "Succeeded",
                None,
                None,
            )
            .await;
            correlate_operation(&pool, op_id, &dup_path).await;
        }

        // A marker that does not equal this row's stored snapshot path is
        // corrupt and cannot recover anything.
        let marker_id = "snap-corrupt-marker";
        seed_correlated_snapshot_row(
            &pool,
            marker_id,
            "vm-1",
            Some("/var/lib/chv/vms/vm-1/snapshots/other-path"),
        )
        .await;

        // An operation with the same correlation but the wrong identity is
        // corruption/ambiguity, not proof of rejection.
        let corrupt_id = "snap-corrupt-operation-identity";
        let corrupt_path = format!("/var/lib/chv/vms/vm-1/snapshots/{corrupt_id}");
        seed_correlated_snapshot_row(&pool, corrupt_id, "vm-1", Some(&corrupt_path)).await;
        seed_operation(
            &pool,
            "op-wrong-type",
            "RestoreSnapshot",
            "vm",
            Some("vm-1"),
            "Succeeded",
            None,
            None,
        )
        .await;
        correlate_operation(&pool, "op-wrong-type", &corrupt_path).await;

        for snapshot_id in [dup_id, marker_id, corrupt_id] {
            let row = fetch_snapshot_row(&pool, snapshot_id)
                .await
                .unwrap()
                .unwrap();
            reconcile_snapshot_lifecycle(&pool, &row).await.unwrap();
            let (status, operation_id): (String, Option<String>) = sqlx::query_as(
                "SELECT status, operation_id FROM vm_snapshots WHERE snapshot_id = ?",
            )
            .bind(snapshot_id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(status, "creating", "{snapshot_id} must fail closed");
            assert!(
                operation_id.is_none(),
                "{snapshot_id} must not link an ambiguous/corrupt operation"
            );
        }

        // A single exact candidate with a malformed status may be linked so it
        // can converge later, but it must never become ready while malformed.
        let malformed_id = "snap-malformed-status-correlation";
        let malformed_path = format!("/var/lib/chv/vms/vm-1/snapshots/{malformed_id}");
        seed_correlated_snapshot_row(&pool, malformed_id, "vm-1", Some(&malformed_path)).await;
        seed_operation(
            &pool,
            "op-malformed-status",
            "SnapshotVm",
            "vm",
            Some("vm-1"),
            "Bogus",
            None,
            None,
        )
        .await;
        correlate_operation(&pool, "op-malformed-status", &malformed_path).await;
        let row = fetch_snapshot_row(&pool, malformed_id)
            .await
            .unwrap()
            .unwrap();
        reconcile_snapshot_lifecycle(&pool, &row).await.unwrap();
        let (status, operation_id): (String, Option<String>) =
            sqlx::query_as("SELECT status, operation_id FROM vm_snapshots WHERE snapshot_id = ?")
                .bind(malformed_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "creating");
        assert_eq!(operation_id.as_deref(), Some("op-malformed-status"));
        let row = fetch_snapshot_row(&pool, malformed_id)
            .await
            .unwrap()
            .unwrap();
        reconcile_snapshot_lifecycle(&pool, &row).await.unwrap();
        assert_eq!(snapshot_status(&pool, malformed_id).await.0, "creating");
    }

    #[tokio::test]
    async fn concurrent_unlinked_snapshots_same_vm_resolve_exact_operation_links() {
        let (_dir, pool) = migrated_file_pool("concurrent-unlinked-0115.db").await;
        let pool = &pool;
        seed_vm(pool, "vm-1").await;
        let path_a = "/var/lib/chv/vms/vm-1/snapshots/snap-unlinked-a";
        let path_b = "/var/lib/chv/vms/vm-1/snapshots/snap-unlinked-b";
        seed_correlated_snapshot_row(pool, "snap-unlinked-a", "vm-1", Some(path_a)).await;
        seed_correlated_snapshot_row(pool, "snap-unlinked-b", "vm-1", Some(path_b)).await;
        seed_operation(
            pool,
            "op-unlinked-a",
            "SnapshotVm",
            "vm",
            Some("vm-1"),
            "Succeeded",
            None,
            None,
        )
        .await;
        correlate_operation(pool, "op-unlinked-a", path_a).await;
        seed_operation(
            pool,
            "op-unlinked-b",
            "SnapshotVm",
            "vm",
            Some("vm-1"),
            "Failed",
            Some("SNAPSHOT_FAILED"),
            Some("snapshot destination failed"),
        )
        .await;
        correlate_operation(pool, "op-unlinked-b", path_b).await;
        // A third same-VM operation with a different correlation must not be
        // linked to either snapshot.
        seed_operation(
            pool,
            "op-unlinked-other",
            "SnapshotVm",
            "vm",
            Some("vm-1"),
            "Succeeded",
            None,
            None,
        )
        .await;
        correlate_operation(
            pool,
            "op-unlinked-other",
            "/var/lib/chv/vms/vm-1/snapshots/unrelated",
        )
        .await;

        let row_a = fetch_snapshot_row(pool, "snap-unlinked-a")
            .await
            .unwrap()
            .unwrap();
        let row_b = fetch_snapshot_row(pool, "snap-unlinked-b")
            .await
            .unwrap()
            .unwrap();
        let (a1, a2, b1, b2) = tokio::join!(
            reconcile_snapshot_lifecycle(pool, &row_a),
            reconcile_snapshot_lifecycle(pool, &row_a),
            reconcile_snapshot_lifecycle(pool, &row_b),
            reconcile_snapshot_lifecycle(pool, &row_b),
        );
        a1.unwrap();
        a2.unwrap();
        b1.unwrap();
        b2.unwrap();

        let a: (String, Option<String>, Option<String>, Option<String>, i64) = sqlx::query_as(
            "SELECT status, operation_id, error_code, error_message, size_bytes \
             FROM vm_snapshots WHERE snapshot_id = 'snap-unlinked-a'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(a.0, "ready");
        assert_eq!(a.1.as_deref(), Some("op-unlinked-a"));
        assert!(a.2.is_none());
        assert!(a.3.is_none());
        assert_eq!(a.4, 0, "recovery must not fabricate artifact size");

        let b: (String, Option<String>, Option<String>, Option<String>, i64) = sqlx::query_as(
            "SELECT status, operation_id, error_code, error_message, size_bytes \
             FROM vm_snapshots WHERE snapshot_id = 'snap-unlinked-b'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(b.0, "failed");
        assert_eq!(b.1.as_deref(), Some("op-unlinked-b"));
        assert_eq!(b.2.as_deref(), Some("SNAPSHOT_FAILED"));
        assert_eq!(b.3.as_deref(), Some("snapshot destination failed"));
        assert_eq!(b.4, 0, "recovery must not fabricate artifact size");
    }

    #[tokio::test]
    async fn restore_and_delete_gates_fail_closed_by_status() {
        let pool = migrated_pool().await;
        seed_vm(&pool, "vm-1").await;
        seed_snapshot_row(&pool, "snap-ready", "vm-1", "ready", None).await;
        seed_snapshot_row(&pool, "snap-creating", "vm-1", "creating", None).await;
        seed_snapshot_row(&pool, "snap-failed", "vm-1", "failed", None).await;
        sqlx::query(
            "UPDATE vm_snapshots SET error_code = 'CH_FAILED', error_message = 'boom' \
             WHERE snapshot_id = 'snap-failed'",
        )
        .execute(&pool)
        .await
        .unwrap();
        seed_snapshot_row(&pool, "snap-weird", "vm-1", "bogus", None).await;

        let ready = fetch_snapshot_row(&pool, "snap-ready")
            .await
            .unwrap()
            .unwrap();
        ensure_snapshot_restore_ready(&ready).unwrap();
        ensure_snapshot_deletable(&ready).unwrap();

        for non_ready in ["snap-creating", "snap-failed", "snap-weird"] {
            let row = fetch_snapshot_row(&pool, non_ready).await.unwrap().unwrap();
            assert!(
                ensure_snapshot_restore_ready(&row).is_err(),
                "{non_ready} must refuse restore"
            );
        }

        let failed = fetch_snapshot_row(&pool, "snap-failed")
            .await
            .unwrap()
            .unwrap();
        ensure_snapshot_deletable(&failed).expect("failed rows remain deletable for cleanup");
        for non_deletable in ["snap-creating", "snap-weird"] {
            let row = fetch_snapshot_row(&pool, non_deletable)
                .await
                .unwrap()
                .unwrap();
            assert!(
                ensure_snapshot_deletable(&row).is_err(),
                "{non_deletable} must refuse delete"
            );
        }
        let creating = fetch_snapshot_row(&pool, "snap-creating")
            .await
            .unwrap()
            .unwrap();
        let restore_error = ensure_snapshot_restore_ready(&creating).unwrap_err();
        assert!(format!("{restore_error:?}").contains("still creating"));
        let failed = fetch_snapshot_row(&pool, "snap-failed")
            .await
            .unwrap()
            .unwrap();
        let restore_error = ensure_snapshot_restore_ready(&failed).unwrap_err();
        assert!(format!("{restore_error:?}").contains("CH_FAILED"));
    }

    #[test]
    fn snapshot_error_sanitization_bounds_and_sanitizes_values() {
        assert_eq!(sanitize_snapshot_error(None, 10), None);
        assert_eq!(sanitize_snapshot_error(Some(" \n\t "), 10), None);
        assert_eq!(
            sanitize_snapshot_error(Some(" a\nb "), 10),
            Some("a b".to_string())
        );
        let truncated = sanitize_snapshot_error(Some(&"é".repeat(20)), 7).unwrap();
        assert!(truncated.len() <= 7);
        assert!(truncated.is_char_boundary(truncated.len()));
    }

    #[tokio::test]
    async fn migration_0115_adds_lifecycle_columns_and_preserves_legacy_rows() {
        let pool = migrated_pool().await;
        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('vm_snapshots')")
                .fetch_all(&pool)
                .await
                .unwrap();
        for column in [
            "operation_id",
            "dispatch_correlation_id",
            "error_code",
            "error_message",
        ] {
            assert!(
                columns.iter().any(|name| name == column),
                "missing {column}"
            );
        }
        let index: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master \
             WHERE type = 'index' AND name = 'idx_vm_snapshots_operation'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(index, 1);

        seed_vm(&pool, "vm-1").await;
        sqlx::query(
            "INSERT INTO vm_snapshots \
                 (snapshot_id, vm_id, name, snapshot_path, status) \
             VALUES ('legacy-row', 'vm-1', 'legacy', '/var/lib/chv/vms/vm-1/snapshots/legacy-row', 'creating')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let row = fetch_snapshot_row(&pool, "legacy-row")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.status, "creating");
        assert!(row.operation_id.is_none());
        assert!(row.dispatch_correlation_id.is_none());
        assert!(row.error_code.is_none());
        assert!(row.error_message.is_none());
        // Legacy NULL-link rows are never rewritten by reconciliation.
        reconcile_snapshot_lifecycle(&pool, &row).await.unwrap();
        assert_eq!(snapshot_status(&pool, "legacy-row").await.0, "creating");
    }
}
