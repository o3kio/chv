use std::collections::BTreeMap;
use std::convert::Infallible;
use std::time::Duration;

use axum::response::sse::{Event, Sse};
use axum::{extract::State, response::Json};
use serde_json::{json, Value};
use tokio::time::interval;
use tokio_stream::wrappers::IntervalStream;
use tokio_stream::StreamExt;

use crate::handlers::list_query::{
    normalize_query_filter, normalize_token_filter, order_by_clause, parse_filters, parse_page,
    parse_sort, push_contains_filter, SortDirection, SortState,
};
use crate::router::AppState;
use crate::BffError;

/// Accepted `status` filter aliases mapped to the canonical echoed value and
/// stored operation-status vocabulary. The validation error is derived from
/// this table so the message cannot drift from the accepted aliases.
const TASK_STATUS_FILTERS: &[(&str, &str, &[&str])] = &[
    ("queued", "queued", &["Pending", "Accepted"]),
    ("pending", "pending", &["Pending"]),
    ("accepted", "accepted", &["Accepted"]),
    ("running", "running", &["Running"]),
    ("retry-pending", "retry-pending", &["RetryPending"]),
    ("retry_pending", "retry-pending", &["RetryPending"]),
    ("retrypending", "retry-pending", &["RetryPending"]),
    ("succeeded", "succeeded", &["Succeeded"]),
    ("success", "succeeded", &["Succeeded"]),
    ("completed", "succeeded", &["Succeeded"]),
    ("failed", "failed", &["Failed"]),
    ("error", "failed", &["Failed"]),
    ("rejected", "rejected", &["Rejected"]),
    ("cancelled", "cancelled", &["Cancelled"]),
    ("canceled", "cancelled", &["Cancelled"]),
    ("superseded", "superseded", &["Stale"]),
    ("stale", "superseded", &["Stale"]),
    ("conflict", "conflict", &["Conflict"]),
    (
        "awaiting-operator-input",
        "awaiting-operator-input",
        &["AwaitingOperatorInput"],
    ),
    (
        "awaiting_operator_input",
        "awaiting-operator-input",
        &["AwaitingOperatorInput"],
    ),
    (
        "awaitingoperatorinput",
        "awaiting-operator-input",
        &["AwaitingOperatorInput"],
    ),
];

fn task_status_filter(token: &str) -> Option<(&'static str, &'static [&'static str])> {
    TASK_STATUS_FILTERS
        .iter()
        .find(|(alias, _, _)| *alias == token)
        .map(|(_, canonical, statuses)| (*canonical, *statuses))
}

fn task_status_filter_expected() -> String {
    TASK_STATUS_FILTERS
        .iter()
        .map(|(alias, _, _)| *alias)
        .collect::<Vec<_>>()
        .join(", ")
}

pub async fn list_tasks(
    crate::auth::BearerToken(_claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    axum::Json(req): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    let page = parse_page(&req);
    let mut raw_sort = parse_sort(&req, "started_unix_ms", SortDirection::Desc)?;
    let (sort_field, order_clause) = task_sort_clause(&mut raw_sort)?;
    let sort = SortState {
        field: sort_field,
        direction: raw_sort.direction,
        direction_explicit: raw_sort.direction_explicit,
    };
    let filters = parse_filters(&req)?;

    let mut where_sql = String::from(" WHERE 1=1");
    let mut bindings: Vec<String> = Vec::new();
    let mut applied: BTreeMap<String, String> = BTreeMap::new();

    for (raw_key, raw_value) in &filters {
        match raw_key.to_ascii_lowercase().as_str() {
            "status" => {
                if let Some(token) = normalize_token_filter(raw_value) {
                    let Some((canonical, statuses)) = task_status_filter(&token) else {
                        return Err(BffError::BadRequest(format!(
                            "invalid task status filter '{raw_value}': expected one of {}",
                            task_status_filter_expected()
                        )));
                    };
                    let placeholders = vec!["?"; statuses.len()].join(", ");
                    where_sql.push_str(&format!(" AND status IN ({placeholders})"));
                    for status in statuses {
                        bindings.push((*status).to_string());
                    }
                    applied.insert("status".to_string(), canonical.to_string());
                }
            }
            "resource_kind" | "resourcekind" => {
                if let Some(token) = normalize_token_filter(raw_value) {
                    match token.as_str() {
                        "vm" | "node" | "volume" | "network" => bindings.push(token.clone()),
                        _ => {
                            return Err(BffError::BadRequest(format!(
                                "invalid task resource_kind filter '{raw_value}': expected one of vm, node, volume, network"
                            )))
                        }
                    }
                    where_sql.push_str(" AND LOWER(resource_kind) = ?");
                    applied.insert("resource_kind".to_string(), token);
                }
            }
            "query" => {
                if let Some(query) = normalize_query_filter(raw_value) {
                    let predicate = push_contains_filter(
                        &[
                            "operation_id",
                            "operation_type",
                            "resource_id",
                            "requested_by",
                            "error_code",
                        ],
                        &query,
                        &mut bindings,
                    );
                    where_sql.push_str(" AND ");
                    where_sql.push_str(&predicate);
                    applied.insert("query".to_string(), query);
                }
            }
            "window" => {
                if let Some(token) = normalize_token_filter(raw_value) {
                    match token.as_str() {
                        "24h" => {
                            bindings.push("-24 hours".to_string());
                            where_sql.push_str(
                                " AND requested_at > strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ?)",
                            );
                        }
                        "7d" => {
                            bindings.push("-7 days".to_string());
                            where_sql.push_str(
                                " AND requested_at > strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ?)",
                            );
                        }
                        "30d" => {
                            bindings.push("-30 days".to_string());
                            where_sql.push_str(
                                " AND requested_at > strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ?)",
                            );
                        }
                        "active" => {
                            where_sql.push_str(
                                " AND status IN ('Pending', 'Accepted', 'Running', 'RetryPending', 'AwaitingOperatorInput')",
                            );
                        }
                        _ => {
                            return Err(BffError::BadRequest(format!(
                                "invalid task window filter '{raw_value}': expected one of active, 24h, 7d, 30d, all"
                            )))
                        }
                    }
                    applied.insert("window".to_string(), token);
                }
            }
            _ => {
                return Err(BffError::BadRequest(format!(
                    "unsupported task filter '{raw_key}': supported filters are status, resource_kind, query, window"
                )))
            }
        }
    }

    // Task rows transition independently of BFF mutations and are not cached,
    // so one query/caller can never observe another query/caller's results.
    let select_sql = r#"
        SELECT
            operation_id AS task_id,
            status,
            operation_type AS operation,
            resource_kind,
            resource_id,
            requested_by AS actor,
            CAST(strftime('%s', requested_at) AS INTEGER) * 1000 AS started_unix_ms,
            CAST(strftime('%s', completed_at) AS INTEGER) * 1000 AS finished_unix_ms,
            error_code,
            error_message
        FROM operations"#;
    let count_sql = format!("SELECT COUNT(*) FROM operations{where_sql}");
    let mut count_query = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(count_sql.as_str()));
    for binding in &bindings {
        count_query = count_query.bind(binding.clone());
    }
    let total_count = count_query
        .fetch_one(&state.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to count tasks: {}", e)))?;

    let query_sql = format!("{select_sql}{where_sql} ORDER BY {order_clause} LIMIT ? OFFSET ?");
    let mut query = sqlx::query_as::<_, TaskRow>(sqlx::AssertSqlSafe(query_sql.as_str()));
    for binding in bindings {
        query = query.bind(binding);
    }
    query = query.bind(i64::from(page.page_size)).bind(page.offset);

    let rows = query
        .fetch_all(&state.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to list tasks: {}", e)))?;

    let total = total_count as u64;
    let total_pages = total.div_ceil(u64::from(page.page_size));

    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "task_id": r.task_id,
                "status": r.status,
                "operation": r.operation,
                "resource_kind": r.resource_kind,
                "resource_id": r.resource_id.unwrap_or_default(),
                "actor": r.actor.unwrap_or_default(),
                "started_unix_ms": r.started_unix_ms,
                "finished_unix_ms": r.finished_unix_ms,
                // #502: the terminal-failure cause the fast-fail work
                // (#498/#500) journals — NULL until a failure records
                // it, passed through verbatim (never fabricated, never
                // a generic placeholder).
                "error_code": r.error_code,
                "error_message": r.error_message,
            })
        })
        .collect();

    Ok(Json(json!({
        "items": items,
        "page": {
            "page": page.page,
            "page_size": page.page_size,
            "total_items": total,
            "total_pages": total_pages,
        },
        "filters": {
            "applied": applied
        },
        "sort": {
            "field": sort.field,
            "direction": sort.direction.as_str(),
        },
    })))
}

fn task_sort_clause(sort: &mut SortState) -> Result<(String, String), BffError> {
    let key = sort.field.trim().to_ascii_lowercase();
    let (canonical, expression, nullable) = match key.as_str() {
        "started_unix_ms" | "startedunixms" | "started" | "started_at" | "startedat"
        | "requested_at" | "requestedat" => (
            "started_unix_ms",
            "CAST(strftime('%s', requested_at) AS INTEGER)",
            true,
        ),
        "finished_unix_ms" | "finishedunixms" | "finished" | "completed_at"
        | "completedat" | "completed" => (
            "finished_unix_ms",
            "CAST(strftime('%s', completed_at) AS INTEGER)",
            true,
        ),
        "duration" | "ops_duration" | "opsduration" => (
            "duration",
            "CASE WHEN completed_at IS NOT NULL AND completed_at <> '' AND requested_at IS NOT NULL AND requested_at <> '' THEN (julianday(completed_at) - julianday(requested_at)) END",
            true,
        ),
        "status" => ("status", "status", false),
        "operation" | "operation_type" | "operationtype" => {
            ("operation", "LOWER(operation_type)", false)
        }
        "task_id" | "taskid" | "operation_id" | "operationid" | "id" => {
            ("task_id", "operation_id", false)
        }
        "resource_kind" | "resourcekind" | "resource" => {
            ("resource_kind", "LOWER(resource_kind)", false)
        }
        "resource_id" | "resourceid" => {
            ("resource_id", "LOWER(COALESCE(resource_id, ''))", false)
        }
        "actor" | "requested_by" | "requestedby" => {
            ("actor", "LOWER(COALESCE(requested_by, ''))", false)
        }
        _ => {
            return Err(BffError::BadRequest(format!(
                "unsupported task sort field '{}': supported fields are task_id, operation, status, resource_kind, resource_id, actor, started_unix_ms, finished_unix_ms, duration",
                sort.field
            )))
        }
    };
    // Apply the default direction against the canonical field after aliases
    // such as `started`/`requested_at` have been resolved. Otherwise aliases of
    // the descending default field would fall back to ascending.
    if !sort.direction_explicit {
        sort.direction = if canonical == "started_unix_ms" {
            SortDirection::Desc
        } else {
            SortDirection::Asc
        };
    }
    Ok((
        canonical.to_string(),
        order_by_clause(expression, sort.direction, nullable, "operation_id"),
    ))
}

pub async fn get_task(
    crate::auth::BearerToken(_claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    // The house /get convention (vms/get, nodes/get, volumes/get,
    // networks/get — #372 DP6): 400 on a missing id, 404 on an unknown
    // one, and the payload nested under a single top-level key
    // (`detail`, the networks/get spelling). The item shape is
    // byte-identical to list_tasks' items — the same keys
    // `chvctl task list` prints — so a poller and a lister render the
    // same row.
    let task_id = payload
        .get("task_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing task_id".into()))?;

    let row = sqlx::query_as::<_, TaskRow>(
        r#"
        SELECT
            operation_id AS task_id,
            status,
            operation_type AS operation,
            resource_kind,
            resource_id,
            requested_by AS actor,
            CAST(strftime('%s', requested_at) AS INTEGER) * 1000 AS started_unix_ms,
            CAST(strftime('%s', completed_at) AS INTEGER) * 1000 AS finished_unix_ms,
            error_code,
            error_message
        FROM operations
        WHERE operation_id = ?
        "#,
    )
    .bind(task_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to get task: {}", e)))?;

    match row {
        Some(r) => Ok(Json(json!({
            "detail": {
                "task_id": r.task_id,
                "status": r.status,
                "operation": r.operation,
                "resource_kind": r.resource_kind,
                "resource_id": r.resource_id.unwrap_or_default(),
                "actor": r.actor.unwrap_or_default(),
                "started_unix_ms": r.started_unix_ms,
                "finished_unix_ms": r.finished_unix_ms,
                // #502: same two keys as the list items — the item
                // shape here is byte-identical to list_tasks' by
                // design (#372 DP6), so the terminal-failure cause
                // rides along (NULL until a failure records it).
                "error_code": r.error_code,
                "error_message": r.error_message,
            }
        }))),
        None => Err(BffError::NotFound(format!("task {} not found", task_id))),
    }
}

pub async fn stream_tasks(
    crate::auth::BearerToken(_claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Sse<impl tokio_stream::Stream<Item = Result<Event, Infallible>>> {
    let pool = state.pool.clone();
    let resource_ids_filter: Vec<String> = params
        .get("resource_ids")
        .map(|s| {
            s.split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let resource_kinds_filter: Vec<String> = params
        .get("resource_kinds")
        .map(|s| {
            s.split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let tick_interval = interval(Duration::from_secs(3));
    let stream = IntervalStream::new(tick_interval).then(move |_tick| {
        let pool = pool.clone();
        let ids = resource_ids_filter.clone();
        let kinds = resource_kinds_filter.clone();

        async move {
            let mut sql = String::from(
                r#"
                SELECT
                    operation_id AS task_id,
                    status,
                    operation_type AS summary,
                    resource_kind,
                    resource_id,
                    CAST(strftime('%s', requested_at) AS INTEGER) * 1000 AS event_unix_ms,
                    error_code,
                    error_message
                FROM operations
                WHERE requested_at > strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-30 seconds')
                "#,
            );

            if !ids.is_empty() {
                sql.push_str(" AND resource_id IN (");
                for (i, _id) in ids.iter().enumerate() {
                    if i > 0 {
                        sql.push(',');
                    }
                    sql.push_str(&format!("${}", i + 1));
                }
                sql.push(')');
            }

            if !kinds.is_empty() {
                let offset = ids.len();
                sql.push_str(" AND resource_kind IN (");
                for (i, _kind) in kinds.iter().enumerate() {
                    if i > 0 {
                        sql.push(',');
                    }
                    sql.push_str(&format!("${}", i + 1 + offset));
                }
                sql.push(')');
            }

            sql.push_str(" ORDER BY requested_at DESC LIMIT 100");

            let mut query = sqlx::query_as::<_, TaskStreamRow>(sqlx::AssertSqlSafe(sql.as_str()));
            for id in &ids {
                query = query.bind(id);
            }
            for kind in &kinds {
                query = query.bind(kind);
            }

            let rows = match query.fetch_all(&pool).await {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!("stream_tasks db query failed: {}", e);
                    vec![]
                }
            };

            let payload = json!({
                "items": rows.into_iter().map(|r| json!({
                    "task_id": r.task_id,
                    "status": r.status,
                    "summary": r.summary,
                    "resource_kind": r.resource_kind,
                    "resource_id": r.resource_id.unwrap_or_default(),
                    "event_unix_ms": r.event_unix_ms,
                    // #502: the terminal-failure cause, same pass-through
                    // discipline as the list/get items above.
                    "error_code": r.error_code,
                    "error_message": r.error_message,
                })).collect::<Vec<Value>>()
            });

            Ok::<Event, Infallible>(Event::default().data(payload.to_string()))
        }
    });

    Sse::new(stream).keep_alive(
        axum::response::sse::KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keep-alive"),
    )
}

#[derive(sqlx::FromRow)]
struct TaskStreamRow {
    task_id: String,
    status: String,
    summary: String,
    resource_kind: String,
    resource_id: Option<String>,
    event_unix_ms: Option<i64>,
    error_code: Option<String>,
    error_message: Option<String>,
}

#[derive(sqlx::FromRow)]
struct TaskRow {
    task_id: String,
    status: String,
    operation: String,
    resource_kind: String,
    resource_id: Option<String>,
    actor: Option<String>,
    started_unix_ms: Option<i64>,
    finished_unix_ms: Option<i64>,
    error_code: Option<String>,
    error_message: Option<String>,
}
