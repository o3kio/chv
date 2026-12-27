use axum::{extract::State, response::Json};
use serde_json::{json, Value};
use sqlx::Row;

use crate::router::AppState;
use crate::BffError;

pub async fn get_metrics(
    crate::auth::BearerToken(_claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    axum::Json(_payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    // #792: `live_vms` excludes succeeded-delete tombstones. Counts join it
    // so a retained internal `vms` row is never reported as a live workload.
    let vm_total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM live_vms")
        .fetch_one(&state.pool)
        .await
        .unwrap_or(0);

    // Only observed-known states are counted. An explicit observed power
    // state wins; otherwise a legacy real health observation of
    // runtime_status qualifies. A core-managed desired projection with
    // unknown health is never counted as running/stopped.
    let vm_running: i64 = sqlx::query_scalar(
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
                    AND COALESCE(TRIM(vos.health_status), 'Unknown') != ''
                    AND LOWER(COALESCE(TRIM(vos.health_status), 'Unknown')) != 'unknown'
                )
              )
        "#,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap_or(0);

    let vm_stopped: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*) FROM vm_observed_state vos
        JOIN live_vms v ON v.vm_id = vos.vm_id
        WHERE vos.runtime_status NOT IN ('Failed', 'Pending')
          AND (
                (
                    vos.observed_power_state IS NOT NULL
                    AND TRIM(vos.observed_power_state) != ''
                    AND LOWER(TRIM(vos.observed_power_state)) != 'unknown'
                    AND LOWER(TRIM(vos.observed_power_state)) = 'stopped'
                )
                OR (
                    NOT (
                        vos.observed_power_state IS NOT NULL
                        AND TRIM(vos.observed_power_state) != ''
                        AND LOWER(TRIM(vos.observed_power_state)) != 'unknown'
                    )
                    AND vos.runtime_status = 'Stopped'
                    AND COALESCE(TRIM(vos.health_status), 'Unknown') != ''
                    AND LOWER(COALESCE(TRIM(vos.health_status), 'Unknown')) != 'unknown'
                )
              )
        "#,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap_or(0);

    let vm_error: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*) FROM vm_observed_state vos
        JOIN live_vms v ON v.vm_id = vos.vm_id
        WHERE LOWER(vos.health_status) = 'error'
        "#,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap_or(0);

    // #1254: focused balloon adoption/reclaim read-model counters. Only
    // explicitly configured rows count; NULL (absent) preserves pre-#1254
    // balloon-less VMs and is never fabricated as a device.
    let vm_balloon_configured: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM vm_desired_state vds \
         JOIN live_vms v ON v.vm_id = vds.vm_id \
         WHERE vds.balloon_enabled = 1",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap_or(0);
    let vm_balloon_targeted: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM vm_desired_state vds \
         JOIN live_vms v ON v.vm_id = vds.vm_id \
         WHERE vds.balloon_enabled = 1 AND vds.balloon_size_bytes > 0",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap_or(0);

    let node_total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM nodes WHERE removed_at IS NULL")
        .fetch_one(&state.pool)
        .await
        .unwrap_or(0);

    let node_online: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM node_observed_state WHERE LOWER(health_status) = 'healthy' AND node_id NOT IN (SELECT node_id FROM nodes WHERE removed_at IS NOT NULL)",
    )
    .fetch_one(&state.pool)
    .await
    .unwrap_or(0);

    // Top consumers: latest metric per running VM, ordered by memory used desc
    let top_consumers_rows = sqlx::query(
        r#"
        SELECT
            m.vm_id,
            v.display_name,
            m.cpu_percent,
            m.memory_bytes_used,
            m.memory_bytes_total,
            m.memory_actual_bytes,
            m.disk_bytes_read,
            m.disk_bytes_written,
            m.net_bytes_rx,
            m.net_bytes_tx
        FROM vm_metrics m
        JOIN (
            SELECT vm_id, MAX(collected_at) AS latest
            FROM vm_metrics
            GROUP BY vm_id
        ) latest ON m.vm_id = latest.vm_id AND m.collected_at = latest.latest
        JOIN live_vms v ON v.vm_id = m.vm_id
        JOIN vm_observed_state s ON s.vm_id = m.vm_id
         AND s.runtime_status NOT IN ('Failed', 'Pending')
         AND (
              (
                  s.observed_power_state IS NOT NULL
                  AND TRIM(s.observed_power_state) != ''
                  AND LOWER(TRIM(s.observed_power_state)) != 'unknown'
                  AND LOWER(TRIM(s.observed_power_state)) = 'running'
              )
              OR (
                  NOT (
                      s.observed_power_state IS NOT NULL
                      AND TRIM(s.observed_power_state) != ''
                      AND LOWER(TRIM(s.observed_power_state)) != 'unknown'
                  )
                  AND s.runtime_status = 'Running'
                  AND COALESCE(TRIM(s.health_status), 'Unknown') != ''
                  AND LOWER(COALESCE(TRIM(s.health_status), 'Unknown')) != 'unknown'
              )
             )
        ORDER BY m.memory_bytes_used DESC
        LIMIT 10
        "#,
    )
    .fetch_all(&state.pool)
    .await
    .unwrap_or_default();

    let mut top_consumers = Vec::new();
    for row in top_consumers_rows {
        top_consumers.push(json!({
            "vm_id": row.try_get::<String, _>("vm_id").unwrap_or_default(),
            "display_name": row.try_get::<String, _>("display_name").unwrap_or_default(),
            "cpu_percent": row.try_get::<f64, _>("cpu_percent").unwrap_or(0.0),
            "memory_bytes_used": row.try_get::<i64, _>("memory_bytes_used").unwrap_or(0),
            "memory_bytes_total": row.try_get::<i64, _>("memory_bytes_total").unwrap_or(0),
            // #1254: live actual memory when reported; absent stays null.
            "memory_actual_bytes": row
                .try_get::<Option<i64>, _>("memory_actual_bytes")
                .ok()
                .flatten()
                .map_or(Value::Null, |bytes| json!(bytes)),
            "disk_bytes_read": row.try_get::<i64, _>("disk_bytes_read").unwrap_or(0),
            "disk_bytes_written": row.try_get::<i64, _>("disk_bytes_written").unwrap_or(0),
            "net_bytes_rx": row.try_get::<i64, _>("net_bytes_rx").unwrap_or(0),
            "net_bytes_tx": row.try_get::<i64, _>("net_bytes_tx").unwrap_or(0),
        }));
    }

    Ok(Json(json!({
        "vms": {
            "total": vm_total,
            "running": vm_running,
            "stopped": vm_stopped,
            "error": vm_error,
            "balloon_configured": vm_balloon_configured,
            "balloon_targeted": vm_balloon_targeted
        },
        "nodes": {
            "total": node_total,
            "online": node_online
        },
        "top_consumers": top_consumers
    })))
}
