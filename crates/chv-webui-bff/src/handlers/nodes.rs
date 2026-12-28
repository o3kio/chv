use axum::{extract::State, response::Json};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

use crate::audit::{commit_adopted_mutation, AuditTicket};
use crate::auth::{require_admin, require_operator_or_admin, BearerToken};
use crate::handlers::list_query::{
    normalize_query_filter, normalize_token_filter, order_by_clause, parse_filters, parse_page,
    parse_sort, push_contains_filter, SortDirection, SortState,
};
use crate::router::AppState;
use crate::BffError;
use chv_controlplane_store::{
    normalize_chv_certificate_serial, CertificateRevocationRepository, EventAppendInput,
    HugepageInventoryRecord, HugepageInventoryRepository, RevokeCertificateInput,
};
use chv_controlplane_types::domain::{
    ActorId, EventSeverity, EventType, NodeId, ResourceId, ResourceKind,
};

use chv_controlplane_types::cluster::{contract_health, derive_node_health, node_is_schedulable};

pub async fn list_nodes(
    BearerToken(_claims): BearerToken,
    State(state): State<AppState>,
    axum::Json(payload): axum::Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, BffError> {
    let page = parse_page(&payload);
    let raw_sort = parse_sort(&payload, "node_id", SortDirection::Asc)?;
    let (sort_field, order_clause) = node_sort_clause(&raw_sort)?;
    let sort = SortState {
        field: sort_field,
        direction: raw_sort.direction,
        direction_explicit: raw_sort.direction_explicit,
    };
    let filters = parse_filters(&payload)?;

    let mut where_sql = String::from(" WHERE n.removed_at IS NULL");
    let mut bindings: Vec<String> = Vec::new();
    let mut applied: BTreeMap<String, String> = BTreeMap::new();

    for (raw_key, raw_value) in &filters {
        match raw_key.to_ascii_lowercase().as_str() {
            "query" => {
                if let Some(query) = normalize_query_filter(raw_value) {
                    let predicate = push_contains_filter(
                        &["n.node_id", "n.display_name", "n.hostname"],
                        &query,
                        &mut bindings,
                    );
                    where_sql.push_str(" AND ");
                    where_sql.push_str(&predicate);
                    applied.insert("query".to_string(), query);
                }
            }
            "state" => {
                if let Some(token) = normalize_token_filter(raw_value) {
                    match token.as_str() {
                        "online" | "ready" => {
                            where_sql.push_str(
                                " AND (LOWER(COALESCE(nos.observed_state, 'Unknown')) LIKE '%ready' OR LOWER(COALESCE(nos.observed_state, 'Unknown')) = 'online')",
                            );
                        }
                        "offline" => {
                            where_sql.push_str(
                                " AND LOWER(COALESCE(nos.observed_state, 'Unknown')) = 'unreachable'",
                            );
                        }
                        "error" => {
                            where_sql.push_str(
                                " AND LOWER(COALESCE(nos.observed_state, 'Unknown')) = 'failed'",
                            );
                        }
                        "hostready" | "storageready" | "networkready" | "tenantready"
                        | "degraded" | "draining" | "maintenance" | "failed" | "unreachable"
                        | "discovered" | "bootstrapping" | "unknown" => {
                            bindings.push(token.clone());
                            where_sql.push_str(
                                " AND LOWER(COALESCE(nos.observed_state, 'Unknown')) = ?",
                            );
                        }
                        _ => {
                            return Err(BffError::BadRequest(format!(
                                "invalid node state filter '{raw_value}': expected one of HostReady, StorageReady, NetworkReady, TenantReady, Degraded, Draining, Maintenance, Failed, Unreachable, Discovered, Bootstrapping, Unknown, online, ready, offline, error"
                            )))
                        }
                    }
                    applied.insert("state".to_string(), token);
                }
            }
            "maintenance" => {
                if let Some(token) = normalize_token_filter(raw_value) {
                    match token.as_str() {
                        "true" => where_sql.push_str(
                            " AND COALESCE(nds.desired_state = 'Maintenance', 0) = 1",
                        ),
                        "false" => where_sql.push_str(
                            " AND COALESCE(nds.desired_state = 'Maintenance', 0) = 0",
                        ),
                        _ => {
                            return Err(BffError::BadRequest(format!(
                                "invalid node maintenance filter '{raw_value}': expected 'true' or 'false'"
                            )))
                        }
                    }
                    applied.insert("maintenance".to_string(), token);
                }
            }
            _ => {
                return Err(BffError::BadRequest(format!(
                    "unsupported node filter '{raw_key}': supported filters are query, state, maintenance"
                )))
            }
        }
    }

    // This route renders derived facts (`operator_health`,
    // `placement_projection`, `identity_revoked`, evidence age) from the
    // current clock and denylist. Caching the rendered body would serve a
    // stale `Healthy`/`schedulable: true` across a D-CL3 boundary or a
    // revocation, so the list is always rebuilt. `get_node` is uncached for
    // the same reason. Because every request is rebuilt from the database,
    // one query/caller can never observe another query/caller's results.
    let from_sql = r#"
        FROM nodes n
        LEFT JOIN node_observed_state nos ON n.node_id = nos.node_id
        LEFT JOIN node_desired_state nds ON n.node_id = nds.node_id
        LEFT JOIN node_inventory ni ON n.node_id = ni.node_id
        LEFT JOIN (
            SELECT resource_id, COUNT(*) AS active_tasks
            FROM operations
            WHERE resource_kind = 'node'
              AND status IN ('Pending', 'Accepted', 'Running')
            GROUP BY resource_id
        ) task_counts ON n.node_id = task_counts.resource_id
        LEFT JOIN (
            SELECT node_id, COUNT(*) AS alerts
            FROM alerts
            WHERE status IN ('open','firing')
            GROUP BY node_id
        ) alert_counts ON n.node_id = alert_counts.node_id
    "#;
    let count_sql = format!("SELECT COUNT(*) {from_sql} {where_sql}");
    let mut count_query = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(count_sql.as_str()));
    for binding in &bindings {
        count_query = count_query.bind(binding.clone());
    }
    let total_count = count_query
        .fetch_one(&state.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to count nodes: {}", e)))?;
    let total_pages = (total_count as u64).div_ceil(u64::from(page.page_size));

    let select_sql = format!(
        r#"
        SELECT
            n.node_id,
            n.display_name AS name,
            COALESCE(nos.observed_state, 'Unknown') AS state,
            COALESCE(NULLIF(nds.desired_state, ''), 'TenantReady') AS desired_state,
            COALESCE(nos.health_status, 'unknown') AS health,
            COALESCE(CAST(ni.cpu_count AS TEXT), '') AS cpu,
            CASE WHEN ni.memory_bytes IS NULL THEN ''
                 WHEN ni.memory_bytes >= 1073741824 THEN printf('%.1f GiB', CAST(ni.memory_bytes AS REAL)/1073741824.0)
                 WHEN ni.memory_bytes >= 1048576 THEN printf('%.1f MiB', CAST(ni.memory_bytes AS REAL)/1048576.0)
                 WHEN ni.memory_bytes >= 1024 THEN printf('%.1f KiB', CAST(ni.memory_bytes AS REAL)/1024.0)
                 ELSE printf('%d B', ni.memory_bytes) END AS memory,
            CASE WHEN ni.disk_bytes IS NULL THEN ''
                 WHEN ni.disk_bytes >= 1073741824 THEN printf('%.1f GiB', CAST(ni.disk_bytes AS REAL)/1073741824.0)
                 WHEN ni.disk_bytes >= 1048576 THEN printf('%.1f MiB', CAST(ni.disk_bytes AS REAL)/1048576.0)
                 WHEN ni.disk_bytes >= 1024 THEN printf('%.1f KiB', CAST(ni.disk_bytes AS REAL)/1024.0)
                 ELSE printf('%d B', ni.disk_bytes) END AS storage,
            '' AS network,
            COALESCE(n.agent_version, '') AS version,
            COALESCE(nds.desired_state = 'Maintenance', false) AS maintenance,
            COALESCE(nds.scheduling_paused, false) AS scheduling_paused,
            COALESCE(task_counts.active_tasks, 0) AS active_tasks,
            COALESCE(alert_counts.alerts, 0) AS alerts,
            COALESCE(ni.hypervisor_capabilities, '') AS hypervisor_capabilities,
            COALESCE(ni.cpu_count, 0) AS cpu_threads,
            COALESCE(ni.memory_bytes, 0) AS memory_bytes,
            COALESCE((
                SELECT SUM(COALESCE(vds.cpu_count, 0))
                FROM live_vms v
                JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
                WHERE COALESCE(vds.target_node_id, v.node_id) = n.node_id
            ), 0) AS committed_cpu,
            COALESCE((
                SELECT SUM(COALESCE(vds.memory_bytes, 0))
                FROM live_vms v
                JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
                WHERE COALESCE(vds.target_node_id, v.node_id) = n.node_id
            ), 0) AS committed_memory,
            {evidence_age} AS evidence_age_seconds,
            CASE WHEN nos.node_id IS NULL THEN 0 ELSE 1 END AS has_observation,
            {inventory_age} AS inventory_age_seconds,
            CASE WHEN ni.node_id IS NULL THEN 0 ELSE 1 END AS has_inventory,
            COALESCE(ni.storage_classes, '') AS storage_classes,
            COALESCE(ni.network_capabilities, '') AS network_capabilities,
            COALESCE(ni.labels, '') AS labels,
            CASE WHEN EXISTS (
                SELECT 1 FROM node_certificate_revocations r
                WHERE (
                    n.certificate_serial IS NOT NULL
                    AND TRIM(n.certificate_serial) <> ''
                    AND r.certificate_serial = n.certificate_serial
                ) OR (
                    n.server_certificate_serial IS NOT NULL
                    AND TRIM(n.server_certificate_serial) <> ''
                    AND r.certificate_serial = n.server_certificate_serial
                )
            ) THEN 1 ELSE 0 END AS identity_revoked
        {from_sql}
        {where_sql}
        ORDER BY {order_clause}
        LIMIT ? OFFSET ?
        "#,
        evidence_age = NODE_EVIDENCE_AGE_SQL,
        inventory_age = NODE_INVENTORY_AGE_SQL,
    );

    let mut query = sqlx::query_as::<_, NodeRow>(sqlx::AssertSqlSafe(select_sql.as_str()));
    for binding in bindings {
        query = query.bind(binding);
    }
    query = query.bind(i64::from(page.page_size)).bind(page.offset);
    let rows = query
        .fetch_all(&state.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to list nodes: {}", e)))?;

    let now_ms = chv_common::now_unix_ms();
    let hugepages_by_node: BTreeMap<String, Value> =
        HugepageInventoryRepository::new(state.pool.clone())
            .list_all()
            .await
            .map_err(|e| {
                BffError::Internal(format!("failed to list node hugepage inventory: {e}"))
            })?
            .into_iter()
            .map(|record| {
                let value = hugepage_inventory_json(&record, now_ms);
                (record.node_id, value)
            })
            .collect();

    let items: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|r| {
            let identity_revoked = r.identity_revoked != 0;
            let placement = placement_projection(&r, identity_revoked);
            let schedulable = placement
                .get("schedulable")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let hugepage_inventory = hugepages_by_node
                .get(&r.node_id)
                .cloned()
                .unwrap_or(Value::Null);
            json!({
                "node_id": r.node_id,
                "name": r.name,
                "cluster": "",
                "state": r.state,
                "health": operator_health(&r),
                "cpu": r.cpu,
                "memory": r.memory,
                "storage": r.storage,
                "network": r.network,
                "version": r.version,
                "maintenance": r.maintenance,
                "active_tasks": r.active_tasks,
                "alerts": r.alerts,
                "hypervisor_capabilities": parse_caps(&r.hypervisor_capabilities),
                "hugepage_inventory": hugepage_inventory,
                "schedulable": schedulable,
                "identity_revoked": identity_revoked,
                "placement": placement,
            })
        })
        .collect();

    let response = Json(json!({
        "items": items,
        "page": {
            "page": page.page,
            "page_size": page.page_size,
            "total_items": total_count,
            "total_pages": total_pages,
        },
        "filters": {
            "applied": applied
        },
        "sort": {
            "field": sort.field,
            "direction": sort.direction.as_str(),
        },
    }));
    Ok(response)
}

const NODE_EVIDENCE_AGE_SQL: &str = "CASE WHEN nos.last_seen_at IS NULL OR nos.last_seen_at = '' THEN NULL ELSE MAX(0, (CAST((julianday('now') - julianday(nos.last_seen_at)) * 86400000 AS INTEGER) + 999) / 1000) END";
const NODE_INVENTORY_AGE_SQL: &str = "CASE WHEN ni.last_reported_at IS NULL OR ni.last_reported_at = '' THEN NULL ELSE MAX(0, (CAST((julianday('now') - julianday(ni.last_reported_at)) * 86400000 AS INTEGER) + 999) / 1000) END";

/// SQL projection of `contract_health(derive_node_health(...))`.
///
/// The list response renders `operator_health(&row)`, which depends on
/// observation presence, stale heartbeat/inventory evidence, and the
/// `Unreachable` overlay. Sorting must use the exact same derived value rather
/// than the raw persisted `health_status` column, otherwise SQL ordering can
/// disagree with the health shown on the page.
fn node_derived_health_sql() -> String {
    format!(
        "CASE \
         WHEN nos.node_id IS NULL THEN 'unknown' \
         WHEN COALESCE(nos.observed_state, 'Unknown') = 'Unreachable' THEN 'unreachable' \
         WHEN ({evidence_age}) IS NULL THEN 'unknown' \
         WHEN ({evidence_age}) > 30 THEN 'unreachable' \
         WHEN ({inventory_age}) IS NULL OR ({inventory_age}) > 45 THEN 'degraded' \
         WHEN ({evidence_age}) > 15 THEN 'degraded' \
         WHEN LOWER(TRIM(COALESCE(nos.health_status, ''))) = 'healthy' THEN 'healthy' \
         WHEN LOWER(TRIM(COALESCE(nos.health_status, ''))) IN ('degraded', 'warning', 'critical') THEN 'degraded' \
         ELSE 'unknown' END",
        evidence_age = NODE_EVIDENCE_AGE_SQL,
        inventory_age = NODE_INVENTORY_AGE_SQL,
    )
}

fn node_sort_clause(sort: &SortState) -> Result<(String, String), BffError> {
    let key = sort.field.trim().to_ascii_lowercase();
    let derived_health_sql = node_derived_health_sql();
    let (canonical, expression, nullable) = match key.as_str() {
        "node_id" | "nodeid" | "id" => ("node_id", "n.node_id", false),
        "name" | "display_name" | "displayname" => ("name", "LOWER(n.display_name)", false),
        "cluster" => ("cluster", "''", false),
        "state" => (
            "state",
            "LOWER(COALESCE(nos.observed_state, 'Unknown'))",
            false,
        ),
        "health" => ("health", derived_health_sql.as_str(), false),
        "cpu" | "cpu_threads" | "cputhreads" | "cpu_count" | "cpucount" => {
            ("cpu", "ni.cpu_count", true)
        }
        "memory" | "memory_bytes" | "memorybytes" => ("memory", "ni.memory_bytes", true),
        "storage" | "disk" | "disk_bytes" | "diskbytes" => ("storage", "ni.disk_bytes", true),
        "version" => ("version", "LOWER(COALESCE(n.agent_version, ''))", false),
        "maintenance" => (
            "maintenance",
            "CASE WHEN COALESCE(nds.desired_state = 'Maintenance', 0) = 1 THEN 1 ELSE 0 END",
            false,
        ),
        "active_tasks" | "activetasks" => {
            ("active_tasks", "COALESCE(task_counts.active_tasks, 0)", false)
        }
        "alerts" => ("alerts", "COALESCE(alert_counts.alerts, 0)", false),
        "hypervisor_capabilities" | "hypervisorcapabilities" | "capabilities" => (
            "hypervisor_capabilities",
            "LOWER(COALESCE(ni.hypervisor_capabilities, ''))",
            false,
        ),
        _ => {
            return Err(BffError::BadRequest(format!(
                "unsupported node sort field '{}': supported fields are node_id, name, cluster, state, health, cpu, memory, storage, version, maintenance, active_tasks, alerts, hypervisor_capabilities",
                sort.field
            )))
        }
    };
    Ok((
        canonical.to_string(),
        order_by_clause(expression, sort.direction, nullable, "n.node_id"),
    ))
}

pub async fn get_node(
    BearerToken(_claims): BearerToken,
    State(state): State<AppState>,
    axum::Json(payload): axum::Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, BffError> {
    let node_id = payload
        .get("node_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing node_id".into()))?;

    let row = sqlx::query_as::<_, NodeRow>(
        r#"
        SELECT
            n.node_id,
            n.display_name AS name,
            COALESCE(nos.observed_state, 'Unknown') AS state,
            COALESCE(NULLIF(nds.desired_state, ''), 'TenantReady') AS desired_state,
            COALESCE(nos.health_status, 'unknown') AS health,
            COALESCE(CAST(ni.cpu_count AS TEXT), '') AS cpu,
            CASE WHEN ni.memory_bytes IS NULL THEN ''
                 WHEN ni.memory_bytes >= 1073741824 THEN printf('%.1f GiB', CAST(ni.memory_bytes AS REAL)/1073741824.0)
                 WHEN ni.memory_bytes >= 1048576 THEN printf('%.1f MiB', CAST(ni.memory_bytes AS REAL)/1048576.0)
                 WHEN ni.memory_bytes >= 1024 THEN printf('%.1f KiB', CAST(ni.memory_bytes AS REAL)/1024.0)
                 ELSE printf('%d B', ni.memory_bytes) END AS memory,
            CASE WHEN ni.disk_bytes IS NULL THEN ''
                 WHEN ni.disk_bytes >= 1073741824 THEN printf('%.1f GiB', CAST(ni.disk_bytes AS REAL)/1073741824.0)
                 WHEN ni.disk_bytes >= 1048576 THEN printf('%.1f MiB', CAST(ni.disk_bytes AS REAL)/1048576.0)
                 WHEN ni.disk_bytes >= 1024 THEN printf('%.1f KiB', CAST(ni.disk_bytes AS REAL)/1024.0)
                 ELSE printf('%d B', ni.disk_bytes) END AS storage,
            '' AS network,
            COALESCE(n.agent_version, '') AS version,
            COALESCE(nds.desired_state = 'Maintenance', false) AS maintenance,
            COALESCE(nds.scheduling_paused, false) AS scheduling_paused,
            COALESCE(task_counts.active_tasks, 0) AS active_tasks,
            COALESCE(alert_counts.alerts, 0) AS alerts,
            COALESCE(ni.hypervisor_capabilities, '') AS hypervisor_capabilities,
            COALESCE(ni.cpu_count, 0) AS cpu_threads,
            COALESCE(ni.memory_bytes, 0) AS memory_bytes,
            COALESCE((
                SELECT SUM(COALESCE(vds.cpu_count, 0))
                FROM live_vms v
                JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
                WHERE COALESCE(vds.target_node_id, v.node_id) = n.node_id
            ), 0) AS committed_cpu,
            COALESCE((
                SELECT SUM(COALESCE(vds.memory_bytes, 0))
                FROM live_vms v
                JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
                WHERE COALESCE(vds.target_node_id, v.node_id) = n.node_id
            ), 0) AS committed_memory,
            CASE WHEN nos.last_seen_at IS NULL OR nos.last_seen_at = '' THEN NULL
                 ELSE MAX(0, (CAST((julianday('now') - julianday(nos.last_seen_at)) * 86400000 AS INTEGER) + 999) / 1000)
            END AS evidence_age_seconds,
            CASE WHEN nos.node_id IS NULL THEN 0 ELSE 1 END AS has_observation,
            CASE WHEN ni.last_reported_at IS NULL OR ni.last_reported_at = '' THEN NULL
                 ELSE MAX(0, (CAST((julianday('now') - julianday(ni.last_reported_at)) * 86400000 AS INTEGER) + 999) / 1000)
            END AS inventory_age_seconds,
            CASE WHEN ni.node_id IS NULL THEN 0 ELSE 1 END AS has_inventory,
            COALESCE(ni.storage_classes, '') AS storage_classes,
            COALESCE(ni.network_capabilities, '') AS network_capabilities,
            COALESCE(ni.labels, '') AS labels,
            CASE WHEN EXISTS (
                SELECT 1 FROM node_certificate_revocations r
                WHERE (
                    n.certificate_serial IS NOT NULL
                    AND TRIM(n.certificate_serial) <> ''
                    AND r.certificate_serial = n.certificate_serial
                ) OR (
                    n.server_certificate_serial IS NOT NULL
                    AND TRIM(n.server_certificate_serial) <> ''
                    AND r.certificate_serial = n.server_certificate_serial
                )
            ) THEN 1 ELSE 0 END AS identity_revoked
        FROM nodes n
        LEFT JOIN node_observed_state nos ON n.node_id = nos.node_id
        LEFT JOIN node_desired_state nds ON n.node_id = nds.node_id
        LEFT JOIN node_inventory ni ON n.node_id = ni.node_id
        LEFT JOIN (
            SELECT resource_id, COUNT(*) AS active_tasks
            FROM operations
            WHERE resource_kind = 'node'
              AND status IN ('Pending', 'Accepted', 'Running')
            GROUP BY resource_id
        ) task_counts ON n.node_id = task_counts.resource_id
        LEFT JOIN (
            SELECT node_id, COUNT(*) AS alerts
            FROM alerts
            WHERE status IN ('open','firing')
            GROUP BY node_id
        ) alert_counts ON n.node_id = alert_counts.node_id
        WHERE n.node_id = $1 AND n.removed_at IS NULL
        "#,
    )
    .bind(node_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to get node: {}", e)))?;

    match row {
        Some(r) => {
            let now_ms = chv_common::now_unix_ms();
            let hugepage_inventory = HugepageInventoryRepository::new(state.pool.clone())
                .list_all()
                .await
                .map_err(|e| {
                    BffError::Internal(format!("failed to get node hugepage inventory: {e}"))
                })?
                .into_iter()
                .find(|record| record.node_id == node_id)
                .map(|record| hugepage_inventory_json(&record, now_ms))
                .unwrap_or(Value::Null);
            let hosted_vms = sqlx::query_as::<_, HostedVmRow>(
                r#"
                SELECT
                    v.vm_id,
                    v.display_name AS name,
                    -- #368 P3: same Failed-wins precedence as the VM list
                    -- and detail views (vms.rs) — an agent-reported Failed
                    -- state always wins over the desired power state, so a
                    -- terminally-failed create never shows as the phantom
                    -- desired state on the node's hosted-VM list.
                    CASE
                        WHEN vos.runtime_status IN ('Failed', 'Pending') THEN vos.runtime_status
                        WHEN vos.observed_power_state IS NOT NULL
                             AND TRIM(vos.observed_power_state) != ''
                             AND LOWER(TRIM(vos.observed_power_state)) != 'unknown'
                            THEN TRIM(vos.observed_power_state)
                        WHEN vos.health_status IS NOT NULL
                             AND TRIM(vos.health_status) != ''
                             AND LOWER(vos.health_status) != 'unknown'
                            THEN vos.runtime_status
                        ELSE CASE
                            WHEN vos.runtime_status IS NULL
                                 OR TRIM(vos.runtime_status) = ''
                                THEN COALESCE(vds.desired_power_state, vos.runtime_status, 'Unknown')
                            WHEN LOWER(TRIM(vos.runtime_status)) = 'unknown' THEN 'Unknown'
                            WHEN vds.desired_power_state IS NOT NULL
                                 AND LOWER(TRIM(vds.desired_power_state)) = LOWER(TRIM(vos.runtime_status))
                                THEN vds.desired_power_state
                            ELSE vos.runtime_status
                        END
                    END AS power_state,
                    -- #799: same qualified desired/observed/authority fields
                    -- as the VM list/detail views, so the node's hosted-VM
                    -- table never presents the projection as an observation.
                    COALESCE(vds.desired_power_state, 'Unknown') AS desired_power_state,
                    CASE
                        WHEN vos.runtime_status IN ('Failed', 'Pending') THEN vos.runtime_status
                        WHEN vos.observed_power_state IS NOT NULL
                             AND TRIM(vos.observed_power_state) != ''
                             AND LOWER(TRIM(vos.observed_power_state)) != 'unknown'
                            THEN TRIM(vos.observed_power_state)
                        WHEN vos.health_status IS NOT NULL
                             AND TRIM(vos.health_status) != ''
                             AND LOWER(vos.health_status) != 'unknown'
                            THEN vos.runtime_status
                        ELSE NULL
                    END AS observed_power_state,
                    CASE
                        WHEN vos.runtime_status IN ('Failed', 'Pending') THEN 'authority'
                        WHEN vos.observed_power_state IS NOT NULL
                             AND TRIM(vos.observed_power_state) != ''
                             AND LOWER(TRIM(vos.observed_power_state)) != 'unknown'
                            THEN 'observed'
                        WHEN vos.health_status IS NOT NULL
                             AND TRIM(vos.health_status) != ''
                             AND LOWER(vos.health_status) != 'unknown'
                            THEN 'observed'
                        WHEN vds.desired_power_state IS NOT NULL
                             AND (vos.runtime_status IS NULL
                                  OR TRIM(vos.runtime_status) = ''
                                  OR (LOWER(TRIM(vos.runtime_status)) != 'unknown'
                                      AND LOWER(TRIM(vos.runtime_status)) = LOWER(TRIM(vds.desired_power_state))))
                            THEN 'desired'
                        ELSE 'unknown'
                    END AS power_state_source,
                    COALESCE(vos.last_error, '') AS last_error,
                    COALESCE(vos.health_status, 'unknown') AS health,
                    COALESCE(CAST(vds.cpu_count AS TEXT), '') AS cpu,
                    CASE WHEN vds.memory_bytes IS NULL THEN ''
                         WHEN vds.memory_bytes >= 1073741824 THEN printf('%.1f GiB', CAST(vds.memory_bytes AS REAL)/1073741824.0)
                         WHEN vds.memory_bytes >= 1048576 THEN printf('%.1f MiB', CAST(vds.memory_bytes AS REAL)/1048576.0)
                         WHEN vds.memory_bytes >= 1024 THEN printf('%.1f KiB', CAST(vds.memory_bytes AS REAL)/1024.0)
                         ELSE printf('%d B', vds.memory_bytes) END AS memory
                FROM live_vms v
                LEFT JOIN vm_desired_state vds ON v.vm_id = vds.vm_id
                LEFT JOIN vm_observed_state vos ON v.vm_id = vos.vm_id
                WHERE v.node_id = $1
                ORDER BY v.vm_id
                "#,
            )
            .bind(node_id)
            .fetch_all(&state.pool)
            .await
            .map_err(|e| BffError::Internal(format!("failed to get hosted vms: {}", e)))?;

            let hosted_vms_json: Vec<Value> = hosted_vms
                .into_iter()
                .map(|vm| {
                    json!({
                        "vm_id": vm.vm_id,
                        "name": vm.name,
                        "power_state": vm.power_state,
                        "desired_power_state": vm.desired_power_state,
                        "observed_power_state": vm.observed_power_state,
                        "power_state_source": vm.power_state_source,
                        "last_error": vm.last_error,
                        "health": vm.health,
                        "cpu": vm.cpu,
                        "memory": vm.memory,
                    })
                })
                .collect();

            let recent_tasks = sqlx::query_as::<_, RecentTaskRow>(
                r#"
                SELECT
                    operation_id AS task_id,
                    status,
                    operation_type AS summary,
                    operation_type AS operation,
                    CAST(strftime('%s', requested_at) AS INTEGER) * 1000 AS started_unix_ms,
                    error_code,
                    error_message
                FROM operations
                WHERE resource_kind = 'node' AND resource_id = $1
                ORDER BY requested_at DESC
                LIMIT 5
                "#,
            )
            .bind(node_id)
            .fetch_all(&state.pool)
            .await
            .map_err(|e| BffError::Internal(format!("failed to get recent tasks: {}", e)))?;

            let tasks_json: Vec<Value> = recent_tasks
                .into_iter()
                .map(|t| {
                    json!({
                        "task_id": t.task_id,
                        "status": t.status,
                        "summary": t.summary,
                        "operation": t.operation,
                        "started_unix_ms": t.started_unix_ms,
                        // #502: NULL until a terminal failure records a
                        // cause — passed through verbatim, never
                        // fabricated.
                        "error_code": t.error_code,
                        "error_message": t.error_message,
                    })
                })
                .collect();

            let configuration: Vec<Value> = vec![
                json!({"label": "Host ID", "value": r.node_id.clone()}),
                json!({"label": "Version", "value": r.version.clone()}),
                json!({"label": "CPU capacity", "value": r.cpu.clone()}),
                json!({"label": "Memory capacity", "value": r.memory.clone()}),
                json!({"label": "Storage backend", "value": "zfs"}),
                json!({"label": "Hypervisor Capabilities", "value": parse_caps(&r.hypervisor_capabilities).join(", ")}),
            ];

            let sections = vec![
                json!({"id": "summary", "label": "Summary"}),
                json!({"id": "vms", "label": "Instances", "count": hosted_vms_json.len()}),
                json!({"id": "tasks", "label": "Tasks", "count": tasks_json.len()}),
                json!({"id": "configuration", "label": "Configuration"}),
            ];
            let placement = placement_projection(&r, r.identity_revoked != 0);
            let schedulable = placement
                .get("schedulable")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);

            Ok(Json(json!({
                "state": "ready",
                "summary": {
                    "node_id": r.node_id,
                    "name": r.name,
                    "cluster": "",
                    "state": r.state,
                    "health": operator_health(&r),
                    "version": r.version,
                    "cpu": r.cpu,
                    "memory": r.memory,
                    "storage": r.storage,
                    "network": r.network,
                    "maintenance": r.maintenance,
                    "scheduling": !r.scheduling_paused,
                    "hypervisor_capabilities": parse_caps(&r.hypervisor_capabilities),
                    "hugepage_inventory": hugepage_inventory,
                    "schedulable": schedulable,
                    "identity_revoked": r.identity_revoked != 0,
                    "placement": placement,
                },
                "sections": sections,
                "hostedVms": hosted_vms_json,
                "recentTasks": tasks_json,
                "configuration": configuration,
            })))
        }
        None => Err(BffError::NotFound(format!("node {} not found", node_id))),
    }
}

pub async fn mutate_node(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    require_operator_or_admin(&claims)?;
    let node_id = payload
        .get("node_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing node_id".into()))?
        .to_string();
    ticket.set_resource(Some("node"), Some(&node_id));

    let action = payload
        .get("action")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing action".into()))?
        .to_string();

    let allow_workload_stop = payload
        .get("allow_workload_stop")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let force = payload
        .get("force")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let reason = payload
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();

    let response = match action.as_str() {
        "remove" => {
            // Destructive identity change: admin only. The reason is durable
            // evidence on the revocation/tombstone, so require it here rather
            // than persisting an empty audit reason.
            require_admin(&claims)?;
            if reason.is_empty() {
                return Err(BffError::BadRequest(
                    "reason is required for node removal".into(),
                ));
            }
            state
                .mutations
                .remove_node_with_audit(
                    node_id,
                    allow_workload_stop,
                    reason,
                    claims.sub,
                    ticket.as_ref(),
                )
                .await?
        }
        "drain" => {
            state
                .mutations
                .drain_node_with_audit(node_id, allow_workload_stop, claims.sub, ticket.as_ref())
                .await?
        }
        "enter_maintenance" => {
            state
                .mutations
                .enter_maintenance_with_audit(node_id, reason, force, claims.sub, ticket.as_ref())
                .await?
        }
        _ => {
            state
                .mutations
                .mutate_node_with_audit(node_id, action, claims.sub, ticket.as_ref())
                .await?
        }
    };

    state.cache.invalidate("nodes:").await;
    state.cache.invalidate("overview").await;
    Ok(Json(json!({
        "accepted": response.accepted,
        "task_id": response.task_id,
        "node_id": response.node_id,
        "summary": response.summary,
    })))
}

/// Manual enrollment recovery: clears the agent cache so the next agent restart
/// triggers a fresh enrollment bootstrap. Returns instructions for the operator.
pub async fn enroll_node(
    BearerToken(claims): BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
) -> Result<Json<Value>, BffError> {
    require_admin(&claims)?;
    let cache_path = Path::new("/var/lib/chv/cache/agent-cache.json");
    let cache_existed = cache_path.exists();

    // The cache-file removal is a local operational side effect that cannot
    // join a SQLite transaction. Commit the request's audit evidence first
    // (with the bootstrap-token readiness check), then perform the removal:
    // a crash after the commit cannot lose the request's audit row, and a
    // removal failure is patched onto the pending outbox row by the
    // middleware as a failed outcome.
    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin enrollment audit tx: {e}")))?;
    let token_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM bootstrap_tokens WHERE used_at IS NULL")
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| BffError::Internal(format!("failed to check bootstrap tokens: {}", e)))?;
    commit_adopted_mutation(tx, ticket.as_ref()).await?;

    if cache_existed {
        match tokio::fs::remove_file(cache_path).await {
            Ok(_) => {}
            Err(e) => {
                return Err(BffError::Internal(format!(
                    "failed to remove agent cache: {}",
                    e
                )));
            }
        }
    }

    let token_ready = token_count > 0;

    state.cache.invalidate("nodes:").await;
    state.cache.invalidate("overview").await;
    Ok(Json(json!({
        "success": true,
        "cache_cleared": cache_existed,
        "token_ready": token_ready,
        "message": if cache_existed {
            "Agent enrollment cache cleared. Restart the agent service to complete enrollment: sudo systemctl restart chv-agent"
        } else {
            "No stale enrollment cache found. If the agent is not enrolling, ensure the bootstrap token is valid and restart the agent service."
        },
    })))
}

/// `POST /v1/nodes/revoke-certificate` (admin only).
///
/// Adds the node certificate serial to the durable denylist checked by the
/// gRPC peer-identity interceptor. Body:
///
/// ```json
/// {"node_id":"node-a","certificate_serial":"0a3f7b2c","reason":"host compromise"}
/// ```
///
/// `certificate_serial` is optional. When omitted, the request **contains the
/// node**: every serial ever issued to it in the durable history — current
/// client/server, the bounded predecessor, and superseded rotation generations
/// still inside their validity window — is denylisted in one transaction.
/// When supplied, only that serial is denylisted, so an operator can retire a
/// stale/previous certificate without taking down the node's current identity.
/// `expires_at` (RFC 3339) is optional pruning metadata only — a row always
/// denies its serial regardless of that value.
///
/// Idempotent: a repeat request for already-revoked serials returns 200 with
/// `already_revoked: true`, keeps the original reason/time/actor, and does not
/// duplicate audit events. Revoking also burns certificate rotation for the
/// serial: the store's compare-and-swap refuses it, forcing re-enrollment.
pub async fn revoke_node_certificate(
    BearerToken(claims): BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, BffError> {
    require_admin(&claims)?;

    let node_id_text = payload
        .get("node_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| BffError::BadRequest("node_id is required".into()))?;
    let node_id = NodeId::new(node_id_text.to_string())
        .map_err(|e| BffError::BadRequest(format!("invalid node_id: {e}")))?;
    ticket.set_resource(Some("node"), Some(node_id.as_str()));

    let reason = payload
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            BffError::BadRequest(
                "reason is required: record why the certificate is being revoked".into(),
            )
        })?;
    if reason.len() > 1024 {
        return Err(BffError::BadRequest(
            "reason must not exceed 1024 bytes".into(),
        ));
    }

    let expires_at = payload
        .get("expires_at")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(value) = expires_at {
        chv_common::datetime::parse_rfc3339(value).map_err(|e| {
            BffError::BadRequest(format!(
                "expires_at must be RFC 3339, e.g. 2027-01-01T00:00:00Z: {e}"
            ))
        })?;
    }

    // Verify the node exists and read both recorded identities. A missing node
    // is a 404 (likely a typo). The node-client serial is the compatibility
    // `certificate_serial`/`active_serial`; the node-server serial is the
    // second identity.
    let recorded = state.node_repo.get_certificate_serials(&node_id).await?;
    let recorded_client = recorded
        .certificate_serial
        .as_deref()
        .map(str::trim)
        .filter(|serial| !serial.is_empty());
    let recorded_server = recorded
        .server_certificate_serial
        .as_deref()
        .map(str::trim)
        .filter(|serial| !serial.is_empty());
    let legacy_client_only = recorded_server.is_none();

    let repo = CertificateRevocationRepository::new(state.pool.clone());

    // Explicit serial: keep the single-serial semantics. An operator may be
    // revoking a stale/previous certificate, and must not silently take down
    // the node's other (current) identity.
    if let Some(raw) = payload
        .get("certificate_serial")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let certificate_serial = normalize_chv_certificate_serial(raw).ok_or_else(|| {
            BffError::BadRequest(format!(
                "certificate_serial must be the canonical CHV serial stored in \
                 nodes.certificate_serial: exactly 8 lowercase hex characters (e.g. \
                 \"0a3f7b2c\"). Got {raw:?}. Note: `openssl x509 -serial` prints the DER \
                 integer as HEX (typically 16+ characters), which is a different value; \
                 revoking it would create a row that no certificate matches. Read \
                 nodes.certificate_serial instead."
            ))
        })?;

        let insert = ticket.as_ref().map(|t| t.outbox_insert());
        let outcome = repo
            .revoke_node_certificate_serial_with_audit(
                &RevokeCertificateInput {
                    certificate_serial: &certificate_serial,
                    node_id: node_id.as_str(),
                    reason,
                    revoked_by: Some(claims.username.as_str()),
                    revoked_at: None,
                    expires_at,
                },
                insert.as_ref(),
            )
            .await?;
        if insert.is_some() {
            ticket.mark_committed();
        }
        let newly_revoked: Vec<String> = if outcome.already_revoked {
            Vec::new()
        } else {
            vec![certificate_serial.clone()]
        };
        let revoked_credential_ids = outcome.revoked_credential_ids;
        emit_revocation_audit(
            &state,
            &claims.username,
            &node_id,
            reason,
            expires_at,
            &newly_revoked,
            &revoked_credential_ids,
        )
        .await;

        let revocation = outcome.revocation;
        // The list/detail projections are derived from the denylist. Make the
        // next read observe the revocation immediately even though the list
        // route itself no longer caches rendered bodies.
        state.cache.invalidate("nodes:").await;
        state.cache.invalidate("overview").await;
        return Ok(Json(json!({
            "node_id": revocation.node_id,
            "certificate_serial": revocation.certificate_serial,
            "revoked_serials": [certificate_serial],
            "newly_revoked_serials": newly_revoked,
            "legacy_client_only": legacy_client_only,
            "reason": revocation.reason,
            "revoked_at": revocation.revoked_at,
            "revoked_by": revocation.revoked_by,
            "expires_at": revocation.expires_at,
            "already_revoked": outcome.already_revoked,
            "active_serial": recorded.certificate_serial,
            "revoked_credential_ids": revoked_credential_ids,
        })));
    }

    // Default: contain the node. Revoke every recorded identity and every
    // serial in the durable issuance history in one transaction, so a
    // compromise cannot leave a superseded-but-unexpired generation usable.
    if recorded_client.is_none() && recorded_server.is_none() {
        return Err(BffError::BadRequest(format!(
            "node {node_id} has no recorded certificate serials (legacy enrollment); \
             pass certificate_serial explicitly"
        )));
    }

    let insert = ticket.as_ref().map(|t| t.outbox_insert());
    let outcome = repo
        .revoke_node_identities_with_audit(
            node_id.as_str(),
            reason,
            Some(claims.username.as_str()),
            None,
            expires_at,
            insert.as_ref(),
        )
        .await?;
    if insert.is_some() {
        ticket.mark_committed();
    }
    let already_revoked = outcome.newly_revoked.is_empty();

    // One audit event per newly denied serial: the journal names every
    // generation this containment retired, and a retry emits none.
    for serial in &outcome.newly_revoked {
        emit_revocation_audit(
            &state,
            &claims.username,
            &node_id,
            reason,
            expires_at,
            std::slice::from_ref(serial),
            &outcome.revoked_credential_ids,
        )
        .await;
    }

    // Report every identity this request targeted, in current, predecessor,
    // then issuance-history order, so a repeat still names the full set.
    let revoked_serials = outcome.targeted_serials;
    // `revoke_node_identities` committed at least one row (the check above
    // guaranteed a serial existed) and the primary row is the compatibility
    // shape for old clients. Read it after commit so reason/actor/timestamp
    // reflect the first authoritative revocation, not a retry.
    let primary_serial = revoked_serials.first().ok_or_else(|| {
        BffError::Internal("revocation committed without a recorded serial".into())
    })?;
    let primary = repo
        .get(primary_serial)
        .await?
        .ok_or_else(|| BffError::Internal("revocation row vanished after commit".into()))?;

    state.cache.invalidate("nodes:").await;
    state.cache.invalidate("overview").await;
    Ok(Json(json!({
        "node_id": primary.node_id,
        "certificate_serial": primary.certificate_serial,
        "revoked_serials": revoked_serials,
        "newly_revoked_serials": outcome.newly_revoked,
        "legacy_client_only": legacy_client_only,
        "reason": primary.reason,
        "revoked_at": primary.revoked_at,
        "revoked_by": primary.revoked_by,
        "expires_at": primary.expires_at,
        "already_revoked": already_revoked,
        "active_serial": recorded.certificate_serial,
        "revoked_credential_ids": outcome.revoked_credential_ids,
    })))
}

/// Record one audit event for a revocation request.
///
/// Best-effort: the security boundary (the denylist row) is already committed,
/// so a failed audit append is logged rather than turned into a false failure.
/// Only newly-denied serials are emitted, so a retry cannot inflate the
/// journal, and every newly denied serial is named.
async fn emit_revocation_audit(
    state: &AppState,
    actor: &str,
    node_id: &NodeId,
    reason: &str,
    expires_at: Option<&str>,
    newly_revoked: &[String],
    revoked_credential_ids: &[String],
) {
    if newly_revoked.is_empty() && revoked_credential_ids.is_empty() {
        return;
    }
    let serials = newly_revoked.join(", ");
    let credential_ids = revoked_credential_ids.join(", ");
    tracing::warn!(
        target: "audit",
        user = %actor,
        action = "revoke_node_certificate",
        resource_kind = "node",
        resource_id = %node_id,
        certificate_serials = %serials,
        node_credential_ids = %credential_ids,
        reason = %reason,
        "node certificate(s) and per-node agent credential(s) revoked"
    );

    let event = EventAppendInput {
        occurred_unix_ms: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or_default(),
        event_type: EventType::Audit,
        severity: EventSeverity::Warning,
        resource_kind: Some(ResourceKind::Node),
        resource_id: ResourceId::new(node_id.as_str().to_string()).ok(),
        node_id: Some(node_id.clone()),
        operation_id: None,
        actor_id: ActorId::new(actor.to_string()).ok(),
        requested_by: Some(actor.to_string()),
        correlation_id: None,
        message: format!(
            "node certificate revoked for {node_id} (serials {serials}, credential ids \
             {credential_ids}): {reason}"
        ),
        details: Some(
            json!({
                "certificate_serials": newly_revoked,
                "revoked_node_credential_ids": revoked_credential_ids,
                "reason": reason,
                "expires_at": expires_at,
            })
            .to_string(),
        ),
    };
    if let Err(error) = state.event_repo.append(&event).await {
        tracing::warn!(
            %error,
            node_id = %node_id,
            "failed to append certificate-revocation audit event"
        );
    }
}

#[derive(sqlx::FromRow)]
struct NodeRow {
    node_id: String,
    name: String,
    state: String,
    desired_state: String,
    health: String,
    cpu: String,
    memory: String,
    storage: String,
    network: String,
    version: String,
    maintenance: bool,
    scheduling_paused: bool,
    active_tasks: i32,
    alerts: i32,
    hypervisor_capabilities: String,
    cpu_threads: i64,
    memory_bytes: i64,
    committed_cpu: i64,
    committed_memory: i64,
    evidence_age_seconds: Option<i64>,
    has_observation: i64,
    inventory_age_seconds: Option<i64>,
    storage_classes: String,
    network_capabilities: String,
    labels: String,
    identity_revoked: i64,
}

fn parse_caps(raw: &str) -> Vec<String> {
    if raw.is_empty() {
        return Vec::new();
    }
    serde_json::from_str(raw).unwrap_or_else(|_| vec![raw.to_string()])
}

/// Additive operator readback of the persisted node hugepage inventory. The
/// stored facts are rendered verbatim (including non-OK detail); freshness is
/// derived, and an absent/withdrawn report is JSON null rather than fabricated.
fn hugepage_inventory_json(record: &HugepageInventoryRecord, now_ms: i64) -> Value {
    let pools: Vec<Value> = record
        .pools
        .iter()
        .map(|pool| {
            json!({
                "page_size_bytes": pool.page_size_bytes,
                "total_pages": pool.total_pages,
                "free_pages": pool.free_pages,
                "reserved_pages": pool.reserved_pages,
                "surplus_pages": pool.surplus_pages,
            })
        })
        .collect();
    json!({
        "status": record.status.as_str(),
        "default_page_size_bytes": record.default_page_size_bytes,
        "probed_unix_ms": record.probed_unix_ms,
        "updated_at": record.updated_at,
        "fresh": record.is_fresh(now_ms, chv_controlplane_store::HUGEPAGE_INVENTORY_STALE_AFTER_MS),
        "detail": record.detail,
        "pools": pools,
    })
}

/// One node's derived health on the CP receipt clock (D-CL3).
fn node_derived_health(row: &NodeRow) -> &'static str {
    derive_node_health(
        row.has_observation != 0,
        &row.state,
        Some(row.health.as_str()),
        row.evidence_age_seconds,
        row.inventory_age_seconds,
    )
}

/// The operator-facing `health` field is the derived value, not the agent's
/// last declared status. Projecting the declaration meant an unreachable node
/// kept rendering `Healthy` forever after its last report; the contract
/// vocabulary is `healthy|degraded|unreachable|unknown` and a stale projection
/// must never be presented as healthy.
fn operator_health(row: &NodeRow) -> &'static str {
    contract_health(node_derived_health(row))
}

/// The cluster-1.0 placement projection for the node list/detail.
///
/// `schedulable` is the same predicate placement uses: `TenantReady`, not
/// paused, fresh CP-received evidence and inventory, derived health
/// `healthy`, and advertised capacity. Capacity is committed live-VM
/// vCPU/memory, not a second free-space counter. A node whose current
/// client or server certificate serial is denylisted is never schedulable.
fn placement_projection(row: &NodeRow, identity_revoked: bool) -> Value {
    let health = node_derived_health(row);
    let schedulable = node_is_schedulable(
        &row.state,
        Some(&row.desired_state),
        health,
        row.evidence_age_seconds,
        row.inventory_age_seconds,
        row.scheduling_paused,
    ) && row.cpu_threads > 0
        && row.memory_bytes > 0
        && !identity_revoked;
    let labels: std::collections::BTreeMap<String, String> =
        serde_json::from_str(&row.labels).unwrap_or_default();

    json!({
        "schedulable": schedulable,
        "identity_revoked": identity_revoked,
        "derived_health": health,
        "evidence_age_seconds": row.evidence_age_seconds,
        "inventory_age_seconds": row.inventory_age_seconds,
        "cpu_threads": row.cpu_threads,
        "memory_bytes": row.memory_bytes,
        "cpu_committed": row.committed_cpu,
        "memory_committed": row.committed_memory,
        "cpu_free": (row.cpu_threads - row.committed_cpu).max(0),
        "memory_free": (row.memory_bytes - row.committed_memory).max(0),
        "storage_classes": parse_caps(&row.storage_classes),
        "network_capabilities": parse_caps(&row.network_capabilities),
        "labels": labels,
    })
}

#[derive(sqlx::FromRow)]
struct HostedVmRow {
    vm_id: String,
    name: String,
    power_state: String,
    desired_power_state: String,
    observed_power_state: Option<String>,
    power_state_source: String,
    last_error: Option<String>,
    health: String,
    cpu: String,
    memory: String,
}

#[derive(sqlx::FromRow)]
struct RecentTaskRow {
    task_id: String,
    status: String,
    summary: String,
    operation: String,
    started_unix_ms: Option<i64>,
    // #502: the terminal-failure cause the fast-fail work journals.
    error_code: Option<String>,
    error_message: Option<String>,
}
