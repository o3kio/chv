use axum::{extract::State, response::Json};
use chv_common::datetime::{format_rfc3339_seconds, parse_rfc3339};
use serde_json::{json, Value};
use time::OffsetDateTime;

use crate::audit::{commit_adopted_mutation, AuditTicket};
use crate::auth::{require_operator_or_admin, BearerToken};
use crate::router::AppState;
use crate::BffError;

/// Maximum accepted maintenance-window reason length in bytes.
const MAX_REASON_BYTES: usize = 1024;

/// Projection for every maintenance-window read and mutation response.
///
/// `affected_nodes` is only computed when the stored scope is a node: a
/// non-removed live node matching `scope_id` counts as 1, otherwise 0. For
/// legacy/unknown scope kinds both the count and the known flag stay null/false
/// so callers never mistake a fabricated 0 for a proved empty set.
const WINDOW_SELECT: &str = r#"
        SELECT
            mw.maintenance_window_id AS window_id,
            mw.scope_kind,
            mw.scope_id,
            mw.window_status,
            mw.requested_by,
            mw.updated_by,
            mw.reason,
            mw.starts_at,
            mw.ends_at,
            mw.started_at,
            mw.ended_at,
            mw.created_at,
            mw.updated_at,
            CASE WHEN mw.scope_kind = 'node' THEN
                (SELECT COUNT(*) FROM nodes n
                 WHERE n.node_id = mw.scope_id AND n.removed_at IS NULL)
            ELSE NULL END AS affected_nodes,
            CASE WHEN mw.scope_kind = 'node' THEN 1 ELSE 0 END AS affected_nodes_known
        FROM maintenance_windows mw
"#;

pub async fn get_maintenance(
    BearerToken(_claims): BearerToken,
    State(state): State<AppState>,
    _payload: axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    let now = state.clock.now();

    let nodes = sqlx::query_as::<_, MaintenanceNodeRow>(
        r#"
        SELECT
            n.node_id,
            n.display_name AS name,
            COALESCE(nos.observed_state, 'Unknown') AS observed_state,
            COALESCE(nds.desired_state, 'Unknown') AS desired_state,
            COALESCE(nds.state_reason, '') AS reason,
            COALESCE(
                (SELECT operation_id FROM operations
                 WHERE resource_kind = 'node' AND resource_id = n.node_id
                   AND status IN ('Pending', 'Accepted', 'Running')
                 ORDER BY requested_at DESC LIMIT 1),
                ''
            ) AS task_id
        FROM nodes n
        LEFT JOIN node_desired_state nds ON n.node_id = nds.node_id
        LEFT JOIN node_observed_state nos ON n.node_id = nos.node_id
        WHERE (nds.desired_state = 'Maintenance' OR nds.scheduling_paused = true)
          AND n.removed_at IS NULL
        ORDER BY n.node_id
        "#,
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to get maintenance nodes: {}", e)))?;

    let window_sql = format!(
        "{WINDOW_SELECT} ORDER BY mw.starts_at DESC, mw.maintenance_window_id ASC"
    );
    let windows = sqlx::query_as::<_, MaintenanceWindowRow>(sqlx::AssertSqlSafe(window_sql))
        .fetch_all(&state.pool)
        .await
        .map_err(|e| {
            BffError::Internal(format!("failed to get maintenance windows: {}", e))
        })?;

    let pending_actions = nodes
        .iter()
        .filter(|n| n.observed_state == "Draining")
        .count() as u32;

    let nodes_json: Vec<Value> = nodes
        .into_iter()
        .map(|r| {
            let state_str = if r.desired_state == "Maintenance" {
                "in_maintenance"
            } else if r.observed_state == "Draining" {
                "draining"
            } else {
                "scheduled"
            };
            json!({
                "node_id": r.node_id,
                "name": r.name,
                "cluster": "",
                "state": state_str,
                "task_id": r.task_id,
            })
        })
        .collect();

    let windows_json: Vec<Value> = windows
        .into_iter()
        .map(|row| window_json(row, now))
        .collect();

    Ok(Json(json!({
        "windows": windows_json,
        "nodes": nodes_json,
        "pending_actions": pending_actions,
    })))
}

/// `POST /v1/maintenance/windows/create` (operator/admin).
///
/// Creates a node-scoped coordination record only. It never changes node
/// desired/observed state, scheduling, drain, operations, or VMs.
pub async fn create_maintenance_window(
    BearerToken(claims): BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    require_operator_or_admin(&claims)?;

    let reason = payload
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| BffError::BadRequest("reason is required".into()))?;
    if reason.len() > MAX_REASON_BYTES {
        return Err(BffError::BadRequest(format!(
            "reason must not exceed {MAX_REASON_BYTES} bytes"
        )));
    }

    let scope_kind = payload
        .get("scope_kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            BffError::BadRequest("scope_kind is required (supported: node)".into())
        })?;
    if scope_kind != "node" {
        return Err(BffError::BadRequest(format!(
            "unsupported scope_kind '{scope_kind}': only 'node' is supported"
        )));
    }

    let scope_id = payload
        .get("scope_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| BffError::BadRequest("scope_id is required".into()))?;

    let starts_raw = payload
        .get("starts_at")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| BffError::BadRequest("starts_at is required".into()))?;
    let ends_raw = payload
        .get("ends_at")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| BffError::BadRequest("ends_at is required".into()))?;

    let starts_parsed = parse_rfc3339(starts_raw).map_err(|e| {
        BffError::BadRequest(format!(
            "starts_at must be an RFC 3339 timestamp, e.g. 2026-12-24T10:00:00Z: {e}"
        ))
    })?;
    let ends_parsed = parse_rfc3339(ends_raw).map_err(|e| {
        BffError::BadRequest(format!(
            "ends_at must be an RFC 3339 timestamp, e.g. 2026-12-24T12:00:00Z: {e}"
        ))
    })?;

    // Store canonical UTC second-precision timestamps; the schema stores
    // RFC 3339 text and compares it lexicographically.
    let starts_at = format_rfc3339_seconds(starts_parsed);
    let ends_at = format_rfc3339_seconds(ends_parsed);
    let now = state.clock.now();
    let now_text = format_rfc3339_seconds(now);

    if ends_at <= starts_at {
        return Err(BffError::ClusterApi {
            status: 400,
            code: "WINDOW_TIME_RANGE".into(),
            message: "ends_at must be after starts_at".into(),
        });
    }
    if ends_at <= now_text {
        return Err(BffError::ClusterApi {
            status: 409,
            code: "WINDOW_IN_PAST".into(),
            message: "maintenance window must end in the future".into(),
        });
    }

    let window_id = uuid::Uuid::new_v4().to_string();

    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin maintenance window tx: {e}")))?;

    let node_exists: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM nodes WHERE node_id = ? AND removed_at IS NULL",
    )
    .bind(scope_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to check scope node: {e}")))?;
    if node_exists.is_none() {
        return Err(BffError::NotFound(format!(
            "node {scope_id} not found or removed"
        )));
    }

    sqlx::query(
        r#"
        INSERT INTO maintenance_windows (
            maintenance_window_id, scope_kind, scope_id, window_status,
            requested_by, updated_by, reason, starts_at, ends_at,
            created_at, updated_at
        ) VALUES (?, 'node', ?, 'scheduled', ?, ?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(&window_id)
    .bind(scope_id)
    .bind(&claims.sub)
    .bind(&claims.sub)
    .bind(reason)
    .bind(&starts_at)
    .bind(&ends_at)
    .bind(&now_text)
    .bind(&now_text)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to insert maintenance window: {e}")))?;
    ticket.set_resource(Some("maintenance_window"), Some(&window_id));

    commit_adopted_mutation(tx, ticket.as_ref()).await?;

    let row = MaintenanceWindowRow {
        window_id,
        scope_kind: "node".to_string(),
        scope_id: scope_id.to_string(),
        window_status: "scheduled".to_string(),
        requested_by: Some(claims.sub.clone()),
        updated_by: Some(claims.sub.clone()),
        reason: reason.to_string(),
        starts_at,
        ends_at,
        started_at: None,
        ended_at: None,
        created_at: now_text.clone(),
        updated_at: now_text,
        affected_nodes: Some(1),
        affected_nodes_known: 1,
    };
    Ok(Json(mutation_response(row, now, &ticket)))
}

/// `POST /v1/maintenance/windows/cancel` (operator/admin).
///
/// Transitions only a non-terminal window row to `cancelled`; it never
/// touches node state, operations, VMs, or any re-home plan.
pub async fn cancel_maintenance_window(
    BearerToken(claims): BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    require_operator_or_admin(&claims)?;

    let window_id = payload
        .get("window_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| BffError::BadRequest("window_id is required".into()))?;
    ticket.set_resource(Some("maintenance_window"), Some(window_id));

    let now = state.clock.now();
    let now_text = format_rfc3339_seconds(now);

    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin maintenance window tx: {e}")))?;

    let window_sql = format!("{WINDOW_SELECT} WHERE mw.maintenance_window_id = ?");
    let mut row = sqlx::query_as::<_, MaintenanceWindowRow>(sqlx::AssertSqlSafe(window_sql))
        .bind(window_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("failed to load maintenance window: {e}")))?
        .ok_or_else(|| {
            BffError::NotFound(format!("maintenance window {window_id} not found"))
        })?;

    let stored_status = row.window_status.trim().to_ascii_lowercase();
    if stored_status == "cancelled" || stored_status == "completed" {
        return Err(BffError::ClusterApi {
            status: 409,
            code: "WINDOW_NOT_CANCELLABLE".into(),
            message: format!(
                "maintenance window {window_id} is already {stored_status} and cannot be cancelled"
            ),
        });
    }

    let updated = sqlx::query(
        r#"
        UPDATE maintenance_windows
        SET window_status = 'cancelled', ended_at = ?, updated_by = ?, updated_at = ?
        WHERE maintenance_window_id = ?
          AND window_status NOT IN ('cancelled', 'completed')
        "#,
    )
    .bind(&now_text)
    .bind(&claims.sub)
    .bind(&now_text)
    .bind(window_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to cancel maintenance window: {e}")))?;
    if updated.rows_affected() == 0 {
        return Err(BffError::ClusterApi {
            status: 409,
            code: "WINDOW_NOT_CANCELLABLE".into(),
            message: format!("maintenance window {window_id} cannot be cancelled"),
        });
    }

    commit_adopted_mutation(tx, ticket.as_ref()).await?;

    row.window_status = "cancelled".to_string();
    row.ended_at = Some(now_text.clone());
    row.updated_by = Some(claims.sub.clone());
    row.updated_at = now_text;

    Ok(Json(mutation_response(row, now, &ticket)))
}

fn mutation_response(
    row: MaintenanceWindowRow,
    now: OffsetDateTime,
    ticket: &AuditTicket,
) -> Value {
    json!({
        "accepted": true,
        "window": window_json(row, now),
        "audit_id": ticket.as_ref().map(|ticket| ticket.audit_id().to_string()),
    })
}

/// Derive the truthful display status. Persisted terminal statuses stay
/// terminal; every other stored status is projected from the clock without
/// mutating the row.
fn effective_window_status(row: &MaintenanceWindowRow, now: OffsetDateTime) -> String {
    let stored = row.window_status.trim().to_ascii_lowercase();
    if stored == "cancelled" || stored == "completed" {
        return stored;
    }
    match (parse_rfc3339(&row.starts_at), parse_rfc3339(&row.ends_at)) {
        (Ok(starts_at), Ok(ends_at)) => {
            if now < starts_at {
                "scheduled".to_string()
            } else if now >= ends_at {
                "ended".to_string()
            } else {
                "active".to_string()
            }
        }
        _ => stored,
    }
}

fn window_json(row: MaintenanceWindowRow, now: OffsetDateTime) -> Value {
    let status = effective_window_status(&row, now);
    json!({
        "window_id": row.window_id,
        "name": row.reason,
        "cluster": "",
        "status": status,
        "start_time": row.starts_at,
        "end_time": row.ends_at,
        "affected_nodes": row.affected_nodes,
        "scope_kind": row.scope_kind,
        "scope_id": row.scope_id,
        "reason": row.reason,
        "requested_by": row.requested_by,
        "updated_by": row.updated_by,
        "started_at": row.started_at,
        "ended_at": row.ended_at,
        "created_at": row.created_at,
        "updated_at": row.updated_at,
        "affected_nodes_known": row.affected_nodes_known != 0,
    })
}

#[derive(sqlx::FromRow)]
struct MaintenanceNodeRow {
    node_id: String,
    name: String,
    observed_state: String,
    desired_state: String,
    #[allow(dead_code)]
    reason: String,
    task_id: String,
}

#[derive(sqlx::FromRow)]
struct MaintenanceWindowRow {
    window_id: String,
    scope_kind: String,
    scope_id: String,
    window_status: String,
    requested_by: Option<String>,
    updated_by: Option<String>,
    reason: String,
    starts_at: String,
    ends_at: String,
    started_at: Option<String>,
    ended_at: Option<String>,
    created_at: String,
    updated_at: String,
    affected_nodes: Option<i64>,
    affected_nodes_known: i64,
}
