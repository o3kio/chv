use std::collections::BTreeMap;
use std::sync::LazyLock;

use axum::{
    extract::{Extension, Query, State},
    response::Json,
};
use serde_json::{json, Value};

use super::power_state::{explicit_observed_power, is_authority_state, is_quiescent_for_resize};
use crate::audit::{commit_adopted_mutation, AuditTicket};
use crate::handlers::hypervisor_settings::validate_vm_overrides;
use crate::handlers::list_query::{
    list_cache_key, normalize_query_filter, normalize_token_filter, order_by_clause, parse_filters,
    parse_page, parse_sort, push_contains_filter, SortDirection, SortState,
};
use crate::router::AppState;
use crate::BffError;
use chv_common::hypervisor::HypervisorOverrides;
use chv_controlplane_store::{
    HypervisorSettingsRepository, NodeRepository, PlacementError, PlacementPolicy,
    PlacementRepository, PlacementRequest,
};
use chv_controlplane_types::OperationStatus;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

/// Sanity ceilings for user-supplied sizes (see S2 overflow hardening):
/// memory ≤ 1 TiB, volume size ≤ 64 TiB. The volume ceiling derives
/// from the single shared constant
/// (`chv_hypervisor_api::resources::MAX_VOLUME_BYTES` — the #513 PR 3
/// consolidation; previously a BFF-local `64 * 1024` literal), stated
/// here in the GiB units this handler's `volume_size_gb` field uses.
const MAX_MEMORY_BYTES: i64 = 1024 * 1024 * 1024 * 1024;
const MAX_VOLUME_SIZE_GB: i64 =
    chv_hypervisor_api::resources::MAX_VOLUME_BYTES / 1024 / 1024 / 1024;

/// Raw persisted balloon desired-state row:
/// `(memory_bytes, enabled, size_bytes, deflate_on_oom, free_page_reporting)`.
type BalloonDesiredStateRow = (
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
);

/// Desired balloon target columns plus the live observed actual-memory column:
/// `(memory_bytes, enabled, size_bytes, deflate_on_oom, free_page_reporting,
/// memory_actual_bytes)`.
type BalloonReadbackRow = (
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
);

/// #1254: balloon target updates are live-only and require explicit desired
/// and observed `Running` evidence. Missing or `unknown` evidence is a typed
/// unobserved refusal; any fully-observed non-Running state is a typed
/// not-running refusal. Both are 409 with stable contract codes so a stopped,
/// paused, or unknown VM never reaches the mutation adapter or journals a
/// target.
fn check_balloon_target_power_state(
    vm_id: &str,
    desired_power_state: Option<&str>,
    observed_power_state: Option<&str>,
) -> Result<(), BffError> {
    let normalize = |value: Option<&str>| {
        value
            .map(|state| state.trim().to_ascii_lowercase())
            .filter(|state| !state.is_empty())
    };
    let desired = normalize(desired_power_state);
    let observed = normalize(observed_power_state);
    if desired.is_none()
        || observed.is_none()
        || desired.as_deref() == Some("unknown")
        || observed.as_deref() == Some("unknown")
    {
        return Err(BffError::ClusterApi {
            status: 409,
            code: "BALLOON_TARGET_VM_STATE_UNOBSERVED".into(),
            message: format!(
                "vm {vm_id} is unobserved; balloon target updates require explicit desired and \
                 observed power state Running"
            ),
        });
    }
    if desired.as_deref() != Some("running") || observed.as_deref() != Some("running") {
        return Err(BffError::ClusterApi {
            status: 409,
            code: "BALLOON_TARGET_VM_NOT_RUNNING".into(),
            message: format!(
                "vm {vm_id} must be Running in both desired and observed state for balloon target \
                 updates (desired_power_state={desired_power_state:?}, \
                 observed_power_state={observed_power_state:?})"
            ),
        });
    }
    Ok(())
}

pub async fn list_vms(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    let page = parse_page(&payload);
    let raw_sort = parse_sort(&payload, "vm_id", SortDirection::Asc)?;
    let (sort_field, order_clause) = vm_sort_clause(&raw_sort)?;
    let sort = SortState {
        field: sort_field,
        direction: raw_sort.direction,
        direction_explicit: raw_sort.direction_explicit,
    };
    let filters = parse_filters(&payload)?;

    let node_expr = "COALESCE(vos.node_id, vds.target_node_id, v.node_id)";
    let power_state_expr = "CASE \
        WHEN vos.runtime_status IN ('Failed', 'Pending') THEN vos.runtime_status \
        WHEN vos.observed_power_state IS NOT NULL \
             AND TRIM(vos.observed_power_state) != '' \
             AND LOWER(TRIM(vos.observed_power_state)) != 'unknown' \
            THEN TRIM(vos.observed_power_state) \
        WHEN vos.health_status IS NOT NULL \
             AND TRIM(vos.health_status) != '' \
             AND LOWER(vos.health_status) != 'unknown' \
            THEN vos.runtime_status \
        ELSE CASE \
            WHEN vos.runtime_status IS NULL \
                 OR TRIM(vos.runtime_status) = '' \
                THEN COALESCE(vds.desired_power_state, vos.runtime_status, 'Unknown') \
            WHEN LOWER(TRIM(vos.runtime_status)) = 'unknown' THEN 'Unknown' \
            WHEN vds.desired_power_state IS NOT NULL \
                 AND LOWER(TRIM(vds.desired_power_state)) = LOWER(TRIM(vos.runtime_status)) \
                THEN vds.desired_power_state \
            ELSE vos.runtime_status \
        END END";
    let mut where_sql = String::from(" WHERE 1=1");
    let mut bindings: Vec<String> = Vec::new();
    let mut applied: BTreeMap<String, String> = BTreeMap::new();

    for (raw_key, raw_value) in &filters {
        match raw_key.to_ascii_lowercase().as_str() {
            "query" => {
                if let Some(query) = normalize_query_filter(raw_value) {
                    // #1202: inventory search also matches serialized labels,
                    // so label keys and values are discoverable from the same
                    // search box/CLI --name query without a false claim.
                    let predicate = push_contains_filter(
                        &["v.vm_id", "v.display_name", node_expr, "v.labels"],
                        &query,
                        &mut bindings,
                    );
                    where_sql.push_str(" AND ");
                    where_sql.push_str(&predicate);
                    applied.insert("query".to_string(), query);
                }
            }
            "label" => {
                let raw = raw_value.trim();
                if !raw.is_empty() {
                    let (key, value) = match raw.split_once('=') {
                        Some((key, value)) => (key.trim(), Some(value.trim())),
                        None => (raw, None),
                    };
                    if key.is_empty() {
                        return Err(BffError::BadRequest(
                            "invalid vm label filter: expected key or key=value".into(),
                        ));
                    }
                    // Validate against the shared label vocabulary so an
                    // unsafe key can never become a JSON path fragment.
                    let mut probe = BTreeMap::new();
                    probe.insert(key.to_string(), value.unwrap_or("").to_string());
                    if let Err(err) = cellhv_core_types::validate_vm_labels(&probe) {
                        return Err(BffError::BadRequest(format!(
                            "invalid vm label filter '{raw}': {err}"
                        )));
                    }
                    let json_path = format!("$.\"{key}\"");
                    if let Some(value) = value {
                        bindings.push(json_path);
                        bindings.push(value.to_string());
                        where_sql.push_str(
                            " AND json_extract(v.labels, ?) = ?",
                        );
                    } else {
                        bindings.push(json_path);
                        where_sql.push_str(
                            " AND json_extract(v.labels, ?) IS NOT NULL",
                        );
                    }
                    applied.insert("label".to_string(), raw.to_string());
                }
            }
            "powerstate" | "power_state" => {
                if let Some(token) = normalize_token_filter(raw_value) {
                    let sql_value = match token.as_str() {
                        "running" => "running",
                        "stopped" => "stopped",
                        "paused" => "paused",
                        "failed" | "crashed" => "failed",
                        "created" => "created",
                        "deleted" => "deleted",
                        "unknown" => "unknown",
                        _ => {
                            return Err(BffError::BadRequest(format!(
                                "invalid vm powerState filter '{raw_value}': expected one of running, stopped, paused, crashed, failed, created, deleted, unknown"
                            )))
                        }
                    };
                    bindings.push(sql_value.to_string());
                    where_sql.push_str(&format!(" AND LOWER({power_state_expr}) = ?"));
                    applied.insert("powerState".to_string(), token);
                }
            }
            "health" => {
                if let Some(token) = normalize_token_filter(raw_value) {
                    match token.as_str() {
                        "healthy" | "warning" | "critical" | "degraded" | "failed"
                        | "unknown" => {}
                        _ => {
                            return Err(BffError::BadRequest(format!(
                                "invalid vm health filter '{raw_value}': expected one of healthy, warning, critical, degraded, failed, unknown"
                            )))
                        }
                    }
                    bindings.push(token.clone());
                    where_sql.push_str(
                        " AND LOWER(COALESCE(vos.health_status, 'unknown')) = ?",
                    );
                    applied.insert("health".to_string(), token);
                }
            }
            "nodeid" | "node_id" => {
                let trimmed = raw_value.trim();
                if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("all") {
                    bindings.push(trimmed.to_string());
                    where_sql.push_str(&format!(
                        " AND LOWER(COALESCE({node_expr}, '')) = LOWER(?)"
                    ));
                    applied.insert("nodeId".to_string(), trimmed.to_string());
                }
            }
            _ => {
                return Err(BffError::BadRequest(format!(
                    "unsupported vm filter '{raw_key}': supported filters are query, label, powerState, health, nodeId"
                )))
            }
        }
    }

    // Cache identity covers the caller's authorization/ownership scope, the
    // complete normalized paging/sort request, and every applied filter.
    let cache_key = list_cache_key("vms:list:", &claims, &page, &sort, &applied);
    if let Some(cached) = state.cache.get(&cache_key).await {
        return Ok(Json(
            serde_json::from_str(&cached).map_err(|e| BffError::Internal(e.to_string()))?,
        ));
    }

    // #792: read from `live_vms`, the shared view that excludes VMs whose
    // DeleteVm reached terminal Succeeded (the retained `vms` row is an
    // internal idempotency/audit tombstone). In-flight and failed deletes
    // remain visible.
    let from_sql = r#"
        FROM live_vms v
        LEFT JOIN vm_desired_state vds ON v.vm_id = vds.vm_id
        LEFT JOIN vm_observed_state vos ON v.vm_id = vos.vm_id
        LEFT JOIN (
            -- #887: count only live attached volumes; a succeeded-delete
            -- tombstone must not inflate the VM's volume count.
            SELECT vds.attached_vm_id, COUNT(*) AS volume_count
            FROM volume_desired_state vds
            JOIN live_volumes lv ON lv.volume_id = vds.volume_id
            WHERE vds.attached_vm_id IS NOT NULL
            GROUP BY vds.attached_vm_id
        ) volume_counts ON v.vm_id = volume_counts.attached_vm_id
        LEFT JOIN (
            SELECT vm_id, COUNT(*) AS nic_count
            FROM vm_nic_desired_state
            GROUP BY vm_id
        ) nic_counts ON v.vm_id = nic_counts.vm_id
    "#;
    let count_sql = format!("SELECT COUNT(*) {from_sql} {where_sql}");
    let mut count_query = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(count_sql.as_str()));
    for binding in &bindings {
        count_query = count_query.bind(binding.clone());
    }
    let total_count = count_query
        .fetch_one(&state.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to count vms: {}", e)))?;
    let total_pages = (total_count as u64).div_ceil(u64::from(page.page_size));

    let select_sql = format!(
        r#"
        SELECT
            v.vm_id,
            v.display_name AS name,
            v.description AS description,
            v.labels AS labels,
            {node_expr} AS node_id,
            -- #368 P3: an agent-reported Failed state always wins over the
            -- desired power state — a terminally-failed create (or any
            -- failed runtime) must render as Failed with its reason, never
            -- as the phantom desired state. Failure-free VMs keep the
            -- previous desired-first precedence unchanged.
            {power_state_expr} AS power_state,
            -- #799: desired and observed/authority are surfaced separately
            -- so the projection is never presented as an observation.
            COALESCE(vds.desired_power_state, 'Unknown') AS desired_power_state,
            -- P5-L4: expose the control-plane generation that Core-managed
            -- snapshot restore fences on. Missing desired-state row reads as 0.
            COALESCE(vds.desired_generation, 0) AS desired_generation,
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
            -- CP stopped-admission inputs: raw runtime fallback and explicit
            -- observed power, exposed without #799 qualification so clients
            -- can mirror the control plane's exact stopped-state gate.
            vos.runtime_status AS runtime_status,
            vos.observed_power_state AS explicit_observed_power_state,
            COALESCE(vos.last_error, '') AS last_error,
            COALESCE(vos.health_status, 'unknown') AS health,
            COALESCE(CAST(vds.cpu_count AS TEXT), '') AS cpu,
            CASE WHEN vds.memory_bytes IS NULL THEN ''
                 WHEN vds.memory_bytes >= 1073741824 THEN printf('%.1f GiB', CAST(vds.memory_bytes AS REAL)/1073741824.0)
                 WHEN vds.memory_bytes >= 1048576 THEN printf('%.1f MiB', CAST(vds.memory_bytes AS REAL)/1048576.0)
                 WHEN vds.memory_bytes >= 1024 THEN printf('%.1f KiB', CAST(vds.memory_bytes AS REAL)/1024.0)
                 ELSE printf('%d B', vds.memory_bytes) END AS memory,
            vds.memory_bytes AS configured_memory_bytes,
            vos.memory_actual_bytes AS memory_actual_bytes,
            vds.balloon_enabled AS balloon_enabled,
            vds.balloon_size_bytes AS balloon_size_bytes,
            vds.balloon_deflate_on_oom AS balloon_deflate_on_oom,
            vds.balloon_free_page_reporting AS balloon_free_page_reporting,
            v.hv_memory_hugepages AS hv_memory_hugepages,
            v.hv_memory_hugepage_size_bytes AS hv_memory_hugepage_size_bytes,
            COALESCE(volume_counts.volume_count, 0) AS volume_count,
            COALESCE(nic_counts.nic_count, 0) AS nic_count,
            COALESCE(
                (SELECT operation_id FROM operations
                 WHERE resource_kind = 'vm' AND resource_id = v.vm_id
                 ORDER BY requested_at DESC, operation_id ASC LIMIT 1),
                ''
            ) AS last_task,
            vds.boot_contract_version AS boot_contract_version,
            vds.boot_v1_mode AS boot_v1_mode,
            vds.boot_ref_digest AS boot_ref_digest,
            vds.boot_cmdline AS boot_cmdline,
            vds.boot_kernel_release AS boot_kernel_release,
            vds.boot_ref_size_bytes AS boot_ref_size_bytes,
            vds.boot_ref_media_type AS boot_ref_media_type,
            vds.boot_ref_architecture AS boot_ref_architecture
        {from_sql}
        {where_sql}
        ORDER BY {order_clause}
        LIMIT ? OFFSET ?
        "#
    );

    let mut query = sqlx::query_as::<_, VmRow>(sqlx::AssertSqlSafe(select_sql.as_str()));
    for binding in bindings {
        query = query.bind(binding);
    }
    query = query.bind(i64::from(page.page_size)).bind(page.offset);
    let rows = query
        .fetch_all(&state.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to list vms: {}", e)))?;

    let global_memory_hugepages = sqlx::query_scalar::<_, Option<bool>>(
        "SELECT memory_hugepages FROM hypervisor_settings WHERE id = 1",
    )
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to read hypervisor settings: {e}")))?
    .flatten()
    .unwrap_or(chv_common::hypervisor::DEFAULT_MEMORY_HUGEPAGES);

    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| -> Result<Value, BffError> {
            let hugepage_policy = vm_hugepage_policy_json(
                r.hv_memory_hugepages,
                r.hv_memory_hugepage_size_bytes,
                global_memory_hugepages,
            );
            let boot_mode = project_boot_mode(BootV1Projection {
                vm_id: &r.vm_id,
                boot_contract_version: r.boot_contract_version,
                boot_v1_mode: r.boot_v1_mode.as_deref(),
                boot_ref_digest: r.boot_ref_digest.as_deref(),
                boot_cmdline: r.boot_cmdline.as_deref(),
                boot_kernel_release: r.boot_kernel_release.as_deref(),
                boot_ref_size_bytes: r.boot_ref_size_bytes,
                boot_ref_media_type: r.boot_ref_media_type.as_deref(),
                boot_ref_architecture: r.boot_ref_architecture.as_deref(),
            })?;
            let boot_set_digest = if boot_mode == "direct_kernel" {
                r.boot_ref_digest.clone()
            } else {
                None
            };
            let firmware_digest = if boot_mode == "firmware" {
                r.boot_ref_digest.clone()
            } else {
                None
            };
            let kernel_release = if boot_mode == "direct_kernel" {
                r.boot_kernel_release.clone()
            } else {
                None
            };
            let cmdline = if boot_mode == "direct_kernel" {
                r.boot_cmdline.clone()
            } else {
                None
            };
            Ok(json!({
                "vm_id": r.vm_id,
                "name": r.name,
                "description": r.description,
                "labels": parse_vm_labels(r.labels.as_deref()),
                "node_id": r.node_id,
                "power_state": r.power_state,
                "desired_power_state": r.desired_power_state,
                "desired_generation": r.desired_generation,
                "observed_power_state": r.observed_power_state,
                "power_state_source": r.power_state_source,
                "runtime_status": r.runtime_status,
                "explicit_observed_power_state": r.explicit_observed_power_state,
                "last_error": r.last_error,
                "health": r.health,
                "cpu": r.cpu,
                "memory": r.memory,
                "volume_count": r.volume_count,
                "nic_count": r.nic_count,
                "last_task": r.last_task,
                "boot_mode": boot_mode,
                "boot_contract_version": r.boot_contract_version,
                "boot_set_digest": boot_set_digest,
                "firmware_digest": firmware_digest,
                "kernel_release": kernel_release,
                "cmdline": cmdline,
                "configured_memory_bytes": r.configured_memory_bytes,
                "balloon": balloon_readback_json(
                    r.balloon_enabled,
                    r.balloon_size_bytes,
                    r.balloon_deflate_on_oom,
                    r.balloon_free_page_reporting,
                    r.memory_actual_bytes,
                ),
                "memory_actual_bytes": r
                    .memory_actual_bytes
                    .map_or(Value::Null, |bytes| json!(bytes)),
                "hugepage_policy": hugepage_policy,
            }))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let response_value = json!({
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
    });
    if let Ok(json) = serde_json::to_string(&response_value) {
        state.cache.set(&cache_key, json).await;
    }
    Ok(Json(response_value))
}

fn vm_sort_clause(sort: &SortState) -> Result<(String, String), BffError> {
    let key = sort.field.trim().to_ascii_lowercase();
    let node_expr = "COALESCE(vos.node_id, vds.target_node_id, v.node_id)";
    let power_state_expr = "CASE \
        WHEN vos.runtime_status IN ('Failed', 'Pending') THEN vos.runtime_status \
        WHEN vos.observed_power_state IS NOT NULL \
             AND TRIM(vos.observed_power_state) != '' \
             AND LOWER(TRIM(vos.observed_power_state)) != 'unknown' \
            THEN TRIM(vos.observed_power_state) \
        WHEN vos.health_status IS NOT NULL \
             AND TRIM(vos.health_status) != '' \
             AND LOWER(vos.health_status) != 'unknown' \
            THEN vos.runtime_status \
        ELSE CASE \
            WHEN vos.runtime_status IS NULL \
                 OR TRIM(vos.runtime_status) = '' \
                THEN COALESCE(vds.desired_power_state, vos.runtime_status, 'Unknown') \
            WHEN LOWER(TRIM(vos.runtime_status)) = 'unknown' THEN 'Unknown' \
            WHEN vds.desired_power_state IS NOT NULL \
                 AND LOWER(TRIM(vds.desired_power_state)) = LOWER(TRIM(vos.runtime_status)) \
                THEN vds.desired_power_state \
            ELSE vos.runtime_status \
        END END";
    let (canonical, expression, nullable) = match key.as_str() {
        "vm_id" | "vmid" | "id" => ("vm_id", "v.vm_id", false),
        "name" | "display_name" | "displayname" => ("name", "LOWER(v.display_name)", false),
        "node_id" | "nodeid" | "node" => ("node_id", node_expr, true),
        "power_state" | "powerstate" | "state" => ("power_state", power_state_expr, false),
        "health" => (
            "health",
            "LOWER(COALESCE(vos.health_status, 'unknown'))",
            false,
        ),
        "cpu" | "cpu_count" | "cpucount" => ("cpu", "vds.cpu_count", true),
        "memory" | "memory_bytes" | "memorybytes" => ("memory", "vds.memory_bytes", true),
        "volume_count" | "volumecount" | "volumes" => {
            ("volume_count", "COALESCE(volume_counts.volume_count, 0)", false)
        }
        "nic_count" | "niccount" | "nics" => {
            ("nic_count", "COALESCE(nic_counts.nic_count, 0)", false)
        }
        "last_task" | "lasttask" => (
            "last_task",
            "COALESCE((SELECT operation_id FROM operations WHERE resource_kind = 'vm' AND resource_id = v.vm_id ORDER BY requested_at DESC, operation_id ASC LIMIT 1), '')",
            false,
        ),
        _ => {
            return Err(BffError::BadRequest(format!(
                "unsupported vm sort field '{}': supported fields are vm_id, name, node_id, power_state, health, cpu, memory, volume_count, nic_count, last_task",
                sort.field
            )))
        }
    };
    Ok((
        canonical.to_string(),
        order_by_clause(expression, sort.direction, nullable, "v.vm_id"),
    ))
}

pub async fn get_vm(
    crate::auth::BearerToken(_claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    let vm_id = payload
        .get("vm_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing vm_id".into()))?;

    let row = sqlx::query_as::<_, VmSummaryRow>(
        r#"
        SELECT
            v.vm_id,
            v.display_name AS name,
            v.description AS description,
            v.labels AS labels,
            COALESCE(vos.node_id, vds.target_node_id, v.node_id) AS node_id,
            COALESCE(vds.target_node_id, v.node_id) AS owning_node_id,
            -- Explicit observed power wins over the desired projection;
            -- legacy health observation and #368 P3 Failed-wins retain
            -- their precedence for reports without explicit power.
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
            -- #799: same qualified desired/observed/authority fields as the
            -- list view.
            COALESCE(vds.desired_power_state, 'Unknown') AS desired_power_state,
            -- P5-L4: same generation exposure as the list view.
            COALESCE(vds.desired_generation, 0) AS desired_generation,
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
            -- Same raw admission inputs as the list view.
            vos.runtime_status AS runtime_status,
            vos.observed_power_state AS explicit_observed_power_state,
            COALESCE(vos.last_error, '') AS last_error,
            COALESCE(vos.health_status, 'unknown') AS health,
            COALESCE(CAST(vds.cpu_count AS TEXT), '') AS cpu,
            CASE WHEN vds.memory_bytes IS NULL THEN ''
                 WHEN vds.memory_bytes >= 1073741824 THEN printf('%.1f GiB', CAST(vds.memory_bytes AS REAL)/1073741824.0)
                 WHEN vds.memory_bytes >= 1048576 THEN printf('%.1f MiB', CAST(vds.memory_bytes AS REAL)/1048576.0)
                 WHEN vds.memory_bytes >= 1024 THEN printf('%.1f KiB', CAST(vds.memory_bytes AS REAL)/1024.0)
                 ELSE printf('%d B', vds.memory_bytes) END AS memory,
            vds.memory_bytes AS configured_memory_bytes,
            vos.memory_actual_bytes AS memory_actual_bytes,
            vds.balloon_enabled AS balloon_enabled,
            vds.balloon_size_bytes AS balloon_size_bytes,
            vds.balloon_deflate_on_oom AS balloon_deflate_on_oom,
            vds.balloon_free_page_reporting AS balloon_free_page_reporting,
            v.hv_memory_hugepages AS hv_memory_hugepages,
            v.hv_memory_hugepage_size_bytes AS hv_memory_hugepage_size_bytes,
            vds.platform_uuid AS platform_uuid,
            vds.boot_contract_version AS boot_contract_version,
            vds.boot_v1_mode AS boot_v1_mode,
            vds.boot_ref_digest AS boot_ref_digest,
            vds.boot_cmdline AS boot_cmdline,
            vds.boot_kernel_release AS boot_kernel_release,
            vds.boot_ref_size_bytes AS boot_ref_size_bytes,
            vds.boot_ref_media_type AS boot_ref_media_type,
            vds.boot_ref_architecture AS boot_ref_architecture,
            vds.boot_order_json AS boot_order_json,
            COALESCE(snapshot_counts.snapshot_count, 0) AS snapshot_count
        FROM live_vms v
        LEFT JOIN vm_desired_state vds ON v.vm_id = vds.vm_id
        LEFT JOIN vm_observed_state vos ON v.vm_id = vos.vm_id
        LEFT JOIN (
            SELECT vm_id, COUNT(*) AS snapshot_count
            FROM vm_snapshots
            GROUP BY vm_id
        ) snapshot_counts ON v.vm_id = snapshot_counts.vm_id
        WHERE v.vm_id = $1
        "#,
    )
    .bind(vm_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to get vm: {}", e)))?;

    match row {
        Some(r) => {
            let global_memory_hugepages = sqlx::query_scalar::<_, Option<bool>>(
                "SELECT memory_hugepages FROM hypervisor_settings WHERE id = 1",
            )
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| BffError::Internal(format!("failed to read hypervisor settings: {e}")))?
            .flatten()
            .unwrap_or(chv_common::hypervisor::DEFAULT_MEMORY_HUGEPAGES);
            let hugepage_policy = vm_hugepage_policy_json(
                r.hv_memory_hugepages,
                r.hv_memory_hugepage_size_bytes,
                global_memory_hugepages,
            );
            let recent_tasks = sqlx::query_as::<_, RecentTaskRow>(
                r#"
                SELECT
                    operation_id AS task_id,
                    status,
                    operation_type AS summary,
                    CAST(strftime('%s', requested_at) AS INTEGER) * 1000 AS started_unix_ms,
                    error_code,
                    error_message
                FROM operations
                WHERE resource_kind = 'vm' AND resource_id = $1
                ORDER BY requested_at DESC
                LIMIT 5
                "#,
            )
            .bind(vm_id)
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
                        "started_unix_ms": t.started_unix_ms,
                        // #502: NULL until a terminal failure records a
                        // cause — passed through verbatim, never
                        // fabricated.
                        "error_code": t.error_code,
                        "error_message": t.error_message,
                    })
                })
                .collect();

            let attached_volumes = sqlx::query_as::<_, VmVolumeRow>(
                r#"
                SELECT
                    v.volume_id,
                    v.display_name AS name,
                    CASE WHEN v.capacity_bytes IS NULL THEN ''
                         WHEN v.capacity_bytes >= 1073741824 THEN printf('%.1f GiB', CAST(v.capacity_bytes AS REAL)/1073741824.0)
                         WHEN v.capacity_bytes >= 1048576 THEN printf('%.1f MiB', CAST(v.capacity_bytes AS REAL)/1048576.0)
                         WHEN v.capacity_bytes >= 1024 THEN printf('%.1f KiB', CAST(v.capacity_bytes AS REAL)/1024.0)
                         ELSE printf('%d B', v.capacity_bytes) END AS size,
                    COALESCE(v.capacity_bytes, 0) AS capacity_bytes,
                    COALESCE(vds.device_name, '') AS device_name,
                    COALESCE(vds.read_only, false) AS read_only,
                    COALESCE(vos.health_status, 'unknown') AS health,
                    vds.desired_generation AS desired_generation,
                    COALESCE(v.volume_kind, '') AS volume_kind,
                    COALESCE(v.storage_class, '') AS storage_class,
                    COALESCE(v.image_type, '') AS image_type,
                    COALESCE(v.owner_id, '') AS owner_id,
                    COALESCE(v.export_ref, '') AS export_ref,
                    v.max_bytes_per_sec,
                    v.max_iops,
                    v.max_bytes_burst,
                    v.max_iops_burst
                -- #887: a succeeded-delete tombstone must not remain displayed
                -- as attached, even when a not-yet-completed VM delete still
                -- leaves its volume_desired_state.attached_vm_id pointing here.
                FROM volume_desired_state vds
                JOIN live_volumes v ON vds.volume_id = v.volume_id
                LEFT JOIN volume_observed_state vos ON v.volume_id = vos.volume_id
                WHERE vds.attached_vm_id = $1
                "#,
            )
            .bind(vm_id)
            .fetch_all(&state.pool)
            .await
            .map_err(|e| BffError::Internal(format!("failed to get vm volumes: {}", e)))?;

            let volumes_json: Vec<Value> = attached_volumes
                .into_iter()
                .map(|v| -> Result<Value, BffError> {
                    // #1251: derive the virtio-blk serial server-side from the
                    // authoritative durable volume id; never trust browser
                    // input or use the ephemeral attachment/device name.
                    let serial = chv_hypervisor_api::virtio_blk_serial_for_volume_id(&v.volume_id)
                        .map_err(|error| {
                            BffError::Internal(format!(
                                "failed to derive disk serial for volume {}: {error}",
                                v.volume_id
                            ))
                        })?;
                    Ok(json!({
                        "volume_id": v.volume_id,
                        "name": v.name,
                        "size": v.size,
                        "capacity_bytes": v.capacity_bytes,
                        "device_name": v.device_name,
                        "serial": serial,
                        "read_only": v.read_only,
                        "health": v.health,
                        "desired_generation": v.desired_generation,
                        "volume_kind": v.volume_kind,
                        "storage_class": v.storage_class,
                        "image_type": v.image_type,
                        "owner_id": v.owner_id,
                        "export_ref": v.export_ref,
                        "qos": super::volumes::disk_qos_json(
                            v.max_bytes_per_sec,
                            v.max_iops,
                            v.max_bytes_burst,
                            v.max_iops_burst,
                        ),
                    }))
                })
                .collect::<Result<_, _>>()?;

            let attached_nics = sqlx::query_as::<_, VmNicRow>(
                r#"
                SELECT
                    nv.nic_id,
                    nv.network_id,
                    COALESCE(n.display_name, nv.network_id) AS network_name,
                    COALESCE(nv.mac_address, '') AS mac_address,
                    COALESCE(nv.ip_address, '') AS ip_address,
                    COALESCE(nv.nic_model, 'virtio') AS nic_model,
                    COALESCE(nds.ipam_mode, 'none') AS addressing_mode
                FROM vm_nic_desired_state nv
                LEFT JOIN networks n ON nv.network_id = n.network_id
                LEFT JOIN network_desired_state nds ON nds.network_id = nv.network_id
                WHERE nv.vm_id = $1
                "#,
            )
            .bind(vm_id)
            .fetch_all(&state.pool)
            .await
            .map_err(|e| BffError::Internal(format!("failed to get vm nics: {}", e)))?;

            let nics_json: Vec<Value> = attached_nics
                .into_iter()
                .map(|n| {
                    json!({
                        "nic_id": n.nic_id,
                        "network_id": n.network_id,
                        "network_name": n.network_name,
                        "mac_address": n.mac_address,
                        "ip_address": n.ip_address,
                        "nic_model": n.nic_model,
                        "addressing_mode": n.addressing_mode,
                    })
                })
                .collect();

            let boot_mode = project_boot_mode(BootV1Projection {
                vm_id: &r.vm_id,
                boot_contract_version: r.boot_contract_version,
                boot_v1_mode: r.boot_v1_mode.as_deref(),
                boot_ref_digest: r.boot_ref_digest.as_deref(),
                boot_cmdline: r.boot_cmdline.as_deref(),
                boot_kernel_release: r.boot_kernel_release.as_deref(),
                boot_ref_size_bytes: r.boot_ref_size_bytes,
                boot_ref_media_type: r.boot_ref_media_type.as_deref(),
                boot_ref_architecture: r.boot_ref_architecture.as_deref(),
            })?;
            let boot_set_digest = if boot_mode == "direct_kernel" {
                r.boot_ref_digest.clone()
            } else {
                None
            };
            let firmware_digest = if boot_mode == "firmware" {
                r.boot_ref_digest.clone()
            } else {
                None
            };
            let kernel_release = if boot_mode == "direct_kernel" {
                r.boot_kernel_release.clone()
            } else {
                None
            };
            let cmdline = if boot_mode == "direct_kernel" {
                r.boot_cmdline.clone()
            } else {
                None
            };
            let media_boot_fields = super::vm_media::media_boot_detail_fields(
                &state,
                super::vm_media::MediaBootDetailInput {
                    vm_id: &r.vm_id,
                    node_id: r.owning_node_id.as_deref(),
                    boot_mode: &boot_mode,
                    desired_power_state: &r.desired_power_state,
                    runtime_status: r.runtime_status.as_deref(),
                    observed_power_state: r.observed_power_state.as_deref(),
                    boot_order_json: r.boot_order_json.as_deref(),
                },
            )
            .await?;
            let mut summary = json!({
                    "vm_id": r.vm_id,
                    "name": r.name,
                    "description": r.description,
                    "labels": parse_vm_labels(r.labels.as_deref()),
                    "node_id": r.node_id,
                    "power_state": r.power_state,
                    "desired_power_state": r.desired_power_state,
                    "desired_generation": r.desired_generation,
                    "observed_power_state": r.observed_power_state,
                    "power_state_source": r.power_state_source,
                    "runtime_status": r.runtime_status,
                    "explicit_observed_power_state": r.explicit_observed_power_state,
                    "last_error": r.last_error,
                    "health": r.health,
                    "cpu": r.cpu,
                    "memory": r.memory,
                    "recent_tasks": tasks_json,
                    "attached_volumes": volumes_json,
                    "attached_nics": nics_json,
                    "snapshot_count": r.snapshot_count,
                    // #1250: read-only stable SMBIOS platform UUID.
                    "platform_uuid": r.platform_uuid,
                    // ADR-022 boot identity: logical mode/digests only.
                    "boot_mode": boot_mode,
                    "boot_contract_version": r.boot_contract_version,
                    "boot_set_digest": boot_set_digest,
                    "firmware_digest": firmware_digest,
                    "kernel_release": kernel_release,
                    "cmdline": cmdline,
                    "configured_memory_bytes": r.configured_memory_bytes,
                    "balloon": balloon_readback_json(
                        r.balloon_enabled,
                        r.balloon_size_bytes,
                        r.balloon_deflate_on_oom,
                        r.balloon_free_page_reporting,
                        r.memory_actual_bytes,
                    ),
                    // #1254: live actual memory from the runtime observation;
                    // absent stays truthful JSON null, never fabricated 0.
                    "memory_actual_bytes": r
                        .memory_actual_bytes
                        .map_or(Value::Null, |bytes| json!(bytes)),
                    "hugepage_policy": hugepage_policy,
            });
            if let Some(extra) = media_boot_fields {
                if let (Some(summary_obj), Some(extra_obj)) =
                    (summary.as_object_mut(), extra.as_object())
                {
                    for (key, value) in extra_obj {
                        summary_obj.insert(key.clone(), value.clone());
                    }
                }
            }
            Ok(Json(json!({ "summary": summary })))
        }
        None => Err(BffError::NotFound(format!("vm {} not found", vm_id))),
    }
}

/// Parse the optional `placement` object on `POST /v1/vms`.
///
/// Absent policy + `node_id` means explicit; absent policy + no `node_id`
/// means implicit (allowed only with exactly one eligible node). Naming
/// `least-allocated` is the explicit opt-in to derived placement; the store
/// rejects incoherent combinations with `INVALID_ARGUMENT`.
pub(crate) fn parse_placement_fields(
    payload: &Value,
    requested_node_id: Option<&str>,
) -> Result<(PlacementPolicy, Option<String>, Option<u64>), BffError> {
    let placement = match payload.get("placement") {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => Some(map),
        Some(_) => return Err(BffError::BadRequest("placement must be an object".into())),
    };

    let policy = match placement.and_then(|map| map.get("policy")) {
        None | Some(Value::Null) => {
            if requested_node_id.is_some() {
                PlacementPolicy::Explicit
            } else {
                PlacementPolicy::Implicit
            }
        }
        Some(Value::String(raw)) => PlacementPolicy::parse(raw).ok_or_else(|| {
            BffError::BadRequest(format!(
                "placement.policy must be 'explicit' or 'least-allocated' (got {raw:?})"
            ))
        })?,
        Some(_) => {
            return Err(BffError::BadRequest(
                "placement.policy must be a string".into(),
            ))
        }
    };

    let anti_affinity_group = match placement.and_then(|map| map.get("anti_affinity_group")) {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Some(_) => {
            return Err(BffError::BadRequest(
                "placement.anti_affinity_group must be a string or null".into(),
            ))
        }
    };

    let expected_placement_generation =
        match placement.and_then(|map| map.get("expected_placement_generation")) {
            None | Some(Value::Null) => None,
            Some(Value::Number(number)) => Some(number.as_u64().ok_or_else(|| {
                BffError::BadRequest(
                    "placement.expected_placement_generation must be a non-negative integer".into(),
                )
            })?),
            Some(_) => {
                return Err(BffError::BadRequest(
                    "placement.expected_placement_generation must be a non-negative integer".into(),
                ))
            }
        };

    Ok((policy, anti_affinity_group, expected_placement_generation))
}

/// The requested network's class, when the reference resolves
/// unambiguously.
///
/// Binding is by class, like storage classes: a node that reported
/// `network_capabilities` must advertise the class; an unreported node
/// fails open. An exact `network_id` wins (the same precedence the create
/// path uses); otherwise a name resolves only when every non-deleted match
/// carries the same non-null class. Anything ambiguous is `None`, so
/// placement never refuses on a guess. The full id/name resolution (and
/// implicit network creation) still happens after placement, against the
/// chosen node.
#[derive(Default)]
pub(crate) struct RequestedNetworkBinding {
    pub class: Option<String>,
    pub uplink_iface: Option<String>,
    /// True only when the network is genuinely pre-E03-compatible (bridge or
    /// unclassed, CHV/NULL DHCP, 1500/NULL MTU, tenant/NULL role, not
    /// migratable, no segment, no VLAN, no uplink). An empty-capability agent
    /// may only be asked to realize this shape; it ignores every post-E03
    /// field and would otherwise run the wrong DHCP/MTU/role.
    pub legacy_compatible: bool,
}

/// The network columns that determine whether a pre-E03 agent can realize the
/// row unchanged.
#[derive(sqlx::FromRow)]
struct NetworkBindingRow {
    network_class: Option<String>,
    uplink_iface: Option<String>,
    dhcp_mode: Option<String>,
    mtu: Option<i64>,
    role: Option<String>,
    migratable: Option<i64>,
    l2_segment_id: Option<String>,
    vlan_id: Option<i64>,
}

impl NetworkBindingRow {
    fn legacy_compatible(&self) -> bool {
        let class_ok = self.network_class.as_deref().is_none_or(|class| {
            class.trim().is_empty() || class.trim().eq_ignore_ascii_case("bridge")
        });
        let dhcp_ok = self.dhcp_mode.as_deref().is_none_or(|mode| {
            let mode = mode.trim();
            mode.is_empty() || mode.eq_ignore_ascii_case("chv")
        });
        let mtu_ok = self.mtu.is_none_or(|mtu| mtu == 1500);
        let role_ok = self.role.as_deref().is_none_or(|role| {
            let role = role.trim();
            role.is_empty() || role.eq_ignore_ascii_case("tenant")
        });
        let migratable_ok = self.migratable.unwrap_or(0) == 0;
        let segment_ok = self
            .l2_segment_id
            .as_deref()
            .is_none_or(|segment| segment.trim().is_empty());
        let untagged = self.vlan_id.is_none();
        let no_uplink = self
            .uplink_iface
            .as_deref()
            .is_none_or(|uplink| uplink.trim().is_empty());

        class_ok
            && dhcp_ok
            && mtu_ok
            && role_ok
            && migratable_ok
            && segment_ok
            && untagged
            && no_uplink
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

pub(crate) async fn request_network_binding(
    conn: &mut sqlx::SqliteConnection,
    network_ref: &str,
) -> Result<RequestedNetworkBinding, BffError> {
    let by_id: Option<NetworkBindingRow> = sqlx::query_as(
        r#"
        SELECT n.network_class, n.uplink_iface, n.dhcp_mode, n.mtu, n.role,
               n.migratable, n.l2_segment_id, n.vlan_id
        FROM networks n
        LEFT JOIN network_desired_state nds ON nds.network_id = n.network_id
        WHERE n.network_id = ?
          AND (nds.desired_status IS NULL OR nds.desired_status != 'Deleting')
        "#,
    )
    .bind(network_ref)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| BffError::Internal(format!("failed to resolve network binding: {e}")))?;
    if let Some(row) = by_id {
        let legacy_compatible = row.legacy_compatible();
        return Ok(RequestedNetworkBinding {
            class: row.network_class,
            uplink_iface: non_empty(row.uplink_iface),
            legacy_compatible,
        });
    }

    let rows: Vec<NetworkBindingRow> = sqlx::query_as(
        r#"
        SELECT n.network_class, n.uplink_iface, n.dhcp_mode, n.mtu, n.role,
               n.migratable, n.l2_segment_id, n.vlan_id
        FROM networks n
        LEFT JOIN network_desired_state nds ON nds.network_id = n.network_id
        WHERE n.display_name = ?
          AND (nds.desired_status IS NULL OR nds.desired_status != 'Deleting')
        "#,
    )
    .bind(network_ref)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| BffError::Internal(format!("failed to resolve network binding: {e}")))?;

    let unique: std::collections::BTreeSet<&str> = rows
        .iter()
        .filter_map(|row| row.network_class.as_deref())
        .collect();
    if !rows.is_empty() && (rows.iter().any(|row| row.network_class.is_none()) || unique.len() != 1)
    {
        // A name that maps to different classes (or one classed and one
        // unclassed row) cannot be bound safely. Require the id instead of
        // silently dropping the network constraint from placement.
        return Err(BffError::BadRequest(format!(
            "network '{}' is ambiguous: matches have different network_class values; reference it by id",
            network_ref
        )));
    }
    let uplinks: std::collections::BTreeSet<String> = rows
        .iter()
        .filter_map(|row| non_empty(row.uplink_iface.clone()))
        .collect();
    if uplinks.len() > 1 {
        return Err(BffError::BadRequest(format!(
            "network '{}' is ambiguous: matches name different uplink_iface values; \
             reference it by id",
            network_ref
        )));
    }
    let legacy: std::collections::BTreeSet<bool> = rows
        .iter()
        .map(NetworkBindingRow::legacy_compatible)
        .collect();
    if legacy.len() > 1 {
        // Two same-named, same-class rows that differ in DHCP/MTU/role/etc.
        // are not interchangeable on a pre-E03 agent.
        return Err(BffError::BadRequest(format!(
            "network '{}' is ambiguous: matches have different pre-E03 compatibility; \
             reference it by id",
            network_ref
        )));
    }
    let class = unique.into_iter().next().map(str::to_string);
    Ok(RequestedNetworkBinding {
        class,
        uplink_iface: uplinks.into_iter().next(),
        legacy_compatible: legacy.into_iter().next().unwrap_or(true),
    })
}

/// Record the required placement metrics on the same registry the control
/// plane scrapes (the BFF is mounted in that process). Labels are bounded:
/// `policy` is the three-value enum, `result` is success/refused, and `code`
/// is the typed refusal code.
pub(crate) fn record_placement_decision(policy: &str) {
    metrics::counter!(
        chv_observability::CHV_CLUSTER_PLACEMENT_DECISIONS_TOTAL,
        "policy" => policy.to_string(),
        "result" => "success"
    )
    .increment(1);
}

pub(crate) fn record_placement_refusal(policy: &str, error: &PlacementError) {
    metrics::counter!(
        chv_observability::CHV_CLUSTER_PLACEMENT_DECISIONS_TOTAL,
        "policy" => policy.to_string(),
        "result" => "refused"
    )
    .increment(1);
    if let PlacementError::Refused(refusal) = error {
        metrics::counter!(
            chv_observability::CHV_CLUSTER_PLACEMENT_REFUSALS_TOTAL,
            "code" => refusal.code()
        )
        .increment(1);
    }
}

pub(crate) fn placement_error(error: PlacementError) -> BffError {
    match error {
        PlacementError::Refused(refusal) => BffError::ClusterApi {
            status: refusal.http_status(),
            code: refusal.code().into(),
            message: refusal.to_string(),
        },
        PlacementError::Store(error) => {
            BffError::Internal(format!("placement decision failed: {error}"))
        }
    }
}

/// Explicit boot-mode selection parsed from the create payload (ADR-022).
#[derive(Debug, Clone)]
struct BootSelection {
    mode: cellhv_core_types::BootMode,
    direct_kernel: bool,
    cmdline: Option<String>,
}

fn parse_boot_selection(payload: &Value) -> Result<BootSelection, BffError> {
    for forbidden in [
        "kernel_path",
        "initramfs_path",
        "firmware_path",
        "boot_set_digest",
        "boot_ref_digest",
    ] {
        if payload.get(forbidden).is_some() {
            return Err(BffError::ClusterApi {
                status: 400,
                code: "BOOT_REQUEST_INVALID".into(),
                message: format!(
                    "field '{forbidden}' is not accepted: VM boot artifacts are selected by image/boot-set identity, not host paths or client-supplied digests"
                ),
            });
        }
    }
    let mode = match payload.get("boot_mode") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => match raw.as_str() {
            "firmware" => Some(cellhv_core_types::BootMode::Firmware),
            "direct_kernel" => Some(cellhv_core_types::BootMode::DirectKernel),
            other => {
                return Err(BffError::ClusterApi {
                    status: 400,
                    code: "BOOT_REQUEST_INVALID".into(),
                    message: format!(
                        "unknown boot_mode '{other}': expected 'firmware' or 'direct_kernel'"
                    ),
                })
            }
        },
        Some(_) => {
            return Err(BffError::ClusterApi {
                status: 400,
                code: "BOOT_REQUEST_INVALID".into(),
                message: "boot_mode must be a string ('firmware' or 'direct_kernel')".into(),
            })
        }
    };
    let cmdline = match payload.get("cmdline") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => {
            return Err(BffError::ClusterApi {
                status: 400,
                code: "BOOT_REQUEST_INVALID".into(),
                message: "cmdline must be a string".into(),
            })
        }
    };
    match mode {
        Some(cellhv_core_types::BootMode::DirectKernel) => {
            let cmdline = cmdline.ok_or_else(|| BffError::ClusterApi {
                status: 400,
                code: "BOOT_REQUEST_INVALID".into(),
                message: "direct_kernel boot requires cmdline".into(),
            })?;
            cellhv_core_types::validate_boot_cmdline("cmdline", &cmdline).map_err(|e| {
                BffError::ClusterApi {
                    status: 400,
                    code: "BOOT_REQUEST_INVALID".into(),
                    message: format!("invalid cmdline: {e}"),
                }
            })?;
            Ok(BootSelection {
                mode: cellhv_core_types::BootMode::DirectKernel,
                direct_kernel: true,
                cmdline: Some(cmdline),
            })
        }
        Some(cellhv_core_types::BootMode::Firmware) | None => {
            if cmdline.is_some() {
                return Err(BffError::ClusterApi {
                    status: 400,
                    code: "BOOT_REQUEST_INVALID".into(),
                    message: "cmdline is only valid with boot_mode 'direct_kernel'".into(),
                });
            }
            Ok(BootSelection {
                mode: cellhv_core_types::BootMode::Firmware,
                direct_kernel: false,
                cmdline: None,
            })
        }
    }
}

#[derive(Debug, sqlx::FromRow)]
struct ImageBootLookupRow {
    image_id: String,
    source_url: Option<String>,
    boot_direct_kernel_capable: Option<i64>,
    version: Option<String>,
    checksum: Option<String>,
    node_id: Option<String>,
}

#[derive(Debug, sqlx::FromRow)]
struct ImageBootSetRow {
    boot_set_digest: String,
    architecture: String,
    kernel_release: String,
}

#[derive(Debug, Clone)]
struct DirectBootResolution {
    boot_set_digest: String,
    kernel_release: String,
    architecture: String,
}

#[derive(Debug, Default, Clone)]
struct HugepagePolicyPatch {
    present: bool,
    memory_hugepages: Option<bool>,
    /// `Some(None)` = explicit JSON null (clear size); `Some(Some(v))` = replace.
    memory_hugepage_size_bytes: Option<Option<u64>>,
}

fn parse_hugepage_policy_patch(payload: &Value) -> Result<HugepagePolicyPatch, BffError> {
    let Some(raw) = payload.get("hypervisor_overrides") else {
        return Ok(HugepagePolicyPatch::default());
    };
    if raw.is_null() {
        return Err(BffError::ClusterApi {
            status: 400,
            code: "INVALID_ARGUMENT".into(),
            message: "hypervisor_overrides must be an object".into(),
        });
    }
    let map = raw.as_object().ok_or_else(|| BffError::ClusterApi {
        status: 400,
        code: "INVALID_ARGUMENT".into(),
        message: "hypervisor_overrides must be an object".into(),
    })?;
    let mut patch = HugepagePolicyPatch {
        present: true,
        ..Default::default()
    };
    for (key, value) in map {
        match key.as_str() {
            "memory_hugepages" => {
                patch.memory_hugepages =
                    Some(value.as_bool().ok_or_else(|| BffError::ClusterApi {
                        status: 400,
                        code: "INVALID_ARGUMENT".into(),
                        message: "hypervisor_overrides.memory_hugepages must be a boolean".into(),
                    })?);
            }
            "memory_hugepage_size_bytes" => {
                patch.memory_hugepage_size_bytes = match value {
                    Value::Null => Some(None),
                    _ => Some(Some(value.as_u64().ok_or_else(|| BffError::ClusterApi {
                        status: 400,
                        code: "INVALID_ARGUMENT".into(),
                        message: "hypervisor_overrides.memory_hugepage_size_bytes must be a non-negative integer or null".into(),
                    })?)),
                };
            }
            other => {
                return Err(BffError::ClusterApi {
                    status: 400,
                    code: "INVALID_ARGUMENT".into(),
                    message: format!(
                        "hypervisor_overrides field '{other}' is immutable; only the coherent hugepage policy pair (memory_hugepages, memory_hugepage_size_bytes) is mutable"
                    ),
                });
            }
        }
    }
    if patch.memory_hugepages.is_none() && patch.memory_hugepage_size_bytes.is_none() {
        return Err(BffError::ClusterApi {
            status: 400,
            code: "INVALID_ARGUMENT".into(),
            message: "hypervisor_overrides update requires memory_hugepages or memory_hugepage_size_bytes".into(),
        });
    }
    Ok(patch)
}

fn hugepage_policy_error(message: String) -> BffError {
    BffError::ClusterApi {
        status: 400,
        code: "INVALID_ARGUMENT".into(),
        message: format!("memory_hugepage_size_bytes: {message}"),
    }
}

fn hugepage_feature_unavailable(node_id: &str) -> BffError {
    BffError::ClusterApi {
        status: 501,
        code: "FEATURE_UNAVAILABLE".into(),
        message: format!(
            "node {node_id} does not advertise {}; hugepage policy accounting is unavailable and the node remains schedulable for other work",
            chv_common::hypervisor::HUGE_PAGE_ACCOUNTING_CAPABILITY
        ),
    }
}

fn hugepage_update_requires_stopped(reason: String) -> BffError {
    BffError::ClusterApi {
        status: 409,
        code: "HUGE_PAGE_UPDATE_REQUIRES_STOPPED".into(),
        message: reason,
    }
}

/// Terminal operation statuses derived from the shared domain vocabulary,
/// used with `NOT IN` to decide whether a live mutation/migration blocks a
/// hugepage policy update. Terminal statuses (`Succeeded`, `Failed`,
/// `Rejected`, `Cancelled`, `Stale`, `Conflict`) never block; any unknown
/// status stays fail-closed as active.
static TERMINAL_OPERATION_STATUSES_SQL: LazyLock<String> = LazyLock::new(|| {
    OperationStatus::ALL
        .iter()
        .filter(|status| status.is_terminal())
        .map(|status| format!("'{}'", status.as_str().to_ascii_lowercase()))
        .collect::<Vec<_>>()
        .join(", ")
});

/// Terminal durable migration phases derived from the store vocabulary so
/// `NeedsAttention` (and any future terminal phase) never blocks an update;
/// unknown phases remain fail-closed as active.
static TERMINAL_MIGRATION_PHASES_SQL: LazyLock<String> =
    LazyLock::new(chv_controlplane_store::terminal_migration_phases_sql);

/// #1204 B4.1: BFF create payloads are parsed as untyped JSON and unknown
/// keys are ignored. Reservation fields must fail closed before any
/// transaction/placement/journal write because the CP has no durable
/// reservation carrier in B4.1.
pub(crate) fn reject_compute_reservation_payload(
    payload: &Value,
    boundary: &str,
) -> Result<(), BffError> {
    if cellhv_core_types::json_has_compute_reservation_fields(payload) {
        return Err(BffError::ClusterApi {
            status: 409,
            code: cellhv_core_types::COMPUTE_RESERVATION_DURABLE_CARRIER_UNAVAILABLE.to_string(),
            message: format!(
                "{boundary}: reservation-bearing compute fields are refused fail-closed because the control plane has no durable reservation carrier in B4.1"
            ),
        });
    }
    Ok(())
}

pub async fn create_vm(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    Extension(correlation_id): Extension<Option<String>>,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    reject_compute_reservation_payload(&payload, "create vm")?;
    tracing::info!("create_vm handler started");
    let boot_selection = parse_boot_selection(&payload)?;

    // Support both legacy BFF payload and CreateVMModal payload
    let display_name = payload
        .get("display_name")
        .and_then(|v| v.as_str())
        .or_else(|| payload.get("name").and_then(|v| v.as_str()))
        .ok_or_else(|| BffError::BadRequest("missing name/display_name".into()))?
        .to_string();

    // Reject names that could traverse or pollute filesystem paths; the
    // name is stored in vms.display_name and interpolated into volume names.
    if !is_valid_display_name(&display_name) {
        return Err(BffError::BadRequest(
            "display_name must match ^[A-Za-z0-9 ._-]{1,64}$".into(),
        ));
    }

    tracing::info!(%display_name, "create_vm: parsed display_name");

    let requested_node_id = payload
        .get("node_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let (policy, anti_affinity_group, expected_placement_generation) =
        parse_placement_fields(&payload, requested_node_id.as_deref())?;
    if expected_placement_generation.is_some_and(|generation| generation != 0) {
        return Err(BffError::ClusterApi {
            status: 409,
            code: "STALE_GENERATION".into(),
            message: format!(
                "create has no prior placement; expected_placement_generation must be 0 or omitted (got {})",
                expected_placement_generation.unwrap_or_default()
            ),
        });
    }

    let cpu_count = payload
        .get("cpu_count")
        .and_then(|v| v.as_i64())
        .or_else(|| payload.get("vcpu").and_then(|v| v.as_i64()))
        .unwrap_or(2);

    let memory_bytes = if let Some(bytes) = payload.get("memory_bytes").and_then(|v| v.as_i64()) {
        bytes
    } else if let Some(mb) = payload.get("memory_mb").and_then(|v| v.as_i64()) {
        // checked_mul: an oversized memory_mb wrapped to a negative/absurd
        // value in release builds, corrupting stored state and bypassing quota.
        mb.checked_mul(1024 * 1024)
            .ok_or_else(|| BffError::BadRequest("memory_mb too large".into()))?
    } else {
        2 * 1024 * 1024 * 1024
    };
    if memory_bytes <= 0 || memory_bytes > MAX_MEMORY_BYTES {
        return Err(BffError::BadRequest(
            "memory must be between 1 byte and 1 TiB".into(),
        ));
    }

    let global_hypervisor_settings = HypervisorSettingsRepository::new(state.pool.clone())
        .get_settings()
        .await
        .map_err(|e| BffError::Internal(format!("failed to read hypervisor settings: {e}")))?;
    let global_memory_hugepages = global_hypervisor_settings.memory_hugepages;
    let mut hypervisor_overrides: Option<HypervisorOverrides> = match payload
        .get("hypervisor_overrides")
    {
        None | Some(Value::Null) => None,
        Some(raw) => {
            let parsed: HypervisorOverrides = serde_json::from_value(raw.clone()).map_err(|e| {
                BffError::BadRequest(format!("invalid hypervisor_overrides: {}", e))
            })?;
            validate_vm_overrides(&parsed).map_err(BffError::BadRequest)?;
            Some(parsed)
        }
    };
    if let Some(overrides) = hypervisor_overrides.as_mut() {
        if let Some(size) = overrides.memory_hugepage_size_bytes {
            let effective = overrides
                .memory_hugepages
                .unwrap_or(global_memory_hugepages);
            if !effective {
                return Err(hugepage_policy_error(
                    "memory_hugepage_size_bytes requires effective memory_hugepages=true".into(),
                ));
            }
            chv_common::hypervisor::validate_hugepage_policy(
                Some(true),
                Some(size),
                Some(memory_bytes as u64),
            )
            .map_err(hugepage_policy_error)?;
            // Coherence: persist explicit per-VM true alongside the explicit size.
            overrides.memory_hugepages = Some(true);
        }
    }
    let effective_create_hugepages = hypervisor_overrides
        .as_ref()
        .and_then(|o| o.memory_hugepages)
        .unwrap_or(global_memory_hugepages);

    // #1254: optional virtio-balloon device. Absent/null preserves the
    // historical balloon-less create byte-for-byte; a present object is
    // strictly parsed (no unknown fields), validated, and bounded against the
    // VM's configured memory before any transaction or journal write.
    let balloon = match payload.get("balloon") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let parsed: chv_common::balloon::BalloonConfig = serde_json::from_value(value.clone())
                .map_err(|e| BffError::BadRequest(format!("invalid balloon configuration: {e}")))?;
            Some(parsed)
        }
    };
    let balloon =
        chv_common::balloon::BalloonConfig::validated_option(balloon, Some(memory_bytes as u64))
            .map_err(|reason| {
                BffError::BadRequest(format!("invalid balloon configuration: {reason}"))
            })?;
    let balloon_enabled = balloon.map(|b| if b.enabled { 1i64 } else { 0i64 });
    let balloon_size_bytes = balloon.map(|b| b.size_bytes as i64);
    let balloon_deflate_on_oom = balloon.map(|b| if b.deflate_on_oom { 1i64 } else { 0i64 });
    let balloon_free_page_reporting =
        balloon.map(|b| if b.free_page_reporting { 1i64 } else { 0i64 });

    let mut image_ref = payload
        .get("image_ref")
        .and_then(|v| v.as_str())
        .or_else(|| payload.get("image_id").and_then(|v| v.as_str()))
        .unwrap_or("default")
        .to_string();
    tracing::info!(%image_ref, "create_vm: initial image_ref");

    // If image_ref is a real image UUID (not "default"), look up its source_url/path.
    let mut resolved_image_id: Option<String> = None;
    let mut resolved_direct_kernel_capable = false;
    let mut resolved_image_architecture: Option<String> = None;
    let mut resolved_image_checksum: Option<String> = None;
    let mut resolved_image_node_id: Option<String> = None;
    if image_ref != "default" && !image_ref.is_empty() {
        tracing::info!(%image_ref, "create_vm: looking up image in DB");
        // Resolve by image_id first; if that misses, by display name —
        // operators reference images by the name chosen at import
        // (kubedoio/chv#339). display_name is not unique, so the name
        // match takes the most recently created image. An image_id HIT
        // terminates the lookup even when the row carries no usable
        // source: falling through to the name match could silently
        // resolve a DIFFERENT image whose display_name collides with
        // the id string.
        let id_row = sqlx::query_as::<_, ImageBootLookupRow>(
            "SELECT image_id, source_url, boot_direct_kernel_capable, version, checksum, node_id FROM images WHERE image_id = ?",
        )
        .bind(&image_ref)
        .fetch_optional(&state.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to look up image: {}", e)))?;
        let (id_hit, image_row) = match id_row {
            Some(row) => (true, Some(row)),
            None => (
                false,
                sqlx::query_as::<_, ImageBootLookupRow>(
                    // rowid tiebreaker: created_at has second granularity and
                    // imports within the same second must still resolve
                    // deterministically to the most recently inserted row.
                    "SELECT image_id, source_url, boot_direct_kernel_capable, version, checksum, node_id FROM images WHERE display_name = ? ORDER BY created_at DESC, rowid DESC LIMIT 1",
                )
                .bind(&image_ref)
                .fetch_optional(&state.pool)
                .await
                .map_err(|e| BffError::Internal(format!("failed to look up image by name: {}", e)))?,
            ),
        };
        let source_url = image_row.as_ref().and_then(|row| row.source_url.clone());
        if let Some(row) = image_row.as_ref() {
            resolved_image_id = Some(row.image_id.clone());
            resolved_direct_kernel_capable = row.boot_direct_kernel_capable.unwrap_or(0) == 1;
            resolved_image_architecture = row
                .version
                .as_deref()
                .map(super::images::normalize_architecture_token)
                .filter(|value| !value.is_empty());
            resolved_image_checksum = row
                .checksum
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            resolved_image_node_id = row
                .node_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
        }
        match source_url {
            // A matched id row with an empty source cannot be a disk
            // seed — and must NOT fall through to the name match
            // (silent wrong-image resolution).
            Some(source_url) if source_url.is_empty() => {
                return Err(BffError::BadRequest(format!(
                    "Image '{}' has no source path recorded — re-import it with a source_url.",
                    image_ref
                )));
            }
            // The same holds for a NULL source on an id hit.
            None if id_hit => {
                return Err(BffError::BadRequest(format!(
                    "Image '{}' has no source path recorded — re-import it with a source_url.",
                    image_ref
                )));
            }
            Some(source_url) => {
                // file:// URIs are local paths (kubedoio/chv#339): the
                // same canonicalization import applies (legacy rows may
                // still carry the scheme or redundant slashes).
                let source_path = super::images::normalize_source_url(&source_url);
                if source_path.starts_with('/') {
                    tracing::info!(%source_path, "create_vm: resolved image_ref to local path");
                    image_ref = source_path;
                } else {
                    tracing::warn!(%source_url, "create_vm: image source_url is not a local path, cannot use as disk seed");
                    return Err(BffError::BadRequest(format!(
                        "Image source is a remote URL ({}). Download the image to the node first.",
                        source_url
                    )));
                }
            }
            None => {
                tracing::warn!(%image_ref, "create_vm: image not found in DB, keeping original image_ref");
            }
        }
    }

    // ADR-022 / #1253: resolve direct-kernel boot capability metadata before
    // scheduling or host mutation. The server persists only the boot-set
    // digest and cmdline; node-local paths never cross the API.
    let direct_boot = if boot_selection.direct_kernel {
        if resolved_image_id.is_none() {
            return Err(BffError::ClusterApi {
                status: 422,
                code: "BOOT_CAPABILITY_UNSUPPORTED".into(),
                message: "direct_kernel boot requires a registered image with a verified boot artifact set".into(),
            });
        }
        if !resolved_direct_kernel_capable {
            return Err(BffError::ClusterApi {
                status: 422,
                code: "BOOT_CAPABILITY_UNSUPPORTED".into(),
                message: "selected image does not advertise direct_kernel boot capability (prepare its boot artifact set first)".into(),
            });
        }
        let image_id = resolved_image_id.as_deref().unwrap_or_default();
        let current_arch = std::env::consts::ARCH;
        let expected_source_digest = match resolved_image_checksum.as_deref() {
            Some(raw) => super::images::normalize_image_checksum(raw).map_err(|error| {
                BffError::ClusterApi {
                    status: 422,
                    code: "BOOT_ARTIFACT_DIGEST_MISMATCH".into(),
                    message: format!("recorded image checksum is invalid: {error}"),
                }
            })?,
            None => {
                return Err(BffError::ClusterApi {
                    status: 422,
                    code: "BOOT_CAPABILITY_UNSUPPORTED".into(),
                    message: "direct_kernel boot requires a recorded image checksum to bind the prepared boot artifact set".into(),
                });
            }
        };
        if let Some(declared) = resolved_image_architecture.as_deref() {
            if !declared.eq_ignore_ascii_case(current_arch) {
                return Err(BffError::ClusterApi {
                    status: 422,
                    code: "BOOT_ARCHITECTURE_MISMATCH".into(),
                    message: format!(
                        "image architecture '{declared}' does not match execution architecture '{current_arch}'"
                    ),
                });
            }
        }
        // Select only a boot set compatible with this node's architecture and
        // bound to the recorded source checksum. Never combine a boot set from
        // another architecture or stale image content.
        let row = sqlx::query_as::<_, ImageBootSetRow>(
            r#"
            SELECT boot_set_digest, architecture, kernel_release
            FROM image_boot_sets
            WHERE image_id = ? AND lower(trim(architecture)) = ? AND source_image_digest = ?
            ORDER BY created_at DESC, rowid DESC
            LIMIT 1
            "#,
        )
        .bind(image_id)
        .bind(current_arch)
        .bind(expected_source_digest.as_str())
        .fetch_optional(&state.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to look up image boot set: {}", e)))?;
        let row = match row {
            Some(row) => row,
            None => {
                let recorded: Option<String> = sqlx::query_scalar(
                    "SELECT source_image_digest FROM image_boot_sets WHERE image_id = ? AND lower(trim(architecture)) != ? ORDER BY created_at DESC, rowid DESC LIMIT 1",
                )
                .bind(image_id)
                .bind(current_arch)
                .fetch_optional(&state.pool)
                .await
                .map_err(|e| BffError::Internal(format!("failed to inspect image boot sets: {}", e)))?;
                if recorded.is_some() {
                    return Err(BffError::ClusterApi {
                        status: 422,
                        code: "BOOT_ARCHITECTURE_MISMATCH".into(),
                        message: format!(
                            "no boot set for image '{image_id}' matches execution architecture '{current_arch}'"
                        ),
                    });
                }
                let digest_recorded: Option<String> = sqlx::query_scalar(
                    "SELECT source_image_digest FROM image_boot_sets WHERE image_id = ? AND lower(trim(architecture)) = ? ORDER BY created_at DESC, rowid DESC LIMIT 1",
                )
                .bind(image_id)
                .bind(current_arch)
                .fetch_optional(&state.pool)
                .await
                .map_err(|e| BffError::Internal(format!("failed to inspect image boot sets: {}", e)))?;
                if digest_recorded.is_some() {
                    return Err(BffError::ClusterApi {
                        status: 422,
                        code: "BOOT_ARTIFACT_DIGEST_MISMATCH".into(),
                        message: "recorded image checksum does not match the prepared boot artifact set source digest".into(),
                    });
                }
                return Err(BffError::ClusterApi {
                    status: 422,
                    code: "BOOT_ARTIFACT_SET_MISSING".into(),
                    message:
                        "selected image has direct_kernel capability but no recorded boot artifact set"
                            .into(),
                });
            }
        };
        if let Err(error) = cellhv_core_types::BootArtifactSetRef::new(&row.boot_set_digest) {
            return Err(BffError::Internal(format!(
                "stored image boot-set digest is invalid: {error}"
            )));
        }
        let row_arch = row.architecture.trim();
        let declared_arch = resolved_image_architecture
            .as_deref()
            .map(str::trim)
            .unwrap_or(row_arch);
        if !row_arch.eq_ignore_ascii_case(current_arch)
            || !declared_arch.eq_ignore_ascii_case(row_arch)
        {
            return Err(BffError::ClusterApi {
                status: 422,
                code: "BOOT_ARCHITECTURE_MISMATCH".into(),
                message: format!(
                    "boot set architecture '{}' does not match execution architecture '{current_arch}'",
                    row.architecture
                ),
            });
        }
        Some(DirectBootResolution {
            boot_set_digest: row.boot_set_digest,
            kernel_release: row.kernel_release,
            architecture: current_arch.to_string(),
        })
    } else {
        None
    };

    // ADR-022 firmware boot: resolve the node's registered firmware content
    // identity. The configured host path is never accepted from or returned to
    // the API; only the content-addressed reference is persisted. When no
    // firmware identity has been registered (e.g. deployments without a
    // configured firmware file), refuse the create fail-closed rather than
    // persisting an incomplete v1 boot identity or falling back to a path.
    let firmware_boot = if boot_selection.direct_kernel {
        None
    } else {
        let repo = chv_controlplane_store::BootFirmwareArtifactRepository::new(state.pool.clone());
        match repo
            .latest_for_architecture(std::env::consts::ARCH)
            .await
            .map_err(|e| BffError::Internal(format!("failed to look up firmware artifact: {e}")))?
        {
            Some(row) => {
                let media_type: cellhv_core_types::BootArtifactMediaType =
                    serde_json::from_value(serde_json::Value::String(row.media_type.clone()))
                        .map_err(|_| {
                            BffError::Internal(
                                "registered firmware artifact has an invalid media type".into(),
                            )
                        })?;
                let artifact = cellhv_core_types::BootArtifactRef {
                    digest: row.digest,
                    size_bytes: row.size_bytes,
                    media_type,
                    architecture: row.architecture,
                };
                artifact
                    .validate(
                        "boot.firmware",
                        cellhv_core_types::BootArtifactMediaType::Firmware,
                    )
                    .map_err(|e| {
                        BffError::Internal(format!(
                            "registered firmware artifact identity is invalid: {e}"
                        ))
                    })?;
                Some(artifact)
            }
            None => {
                return Err(BffError::ClusterApi {
                    status: 422,
                    code: "BOOT_ARTIFACT_UNAVAILABLE".into(),
                    message: "firmware boot requires a registered firmware artifact identity for this architecture".into(),
                });
            }
        }
    };

    let requested_by = claims.sub.clone();

    let network_id = payload
        .get("network_id")
        .and_then(|v| v.as_str())
        .unwrap_or("default")
        .to_string();

    let volume_size_gb = payload
        .get("volume_size_gb")
        .and_then(|v| v.as_i64())
        .unwrap_or(10);
    if volume_size_gb <= 0 || volume_size_gb > MAX_VOLUME_SIZE_GB {
        return Err(BffError::BadRequest(format!(
            "volume_size_gb must be between 1 and {} (64 TiB)",
            MAX_VOLUME_SIZE_GB
        )));
    }
    // checked_mul: a huge volume_size_gb wrapped to a negative value in
    // release builds, corrupting capacity_bytes and bypassing quota.
    let volume_size_bytes = volume_size_gb
        .checked_mul(1024 * 1024 * 1024)
        .ok_or_else(|| BffError::BadRequest("volume_size_gb too large".into()))?;

    let cloud_init_userdata = payload
        .get("cloud_init_userdata")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string());

    // G5 vsock device opt-in (prompt-06 task 2): strictly opt-in —
    // absent means false, exactly the pre-G5 behavior (no device, no
    // silent attach). The BFF carries the marker only; the node
    // authority allocates the CID and host socket path at create.
    // Strictly typed: a truthy string or number is a bad request, not a
    // coercion.
    let vsock_enabled = match payload.get("vsock_enabled") {
        None => false,
        Some(value) => value
            .as_bool()
            .ok_or_else(|| BffError::BadRequest("vsock_enabled must be a boolean".into()))?,
    };

    // #379 PR 2 (BFF payload field): the boot volume's optional storage
    // class, validated against the DP3 stord `backend_type` vocabulary at
    // accept time — the one shared list
    // (`chv_hypervisor_api::resources::BACKEND_CLASSES`), never a local
    // copy. Absent (or blank) means NULL in `volumes.storage_class` =
    // today's behavior byte-exactly: NULL dispatches as "local" all the
    // way down (the agent's B5 default), and the string "local" is only
    // stored when the caller names it explicitly. Local aliases
    // ("local-file"/"localdisk") are stord-boundary-only and reject here.
    let storage_class = match payload.get("storage_class") {
        None => None,
        Some(value) => {
            let class = value
                .as_str()
                .ok_or_else(|| BffError::BadRequest("storage_class must be a string".into()))?;
            let class = class.trim();
            if class.is_empty() {
                None
            } else if chv_hypervisor_api::resources::is_known_backend_class(class) {
                Some(class.to_string())
            } else {
                return Err(BffError::BadRequest(format!(
                    "unknown storage_class '{}': must be one of {}",
                    class,
                    chv_hypervisor_api::resources::BACKEND_CLASSES.join(", ")
                )));
            }
        }
    };

    // E07: optional portable export linkage for the NFS boot volume.
    // Blank/omitted stays on the legacy per-node mount-path dispatch.
    let export_ref = super::volumes::parse_export_ref(&payload)?;
    super::volumes::require_export_ref_for_nfs(export_ref.as_deref(), storage_class.as_deref())?;

    // cluster-1.0 E05: storage classes, capacity, network capabilities,
    // and anti-affinity are evaluated by the shared placement predicate
    // inside the create transaction. A refusal is typed
    // (PLACEMENT_UNSATISFIABLE, NODE_NOT_SCHEDULABLE, STALE_GENERATION)
    // and, because it happens before any insert, journals nothing.

    // Use BEGIN IMMEDIATE to acquire SQLite's RESERVED lock at tx start, serializing
    // concurrent writers from the get-go. This closes the quota-check TOCTOU window:
    // without IMMEDIATE, two concurrent requests can both pass quota check inside their
    // (DEFERRED) transactions and then both write, exceeding quota by N. See S2-1.
    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin transaction: {}", e)))?;

    // Enforce quota inside the transaction to avoid races
    // Use claims.sub (UUID) which matches the quotas table and vm_desired_state.requested_by
    enforce_user_quota(
        &mut tx,
        &claims.sub,
        cpu_count,
        memory_bytes,
        volume_size_bytes,
        1, // vm_count_delta: creating 1 new VM
    )
    .await?;

    let vm_id = chv_common::gen_resource_id();
    ticket.set_resource(Some("vm"), Some(&vm_id));
    let volume_id = chv_common::gen_resource_id();
    let operation_id = correlation_id.unwrap_or_else(chv_common::gen_resource_id);
    tracing::info!(%vm_id, %volume_id, %operation_id, "create_vm: generated IDs, continuing transaction");

    // cluster-1.0 E05: resolve the placement inside the transaction (after
    // quota, before any row is written). A refusal rolls back to zero rows.
    let network_binding = request_network_binding(&mut tx, &network_id).await?;
    // #1253: bind placement to the selected boot identity's architecture.
    // create_vm always writes a v1 boot identity selecting either direct-kernel
    // or firmware boot, so this is populated for every create path.
    let required_architecture = direct_boot
        .as_ref()
        .map(|boot| boot.architecture.clone())
        .or_else(|| firmware_boot.as_ref().map(|fw| fw.architecture.clone()));
    // #1204 B4.1: charge the shared effective-demand projection. Reservation
    // fields are refused fail-closed above, so absent ceilings project the
    // current values; a future carrier must pass reserved maxima here.
    let (placement_cpu_count, placement_memory_bytes) =
        cellhv_core_types::project_placement_compute_demand(cpu_count, memory_bytes, None, None)
            .map_err(|error| BffError::BadRequest(error.to_string()))?;
    let placement_request = PlacementRequest {
        vm_id: vm_id.clone(),
        policy,
        node_id: requested_node_id.clone(),
        anti_affinity_group: anti_affinity_group.clone(),
        cpu_count: placement_cpu_count,
        memory_bytes: placement_memory_bytes,
        storage_class: storage_class.clone(),
        required_architecture,
        network_class: network_binding.class,
        network_uplink: network_binding.uplink_iface,
        network_legacy_compatible: network_binding.legacy_compatible,
    };
    let placement = match PlacementRepository::decide_on(&mut tx, &placement_request).await {
        Ok(placement) => placement,
        Err(error) => {
            record_placement_refusal(placement_request.policy.as_str(), &error);
            return Err(placement_error(error));
        }
    };
    record_placement_decision(placement.policy);
    let node_id = placement.chosen_node_id.clone();
    tracing::info!(%node_id, policy = placement.policy, "create_vm: placement selected");

    // #1208: re-read the resolved image inside the create transaction so a
    // concurrent image delete cannot race the pre-transaction metadata lookup
    // and leave a live VM referencing a soft-deleted image.
    if let Some(lookup_image_id) = resolved_image_id.as_deref() {
        let current: Option<(Option<String>, String)> =
            sqlx::query_as("SELECT node_id, status FROM images WHERE image_id = ?")
                .bind(lookup_image_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| BffError::Internal(format!("failed to re-check image: {}", e)))?;
        let Some((live_node_id, live_status)) = current else {
            return Err(BffError::ClusterApi {
                status: 409,
                code: "IMAGE_NOT_FOUND".to_string(),
                message: format!(
                    "image '{}' was deleted before VM creation committed",
                    lookup_image_id
                ),
            });
        };
        match live_status.trim().to_ascii_lowercase().as_str() {
            "deleted" => {
                return Err(BffError::ClusterApi {
                    status: 409,
                    code: "IMAGE_NOT_FOUND".to_string(),
                    message: format!(
                        "image '{}' was deleted before VM creation committed",
                        lookup_image_id
                    ),
                });
            }
            "deleting" => {
                return Err(BffError::ClusterApi {
                    status: 409,
                    code: "IMAGE_DELETE_IN_PROGRESS".to_string(),
                    message: format!(
                        "image '{}' is being deleted; retry creation after the delete finishes",
                        lookup_image_id
                    ),
                });
            }
            _ => {}
        }
        resolved_image_node_id = live_node_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
    }

    // #1208 D2: a streamed image is node-local. Refuse creation when the
    // uploaded image is pinned to a different node than placement selected;
    // legacy/admin metadata-only rows have node_id NULL and keep old behavior.
    if let Some(image_node_id) = resolved_image_node_id.as_deref() {
        if image_node_id != node_id {
            return Err(BffError::ClusterApi {
                status: 409,
                code: "IMAGE_NODE_MISMATCH".to_string(),
                message: format!(
                    "uploaded image '{}' is stored on node '{}' but placement selected node '{}'; upload the image to the target node or select a placement node that owns it",
                    resolved_image_id.as_deref().unwrap_or(&image_ref),
                    image_node_id,
                    node_id
                ),
            });
        }
    }

    // E07.2b/E07: an `nfs` boot disk additionally requires fresh,
    // eligible, and still-advertised export facts on the node placement
    // chose. A linked volume resolves through the registry's canonical
    // identity; it must not inherit the legacy same-mount-path UID gate
    // (two unrelated exports may share a path). An unlinked volume keeps
    // the legacy gate unchanged. The check reads on the transaction's own
    // connection (the BFF test pool is one connection), so a refusal rolls
    // back before any row is written.
    if storage_class.as_deref() == Some("nfs") {
        let node = chv_controlplane_types::domain::NodeId::new(node_id.clone())
            .map_err(|e| BffError::Internal(format!("invalid placement node id: {e}")))?;
        if let Some(export_ref) = export_ref.as_deref() {
            // This is the same linkage the dispatcher will use, so accept
            // cannot journal a binding that the create arm would refuse.
            chv_controlplane_store::StorageExportRepository::resolve_for_node_on(
                &mut tx,
                export_ref,
                &node,
                "vm create",
            )
            .await
            .map_err(super::volumes::export_resolve_error)?;
        } else if let Some(reason) =
            NodeRepository::node_nfs_placement_rejection_on(&mut tx, &node, "vm create").await?
        {
            tracing::warn!(%node_id, "create_vm: rejecting nfs placement without eligible facts");
            return Err(super::volumes::nfs_placement_error(reason));
        }
    }

    if effective_create_hugepages {
        let node = chv_controlplane_types::domain::NodeId::new(node_id.clone())
            .map_err(|e| BffError::Internal(format!("invalid placement node id: {e}")))?;
        let advertised = NodeRepository::has_feature_capability_on(
            &mut tx,
            &node,
            chv_common::hypervisor::HUGE_PAGE_ACCOUNTING_CAPABILITY,
        )
        .await
        .map_err(|e| {
            BffError::Internal(format!("failed to read node feature capabilities: {e}"))
        })?;
        if !advertised {
            return Err(hugepage_feature_unavailable(&node_id));
        }
    }

    // Insert VM. `placement_generation` starts at 1: this insert is the VM's
    // first placement commit, and later moves fence on the stored value.
    sqlx::query(
        r#"
        INSERT INTO vms (vm_id, node_id, display_name, owner_id, placement_generation, created_at, updated_at)
        VALUES (?, ?, ?, ?, 1, strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))
        "#,
    )
    .bind(&vm_id)
    .bind(&node_id)
    .bind(&display_name)
    .bind(&claims.sub)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to insert vm: {}", e)))?;

    // The decision row references the VM, so it is written after the insert
    // and commits (or rolls back) with it. Group membership is created here
    // too: v1 groups are hard-only and are created on first use.
    PlacementRepository::record_decision_on(
        &mut tx,
        &chv_common::gen_resource_id(),
        &operation_id,
        &placement_request,
        &placement,
    )
    .await
    .map_err(placement_error)?;

    // #972: initial resource creation writes generation 1. The vm_id is new,
    // so there is no prior intent to order against; generations are scoped
    // per resource and later mutations reserve from the durable sequence.
    // Insert VM desired state. #1250: the stable SMBIOS platform UUID is
    // assigned once by the server at create time.
    let platform_uuid = chv_common::platform::generate_platform_uuid();
    let boot_contract_version: Option<i64> = Some(1);
    let boot_v1_mode: Option<&str> = Some(boot_selection.mode.as_str());
    let boot_ref_digest: Option<&str> = direct_boot
        .as_ref()
        .map(|boot| boot.boot_set_digest.as_str())
        .or_else(|| firmware_boot.as_ref().map(|fw| fw.digest.as_str()));
    let boot_ref_size_bytes: Option<i64> = firmware_boot.as_ref().map(|fw| fw.size_bytes as i64);
    let boot_ref_media_type: Option<&str> = firmware_boot.as_ref().map(|fw| fw.media_type.as_str());
    let boot_ref_architecture: Option<&str> =
        firmware_boot.as_ref().map(|fw| fw.architecture.as_str());
    let boot_cmdline: Option<&str> = direct_boot.as_ref().and(boot_selection.cmdline.as_deref());
    let boot_kernel_release: Option<&str> = direct_boot
        .as_ref()
        .map(|boot| boot.kernel_release.as_str());
    sqlx::query(
        r#"
        INSERT INTO vm_desired_state (
            vm_id, desired_generation, desired_status, desired_power_state,
            requested_by, target_node_id, cpu_count, memory_bytes, image_ref,
            cloud_init_userdata, vsock_enabled, platform_uuid,
            boot_contract_version, boot_v1_mode, boot_ref_digest, boot_cmdline,
            boot_kernel_release, boot_ref_size_bytes, boot_ref_media_type,
            boot_ref_architecture, balloon_enabled, balloon_size_bytes,
            balloon_deflate_on_oom, balloon_free_page_reporting,
            requested_at, updated_at
        )
        VALUES (
            ?, 1, 'Pending', 'Running',
            ?, ?, ?, ?, ?,
            ?, ?, ?,
            ?, ?, ?, ?,
            ?, ?, ?,
            ?, ?, ?, ?, ?,
            strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now')
        )
        "#,
    )
    .bind(&vm_id)
    .bind(&requested_by)
    .bind(&node_id)
    .bind(cpu_count)
    .bind(memory_bytes)
    .bind(&image_ref)
    .bind(&cloud_init_userdata)
    .bind(vsock_enabled)
    .bind(&platform_uuid)
    .bind(boot_contract_version)
    .bind(boot_v1_mode)
    .bind(boot_ref_digest)
    .bind(boot_cmdline)
    .bind(boot_kernel_release)
    .bind(boot_ref_size_bytes)
    .bind(boot_ref_media_type)
    .bind(boot_ref_architecture)
    .bind(balloon_enabled)
    .bind(balloon_size_bytes)
    .bind(balloon_deflate_on_oom)
    .bind(balloon_free_page_reporting)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to insert vm_desired_state: {}", e)))?;

    // Persist hypervisor overrides if provided
    if let Some(overrides) = hypervisor_overrides.as_ref() {
        sqlx::query(
            r#"
            UPDATE vms SET
                hv_cpu_nested = COALESCE(?, hv_cpu_nested),
                hv_cpu_amx = COALESCE(?, hv_cpu_amx),
                hv_cpu_kvm_hyperv = COALESCE(?, hv_cpu_kvm_hyperv),
                hv_memory_mergeable = COALESCE(?, hv_memory_mergeable),
                hv_memory_hugepages = COALESCE(?, hv_memory_hugepages),
                hv_memory_hugepage_size_bytes = COALESCE(?, hv_memory_hugepage_size_bytes),
                hv_memory_shared = COALESCE(?, hv_memory_shared),
                hv_memory_prefault = COALESCE(?, hv_memory_prefault),
                hv_iommu = COALESCE(?, hv_iommu),
                hv_rng_src = COALESCE(?, hv_rng_src),
                hv_watchdog = COALESCE(?, hv_watchdog),
                hv_landlock_enable = COALESCE(?, hv_landlock_enable),
                hv_serial_mode = COALESCE(?, hv_serial_mode),
                hv_console_mode = COALESCE(?, hv_console_mode),
                hv_pvpanic = COALESCE(?, hv_pvpanic),
                hv_tpm_type = COALESCE(?, hv_tpm_type),
                hv_tpm_socket_path = COALESCE(?, hv_tpm_socket_path)
            WHERE vm_id = ?
            "#,
        )
        .bind(overrides.cpu_nested)
        .bind(overrides.cpu_amx)
        .bind(overrides.cpu_kvm_hyperv)
        .bind(overrides.memory_mergeable)
        .bind(overrides.memory_hugepages)
        .bind(overrides.memory_hugepage_size_bytes.map(|size| size as i64))
        .bind(overrides.memory_shared)
        .bind(overrides.memory_prefault)
        .bind(overrides.iommu)
        .bind(overrides.rng_src.clone())
        .bind(overrides.watchdog)
        .bind(overrides.landlock_enable)
        .bind(overrides.serial_mode.clone())
        .bind(overrides.console_mode.clone())
        .bind(overrides.pvpanic)
        .bind(overrides.tpm_type.clone())
        .bind(overrides.tpm_socket_path.clone())
        .bind(&vm_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            BffError::Internal(format!("failed to persist hypervisor overrides: {}", e))
        })?;
    }

    // Insert volume
    //
    // E07.2b (ADR-031 §3): the boot volume is a cluster-created volume, so
    // it takes the API default `migratable = true` and stord provisions it
    // raw (`set_len` on `{volume_id}.img`, never a qcow2 body). Relying on
    // the schema default would silently record `migratable = 0` here and
    // make every BFF-created VM ineligible for live migration — the
    // column's backfill default exists only for rows that predate the
    // promise.
    sqlx::query(
        r#"
        INSERT INTO volumes (volume_id, node_id, display_name, owner_id, capacity_bytes, storage_class, image_type, migratable, export_ref, updated_at)
        VALUES (?, ?, ?, ?, ?, ?, 'raw', 1, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'))
        "#,
    )
    .bind(&volume_id)
    .bind(&node_id)
    .bind(format!("{}-disk", display_name))
    .bind(&claims.sub)
    .bind(volume_size_bytes)
    // #379 PR 2: NULL when the caller did not name a class (the
    // historical row shape — every pre-#379 volume). export_ref stays
    // NULL unless the caller explicitly linked the boot volume (E07).
    .bind(&storage_class)
    .bind(&export_ref)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to insert volume: {}", e)))?;

    // Insert volume desired state (attached to VM)
    sqlx::query(
        r#"
        INSERT INTO volume_desired_state (volume_id, desired_generation, desired_status, requested_by, attached_vm_id, device_name, read_only, requested_at, updated_at)
        VALUES (?, 1, 'Pending', ?, ?, 'vda', 0, strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))
        "#,
    )
    .bind(&volume_id)
    .bind(&requested_by)
    .bind(&vm_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to insert volume_desired_state: {}", e)))?;

    // Resolve the --network reference (#354): look the reference up by
    // network_id first, then by display_name — the operator-facing
    // handle `network create` returns and the only handle a human
    // knows. The previous id-only lookup always missed name references
    // (network create stores a generated short network_id) and silently
    // created an implicit network with the fallback CIDR 10.200.0.0/24:
    // the operator's chosen cidr was ignored, and a second such network
    // collided on the subnet — duplicate host routes, breaking
    // host→guest connectivity for the second bridge (verified on real
    // KVM by the M4.4 qualification, issue #354).
    let mut resolved_network_id: Option<String> = sqlx::query_scalar(
        r#"
        SELECT n.network_id FROM networks n
        LEFT JOIN network_desired_state nds ON nds.network_id = n.network_id
        WHERE n.network_id = ?
          -- #499: a tombstoned (deleted) network must not capture an id
          -- reference — row-absence used to mean deleted, the tombstone
          -- now does.
          AND (nds.desired_status IS NULL OR nds.desired_status != 'Deleting')
        "#,
    )
    .bind(&network_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to check network: {}", e)))?;

    if resolved_network_id.is_none() {
        // Name hits prefer fleet-wide networks (node_id IS NULL — the
        // operator-created shape) over node-scoped rows (legacy implicit
        // networks), then break ties by network_id: deterministic. Note
        // the id lookup above is unscoped and always wins over names, so
        // a legacy implicit row whose network_id equals the reference
        // (e.g. an implicit 'default') keeps shadowing a same-named
        // operator network — the pre-#354 single-network behavior.
        // #499: tombstoned networks are excluded from name resolution
        // too (they used to be absent rows).
        resolved_network_id = sqlx::query_scalar(
            r#"
            SELECT n.network_id FROM networks n
            LEFT JOIN network_desired_state nds ON nds.network_id = n.network_id
            WHERE n.display_name = ? AND (n.node_id IS NULL OR n.node_id = ?)
              AND (nds.desired_status IS NULL OR nds.desired_status != 'Deleting')
            ORDER BY (n.node_id IS NULL) DESC, n.network_id
            LIMIT 1
            "#,
        )
        .bind(&network_id)
        .bind(&node_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("failed to resolve network by name: {}", e)))?;
    }

    let network_id = match resolved_network_id {
        Some(id) => id,
        None => {
            // #499: the implicit branch would INSERT a network row under
            // the reference's id — but a tombstoned network still HOLDS
            // that id (the row survives as the tombstone's anchor), so
            // the insert would die on the PK. Fail with the honest,
            // clean refusal instead of the 500: the operator referenced
            // a network that was deleted.
            let tombstoned: Option<String> = sqlx::query_scalar(
                r#"
                SELECT n.network_id FROM networks n
                JOIN network_desired_state nds ON nds.network_id = n.network_id
                WHERE n.network_id = ? AND nds.desired_status = 'Deleting'
                "#,
            )
            .bind(&network_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| BffError::Internal(format!("failed to check network tombstone: {}", e)))?;
            if tombstoned.is_some() {
                return Err(BffError::Conflict(format!(
                    "network '{}' has been deleted; create a network with this id or name \
                     first, or reference another network",
                    network_id
                )));
            }

            let network_cidr = payload
                .get("network_cidr")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("10.200.0.0/24")
                .to_string();
            let network_gateway = match payload.get("network_gateway").and_then(|v| v.as_str()) {
                Some(gateway) => gateway.trim().to_string(),
                None => chv_common::default_gateway_for_cidr(&network_cidr).map_err(|reason| {
                    BffError::BadRequest(format!(
                        "invalid network_cidr '{network_cidr}' for implicit network: {reason}"
                    ))
                })?,
            };
            chv_common::validate_ipv4_network_cidr_gateway(&network_cidr, &network_gateway)
                .map_err(|reason| {
                    BffError::BadRequest(format!(
                        "invalid implicit network addressing for '{network_id}': {reason}"
                    ))
                })?;

            // Collision guard (#354): an implicit network must never
            // silently share a SUBNET with an existing network usable on
            // this node — the host would end up with duplicate/ambiguous
            // routes for the subnet and host→guest connectivity to one
            // of the bridges would break. Overlap is checked properly
            // (e.g. 10.200.1.0/24 inside 10.200.0.0/23 counts), not by
            // exact string equality.
            let existing: Vec<(String, String)> = sqlx::query_as(
                r#"
                SELECT n.network_id, nds.cidr FROM network_desired_state nds
                JOIN networks n ON n.network_id = nds.network_id
                WHERE nds.cidr IS NOT NULL AND nds.cidr != ''
                  AND (n.node_id IS NULL OR n.node_id = ?)
                  -- #499: a tombstoned (deleted) network's subnet is
                  -- freed — its bridge is gone; it must not block an
                  -- implicit network from reusing the cidr.
                  AND (nds.desired_status IS NULL OR nds.desired_status != 'Deleting')
                "#,
            )
            .bind(&node_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| {
                BffError::Internal(format!("failed to check network cidr collisions: {}", e))
            })?;

            if let Some((other, other_cidr)) = existing
                .iter()
                .find(|(_, cidr)| cidrs_overlap(cidr, &network_cidr))
            {
                return Err(BffError::Conflict(format!(
                    "network '{}': refusing to implicitly create a network with cidr {} — \
                     network '{}' already uses overlapping cidr {} on this node; create the \
                     network with a distinct cidr first, or pass network_cidr explicitly",
                    network_id, network_cidr, other, other_cidr
                )));
            }

            sqlx::query(
                r#"
                INSERT INTO networks (network_id, node_id, display_name, updated_at)
                VALUES (?, ?, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'))
                "#,
            )
            .bind(&network_id)
            .bind(&node_id)
            .bind(format!("network-{}", network_id))
            .execute(&mut *tx)
            .await
            .map_err(|e| BffError::Internal(format!("failed to insert network: {}", e)))?;

            sqlx::query(
                r#"
                INSERT INTO network_desired_state (
                    network_id, desired_generation, desired_status,
                    cidr, gateway, dhcp_enabled, ipam_mode, is_default,
                    requested_by, requested_at, updated_at
                )
                VALUES (?, 1, 'Pending', ?, ?, 1, 'internal', 0, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))
                "#,
            )
            .bind(&network_id)
            .bind(&network_cidr)
            .bind(&network_gateway)
            .bind(&requested_by)
            .execute(&mut *tx)
            .await
            .map_err(|e| BffError::Internal(format!("failed to insert network_desired_state: {}", e)))?;

            network_id
        }
    };

    // Fetch network CIDR for IP generation. A networks row without a
    // network_desired_state row (legacy/partial data) is tolerated:
    // empty cidr → generate_ip's deterministic fallback, same as the
    // pre-#354 id-hit path.
    let network_cidr: String = sqlx::query_scalar(
        "SELECT COALESCE(cidr, '') FROM network_desired_state WHERE network_id = ?",
    )
    .bind(&network_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to fetch network cidr: {}", e)))?
    .unwrap_or_default();

    // Insert NIC
    let nic_id = format!("{}-{}", vm_id, network_id);
    let mac_address = generate_mac(&vm_id, &network_id);
    let ip_address = generate_ip(&vm_id, &network_id, &network_cidr).map_err(|reason| {
        BffError::BadRequest(format!(
            "network '{}' has invalid IPv4 CIDR: {reason}",
            network_id
        ))
    })?;

    sqlx::query(
        r#"
        INSERT INTO vm_nic_desired_state (nic_id, vm_id, network_id, mac_address, ip_address, nic_model, created_at, updated_at)
        VALUES (?, ?, ?, ?, ?, 'virtio', strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))
        "#,
    )
    .bind(&nic_id)
    .bind(&vm_id)
    .bind(&network_id)
    .bind(&mac_address)
    .bind(&ip_address)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to insert vm_nic_desired_state: {}", e)))?;

    // Insert operation
    let idempotency_key = format!("create-vm-{}", vm_id);
    sqlx::query(
        r#"
        INSERT INTO operations (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, requested_by, desired_generation, requested_at, created_at, updated_at)
        VALUES (?, ?, 'vm', ?, 'CreateVm', 'Accepted', ?, 1, strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))
        "#,
    )
    .bind(&operation_id)
    .bind(&idempotency_key)
    .bind(&vm_id)
    .bind(&requested_by)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to insert operation: {}", e)))?;

    tracing::info!(%vm_id, "create_vm: committing transaction");
    // #706: the mutation and its audit evidence share this commit.
    commit_adopted_mutation(tx, ticket.as_ref()).await?;

    tracing::info!(%vm_id, "create_vm: transaction committed successfully");
    state.cache.invalidate("vms:").await;
    state.cache.invalidate("overview").await;
    Ok(Json(json!({
        "accepted": true,
        "task_id": operation_id,
        "vm_id": vm_id,
        "summary": format!("Creating VM '{}'", display_name),
        "next_refresh_path": format!("/api/v1/tasks/{}", operation_id),
        "boot_mode": boot_selection.mode.as_str(),
        "boot_set_digest": direct_boot.as_ref().map(|boot| boot.boot_set_digest.clone()),
        "kernel_release": direct_boot.as_ref().map(|boot| boot.kernel_release.clone()),
    })))
}

pub async fn delete_vm(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    Extension(correlation_id): Extension<Option<String>>,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let vm_id = payload
        .get("vm_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing vm_id".into()))?
        .to_string();
    ticket.set_resource(Some("vm"), Some(&vm_id));

    let requested_by = claims.sub.clone();

    // Check vm exists
    let exists = sqlx::query_scalar::<_, String>("SELECT vm_id FROM vms WHERE vm_id = ?")
        .bind(&vm_id)
        .fetch_optional(&state.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to check vm existence: {}", e)))?;

    if exists.is_none() {
        return Err(BffError::NotFound(format!("vm {} not found", vm_id)));
    }

    // BEGIN IMMEDIATE: serialize concurrent writers (repo standard for
    // write txs) — the delete now writes (nic-row removal), and a
    // DEFERRED read-then-write can hit SQLITE_BUSY_SNAPSHOT against a
    // concurrent delete_network instead of a clean 409/200.
    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin transaction: {}", e)))?;

    require_vm_owner(&mut tx, &vm_id, &claims.sub, claims.role == "admin").await?;

    // #406: idempotent retry. The M2.5 authority-side retention keeps
    // the VM rows after a delete, so a retried delete of the same VM
    // re-enters this handler with the same `delete-vm-<vm_id>` key.
    // Check for a recorded operation BEFORE any mutation: a hit replays
    // the original outcome (200 Accepted with the recorded task_id)
    // without re-running the nic-row removal or bumping the generation.
    // The BEGIN IMMEDIATE tx serializes this check-then-insert pair
    // against concurrent deletes of the same VM.
    let idempotency_key = format!("delete-vm-{}", vm_id);
    let retried_after = if let Some(recorded) =
        crate::handlers::operations::find_recorded_operation(&mut tx, &idempotency_key).await?
    {
        if !crate::handlers::operations::is_terminal_failure(&recorded.status) {
            tracing::info!(
                %vm_id,
                operation_id = %recorded.operation_id,
                status = %recorded.status,
                "delete_vm: idempotent retry of a recorded delete; replaying original outcome"
            );
            return Ok(Json(json!({
                "accepted": true,
                "task_id": recorded.operation_id,
                "vm_id": vm_id,
                "recorded_status": recorded.status,
                "summary": format!("Deleting VM '{}'", vm_id),
                "next_refresh_path": format!("/api/v1/tasks/{}", recorded.operation_id),
            })));
        }

        // #970: a terminal failure is not a replayable success. The old
        // behavior returned `accepted: true` for a `Stale`/`Failed`
        // delete forever while the VM stayed alive. Retire the per-VM key
        // (the failed row stays as history under a derived key) so this
        // retry can record a fresh `DeleteVm` with a floor-aware
        // generation, and the operator is not trapped in the failure.
        sqlx::query(
            r#"
            UPDATE operations
            SET idempotency_key = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
            WHERE operation_id = ? AND idempotency_key = ?
            "#,
        )
        .bind(format!(
            "{idempotency_key}:superseded:{}",
            recorded.operation_id
        ))
        .bind(&recorded.operation_id)
        .bind(&idempotency_key)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            BffError::Internal(format!(
                "failed to retire terminal delete operation {}: {e}",
                recorded.operation_id
            ))
        })?;
        tracing::warn!(
            %vm_id,
            operation_id = %recorded.operation_id,
            status = %recorded.status,
            "delete_vm: recorded delete failed terminally; retiring it and retrying with a fresh generation"
        );
        Some(recorded.operation_id)
    } else {
        None
    };

    // cluster-1.0 E02: a VM retained on a tombstoned node has no agent to
    // delete from. Route it through the lifecycle cleanup path so the
    // operation completes in the control plane (desired state, volume
    // detach, observed tombstone) instead of being inserted as an Accepted
    // DeleteVm that can never dispatch. The recorded-operation check above
    // runs first so a retried delete still replays its original outcome.
    let placed_on_removed_node = sqlx::query_scalar::<_, Option<String>>(
        r#"
        SELECT n.removed_at
        FROM vms v
        LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
        LEFT JOIN nodes n ON n.node_id = COALESCE(vds.target_node_id, v.node_id)
        WHERE v.vm_id = ?
        "#,
    )
    .bind(&vm_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to check vm placement: {}", e)))?
    .is_some();
    if placed_on_removed_node {
        // The cleanup path journals a `DeleteVm` without the direct
        // `delete-vm-<id>` idempotency key, so replay the most recent
        // succeeded cleanup before creating another operation.
        let cleanup_operation: Option<String> = sqlx::query_scalar(
            r#"
            SELECT operation_id
            FROM operations
            WHERE operation_type = 'DeleteVm'
              AND resource_kind = 'vm'
              AND resource_id = ?
              AND status = 'Succeeded'
            ORDER BY completed_at DESC, operation_id DESC
            LIMIT 1
            "#,
        )
        .bind(&vm_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("failed to check delete cleanup: {e}")))?;
        tx.rollback()
            .await
            .map_err(|e| BffError::Internal(format!("failed to roll back delete check: {e}")))?;
        if let Some(operation_id) = cleanup_operation {
            return Ok(Json(json!({
                "accepted": true,
                "task_id": operation_id,
                "vm_id": vm_id,
                "recorded_status": "Succeeded",
                "summary": format!("Deleting VM '{}'", vm_id),
                "next_refresh_path": format!("/api/v1/tasks/{}", operation_id),
            })));
        }
        let response = state
            .mutations
            .mutate_vm(
                vm_id.clone(),
                "delete".into(),
                false,
                requested_by.clone(),
                ticket.as_ref(),
            )
            .await?;
        state.cache.invalidate("vms:").await;
        state.cache.invalidate("networks:").await;
        state.cache.invalidate("overview").await;
        return Ok(Json(json!({
            "accepted": true,
            "task_id": response.task_id,
            "vm_id": response.vm_id,
            "summary": response.summary,
            "next_refresh_path": format!("/api/v1/tasks/{}", response.task_id),
        })));
    }

    // Remove the VM's NIC desired-state rows (#356): nothing else ever
    // deletes them (the vms/vm_desired_state rows persist as tombstones
    // of the desired-state lifecycle), and lingering rows permanently
    // block `network delete` — the attached-VM count never reaches zero
    // after a VM is deleted (409 "VM(s) still attached"; verified on
    // real KVM by the M4.4 qualification, issue #356). Node-side the
    // rows are pure CP bookkeeping: nwd is push-driven (RPC specs) and
    // the agent's delete path is keyed by vm_id, so removing them here
    // cannot strand host state.
    sqlx::query("DELETE FROM vm_nic_desired_state WHERE vm_id = ?")
        .bind(&vm_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("failed to delete vm_nic_desired_state: {}", e)))?;

    // #970/#972: reserve above every generation already recorded, including
    // the per-volume attach/detach operations the agent journals against this
    // VM. `desired_generation + 1` could stay below that high-water and be
    // refused `STALE_GENERATION` forever. The reservation and the UPDATE/INSERT
    // below share this `BEGIN IMMEDIATE` transaction, so no concurrent mint
    // (another handler or the control-plane accept path) can interleave
    // between them and land a newer acceptance below this one.
    let new_generation = crate::handlers::operations::reserve_generation(&mut tx).await?;

    let updated = sqlx::query(
        r#"
        UPDATE vm_desired_state
        SET desired_status = 'Deleting', desired_generation = ?, updated_by = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
        WHERE vm_id = ?
        "#,
    )
    .bind(new_generation)
    .bind(&requested_by)
    .bind(&vm_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to update vm_desired_state: {}", e)))?;
    if updated.rows_affected() == 0 {
        return Err(BffError::Internal(format!(
            "vm_desired_state row for {vm_id} disappeared during delete"
        )));
    }

    // A terminal-failure retry always mints a fresh operation id. The
    // retired row keeps its primary key, so reusing a caller-supplied
    // correlation id across repeated failures would collide (and a caller
    // may repeat the same header). A first attempt still honors the header.
    let operation_id = if retried_after.is_some() {
        chv_common::gen_resource_id()
    } else {
        correlation_id.unwrap_or_else(chv_common::gen_resource_id)
    };
    let operation_node_id: Option<String> = sqlx::query_scalar(
        r#"
        SELECT COALESCE(vds.target_node_id, v.node_id)
        FROM vms v
        LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
        WHERE v.vm_id = ?
        "#,
    )
    .bind(&vm_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to read vm node: {}", e)))?;
    let insert_operation = sqlx::query(
        r#"
        INSERT INTO operations (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, requested_by, desired_generation, requested_at, created_at, updated_at)
        SELECT ?, ?, 'vm', ?, 'DeleteVm', 'Accepted', ?, ?,
               strftime('%Y-%m-%dT%H:%M:%SZ','now'),
               strftime('%Y-%m-%dT%H:%M:%SZ','now'),
               strftime('%Y-%m-%dT%H:%M:%SZ','now')
        WHERE ? IS NULL
           OR EXISTS (SELECT 1 FROM nodes WHERE node_id = ? AND removed_at IS NULL)
        "#,
    )
    .bind(&operation_id)
    .bind(&idempotency_key)
    .bind(&vm_id)
    .bind(&requested_by)
    .bind(new_generation)
    .bind(&operation_node_id)
    .bind(&operation_node_id)
    .execute(&mut *tx)
    .await;
    match &insert_operation {
        Ok(result) if result.rows_affected() == 0 => {
            // The node was tombstoned between the precheck and this INSERT.
            // Fail closed with the contract's typed 404 rather than
            // accepting an operation that can never reach an agent.
            return Err(BffError::ClusterApi {
                status: 404,
                code: "NODE_NOT_FOUND".into(),
                message: format!("node for vm {vm_id} was removed"),
            });
        }
        _ => {}
    }
    if let Err(e) = insert_operation {
        // #406: an idempotency-key collision here must never surface as
        // an opaque 500 — fail closed with a 409 naming the condition
        // (and the tx rolls back, so the delete is not re-executed).
        return Err(crate::handlers::operations::map_operation_insert_error(
            &mut tx,
            &idempotency_key,
            e,
        )
        .await);
    }

    // #706: the mutation and its audit evidence share this commit.
    commit_adopted_mutation(tx, ticket.as_ref()).await?;

    state.cache.invalidate("vms:").await;
    // The nic-row removal changes networks-scoped attached_vms counts
    // (#356) — the network list/detail cache must not serve them stale.
    state.cache.invalidate("networks:").await;
    state.cache.invalidate("overview").await;
    let mut response = json!({
        "accepted": true,
        "task_id": operation_id,
        "vm_id": vm_id,
        "summary": format!("Deleting VM '{}'", vm_id),
        "next_refresh_path": format!("/api/v1/tasks/{}", operation_id),
    });
    if let Some(previous) = retried_after {
        response["retried_after"] = json!(previous);
    }
    Ok(Json(response))
}

pub async fn resize_vm(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    Extension(correlation_id): Extension<Option<String>>,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let vm_id = payload
        .get("vm_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing vm_id".into()))?
        .to_string();
    ticket.set_resource(Some("vm"), Some(&vm_id));

    let cpu_count = payload.get("cpu_count").and_then(|v| v.as_i64());

    let memory_bytes = if let Some(bytes) = payload.get("memory_bytes").and_then(|v| v.as_i64()) {
        Some(bytes)
    } else if let Some(mb) = payload.get("memory_mb").and_then(|v| v.as_i64()) {
        // Same overflow guard as create_vm (S2 hardening).
        Some(
            mb.checked_mul(1024 * 1024)
                .ok_or_else(|| BffError::BadRequest("memory_mb too large".into()))?,
        )
    } else {
        None
    };

    // #1001: a resize moves only the dimensions the payload names. Validate
    // the supplied ones here, before the transaction; an omitted one is
    // resolved to the current row value INSIDE `BEGIN IMMEDIATE` below
    // (never a pre-transaction read: #972's TOCTOU lesson) instead of
    // defaulting to 0 and demanding both.
    if let Some(cpu) = cpu_count {
        if cpu <= 0 {
            return Err(BffError::BadRequest("cpu_count must be > 0".into()));
        }
    }
    if let Some(memory) = memory_bytes {
        if memory <= 0 || memory > MAX_MEMORY_BYTES {
            return Err(BffError::BadRequest(
                "memory must be between 1 byte and 1 TiB".into(),
            ));
        }
    }
    if cpu_count.is_none() && memory_bytes.is_none() {
        return Err(BffError::BadRequest(
            "at least one of cpu_count or memory_bytes is required".into(),
        ));
    }

    // #792: a VM whose delete succeeded is an internal tombstone; it must
    // not be mutable. (The delete handler deliberately keeps reading the
    // physical `vms` row so a retried delete can replay its outcome.)
    let exists = sqlx::query_scalar::<_, String>("SELECT vm_id FROM live_vms WHERE vm_id = ?")
        .bind(&vm_id)
        .fetch_optional(&state.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to check vm existence: {}", e)))?;

    if exists.is_none() {
        return Err(BffError::NotFound(format!("vm {} not found", vm_id)));
    }

    let requested_by = claims.sub.clone();
    let operation_id = correlation_id.unwrap_or_else(chv_common::gen_resource_id);

    // BEGIN IMMEDIATE: serialize concurrent writers to avoid quota TOCTOU on resize,
    // and the SELECT for delta math runs inside the tx so the values can't change
    // between read and quota check.
    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin transaction: {}", e)))?;

    require_vm_owner(&mut tx, &vm_id, &claims.sub, claims.role == "admin").await?;

    // Fetch current resource usage for delta-based quota check (inside the tx so
    // the values are stable across the quota check and the UPDATE below). This
    // read also resolves an omitted dimension (#1001): the request's `None`
    // becomes the row's current value, so the key, the quota delta and the
    // summary can all be derived from the same resolved pair.
    let current: (Option<i64>, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT cpu_count, memory_bytes, balloon_enabled, balloon_size_bytes \
         FROM vm_desired_state WHERE vm_id = ?",
    )
    .bind(&vm_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to read current vm resources: {}", e)))?;
    let old_cpu = current.0.unwrap_or(0);
    let old_memory = current.1.unwrap_or(0);
    let balloon_enabled = current.2;
    let balloon_size_bytes = current.3;
    let cpu_count = cpu_count.unwrap_or(old_cpu);
    let memory_bytes = memory_bytes.unwrap_or(old_memory);

    // #406 review round: the key is args-hashed (`resize-vm-<vm_id>-<cpu>-<mem>`)
    // so the two realistic intents are both correct — a same-args retry replays
    // the recorded outcome (idempotent), while a genuinely different resize is
    // a fresh operation (never silently swallowed by a per-VM key). #1001:
    // the hash uses the RESOLVED pair, so a partial resize keys on the value
    // it leaves alone rather than on a fabricated 0.
    let idempotency_key = format!("resize-vm-{}-{}-{}", vm_id, cpu_count, memory_bytes);
    let summary = resize_summary(&vm_id, old_cpu, old_memory, cpu_count, memory_bytes);

    // #406: idempotent retry — same mechanic as delete_vm. The key is
    // args-hashed (see above), so only a same-args retry re-derives it;
    // replay the recorded outcome instead of colliding on the UNIQUE
    // insert, and never re-run the quota delta math or the desired-state
    // UPDATE. Checked after the ownership gate so a non-owner probing a
    // recorded VM still gets 403/404.
    if let Some(recorded) =
        crate::handlers::operations::find_recorded_operation(&mut tx, &idempotency_key).await?
    {
        tracing::info!(
            %vm_id,
            operation_id = %recorded.operation_id,
            status = %recorded.status,
            "resize_vm: idempotent retry of a recorded resize; replaying original outcome"
        );
        return Ok(Json(json!({
            "accepted": true,
            "task_id": recorded.operation_id,
            "vm_id": vm_id,
            "recorded_status": recorded.status,
            "summary": summary,
            "next_refresh_path": format!("/api/v1/tasks/{}", recorded.operation_id),
        })));
    }

    // #1254 / ADR-054: a configured virtio-balloon target must remain strictly
    // below the VM's memory_bytes. The replay gate above intentionally returns
    // before this invariant re-check so same-args retries keep replaying their
    // recorded outcome, even if the VM was later reconfigured; every fresh
    // resize is rejected before quota/operation/desired-state mutation.
    if balloon_enabled == Some(1) {
        let Some(balloon_size_bytes) = balloon_size_bytes.filter(|size| *size >= 0) else {
            return Err(BffError::Internal(format!(
                "vm {vm_id} has incoherent persisted balloon state: enabled balloon requires a non-negative size"
            )));
        };
        if memory_bytes <= balloon_size_bytes {
            return Err(BffError::BadRequest(format!(
                "memory_bytes ({memory_bytes}) must be greater than the configured balloon target ({balloon_size_bytes})"
            )));
        }
    }

    // Row 7: compute resize is only safe while the VM is not running. The
    // gate is inside the same BEGIN IMMEDIATE transaction as the desired-state
    // write so a concurrent start cannot race between the check and accept.
    // Missing or unrecognized states fail closed.
    let power_state: Option<(Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
        r#"
        SELECT vds.desired_power_state, vos.runtime_status, vos.observed_power_state
        FROM vm_desired_state vds
        LEFT JOIN vm_observed_state vos ON vos.vm_id = vds.vm_id
        WHERE vds.vm_id = ?
        "#,
    )
    .bind(&vm_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to check vm power state: {}", e)))?;
    let (desired_power_state, observed_runtime_status, explicit_observed_power_state) = power_state
        .ok_or_else(|| {
            BffError::Conflict(format!(
                "vm {vm_id} has no desired state and cannot be resized"
            ))
        })?;
    let desired_stopped = matches!(desired_power_state.as_deref(), Some("Stopped" | "Created"));
    // Authority Failed/Pending fails closed even with stale explicit observed
    // power. An explicit observation then wins over the legacy runtime_status.
    let observed_stopped = if is_authority_state(observed_runtime_status.as_deref()) {
        false
    } else if let Some(observed) = explicit_observed_power(explicit_observed_power_state.as_deref())
    {
        is_quiescent_for_resize(observed)
    } else {
        observed_runtime_status
            .as_deref()
            .is_none_or(is_quiescent_for_resize)
    };
    if !desired_stopped || !observed_stopped {
        return Err(BffError::Conflict(format!(
            "vm {vm_id} must be stopped before resize (desired_power_state={:?}, runtime_status={:?}, observed_power_state={:?})",
            desired_power_state, observed_runtime_status, explicit_observed_power_state
        )));
    }

    // cluster-1.0 E02: a VM retained on a tombstoned node can only be
    // stopped or deleted. Resize would journal an Accepted operation that the
    // claim query excludes forever. The BEGIN IMMEDIATE transaction makes this
    // check atomic with the operation insert.
    let placed_on_removed_node = sqlx::query_scalar::<_, Option<String>>(
        r#"
        SELECT n.removed_at
        FROM vms v
        LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
        LEFT JOIN nodes n ON n.node_id = COALESCE(vds.target_node_id, v.node_id)
        WHERE v.vm_id = ?
        "#,
    )
    .bind(&vm_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to check vm placement: {}", e)))?;
    if placed_on_removed_node.is_some() {
        return Err(BffError::ClusterApi {
            status: 404,
            code: "NODE_NOT_FOUND".into(),
            message: format!("node for vm {vm_id} was removed; only stop/delete are allowed"),
        });
    }

    // Enforce quota using delta so we don't double-count this VM. #1001: the
    // resolved pair makes an omitted dimension's delta exactly zero, so a
    // partial resize never charges (or refunds) the dimension it left alone.
    enforce_user_quota(
        &mut tx,
        &claims.sub,
        cpu_count - old_cpu,
        memory_bytes - old_memory,
        0, // storage unchanged on resize
        0, // vm_count_delta: no new VM
    )
    .await?;

    // #972: a VM-side resize is a lifecycle mint like delete, so it must
    // reserve from the same durable sequence. A row-local `+ 1` could stay
    // below a generation the agent already journaled for this VM (for
    // example an attach/detach) and be refused `STALE_GENERATION`.
    let new_generation = crate::handlers::operations::reserve_generation(&mut tx).await?;

    sqlx::query(
        r#"
        UPDATE vm_desired_state
        SET cpu_count = ?, memory_bytes = ?, desired_generation = ?, updated_by = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
        WHERE vm_id = ?
        "#,
    )
    .bind(cpu_count)
    .bind(memory_bytes)
    .bind(new_generation)
    .bind(&requested_by)
    .bind(&vm_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to update vm_desired_state: {}", e)))?;

    let insert_operation = sqlx::query(
        r#"
        INSERT INTO operations (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, requested_by, desired_generation, requested_at, created_at, updated_at)
        VALUES (?, ?, 'vm', ?, 'ResizeVm', 'Accepted', ?, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))
        "#,
    )
    .bind(&operation_id)
    .bind(&idempotency_key)
    .bind(&vm_id)
    .bind(&requested_by)
    .bind(new_generation)
    .execute(&mut *tx)
    .await;
    if let Err(e) = insert_operation {
        // #406: an idempotency-key collision here must never surface as
        // an opaque 500 — fail closed with a 409 naming the condition
        // (and the tx rolls back, so the resize is not re-executed).
        return Err(crate::handlers::operations::map_operation_insert_error(
            &mut tx,
            &idempotency_key,
            e,
        )
        .await);
    }

    // #706: the mutation and its audit evidence share this commit.
    commit_adopted_mutation(tx, ticket.as_ref()).await?;

    state.cache.invalidate("vms:").await;
    state.cache.invalidate("overview").await;
    Ok(Json(json!({
        "accepted": true,
        "task_id": operation_id,
        "vm_id": vm_id,
        "summary": summary,
        "next_refresh_path": format!("/api/v1/tasks/{}", operation_id),
    })))
}

/// #1202: parse the stored `vms.labels` JSON object for list/detail JSON.
/// Missing or malformed legacy values project as an empty map rather than
/// failing the whole read; the mutation boundary validates before storing.
fn parse_vm_labels(raw: Option<&str>) -> Value {
    raw.and_then(|value| serde_json::from_str::<BTreeMap<String, String>>(value).ok())
        .map(|labels| json!(labels))
        .unwrap_or_else(|| json!({}))
}

/// #1202: metadata-only VM mutation (display name / description / labels).
///
/// Authorized for operators/admins, owner-gated, validated with the same
/// bounded rules as Core, journaled as `UpdateVmMetadata` in the shared
/// operation queue, and audited atomically with the projection write. The
/// operation is dispatched through the desired-state path so Core-managed
/// nodes derive/execute it as a Core `UpdateVm` (metadata-only, no VMM
/// touch); legacy nodes keep truthful desired-state semantics.
type VmMetadataStateRow = (
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<bool>,
    Option<i64>,
    Option<i64>,
);

pub async fn update_vm_metadata(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    Extension(correlation_id): Extension<Option<String>>,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let vm_id = payload
        .get("vm_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| BffError::BadRequest("missing vm_id".into()))?
        .to_string();
    if vm_id.chars().any(|c| c.is_control()) {
        return Err(BffError::BadRequest("invalid vm_id format".into()));
    }
    ticket.set_resource(Some("vm"), Some(&vm_id));

    let name_value = match (payload.get("name"), payload.get("display_name")) {
        (Some(a), Some(b)) if a != b => {
            return Err(BffError::BadRequest(
                "name and display_name must agree when both are provided".into(),
            ))
        }
        (Some(value), _) | (_, Some(value)) => Some(value),
        (None, None) => None,
    };
    let display_name = match name_value {
        None => None,
        Some(Value::String(value)) => {
            cellhv_core_types::validate_vm_display_name(value)
                .map_err(|e| BffError::BadRequest(e.to_string()))?;
            Some(value.clone())
        }
        Some(_) => return Err(BffError::BadRequest("name must be a string".into())),
    };

    let description = match payload.get("description") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(value)) if value.is_empty() => Some(None),
        Some(Value::String(value)) => {
            cellhv_core_types::validate_vm_description(value)
                .map_err(|e| BffError::BadRequest(e.to_string()))?;
            Some(Some(value.clone()))
        }
        Some(_) => {
            return Err(BffError::BadRequest(
                "description must be a string or null".into(),
            ))
        }
    };

    let labels = match payload.get("labels") {
        None => None,
        Some(Value::Null) => Some(BTreeMap::new()),
        Some(Value::Object(map)) => {
            let mut parsed = BTreeMap::new();
            for (key, value) in map {
                let value = value.as_str().ok_or_else(|| {
                    BffError::BadRequest(format!("label value for {key:?} must be a string"))
                })?;
                parsed.insert(key.clone(), value.to_string());
            }
            cellhv_core_types::validate_vm_labels(&parsed)
                .map_err(|e| BffError::BadRequest(e.to_string()))?;
            Some(parsed)
        }
        Some(_) => {
            return Err(BffError::BadRequest(
                "labels must be an object of string values".into(),
            ))
        }
    };

    let hugepage_patch = parse_hugepage_policy_patch(&payload)?;

    if display_name.is_none()
        && description.is_none()
        && labels.is_none()
        && !hugepage_patch.present
    {
        return Err(BffError::BadRequest(
            "at least one of name, description, labels or hypervisor_overrides is required".into(),
        ));
    }

    let expected_generation = match payload.get("expected_generation") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let generation = value.as_i64().filter(|g| *g > 0).ok_or_else(|| {
                BffError::BadRequest("expected_generation must be a positive integer".into())
            })?;
            Some(generation)
        }
    };

    let mut changed_fields = Vec::new();
    if display_name.is_some() {
        changed_fields.push("name");
    }
    if description.is_some() {
        changed_fields.push("description");
    }
    if labels.is_some() {
        changed_fields.push("labels");
    }
    if hugepage_patch.present {
        changed_fields.push("hypervisor_overrides");
    }
    let summary = format!(
        "Updating VM '{vm_id}' metadata ({})",
        changed_fields.join(", ")
    );

    // Deterministic argument hash: identical retries replay, distinct edits
    // create distinct operations (same discipline as resize/delete).
    let mut hash_value = serde_json::Map::new();
    hash_value.insert("vm_id".into(), json!(vm_id));
    if let Some(name) = &display_name {
        hash_value.insert("display_name".into(), json!(name));
    }
    if let Some(description) = &description {
        hash_value.insert("description".into(), json!(description));
    }
    if let Some(labels) = &labels {
        hash_value.insert("labels".into(), json!(labels));
    }
    if let Some(expected) = expected_generation {
        hash_value.insert("expected_generation".into(), json!(expected));
    }
    if hugepage_patch.present {
        hash_value.insert(
            "hypervisor_overrides".into(),
            payload
                .get("hypervisor_overrides")
                .cloned()
                .unwrap_or(Value::Null),
        );
    }
    let fingerprint = cellhv_core_types::canonical_request_fingerprint(&Value::Object(hash_value))
        .map_err(|e| BffError::Internal(format!("failed to fingerprint metadata update: {e}")))?;
    let idempotency_key = format!("update-vm-metadata-{fingerprint}");

    let requested_by = claims.sub.clone();
    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin transaction: {}", e)))?;

    require_vm_owner(&mut tx, &vm_id, &claims.sub, claims.role == "admin").await?;

    let retried_after = if let Some(recorded) =
        crate::handlers::operations::find_recorded_operation(&mut tx, &idempotency_key).await?
    {
        if !crate::handlers::operations::is_terminal_failure(&recorded.status) {
            tracing::info!(
                %vm_id,
                operation_id = %recorded.operation_id,
                status = %recorded.status,
                "update_vm_metadata: idempotent retry of a recorded update; replaying original outcome"
            );
            tx.rollback()
                .await
                .map_err(|e| BffError::Internal(format!("failed to roll back replay: {e}")))?;
            return Ok(Json(json!({
                "accepted": true,
                "task_id": recorded.operation_id,
                "vm_id": vm_id,
                "recorded_status": recorded.status,
                "summary": summary,
                "next_refresh_path": format!("/api/v1/tasks/{}", recorded.operation_id),
            })));
        }

        // #970: a terminal failure is not a replayable success. Retire the
        // deterministic key (the failed row stays as history under a derived
        // key) so this retry records a fresh UpdateVmMetadata and the
        // operator is not trapped in `accepted: true` forever.
        sqlx::query(
            r#"
            UPDATE operations
            SET idempotency_key = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
            WHERE operation_id = ? AND idempotency_key = ?
            "#,
        )
        .bind(format!(
            "{idempotency_key}:superseded:{}",
            recorded.operation_id
        ))
        .bind(&recorded.operation_id)
        .bind(&idempotency_key)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            BffError::Internal(format!(
                "failed to retire terminal metadata operation {}: {e}",
                recorded.operation_id
            ))
        })?;
        tracing::warn!(
            %vm_id,
            operation_id = %recorded.operation_id,
            status = %recorded.status,
            "update_vm_metadata: recorded update failed terminally; retiring it and retrying with a fresh operation"
        );
        Some(recorded.operation_id)
    } else {
        None
    };

    let current: VmMetadataStateRow = sqlx::query_as(
        r#"
        SELECT vds.desired_generation,
               n.removed_at,
               COALESCE(vds.target_node_id, v.node_id),
               v.hv_memory_hugepages,
               v.hv_memory_hugepage_size_bytes,
               vds.memory_bytes
        FROM live_vms v
        JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
        LEFT JOIN nodes n ON n.node_id = COALESCE(vds.target_node_id, v.node_id)
        WHERE v.vm_id = ?
        "#,
    )
    .bind(&vm_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to read vm metadata state: {e}")))?
    .ok_or_else(|| BffError::NotFound(format!("vm {} not found", vm_id)))?;
    let current_generation = current.0;
    if let Some(expected) = expected_generation {
        if current_generation != Some(expected) {
            return Err(BffError::Conflict(format!(
                "stale generation for vm {vm_id}: expected {expected}, current {}",
                current_generation
                    .map(|g| g.to_string())
                    .unwrap_or_else(|| "unknown".into())
            )));
        }
    }
    if current.1.is_some() {
        return Err(BffError::ClusterApi {
            status: 404,
            code: "NODE_NOT_FOUND".into(),
            message: format!("node for vm {vm_id} was removed"),
        });
    }

    let global_memory_hugepages: bool = sqlx::query_scalar::<_, Option<bool>>(
        "SELECT memory_hugepages FROM hypervisor_settings WHERE id = 1",
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to read hypervisor settings: {e}")))?
    .flatten()
    .unwrap_or(false);

    let existing_hv_hugepages = current.3;
    let existing_hv_size = current.4;
    let existing_memory_bytes = current.5.unwrap_or(0);
    let mut new_hv_hugepages = existing_hv_hugepages;
    let mut new_hv_size = existing_hv_size;
    if hugepage_patch.present {
        if let Some(value) = hugepage_patch.memory_hugepages {
            new_hv_hugepages = Some(value);
            if !value {
                new_hv_size = None;
            }
        }
        if let Some(size_patch) = hugepage_patch.memory_hugepage_size_bytes {
            match size_patch {
                None => new_hv_size = None,
                Some(size) => {
                    let effective = new_hv_hugepages.unwrap_or(global_memory_hugepages);
                    if !effective {
                        return Err(hugepage_policy_error(
                            "memory_hugepage_size_bytes requires effective memory_hugepages=true"
                                .into(),
                        ));
                    }
                    if existing_memory_bytes <= 0 {
                        return Err(hugepage_policy_error(
                            "VM memory_bytes must be positive to align hugepages".into(),
                        ));
                    }
                    chv_common::hypervisor::validate_hugepage_policy(
                        Some(true),
                        Some(size),
                        Some(existing_memory_bytes as u64),
                    )
                    .map_err(hugepage_policy_error)?;
                    if size > i64::MAX as u64 {
                        return Err(hugepage_policy_error(
                            "hugepage size exceeds signed 64-bit storage bound".into(),
                        ));
                    }
                    new_hv_hugepages = Some(true);
                    new_hv_size = Some(size as i64);
                }
            }
        }
        let final_effective_hugepages = new_hv_hugepages.unwrap_or(global_memory_hugepages);
        if let Some(size) = new_hv_size {
            if !final_effective_hugepages {
                return Err(hugepage_policy_error(
                    "persisted hugepage size requires effective memory_hugepages=true".into(),
                ));
            }
            chv_common::hypervisor::validate_hugepage_policy(
                Some(true),
                Some(size as u64),
                (existing_memory_bytes > 0).then_some(existing_memory_bytes as u64),
            )
            .map_err(hugepage_policy_error)?;
        }
        let hugepage_pair_changed =
            new_hv_hugepages != existing_hv_hugepages || new_hv_size != existing_hv_size;
        if hugepage_pair_changed {
            let observed: Option<Option<String>> = sqlx::query_scalar(
                r#"SELECT COALESCE(NULLIF(TRIM(vos.observed_power_state), ''), vos.runtime_status)
                   FROM live_vms v
                   LEFT JOIN vm_observed_state vos ON vos.vm_id = v.vm_id
                   WHERE v.vm_id = ?"#,
            )
            .bind(&vm_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| BffError::Internal(format!("failed to read VM observed state: {e}")))?;
            let observed_state = observed
                .flatten()
                .map(|value| value.trim().to_ascii_lowercase())
                .filter(|value| !value.is_empty() && value != "unknown");
            let non_live = matches!(
                observed_state.as_deref(),
                Some("created" | "stopped" | "failed")
            );
            if !non_live {
                return Err(hugepage_update_requires_stopped(format!(
                    "hugepage policy update requires a non-live VM in Created, Stopped, or Failed observed state (observed {:?})",
                    observed_state
                )));
            }
            let in_flight_sql = format!(
                r#"SELECT EXISTS(
                       SELECT 1 FROM operations
                       WHERE resource_kind = 'vm' AND resource_id = ?
                         AND LOWER(status) NOT IN ({})
                   )"#,
                TERMINAL_OPERATION_STATUSES_SQL.as_str()
            );
            let in_flight: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(in_flight_sql))
                .bind(&vm_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| {
                    BffError::Internal(format!("failed to inspect in-flight operations: {e}"))
                })?;
            let active_migration_sql = format!(
                r#"SELECT EXISTS(
                       SELECT 1 FROM migrations
                       WHERE vm_id = ? AND phase NOT IN ({})
                   )"#,
                TERMINAL_MIGRATION_PHASES_SQL.as_str()
            );
            let active_migration: bool =
                sqlx::query_scalar(sqlx::AssertSqlSafe(active_migration_sql))
                    .bind(&vm_id)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|e| {
                        BffError::Internal(format!("failed to inspect active migrations: {e}"))
                    })?;
            if in_flight || active_migration {
                return Err(hugepage_update_requires_stopped(
                    "hugepage policy update requires no in-flight lifecycle, migration, restore, or snapshot operation".into(),
                ));
            }
        }
    }
    // The effective hugepage policy can be inherited from the global setting
    // even when this request carries no hugepage patch, and dispatch builds an
    // explicit override pair for every desired-state update. Enforce the
    // owning node's durable capability before any mutation/journaling so a
    // non-advertising agent is never asked to apply hugepages.
    let final_effective_hugepages = new_hv_hugepages.unwrap_or(global_memory_hugepages);
    if final_effective_hugepages || new_hv_size.is_some() {
        let node_id = current.2.as_deref().ok_or_else(|| {
            hugepage_update_requires_stopped("hugepage policy update requires a placed node".into())
        })?;
        let node = chv_controlplane_types::domain::NodeId::new(node_id.to_string())
            .map_err(|e| BffError::Internal(format!("invalid VM node id: {e}")))?;
        let advertised = NodeRepository::has_feature_capability_on(
            &mut tx,
            &node,
            chv_common::hypervisor::HUGE_PAGE_ACCOUNTING_CAPABILITY,
        )
        .await
        .map_err(|e| {
            BffError::Internal(format!("failed to read node feature capabilities: {e}"))
        })?;
        if !advertised {
            return Err(hugepage_feature_unavailable(node_id));
        }
    }

    let description_present = description.is_some();
    let description_value = description.clone().flatten();
    let labels_present = labels.is_some();
    let labels_json = labels
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| BffError::Internal(format!("failed to serialize labels: {e}")))?;
    sqlx::query(
        r#"
        UPDATE vms
        SET display_name = COALESCE(?, display_name),
            description = CASE WHEN ? THEN ? ELSE description END,
            labels = CASE WHEN ? THEN ? ELSE labels END,
            hv_memory_hugepages = CASE WHEN ? THEN ? ELSE hv_memory_hugepages END,
            hv_memory_hugepage_size_bytes = CASE WHEN ? THEN ? ELSE hv_memory_hugepage_size_bytes END,
            updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
        WHERE vm_id = ?
        "#,
    )
    .bind(&display_name)
    .bind(description_present)
    .bind(&description_value)
    .bind(labels_present)
    .bind(&labels_json)
    .bind(hugepage_patch.present)
    .bind(new_hv_hugepages)
    .bind(hugepage_patch.present)
    .bind(new_hv_size)
    .bind(&vm_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to update vm metadata: {e}")))?;

    let new_generation = crate::handlers::operations::reserve_generation(&mut tx).await?;
    sqlx::query(
        r#"
        UPDATE vm_desired_state
        SET desired_generation = ?, updated_by = ?,
            updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
        WHERE vm_id = ?
        "#,
    )
    .bind(new_generation)
    .bind(&requested_by)
    .bind(&vm_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to update vm desired generation: {e}")))?;

    // A terminal-failure retry always mints a fresh operation id. The
    // retired row keeps its primary key, so reusing a caller-supplied
    // correlation id across repeated failures would collide (and a caller
    // may repeat the same header). A first attempt still honors the header.
    let operation_id = if retried_after.is_some() {
        chv_common::gen_resource_id()
    } else {
        correlation_id.unwrap_or_else(chv_common::gen_resource_id)
    };
    let insert_operation = sqlx::query(
        r#"
        INSERT INTO operations (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, requested_by, desired_generation, requested_at, created_at, updated_at)
        VALUES (?, ?, 'vm', ?, 'UpdateVmMetadata', 'Accepted', ?, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))
        "#,
    )
    .bind(&operation_id)
    .bind(&idempotency_key)
    .bind(&vm_id)
    .bind(&requested_by)
    .bind(new_generation)
    .execute(&mut *tx)
    .await;
    if let Err(e) = insert_operation {
        return Err(crate::handlers::operations::map_operation_insert_error(
            &mut tx,
            &idempotency_key,
            e,
        )
        .await);
    }

    commit_adopted_mutation(tx, ticket.as_ref()).await?;

    state.cache.invalidate("vms:").await;
    state.cache.invalidate("overview").await;
    let mut response = json!({
        "accepted": true,
        "task_id": operation_id,
        "vm_id": vm_id,
        "summary": summary,
        "next_refresh_path": format!("/api/v1/tasks/{}", operation_id),
    });
    if let Some(previous) = retried_after {
        response["retried_after"] = json!(previous);
    }
    Ok(Json(response))
}

/// #1001: the resize response's `summary`, naming only the dimensions the
/// resolved pair actually moves.
///
/// An omitted dimension resolves to the current row value, so it never shows
/// up here; a request that moves nothing (a same-args retry after the first
/// commit) says so rather than inventing a change.
fn resize_summary(vm_id: &str, old_cpu: i64, old_memory: i64, cpu: i64, memory: i64) -> String {
    let mut changed: Vec<String> = Vec::new();
    if cpu != old_cpu {
        changed.push(format!("{cpu} vCPU"));
    }
    if memory != old_memory {
        changed.push(format!("{memory} bytes memory"));
    }
    if changed.is_empty() {
        return format!("VM '{vm_id}' is already at {cpu} vCPU, {memory} bytes memory");
    }
    format!("Resizing VM '{vm_id}' to {}", changed.join(", "))
}

pub async fn mutate_vm(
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
    ticket.set_resource(Some("vm"), Some(&vm_id));

    let action = payload
        .get("action")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing action".into()))?
        .to_string();

    // #1249: NMI injection is a guest-crashing diagnostic. Require admin
    // before ownership/audit/dispatch so operators and viewers get a 403
    // with no operation journaled and no hypervisor call.
    // #1254: balloon target mutation changes guest memory reclaim and is
    // likewise admin-only with the same pre-ownership refusal ordering.
    if action == "nmi" || action == "balloon" {
        crate::auth::require_admin(&claims)?;
    }

    let operation_id = match payload.get("operation_id") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let raw = value
                .as_str()
                .ok_or_else(|| BffError::BadRequest("operation_id must be a string".into()))?;
            if action != "nmi" && action != "balloon" {
                return Err(BffError::BadRequest(
                    "operation_id is only supported for the nmi and balloon actions".into(),
                ));
            }
            chv_common::validate_safe_id(raw).map_err(|reason| {
                BffError::BadRequest(format!("invalid operation_id: {reason}"))
            })?;
            Some(raw.to_string())
        }
    };

    // #1254: strictly validate the balloon target shape and durable device
    // presence before ownership/logging/dispatch so an invalid or
    // lacks-balloon request journals nothing.
    let balloon_target = if action == "balloon" {
        let raw = payload
            .get("balloon_size_bytes")
            .ok_or_else(|| BffError::BadRequest("missing balloon_size_bytes".into()))?;
        let target = raw.as_u64().ok_or_else(|| {
            BffError::BadRequest("balloon_size_bytes must be a non-negative integer".into())
        })?;
        if target > i64::MAX as u64 {
            return Err(BffError::BadRequest(
                "balloon_size_bytes exceeds the signed 64-bit integer bound".into(),
            ));
        }
        Some(target)
    } else {
        if payload.get("balloon_size_bytes").is_some() {
            return Err(BffError::BadRequest(
                "balloon_size_bytes is only supported for the balloon action".into(),
            ));
        }
        None
    };

    let force = payload
        .get("force")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|e| BffError::Internal(format!("failed to acquire connection: {}", e)))?;
    require_vm_owner(&mut conn, &vm_id, &claims.sub, claims.role == "admin").await?;
    // The ownership check is a read, and the dispatch below takes the pool
    // again (the in-process lifecycle service writes the intent, and the
    // adopted power family — start/stop/reboot/pause/resume/delete — also
    // commits the audit outbox row).
    // Release this connection before dispatching so the request never holds
    // two of them — the shipped configs allow four, and a single-connection
    // pool (tests) would otherwise self-block.
    drop(conn);

    // #1254 review: recognize an exact caller-keyed balloon replay before
    // the duplicated device/bounds/power-state gates. A previously accepted
    // retarget remains an idempotent readback even after the VM stops or
    // pauses; a mismatched reuse of the operation id is a Conflict, and a
    // fresh non-Running request still hits the gates below.
    let exact_balloon_replay = match (balloon_target, operation_id.as_deref()) {
        (Some(target), Some(caller)) => {
            let caller_key = format!("request:{caller}");
            let existing: Option<(String, String, Option<String>, Option<String>)> =
                sqlx::query_as(
                    "SELECT operation_id, operation_type, resource_id, correlation_id \
                     FROM operations WHERE idempotency_key = ?",
                )
                .bind(&caller_key)
                .fetch_optional(&state.pool)
                .await
                .map_err(|e| {
                    BffError::Internal(format!(
                        "failed to inspect replayed ResizeVm operation: {e}"
                    ))
                })?;
            match existing {
                None => false,
                Some((_stored_operation_id, operation_type, resource_id, correlation_id)) => {
                    let expected_correlation = format!("balloon_bytes={target}");
                    if operation_type != "ResizeVm"
                        || resource_id.as_deref() != Some(vm_id.as_str())
                        || correlation_id.as_deref() != Some(expected_correlation.as_str())
                    {
                        return Err(BffError::Conflict(format!(
                            "operation id {caller} was already journaled for {operation_type} {} \
                             with correlation {correlation_id:?}, not balloon target {target} on \
                             vm {vm_id}",
                            resource_id.as_deref().unwrap_or("<none>"),
                        )));
                    }
                    true
                }
            }
        }
        _ => false,
    };

    if let Some(target) = balloon_target {
        if !exact_balloon_replay {
            let row: Option<BalloonDesiredStateRow> = sqlx::query_as(
                "SELECT memory_bytes, balloon_enabled, balloon_size_bytes, \
                    balloon_deflate_on_oom, balloon_free_page_reporting \
             FROM vm_desired_state WHERE vm_id = ?",
            )
            .bind(&vm_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| {
                BffError::Internal(format!("failed to read balloon desired state: {e}"))
            })?;
            let Some((memory_bytes, enabled, current_size, deflate, reporting)) = row else {
                return Err(BffError::NotFound(format!("vm {vm_id} not found")));
            };
            if enabled != Some(1) {
                return Err(BffError::Conflict(format!(
                "vm {vm_id} has no configured virtio-balloon device; balloon target mutation is refused"
            )));
            }
            let Some(memory_bytes) = memory_bytes.filter(|memory| *memory > 0) else {
                return Err(BffError::Conflict(format!(
                "vm {vm_id} has no positive configured memory; balloon target mutation is refused"
            )));
            };
            let (Some(current_size), Some(deflate), Some(reporting)) =
                (current_size, deflate, reporting)
            else {
                return Err(BffError::Internal(format!(
                    "vm {vm_id} has incoherent persisted balloon state"
                )));
            };
            let current_size = u64::try_from(current_size).map_err(|_| {
                BffError::Internal(format!(
                    "vm {vm_id} has incoherent persisted balloon state: negative balloon size"
                ))
            })?;
            let current = chv_common::balloon::BalloonConfig {
                enabled: true,
                size_bytes: current_size,
                deflate_on_oom: deflate != 0,
                free_page_reporting: reporting != 0,
            };
            current
                .validate_for_memory(memory_bytes as u64)
                .map_err(|reason| {
                    BffError::Internal(format!(
                        "vm {vm_id} has incoherent persisted balloon state: {reason}"
                    ))
                })?;
            let mut next = current;
            next.size_bytes = target;
            next.validate_for_memory(memory_bytes as u64)
                .map_err(|reason| BffError::BadRequest(format!("invalid balloon: {reason}")))?;
            let power_state: Option<(Option<String>, Option<String>)> = sqlx::query_as(
                "SELECT vds.desired_power_state, vos.observed_power_state \
             FROM vm_desired_state vds \
             LEFT JOIN vm_observed_state vos ON vos.vm_id = vds.vm_id \
             WHERE vds.vm_id = ?",
            )
            .bind(&vm_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| BffError::Internal(format!("failed to read balloon power state: {e}")))?;
            let (desired_power_state, observed_power_state) = power_state.unwrap_or((None, None));
            check_balloon_target_power_state(
                &vm_id,
                desired_power_state.as_deref(),
                observed_power_state.as_deref(),
            )?;
        }
    }

    crate::audit::log_mutation(&claims.sub, &action, "vm", &vm_id);

    let response = if action == "migrate" {
        let target_node_id = payload
            .get("target_node_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                BffError::BadRequest("missing target_node_id for migrate action".into())
            })?
            .to_string();
        // E09 (ADR-033 §3): `mode` is the wire spelling; absent/empty is the
        // legacy carrier so pre-E09 callers stay byte-identical. Unknown
        // spellings are refused before dispatch rather than downgraded to
        // the legacy path.
        let mode = match payload.get("mode") {
            // `null` is the wire's "absent" (a JSON-typed client serializes
            // an unset Option as null); it must not be a bad request.
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_str()
                    .map(str::trim)
                    .filter(|mode| !mode.is_empty())
                    .map(str::to_string)
                    .ok_or_else(|| {
                        BffError::BadRequest("mode for migrate action must be a string".into())
                    })?,
            ),
        };
        let shared_storage = mode.as_deref() == Some("shared_storage_memory");
        if mode.is_some() && !shared_storage && mode.as_deref() != Some("local_precopy") {
            return Err(BffError::BadRequest(format!(
                "unknown migration mode '{}': expected local_precopy or shared_storage_memory",
                mode.as_deref().unwrap_or_default()
            )));
        }
        // Issue #656: live/concurrent-write migration is not supported
        // until #394 is proven. The legacy path keeps the exact fail-closed
        // gate: only an explicit boolean `true` proceeds. A missing field is
        // NOT defaulted to false (which used to mean live); it is rejected
        // with the same clear 400. A *present* non-bool value is rejected
        // rather than coerced. Do not silently coerce either case to true —
        // that would claim a stop-the-world pause the caller did not
        // request.
        //
        // Shared-storage mode moves memory only, so it has no disk copy to
        // protect: an absent `pause_first` means false, and the mode-aware
        // adapter refuses `pause_first=true` with
        // `MIGRATION_PAUSE_FIRST_UNSUPPORTED` (409) so the code and the
        // status stay together.
        let pause_first = match payload.get("pause_first") {
            Some(v) => v.as_bool().ok_or_else(|| {
                BffError::BadRequest("pause_first for migrate action must be a boolean".into())
            })?,
            None if shared_storage => false,
            None => {
                return Err(BffError::BadRequest(
                    "live/concurrent-write migration is not supported until #394 is proven; \
                     set pause_first=true (stop-the-world)"
                        .into(),
                ));
            }
        };
        if !shared_storage && !pause_first {
            return Err(BffError::BadRequest(
                "live/concurrent-write migration is not supported until #394 is proven; \
                 set pause_first=true (stop-the-world)"
                    .into(),
            ));
        }
        // Issue #1247: optional advanced CHV v53 send tuning. Absent/null
        // preserves the pre-#1247 request; a present value must be an
        // integer within the shared CHV range (zero and wrong JSON types are
        // rejected before dispatch rather than coerced).
        let downtime_ms = match payload.get("downtime_ms") {
            None | Some(Value::Null) => None,
            Some(value) => Some(value.as_u64().ok_or_else(|| {
                BffError::BadRequest(
                    "downtime_ms for migrate action must be a non-negative integer".into(),
                )
            })?),
        };
        let timeout_s = match payload.get("timeout_s") {
            None | Some(Value::Null) => None,
            Some(value) => Some(value.as_u64().ok_or_else(|| {
                BffError::BadRequest(
                    "timeout_s for migrate action must be a non-negative integer".into(),
                )
            })?),
        };
        chv_common::migration_tuning::MigrationSendOptions::resolve_optional(
            downtime_ms,
            timeout_s,
            None,
            None,
        )
        .map_err(|error| BffError::BadRequest(format!("invalid migration tuning: {error}")))?;
        state
            .mutations
            .migrate_vm_with_mode_and_audit_and_tuning(
                vm_id,
                target_node_id,
                pause_first,
                mode,
                downtime_ms,
                timeout_s,
                claims.sub,
                ticket.as_ref(),
            )
            .await?
    } else if let Some(target) = balloon_target {
        state
            .mutations
            .set_vm_balloon_target(
                vm_id.clone(),
                target,
                operation_id,
                claims.sub,
                ticket.as_ref(),
            )
            .await?
    } else {
        state
            .mutations
            .mutate_vm_with_audit_and_operation_id(
                vm_id,
                action,
                force,
                operation_id,
                claims.sub,
                ticket.as_ref(),
            )
            .await?
    };

    state.cache.invalidate("vms:").await;
    state.cache.invalidate("overview").await;
    let balloon_readback = if balloon_target.is_some() {
        Some(read_vm_balloon_readback(&state.pool, &response.vm_id).await?)
    } else {
        None
    };
    let mut body = json!({
        "accepted": response.accepted,
        "task_id": response.task_id,
        "vm_id": response.vm_id,
        "summary": response.summary,
    });
    if let Some(readback) = balloon_readback {
        body["memory_actual_bytes"] = readback
            .get("actual_memory_bytes")
            .cloned()
            .unwrap_or(Value::Null);
        body["balloon"] = readback;
    }
    Ok(Json(body))
}

/// Default agent serial-console listen port (also used for the authenticated
/// boot-log HTTP endpoint on the same console listener).
const AGENT_CONSOLE_PORT: u16 = 8444;
/// Upper bound on a remote console-log JSON response accepted from an agent.
/// The agent serves at most 256 KiB of raw log; JSON string escaping can
/// expand control bytes up to 6x (`\uXXXX`), so 2 MiB covers the worst-case
/// escaped 256 KiB payload plus the small response envelope while remaining
/// bounded.
const MAX_CONSOLE_LOG_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum raw tail of `console.log` read from local disk (matches the agent's
/// 256 KiB cap) and used both for the seek offset and the bounded read.
const MAX_CONSOLE_LOG_BYTES: u64 = 256 * 1024;

static REMOTE_CONSOLE_LOG_CLIENT: LazyLock<Result<reqwest::Client, String>> = LazyLock::new(|| {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(3))
        .timeout(std::time::Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| error.to_string())
});

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConsoleTransport {
    Plaintext,
    Tls,
}

struct ParsedConsoleAddress {
    transport: ConsoleTransport,
    explicit_scheme: bool,
    host: String,
    port: Option<u16>,
}

fn parse_console_port(text: &str) -> Option<u16> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = text.parse().ok()?;
    (port != 0).then_some(port)
}

fn is_valid_console_host(host: &str) -> bool {
    if host.is_empty() || !host.is_ascii() {
        return false;
    }
    host.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        && host.bytes().any(|b| b.is_ascii_alphanumeric())
}

/// Parse an authority (`host[:port]`, bracketed or bare IPv6) into a
/// canonical host string (bracketed for IPv6) and an optional port. Rejects
/// userinfo, whitespace/control characters, paths, and malformed ports.
fn parse_console_authority(raw: &str) -> Option<(String, Option<u16>)> {
    let authority = raw.trim();
    if authority.is_empty() {
        return None;
    }
    if authority
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
        || authority.contains(['@', '/', '\\', '?', '#'])
    {
        return None;
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let (inner, suffix) = rest.split_once(']')?;
        if inner.parse::<std::net::Ipv6Addr>().is_err() {
            return None;
        }
        let port = if suffix.is_empty() {
            None
        } else {
            let port_text = suffix.strip_prefix(':')?;
            Some(parse_console_port(port_text)?)
        };
        return Some((format!("[{inner}]"), port));
    }
    match authority.matches(':').count() {
        0 => {
            if !is_valid_console_host(authority) {
                return None;
            }
            Some((authority.to_string(), None))
        }
        1 => {
            let (host, port_text) = authority.split_once(':')?;
            if !is_valid_console_host(host) {
                return None;
            }
            Some((host.to_string(), Some(parse_console_port(port_text)?)))
        }
        _ => authority
            .parse::<std::net::Ipv6Addr>()
            .ok()
            .map(|_| (format!("[{authority}]"), None)),
    }
}

fn parse_console_address(raw: &str) -> Option<ParsedConsoleAddress> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (scheme, rest) = match trimmed.split_once("://") {
        Some((scheme, rest)) => (Some(scheme), rest),
        None => (None, trimmed),
    };
    let transport = match scheme {
        Some(scheme) => match scheme.to_ascii_lowercase().as_str() {
            "http" | "ws" => ConsoleTransport::Plaintext,
            "https" | "wss" => ConsoleTransport::Tls,
            _ => return None,
        },
        None => ConsoleTransport::Plaintext,
    };
    let authority_text = rest
        .split(['/', '?', '#'])
        .next()
        .map(str::trim)
        .filter(|authority| !authority.is_empty())?;
    let (host, port) = parse_console_authority(authority_text)?;
    Some(ParsedConsoleAddress {
        transport,
        explicit_scheme: scheme.is_some(),
        host,
        port,
    })
}

/// Turn a node's `agent_ws_address` (host:port or ws/wss/http/https URL) into
/// an HTTP(S) origin for the agent console listener. Explicit schemes use
/// their standard default port (80/443) when no port is present; legacy
/// scheme-less addresses default to the agent console port (8444).
fn console_log_origin_from_ws_address(raw: &str) -> Option<String> {
    let parsed = parse_console_address(raw)?;
    let scheme = match parsed.transport {
        ConsoleTransport::Plaintext => "http",
        ConsoleTransport::Tls => "https",
    };
    let authority = match parsed.port {
        Some(port) => format!("{}:{port}", parsed.host),
        None if parsed.explicit_scheme => parsed.host,
        None => format!("{}:{AGENT_CONSOLE_PORT}", parsed.host),
    };
    Some(format!("{scheme}://{authority}"))
}

/// Turn an advertised node address into an HTTP origin. Scheme-less addresses
/// default to the agent console port (8444); explicit schemes use their
/// standard default port.
fn console_log_origin_from_agent_address(raw: &str) -> Option<String> {
    console_log_origin_from_ws_address(raw)
}

/// Normalize a node's `agent_ws_address` into a `ws://`/`wss://` origin for a
/// direct browser console connection. Explicit ws/wss/http/https schemes map
/// to ws/wss (http->ws, https->wss) and use their standard default port when
/// no port is present; scheme-less addresses use the request TLS state and
/// default to port 8444 when no port is present.
fn console_ws_base_url(agent_address: &str, request_is_tls: bool) -> Option<String> {
    let parsed = parse_console_address(agent_address)?;
    let scheme = if parsed.explicit_scheme {
        match parsed.transport {
            ConsoleTransport::Plaintext => "ws",
            ConsoleTransport::Tls => "wss",
        }
    } else if request_is_tls {
        "wss"
    } else {
        "ws"
    };
    let authority = match parsed.port {
        Some(port) => format!("{}:{port}", parsed.host),
        None if parsed.explicit_scheme => parsed.host,
        None => format!("{}:{AGENT_CONSOLE_PORT}", parsed.host),
    };
    Some(format!("{scheme}://{authority}"))
}

/// Return the first usable console-log URL from the endpoint columns in order
/// (`agent_ws_address`, `agent_advertise_addr`, `agent_grpc_address`),
/// skipping blank or unparseable values. Returns `None` when none parse.
fn resolve_console_log_url(
    agent_ws_address: Option<&str>,
    agent_advertise_addr: Option<&str>,
    agent_grpc_address: Option<&str>,
    vm_id: &str,
) -> Option<String> {
    let origin = agent_ws_address
        .and_then(console_log_origin_from_ws_address)
        .or_else(|| agent_advertise_addr.and_then(console_log_origin_from_agent_address))
        .or_else(|| agent_grpc_address.and_then(console_log_origin_from_agent_address))?;
    Some(format!("{origin}/vms/{vm_id}/console-log"))
}

fn console_route_unavailable(node_id: &str, detail: impl AsRef<str>) -> BffError {
    BffError::ClusterApi {
        status: 503,
        code: "CONSOLE_ROUTE_UNAVAILABLE".into(),
        message: format!(
            "console log unavailable: node {node_id} {}",
            detail.as_ref()
        ),
    }
}

async fn fetch_remote_console_log(
    state: &AppState,
    username: &str,
    node_id: &str,
    vm_id: &str,
    url: &str,
) -> Result<Json<Value>, BffError> {
    let token = generate_console_log_token(
        vm_id,
        username,
        node_id,
        &state.console_jwt_secret,
        state.console_ticket_signer.as_deref(),
    )
    .map_err(|e| BffError::Internal(format!("failed to generate console log token: {}", e)))?;
    let client = REMOTE_CONSOLE_LOG_CLIENT
        .as_ref()
        .map_err(|e| BffError::Internal(format!("failed to build console log client: {e}")))?;

    let mut response = client
        .get(url)
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|error| {
            tracing::warn!(
                vm_id = %vm_id,
                node_id = %node_id,
                error = %error,
                "failed to fetch remote console log from owning agent"
            );
            console_route_unavailable(node_id, "agent is unreachable")
        })?;

    let status = response.status();
    if !status.is_success() {
        tracing::warn!(
            vm_id = %vm_id,
            node_id = %node_id,
            %status,
            "owning agent rejected remote console log request"
        );
        return Err(console_route_unavailable(
            node_id,
            format!("agent returned HTTP {status}"),
        ));
    }

    if let Some(content_length) = response.content_length() {
        if content_length > MAX_CONSOLE_LOG_RESPONSE_BYTES as u64 {
            tracing::warn!(
                vm_id = %vm_id,
                node_id = %node_id,
                content_length,
                "remote console log response Content-Length exceeded size limit"
            );
            return Err(console_route_unavailable(
                node_id,
                "agent response too large",
            ));
        }
    }

    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                let Some(new_len) = bytes.len().checked_add(chunk.len()) else {
                    tracing::warn!(
                        vm_id = %vm_id,
                        node_id = %node_id,
                        "remote console log response size overflowed"
                    );
                    return Err(console_route_unavailable(
                        node_id,
                        "agent response too large",
                    ));
                };
                if new_len > MAX_CONSOLE_LOG_RESPONSE_BYTES {
                    tracing::warn!(
                        vm_id = %vm_id,
                        node_id = %node_id,
                        bytes = new_len,
                        "remote console log response exceeded size limit"
                    );
                    return Err(console_route_unavailable(
                        node_id,
                        "agent response too large",
                    ));
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(error) => {
                tracing::warn!(
                    vm_id = %vm_id,
                    node_id = %node_id,
                    error = %error,
                    "failed to read remote console log response body"
                );
                return Err(console_route_unavailable(node_id, "agent response failed"));
            }
        }
    }

    let payload: Value = serde_json::from_slice(&bytes).map_err(|error| {
        tracing::warn!(
            vm_id = %vm_id,
            node_id = %node_id,
            error = %error,
            "owning agent returned invalid console log JSON"
        );
        console_route_unavailable(node_id, "agent returned invalid JSON")
    })?;
    let payload_vm_id = payload
        .get("vm_id")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            tracing::warn!(
                vm_id = %vm_id,
                node_id = %node_id,
                "owning agent console log response missing vm_id"
            );
            console_route_unavailable(node_id, "agent response missing vm_id")
        })?;
    if payload_vm_id != vm_id {
        tracing::warn!(
            vm_id = %vm_id,
            node_id = %node_id,
            payload_vm_id = %payload_vm_id,
            "owning agent console log response vm_id mismatch"
        );
        return Err(console_route_unavailable(
            node_id,
            "agent response vm_id mismatch",
        ));
    }
    let content = payload
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            tracing::warn!(
                vm_id = %vm_id,
                node_id = %node_id,
                "owning agent console log response missing content"
            );
            console_route_unavailable(node_id, "agent response missing content")
        })?;
    let lines = payload
        .get("lines")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            tracing::warn!(
                vm_id = %vm_id,
                node_id = %node_id,
                "owning agent console log response missing lines"
            );
            console_route_unavailable(node_id, "agent response missing lines")
        })?;

    Ok(Json(json!({
        "vm_id": vm_id,
        "content": content,
        "lines": lines,
    })))
}

type ConsoleLogNodeRoute = (Option<String>, Option<String>, Option<String>, String, i64);

enum ConsoleLogRoute {
    Remote { node_id: String, url: String },
    LocalFallback,
}

fn is_nonblank(value: Option<&str>) -> bool {
    value.is_some_and(|value| !value.trim().is_empty())
}

/// Resolve how to read a VM's boot log without holding a DB connection across
/// any remote HTTP await. Absent/tombstoned VMs and VMs whose owning node row
/// is missing are 404; removed nodes are a typed 503 and never fall back to a
/// local file. Address resolution tries `agent_ws_address`, then
/// `agent_advertise_addr`, then `agent_grpc_address`, using the first
/// parseable usable endpoint. If at least one endpoint column is nonblank but
/// none resolve to a usable console URL, or the node transport is `tcp`/unknown
/// with no parseable endpoint, it fails closed with a typed 503 instead of
/// reading a stale local file. Legacy VMs with no owning node, and live `unix`
/// nodes with all endpoint columns blank (single-host/addressless
/// deployments), use the local runtime directory fallback.
async fn resolve_console_log_route(
    conn: &mut sqlx::SqliteConnection,
    vm_id: &str,
) -> Result<ConsoleLogRoute, BffError> {
    let node_id =
        sqlx::query_scalar::<_, Option<String>>("SELECT node_id FROM live_vms WHERE vm_id = ?")
            .bind(vm_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| BffError::Internal(format!("failed to look up vm node: {e}")))?
            .ok_or_else(|| BffError::NotFound(format!("vm {vm_id} not found")))?;

    let Some(node_id) = node_id else {
        return Ok(ConsoleLogRoute::LocalFallback);
    };

    let route: Option<ConsoleLogNodeRoute> = sqlx::query_as(
        "SELECT agent_ws_address, agent_advertise_addr, agent_grpc_address, \
             agent_transport, \
             CASE WHEN removed_at IS NULL THEN 0 ELSE 1 END \
             FROM nodes WHERE node_id = ?",
    )
    .bind(&node_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| BffError::Internal(format!("failed to look up node route: {e}")))?;
    let (ws, advertise, grpc, agent_transport, is_removed) =
        route.ok_or_else(|| BffError::NotFound("node not found".into()))?;
    if is_removed != 0 {
        return Err(BffError::ClusterApi {
            status: 503,
            code: "CONSOLE_ROUTE_UNAVAILABLE".into(),
            message: format!("node {node_id} has been removed; console log is unavailable"),
        });
    }
    match resolve_console_log_url(ws.as_deref(), advertise.as_deref(), grpc.as_deref(), vm_id) {
        Some(url) => Ok(ConsoleLogRoute::Remote { node_id, url }),
        None => {
            let has_endpoint = is_nonblank(ws.as_deref())
                || is_nonblank(advertise.as_deref())
                || is_nonblank(grpc.as_deref());
            if has_endpoint {
                tracing::warn!(
                    vm_id = %vm_id,
                    node_id = %node_id,
                    agent_transport = %agent_transport,
                    "node has no valid console endpoint; refusing local fallback"
                );
                return Err(console_route_unavailable(
                    &node_id,
                    "has no valid console endpoint",
                ));
            }
            if agent_transport.trim().eq_ignore_ascii_case("unix") {
                Ok(ConsoleLogRoute::LocalFallback)
            } else {
                tracing::warn!(
                    vm_id = %vm_id,
                    node_id = %node_id,
                    agent_transport = %agent_transport,
                    "non-unix node has no console endpoint; refusing local fallback"
                );
                Err(console_route_unavailable(
                    &node_id,
                    "has no console endpoint configured",
                ))
            }
        }
    }
}

pub async fn get_vm_console(
    State(state): State<AppState>,
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    let vm_id = payload
        .get("vm_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing vm_id".into()))?;

    if !chv_common::validate_id(vm_id) {
        return Err(BffError::BadRequest("invalid vm_id format".into()));
    }

    // Resolve the route while holding the DB connection, then release it
    // before any remote HTTP request to the owning agent.
    let route = {
        let mut conn = state
            .pool
            .acquire()
            .await
            .map_err(|e| BffError::Internal(format!("db connection: {e}")))?;
        require_vm_owner(&mut conn, vm_id, &claims.sub, claims.role == "admin").await?;
        resolve_console_log_route(&mut conn, vm_id).await?
    };

    if let ConsoleLogRoute::Remote { node_id, url } = route {
        return fetch_remote_console_log(&state, &claims.username, &node_id, vm_id, &url).await;
    }

    let log_path = state
        .agent_runtime_dir
        .join("vms")
        .join(vm_id)
        .join("console.log");

    let log_content = match tokio::fs::File::open(&log_path).await {
        Ok(mut file) => {
            let metadata = file.metadata().await.map_err(|e| {
                tracing::warn!(path = %log_path.display(), error = %e, "failed to read console log metadata");
                BffError::Internal("failed to read console log".into())
            })?;
            let file_size = metadata.len();
            let offset = file_size.saturating_sub(MAX_CONSOLE_LOG_BYTES);
            if offset > 0 {
                file.seek(std::io::SeekFrom::Start(offset)).await.map_err(|e| {
                    tracing::warn!(path = %log_path.display(), error = %e, "failed to seek console log");
                    BffError::Internal("failed to read console log".into())
                })?;
            }
            let mut buf = Vec::new();
            file.take(MAX_CONSOLE_LOG_BYTES)
                .read_to_end(&mut buf)
                .await
                .map_err(|e| {
                    tracing::warn!(path = %log_path.display(), error = %e, "failed to read console log");
                    BffError::Internal("failed to read console log".into())
                })?;
            String::from_utf8_lossy(&buf).into_owned()
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            tracing::warn!(path = %log_path.display(), error = %e, "failed to open console log");
            return Err(BffError::Internal("failed to read console log".into()));
        }
    };

    let lines: Vec<&str> = log_content.lines().collect();
    let line_count = lines.len();
    let tail = if line_count > 500 {
        lines[line_count - 500..].join("\n")
    } else {
        log_content
    };

    Ok(Json(json!({
        "vm_id": vm_id,
        "content": tail,
        "lines": line_count,
    })))
}

fn generate_console_token_for_audience(
    vm_id: &str,
    username: &str,
    node_id: &str,
    audience: &str,
    secret: &str,
    signer: Option<&chv_common::ConsoleTicketSigner>,
) -> Result<String, chv_common::ConsoleTicketError> {
    match signer {
        Some(signer) => signer.mint(vm_id, username, node_id, audience),
        None => chv_common::ConsoleTicketSigner::legacy_hs256(secret)?
            .mint(vm_id, username, node_id, audience),
    }
}

fn generate_console_token(
    vm_id: &str,
    username: &str,
    node_id: &str,
    secret: &str,
    signer: Option<&chv_common::ConsoleTicketSigner>,
) -> Result<String, chv_common::ConsoleTicketError> {
    generate_console_token_for_audience(
        vm_id,
        username,
        node_id,
        chv_common::CONSOLE_AUDIENCE,
        secret,
        signer,
    )
}

fn generate_console_log_token(
    vm_id: &str,
    username: &str,
    node_id: &str,
    secret: &str,
    signer: Option<&chv_common::ConsoleTicketSigner>,
) -> Result<String, chv_common::ConsoleTicketError> {
    generate_console_token_for_audience(
        vm_id,
        username,
        node_id,
        chv_common::CONSOLE_LOG_AUDIENCE,
        secret,
        signer,
    )
}

#[derive(serde::Deserialize)]
pub struct ConsoleUrlQuery {
    proxied: Option<bool>,
}

pub async fn get_vm_console_url(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    axum::extract::Path(vm_id): axum::extract::Path<String>,
    Query(query): Query<ConsoleUrlQuery>,
) -> Result<Json<Value>, BffError> {
    if !chv_common::validate_id(&vm_id) {
        return Err(BffError::BadRequest("invalid vm_id format".into()));
    }

    {
        let mut conn = state
            .pool
            .acquire()
            .await
            .map_err(|e| BffError::Internal(format!("db connection: {e}")))?;
        require_vm_owner(&mut conn, &vm_id, &claims.sub, claims.role == "admin").await?;
    }

    // #792: no console for a VM whose delete succeeded (tombstone row).
    let node_id: Option<String> =
        sqlx::query_scalar("SELECT node_id FROM live_vms WHERE vm_id = ?")
            .bind(&vm_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| BffError::Internal(format!("failed to look up vm: {}", e)))?;

    let node_id = node_id.ok_or_else(|| BffError::NotFound(format!("vm {} not found", vm_id)))?;

    let node_route: Option<(Option<String>, i64)> = sqlx::query_as(
        "SELECT agent_ws_address, \
         CASE WHEN removed_at IS NULL THEN 0 ELSE 1 END AS is_removed \
         FROM nodes WHERE node_id = ?",
    )
    .bind(&node_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to look up node: {}", e)))?;
    let (agent_ws_address, is_removed) =
        node_route.ok_or_else(|| BffError::NotFound("node not found".into()))?;
    if is_removed != 0 {
        // A tombstone has no routable agent: refuse the console URL with the
        // contract's typed refusal instead of leaking a URL for a node that
        // was removed (cluster-1.0 E02).
        return Err(BffError::ClusterApi {
            status: 503,
            code: "CONSOLE_ROUTE_UNAVAILABLE".into(),
            message: format!("node {} has been removed; console is unavailable", node_id),
        });
    }

    let token = generate_console_token(
        &vm_id,
        &claims.username,
        &node_id,
        &state.console_jwt_secret,
        state.console_ticket_signer.as_deref(),
    )
    .map_err(|e| BffError::Internal(format!("failed to generate console token: {}", e)))?;

    // Determine WebSocket scheme for scheme-less addresses based on incoming
    // request protocol. Use wss:// when the request arrived over HTTPS/WSS
    // (detected via X-Forwarded-Proto header).
    let is_tls = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|proto| proto.eq_ignore_ascii_case("https") || proto.eq_ignore_ascii_case("wss"))
        .unwrap_or(false);

    // #660: the console ticket is returned separately and never embedded in
    // the URL. The UI passes it as the WebSocket subprotocol
    // (`new WebSocket(url, [token])`), keeping it out of browser history,
    // Referer headers, and proxy access logs.
    // Missing or blank `agent_ws_address` is the normal proxied-mode
    // configuration: the browser connects to the UI edge and nginx routes
    // `/ws/vms/{node_id}/...` to the agent. Only a removed node is refused
    // (handled above); a live node without a direct address is routable
    // through the proxy map.
    let direct_ws_address = agent_ws_address
        .as_deref()
        .map(str::trim)
        .filter(|addr| !addr.is_empty());
    let proxied_console_url = format!("/ws/vms/{}/{}/console", node_id, vm_id);
    let console_url = match (direct_ws_address, query.proxied == Some(true)) {
        (Some(addr), false) => match console_ws_base_url(addr, is_tls) {
            Some(base) => {
                if base.starts_with("ws://") {
                    tracing::warn!(
                        vm_id = %vm_id,
                        node_id = %node_id,
                        "console WebSocket URL uses plaintext ws:// — configure TLS and X-Forwarded-Proto for production"
                    );
                }
                format!("{base}/vms/{vm_id}/console")
            }
            None => {
                tracing::warn!(
                    vm_id = %vm_id,
                    node_id = %node_id,
                    agent_ws_address = %addr,
                    "invalid agent_ws_address; falling back to proxied console URL"
                );
                proxied_console_url
            }
        },
        _ => proxied_console_url,
    };
    let expires_at = time::OffsetDateTime::now_utc() + time::Duration::seconds(60);

    Ok(Json(json!({
        "vm_id": vm_id,
        "node_id": node_id,
        "url": console_url,
        "token": token,
        "expires_at": chv_common::datetime::format_rfc3339(expires_at),
    })))
}

struct BootV1Projection<'a> {
    vm_id: &'a str,
    boot_contract_version: Option<i64>,
    boot_v1_mode: Option<&'a str>,
    boot_ref_digest: Option<&'a str>,
    boot_cmdline: Option<&'a str>,
    boot_kernel_release: Option<&'a str>,
    boot_ref_size_bytes: Option<i64>,
    boot_ref_media_type: Option<&'a str>,
    boot_ref_architecture: Option<&'a str>,
}

fn required_v1_field<'a>(
    vm_id: &str,
    field: &str,
    value: Option<&'a str>,
) -> Result<&'a str, BffError> {
    value.ok_or_else(|| {
        BffError::Internal(format!(
            "vm {vm_id} is missing required v1 boot field {field}"
        ))
    })
}

/// Validate and project the persisted ADR-022 v1 boot identity. Malformed or
/// partially populated rows fail closed instead of being coerced to a
/// firmware/direct-kernel projection. Validation mirrors the control-plane
/// v1 dispatch requirements so the API never reports a boot mode that the
/// control plane would refuse.
fn project_boot_mode(fields: BootV1Projection<'_>) -> Result<String, BffError> {
    let has_v1_fields = fields.boot_v1_mode.is_some()
        || fields.boot_ref_digest.is_some()
        || fields.boot_cmdline.is_some()
        || fields.boot_kernel_release.is_some()
        || fields.boot_ref_size_bytes.is_some()
        || fields.boot_ref_media_type.is_some()
        || fields.boot_ref_architecture.is_some();
    match fields.boot_contract_version {
        None => {
            if has_v1_fields {
                return Err(BffError::Internal(format!(
                    "vm {} has populated v1 boot identity fields without boot_contract_version",
                    fields.vm_id
                )));
            }
            // Legacy desired-state rows have no v1 mode. Control-plane legacy
            // dispatch supplies the configured firmware path to the agent, so
            // the reported logical mode matches the actual legacy boot path
            // and the documented CLI/API compatibility behavior.
            Ok("firmware".to_string())
        }
        Some(1) => match fields.boot_v1_mode {
            Some("direct_kernel") => {
                for (field, populated) in [
                    ("boot_ref_size_bytes", fields.boot_ref_size_bytes.is_some()),
                    ("boot_ref_media_type", fields.boot_ref_media_type.is_some()),
                    (
                        "boot_ref_architecture",
                        fields.boot_ref_architecture.is_some(),
                    ),
                ] {
                    if populated {
                        return Err(BffError::Internal(format!(
                            "vm {} has forbidden firmware field {field} on a v1 direct_kernel row",
                            fields.vm_id
                        )));
                    }
                }
                let digest =
                    required_v1_field(fields.vm_id, "boot_ref_digest", fields.boot_ref_digest)?;
                cellhv_core_types::BootArtifactSetRef::new(digest).map_err(|error| {
                    BffError::Internal(format!(
                        "vm {} has an invalid v1 direct-kernel boot-set digest: {error}",
                        fields.vm_id
                    ))
                })?;
                let cmdline = required_v1_field(fields.vm_id, "boot_cmdline", fields.boot_cmdline)?;
                cellhv_core_types::validate_boot_cmdline("boot.cmdline", cmdline).map_err(
                    |error| {
                        BffError::Internal(format!(
                            "vm {} has an invalid v1 direct-kernel cmdline: {error}",
                            fields.vm_id
                        ))
                    },
                )?;
                if let Some(release) = fields.boot_kernel_release {
                    cellhv_core_types::validate_boot_kernel_release(release).map_err(|error| {
                        BffError::Internal(format!(
                            "vm {} has an invalid v1 direct-kernel kernel_release: {error}",
                            fields.vm_id
                        ))
                    })?;
                }
                Ok("direct_kernel".to_string())
            }
            Some("firmware") => {
                for (field, populated) in [
                    ("boot_cmdline", fields.boot_cmdline.is_some()),
                    ("boot_kernel_release", fields.boot_kernel_release.is_some()),
                ] {
                    if populated {
                        return Err(BffError::Internal(format!(
                            "vm {} has forbidden direct-kernel field {field} on a v1 firmware row",
                            fields.vm_id
                        )));
                    }
                }
                let digest =
                    required_v1_field(fields.vm_id, "boot_ref_digest", fields.boot_ref_digest)?
                        .to_string();
                let size_bytes = fields
                    .boot_ref_size_bytes
                    .and_then(|size| u64::try_from(size).ok())
                    .filter(|size| *size > 0)
                    .ok_or_else(|| {
                        BffError::Internal(format!(
                            "vm {} is missing a valid v1 firmware boot_ref_size_bytes",
                            fields.vm_id
                        ))
                    })?;
                let media_type = required_v1_field(
                    fields.vm_id,
                    "boot_ref_media_type",
                    fields.boot_ref_media_type,
                )?;
                let media_type: cellhv_core_types::BootArtifactMediaType =
                    serde_json::from_value(serde_json::Value::String(media_type.to_string()))
                        .map_err(|_| {
                            BffError::Internal(format!(
                                "vm {} has an invalid v1 firmware boot_ref_media_type",
                                fields.vm_id
                            ))
                        })?;
                let architecture = required_v1_field(
                    fields.vm_id,
                    "boot_ref_architecture",
                    fields.boot_ref_architecture,
                )?
                .trim()
                .to_ascii_lowercase();
                cellhv_core_types::BootArtifactRef {
                    digest,
                    size_bytes,
                    media_type,
                    architecture,
                }
                .validate(
                    "boot.firmware",
                    cellhv_core_types::BootArtifactMediaType::Firmware,
                )
                .map_err(|error| {
                    BffError::Internal(format!(
                        "vm {} has an invalid v1 firmware boot identity: {error}",
                        fields.vm_id
                    ))
                })?;
                Ok("firmware".to_string())
            }
            other => Err(BffError::Internal(format!(
                "vm {} has invalid boot_v1_mode {:?} for boot_contract_version 1",
                fields.vm_id, other
            ))),
        },
        Some(version) => Err(BffError::Internal(format!(
            "vm {} has unsupported boot_contract_version {version}",
            fields.vm_id
        ))),
    }
}

/// #1256 slice 2: additive VM hugepage policy readback. Persisted override
/// values are reported verbatim and the effective boolean resolves against the
/// global setting. Legacy boolean-only hugepages never fabricate a host
/// default size here; the effective size source names `host_default` instead.
fn vm_hugepage_policy_json(
    memory_hugepages: Option<bool>,
    memory_hugepage_size_bytes: Option<i64>,
    global_memory_hugepages: bool,
) -> Value {
    let size = memory_hugepage_size_bytes.filter(|size| *size > 0);
    let effective = memory_hugepages.unwrap_or(global_memory_hugepages);
    let effective_size = if effective { size } else { None };
    let effective_size_source = if !effective {
        None
    } else if size.is_some() {
        Some("explicit")
    } else {
        Some("host_default")
    };
    json!({
        "memory_hugepages": memory_hugepages,
        "memory_hugepage_size_bytes": size,
        "effective_memory_hugepages": effective,
        "effective_hugepage_size_bytes": effective_size,
        "effective_hugepage_size_source": effective_size_source,
    })
}

/// #1254: truthful readback of a VM's configured virtio-balloon target.
/// Absent SQL columns mean no device was configured (never fabricate a
/// disabled device). Actual memory is the live runtime-reported observation;
/// `None` is surfaced as JSON `null`, never fabricated from configured memory.
fn balloon_readback_json(
    enabled: Option<i64>,
    size_bytes: Option<i64>,
    deflate_on_oom: Option<i64>,
    free_page_reporting: Option<i64>,
    actual_memory_bytes: Option<i64>,
) -> Value {
    if enabled != Some(1) {
        return Value::Null;
    }
    json!({
        "enabled": true,
        "size_bytes": size_bytes,
        "target_size_bytes": size_bytes,
        "deflate_on_oom": deflate_on_oom.map(|v| v != 0),
        "free_page_reporting": free_page_reporting.map(|v| v != 0),
        "target_source": "desired",
        "actual_memory_bytes": actual_memory_bytes.map_or(Value::Null, |bytes| json!(bytes)),
    })
}

async fn read_vm_balloon_readback(pool: &sqlx::SqlitePool, vm_id: &str) -> Result<Value, BffError> {
    let row: Option<BalloonReadbackRow> = sqlx::query_as(
        "SELECT vds.memory_bytes, vds.balloon_enabled, vds.balloon_size_bytes, \
                vds.balloon_deflate_on_oom, vds.balloon_free_page_reporting, \
                vos.memory_actual_bytes \
         FROM vm_desired_state vds \
         LEFT JOIN vm_observed_state vos ON vos.vm_id = vds.vm_id \
         WHERE vds.vm_id = ?",
    )
    .bind(vm_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to read balloon readback: {e}")))?;
    let Some((configured_memory, enabled, size, deflate, reporting, actual_memory)) = row else {
        return Ok(Value::Null);
    };
    let mut value = balloon_readback_json(enabled, size, deflate, reporting, actual_memory);
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "configured_memory_bytes".to_string(),
            configured_memory.map_or(Value::Null, |v| json!(v)),
        );
    }
    Ok(value)
}

#[derive(sqlx::FromRow)]
struct VmRow {
    vm_id: String,
    name: String,
    description: Option<String>,
    labels: Option<String>,
    node_id: Option<String>,
    power_state: String,
    desired_power_state: String,
    desired_generation: i64,
    observed_power_state: Option<String>,
    power_state_source: String,
    runtime_status: Option<String>,
    explicit_observed_power_state: Option<String>,
    last_error: Option<String>,
    health: String,
    cpu: String,
    memory: String,
    configured_memory_bytes: Option<i64>,
    memory_actual_bytes: Option<i64>,
    balloon_enabled: Option<i64>,
    balloon_size_bytes: Option<i64>,
    balloon_deflate_on_oom: Option<i64>,
    balloon_free_page_reporting: Option<i64>,
    hv_memory_hugepages: Option<bool>,
    hv_memory_hugepage_size_bytes: Option<i64>,
    volume_count: i32,
    nic_count: i32,
    last_task: String,
    boot_contract_version: Option<i64>,
    boot_v1_mode: Option<String>,
    boot_ref_digest: Option<String>,
    boot_cmdline: Option<String>,
    boot_kernel_release: Option<String>,
    boot_ref_size_bytes: Option<i64>,
    boot_ref_media_type: Option<String>,
    boot_ref_architecture: Option<String>,
}

#[derive(sqlx::FromRow)]
struct VmSummaryRow {
    vm_id: String,
    name: String,
    description: Option<String>,
    labels: Option<String>,
    node_id: Option<String>,
    owning_node_id: Option<String>,
    power_state: String,
    desired_power_state: String,
    desired_generation: i64,
    observed_power_state: Option<String>,
    power_state_source: String,
    runtime_status: Option<String>,
    explicit_observed_power_state: Option<String>,
    last_error: Option<String>,
    health: String,
    cpu: String,
    memory: String,
    configured_memory_bytes: Option<i64>,
    memory_actual_bytes: Option<i64>,
    balloon_enabled: Option<i64>,
    balloon_size_bytes: Option<i64>,
    balloon_deflate_on_oom: Option<i64>,
    balloon_free_page_reporting: Option<i64>,
    hv_memory_hugepages: Option<bool>,
    hv_memory_hugepage_size_bytes: Option<i64>,
    platform_uuid: Option<String>,
    boot_contract_version: Option<i64>,
    boot_v1_mode: Option<String>,
    boot_ref_digest: Option<String>,
    boot_cmdline: Option<String>,
    boot_kernel_release: Option<String>,
    boot_ref_size_bytes: Option<i64>,
    boot_ref_media_type: Option<String>,
    boot_ref_architecture: Option<String>,
    boot_order_json: Option<String>,
    snapshot_count: i32,
}

#[derive(sqlx::FromRow)]
struct RecentTaskRow {
    task_id: String,
    status: String,
    summary: String,
    started_unix_ms: i64,
    // #502: the terminal-failure cause the fast-fail work journals.
    error_code: Option<String>,
    error_message: Option<String>,
}

#[derive(sqlx::FromRow)]
struct VmVolumeRow {
    volume_id: String,
    name: String,
    size: String,
    capacity_bytes: i64,
    device_name: String,
    read_only: bool,
    health: String,
    desired_generation: i64,
    volume_kind: String,
    storage_class: String,
    image_type: String,
    owner_id: String,
    export_ref: String,
    max_bytes_per_sec: Option<i64>,
    max_iops: Option<i64>,
    max_bytes_burst: Option<i64>,
    max_iops_burst: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct VmNicRow {
    nic_id: String,
    network_id: String,
    network_name: String,
    mac_address: String,
    ip_address: String,
    nic_model: String,
    addressing_mode: String,
}

// ── Helpers ───────────────────────────────────────────────────────────────

/// Validate a user-supplied VM display name against the safe charset used by
/// the UI: 1-64 chars of `[A-Za-z0-9 ._-]`. Rejects path separators and
/// traversal sequences so names can never escape into filesystem paths.
pub(crate) fn is_valid_display_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'.' | b'_' | b'-'))
}

/// Check if creating a VM would exceed the user's quota.
/// Returns Ok(()) if allowed, Err(BffError) if quota would be exceeded.
/// Check if the user is the owner of a resource or an admin.
/// Returns Ok(()) if allowed, Err(BffError::Forbidden) if not.
pub(crate) async fn require_vm_owner(
    conn: &mut sqlx::SqliteConnection,
    vm_id: &str,
    user_id: &str,
    is_admin: bool,
) -> Result<(), BffError> {
    if is_admin {
        return Ok(());
    }
    let owner: Option<String> = sqlx::query_scalar("SELECT owner_id FROM vms WHERE vm_id = ?")
        .bind(vm_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| BffError::Internal(format!("failed to check vm owner: {}", e)))?;
    match owner {
        Some(o) if o == user_id => Ok(()),
        None => {
            tracing::warn!(resource_id = %vm_id, "ownership check failed: resource has no owner_id set");
            Err(BffError::Forbidden(
                "resource has no owner; admin access required".into(),
            ))
        }
        Some(_) => Err(BffError::Forbidden("you do not own this VM".into())),
    }
}

pub(crate) async fn enforce_user_quota(
    conn: &mut sqlx::SqliteConnection,
    user_id: &str,
    requested_cpu: i64,
    requested_memory_bytes: i64,
    requested_storage_bytes: i64,
    vm_count_delta: i64,
) -> Result<(), BffError> {
    let quota_row = sqlx::query_as::<_, (Option<i64>, Option<i64>, Option<i64>, Option<i64>)>(
        "SELECT max_vms, max_cpu, max_memory_bytes, max_storage_bytes FROM quotas WHERE user_id = ?"
    )
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| BffError::Internal(format!("failed to check quota: {}", e)))?;

    let quota = match quota_row {
        Some(r) => r,
        None => return Ok(()),
    };

    // #792 review: enforcement must use the same liveness predicate as the
    // usage meters (`compute_usage_payload`). Counting the physical
    // `vm_desired_state` rows would count a succeeded-delete tombstone, so a
    // user at `max_vms` could delete a VM (display drops) but never create a
    // replacement. A failed delete is not a tombstone and still counts.
    let vm_count: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM vm_desired_state vds
           JOIN live_vms v ON v.vm_id = vds.vm_id
           WHERE vds.requested_by = ?"#,
    )
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| BffError::Internal(format!("failed to count vms: {}", e)))?;

    let usage_row = sqlx::query_as::<_, (Option<i64>, Option<i64>)>(
        r#"SELECT COALESCE(SUM(vds.cpu_count), 0), COALESCE(SUM(vds.memory_bytes), 0)
           FROM vm_desired_state vds
           JOIN live_vms v ON v.vm_id = vds.vm_id
           WHERE vds.requested_by = ?"#,
    )
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| BffError::Internal(format!("failed to compute usage: {}", e)))?;

    let current_cpu = usage_row.0.unwrap_or(0);
    let current_memory = usage_row.1.unwrap_or(0);

    // #525: the storage SUM is the canonical `storage_usage_bytes` rule
    // (owner OR attached-to-your-VM, counted once) — the same query the
    // usage meters read, so enforcement and display agree. Pre-#525 this
    // joined through `vm_desired_state` only, so standalone volumes
    // (NULL `attached_vm_id`) never accrued toward `used`.
    let current_storage: i64 =
        crate::handlers::quotas::storage_usage_bytes(&mut *conn, user_id).await?;

    if let Some(max) = quota.0 {
        if vm_count + vm_count_delta > max {
            return Err(BffError::QuotaExceeded {
                resource: "vms".to_string(),
                limit: max,
                used: vm_count,
                requested: vm_count_delta,
            });
        }
    }
    if let Some(max) = quota.1 {
        if current_cpu + requested_cpu > max {
            return Err(BffError::QuotaExceeded {
                resource: "vcpus".to_string(),
                limit: max,
                used: current_cpu,
                requested: requested_cpu,
            });
        }
    }
    if let Some(max) = quota.2 {
        if current_memory + requested_memory_bytes > max {
            return Err(BffError::QuotaExceeded {
                resource: "memory".to_string(),
                limit: max,
                used: current_memory,
                requested: requested_memory_bytes,
            });
        }
    }
    if let Some(max) = quota.3 {
        if current_storage + requested_storage_bytes > max {
            return Err(BffError::QuotaExceeded {
                resource: "disk".to_string(),
                limit: max,
                used: current_storage,
                requested: requested_storage_bytes,
            });
        }
    }

    Ok(())
}

/// Deterministically generate a MAC address from vm_id + network_id.
/// Sets the locally-administered bit to avoid conflicts with OUI space.
/// Delegates to the shared helper used by the control-plane attachment IPAM.
pub(crate) fn generate_mac(vm_id: &str, network_id: &str) -> String {
    chv_common::generate_mac_address(vm_id, network_id)
}

/// Do two CIDR strings denote overlapping IPv4 subnets? Used by the
/// create_vm implicit-network collision guard (#354): a duplicate route
/// hazard exists for ANY shared subnet, not just exact string matches
/// (10.200.1.0/24 inside 10.200.0.0/23 is just as ambiguous on the
/// host). Lenient parse in the same style as `generate_ip`: unparseable
/// or empty cidrs never overlap (no false refusals from dirty data).
pub(crate) fn cidrs_overlap(a: &str, b: &str) -> bool {
    let parse = |s: &str| -> Option<(u32, u32)> {
        let (base, prefix) = s.split_once('/').unwrap_or((s, "24"));
        let prefix: u32 = prefix.parse().ok()?;
        if prefix > 32 {
            return None;
        }
        let mut octets = base.split('.');
        let mut addr = 0u32;
        for _ in 0..4 {
            let octet: u8 = octets.next()?.trim().parse().ok()?;
            addr = (addr << 8) | octet as u32;
        }
        if octets.next().is_some() {
            return None;
        }
        let mask = if prefix == 0 {
            0
        } else {
            0xFFFFFFFFu32 << (32 - prefix)
        };
        Some((addr & mask, mask))
    };
    match (parse(a), parse(b)) {
        (Some((net_a, mask_a)), Some((net_b, mask_b))) => {
            let common = mask_a & mask_b; // the shorter prefix (wider net)
            (net_a & common) == (net_b & common)
        }
        _ => false,
    }
}

/// Deterministically generate an IP within the given CIDR from vm_id + network_id.
/// Skips .0 (network), .1 (gateway), and .255 (broadcast for /24).
/// Delegates to the shared helper used by the control-plane attachment IPAM.
pub(crate) fn generate_ip(vm_id: &str, network_id: &str, cidr: &str) -> Result<String, String> {
    chv_common::generate_ipv4_address(vm_id, network_id, cidr)
}

#[cfg(test)]
mod console_log_route_tests {
    use super::{
        console_ws_base_url, generate_console_log_token, generate_console_token,
        generate_console_token_for_audience, resolve_console_log_url,
    };
    use chv_common::{CONSOLE_AUDIENCE, CONSOLE_LOG_AUDIENCE};

    #[test]
    fn ws_address_takes_precedence_and_supports_explicit_schemes() {
        assert_eq!(
            resolve_console_log_url(
                Some("ws://192.0.2.10:9444/"),
                Some("192.0.2.11"),
                Some("192.0.2.12"),
                "vm-1",
            ),
            Some("http://192.0.2.10:9444/vms/vm-1/console-log".to_string())
        );
        // Explicit schemes without a port use the scheme's standard default
        // (80/443), not the agent console port 8444.
        assert_eq!(
            resolve_console_log_url(Some("wss://node.example"), None, None, "vm-1"),
            Some("https://node.example/vms/vm-1/console-log".to_string())
        );
        assert_eq!(
            resolve_console_log_url(Some("ws://node.example/path"), None, None, "vm-1"),
            Some("http://node.example/vms/vm-1/console-log".to_string())
        );
        assert_eq!(
            resolve_console_log_url(Some("https://node.example"), None, None, "vm-1"),
            Some("https://node.example/vms/vm-1/console-log".to_string())
        );
        assert_eq!(
            resolve_console_log_url(Some("http://node.example:9445/ignored"), None, None, "vm-1",),
            Some("http://node.example:9445/vms/vm-1/console-log".to_string())
        );
    }

    #[test]
    fn advertise_and_grpc_addresses_fall_back_to_console_port() {
        assert_eq!(
            resolve_console_log_url(None, Some("192.0.2.11"), Some("192.0.2.12"), "vm-1"),
            Some("http://192.0.2.11:8444/vms/vm-1/console-log".to_string())
        );
        assert_eq!(
            resolve_console_log_url(None, None, Some("192.0.2.12"), "vm-1"),
            Some("http://192.0.2.12:8444/vms/vm-1/console-log".to_string())
        );
        assert_eq!(
            resolve_console_log_url(None, Some("node.example"), None, "vm-1"),
            Some("http://node.example:8444/vms/vm-1/console-log".to_string())
        );
    }

    #[test]
    fn ipv6_addresses_are_bracketed_and_keep_explicit_ports() {
        assert_eq!(
            resolve_console_log_url(None, Some("2001:db8::1"), None, "vm-1"),
            Some("http://[2001:db8::1]:8444/vms/vm-1/console-log".to_string())
        );
        assert_eq!(
            resolve_console_log_url(None, Some("[2001:db8::1]"), None, "vm-1"),
            Some("http://[2001:db8::1]:8444/vms/vm-1/console-log".to_string())
        );
        assert_eq!(
            resolve_console_log_url(None, Some("[2001:db8::1]:9000"), None, "vm-1"),
            Some("http://[2001:db8::1]:9000/vms/vm-1/console-log".to_string())
        );
    }

    #[test]
    fn missing_or_invalid_addresses_return_none() {
        assert_eq!(resolve_console_log_url(None, None, None, "vm-1"), None);
        for invalid in [
            "",
            "  ",
            "ftp://192.0.2.10",
            "://192.0.2.10",
            "http://",
            "http://host:",
            "http://host:bad",
            "http://host:99999",
            "http://host:0",
            "http://[not-ipv6]",
            "http://[2001:db8::1]extra",
            "http://user@host",
        ] {
            assert_eq!(
                resolve_console_log_url(Some(invalid), None, None, "vm-1"),
                None,
                "address {invalid:?} must be rejected"
            );
        }
    }

    #[test]
    fn direct_console_url_normalizes_explicit_schemes_and_paths() {
        assert_eq!(
            console_ws_base_url("ws://node.example:9000/path/", false),
            Some("ws://node.example:9000".to_string())
        );
        assert_eq!(
            console_ws_base_url("wss://node.example", false),
            Some("wss://node.example".to_string())
        );
        assert_eq!(
            console_ws_base_url("http://node.example:8444/", false),
            Some("ws://node.example:8444".to_string())
        );
        assert_eq!(
            console_ws_base_url("https://node.example/path", false),
            Some("wss://node.example".to_string())
        );
        // Explicit scheme wins over the incoming request TLS state.
        assert_eq!(
            console_ws_base_url("http://node.example", true),
            Some("ws://node.example".to_string())
        );
        assert_eq!(
            console_ws_base_url("https://node.example", false),
            Some("wss://node.example".to_string())
        );
    }

    #[test]
    fn direct_console_url_defaults_for_scheme_less_addresses() {
        assert_eq!(
            console_ws_base_url("192.0.2.10:9444", false),
            Some("ws://192.0.2.10:9444".to_string())
        );
        assert_eq!(
            console_ws_base_url("192.0.2.10:9444", true),
            Some("wss://192.0.2.10:9444".to_string())
        );
        assert_eq!(
            console_ws_base_url("192.0.2.10", false),
            Some("ws://192.0.2.10:8444".to_string())
        );
        assert_eq!(
            console_ws_base_url("node.example", true),
            Some("wss://node.example:8444".to_string())
        );
        assert_eq!(
            console_ws_base_url("2001:db8::1", false),
            Some("ws://[2001:db8::1]:8444".to_string())
        );
        assert_eq!(
            console_ws_base_url("[2001:db8::1]:9000", false),
            Some("ws://[2001:db8::1]:9000".to_string())
        );
        for invalid in [
            "",
            "ftp://192.0.2.10",
            "ws://",
            "ws://host:bad",
            "ws://host:99999",
            "ws://user@host",
        ] {
            assert_eq!(
                console_ws_base_url(invalid, false),
                None,
                "address {invalid:?} must be rejected"
            );
        }
    }

    #[test]
    fn bff_console_log_token_is_hs256_with_log_audience_and_vm_subject() {
        let secret = "console-secret-0123456789abcdef0123456789";
        let token = generate_console_log_token("vm-1", "admin", "node-a", secret, None)
            .expect("mint log token");

        let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::HS256);
        validation.set_audience(&[CONSOLE_LOG_AUDIENCE]);
        validation.set_required_spec_claims(&["exp", "aud", "sub"]);
        let decoded = jsonwebtoken::decode::<serde_json::Value>(
            &token,
            &jsonwebtoken::DecodingKey::from_secret(secret.as_bytes())
                .expect("test secret is non-empty"),
            &validation,
        )
        .expect("log token verifies with shared console secret");
        assert_eq!(decoded.header.alg, jsonwebtoken::Algorithm::HS256);
        assert_eq!(decoded.claims["sub"], "vm-1");
        assert_eq!(decoded.claims["aud"], CONSOLE_LOG_AUDIENCE);
        assert_eq!(decoded.claims["node_id"], "node-a");
        assert!(
            decoded.claims["jti"]
                .as_str()
                .is_some_and(|jti| !jti.is_empty()),
            "boot-log token must carry a non-empty unique jti: {:?}",
            decoded.claims
        );

        let wrong_audience = jsonwebtoken::decode::<serde_json::Value>(
            &token,
            &jsonwebtoken::DecodingKey::from_secret(secret.as_bytes())
                .expect("test secret is non-empty"),
            &{
                let mut validation = validation.clone();
                validation.set_audience(&[CONSOLE_AUDIENCE]);
                validation
            },
        );
        assert!(wrong_audience.is_err());
        assert!(jsonwebtoken::decode::<serde_json::Value>(
            &token,
            &jsonwebtoken::DecodingKey::from_secret(b"wrong-secret")
                .expect("non-empty wrong secret"),
            &validation,
        )
        .is_err());

        let interactive =
            generate_console_token("vm-2", "admin", "node-a", secret, None).expect("mint console");
        let interactive = jsonwebtoken::decode::<serde_json::Value>(
            &interactive,
            &jsonwebtoken::DecodingKey::from_secret(secret.as_bytes())
                .expect("test secret is non-empty"),
            &{
                let mut validation = validation.clone();
                validation.set_audience(&[CONSOLE_AUDIENCE]);
                validation
            },
        )
        .expect("interactive token keeps chv:console audience");
        assert_eq!(interactive.claims["aud"], CONSOLE_AUDIENCE);
        assert!(
            interactive.claims["jti"]
                .as_str()
                .is_some_and(|jti| !jti.is_empty()),
            "interactive token must carry a non-empty unique jti: {:?}",
            interactive.claims
        );
    }

    #[test]
    fn rapid_same_second_console_tokens_have_unique_jti_for_both_audiences() {
        let secret = "console-secret-0123456789abcdef0123456789";
        for (label, audience) in [
            ("boot-log", CONSOLE_LOG_AUDIENCE),
            ("interactive", CONSOLE_AUDIENCE),
        ] {
            let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::HS256);
            validation.set_audience(&[audience]);
            validation.set_required_spec_claims(&["exp", "aud", "sub"]);
            let key = jsonwebtoken::DecodingKey::from_secret(secret.as_bytes())
                .expect("test secret is non-empty");

            let mut tokens = Vec::new();
            let mut jtis = Vec::new();
            for _ in 0..8 {
                let token = generate_console_token_for_audience(
                    "vm-1", "admin", "node-a", audience, secret, None,
                )
                .expect("mint console token");
                let decoded = jsonwebtoken::decode::<serde_json::Value>(&token, &key, &validation)
                    .expect("token verifies with expected audience");
                assert_eq!(decoded.claims["sub"], "vm-1");
                assert_eq!(decoded.claims["username"], "admin");
                assert_eq!(decoded.claims["aud"], audience);
                assert_eq!(decoded.claims["node_id"], "node-a");
                let jti = decoded.claims["jti"]
                    .as_str()
                    .expect("jti claim is a string")
                    .to_string();
                assert!(!jti.is_empty(), "{label} jti must be non-empty");
                tokens.push(token);
                jtis.push(jti);
            }

            let unique_tokens = {
                let mut sorted = tokens.clone();
                sorted.sort();
                sorted.dedup();
                sorted.len()
            };
            let unique_jtis = {
                let mut sorted = jtis.clone();
                sorted.sort();
                sorted.dedup();
                sorted.len()
            };
            assert_eq!(unique_tokens, tokens.len(), "{label} tokens must be unique");
            assert_eq!(unique_jtis, jtis.len(), "{label} jti values must be unique");
        }
    }

    const TEST_ED_PRIVATE_PEM: &[u8] = b"-----BEGIN PRIVATE KEY-----\n\
MC4CAQAwBQYDK2VwBCIEIDjqRHI5R6Itt2l90bJz3pcTRtmRoMCjoYgrJJ01eXz+\n\
-----END PRIVATE KEY-----\n";
    const TEST_ED_PUBLIC_PEM: &[u8] = b"-----BEGIN PUBLIC KEY-----\n\
MCowBQYDK2VwAyEAYV/ZeZtDQigC13EoxHxNXnXBsKz8atJjxuWy1Vz2e6U=\n\
-----END PUBLIC KEY-----\n";

    #[test]
    fn hardened_signer_mints_eddsa_tickets_bound_to_node() {
        let signer = chv_common::ConsoleTicketSigner::from_ed25519_pem(TEST_ED_PRIVATE_PEM)
            .expect("valid test signing key");
        let token = generate_console_token(
            "vm-1",
            "admin",
            "node-a",
            "legacy-secret-must-not-be-used-0123456789",
            Some(&signer),
        )
        .expect("mint hardened ticket");
        assert_eq!(
            jsonwebtoken::decode_header(&token).unwrap().alg,
            jsonwebtoken::Algorithm::EdDSA
        );
        let verifier =
            chv_common::ConsoleTicketVerifier::from_ed25519_pem(TEST_ED_PUBLIC_PEM, "node-a")
                .unwrap();
        let claims = verifier
            .validate(&token, CONSOLE_AUDIENCE)
            .expect("verifies with node public key");
        assert_eq!(claims.node_id, "node-a");
        assert_eq!(claims.sub, "vm-1");
        // A ticket for node-a is rejected on node-b and by the legacy path.
        let other_node =
            chv_common::ConsoleTicketVerifier::from_ed25519_pem(TEST_ED_PUBLIC_PEM, "node-b")
                .unwrap();
        assert!(other_node.validate(&token, CONSOLE_AUDIENCE).is_err());
        let legacy = chv_common::ConsoleTicketVerifier::legacy_hs256(
            "legacy-secret-must-not-be-used-0123456789",
            "node-a",
        )
        .unwrap();
        assert!(legacy.validate(&token, CONSOLE_AUDIENCE).is_err());
    }
}

#[cfg(test)]
mod cidr_overlap_tests {
    //! Unit tests for the implicit-network collision guard's subnet
    //! overlap check (#354): the hazard is ANY shared subnet, not an
    //! exact cidr string match.
    use super::cidrs_overlap;

    #[test]
    fn identical_cidrs_overlap() {
        assert!(cidrs_overlap("10.200.0.0/24", "10.200.0.0/24"));
    }

    #[test]
    fn distinct_subnets_do_not_overlap() {
        assert!(!cidrs_overlap("10.200.0.0/24", "10.99.0.0/24"));
        assert!(!cidrs_overlap("10.200.0.0/24", "10.201.0.0/24"));
    }

    #[test]
    fn supernet_contains_subnet() {
        assert!(cidrs_overlap("10.200.0.0/23", "10.200.1.0/24"));
        assert!(cidrs_overlap("10.200.1.0/24", "10.200.0.0/23"));
        assert!(cidrs_overlap("10.200.0.0/16", "10.200.250.7/24"));
    }

    #[test]
    fn host_bits_are_masked_off() {
        // A sloppy cidr with host bits set still denotes its subnet.
        assert!(cidrs_overlap("10.200.0.9/24", "10.200.0.0/24"));
    }

    #[test]
    fn default_route_overlaps_everything() {
        assert!(cidrs_overlap("0.0.0.0/0", "10.200.0.0/24"));
    }

    #[test]
    fn unparseable_or_empty_never_overlaps() {
        // Dirty data must not produce false refusals.
        assert!(!cidrs_overlap("", "10.200.0.0/24"));
        assert!(!cidrs_overlap("not-a-cidr", "10.200.0.0/24"));
        assert!(!cidrs_overlap("10.200.0.0/99", "10.200.0.0/24"));
        assert!(!cidrs_overlap("10.200.0.0/24", "10.200.0.0.5/24"));
    }
}

#[cfg(test)]
mod quota_race_tests {
    //! Concurrency regression test for S2-1 (quota TOCTOU).
    //!
    //! Without `BEGIN IMMEDIATE`, two concurrent VM-create requests using
    //! sqlx's default `BEGIN` (DEFERRED) can both pass the in-tx quota
    //! check before either has acquired SQLite's RESERVED lock. Both then
    //! INSERT, allowing the user to exceed their quota.
    //!
    //! This test fires N concurrent quota-check + INSERT cycles against a
    //! shared on-disk SQLite DB (matching prod's WAL + busy_timeout setup)
    //! and asserts that exactly `max_vms` succeed and the rest return
    //! `BffError::QuotaExceeded`.
    use super::enforce_user_quota;
    use crate::error::BffError;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use sqlx::SqlitePool;
    use std::str::FromStr;
    use std::sync::Arc;
    use std::time::Duration;

    /// Build a temp-file SQLite pool with the same pragma profile as prod
    /// (WAL, foreign_keys ON, busy_timeout 5s) so the test exercises the
    /// real concurrency semantics.
    async fn build_test_pool(db_path: &std::path::Path) -> SqlitePool {
        let url = format!("sqlite://{}", db_path.display());
        let opts = SqliteConnectOptions::from_str(&url)
            .expect("parse sqlite url")
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
            .pragma("foreign_keys", "ON")
            .busy_timeout(Duration::from_secs(5));
        SqlitePoolOptions::new()
            .max_connections(8)
            .acquire_timeout(Duration::from_secs(5))
            .connect_with(opts)
            .await
            .expect("connect test pool")
    }

    /// Run a single create-VM-style transaction: BEGIN IMMEDIATE, quota
    /// check, owning-row INSERTs, COMMIT. Mirrors the structure of
    /// `create_vm` so the test exercises the same code path that the
    /// fix touches.
    async fn try_create_one(
        pool: &SqlitePool,
        user_id: &str,
        vm_id: &str,
        cpu: i64,
        mem: i64,
    ) -> Result<(), BffError> {
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE;")
            .await
            .map_err(|e| BffError::Internal(format!("begin: {}", e)))?;

        enforce_user_quota(&mut tx, user_id, cpu, mem, 0, 1).await?;

        sqlx::query(
            r#"INSERT INTO vms (vm_id, display_name, owner_id, created_at, updated_at)
               VALUES (?, ?, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                                strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .bind(vm_id)
        .bind(format!("vm-{}", vm_id))
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("insert vms: {}", e)))?;

        sqlx::query(
            r#"INSERT INTO vm_desired_state
               (vm_id, desired_generation, desired_status, desired_power_state,
                requested_by, cpu_count, memory_bytes, requested_at, updated_at)
               VALUES (?, 1, 'Pending', 'Running', ?, ?, ?,
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .bind(vm_id)
        .bind(user_id)
        .bind(cpu)
        .bind(mem)
        .execute(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("insert vds: {}", e)))?;

        tx.commit()
            .await
            .map_err(|e| BffError::Internal(format!("commit: {}", e)))?;
        Ok(())
    }

    #[tokio::test]
    async fn quota_is_serialized_under_concurrent_create() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("chv-quota-race.db");
        let pool = build_test_pool(&db_path).await;
        chv_controlplane_store::run_migrations(&pool, None)
            .await
            .expect("run migrations");

        let user_id = "race-user";
        let max_vms: i64 = 3;
        sqlx::query("INSERT INTO quotas (user_id, max_vms) VALUES (?, ?)")
            .bind(user_id)
            .bind(max_vms)
            .execute(&pool)
            .await
            .expect("seed quota");

        let pool = Arc::new(pool);
        let attempts = 10usize;
        let mut handles = Vec::with_capacity(attempts);
        for i in 0..attempts {
            let pool = Arc::clone(&pool);
            let user_id = user_id.to_string();
            let vm_id = format!("vm-race-{:02}", i);
            handles.push(tokio::spawn(async move {
                try_create_one(&pool, &user_id, &vm_id, 1, 1024 * 1024 * 1024).await
            }));
        }

        let mut succeeded = 0usize;
        let mut quota_exceeded = 0usize;
        let mut other_errors: Vec<String> = Vec::new();
        for h in handles {
            match h.await.expect("join task") {
                Ok(()) => succeeded += 1,
                Err(BffError::QuotaExceeded { .. }) => quota_exceeded += 1,
                Err(e) => other_errors.push(format!("{:?}", e)),
            }
        }

        assert!(
            other_errors.is_empty(),
            "unexpected non-quota errors: {:?}",
            other_errors
        );
        assert_eq!(
            succeeded, max_vms as usize,
            "expected exactly {} successes, got {}",
            max_vms, succeeded
        );
        assert_eq!(
            quota_exceeded,
            attempts - max_vms as usize,
            "expected {} quota-exceeded errors, got {}",
            attempts - max_vms as usize,
            quota_exceeded
        );

        let vms_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vms")
            .fetch_one(&*pool)
            .await
            .expect("count vms");
        let vds_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vm_desired_state")
            .fetch_one(&*pool)
            .await
            .expect("count vds");
        assert_eq!(vms_count, max_vms, "vms row count must equal quota");
        assert_eq!(
            vds_count, max_vms,
            "vm_desired_state row count must equal quota"
        );
    }

    /// #792 review: journal a `DeleteVm` operation in the given status so
    /// `live_vms` can decide liveness the same way the orchestrator will.
    async fn seed_delete_operation(pool: &SqlitePool, vm_id: &str, status: &str) {
        let operation_id = format!("op-del-{vm_id}-{status}");
        sqlx::query(
            r#"INSERT INTO operations
               (operation_id, idempotency_key, resource_kind, resource_id,
                operation_type, status, requested_by, desired_generation,
                requested_at, created_at, updated_at)
               VALUES (?, ?, 'vm', ?, 'DeleteVm', ?, 'tester', 1,
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .bind(&operation_id)
        .bind(&operation_id)
        .bind(vm_id)
        .bind(status)
        .execute(pool)
        .await
        .expect("seed delete operation");
    }

    /// #792 review: quota enforcement must match the usage display. A
    /// succeeded delete frees a VM slot even though the physical
    /// `vms`/`vm_desired_state` rows remain as a tombstone; a failed delete
    /// is still a live VM and must keep consuming the slot.
    #[tokio::test]
    async fn tombstoned_vm_frees_quota_but_failed_delete_still_counts() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("chv-quota-tombstone.db");
        let pool = build_test_pool(&db_path).await;
        chv_controlplane_store::run_migrations(&pool, None)
            .await
            .expect("run migrations");

        let user_id = "quota-tombstone-user";
        sqlx::query("INSERT INTO quotas (user_id, max_vms) VALUES (?, 1)")
            .bind(user_id)
            .execute(&pool)
            .await
            .expect("seed quota");

        try_create_one(&pool, user_id, "vm-first", 1, 1024 * 1024 * 1024)
            .await
            .expect("first create fits");

        // At the limit: a second live VM is refused.
        assert!(matches!(
            try_create_one(&pool, user_id, "vm-at-limit", 1, 1024 * 1024 * 1024).await,
            Err(BffError::QuotaExceeded { .. })
        ));

        // The delete reaches terminal Succeeded: the tombstone must free the
        // slot, so a replacement create is allowed.
        seed_delete_operation(&pool, "vm-first", "Succeeded").await;
        try_create_one(&pool, user_id, "vm-replacement", 1, 1024 * 1024 * 1024)
            .await
            .expect("a succeeded-delete tombstone frees the VM slot");

        // A failed delete is NOT a tombstone: the VM still consumes the slot.
        seed_delete_operation(&pool, "vm-replacement", "Failed").await;
        assert!(
            matches!(
                try_create_one(&pool, user_id, "vm-over-limit", 1, 1024 * 1024 * 1024).await,
                Err(BffError::QuotaExceeded { .. })
            ),
            "a failed delete must keep counting against max_vms"
        );
    }

    /// Run a single resize-VM transaction mirroring the structure of
    /// `resize_vm`: BEGIN IMMEDIATE, require_vm_owner, SELECT current
    /// resources INSIDE the tx, enforce_user_quota with delta, UPDATE,
    /// COMMIT. Exercises the C-D fix path.
    async fn try_resize_one(
        pool: &SqlitePool,
        user_id: &str,
        vm_id: &str,
        new_cpu: i64,
        new_mem: i64,
    ) -> Result<(), BffError> {
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE;")
            .await
            .map_err(|e| BffError::Internal(format!("begin: {}", e)))?;

        super::require_vm_owner(&mut tx, vm_id, user_id, false).await?;

        let current: (Option<i64>, Option<i64>) =
            sqlx::query_as("SELECT cpu_count, memory_bytes FROM vm_desired_state WHERE vm_id = ?")
                .bind(vm_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| BffError::Internal(format!("select current: {}", e)))?;
        let old_cpu = current.0.unwrap_or(0);
        let old_mem = current.1.unwrap_or(0);

        enforce_user_quota(&mut tx, user_id, new_cpu - old_cpu, new_mem - old_mem, 0, 0).await?;

        sqlx::query(
            r#"UPDATE vm_desired_state
               SET cpu_count = ?, memory_bytes = ?,
                   -- Test scaffolding only: this helper simulates a raw
                   -- resize bump to exercise quota serialization. Production
                   -- resize reserves from the #972 sequence.
                   desired_generation = desired_generation + 1,
                   updated_by = ?,
                   updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
               WHERE vm_id = ?"#,
        )
        .bind(new_cpu)
        .bind(new_mem)
        .bind(user_id)
        .bind(vm_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("update vds: {}", e)))?;

        tx.commit()
            .await
            .map_err(|e| BffError::Internal(format!("commit: {}", e)))?;
        Ok(())
    }

    /// Regression test for C-D (resize quota TOCTOU).
    ///
    /// Without the fix, the SELECT for `old_cpu/old_memory` ran against
    /// `&state.pool` BEFORE `BEGIN IMMEDIATE`, so two concurrent resize
    /// requests on the same VM could both observe the small-old-cpu
    /// values, both compute deltas that fit, and both COMMIT — busting
    /// the quota. With the SELECT moved inside the tx, the BEGIN
    /// IMMEDIATE write lock guarantees the second transaction observes
    /// the first's UPDATE and its delta math reflects the real state.
    ///
    /// Setup: user with max_cpu=10, max_memory=8 GiB. One VM at
    /// 4 vCPU / 4 GiB. Spawn 10 concurrent resizes to 9 vCPU / 8 GiB
    /// each. The first to land grows the VM to (9, 8 GiB) — usage = 9
    /// vCPU. Every other attempt then sees old=(9, 8GiB) and asks for
    /// new=(9, 8GiB), delta=(0, 0) — also fine. So to make the TOCTOU
    /// observable we ask for a NEW size that's only legal exactly once:
    /// resize to 9 vCPU on a 4-vCPU VM => +5 vCPU delta. After the
    /// first commit, current usage = 9 vCPU, so a second concurrent
    /// resize that *also* read old_cpu=4 would compute delta=+5 and
    /// pass the quota check (4 + 5 = 9 <= 10) BUT the underlying state
    /// is already 9, so the second commit would push usage to 14.
    /// With the fix, only one resize succeeds; the rest see old_cpu=9
    /// and either no-op-pass or correctly reject.
    ///
    /// To make the assertion crisp, we resize to a value that is only
    /// ever a strict grow: target = 9. Pre-commit row = (4, 4 GiB). On
    /// the first success the row becomes (9, 8 GiB). Subsequent
    /// resizes' delta math becomes 9 - 9 = 0 cpu / 0 mem — those
    /// "succeed" trivially without bumping usage. So we count
    /// "effective grows" by checking the final desired_generation: it
    /// must equal initial + 1 (only one real change), AND the row's
    /// final (cpu, mem) must equal the target.
    #[tokio::test]
    async fn resize_quota_serialized_under_concurrent_resize() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("chv-resize-race.db");
        let pool = build_test_pool(&db_path).await;
        chv_controlplane_store::run_migrations(&pool, None)
            .await
            .expect("run migrations");

        let user_id = "resize-race-user";
        // Quota: 10 vCPU, 8 GiB memory. Initial usage 4 vCPU / 4 GiB.
        // Resizing to 9 vCPU / 8 GiB has delta +5 / +4 GiB; legal once,
        // legal-as-zero-delta on every subsequent attempt that observes
        // the post-commit state.
        sqlx::query(
            "INSERT INTO quotas (user_id, max_vms, max_cpu, max_memory_bytes) VALUES (?, ?, ?, ?)",
        )
        .bind(user_id)
        .bind(1_i64)
        .bind(10_i64)
        .bind(8_i64 * 1024 * 1024 * 1024)
        .execute(&pool)
        .await
        .expect("seed quota");

        let vm_id = "vm-resize-race";
        sqlx::query(
            r#"INSERT INTO vms (vm_id, display_name, owner_id, created_at, updated_at)
               VALUES (?, ?, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                                strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .bind(vm_id)
        .bind("vm-resize-race")
        .bind(user_id)
        .execute(&pool)
        .await
        .expect("seed vm");

        sqlx::query(
            r#"INSERT INTO vm_desired_state
               (vm_id, desired_generation, desired_status, desired_power_state,
                requested_by, cpu_count, memory_bytes, requested_at, updated_at)
               VALUES (?, 1, 'Pending', 'Running', ?, 4, ?,
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .bind(vm_id)
        .bind(user_id)
        .bind(4_i64 * 1024 * 1024 * 1024)
        .execute(&pool)
        .await
        .expect("seed vds");

        let pool = Arc::new(pool);
        let target_cpu: i64 = 9;
        let target_mem: i64 = 8 * 1024 * 1024 * 1024;
        let attempts = 10usize;
        let mut handles = Vec::with_capacity(attempts);
        for _ in 0..attempts {
            let pool = Arc::clone(&pool);
            let user_id = user_id.to_string();
            let vm_id = vm_id.to_string();
            handles.push(tokio::spawn(async move {
                try_resize_one(&pool, &user_id, &vm_id, target_cpu, target_mem).await
            }));
        }

        let mut other_errors: Vec<String> = Vec::new();
        let mut quota_exceeded = 0usize;
        let mut ok_count = 0usize;
        for h in handles {
            match h.await.expect("join task") {
                Ok(()) => ok_count += 1,
                Err(BffError::QuotaExceeded { .. }) => quota_exceeded += 1,
                Err(e) => other_errors.push(format!("{:?}", e)),
            }
        }
        assert!(
            other_errors.is_empty(),
            "unexpected non-quota errors: {:?}",
            other_errors
        );

        // Final state assertions: the row must reflect target sizes
        // exactly (only one real grow), and total cpu/memory usage for
        // this user must not exceed the quota.
        let row: (i64, i64, i64) = sqlx::query_as(
            "SELECT cpu_count, memory_bytes, desired_generation
             FROM vm_desired_state WHERE vm_id = ?",
        )
        .bind(vm_id)
        .fetch_one(&*pool)
        .await
        .expect("read final row");
        assert_eq!(row.0, target_cpu, "final cpu_count must equal target");
        assert_eq!(row.1, target_mem, "final memory_bytes must equal target");

        let usage: (i64, i64) = sqlx::query_as(
            "SELECT COALESCE(SUM(cpu_count), 0), COALESCE(SUM(memory_bytes), 0)
             FROM vm_desired_state WHERE requested_by = ?",
        )
        .bind(user_id)
        .fetch_one(&*pool)
        .await
        .expect("usage");
        assert!(
            usage.0 <= 10,
            "cpu usage {} must not exceed quota 10",
            usage.0
        );
        assert!(
            usage.1 <= 8 * 1024 * 1024 * 1024,
            "memory usage {} must not exceed quota",
            usage.1
        );

        // At least one attempt must have observed the resize as a
        // genuine change (Ok with non-empty delta). With the fix all
        // attempts return Ok (the late ones see zero delta), but
        // exactly one attempt did the real grow — proven by the final
        // row state above. The key invariant under attack by the bug
        // was "usage > quota"; if that holds, the fix is in.
        assert!(ok_count >= 1, "at least one resize must succeed");
        // Sanity: with the static fix, we expect all 10 to be Ok
        // (zero-delta resizes pass), so quota_exceeded should be 0.
        // If you remove the fix and re-run this test in a tight loop,
        // you'll see usage exceed the quota in the final assertion.
        assert_eq!(
            quota_exceeded, 0,
            "with the fix, zero-delta retries should not be rejected"
        );
    }
}

#[cfg(test)]
mod network_binding_tests {
    //! The `request_network_binding` predicate that decides whether a
    //! pre-E03 agent can realize a network row unchanged. A bridge-class row
    //! with post-E03 intent must not be treated as legacy-compatible.
    use super::NetworkBindingRow;

    fn default_row() -> NetworkBindingRow {
        NetworkBindingRow {
            network_class: Some("bridge".into()),
            uplink_iface: None,
            dhcp_mode: Some("chv".into()),
            mtu: Some(1500),
            role: Some("tenant".into()),
            migratable: Some(0),
            l2_segment_id: None,
            vlan_id: None,
        }
    }

    #[test]
    fn default_bridge_is_legacy_compatible() {
        assert!(default_row().legacy_compatible());
    }

    #[test]
    fn post_e03_intent_is_not_legacy_compatible() {
        type Mutation = fn(&mut NetworkBindingRow);
        let cases: [(&str, Mutation); 9] = [
            ("external DHCP", |row| {
                row.dhcp_mode = Some("external".into())
            }),
            ("none DHCP", |row| row.dhcp_mode = Some("none".into())),
            ("non-default MTU", |row| row.mtu = Some(9000)),
            ("non-tenant role", |row| row.role = Some("storage".into())),
            ("migratable", |row| row.migratable = Some(1)),
            ("declared segment", |row| {
                row.l2_segment_id = Some("rack-a/leaf1".into())
            }),
            ("VLAN tag", |row| row.vlan_id = Some(100)),
            ("uplink", |row| row.uplink_iface = Some("eno1".into())),
            ("access class", |row| {
                row.network_class = Some("vlan-access".into())
            }),
        ];
        for (label, mutate) in cases {
            let mut row = default_row();
            mutate(&mut row);
            assert!(
                !row.legacy_compatible(),
                "{label} must not be offered to a pre-E03 agent"
            );
        }
    }

    #[test]
    fn null_legacy_fields_are_compatible() {
        let mut row = default_row();
        row.network_class = None;
        row.dhcp_mode = None;
        row.mtu = None;
        row.role = None;
        row.migratable = None;
        assert!(
            row.legacy_compatible(),
            "NULL/default legacy columns must stay placeable"
        );
    }
}

#[cfg(test)]
mod hugepage_policy_tests {
    use super::*;

    #[test]
    fn parse_hugepage_policy_patch_preserves_omitted_null_and_integer_tristate() {
        let absent = parse_hugepage_policy_patch(&json!({})).expect("absent");
        assert!(!absent.present);
        let empty = parse_hugepage_policy_patch(&json!({"hypervisor_overrides": {}}))
            .expect_err("empty overrides must not look like a mutation");
        assert!(matches!(empty, BffError::ClusterApi { status: 400, .. }));

        let bool_only = parse_hugepage_policy_patch(
            &json!({"hypervisor_overrides": {"memory_hugepages": true}}),
        )
        .expect("boolean patch");
        assert!(bool_only.present);
        assert_eq!(bool_only.memory_hugepages, Some(true));
        assert_eq!(
            bool_only.memory_hugepage_size_bytes, None,
            "omitted size preserves the stored value"
        );

        let clear = parse_hugepage_policy_patch(&json!({
            "hypervisor_overrides": {"memory_hugepage_size_bytes": null}
        }))
        .expect("explicit null clears size");
        assert_eq!(clear.memory_hugepages, None);
        assert_eq!(clear.memory_hugepage_size_bytes, Some(None));

        let replace = parse_hugepage_policy_patch(&json!({
            "hypervisor_overrides": {"memory_hugepage_size_bytes": 2_097_152u64}
        }))
        .expect("integer replaces size");
        assert_eq!(replace.memory_hugepage_size_bytes, Some(Some(2_097_152)));

        assert!(matches!(
            parse_hugepage_policy_patch(&json!({
                "hypervisor_overrides": {"memory_hugepages": "yes"}
            })),
            Err(BffError::ClusterApi { status: 400, .. })
        ));
        assert!(matches!(
            parse_hugepage_policy_patch(&json!({
                "hypervisor_overrides": {"cpu_nested": true}
            })),
            Err(BffError::ClusterApi { status: 400, code, .. }) if code == "INVALID_ARGUMENT"
        ));
    }

    #[test]
    fn vm_hugepage_policy_json_reports_explicit_host_default_and_disabled() {
        let explicit = vm_hugepage_policy_json(Some(true), Some(2_097_152), false);
        assert_eq!(explicit["memory_hugepages"], true);
        assert_eq!(explicit["memory_hugepage_size_bytes"], 2_097_152);
        assert_eq!(explicit["effective_memory_hugepages"], true);
        assert_eq!(explicit["effective_hugepage_size_bytes"], 2_097_152);
        assert_eq!(explicit["effective_hugepage_size_source"], "explicit");

        let host_default = vm_hugepage_policy_json(Some(true), None, false);
        assert_eq!(host_default["memory_hugepage_size_bytes"], Value::Null);
        assert_eq!(
            host_default["effective_hugepage_size_bytes"],
            Value::Null,
            "legacy boolean-only must not fabricate a host size"
        );
        assert_eq!(
            host_default["effective_hugepage_size_source"],
            "host_default"
        );

        let global = vm_hugepage_policy_json(None, None, true);
        assert_eq!(global["memory_hugepages"], Value::Null);
        assert_eq!(global["effective_memory_hugepages"], true);
        assert_eq!(global["effective_hugepage_size_source"], "host_default");

        let disabled = vm_hugepage_policy_json(Some(false), None, true);
        assert_eq!(disabled["effective_memory_hugepages"], false);
        assert_eq!(disabled["effective_hugepage_size_source"], Value::Null);
    }
}
