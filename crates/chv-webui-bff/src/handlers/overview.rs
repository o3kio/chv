use axum::{extract::State, response::Json};
use serde_json::{json, Value};
use tracing::warn;

use crate::router::AppState;
use crate::BffError;

pub async fn get_overview(
    crate::auth::BearerToken(_claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    _payload: axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    let cache_key = "overview";
    if let Some(cached) = state.cache.get(cache_key).await {
        return Ok(Json(
            serde_json::from_str(&cached).map_err(|e| BffError::Internal(e.to_string()))?,
        ));
    }

    let nodes_total =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM nodes WHERE removed_at IS NULL")
            .fetch_one(&state.pool)
            .await
            .unwrap_or_else(|e| {
                warn!(error = %e, "overview: failed to query nodes_total");
                0
            });

    let nodes_degraded = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM node_observed_state WHERE LOWER(health_status) IN ('degraded', 'warning', 'critical') AND node_id NOT IN (SELECT node_id FROM nodes WHERE removed_at IS NOT NULL)"
    )
    .fetch_one(&state.pool)
    .await
    .unwrap_or_else(|e| { warn!(error = %e, "overview: failed to query nodes_degraded"); 0 });

    let maintenance_nodes = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM node_desired_state WHERE desired_state = 'Maintenance' AND node_id NOT IN (SELECT node_id FROM nodes WHERE removed_at IS NOT NULL)",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap_or_else(|e| {
        warn!(error = %e, "overview: failed to query maintenance_nodes");
        0
    });

    // #792: `live_vms` excludes succeeded-delete tombstones (the `vms` row
    // is retained internally for idempotency/audit).
    let vms_total = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM live_vms")
        .fetch_one(&state.pool)
        .await
        .unwrap_or_else(|e| {
            warn!(error = %e, "overview: failed to query vms_total");
            0
        });

    // #799: the control-plane projection — VMs the desired state says
    // should be Running. This is NOT evidence that a guest is running.
    let vms_desired_running = sqlx::query_scalar::<_, i64>(
        r#"
        SELECT COUNT(*) FROM live_vms v
        JOIN vm_desired_state vds ON v.vm_id = vds.vm_id
        WHERE vds.desired_power_state = 'Running'
        "#,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap_or_else(|e| {
        warn!(error = %e, "overview: failed to query vms_desired_running");
        0
    });

    // Observed-known running only. An explicit observed_power_state wins
    // when present; otherwise legacy agents' real health observation of
    // runtime_status='Running' remains evidence. NULL/empty/'unknown'
    // (case-insensitive) all mean "no observation", so a core-managed
    // desired-Running projection with neither signal is never counted.
    let vms_observed_running = sqlx::query_scalar::<_, i64>(
        r#"
        SELECT COUNT(*) FROM vm_observed_state vos
        JOIN live_vms v ON v.vm_id = vos.vm_id
        WHERE vos.runtime_status NOT IN ('Failed', 'Pending')
          AND (
                (
                    vos.observed_power_state IS NOT NULL
                    AND TRIM(vos.observed_power_state) != ''
                    AND LOWER(TRIM(vos.observed_power_state)) != 'unknown'
                    AND LOWER(TRIM(vos.observed_power_state)) = 'running'
                )
                OR (
                    NOT (
                        vos.observed_power_state IS NOT NULL
                        AND TRIM(vos.observed_power_state) != ''
                        AND LOWER(TRIM(vos.observed_power_state)) != 'unknown'
                    )
                    AND vos.runtime_status = 'Running'
                    AND vos.health_status IS NOT NULL
                    AND TRIM(vos.health_status) != ''
                    AND LOWER(TRIM(vos.health_status)) != 'unknown'
                )
              )
        "#,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap_or_else(|e| {
        warn!(error = %e, "overview: failed to query vms_observed_running");
        0
    });

    // #799: live VMs with a real observation (explicit observed power or a
    // real health value, not the "Unknown" projection sentinel). A VM with
    // no observed row at all is also unknown. A Core-journal `Failed`
    // runtime is real authority state even when health is `Unknown` (same
    // rule as the VM list/detail `observed_power_state`).
    let vms_observed_known = sqlx::query_scalar::<_, i64>(
        r#"
        SELECT COUNT(*) FROM vm_observed_state vos
        JOIN live_vms v ON v.vm_id = vos.vm_id
        WHERE (
                (
                    vos.observed_power_state IS NOT NULL
                    AND TRIM(vos.observed_power_state) != ''
                    AND LOWER(TRIM(vos.observed_power_state)) != 'unknown'
                )
                OR (
                    vos.health_status IS NOT NULL
                    AND TRIM(vos.health_status) != ''
                    AND LOWER(TRIM(vos.health_status)) != 'unknown'
                )
                OR vos.runtime_status IN ('Failed', 'Pending')
              )
        "#,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap_or_else(|e| {
        warn!(error = %e, "overview: failed to query vms_observed_known");
        0
    });

    // #799: every live VM without an observation (including no observed
    // row at all). Derived from the two totals so it can never disagree
    // with them.
    let vms_observed_unknown = vms_total.saturating_sub(vms_observed_known);

    // #799 compatibility: `vms_running` keeps its existing meaning — the
    // observed-known Running count, NOT the desired projection — so
    // existing consumers stay truthful.
    let vms_running = vms_observed_running;

    // Align with OperationStatus::is_active (and the task-list
    // `window=active` filter): RetryPending and AwaitingOperatorInput are
    // active operations, not terminal history.
    let active_tasks = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM operations WHERE status IN ('Pending', 'Accepted', 'Running', 'RetryPending', 'AwaitingOperatorInput')",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap_or_else(|e| {
        warn!(error = %e, "overview: failed to query active_tasks");
        0
    });

    let unresolved_alerts = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM alerts WHERE status IN ('open','firing')",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap_or_else(|e| {
        warn!(error = %e, "overview: failed to query unresolved_alerts");
        0
    });

    // #499: tombstoned networks are excluded from both counts (the
    // NULL-safe DP9 predicate) — the physical rows survive the delete
    // as the tombstone's anchor, and without the exclusion the totals
    // (and `networks_healthy`, whose observed-state rows linger) would
    // count deleted networks forever.
    let networks_total = sqlx::query_scalar::<_, i64>(
        r#"
        SELECT COUNT(*) FROM networks n
        LEFT JOIN network_desired_state nds ON nds.network_id = n.network_id
        WHERE (nds.desired_status IS NULL OR nds.desired_status != 'Deleting')
        "#,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap_or_else(|e| {
        warn!(error = %e, "overview: failed to query networks_total");
        0
    });

    let networks_healthy = sqlx::query_scalar::<_, i64>(
        r#"
        SELECT COUNT(*) FROM network_observed_state nos
        WHERE LOWER(nos.health_status) = 'healthy'
          AND NOT EXISTS (
              SELECT 1 FROM network_desired_state nds
              WHERE nds.network_id = nos.network_id
                AND nds.desired_status = 'Deleting'
          )
        "#,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap_or_else(|e| {
        warn!(error = %e, "overview: failed to query networks_healthy");
        0
    });

    let alerts_rows = sqlx::query_as::<_, AlertRow>(
        r#"
        SELECT
            alert_id,
            message AS summary,
            'Cluster' AS scope,
            severity,
            source,
            resource_kind AS target_kind,
            resource_id AS target_id
        FROM alerts
        WHERE status IN ('open','firing')
        ORDER BY opened_at DESC
        LIMIT 5
        "#,
    )
    .fetch_all(&state.pool)
    .await
    .unwrap_or_else(|e| {
        warn!(error = %e, "overview: failed to query alerts");
        Vec::new()
    });

    let alerts: Vec<Value> = alerts_rows
        .into_iter()
        .map(|r| {
            json!({
                "alert_id": r.alert_id,
                "summary": r.summary,
                "scope": r.scope,
                "severity": r.severity.to_lowercase(),
                "source": r.source,
                "target_kind": r.target_kind,
                "target_id": r.target_id,
            })
        })
        .collect();

    let tasks_rows = sqlx::query_as::<_, RecentTaskRow>(
        r#"
        SELECT
            operation_id AS task_id,
            status,
            operation_type AS summary,
            resource_kind,
            resource_id,
            operation_type AS operation,
            CAST(strftime('%s', requested_at) AS INTEGER) * 1000 AS started_unix_ms,
            error_code,
            error_message
        FROM operations
        ORDER BY requested_at DESC
        LIMIT 5
        "#,
    )
    .fetch_all(&state.pool)
    .await
    .unwrap_or_else(|e| {
        warn!(error = %e, "overview: failed to query recent_tasks");
        Vec::new()
    });

    let recent_tasks: Vec<Value> = tasks_rows
        .into_iter()
        .map(|r| {
            json!({
                "task_id": r.task_id,
                "status": r.status,
                "summary": r.summary,
                "resource_kind": r.resource_kind,
                "resource_id": r.resource_id.unwrap_or_default(),
                "operation": r.operation,
                "started_unix_ms": r.started_unix_ms.unwrap_or(0),
                // #502: NULL until a terminal failure records a cause —
                // passed through verbatim, never fabricated.
                "error_code": r.error_code,
                "error_message": r.error_message,
            })
        })
        .collect();

    let response = Json(json!({
        "clusters_total": 0,
        "clusters_healthy": 0,
        "clusters_degraded": 0,
        "nodes_total": nodes_total,
        "nodes_degraded": nodes_degraded,
        "vms_running": vms_running,
        "vms_desired_running": vms_desired_running,
        "vms_observed_running": vms_observed_running,
        "vms_observed_known": vms_observed_known,
        "vms_observed_unknown": vms_observed_unknown,
        "vms_total": vms_total,
        "networks_total": networks_total,
        "networks_healthy": networks_healthy,
        "active_tasks": active_tasks,
        "unresolved_alerts": unresolved_alerts,
        "maintenance_nodes": maintenance_nodes,
        "capacity_hotspots": 0,
        "alerts": alerts,
        "recent_tasks": recent_tasks,
        "state": "ready",
    }));
    if let Ok(json) = serde_json::to_string(&response.0) {
        state.cache.set(cache_key, json).await;
    }
    Ok(response)
}

#[derive(sqlx::FromRow)]
struct AlertRow {
    alert_id: String,
    summary: String,
    scope: String,
    severity: String,
    source: String,
    target_kind: Option<String>,
    target_id: Option<String>,
}

#[derive(sqlx::FromRow)]
struct RecentTaskRow {
    task_id: String,
    status: String,
    summary: String,
    resource_kind: String,
    resource_id: Option<String>,
    operation: String,
    started_unix_ms: Option<i64>,
    // #502: the terminal-failure cause the fast-fail work journals.
    error_code: Option<String>,
    error_message: Option<String>,
}
