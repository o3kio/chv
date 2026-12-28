//! #1213: stopped-VM ISO media (read-only raw disk) and firmware boot-order
//! routes.
//!
//! `POST /v1/vms/iso-media/attach`, `POST /v1/vms/iso-media/detach`,
//! `POST /v1/vms/boot-order`, and the admin-only
//! `POST /v1/images/iso-media/register` approval surface.
//!
//! Naming is deliberately "ISO media (read-only disk)": pinned Cloud
//! Hypervisor v53 exposes no ATAPI/removable CD-ROM device, no guest eject
//! signal, and no proved firmware boot-order guarantee. Detach removes the
//! media from next-boot configuration only and never deletes the host file.

use std::collections::HashSet;

use axum::http::HeaderMap;
use axum::{extract::State, response::Json};
use serde_json::{json, Value};

use cellhv_core_types::validate_iso_media_source_path;
use chv_controlplane_store::{BOOT_ORDER_ORDERING_CAPABILITY, ISO_MEDIA_ATTACH_CAPABILITY};
use chv_controlplane_types::domain::NodeId;
use chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse;

use crate::audit::{commit_adopted_mutation, AuditTicket};
use crate::mutations::{VmBootOrderRequest, VmIsoMediaAttachRequest, VmIsoMediaDetachRequest};
use crate::router::AppState;
use crate::BffError;

const MEDIA_STOPPED_MESSAGE: &str =
    "stop the VM before changing ISO media (read-only disk) or boot order";

fn required_safe_string(payload: &Value, field: &str) -> Result<String, BffError> {
    let value = match payload.get(field) {
        Some(Value::String(value)) => value.as_str(),
        Some(Value::Null) | None => {
            return Err(BffError::BadRequest(format!("missing {field}")));
        }
        Some(_) => return Err(BffError::BadRequest(format!("{field} must be a string"))),
    };
    if !chv_common::is_safe_id(value) {
        return Err(BffError::BadRequest(format!(
            "{field} must be a safe ASCII identifier (letters, digits, '.', '_', '-'; max 128 characters; no '.', '..', or ':')"
        )));
    }
    Ok(value.to_string())
}

fn optional_safe_string(payload: &Value, field: &str) -> Result<Option<String>, BffError> {
    match payload.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if value.trim().is_empty() => Ok(None),
        Some(Value::String(value)) if chv_common::is_safe_id(value.trim()) => {
            Ok(Some(value.trim().to_string()))
        }
        Some(Value::String(_)) => Err(BffError::BadRequest(format!(
            "{field} must be a safe ASCII identifier (letters, digits, '.', '_', '-'; max 128 characters; no '.', '..', or ':')"
        ))),
        Some(_) => Err(BffError::BadRequest(format!("{field} must be a string"))),
    }
}

fn required_source_path(payload: &Value, field: &str) -> Result<String, BffError> {
    let value = match payload.get(field) {
        Some(Value::String(value)) => value.clone(),
        Some(Value::Null) | None => {
            return Err(BffError::BadRequest(format!("missing {field}")));
        }
        Some(_) => return Err(BffError::BadRequest(format!("{field} must be a string"))),
    };
    validate_iso_media_source_path(&value, field)
        .map_err(|error| BffError::BadRequest(error.to_string()))?;
    Ok(value)
}

/// ISO media is read-only by definition: `read_only` may be omitted or
/// explicitly `true`; `read_only=false` (or any non-boolean value) is refused
/// before side effects. If `image_type` is supplied only `raw` is accepted.
fn reject_mutable_or_non_raw_media(payload: &Value) -> Result<(), BffError> {
    match payload.get("read_only") {
        None => {}
        Some(Value::Bool(true)) => {}
        Some(Value::Bool(false)) => {
            return Err(BffError::BadRequest(
                "read_only=false is rejected: ISO media (read-only disk) is always read-only"
                    .into(),
            ))
        }
        Some(_) => {
            return Err(BffError::BadRequest(
                "read_only must be a boolean; ISO media is always read-only".into(),
            ))
        }
    }
    match payload.get("image_type") {
        None => {}
        Some(Value::String(value)) if value.trim().eq_ignore_ascii_case("raw") => {}
        Some(Value::String(_)) => {
            return Err(BffError::BadRequest(
                "image_type for ISO media must be 'raw' (read-only raw disk)".into(),
            ))
        }
        Some(_) => {
            return Err(BffError::BadRequest(
                "image_type for ISO media must be the string 'raw'".into(),
            ))
        }
    }
    Ok(())
}

fn parse_expected_generation(payload: &Value) -> Result<Option<u64>, BffError> {
    match payload.get("expected_generation") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => match value.as_i64() {
            Some(generation) if generation > 0 => Ok(Some(generation as u64)),
            _ => Err(BffError::BadRequest(
                "expected_generation must be a positive integer".into(),
            )),
        },
    }
}

fn parse_operation_id(payload: &Value, headers: &HeaderMap) -> Result<Option<String>, BffError> {
    let from_payload = match payload.get("operation_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) if value.trim().is_empty() => None,
        Some(Value::String(value)) if chv_common::is_safe_id(value.trim()) => {
            Some(value.trim().to_string())
        }
        Some(Value::String(_)) => {
            return Err(BffError::BadRequest(
                "operation_id must be a safe ASCII identifier".into(),
            ))
        }
        Some(_) => return Err(BffError::BadRequest("operation_id must be a string".into())),
    };
    let from_header = headers
        .get("x-operation-id")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| {
            if chv_common::is_safe_id(value) {
                Ok(value.to_string())
            } else {
                Err(BffError::BadRequest(
                    "x-operation-id must be a safe ASCII identifier".into(),
                ))
            }
        })
        .transpose()?;
    match (from_payload, from_header) {
        (Some(a), Some(b)) if a != b => Err(BffError::BadRequest(
            "operation_id and x-operation-id must agree when both are provided".into(),
        )),
        (Some(id), _) | (_, Some(id)) => Ok(Some(id)),
        (None, None) => Ok(None),
    }
}

async fn require_vm_access(
    state: &AppState,
    vm_id: &str,
    user_id: &str,
    is_admin: bool,
) -> Result<(), BffError> {
    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|e| BffError::Internal(format!("db connection: {e}")))?;
    super::vms::require_vm_owner(&mut conn, vm_id, user_id, is_admin).await
}

#[derive(sqlx::FromRow)]
struct MediaBootVmPreflightRow {
    node_id: Option<String>,
    desired_power_state: Option<String>,
    runtime_status: Option<String>,
    observed_power_state: Option<String>,
    boot_mode: Option<String>,
    boot_v1_mode: Option<String>,
    boot_contract_version: Option<i64>,
    desired_generation: Option<i64>,
    node_removed_at: Option<String>,
}

struct MediaBootPreflight {
    node_id: String,
    stopped: bool,
    direct_kernel: bool,
    desired_generation: Option<i64>,
}

impl MediaBootPreflight {
    fn require_stopped(&self, vm_id: &str) -> Result<(), BffError> {
        if self.stopped {
            Ok(())
        } else {
            Err(BffError::ClusterApi {
                status: 409,
                code: "VM_NOT_STOPPED".into(),
                message: format!("{MEDIA_STOPPED_MESSAGE} (vm {vm_id})"),
            })
        }
    }

    fn require_expected_generation(
        &self,
        expected: Option<u64>,
        vm_id: &str,
    ) -> Result<(), BffError> {
        let Some(expected) = expected else {
            return Ok(());
        };
        let current = self
            .desired_generation
            .and_then(|value| u64::try_from(value).ok())
            .filter(|value| *value > 0)
            .ok_or_else(|| {
                BffError::Conflict(format!(
                    "vm {vm_id} has no positive durable desired_generation; refusing stale \
                     generation {expected}"
                ))
            })?;
        if current != expected {
            return Err(BffError::Conflict(format!(
                "stale generation for vm {vm_id}: expected {expected}, current {current}"
            )));
        }
        Ok(())
    }
}

async fn load_media_boot_preflight(
    state: &AppState,
    vm_id: &str,
) -> Result<MediaBootPreflight, BffError> {
    let row = sqlx::query_as::<_, MediaBootVmPreflightRow>(
        r#"
        SELECT
            COALESCE(vds.target_node_id, v.node_id) AS node_id,
            vds.desired_power_state,
            vos.runtime_status,
            vos.observed_power_state,
            vds.boot_mode,
            vds.boot_v1_mode,
            vds.boot_contract_version,
            vds.desired_generation,
            n.removed_at AS node_removed_at
        FROM live_vms v
        LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
        LEFT JOIN vm_observed_state vos ON vos.vm_id = v.vm_id
        LEFT JOIN nodes n ON n.node_id = COALESCE(vds.target_node_id, v.node_id)
        WHERE v.vm_id = ?
        "#,
    )
    .bind(vm_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to read VM media/boot state: {e}")))?
    .ok_or_else(|| BffError::NotFound(format!("vm {vm_id} not found")))?;

    if row.node_removed_at.is_some() {
        return Err(BffError::ClusterApi {
            status: 404,
            code: "NODE_NOT_FOUND".into(),
            message: format!("node for vm {vm_id} was removed"),
        });
    }
    let node_id = row
        .node_id
        .as_deref()
        .map(str::trim)
        .filter(|node| !node.is_empty())
        .ok_or_else(|| {
            BffError::Conflict(format!(
                "vm {vm_id} has no owning node; ISO media/boot-order state cannot be proven"
            ))
        })?
        .to_string();
    if NodeId::new(node_id.clone()).is_err() {
        return Err(BffError::Conflict(format!(
            "vm {vm_id} has an invalid owning node id '{node_id}'"
        )));
    }

    let desired_stopped = matches!(
        row.desired_power_state.as_deref().map(str::trim),
        Some("Stopped" | "Created")
    );
    let observed_stopped = if super::power_state::is_authority_state(row.runtime_status.as_deref())
    {
        false
    } else if let Some(observed) =
        super::power_state::explicit_observed_power(row.observed_power_state.as_deref())
    {
        super::power_state::is_quiescent_for_resize(observed)
    } else {
        row.runtime_status
            .as_deref()
            .map(str::trim)
            .is_some_and(super::power_state::is_quiescent_for_resize)
    };
    let direct_kernel = if row.boot_contract_version == Some(1) {
        row.boot_v1_mode.as_deref() == Some("direct_kernel")
    } else {
        row.boot_mode.as_deref() == Some("direct_kernel")
    };

    Ok(MediaBootPreflight {
        node_id,
        stopped: desired_stopped && observed_stopped,
        direct_kernel,
        desired_generation: row.desired_generation,
    })
}

async fn ensure_capability(
    state: &AppState,
    node_id: &str,
    capability: &str,
    operation: &str,
) -> Result<(), BffError> {
    let node = NodeId::new(node_id.to_string())
        .map_err(|e| BffError::Conflict(format!("invalid VM node id for capability check: {e}")))?;
    let advertised = state
        .node_repo
        .has_feature_capability(&node, capability)
        .await
        .map_err(|e| {
            BffError::Internal(format!("failed to read node feature capabilities: {e}"))
        })?;
    if !advertised {
        return Err(BffError::ClusterApi {
            status: 501,
            code: "FEATURE_UNAVAILABLE".into(),
            message: format!(
                "{capability} capability is not durably advertised by owning node {node_id}; \
                 refusing {operation} before side effects"
            ),
        });
    }
    Ok(())
}

type ExplicitReplayRow = (String, String, Option<String>, Option<i64>, Option<String>);

/// Recognize an explicit caller operation-id replay. Matching replays proceed
/// to the mutation adapter (which validates the recorded payload and returns
/// the journaled outcome); a mismatched operation type/resource or changed
/// caller-observed generation is a conflict before dispatch.
async fn explicit_replay_matches(
    state: &AppState,
    operation_id: Option<&str>,
    operation_type: &str,
    vm_id: &str,
    expected_generation: Option<u64>,
) -> Result<bool, BffError> {
    let Some(operation_id) = operation_id else {
        return Ok(false);
    };
    let key = format!("request:{operation_id}");
    let existing: Option<ExplicitReplayRow> = sqlx::query_as(
        "SELECT operation_id, operation_type, resource_id, expected_generation, correlation_id \
         FROM operations WHERE idempotency_key = ?",
    )
    .bind(&key)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to inspect operation replay: {e}")))?;
    let Some((_stored_id, stored_type, resource_id, recorded_generation, correlation_id)) =
        existing
    else {
        return Ok(false);
    };
    if stored_type != operation_type || resource_id.as_deref() != Some(vm_id) {
        return Err(BffError::Conflict(format!(
            "operation_id {operation_id} is already journaled for {stored_type} on resource {}, \
             not this {operation_type} on vm {vm_id}",
            resource_id.as_deref().unwrap_or("<none>")
        )));
    }
    // #1213 post-review P2: pre-upgrade media/boot-order rows overloaded
    // meta.desired_state_version, so operations.expected_generation is NULL
    // while the correlation JSON recorded the positive observed generation.
    // Recover that legacy value only for media/boot-order operation types and
    // only when the column is NULL; malformed legacy payloads fail closed.
    // New rows with a populated column retain exact matching, and non-media
    // operation types never use correlation fallback.
    let recorded_generation = if recorded_generation.is_none()
        && matches!(
            stored_type.as_str(),
            "AttachIsoMedia" | "DetachIsoMedia" | "UpdateBootOrder"
        ) {
        chv_controlplane_store::media_boot_expected_generation_from_correlation(
            correlation_id.as_deref(),
        )
        .map_err(|error| {
            BffError::Conflict(format!(
                "operation_id {operation_id} has malformed legacy media/boot-order \
                 correlation payload: {error}"
            ))
        })?
    } else {
        recorded_generation
    };
    let requested_generation = expected_generation
        .map(|generation| {
            i64::try_from(generation).map_err(|_| {
                BffError::BadRequest(format!(
                    "expected_generation {generation} must be a positive signed 64-bit integer"
                ))
            })
        })
        .transpose()?;
    if recorded_generation != requested_generation {
        return Err(BffError::Conflict(format!(
            "operation_id {operation_id} was journaled with expected_generation \
             {recorded_generation:?}, not {requested_generation:?}; a replay must repeat the \
             original observed generation"
        )));
    }
    Ok(true)
}

async fn ensure_media_registered_for_node(
    state: &AppState,
    source_path: &str,
    node_id: &str,
) -> Result<(), BffError> {
    let count: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*) FROM images
        WHERE status = 'available'
          AND image_type = 'iso_media'
          AND format = 'raw'
          AND source_url = ?
          AND (node_id IS NULL OR node_id = ?)
        "#,
    )
    .bind(source_path)
    .bind(node_id)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to check ISO media registration: {e}")))?;
    if count == 0 {
        return Err(BffError::Conflict(format!(
            "ISO media source path '{source_path}' is not registered/approved for node {node_id}; \
             an administrator must register the media before attach"
        )));
    }
    Ok(())
}

async fn ensure_attachment_id_unique(
    state: &AppState,
    vm_id: &str,
    attachment_id: &str,
) -> Result<(), BffError> {
    let storage_attachment_ids =
        chv_controlplane_store::resolve_attached_storage_attachment_ids(&state.pool, vm_id)
            .await
            .map_err(|e| {
                BffError::Internal(format!(
                    "failed to resolve storage attachment ids for media collision check on vm \
                     {vm_id}: {e}"
                ))
            })?;
    if storage_attachment_ids.contains(attachment_id) {
        return Err(BffError::Conflict(format!(
            "attachment_id '{attachment_id}' is already used by a storage attachment on vm {vm_id}"
        )));
    }
    let nic_collision: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM vm_nic_desired_state WHERE vm_id = ? AND nic_id = ?",
    )
    .bind(vm_id)
    .bind(attachment_id)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to check network attachment ids: {e}")))?;
    if nic_collision > 0 {
        return Err(BffError::Conflict(format!(
            "attachment_id '{attachment_id}' is already used by a network attachment on vm {vm_id}"
        )));
    }
    Ok(())
}

async fn load_boot_order(state: &AppState, vm_id: &str) -> Result<Option<Vec<String>>, BffError> {
    let raw: Option<Option<String>> =
        sqlx::query_scalar("SELECT boot_order_json FROM vm_desired_state WHERE vm_id = ?")
            .bind(vm_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| BffError::Internal(format!("failed to read boot order: {e}")))?;
    match raw.flatten() {
        None => Ok(None),
        Some(text) => serde_json::from_str::<Vec<String>>(&text)
            .map(Some)
            .map_err(|e| BffError::Internal(format!("stored boot_order_json is malformed: {e}"))),
    }
}

async fn ensure_boot_order_eligible(
    state: &AppState,
    vm_id: &str,
    ordered_attachment_ids: &[String],
) -> Result<(), BffError> {
    if ordered_attachment_ids.is_empty() {
        return Ok(());
    }
    let mut eligible =
        chv_controlplane_store::resolve_attached_storage_attachment_ids(&state.pool, vm_id)
            .await
            .map_err(|e| {
                BffError::Internal(format!(
                    "failed to resolve attached storage attachment ids for boot order on vm \
                     {vm_id}: {e}"
                ))
            })?;
    let media_ids: Vec<String> = sqlx::query_scalar(
        "SELECT attachment_id FROM vm_media_desired_state \
         WHERE vm_id = ? AND desired_status = 'Attached' ORDER BY attachment_id",
    )
    .bind(vm_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to read media attachments: {e}")))?;
    eligible.extend(media_ids);
    for id in ordered_attachment_ids {
        if !eligible.contains(id) {
            return Err(BffError::BadRequest(format!(
                "boot_order attachment_id '{id}' does not reference an existing storage or media \
                 attachment on vm {vm_id}; network/PXE boot entries are not eligible"
            )));
        }
    }
    Ok(())
}

fn media_response(
    vm_id: &str,
    attachment_id: Option<&str>,
    source_path: Option<&str>,
    ordered_attachment_ids: Option<&[String]>,
    response: MutateVmResponse,
) -> Value {
    let next_refresh_path = if response.task_id.trim().is_empty() {
        Value::Null
    } else {
        json!(format!("/v1/tasks/{}", response.task_id))
    };
    let mut body = json!({
        "accepted": response.accepted,
        "task_id": response.task_id,
        "vm_id": vm_id,
        "summary": response.summary,
        "next_refresh_path": next_refresh_path,
        "semantics": "next-boot configuration only; not live device presence or boot success",
        "stopped_vm_required": true,
    });
    if let Some(attachment_id) = attachment_id {
        body["attachment_id"] = json!(attachment_id);
        body["read_only"] = json!(true);
    }
    if let Some(source_path) = source_path {
        body["source_path"] = json!(source_path);
    }
    if let Some(order) = ordered_attachment_ids {
        body["ordered_attachment_ids"] = json!(order);
        body["boot_order"] = json!(order);
        body["firmware_dependent"] = json!(true);
    }
    body
}

pub async fn attach_iso_media(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    headers: HeaderMap,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let vm_id = required_safe_string(&payload, "vm_id")?;
    ticket.set_resource(Some("vm"), Some(&vm_id));
    reject_mutable_or_non_raw_media(&payload)?;
    let attachment_id = match optional_safe_string(&payload, "attachment_id")? {
        Some(id) => id,
        None => format!("iso-{}", chv_common::gen_resource_id()),
    };
    let source_path = required_source_path(&payload, "source_path")?;
    let expected_generation = parse_expected_generation(&payload)?;
    let operation_id = parse_operation_id(&payload, &headers)?;

    require_vm_access(&state, &vm_id, &claims.sub, claims.role == "admin").await?;
    let preflight = load_media_boot_preflight(&state, &vm_id).await?;
    ensure_capability(
        &state,
        &preflight.node_id,
        ISO_MEDIA_ATTACH_CAPABILITY,
        "ISO media attach",
    )
    .await?;
    let replay = explicit_replay_matches(
        &state,
        operation_id.as_deref(),
        "AttachIsoMedia",
        &vm_id,
        expected_generation,
    )
    .await?;
    if !replay {
        preflight.require_stopped(&vm_id)?;
        preflight.require_expected_generation(expected_generation, &vm_id)?;
        ensure_media_registered_for_node(&state, &source_path, &preflight.node_id).await?;
        ensure_attachment_id_unique(&state, &vm_id, &attachment_id).await?;
        let existing: Option<(String, String)> = sqlx::query_as(
            "SELECT source_path, desired_status FROM vm_media_desired_state \
             WHERE vm_id = ? AND attachment_id = ?",
        )
        .bind(&vm_id)
        .bind(&attachment_id)
        .fetch_optional(&state.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to look up media attachment: {e}")))?;
        if let Some((existing_path, existing_status)) = existing {
            if existing_path != source_path || existing_status != "Attached" {
                return Err(BffError::BadRequest(format!(
                    "ISO media attachment '{attachment_id}' is already attached to vm {vm_id} with \
                     a different configuration"
                )));
            }
        }
    }

    crate::audit::log_mutation(&claims.sub, "attach_vm_iso_media", "vm", &vm_id);
    let response = state
        .mutations
        .attach_iso_media(
            VmIsoMediaAttachRequest {
                vm_id: vm_id.clone(),
                attachment_id: attachment_id.clone(),
                source_path: source_path.clone(),
                expected_generation,
                operation_id,
            },
            claims.sub.clone(),
            ticket.as_ref(),
        )
        .await?;
    state.cache.invalidate("vms:").await;
    state.cache.invalidate("overview").await;
    Ok(Json(media_response(
        &vm_id,
        Some(&attachment_id),
        Some(&source_path),
        None,
        response,
    )))
}

pub async fn detach_iso_media(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    headers: HeaderMap,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let vm_id = required_safe_string(&payload, "vm_id")?;
    ticket.set_resource(Some("vm"), Some(&vm_id));
    reject_mutable_or_non_raw_media(&payload)?;
    let attachment_id = required_safe_string(&payload, "attachment_id")?;
    let expected_generation = parse_expected_generation(&payload)?;
    let operation_id = parse_operation_id(&payload, &headers)?;

    require_vm_access(&state, &vm_id, &claims.sub, claims.role == "admin").await?;
    let preflight = load_media_boot_preflight(&state, &vm_id).await?;
    ensure_capability(
        &state,
        &preflight.node_id,
        ISO_MEDIA_ATTACH_CAPABILITY,
        "ISO media detach",
    )
    .await?;
    let replay = explicit_replay_matches(
        &state,
        operation_id.as_deref(),
        "DetachIsoMedia",
        &vm_id,
        expected_generation,
    )
    .await?;
    if !replay {
        preflight.require_stopped(&vm_id)?;
        preflight.require_expected_generation(expected_generation, &vm_id)?;
        if let Some(order) = load_boot_order(&state, &vm_id).await? {
            if order.iter().any(|id| id == &attachment_id) {
                return Err(BffError::BadRequest(format!(
                    "ISO media attachment '{attachment_id}' is still referenced by boot_order on \
                     vm {vm_id}; update boot order first"
                )));
            }
        }
        let exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM vm_media_desired_state WHERE vm_id = ? AND attachment_id = ?",
        )
        .bind(&vm_id)
        .bind(&attachment_id)
        .fetch_one(&state.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to look up media attachment: {e}")))?;
        if exists == 0 {
            return Err(BffError::BadRequest(format!(
                "ISO media attachment '{attachment_id}' is not attached to vm {vm_id}"
            )));
        }
    }

    crate::audit::log_mutation(&claims.sub, "detach_vm_iso_media", "vm", &vm_id);
    let response = state
        .mutations
        .detach_iso_media(
            VmIsoMediaDetachRequest {
                vm_id: vm_id.clone(),
                attachment_id: attachment_id.clone(),
                expected_generation,
                operation_id,
            },
            claims.sub.clone(),
            ticket.as_ref(),
        )
        .await?;
    state.cache.invalidate("vms:").await;
    state.cache.invalidate("overview").await;
    Ok(Json(media_response(
        &vm_id,
        Some(&attachment_id),
        None,
        None,
        response,
    )))
}

pub async fn update_boot_order(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    headers: HeaderMap,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let vm_id = required_safe_string(&payload, "vm_id")?;
    ticket.set_resource(Some("vm"), Some(&vm_id));
    reject_mutable_or_non_raw_media(&payload)?;

    let ordered_attachment_ids: Vec<String> = match payload.get("ordered_attachment_ids") {
        Some(Value::Array(values)) => {
            let mut ids = Vec::with_capacity(values.len());
            for value in values {
                let id = value.as_str().ok_or_else(|| {
                    BffError::BadRequest(
                        "ordered_attachment_ids must be an array of safe attachment id strings"
                            .into(),
                    )
                })?;
                if !chv_common::is_safe_id(id) {
                    return Err(BffError::BadRequest(format!(
                        "boot-order attachment id '{id}' must be a safe ASCII identifier"
                    )));
                }
                ids.push(id.to_string());
            }
            ids
        }
        Some(Value::Null) | None => {
            return Err(BffError::BadRequest(
                "missing ordered_attachment_ids (use [] to clear)".into(),
            ))
        }
        Some(_) => {
            return Err(BffError::BadRequest(
                "ordered_attachment_ids must be an array of attachment ids".into(),
            ))
        }
    };
    let encoded_len = serde_json::to_string(&ordered_attachment_ids)
        .map(|encoded| encoded.len())
        .unwrap_or(usize::MAX);
    if encoded_len > 65536 {
        return Err(BffError::BadRequest(
            "ordered_attachment_ids exceeds the bounded boot-order payload".into(),
        ));
    }
    let mut seen = HashSet::new();
    for id in &ordered_attachment_ids {
        if !seen.insert(id.as_str()) {
            return Err(BffError::BadRequest(format!(
                "duplicate boot-order attachment id '{id}'"
            )));
        }
    }
    let expected_generation = parse_expected_generation(&payload)?;
    let operation_id = parse_operation_id(&payload, &headers)?;

    require_vm_access(&state, &vm_id, &claims.sub, claims.role == "admin").await?;
    let preflight = load_media_boot_preflight(&state, &vm_id).await?;
    ensure_capability(
        &state,
        &preflight.node_id,
        BOOT_ORDER_ORDERING_CAPABILITY,
        "boot-order update",
    )
    .await?;
    let replay = explicit_replay_matches(
        &state,
        operation_id.as_deref(),
        "UpdateBootOrder",
        &vm_id,
        expected_generation,
    )
    .await?;
    if !replay {
        preflight.require_stopped(&vm_id)?;
        preflight.require_expected_generation(expected_generation, &vm_id)?;
        if !ordered_attachment_ids.is_empty() && preflight.direct_kernel {
            return Err(BffError::ClusterApi {
                status: 409,
                code: "BOOT_ORDER_REQUIRES_FIRMWARE".into(),
                message: format!(
                    "non-empty boot order is unsupported for direct-kernel boot on vm {vm_id}; \
                     boot order requires firmware boot"
                ),
            });
        }
        ensure_boot_order_eligible(&state, &vm_id, &ordered_attachment_ids).await?;
    }

    crate::audit::log_mutation(&claims.sub, "update_vm_boot_order", "vm", &vm_id);
    let response = state
        .mutations
        .update_boot_order(
            VmBootOrderRequest {
                vm_id: vm_id.clone(),
                ordered_attachment_ids: ordered_attachment_ids.clone(),
                expected_generation,
                operation_id,
            },
            claims.sub.clone(),
            ticket.as_ref(),
        )
        .await?;
    state.cache.invalidate("vms:").await;
    state.cache.invalidate("overview").await;
    Ok(Json(media_response(
        &vm_id,
        None,
        None,
        Some(&ordered_attachment_ids),
        response,
    )))
}

fn default_iso_media_display_name(source_path: &str) -> String {
    let basename = source_path.rsplit('/').next().unwrap_or("");
    let sanitized: String = basename
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'))
        .take(64)
        .collect();
    let trimmed = sanitized.trim();
    if trimmed.is_empty() {
        "iso-media".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Admin-only ISO media registration/approval. Inserts an `images` row with
/// `image_type='iso_media'`, `format='raw'`, and the validated absolute
/// `source_path` as `source_url`; CP attach admission matches this durable
/// approval. Host-file readability/containment is revalidated by the node
/// runtime under the VM lock at execution time.
pub async fn register_iso_media(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_admin(&claims)?;
    reject_mutable_or_non_raw_media(&payload)?;
    let source_path = match (payload.get("source_path"), payload.get("path")) {
        (Some(a), Some(b)) if a != b => {
            return Err(BffError::BadRequest(
                "source_path and path must agree when both are provided".into(),
            ))
        }
        (Some(_), _) => required_source_path(&payload, "source_path")?,
        (None, Some(_)) => required_source_path(&payload, "path")?,
        (None, None) => return Err(BffError::BadRequest("missing source_path".into())),
    };
    let display_name = match (payload.get("name"), payload.get("display_name")) {
        (Some(a), Some(b)) if a != b => {
            return Err(BffError::BadRequest(
                "name and display_name must agree when both are provided".into(),
            ))
        }
        (Some(Value::String(value)), _) | (_, Some(Value::String(value))) => {
            let trimmed = value.trim();
            if !super::vms::is_valid_display_name(trimmed) {
                return Err(BffError::BadRequest(
                    "name must match ^[A-Za-z0-9 ._-]{1,64}$".into(),
                ));
            }
            trimmed.to_string()
        }
        (Some(Value::Null), _) | (_, Some(Value::Null)) | (None, None) => {
            default_iso_media_display_name(&source_path)
        }
        _ => {
            return Err(BffError::BadRequest(
                "name/display_name must be a string".into(),
            ))
        }
    };
    let node_id = optional_safe_string(&payload, "node_id")?;

    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin transaction: {e}")))?;

    if let Some(node_id) = node_id.as_deref() {
        let exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM nodes WHERE node_id = ? AND removed_at IS NULL",
        )
        .bind(node_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("failed to check node: {e}")))?;
        if exists == 0 {
            return Err(BffError::BadRequest(format!(
                "node_id '{node_id}' does not name a live node"
            )));
        }
    }

    let duplicate: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*) FROM images
        WHERE image_type = 'iso_media'
          AND status != 'deleted'
          AND source_url = ?
          AND (node_id IS NULL OR ? IS NULL OR node_id = ?)
        "#,
    )
    .bind(&source_path)
    .bind(node_id.as_deref())
    .bind(node_id.as_deref())
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to check existing media registration: {e}")))?;
    if duplicate > 0 {
        return Err(BffError::Conflict(format!(
            "ISO media source path '{source_path}' is already registered"
        )));
    }

    let image_id = chv_common::gen_resource_id();
    sqlx::query(
        r#"INSERT INTO images
           (image_id, display_name, image_type, format, size_bytes, checksum, source_url, os, version, status, node_id, created_at, updated_at)
           VALUES (?, ?, 'iso_media', 'raw', NULL, NULL, ?, '', '', 'available', ?, datetime('now'), datetime('now'))"#,
    )
    .bind(&image_id)
    .bind(&display_name)
    .bind(&source_path)
    .bind(node_id.as_deref())
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to register ISO media: {e}")))?;
    ticket.set_resource(Some("image"), Some(&image_id));
    crate::audit::log_mutation(&claims.sub, "register_iso_media", "image", &image_id);
    commit_adopted_mutation(tx, ticket.as_ref()).await?;
    state.cache.invalidate("overview").await;

    Ok(Json(json!({
        "image_id": image_id,
        "name": display_name,
        "display_name": display_name,
        "source_path": source_path,
        "source_url": source_path,
        "format": "raw",
        "image_type": "iso_media",
        "status": "available",
        "node_id": node_id,
        "read_only": true,
    })))
}

/// Read the additive media/boot-order detail projection for a VM. Returns
/// `None` for all new fields when the VM has no media/boot-order state and
/// neither capability is advertised, preserving pre-#1213 detail payloads.
pub(crate) struct MediaBootDetailInput<'a> {
    pub(crate) vm_id: &'a str,
    pub(crate) node_id: Option<&'a str>,
    pub(crate) boot_mode: &'a str,
    pub(crate) desired_power_state: &'a str,
    pub(crate) runtime_status: Option<&'a str>,
    pub(crate) observed_power_state: Option<&'a str>,
    pub(crate) boot_order_json: Option<&'a str>,
}

pub(crate) async fn media_boot_detail_fields(
    state: &AppState,
    input: MediaBootDetailInput<'_>,
) -> Result<Option<Value>, BffError> {
    let MediaBootDetailInput {
        vm_id,
        node_id,
        boot_mode,
        desired_power_state,
        runtime_status,
        observed_power_state,
        boot_order_json,
    } = input;
    let media_rows = sqlx::query_as::<_, (String, String, String)>(
        "SELECT attachment_id, source_path, desired_status FROM vm_media_desired_state \
         WHERE vm_id = ? ORDER BY attachment_id",
    )
    .bind(vm_id)
    .fetch_all(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to read VM media attachments: {e}")))?;
    let media_attachments: Vec<Value> = media_rows
        .into_iter()
        .map(|(attachment_id, source_path, desired_status)| {
            json!({
                "attachment_id": attachment_id,
                "source_path": source_path,
                "desired_status": desired_status,
                "read_only": true,
            })
        })
        .collect();
    let boot_order: Option<Vec<String>> = match boot_order_json {
        None => None,
        Some(text) if text.trim().is_empty() => None,
        Some(text) => Some(serde_json::from_str::<Vec<String>>(text).map_err(|e| {
            BffError::Internal(format!(
                "vm {vm_id} has malformed stored boot_order_json: {e}"
            ))
        })?),
    };
    let boot_order_present = boot_order.as_ref().is_some_and(|order| !order.is_empty());

    let (attach_cap, order_cap) = match node_id.filter(|node| !node.trim().is_empty()) {
        Some(node) => {
            let node_id = NodeId::new(node.to_string()).map_err(|e| {
                BffError::Internal(format!("vm {vm_id} has invalid node id '{node}': {e}"))
            })?;
            let attach = state
                .node_repo
                .has_feature_capability(&node_id, ISO_MEDIA_ATTACH_CAPABILITY)
                .await
                .map_err(|e| {
                    BffError::Internal(format!("failed to read node feature capabilities: {e}"))
                })?;
            let order = state
                .node_repo
                .has_feature_capability(&node_id, BOOT_ORDER_ORDERING_CAPABILITY)
                .await
                .map_err(|e| {
                    BffError::Internal(format!("failed to read node feature capabilities: {e}"))
                })?;
            (attach, order)
        }
        None => (false, false),
    };
    let stopped = {
        let desired_stopped = matches!(desired_power_state.trim(), "Stopped" | "Created");
        let observed_stopped = if super::power_state::is_authority_state(runtime_status) {
            false
        } else if let Some(observed) =
            super::power_state::explicit_observed_power(observed_power_state)
        {
            super::power_state::is_quiescent_for_resize(observed)
        } else {
            runtime_status
                .map(str::trim)
                .is_some_and(super::power_state::is_quiescent_for_resize)
        };
        desired_stopped && observed_stopped
    };

    if !attach_cap && !order_cap && media_attachments.is_empty() && !boot_order_present {
        return Ok(None);
    }

    let mut fields = serde_json::Map::new();
    if !media_attachments.is_empty() {
        fields.insert("media_attachments".into(), json!(media_attachments));
    }
    if let Some(order) = boot_order.filter(|order| !order.is_empty()) {
        fields.insert("boot_order".into(), json!(order));
    }
    fields.insert(
        "media_boot_gate".into(),
        json!({
            "iso_media_attach_capability": attach_cap,
            "boot_order_ordering_capability": order_cap,
            "stopped": stopped,
            "boot_mode": boot_mode,
            "firmware_boot": boot_mode == "firmware",
            "direct_kernel_boot": boot_mode == "direct_kernel",
            "iso_media_attach_supported": attach_cap && stopped,
            "boot_order_supported": order_cap && stopped && boot_mode != "direct_kernel",
        }),
    );
    Ok(Some(Value::Object(fields)))
}
