use axum::{
    extract::{Path, State},
    response::Json,
};
use serde_json::{json, Value};

use crate::audit::{commit_adopted_mutation, AuditTicket};
use crate::router::AppState;
use crate::BffError;

/// Sanity ceilings for quota values (S2 overflow hardening): memory ≤ 1 TiB,
/// storage ≤ 64 TiB, both expressed in GB by the API.
const MAX_MEMORY_GB: i64 = 1024;
const MAX_STORAGE_GB: i64 = 64 * 1024;

/// Convert an optional GB value to bytes with 400 on out-of-range input.
/// `checked_mul` is defense in depth behind the bound: an overflowing value
/// used to wrap negative in release builds, bypassing quota comparisons.
/// `None` passes through so upserts can keep existing columns via COALESCE.
fn gb_to_bytes(gb: Option<i64>, max_gb: i64, field: &str) -> Result<Option<i64>, BffError> {
    match gb {
        Some(gb) if !(0..=max_gb).contains(&gb) => Err(BffError::BadRequest(format!(
            "{} must be between 0 and {} GB",
            field, max_gb
        ))),
        Some(gb) => gb
            .checked_mul(1024 * 1024 * 1024)
            .map(Some)
            .ok_or_else(|| BffError::BadRequest(format!("{} too large", field))),
        None => Ok(None),
    }
}

#[derive(sqlx::FromRow)]
struct QuotaRow {
    user_id: String,
    max_vms: Option<i64>,
    max_cpu: Option<i64>,
    max_memory_bytes: Option<i64>,
    max_storage_bytes: Option<i64>,
}

pub async fn list_quotas(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;

    let rows = sqlx::query_as::<_, QuotaRow>(
        "SELECT user_id, max_vms, max_cpu, max_memory_bytes, max_storage_bytes FROM quotas ORDER BY user_id"
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to list quotas: {}", e)))?;

    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "user_id": r.user_id,
                "max_vms": r.max_vms,
                "max_cpu": r.max_cpu,
                "max_memory_gb": r.max_memory_bytes.map(|b| b / (1024 * 1024 * 1024)),
                "max_storage_gb": r.max_storage_bytes.map(|b| b / (1024 * 1024 * 1024)),
            })
        })
        .collect();

    Ok(Json(json!({ "items": items })))
}

pub async fn get_quota(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    Path(user_id): Path<String>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;

    let row = sqlx::query_as::<_, QuotaRow>(
        "SELECT user_id, max_vms, max_cpu, max_memory_bytes, max_storage_bytes FROM quotas WHERE user_id = ?"
    )
    .bind(&user_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to get quota: {}", e)))?;

    let row =
        row.ok_or_else(|| BffError::NotFound(format!("quota for user {} not found", user_id)))?;

    Ok(Json(json!({
        "user_id": row.user_id,
        "max_vms": row.max_vms,
        "max_cpu": row.max_cpu,
        "max_memory_gb": row.max_memory_bytes.map(|b| b / (1024 * 1024 * 1024)),
        "max_storage_gb": row.max_storage_bytes.map(|b| b / (1024 * 1024 * 1024)),
    })))
}

pub async fn get_my_quota(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
) -> Result<Json<Value>, BffError> {
    let user_id = &claims.sub;

    let row = sqlx::query_as::<_, QuotaRow>(
        "SELECT user_id, max_vms, max_cpu, max_memory_bytes, max_storage_bytes FROM quotas WHERE user_id = ?"
    )
    .bind(user_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to get quota: {}", e)))?;

    let quota = match row {
        Some(r) => json!({
            "user_id": r.user_id,
            "max_vms": r.max_vms,
            "max_cpu": r.max_cpu,
            "max_memory_gb": r.max_memory_bytes.map(|b| b / (1024 * 1024 * 1024)),
            "max_storage_gb": r.max_storage_bytes.map(|b| b / (1024 * 1024 * 1024)),
        }),
        None => json!({
            "user_id": user_id,
            "max_vms": null,
            "max_cpu": null,
            "max_memory_gb": null,
            "max_storage_gb": null,
        }),
    };

    Ok(Json(quota))
}

pub async fn create_quota(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;

    let user_id = payload
        .get("user_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing user_id".into()))?;

    let max_vms = payload.get("max_vms").and_then(|v| v.as_i64());
    let max_cpu = payload.get("max_cpu").and_then(|v| v.as_i64());
    let max_memory_bytes = gb_to_bytes(
        payload.get("max_memory_gb").and_then(|v| v.as_i64()),
        MAX_MEMORY_GB,
        "max_memory_gb",
    )?;
    let max_storage_bytes = gb_to_bytes(
        payload.get("max_storage_gb").and_then(|v| v.as_i64()),
        MAX_STORAGE_GB,
        "max_storage_gb",
    )?;

    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin transaction: {}", e)))?;
    sqlx::query(
        r#"
        INSERT INTO quotas (user_id, max_vms, max_cpu, max_memory_bytes, max_storage_bytes, updated_at)
        VALUES (?, ?, ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'))
        ON CONFLICT (user_id) DO UPDATE SET
            max_vms = excluded.max_vms,
            max_cpu = excluded.max_cpu,
            max_memory_bytes = excluded.max_memory_bytes,
            max_storage_bytes = excluded.max_storage_bytes,
            updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
        "#,
    )
    .bind(user_id)
    .bind(max_vms)
    .bind(max_cpu)
    .bind(max_memory_bytes)
    .bind(max_storage_bytes)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to create quota: {}", e)))?;
    ticket.set_resource(Some("quota"), Some(user_id));
    commit_adopted_mutation(tx, ticket.as_ref()).await?;
    state.cache.invalidate("overview").await;

    Ok(Json(json!({
        "user_id": user_id,
        "max_vms": max_vms,
        "max_cpu": max_cpu,
        "max_memory_gb": max_memory_bytes.map(|b| b / (1024 * 1024 * 1024)),
        "max_storage_gb": max_storage_bytes.map(|b| b / (1024 * 1024 * 1024)),
    })))
}

pub async fn update_quota(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    Path(user_id): Path<String>,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;

    let max_vms = payload.get("max_vms").and_then(|v| v.as_i64());
    let max_cpu = payload.get("max_cpu").and_then(|v| v.as_i64());
    let max_memory_bytes = gb_to_bytes(
        payload.get("max_memory_gb").and_then(|v| v.as_i64()),
        MAX_MEMORY_GB,
        "max_memory_gb",
    )?;
    let max_storage_bytes = gb_to_bytes(
        payload.get("max_storage_gb").and_then(|v| v.as_i64()),
        MAX_STORAGE_GB,
        "max_storage_gb",
    )?;

    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin transaction: {}", e)))?;
    let exists: bool = sqlx::query_scalar("SELECT COUNT(*) > 0 FROM quotas WHERE user_id = ?")
        .bind(&user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("db error: {}", e)))?;

    if !exists {
        return Err(BffError::NotFound(format!(
            "quota for user {} not found",
            user_id
        )));
    }

    sqlx::query(
        r#"
        UPDATE quotas SET
            max_vms = COALESCE(?, max_vms),
            max_cpu = COALESCE(?, max_cpu),
            max_memory_bytes = COALESCE(?, max_memory_bytes),
            max_storage_bytes = COALESCE(?, max_storage_bytes),
            updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
        WHERE user_id = ?
        "#,
    )
    .bind(max_vms)
    .bind(max_cpu)
    .bind(max_memory_bytes)
    .bind(max_storage_bytes)
    .bind(&user_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to update quota: {}", e)))?;
    ticket.set_resource(Some("quota"), Some(&user_id));
    commit_adopted_mutation(tx, ticket.as_ref()).await?;
    state.cache.invalidate("overview").await;

    Ok(Json(json!({
        "user_id": user_id,
        "max_vms": max_vms,
        "max_cpu": max_cpu,
        "max_memory_gb": max_memory_bytes.map(|b| b / (1024 * 1024 * 1024)),
        "max_storage_gb": max_storage_bytes.map(|b| b / (1024 * 1024 * 1024)),
    })))
}

pub async fn delete_quota(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    Path(user_id): Path<String>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;

    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin transaction: {}", e)))?;
    sqlx::query("DELETE FROM quotas WHERE user_id = ?")
        .bind(&user_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("failed to delete quota: {}", e)))?;
    ticket.set_resource(Some("quota"), Some(&user_id));
    commit_adopted_mutation(tx, ticket.as_ref()).await?;
    state.cache.invalidate("overview").await;

    Ok(Json(json!({
        "deleted": true,
        "user_id": user_id,
    })))
}

/// A user's aggregate storage usage in bytes — the canonical #525
/// "sum of `capacity_bytes`" that both the enforcement check
/// (`vms.rs::enforce_user_quota`) and the usage meters below read, so
/// display matches enforcement byte-for-byte.
///
/// Counting rule: a volume accrues toward user U's storage usage iff
///
///   * U owns it (`volumes.owner_id = U`), OR
///   * it is attached to a VM U requested (`attached_vm_id` →
///     `vm_desired_state.requested_by = U`);
///
///   * AND (#522 DP9) its volume desired state is not `'Deleting'` —
///     a tombstoned volume's capacity stops counting the moment the
///     delete is journaled, releasing the owner's AND the attacher's
///     accrual at once (they read this same query). This is the one
///     place the volume tombstone deliberately differs from the VM
///     tombstone, whose counts keep accruing: storage quota is the
///     scarce resource #525/#526 existed to make honest. The
///     predicate is LEFT-JOIN-safe (the `networks.rs` liveness
///     discipline): a volume with no `volume_desired_state` row still
///     accrues via ownership, matching the pre-#522 semantics for
///     orphan rows.
///
/// **No double-counting:** a volume matching both conditions counts
/// exactly once for U. The joins are 1:1 from `volumes`
/// (`volume_desired_state.volume_id` and `vm_desired_state.vm_id` are
/// both primary keys), so each volume yields at most one row and the OR
/// predicate cannot sum its capacity twice. **Schema invariant, load-
/// bearing:** this property rests entirely on those migration-layer
/// PKs (0001, preserved through the 0031 rewrite) — if either table
/// ever gains a second row per key (e.g. versioned desired state),
/// this query SILENTLY double-sums for an owner matching both
/// predicates. A change to either table's key structure must
/// re-derive this query (and the no-double-count test in
/// volume_quota_standalone.rs).
///
/// **Cross-user rule:** a volume owned by A attached to B's VM accrues
/// once to A (the owner — the user whose create consumed the capacity)
/// and once to B (the requester whose VM footprint carries it).
/// Ownership and attachment are independent quota claims; the pre-#525
/// query already charged attached volumes to the VM's requester
/// regardless of owner, and the fix adds ownership alongside it rather
/// than replacing it. A volume with no `owner_id` (pre-#386 legacy rows)
/// keeps accruing only via attachment, exactly as before.
///
/// Pre-#525 this shape joined through `vm_desired_state` only, so a
/// standalone volume (NULL `attached_vm_id`) never joined and never
/// accrued — the enforcement gap this helper exists to close (#525).
pub(crate) async fn storage_usage_bytes<'e, E>(executor: E, user_id: &str) -> Result<i64, BffError>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    sqlx::query_scalar(
        r#"SELECT COALESCE(SUM(v.capacity_bytes), 0)
           FROM volumes v
           LEFT JOIN volume_desired_state vd ON v.volume_id = vd.volume_id
           LEFT JOIN vm_desired_state vds ON vd.attached_vm_id = vds.vm_id
           WHERE (v.owner_id = ? OR vds.requested_by = ?)
             AND (vd.desired_status IS NULL OR vd.desired_status != 'Deleting')"#,
    )
    .bind(user_id)
    .bind(user_id)
    .fetch_one(executor)
    .await
    .map_err(|e| BffError::Internal(format!("failed to compute storage usage: {}", e)))
}

/// Compute the `{user_id, usage, quota}` JSON shape for a single user.
///
/// Shared by the two `get_*_usage` handlers below so the SQL paths stay in one
/// place. Returns the response body verbatim; HTTP authorization is the
/// caller's responsibility.
async fn compute_usage_payload(state: &AppState, user_id: &str) -> Result<Value, BffError> {
    // Count VMs owned by user
    let vm_count: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM live_vms v
           JOIN vm_desired_state vds ON v.vm_id = vds.vm_id
           WHERE vds.requested_by = ?"#,
    )
    .bind(user_id)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to count vms: {}", e)))?;

    // Sum CPU and memory for user's VMs. Storage is computed separately
    // via `storage_usage_bytes` (the #525 rule): the pre-#525 shape
    // LEFT-JOINed the volume tables into this query, which both missed
    // standalone volumes and multiplied the per-VM sums once per
    // attached volume (a two-volume VM double-counted its CPU).
    let usage_row = sqlx::query_as::<_, (Option<i64>, Option<i64>)>(
        r#"SELECT
             COALESCE(SUM(vds.cpu_count), 0),
             COALESCE(SUM(vds.memory_bytes), 0)
           FROM vm_desired_state vds
           JOIN live_vms v ON v.vm_id = vds.vm_id
           WHERE vds.requested_by = ?"#,
    )
    .bind(user_id)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to compute usage: {}", e)))?;

    let cpu_cores = usage_row.0.unwrap_or(0);
    let memory_bytes = usage_row.1.unwrap_or(0);
    let storage_bytes = storage_usage_bytes(&state.pool, user_id).await?;

    // Fetch quota
    let quota_row = sqlx::query_as::<_, QuotaRow>(
        "SELECT user_id, max_vms, max_cpu, max_memory_bytes, max_storage_bytes FROM quotas WHERE user_id = ?"
    )
    .bind(user_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to get quota: {}", e)))?;

    let quota = quota_row.map(|r| {
        json!({
            "max_vms": r.max_vms,
            "max_cpu": r.max_cpu,
            "max_memory_gb": r.max_memory_bytes.map(|b| b / (1024 * 1024 * 1024)),
            "max_storage_gb": r.max_storage_bytes.map(|b| b / (1024 * 1024 * 1024)),
        })
    });

    Ok(json!({
        "user_id": user_id,
        "usage": {
            "vms": vm_count,
            "cpu_cores": cpu_cores,
            "memory_mb": memory_bytes / (1024 * 1024),
            "disk_gb": storage_bytes / (1024 * 1024 * 1024),
        },
        "quota": quota,
    }))
}

/// `POST /v1/usage` — return the calling user's own usage.
///
/// Uses `claims.sub` unconditionally and takes no path parameter, so callers
/// cannot leak other users' usage through this endpoint.
pub async fn get_my_usage(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
) -> Result<Json<Value>, BffError> {
    let payload = compute_usage_payload(&state, &claims.sub).await?;
    Ok(Json(payload))
}

/// `POST /v1/quotas/:user_id/usage` — return usage for `user_id`.
///
/// Authorization (CR1 fix): a caller may read their own usage (path matches
/// `claims.sub`) or any user's usage if they hold the `admin` role. Operator
/// and viewer roles cannot enumerate other users' usage; the request is
/// rejected with 403 FORBIDDEN before any quota query runs.
///
/// This replaces the previous shared-handler shape, which ignored the `:user_id`
/// path parameter entirely and silently returned the caller's own usage when
/// the path named someone else — an authz-shape data correctness violation.
pub async fn get_user_usage(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    Path(target_user_id): Path<String>,
) -> Result<Json<Value>, BffError> {
    if target_user_id != claims.sub {
        if let Err(err) = crate::auth::require_admin(&claims) {
            tracing::warn!(
                caller = %claims.sub,
                caller_role = %claims.role,
                target = %target_user_id,
                "rejected non-admin attempt to read another user's usage"
            );
            return Err(err);
        }
    }
    let payload = compute_usage_payload(&state, &target_user_id).await?;
    Ok(Json(payload))
}

pub async fn check_quota(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    let user_id = &claims.sub;

    let requested_vms = payload
        .get("requested_vms")
        .and_then(|v| v.as_i64())
        .unwrap_or(1);
    let requested_cpu = payload
        .get("requested_cpu")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let requested_memory_bytes = gb_to_bytes(
        payload.get("requested_memory_gb").and_then(|v| v.as_i64()),
        MAX_MEMORY_GB,
        "requested_memory_gb",
    )?
    .unwrap_or(0);
    let requested_storage_bytes = gb_to_bytes(
        payload.get("requested_storage_gb").and_then(|v| v.as_i64()),
        MAX_STORAGE_GB,
        "requested_storage_gb",
    )?
    .unwrap_or(0);

    let quota_row = sqlx::query_as::<_, QuotaRow>(
        "SELECT user_id, max_vms, max_cpu, max_memory_bytes, max_storage_bytes FROM quotas WHERE user_id = ?"
    )
    .bind(user_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to get quota: {}", e)))?;

    let quota = match quota_row {
        Some(r) => r,
        None => {
            return Ok(Json(json!({
                "allowed": true,
                "reason": "no quota set",
            })));
        }
    };

    // Count current usage
    let vm_count: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM live_vms v
           JOIN vm_desired_state vds ON v.vm_id = vds.vm_id
           WHERE vds.requested_by = ?"#,
    )
    .bind(user_id)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to count vms: {}", e)))?;

    // Sum CPU and memory for user's VMs. Storage is computed separately
    // via `storage_usage_bytes` (the #525 rule): the pre-#525 shape
    // LEFT-JOINed the volume tables into this query, which both missed
    // standalone volumes and multiplied the per-VM sums once per
    // attached volume (a two-volume VM double-counted its CPU).
    let usage_row = sqlx::query_as::<_, (Option<i64>, Option<i64>)>(
        r#"SELECT
             COALESCE(SUM(vds.cpu_count), 0),
             COALESCE(SUM(vds.memory_bytes), 0)
           FROM vm_desired_state vds
           JOIN live_vms v ON v.vm_id = vds.vm_id
           WHERE vds.requested_by = ?"#,
    )
    .bind(user_id)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to compute usage: {}", e)))?;

    let current_cpu = usage_row.0.unwrap_or(0);
    let current_memory = usage_row.1.unwrap_or(0);
    let current_storage = storage_usage_bytes(&state.pool, user_id).await?;

    let mut violations = Vec::new();

    if let Some(max) = quota.max_vms {
        if vm_count + requested_vms > max {
            violations.push(format!(
                "VM quota exceeded: {} + {} > {}",
                vm_count, requested_vms, max
            ));
        }
    }
    if let Some(max) = quota.max_cpu {
        if current_cpu + requested_cpu > max {
            violations.push(format!(
                "CPU quota exceeded: {} + {} > {}",
                current_cpu, requested_cpu, max
            ));
        }
    }
    if let Some(max) = quota.max_memory_bytes {
        if current_memory + requested_memory_bytes > max {
            violations.push("Memory quota exceeded".to_string());
        }
    }
    if let Some(max) = quota.max_storage_bytes {
        if current_storage + requested_storage_bytes > max {
            violations.push("Storage quota exceeded".to_string());
        }
    }

    let allowed = violations.is_empty();

    Ok(Json(json!({
        "allowed": allowed,
        "violations": violations,
        "current_usage": {
            "vms": vm_count,
            "cpu_cores": current_cpu,
            "memory_mb": current_memory / (1024 * 1024),
            "disk_gb": current_storage / (1024 * 1024 * 1024),
        },
    })))
}
