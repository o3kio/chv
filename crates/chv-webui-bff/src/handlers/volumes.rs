use axum::{extract::State, response::Json, Extension};
use serde_json::{json, Value};

use super::power_state::{explicit_observed_power, is_authority_state, is_volume_freeing_state};
use crate::audit::{commit_adopted_mutation, AuditTicket};
use crate::router::AppState;
use crate::BffError;

/// Map the store's `nfs` placement refusal (`NFS_FACTS_STALE: …` /
/// `NFS_EXPORT_UNMOUNTED: …`) to the documented 503 carrier, preserving
/// the greppable code. Never a 400: the request was valid; the node's
/// storage facts are what make it unsatisfiable (ADR-031 §1.1).
///
/// `NFS_UID_MISMATCH` is the exception: the export and node are healthy but
/// the host's numeric service identity differs from the cluster identity, so
/// the storage-profile contract classifies it as an access refusal (403),
/// not "unavailable".
pub(crate) fn nfs_placement_error(reason: String) -> BffError {
    let code = reason
        .split(':')
        .next()
        .unwrap_or("NFS_FACTS_STALE")
        .trim()
        .to_string();
    let status = if code == "NFS_UID_MISMATCH" { 403 } else { 503 };
    BffError::ClusterApi {
        status,
        code,
        message: reason,
    }
}

/// E07: the optional portable-export linkage on NFS create payloads.
///
/// `None`, JSON null, and a blank string all mean "not linked" — the
/// legacy per-node mount-path dispatch. Any non-blank value is an explicit
/// opt-in and is only meaningful for `storage_class = "nfs"`.
pub(crate) fn parse_export_ref(payload: &Value) -> Result<Option<String>, BffError> {
    match payload.get("export_ref") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            let raw = value
                .as_str()
                .ok_or_else(|| BffError::BadRequest("export_ref must be a string".into()))?;
            let export_ref = raw.trim();
            if export_ref.is_empty() {
                Ok(None)
            } else if export_ref.contains('\0') {
                Err(BffError::BadRequest(
                    "export_ref must not contain NUL bytes".into(),
                ))
            } else {
                Ok(Some(export_ref.to_string()))
            }
        }
    }
}

pub(crate) fn require_export_ref_for_nfs(
    export_ref: Option<&str>,
    storage_class: Option<&str>,
) -> Result<(), BffError> {
    if export_ref.is_some() && storage_class != Some("nfs") {
        return Err(BffError::BadRequest(
            "export_ref is only valid with storage_class 'nfs'; non-nfs volumes have no \
             portable NFS export"
                .into(),
        ));
    }
    Ok(())
}

/// #1258: parse a per-volume disk QoS payload object. Absent, JSON null, and
/// an empty object all mean "no QoS configured" (preserving historical
/// carrier/runtime bytes). Unknown keys and non-positive/coherent violations
/// are refused before any journal or database write.
pub(crate) fn parse_disk_qos(
    value: Option<&Value>,
    field: &str,
) -> Result<Option<chv_common::disk_qos::DiskQos>, BffError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    if !value.is_object() {
        return Err(BffError::BadRequest(format!(
            "{field} must be an object with optional max_bytes_per_sec, max_iops, \
             max_bytes_burst, and max_iops_burst"
        )));
    }
    let qos: chv_common::disk_qos::DiskQos = serde_json::from_value(value.clone())
        .map_err(|error| BffError::BadRequest(format!("invalid {field}: {error}")))?;
    chv_common::disk_qos::DiskQos::validated_option(Some(qos))
        .map_err(|reason| BffError::BadRequest(format!("invalid {field}: {reason}")))
}

pub(crate) fn disk_qos_json(
    max_bytes_per_sec: Option<i64>,
    max_iops: Option<i64>,
    max_bytes_burst: Option<i64>,
    max_iops_burst: Option<i64>,
) -> Value {
    match chv_common::disk_qos::DiskQos::validated_option(Some(chv_common::disk_qos::DiskQos {
        max_bytes_per_sec,
        max_iops,
        max_bytes_burst,
        max_iops_burst,
    })) {
        Ok(Some(qos)) => serde_json::to_value(qos).unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

/// Map the linked-export resolver's refusal onto the BFF's stable error
/// envelope. Request-shape refusals (unknown/disabled export) are 400; a
/// healthy-but-unavailable node keeps the existing NFS 503/403 mapping.
pub(crate) fn export_resolve_error(error: chv_controlplane_store::ExportResolveError) -> BffError {
    use chv_controlplane_store::{ExportResolveError, ExportUnavailableCode};
    match error {
        ExportResolveError::UnknownExport(export_ref) => BffError::BadRequest(format!(
            "NFS_EXPORT_UNKNOWN: export_ref '{export_ref}' is not registered"
        )),
        ExportResolveError::DisabledExport(export_ref) => BffError::BadRequest(format!(
            "NFS_EXPORT_DISABLED: export_ref '{export_ref}' is disabled"
        )),
        ExportResolveError::AmbiguousIdentity { .. } => BffError::ClusterApi {
            status: 409,
            code: error.code().to_string(),
            message: error.to_string(),
        },
        ExportResolveError::Unavailable { code, message } => BffError::ClusterApi {
            status: if code == ExportUnavailableCode::NfsUidMismatch {
                403
            } else {
                503
            },
            code: code.as_str().to_string(),
            message,
        },
        ExportResolveError::Store(error) => {
            BffError::Internal(format!("failed to resolve export_ref: {error}"))
        }
    }
}

pub async fn list_volumes(
    crate::auth::BearerToken(_claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    let page = payload
        .get("page")
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        .max(1);
    let page_size = payload
        .get("page_size")
        .and_then(|v| v.as_u64())
        .unwrap_or(50)
        .clamp(1, 200);
    let cache_key = format!("volumes:list:{}:{}", page, page_size);
    if let Some(cached) = state.cache.get(&cache_key).await {
        return Ok(Json(
            serde_json::from_str(&cached).map_err(|e| BffError::Internal(e.to_string()))?,
        ));
    }

    let offset = (page - 1) * page_size;
    // #887: read from `live_volumes`, the shared view that excludes volumes
    // whose DeleteVolume reached terminal Succeeded (the retained `volumes`
    // row is an internal idempotency/audit tombstone). In-flight and failed
    // deletes remain visible.
    let total_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM live_volumes")
        .fetch_one(&state.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to count volumes: {}", e)))?;
    let total_pages = (total_count as u64).div_ceil(page_size);

    let rows = sqlx::query_as::<_, VolumeRow>(
        r#"
        SELECT
            v.volume_id,
            v.display_name AS name,
            v.node_id,
            COALESCE(vos.health_status, 'unknown') AS health,
            COALESCE(vds.desired_status, vos.runtime_status, 'Unknown') AS status,
            COALESCE(vds.desired_generation, 0) AS desired_generation,
            CASE WHEN v.capacity_bytes IS NULL THEN ''
                 WHEN v.capacity_bytes >= 1073741824 THEN printf('%.1f GiB', CAST(v.capacity_bytes AS REAL)/1073741824.0)
                 WHEN v.capacity_bytes >= 1048576 THEN printf('%.1f MiB', CAST(v.capacity_bytes AS REAL)/1048576.0)
                 WHEN v.capacity_bytes >= 1024 THEN printf('%.1f KiB', CAST(v.capacity_bytes AS REAL)/1024.0)
                 ELSE printf('%d B', v.capacity_bytes) END AS size,
            COALESCE(vds.attached_vm_id, '') AS attached_vm_id,
            COALESCE(vms.display_name, '') AS attached_vm_name,
            COALESCE(
                (SELECT operation_type FROM operations
                 WHERE resource_kind = 'volume' AND resource_id = v.volume_id
                 ORDER BY requested_at DESC LIMIT 1),
                ''
            ) AS last_task,
            v.max_bytes_per_sec,
            v.max_iops,
            v.max_bytes_burst,
            v.max_iops_burst
        FROM live_volumes v
        LEFT JOIN volume_desired_state vds ON v.volume_id = vds.volume_id
        LEFT JOIN live_vms vms ON vds.attached_vm_id = vms.vm_id
        LEFT JOIN volume_observed_state vos ON v.volume_id = vos.volume_id
        ORDER BY v.volume_id
        LIMIT ? OFFSET ?
        "#,
    )
    .bind(page_size as i64)
    .bind(offset as i64)
    .fetch_all(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to list volumes: {}", e)))?;

    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "volume_id": r.volume_id,
                "name": r.name,
                "node_id": r.node_id,
                "health": r.health,
                "size": r.size,
                "attached_vm_id": r.attached_vm_id,
                "attached_vm_name": r.attached_vm_name,
                "status": r.status,
                "desired_generation": r.desired_generation,
                "last_task": r.last_task,
                "qos": disk_qos_json(
                    r.max_bytes_per_sec,
                    r.max_iops,
                    r.max_bytes_burst,
                    r.max_iops_burst,
                ),
            })
        })
        .collect();

    let response = Json(json!({
        "items": items,
        "page": {
            "page": page,
            "page_size": page_size,
            "total_items": total_count,
            "total_pages": total_pages,
        },
        "filters": {
            "applied": {}
        },
    }));
    if let Ok(json) = serde_json::to_string(&response.0) {
        state.cache.set(&cache_key, json).await;
    }
    Ok(response)
}

/// #1203: additive read-side projection for the default-off, scoped online
/// volume-resize capability. It never mutates or authorizes anything; it
/// mirrors CP admission facts so UI/CLI surfaces can hide/disable online
/// controls unless durable capability, authority, scope, strict Running VM
/// state, pending-marker, and durable attachment identity evidence all agree.
pub(crate) struct OnlineResizeProjectionInput<'a> {
    pub(crate) volume_id: &'a str,
    pub(crate) node_id: Option<&'a str>,
    pub(crate) owner_id: &'a str,
    pub(crate) volume_kind: &'a str,
    pub(crate) storage_class: &'a str,
    pub(crate) image_type: &'a str,
    pub(crate) export_ref: &'a str,
    pub(crate) capacity_bytes: Option<i64>,
    pub(crate) desired_generation: i64,
    pub(crate) attached_vm_id: &'a str,
    pub(crate) attached_vm_present: Option<&'a str>,
    pub(crate) attached_vm_node_id: Option<&'a str>,
    pub(crate) attached_desired_power_state: Option<&'a str>,
    pub(crate) attached_observed_power_state: Option<&'a str>,
    pub(crate) resize_operation_id: Option<&'a str>,
    pub(crate) resize_to_bytes: Option<i64>,
}

pub(crate) struct OnlineResizeProjection {
    pub(crate) attachment_id: Option<String>,
    pub(crate) resize_operation_id: Option<String>,
    pub(crate) resize_to_bytes: Option<i64>,
    pub(crate) gate: Value,
}

fn set_first_refusal(slot: &mut Option<String>, reason: impl Into<String>) {
    if slot.is_none() {
        *slot = Some(reason.into());
    }
}

pub(crate) async fn project_online_resize(
    state: &AppState,
    input: OnlineResizeProjectionInput<'_>,
) -> Result<OnlineResizeProjection, BffError> {
    use chv_controlplane_store::{
        AUTHORITY_MODE_CORE_MANAGED, AUTHORITY_MODE_LEGACY, ONLINE_VOLUME_RESIZE_CAPABILITY,
    };
    use chv_controlplane_types::domain::NodeId;
    use chv_hypervisor_api::resources::{
        normalize_declared_image_type, normalize_storage_class, MAX_VOLUME_BYTES,
    };

    let volume_id = input.volume_id;
    let attached_vm_id = input.attached_vm_id.trim();
    let resize_operation_id = input.resize_operation_id.map(str::to_string);
    let resize_to_bytes = input.resize_to_bytes;
    let pending_resize = resize_operation_id.is_some() || resize_to_bytes.is_some();

    // Node authority + durable capability evidence (fails closed when absent).
    let node_trimmed = input.node_id.map(str::trim).filter(|node| !node.is_empty());
    let (authority_mode, core_managed_authority, capability, authority_refusal) = match node_trimmed
    {
        None => (
            None,
            false,
            false,
            Some(
                "online volume resize requires an owning node with explicit 'core-managed' \
                     authority"
                    .to_string(),
            ),
        ),
        Some(node) => {
            let node_id = NodeId::new(node.to_string()).map_err(|e| {
                BffError::Internal(format!(
                    "volume {volume_id} has invalid node id '{node}' for online resize \
                         capability check: {e}"
                ))
            })?;
            let mode = state
                .node_repo
                .get_authority_mode(&node_id)
                .await
                .map_err(|e| {
                    BffError::Internal(format!(
                        "failed to read authority mode for node {node}: {e}"
                    ))
                })?;
            let advertised = state
                .node_repo
                .has_feature_capability(&node_id, ONLINE_VOLUME_RESIZE_CAPABILITY)
                .await
                .map_err(|e| {
                    BffError::Internal(format!("failed to read node feature capabilities: {e}"))
                })?;
            let core = mode.as_deref() == Some(AUTHORITY_MODE_CORE_MANAGED);
            let refusal = if !core {
                let found = mode.as_deref().unwrap_or(AUTHORITY_MODE_LEGACY);
                Some(format!(
                    "online volume resize on node {node} requires explicit 'core-managed' \
                         authority with no legacy fallback; found '{found}'"
                ))
            } else if !advertised {
                Some(format!(
                    "online-volume-resize capability is not durably advertised by owning \
                         node {node}; refusing online volume resize before journaling"
                ))
            } else {
                None
            };
            (mode, core, advertised, refusal)
        }
    };

    // Durable attachment identity (read-only resolution; malformed identity
    // fails closed in the gate instead of turning the read route into a 500).
    let mut attachment_id: Option<String> = None;
    let mut identity_refusal: Option<String> = None;
    if !attached_vm_id.is_empty() {
        match chv_controlplane_store::resolve_attached_storage_attachment_id(
            &state.pool,
            attached_vm_id,
            volume_id,
        )
        .await
        {
            Ok(resolved) => attachment_id = resolved,
            Err(chv_controlplane_store::StoreError::InvalidConfiguration { reason }) => {
                identity_refusal = Some(format!(
                    "volume {volume_id} durable attachment identity for VM {attached_vm_id} is \
                     invalid: {reason}"
                ));
            }
            Err(error) => {
                return Err(BffError::Internal(format!(
                    "failed to resolve durable attachment identity for volume {volume_id}: {error}"
                )));
            }
        }
    }

    let mut scope_refusal: Option<String> = None;
    if !chv_common::is_safe_id(volume_id) {
        set_first_refusal(
            &mut scope_refusal,
            format!("online volume resize requires a safe volume id, got '{volume_id}'"),
        );
    }
    if input.volume_kind != "data" {
        set_first_refusal(
            &mut scope_refusal,
            format!(
                "online resize requires a standalone volume_kind 'data' (volume {volume_id} has \
                 '{}')",
                if input.volume_kind.is_empty() {
                    "unknown"
                } else {
                    input.volume_kind
                }
            ),
        );
    }
    let backend_class = normalize_storage_class(if input.storage_class.trim().is_empty() {
        "local"
    } else {
        input.storage_class
    });
    if backend_class != "local" {
        set_first_refusal(
            &mut scope_refusal,
            format!(
                "online resize only qualifies backend class 'local', got '{backend_class}' for \
                 volume {volume_id}"
            ),
        );
    }
    if !input.export_ref.trim().is_empty() {
        set_first_refusal(
            &mut scope_refusal,
            format!(
                "online local volume resize refuses volume {volume_id} because it carries \
                 durable export provenance"
            ),
        );
    }
    let declared_image_type = input.image_type.trim();
    if declared_image_type.is_empty() {
        set_first_refusal(
            &mut scope_refusal,
            format!(
                "online local volume resize only qualifies image_type 'raw', got empty for \
                 volume {volume_id}"
            ),
        );
    } else {
        match normalize_declared_image_type(declared_image_type) {
            Ok("raw") => {}
            Ok(other) => set_first_refusal(
                &mut scope_refusal,
                format!(
                    "online local volume resize only qualifies image_type 'raw', got '{other}' for \
                     volume {volume_id}"
                ),
            ),
            Err(reason) => set_first_refusal(
                &mut scope_refusal,
                format!("volume {volume_id} has invalid durable image_type: {reason}"),
            ),
        }
    }
    if !chv_common::is_safe_id(input.owner_id) {
        set_first_refusal(
            &mut scope_refusal,
            format!("volume {volume_id} has no safe durable owner provenance"),
        );
    }
    match input.capacity_bytes {
        Some(bytes) if bytes > 0 && bytes <= MAX_VOLUME_BYTES => {}
        _ => set_first_refusal(
            &mut scope_refusal,
            format!(
                "volume {volume_id} requires an observed positive capacity within the 64 TiB \
                 ceiling"
            ),
        ),
    }
    if input.desired_generation <= 0 {
        set_first_refusal(
            &mut scope_refusal,
            format!("volume {volume_id} requires a positive desired_generation"),
        );
    }
    if let Some(owner) = resize_operation_id.as_deref() {
        set_first_refusal(
            &mut scope_refusal,
            format!("volume {volume_id} already has an in-flight resize operation {owner}"),
        );
    } else if resize_to_bytes.is_some() {
        set_first_refusal(
            &mut scope_refusal,
            format!("volume {volume_id} already has a pending resize marker"),
        );
    }
    if attached_vm_id.is_empty() {
        set_first_refusal(
            &mut scope_refusal,
            format!(
                "online volume resize refuses detached volume {volume_id}; durable attachment \
                 ownership is required"
            ),
        );
    } else if let Some(reason) = identity_refusal {
        set_first_refusal(&mut scope_refusal, reason);
    } else if !chv_common::is_safe_id(attached_vm_id) {
        set_first_refusal(
            &mut scope_refusal,
            format!("volume {volume_id} has unsafe attached VM id '{attached_vm_id}'"),
        );
    } else {
        match attachment_id.as_deref() {
            None => set_first_refusal(
                &mut scope_refusal,
                format!(
                    "online resize could not resolve a durable attachment identity for volume \
                     {volume_id} on VM {attached_vm_id}"
                ),
            ),
            Some(resolved) if !chv_common::is_safe_id(resolved) => set_first_refusal(
                &mut scope_refusal,
                format!("volume {volume_id} durable attachment identity is not a safe identifier"),
            ),
            Some(resolved) if resolved == volume_id => set_first_refusal(
                &mut scope_refusal,
                format!(
                    "online resize requires a durable attachment_id distinct from volume id \
                     '{volume_id}' (legacy pointer-only attachment identity is not eligible)"
                ),
            ),
            Some(_) => {}
        }
    }

    // Strict CP-mirroring Running check plus durable placement of the attached
    // VM on the volume's owning node. The authoritative VM node is
    // `COALESCE(vm_desired_state.target_node_id, vms.node_id)` from live_vms;
    // missing/empty/mismatched placement fails closed (mirrors CP admission).
    let mut vm_refusal: Option<String> = None;
    let mut vm_running = false;
    let mut vm_on_volume_node = false;
    let normalize_state = |value: Option<&str>| {
        value
            .map(|state| state.trim().to_ascii_lowercase())
            .filter(|state| !state.is_empty())
    };
    if attached_vm_id.is_empty() {
        set_first_refusal(
            &mut vm_refusal,
            format!(
                "online volume resize refuses detached volume {volume_id}; durable attachment \
                 ownership is required"
            ),
        );
    } else if !chv_common::is_safe_id(attached_vm_id) {
        set_first_refusal(
            &mut vm_refusal,
            format!("volume {volume_id} has unsafe attached VM id '{attached_vm_id}'"),
        );
    } else if input.attached_vm_present.map(str::trim) != Some(attached_vm_id) {
        set_first_refusal(
            &mut vm_refusal,
            format!(
                "attached VM {attached_vm_id} was not found or has been deleted; online resize \
                 requires a live VM proven Running"
            ),
        );
    } else {
        let attached_vm_node = input
            .attached_vm_node_id
            .filter(|node| !node.trim().is_empty());
        if attached_vm_node.is_none() {
            set_first_refusal(
                &mut vm_refusal,
                format!(
                    "attached VM {attached_vm_id} has no durable placement node; online resize \
                     requires the VM durably placed on owning node {}",
                    node_trimmed.unwrap_or("<unknown>")
                ),
            );
        } else if attached_vm_node != node_trimmed {
            set_first_refusal(
                &mut vm_refusal,
                format!(
                    "attached VM {attached_vm_id} is durably placed on node {:?} but volume \
                     {volume_id} is owned by node {}; online resize requires the VM on the \
                     volume owning node",
                    attached_vm_node.unwrap_or(""),
                    node_trimmed.unwrap_or("<unknown>")
                ),
            );
        } else {
            vm_on_volume_node = true;
        }
        if normalize_state(input.attached_desired_power_state).is_none() {
            set_first_refusal(
                &mut vm_refusal,
                format!(
                    "attached VM {attached_vm_id} is unobserved; online resize requires explicit \
                     desired and observed power state Running"
                ),
            );
        } else if normalize_state(input.attached_desired_power_state).as_deref() != Some("running")
        {
            set_first_refusal(
                &mut vm_refusal,
                format!(
                    "attached VM {attached_vm_id} must be Running in both desired and observed \
                     state for online resize (desired_power_state={:?}, \
                     observed_power_state={:?})",
                    input.attached_desired_power_state, input.attached_observed_power_state
                ),
            );
        } else {
            match normalize_state(input.attached_observed_power_state).as_deref() {
                None | Some("unknown") => set_first_refusal(
                    &mut vm_refusal,
                    format!(
                        "attached VM {attached_vm_id} is unobserved; online resize requires \
                         explicit desired and observed power state Running"
                    ),
                ),
                Some("running") => vm_running = true,
                Some(_) => set_first_refusal(
                    &mut vm_refusal,
                    format!(
                        "attached VM {attached_vm_id} must be Running in both desired and observed \
                         state for online resize (desired_power_state={:?}, \
                         observed_power_state={:?})",
                        input.attached_desired_power_state, input.attached_observed_power_state
                    ),
                ),
            }
        }
    }

    let scope_eligible = scope_refusal.is_none();
    let supported =
        core_managed_authority && capability && scope_eligible && vm_running && vm_on_volume_node;
    let refusal_reason = if supported {
        None
    } else {
        authority_refusal.or(scope_refusal).or(vm_refusal)
    };
    let gate = json!({
        "capability": capability,
        "capability_name": ONLINE_VOLUME_RESIZE_CAPABILITY,
        "authority_mode": authority_mode,
        "core_managed_authority": core_managed_authority,
        "scope_eligible": scope_eligible,
        "vm_running": vm_running,
        "pending_resize": pending_resize,
        "supported": supported,
        "refusal_reason": refusal_reason,
    });

    Ok(OnlineResizeProjection {
        attachment_id,
        resize_operation_id,
        resize_to_bytes,
        gate,
    })
}

pub async fn get_volume(
    crate::auth::BearerToken(_claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    let volume_id = payload
        .get("volume_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing volume_id".into()))?;

    let row = sqlx::query_as::<_, VolumeSummaryRow>(
        r#"
        SELECT
            v.volume_id,
            v.display_name AS name,
            v.node_id,
            COALESCE(vos.health_status, 'unknown') AS health,
            CASE WHEN v.capacity_bytes IS NULL THEN ''
                 WHEN v.capacity_bytes >= 1073741824 THEN printf('%.1f GiB', CAST(v.capacity_bytes AS REAL)/1073741824.0)
                 WHEN v.capacity_bytes >= 1048576 THEN printf('%.1f MiB', CAST(v.capacity_bytes AS REAL)/1048576.0)
                 WHEN v.capacity_bytes >= 1024 THEN printf('%.1f KiB', CAST(v.capacity_bytes AS REAL)/1024.0)
                 ELSE printf('%d B', v.capacity_bytes) END AS size,
            v.capacity_bytes,
            COALESCE(vds.desired_status, vos.runtime_status, 'Unknown') AS status,
            COALESCE(vds.desired_generation, 0) AS desired_generation,
            COALESCE(vds.attached_vm_id, '') AS attached_vm_id,
            COALESCE(vms.display_name, '') AS attached_vm_name,
            COALESCE(vds.device_name, '') AS device_name,
            COALESCE(vds.read_only, false) AS read_only,
            COALESCE(v.volume_kind, '') AS volume_kind,
            COALESCE(v.storage_class, '') AS storage_class,
            v.image_type,
            v.migratable,
            COALESCE(v.owner_id, '') AS owner_id,
            COALESCE(v.export_ref, '') AS export_ref,
            vds.resize_operation_id AS resize_operation_id,
            vds.resize_to_bytes AS resize_to_bytes,
            vms.vm_id AS attached_vm_present,
            COALESCE(avds.target_node_id, vms.node_id) AS attached_vm_node_id,
            avds.desired_power_state AS attached_desired_power_state,
            avos.observed_power_state AS attached_observed_power_state,
            v.max_bytes_per_sec,
            v.max_iops,
            v.max_bytes_burst,
            v.max_iops_burst,
            COALESCE(
                (SELECT operation_type FROM operations
                 WHERE resource_kind = 'volume' AND resource_id = v.volume_id
                 ORDER BY requested_at DESC LIMIT 1),
                ''
            ) AS last_task
        -- #887: a succeeded-delete tombstone is gone from operator surfaces; the
        -- physical row stays readable by the delete route for idempotent
        -- replay (DP1), but not by this projection.
        FROM live_volumes v
        LEFT JOIN volume_desired_state vds ON v.volume_id = vds.volume_id
        LEFT JOIN live_vms vms ON vds.attached_vm_id = vms.vm_id
        LEFT JOIN vm_desired_state avds ON avds.vm_id = vds.attached_vm_id
        LEFT JOIN vm_observed_state avos ON avos.vm_id = vds.attached_vm_id
        LEFT JOIN volume_observed_state vos ON v.volume_id = vos.volume_id
        WHERE v.volume_id = $1
        "#,
    )
    .bind(volume_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to get volume: {}", e)))?;

    match row {
        Some(r) => {
            let online_resize = project_online_resize(
                &state,
                OnlineResizeProjectionInput {
                    volume_id: &r.volume_id,
                    node_id: r.node_id.as_deref(),
                    owner_id: &r.owner_id,
                    volume_kind: &r.volume_kind,
                    storage_class: &r.storage_class,
                    image_type: &r.image_type,
                    export_ref: &r.export_ref,
                    capacity_bytes: r.capacity_bytes,
                    desired_generation: r.desired_generation,
                    attached_vm_id: &r.attached_vm_id,
                    attached_vm_present: r.attached_vm_present.as_deref(),
                    attached_vm_node_id: r.attached_vm_node_id.as_deref(),
                    attached_desired_power_state: r.attached_desired_power_state.as_deref(),
                    attached_observed_power_state: r.attached_observed_power_state.as_deref(),
                    resize_operation_id: r.resize_operation_id.as_deref(),
                    resize_to_bytes: r.resize_to_bytes,
                },
            )
            .await?;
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
                WHERE resource_kind = 'volume' AND resource_id = $1
                ORDER BY requested_at DESC
                LIMIT 5
                "#,
            )
            .bind(volume_id)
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

            Ok(Json(json!({
                "summary": {
                    "volume_id": r.volume_id,
                    "name": r.name,
                    "node_id": r.node_id,
                    "health": r.health,
                    "size": r.size,
                    "capacity_bytes": r.capacity_bytes,
                    "status": r.status,
                    "desired_generation": r.desired_generation,
                    "attached_vm_id": r.attached_vm_id,
                    "attached_vm_name": r.attached_vm_name,
                    "device_name": r.device_name,
                    "read_only": r.read_only,
                    "volume_kind": r.volume_kind,
                    "storage_class": r.storage_class,
                    "image_type": r.image_type,
                    "migratable": r.migratable,
                    // #1203: additive default-off online-resize evidence.
                    "attachment_id": online_resize.attachment_id,
                    "resize_operation_id": online_resize.resize_operation_id,
                    "resize_to_bytes": online_resize.resize_to_bytes,
                    "online_resize_gate": online_resize.gate,
                    "last_task": r.last_task,
                    "qos": disk_qos_json(
                        r.max_bytes_per_sec,
                        r.max_iops,
                        r.max_bytes_burst,
                        r.max_iops_burst,
                    ),
                    "recent_tasks": tasks_json,
                }
            })))
        }
        None => Err(BffError::NotFound(format!(
            "volume {} not found",
            volume_id
        ))),
    }
}

/// The DP3 capacity ceiling: 64 TiB — now the single shared constant
/// (`chv_hypervisor_api::resources::MAX_VOLUME_BYTES`, beside
/// `BACKEND_CLASSES` in the shared-vocabulary home; the #513 PR 3
/// consolidation — previously a BFF-local literal here). The
/// GiB-denominated create surfaces (`handlers/vms.rs`,
/// `handlers/templates.rs`) derive their `MAX_VOLUME_SIZE_GB` from the
/// same definition.
const MAX_VOLUME_BYTES: i64 = chv_hypervisor_api::resources::MAX_VOLUME_BYTES;

/// #513 PR 2 (the adopted design's DP1/DP3–DP8): the standalone
/// volume-create route — the first production producer of the PR 1
/// `CreateVolume` dispatch carrier (#523). Journaling is BFF-direct,
/// mirroring `POST /v1/vms` (DP1): `volumes` + `volume_desired_state`
/// (`desired_status 'Pending'`, `attached_vm_id` NULL — the volume is
/// born standalone) + `operations` (`'CreateVolume'`/`'Accepted'`, the
/// arm PR 1 landed) in one `BEGIN IMMEDIATE` transaction, after every
/// accept-time check has passed. Every check runs BEFORE the
/// transaction, so a rejection journals zero rows — the #378/#516
/// discipline.
///
/// Accept-time checks, in order: operator-or-admin tier; the DP4/DP3
/// reserved-key rejections (`attached_vm_id` names the mutate-attach
/// path, `seed_image_ref` is not supported); display-name validation;
/// required `node_id` (DP3 — no first-enrolled-node default: silent
/// placement of storage is worse than silent placement of a VM);
/// positive `capacity_bytes` within the 64 TiB ceiling (DP3); the
/// `storage_class` vocabulary against the one shared list (DP5); the
/// node-capability check via the shared
/// `NodeRepository::node_storage_class_rejection` composition (DP5 —
/// fails OPEN on unreported nodes, byte-exactly the lifecycle
/// semantics); the core-managed rejection (DP7, the #378 mirror — the
/// provisioning RPC is a legacy-path stord side effect, and on a
/// core-managed node the single writer is Core); then the quota
/// enforcement with the storage column (DP6) inside the transaction,
/// where it runs before any INSERT so a rejection still journals
/// nothing.
///
/// Ownership (DP6, the #386 lesson): the `volumes` row is stamped
/// `owner_id = claims.sub` — an unstamped volume is admin-only via
/// `require_volume_owner`, locking its own creator out of mutating it.
///
/// Wire translation happens at the existing seam: this route journals
/// `storage_class` verbatim; the orchestrator/node_client resolves it
/// to `backend_class` on dispatch (PR 1's carrier). NULL class is
/// journaled as NULL and dispatches as local — never materialized.
pub async fn create_volume(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    Extension(correlation_id): Extension<Option<String>>,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;

    // DP4: `attached_vm_id` is reserved, NOT accepted, in v1 — a
    // payload carrying it gets a loud 400 naming the mutate-attach
    // path (the #372 `--vlan` lesson: a reserved key is never
    // silently dropped). A JSON `null` is semantically absent, same
    // as the blank-storage_class convention.
    if let Some(value) = payload.get("attached_vm_id") {
        if !value.is_null() {
            return Err(BffError::BadRequest(
                "attached_vm_id is not accepted at create time (v1 creates standalone volumes \
                 only): create the volume first, then attach it via POST /v1/volumes/mutate \
                 with action 'attach' and vm_id"
                    .into(),
            ));
        }
    }

    // DP3: `seed_image_ref` is deferred and rejected at accept if ever
    // sent — there is no seed path for standalone volumes (the LVM
    // open path refuses `seed_from` by design).
    if let Some(value) = payload.get("seed_image_ref") {
        if !value.is_null() {
            return Err(BffError::BadRequest(
                "seed_image_ref is not supported for volume create".into(),
            ));
        }
    }

    // `name` + `display_name` alias, validated by the shared VM-create
    // rule (the name is interpolated into volume names/paths — the
    // same traversal guard).
    let display_name = payload
        .get("display_name")
        .and_then(|v| v.as_str())
        .or_else(|| payload.get("name").and_then(|v| v.as_str()))
        .ok_or_else(|| BffError::BadRequest("missing name/display_name".into()))?
        .to_string();
    if !super::vms::is_valid_display_name(&display_name) {
        return Err(BffError::BadRequest(
            "display_name must match ^[A-Za-z0-9 ._-]{1,64}$".into(),
        ));
    }

    // DP3: `node_id` is REQUIRED — standalone volumes have no VM to
    // place them, and no first-enrolled-node default (silent placement
    // of storage is worse than silent placement of a VM).
    let node_id = payload
        .get("node_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            BffError::BadRequest("missing node_id (standalone volume create requires an explicit placement node; there is no default)".into())
        })?
        .to_string();

    // DP3: positive `capacity_bytes`, bounded by the 64 TiB ceiling
    // (the `MAX_VOLUME_SIZE_GB` discipline). The agent's create
    // handler opens WITH the size (create-on-open), so a non-positive
    // capacity can never provision — and the orchestrator arm refuses
    // it at dispatch; this is the accept-time half.
    let capacity_bytes = payload
        .get("capacity_bytes")
        .and_then(|v| v.as_i64())
        .ok_or_else(|| BffError::BadRequest("missing capacity_bytes".into()))?;
    if capacity_bytes <= 0 || capacity_bytes > MAX_VOLUME_BYTES {
        return Err(BffError::BadRequest(format!(
            "capacity_bytes must be between 1 and {} (64 TiB)",
            MAX_VOLUME_BYTES
        )));
    }

    // DP5: the optional `storage_class`, validated against the one
    // shared list (`chv_hypervisor_api::resources`), never a local
    // copy — the exact `POST /v1/vms` arm. Absent (or blank) means
    // NULL in `volumes.storage_class` = local; the string "local" is
    // only stored when the caller names it explicitly; aliases reject
    // here. Journaled verbatim — the → backend_class translation is
    // the orchestrator/node_client seam, not the BFF's.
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

    // E07: portable export linkage. Blank/omitted is the legacy NULL
    // column; a non-blank value opts this volume into registry-based
    // resolution and is valid only on the nfs class.
    let export_ref = parse_export_ref(&payload)?;
    require_export_ref_for_nfs(export_ref.as_deref(), storage_class.as_deref())?;

    // ADR-031 §2: an `nfs` volume is owned by `legacy-stord`. The owner
    // is authoritative and is never inferred from the class, but the
    // class and owner are both fixed here, so a request that names `nfs`
    // with any other owner (`storage_owner = volvisor`) is a client
    // error — never a silent re-route to the legacy path. Absent or
    // blank `storage_owner` means the fixed pair (legacy-stord).
    if storage_class.as_deref() == Some("nfs") {
        if let Some(owner) = payload.get("storage_owner") {
            let owner = owner
                .as_str()
                .ok_or_else(|| BffError::BadRequest("storage_owner must be a string".into()))?;
            let owner = owner.trim();
            if !owner.is_empty() && owner != "legacy-stord" {
                return Err(BffError::BadRequest(format!(
                    "storage_owner '{owner}' cannot own an nfs volume: nfs volumes are \
                     legacy-stord, and the pair is never silently re-routed"
                )));
            }
        }
    }

    // E07.2b: image format and migratability (ADR-031 §3). The same
    // `raw|qcow2` vocabulary stord's `NfsLocatorSpec` validates. Absent,
    // null, or blank `image_type` defaults to raw; absent/null
    // `migratable` defaults to TRUE — the API default for new volumes
    // (the migration backfill's false is for legacy rows only). A
    // migratable volume must be raw: two hosts cannot share qcow2.
    let image_type = match payload.get("image_type") {
        None => "raw".to_string(),
        Some(value) if value.is_null() => "raw".to_string(),
        Some(value) => {
            let raw = value
                .as_str()
                .ok_or_else(|| BffError::BadRequest("image_type must be a string".into()))?;
            match raw.trim() {
                "" => "raw".to_string(),
                "raw" => "raw".to_string(),
                "qcow2" => "qcow2".to_string(),
                other => {
                    return Err(BffError::BadRequest(format!(
                        "unknown image_type '{other}': must be one of raw, qcow2"
                    )));
                }
            }
        }
    };
    let migratable = match payload.get("migratable") {
        None => true,
        Some(value) if value.is_null() => true,
        Some(value) => value.as_bool().ok_or_else(|| {
            BffError::BadRequest("migratable must be a boolean (true or false)".into())
        })?,
    };
    if migratable && image_type == "qcow2" {
        return Err(BffError::BadRequest(
            "a migratable volume must be raw because two hosts cannot share a qcow2 image; \
             set image_type 'raw' or migratable false"
                .into(),
        ));
    }

    // #1258: optional per-volume disk QoS. Persisted on the volume row and
    // carried into VM create/attach disk payloads; applied when a disk is
    // created or newly attached. For an existing attached disk, changes take
    // effect only after detach/re-attach or VM recreation/new attachment.
    let qos = parse_disk_qos(payload.get("qos"), "qos")?;

    // Both node checks and the authority resolution share one NodeId
    // parse. A malformed node_id cannot name an explicitly qualified node,
    // so it fails closed before any journal write.
    let node = chv_controlplane_types::domain::NodeId::new(node_id.clone())
        .map_err(|e| BffError::BadRequest(format!("invalid node_id: {e}")))?;
    // DP5 (#516): the node-capability check — the single shared
    // composition the lifecycle RPC uses, fired BEFORE the
    // transaction so a rejection journals nothing. Fails OPEN on a
    // node that never reported classes (stord's own backend
    // validation at the open is the backstop); a classless request
    // (NULL = local) rejects on an LVM-only node, same as vm
    // create.
    if let Some(reason) = state
        .node_repo
        .node_storage_class_rejection(&node, storage_class.as_deref(), "volume create")
        .await?
    {
        tracing::warn!(%node_id, class = ?storage_class, "create_volume: rejecting storage class the node does not offer");
        return Err(BffError::BadRequest(reason));
    }

    // Row 1 authority resolution: explicit `core-managed` enters the
    // local-qualified Core create path; `legacy` keeps the direct-stord
    // path. Missing/NULL authority fails OPEN as legacy to preserve the
    // pre-#378 contract for existing deployments whose inventory has not
    // reported a mode. Explicit `core-native`/unknown values fail closed.
    // Core-managed create is qualified for backend class `local` only
    // (which includes an absent/NULL class) and raw format only; every
    // non-local class (`lvm`, `ceph`, `iscsi`, `nfs`) remains
    // legacy-only and is refused before any journal/desired-state row.
    let mode = state.node_repo.get_authority_mode(&node).await?;
    let authority = match mode.as_deref() {
        None | Some(chv_controlplane_store::AUTHORITY_MODE_LEGACY) => {
            chv_controlplane_store::AUTHORITY_MODE_LEGACY
        }
        Some(chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED) => {
            let qualified_class = storage_class.as_deref().unwrap_or("local");
            if qualified_class != "local" {
                tracing::warn!(
                    %node_id,
                    storage_class = %qualified_class,
                    "create_volume: rejecting non-local class on core-managed node"
                );
                return Err(BffError::BadRequest(format!(
                    "volume create on core-managed nodes only qualifies storage_class \
                     'local' (absent or explicit), got '{qualified_class}'; non-local \
                     classes remain legacy-only"
                )));
            }
            if image_type != "raw" {
                tracing::warn!(
                    %node_id,
                    %image_type,
                    "create_volume: rejecting non-raw image_type on core-managed node"
                );
                return Err(BffError::BadRequest(format!(
                    "volume create on core-managed nodes only qualifies image_type 'raw', \
                     got '{image_type}'; qcow2 provisioning is not supported by the local \
                     Core create path"
                )));
            }
            if export_ref.is_some() {
                return Err(BffError::BadRequest(
                    "volume create on core-managed nodes must not carry an NFS export_ref".into(),
                ));
            }
            chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED
        }
        other => {
            tracing::warn!(
                %node_id,
                authority = ?other,
                "create_volume: rejecting unsupported node authority"
            );
            return Err(BffError::BadRequest(format!(
                "volume create on node {node_id} requires 'legacy' or 'core-managed' \
                 authority (missing/NULL fails open to legacy), found {}",
                other.unwrap_or("<missing>")
            )));
        }
    };
    // Persist the acceptance authority in the durable operation row so CP
    // dispatch can refuse a replay after the node's mode changes rather than
    // silently downgrading/upgrading an already-accepted create.
    let authority_marker = format!(
        "{}{authority}",
        chv_controlplane_store::VOLUME_CREATE_AUTHORITY_PREFIX
    );

    // E07.2b/E07: an explicit `nfs` class additionally requires fresh,
    // eligible, and still-advertised export facts. A linked volume uses
    // the registry's canonical-identity resolver directly: the legacy
    // gate compares UID/GID by mount path and would falsely refuse a
    // portable export merely because another export shares that path.
    // An unlinked volume keeps the legacy gate unchanged. Fail closed
    // (503) BEFORE the transaction so a rejection journals nothing.
    // Core-managed non-local classes were already refused above, so this
    // fact resolution remains legacy-only.
    if storage_class.as_deref() == Some("nfs") {
        if let Some(export_ref) = export_ref.as_deref() {
            chv_controlplane_store::StorageExportRepository::new(state.pool.clone())
                .resolve_for_node(export_ref, &node, "volume create")
                .await
                .map_err(export_resolve_error)?;
        } else if let Some(reason) = state
            .node_repo
            .node_nfs_placement_rejection(&node, "volume create")
            .await?
        {
            tracing::warn!(%node_id, "create_volume: rejecting nfs placement without eligible facts");
            return Err(nfs_placement_error(reason));
        }
    }

    // BEGIN IMMEDIATE (the create_vm discipline): acquire SQLite's
    // RESERVED lock at tx start, serializing concurrent writers and
    // closing the quota-check TOCTOU window.
    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin transaction: {}", e)))?;

    // cluster-1.0 E02: a tombstoned node can never provision the volume, so
    // refuse before consuming quota or writing any row. BEGIN IMMEDIATE makes
    // this check atomic with node removal.
    let node_removed_at: Option<Option<String>> =
        sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = ?")
            .bind(&node_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| BffError::Internal(format!("failed to check node: {}", e)))?;
    if matches!(node_removed_at, Some(Some(_))) {
        return Err(BffError::ClusterApi {
            status: 404,
            code: "NODE_NOT_FOUND".into(),
            message: format!("node {node_id} was removed; cannot create a volume on it"),
        });
    }

    // E07: repeat the linked resolution on the transaction's own
    // connection so a registry disable/delete racing the pre-check cannot
    // leave a portable volume pointing at an unusable export.
    if let Some(export_ref) = export_ref.as_deref() {
        let node = chv_controlplane_types::domain::NodeId::new(node_id.clone())
            .map_err(|e| BffError::BadRequest(format!("invalid node_id: {e}")))?;
        chv_controlplane_store::StorageExportRepository::resolve_for_node_on(
            &mut tx,
            export_ref,
            &node,
            "volume create",
        )
        .await
        .map_err(export_resolve_error)?;
    }

    // DP6: quota enforcement with the storage column — the first
    // direct storage-quota consumer outside VM creates
    // (`vm_count_delta = 0`: no VM is created). Inside the
    // transaction, before any INSERT, so a rejection journals nothing.
    super::vms::enforce_user_quota(&mut tx, &claims.sub, 0, 0, capacity_bytes, 0).await?;

    // DP3: server-minted id (no client-supplied volume_id — the clone
    // path's caller-supplied id exists for replay semantics this
    // surface doesn't need).
    let volume_id = chv_common::gen_resource_id();
    ticket.set_resource(Some("volume"), Some(&volume_id));
    let operation_id = correlation_id.unwrap_or_else(chv_common::gen_resource_id);
    let requested_by = claims.sub.clone();
    tracing::info!(%volume_id, %operation_id, %node_id, "create_volume: generated IDs, continuing transaction");

    // DP6 (#386): stamp owner_id — an unstamped volume is admin-only
    // via require_volume_owner, locking its own creator out. DP8:
    // volume_kind 'data' — the one query that distinguishes data
    // volumes from boot disks on the retention boundary (there is no
    // delete). storage_class NULL when the caller did not name a
    // class (the historical row shape).
    sqlx::query(
        r#"
        INSERT INTO volumes (volume_id, node_id, display_name, owner_id, capacity_bytes, volume_kind, storage_class, image_type, migratable, export_ref, max_bytes_per_sec, max_iops, max_bytes_burst, max_iops_burst, updated_at)
        VALUES (?, ?, ?, ?, ?, 'data', ?, ?, ?, ?, ?, ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'))
        "#,
    )
    .bind(&volume_id)
    .bind(&node_id)
    .bind(&display_name)
    .bind(&claims.sub)
    .bind(capacity_bytes)
    .bind(&storage_class)
    .bind(&image_type)
    .bind(migratable)
    .bind(&export_ref)
    .bind(qos.and_then(|qos| qos.max_bytes_per_sec))
    .bind(qos.and_then(|qos| qos.max_iops))
    .bind(qos.and_then(|qos| qos.max_bytes_burst))
    .bind(qos.and_then(|qos| qos.max_iops_burst))
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to insert volume: {}", e)))?;

    // DP4: the volume is born standalone — `desired_status 'Pending'`,
    // `attached_vm_id` NULL, no device name. The orchestrator's
    // `CreateVolume` arm claims this row's volume by resource_id and
    // dispatches the provisioning open at generation 1.
    //
    // #972: initial resource creation writes generation 1. The volume_id is
    // new, so there is no prior intent to order against; generations are
    // scoped per resource and later mutations reserve from the durable
    // sequence.
    sqlx::query(
        r#"
        INSERT INTO volume_desired_state (volume_id, desired_generation, desired_status, requested_by, attached_vm_id, device_name, read_only, requested_at, updated_at)
        VALUES (?, 1, 'Pending', ?, NULL, NULL, 0, strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))
        "#,
    )
    .bind(&volume_id)
    .bind(&requested_by)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to insert volume_desired_state: {}", e)))?;

    // The Accepted operation the PR 1 arm dispatches. resource_kind
    // 'volume' (lowercase) — the BFF's volume display surfaces read
    // that exact spelling, and the orchestrator's claim query resolves
    // the node by resource_id regardless of kind.
    let idempotency_key = format!("create-volume-{}", volume_id);
    sqlx::query(
        r#"
        INSERT INTO operations (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, requested_by, desired_generation, correlation_id, requested_at, created_at, updated_at)
        VALUES (?, ?, 'volume', ?, 'CreateVolume', 'Accepted', ?, 1, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))
        "#,
    )
    .bind(&operation_id)
    .bind(&idempotency_key)
    .bind(&volume_id)
    .bind(&requested_by)
    .bind(&authority_marker)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to insert operation: {}", e)))?;

    // #706: the mutation and its audit evidence share this commit.
    commit_adopted_mutation(tx, ticket.as_ref()).await?;

    tracing::info!(%volume_id, "create_volume: transaction committed successfully");
    state.cache.invalidate("volumes:").await;
    state.cache.invalidate("overview").await;
    Ok(Json(json!({
        "accepted": true,
        "task_id": operation_id,
        "volume_id": volume_id,
        "summary": format!("Creating volume '{}'", display_name),
        "next_refresh_path": format!("/api/v1/tasks/{}", operation_id),
    })))
}

pub async fn mutate_volume(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let volume_id = payload
        .get("volume_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing volume_id".into()))?
        .to_string();
    ticket.set_resource(Some("volume"), Some(&volume_id));

    let action = payload
        .get("action")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing action".into()))?
        .to_string();
    if action == "update_qos" {
        return update_volume_qos(&claims, &state, &ticket, &volume_id, &payload).await;
    }
    let force = payload
        .get("force")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let resize_bytes = payload.get("resize_bytes").and_then(|v| v.as_u64());
    let expected_generation = match payload.get("expected_generation") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.as_u64().filter(|value| *value > 0).ok_or_else(|| {
            BffError::BadRequest(
                "expected_generation must be a positive integer for volume resize".into(),
            )
        })?),
    };
    let vm_id = payload
        .get("vm_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let (online, attachment_id) = if action == "resize" {
        parse_resize_online_fields(&payload)?
    } else if action == "attach" {
        // ADR-053 O2b: any online carrier on attach is validated strictly.
        // Offline attach requests without online/attachment_id keep their
        // historical permissive ingress byte-for-byte.
        if payload.get("online").is_some() || payload.get("attachment_id").is_some() {
            parse_attach_online_fields(&payload)?
        } else {
            (false, None)
        }
    } else {
        // ADR-053 O2a/O2b: online fields belong only to resize/attach.
        // Reject them at ingress rather than silently ignoring them on other
        // volume verbs.
        if payload.get("online").is_some() || payload.get("attachment_id").is_some() {
            return Err(BffError::BadRequest(
                "online/attachment_id are only valid for the volume resize or attach actions"
                    .into(),
            ));
        }
        (false, None)
    };

    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|e| BffError::Internal(format!("failed to acquire connection: {}", e)))?;
    require_volume_owner(&mut conn, &volume_id, &claims.sub, claims.role == "admin").await?;
    // #522 DP8: a 'Deleting' volume is terminal for volume verbs.
    require_volume_not_deleting(&mut conn, &volume_id).await?;
    // Do not hold a pool connection across the dispatch: the in-process
    // adapter opens its own transaction, and a single-connection pool
    // (tests, saturated deployments) would otherwise self-block.
    drop(conn);

    let response = state
        .mutations
        .mutate_volume_with_online_and_audit(
            volume_id,
            action,
            force,
            resize_bytes,
            expected_generation,
            vm_id,
            online,
            attachment_id,
            claims.sub,
            ticket.as_ref(),
        )
        .await?;

    state.cache.invalidate("volumes:").await;
    state.cache.invalidate("overview").await;
    Ok(Json(json!({
        "accepted": response.accepted,
        "task_id": response.task_id,
        "volume_id": response.volume_id,
        "summary": response.summary,
    })))
}

/// #1258: update a volume's durable per-disk QoS. QoS is enforced by Cloud
/// Hypervisor token buckets when a disk is created or newly attached; existing
/// attached disks are not rebuilt on start/respawn/reboot, so this mutation
/// changes durable desired state only. For an existing attached disk the new
/// values take effect only after detach/re-attach or VM recreation/new
/// attachment, never live. Audited through the request's outbox ticket in the
/// same transaction as the row update.
async fn update_volume_qos(
    claims: &crate::auth::Claims,
    state: &AppState,
    ticket: &AuditTicket,
    volume_id: &str,
    payload: &Value,
) -> Result<Json<Value>, BffError> {
    let object = payload.as_object().ok_or_else(|| {
        BffError::BadRequest("volume mutate payload must be a JSON object".into())
    })?;
    const ALLOWED: &[&str] = &["volume_id", "action", "qos", "expected_generation"];
    for key in object.keys() {
        if !ALLOWED.contains(&key.as_str()) {
            return Err(BffError::BadRequest(format!(
                "unknown field '{key}' for volume update_qos action"
            )));
        }
    }
    let qos = parse_disk_qos(object.get("qos"), "qos")?;
    let expected_generation = match object.get("expected_generation") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.as_u64().filter(|value| *value > 0).ok_or_else(|| {
            BffError::BadRequest(
                "expected_generation must be a positive integer for volume update_qos".into(),
            )
        })?),
    };
    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin transaction: {}", e)))?;
    require_volume_owner(&mut tx, volume_id, &claims.sub, claims.role == "admin").await?;
    require_volume_not_deleting(&mut tx, volume_id).await?;
    if let Some(expected) = expected_generation {
        let current: Option<i64> = sqlx::query_scalar(
            "SELECT desired_generation FROM volume_desired_state WHERE volume_id = ?",
        )
        .bind(volume_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("failed to read volume generation: {}", e)))?;
        let current = current.ok_or_else(|| {
            BffError::NotFound(format!("volume {} has no desired-state row", volume_id))
        })?;
        if u64::try_from(current).ok() != Some(expected) {
            return Err(BffError::Conflict(format!(
                "expected_generation {expected} does not match volume {volume_id} current generation {current}"
            )));
        }
    }
    let result = sqlx::query(
        "UPDATE volumes SET max_bytes_per_sec = ?, max_iops = ?, max_bytes_burst = ?, \
         max_iops_burst = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
         WHERE volume_id = ?",
    )
    .bind(qos.and_then(|qos| qos.max_bytes_per_sec))
    .bind(qos.and_then(|qos| qos.max_iops))
    .bind(qos.and_then(|qos| qos.max_bytes_burst))
    .bind(qos.and_then(|qos| qos.max_iops_burst))
    .bind(volume_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to update volume QoS: {}", e)))?;
    if result.rows_affected() == 0 {
        return Err(BffError::NotFound(format!(
            "volume {} not found",
            volume_id
        )));
    }
    commit_adopted_mutation(tx, ticket.as_ref()).await?;
    state.cache.invalidate("volumes:").await;
    state.cache.invalidate("overview").await;
    let summary = match qos {
        Some(qos) => format!(
            "Updated QoS for volume '{}': max_bytes_per_sec={:?}, max_iops={:?}, max_bytes_burst={:?}, max_iops_burst={:?} (for an existing attached disk, takes effect only after detach/re-attach or VM recreation/new attachment; never live)",
            volume_id,
            qos.max_bytes_per_sec,
            qos.max_iops,
            qos.max_bytes_burst,
            qos.max_iops_burst
        ),
        None => format!(
            "Cleared QoS for volume '{}' (for an existing attached disk, takes effect only after detach/re-attach or VM recreation/new attachment; never live)",
            volume_id
        ),
    };
    Ok(Json(json!({
        "accepted": true,
        "task_id": "",
        "volume_id": volume_id,
        "summary": summary,
    })))
}

/// ADR-053 O2a: strict resize-action ingress for the additive online carrier.
///
/// Unknown/misspelled fields, malformed types, and partial online intent are
/// refused before any journal or host side effect. `online` is optional and
/// defaults to `false`; `attachment_id` is accepted only with `online = true`
/// and must be a non-empty safe ASCII identifier (never derived here).
fn parse_resize_online_fields(payload: &Value) -> Result<(bool, Option<String>), BffError> {
    let object = payload.as_object().ok_or_else(|| {
        BffError::BadRequest("volume mutate payload must be a JSON object".into())
    })?;
    const ALLOWED: &[&str] = &[
        "volume_id",
        "action",
        "force",
        "resize_bytes",
        "expected_generation",
        "vm_id",
        "online",
        "attachment_id",
    ];
    for key in object.keys() {
        if !ALLOWED.contains(&key.as_str()) {
            return Err(BffError::BadRequest(format!(
                "unknown field '{key}' for volume resize action"
            )));
        }
    }
    if let Some(force) = object.get("force") {
        if !force.is_boolean() {
            return Err(BffError::BadRequest(
                "force must be a boolean for volume resize".into(),
            ));
        }
    }
    if let Some(resize_bytes) = object.get("resize_bytes") {
        if resize_bytes.as_u64().filter(|value| *value > 0).is_none() {
            return Err(BffError::BadRequest(
                "resize_bytes must be a positive integer for volume resize".into(),
            ));
        }
    }
    if let Some(vm_id) = object.get("vm_id") {
        if !vm_id.is_null() && vm_id.as_str().is_none() {
            return Err(BffError::BadRequest(
                "vm_id must be a string for volume resize".into(),
            ));
        }
    }
    let online = match object.get("online") {
        None => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            return Err(BffError::BadRequest(
                "online must be a boolean for volume resize".into(),
            ))
        }
    };
    let attachment_id = match object.get("attachment_id") {
        None => None,
        Some(Value::String(value)) => {
            if value.is_empty() || !chv_common::is_safe_id(value) {
                return Err(BffError::BadRequest(
                    "attachment_id must be a non-empty safe ASCII identifier".into(),
                ));
            }
            Some(value.clone())
        }
        Some(_) => {
            return Err(BffError::BadRequest(
                "attachment_id must be a string for volume resize".into(),
            ))
        }
    };
    match (online, attachment_id.as_deref()) {
        (true, Some(_)) => {}
        (true, None) => {
            return Err(BffError::BadRequest(
                "online volume resize requires a non-empty attachment_id".into(),
            ))
        }
        (false, Some(_)) => {
            return Err(BffError::BadRequest(
                "attachment_id requires online = true on volume resize".into(),
            ))
        }
        (false, None) => {}
    }
    Ok((online, attachment_id))
}

/// ADR-053 O2b: strict attach-action ingress for the additive online carrier.
///
/// Any request carrying `online`/`attachment_id` is parsed strictly: unknown
/// fields, malformed types, partial online intent, missing/unsafe target
/// `vm_id`, or an `attachment_id` derived from `volume_id` fail closed before
/// any journal or host side effect.
fn parse_attach_online_fields(payload: &Value) -> Result<(bool, Option<String>), BffError> {
    let object = payload.as_object().ok_or_else(|| {
        BffError::BadRequest("volume mutate payload must be a JSON object".into())
    })?;
    const ALLOWED: &[&str] = &[
        "volume_id",
        "action",
        "force",
        "vm_id",
        "online",
        "attachment_id",
    ];
    for key in object.keys() {
        if !ALLOWED.contains(&key.as_str()) {
            return Err(BffError::BadRequest(format!(
                "unknown field '{key}' for volume attach action"
            )));
        }
    }
    if let Some(force) = object.get("force") {
        if !force.is_boolean() {
            return Err(BffError::BadRequest(
                "force must be a boolean for volume attach".into(),
            ));
        }
    }
    let volume_id = object
        .get("volume_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| BffError::BadRequest("missing volume_id for volume attach".into()))?;
    let online = match object.get("online") {
        None => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            return Err(BffError::BadRequest(
                "online must be a boolean for volume attach".into(),
            ))
        }
    };
    let attachment_id = match object.get("attachment_id") {
        None => None,
        Some(Value::String(value)) => {
            if value.is_empty() || !chv_common::is_safe_id(value) {
                return Err(BffError::BadRequest(
                    "attachment_id must be a non-empty safe ASCII identifier".into(),
                ));
            }
            Some(value.clone())
        }
        Some(_) => {
            return Err(BffError::BadRequest(
                "attachment_id must be a string for volume attach".into(),
            ))
        }
    };
    match (online, attachment_id.as_deref()) {
        (true, Some(attachment)) => {
            let vm_id = object
                .get("vm_id")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty() && chv_common::is_safe_id(value))
                .ok_or_else(|| {
                    BffError::BadRequest(
                        "online volume attach requires an explicit safe vm_id".into(),
                    )
                })?;
            if !chv_common::is_safe_id(volume_id) {
                return Err(BffError::BadRequest(
                    "online volume attach requires a safe volume_id".into(),
                ));
            }
            if attachment == volume_id {
                return Err(BffError::BadRequest(
                    "online volume attach attachment_id must not be derived from volume_id".into(),
                ));
            }
            if attachment == vm_id {
                return Err(BffError::BadRequest(
                    "online volume attach attachment_id must be distinct from vm_id".into(),
                ));
            }
        }
        (true, None) => {
            return Err(BffError::BadRequest(
                "online volume attach requires a non-empty attachment_id".into(),
            ))
        }
        (false, Some(_)) => {
            return Err(BffError::BadRequest(
                "attachment_id requires online = true on volume attach".into(),
            ))
        }
        (false, None) => {
            if let Some(vm_id) = object.get("vm_id") {
                if !vm_id.is_null() && vm_id.as_str().is_none() {
                    return Err(BffError::BadRequest(
                        "vm_id must be a string for volume attach".into(),
                    ));
                }
            }
        }
    }
    Ok((online, attachment_id))
}

/// cluster-1.0 E08: accept an offline local→nfs volume copy.
///
/// The response is deliberately explicit that this is an offline operation:
/// the volume must be detached before accept, and it stays attached to
/// nothing until the copy verifies and commits. We never claim zero downtime.
pub async fn migrate_volume(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let volume_id = payload
        .get("volume_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing volume_id".into()))?
        .to_string();
    let target_class = payload
        .get("target_class")
        .and_then(|v| v.as_str())
        .unwrap_or("nfs")
        .to_string();
    let expected_generation = payload
        .get("expected_generation")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| BffError::BadRequest("missing expected_generation".into()))?;
    let export_ref = parse_export_ref(&payload)?;

    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|e| BffError::Internal(format!("failed to acquire connection: {}", e)))?;
    require_volume_owner(&mut conn, &volume_id, &claims.sub, claims.role == "admin").await?;
    // #522 DP8: a 'Deleting' volume is terminal for volume verbs.
    require_volume_not_deleting(&mut conn, &volume_id).await?;
    drop(conn);

    let response = state
        .mutations
        .migrate_volume(
            volume_id,
            target_class,
            expected_generation,
            export_ref,
            claims.sub,
        )
        .await?;

    state.cache.invalidate("volumes:").await;
    state.cache.invalidate("overview").await;
    Ok(Json(json!({
        "accepted": response.accepted,
        "task_id": response.task_id,
        "volume_id": response.volume_id,
        "summary": response.summary,
        "offline": true,
        "downtime_notice": "The volume is offline for the duration of the copy. \
            No attach or VM start is allowed until the copy verifies and commits; \
            this is not a zero-downtime operation.",
    })))
}

/// cluster-1.0 E08: read the latest migration row (phase, real byte progress,
/// digests, terminal error). Read-only and cache-free so `--wait` observes the
/// same bytes the reaper/commit decision uses.
pub async fn volume_migration_status(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    let volume_id = payload
        .get("volume_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing volume_id".into()))?
        .to_string();
    let operation_id = match payload.get("operation_id") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let raw = value
                .as_str()
                .ok_or_else(|| BffError::BadRequest("operation_id must be a string".into()))?;
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
    };

    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|e| BffError::Internal(format!("failed to acquire connection: {}", e)))?;
    require_volume_owner(&mut conn, &volume_id, &claims.sub, claims.role == "admin").await?;
    drop(conn);

    let status = state
        .mutations
        .volume_migration_status(volume_id, operation_id)
        .await?;
    Ok(Json(status))
}

pub async fn snapshot_volume(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let volume_id = payload
        .get("volume_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing volume_id".into()))?
        .to_string();
    ticket.set_resource(Some("volume"), Some(&volume_id));

    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|e| BffError::Internal(format!("failed to acquire connection: {}", e)))?;
    require_volume_owner(&mut conn, &volume_id, &claims.sub, claims.role == "admin").await?;
    // #522 DP8: a 'Deleting' volume is terminal for volume verbs.
    require_volume_not_deleting(&mut conn, &volume_id).await?;
    // Do not hold a pool connection across the dispatch: the in-process
    // adapter opens its own transaction, and a single-connection pool
    // (tests, saturated deployments) would otherwise self-block.
    drop(conn);
    let snapshot_name = payload
        .get("snapshot_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing snapshot_name".into()))?
        .to_string();

    let response = state
        .mutations
        .snapshot_volume_with_audit(volume_id, snapshot_name, claims.sub, ticket.as_ref())
        .await?;

    state.cache.invalidate("volumes:").await;
    state.cache.invalidate("overview").await;
    Ok(Json(json!({
        "accepted": response.accepted,
        "task_id": response.task_id,
        "volume_id": response.volume_id,
        "summary": response.summary,
    })))
}

pub async fn restore_volume_snapshot(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let volume_id = payload
        .get("volume_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing volume_id".into()))?
        .to_string();
    ticket.set_resource(Some("volume"), Some(&volume_id));

    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|e| BffError::Internal(format!("failed to acquire connection: {}", e)))?;
    require_volume_owner(&mut conn, &volume_id, &claims.sub, claims.role == "admin").await?;
    // #522 DP8: a 'Deleting' volume is terminal for volume verbs.
    require_volume_not_deleting(&mut conn, &volume_id).await?;
    // Do not hold a pool connection across the dispatch: the in-process
    // adapter opens its own transaction, and a single-connection pool
    // (tests, saturated deployments) would otherwise self-block.
    drop(conn);
    let snapshot_name = payload
        .get("snapshot_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing snapshot_name".into()))?
        .to_string();
    // Row 3: optional caller-observed generation. Absence (or an explicit 0)
    // stays legacy-compatible; malformed values are a caller error and the
    // Core accept path requires a positive value.
    let expected_generation = match payload.get("expected_generation") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(value.as_u64().ok_or_else(|| {
            BffError::BadRequest(
                "expected_generation must be an unsigned integer when supplied".into(),
            )
        })?),
    };

    let response = state
        .mutations
        .restore_volume_snapshot_with_audit(
            volume_id,
            snapshot_name,
            expected_generation,
            claims.sub,
            ticket.as_ref(),
        )
        .await?;

    state.cache.invalidate("volumes:").await;
    state.cache.invalidate("overview").await;
    Ok(Json(json!({
        "accepted": response.accepted,
        "task_id": response.task_id,
        "volume_id": response.volume_id,
        "summary": response.summary,
    })))
}

pub async fn delete_volume_snapshot(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let volume_id = payload
        .get("volume_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing volume_id".into()))?
        .to_string();
    ticket.set_resource(Some("volume"), Some(&volume_id));

    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|e| BffError::Internal(format!("failed to acquire connection: {}", e)))?;
    require_volume_owner(&mut conn, &volume_id, &claims.sub, claims.role == "admin").await?;
    // #522 DP8: a 'Deleting' volume is terminal for volume verbs.
    require_volume_not_deleting(&mut conn, &volume_id).await?;
    // Do not hold a pool connection across the dispatch: the in-process
    // adapter opens its own transaction, and a single-connection pool
    // (tests, saturated deployments) would otherwise self-block.
    drop(conn);
    let snapshot_name = payload
        .get("snapshot_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing snapshot_name".into()))?
        .to_string();
    // Core-managed destructive snapshot deletion is fenced on the
    // caller-observed volume generation. Explicit legacy callers predate this
    // field, so absence is represented by 0 and the lifecycle ignores it for
    // the historical direct-stord path; the Core accept path rejects zero.
    // Malformed values are still a caller error rather than silently becoming
    // "no fence".
    let expected_generation = match payload.get("expected_generation") {
        None | Some(serde_json::Value::Null) => 0,
        Some(value) => value.as_u64().ok_or_else(|| {
            BffError::BadRequest(
                "expected_generation must be an unsigned integer when supplied".into(),
            )
        })?,
    };

    let response = state
        .mutations
        .delete_volume_snapshot_with_audit(
            volume_id,
            snapshot_name,
            expected_generation,
            claims.sub,
            ticket.as_ref(),
        )
        .await?;

    state.cache.invalidate("volumes:").await;
    state.cache.invalidate("overview").await;
    Ok(Json(json!({
        "accepted": response.accepted,
        "task_id": response.task_id,
        "volume_id": response.volume_id,
        "summary": response.summary,
    })))
}

pub async fn clone_volume(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let source_volume_id = payload
        .get("source_volume_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing source_volume_id".into()))?
        .to_string();

    let mut conn = state
        .pool
        .acquire()
        .await
        .map_err(|e| BffError::Internal(format!("failed to acquire connection: {}", e)))?;
    require_volume_owner(
        &mut conn,
        &source_volume_id,
        &claims.sub,
        claims.role == "admin",
    )
    .await?;
    // #522 DP8: a 'Deleting' volume is terminal for volume verbs — the
    // clone SOURCE is the volume whose backing store the destroy
    // removes, so a clone replayed against it is refused.
    require_volume_not_deleting(&mut conn, &source_volume_id).await?;
    // Do not hold a pool connection across the dispatch (see mutate_volume).
    drop(conn);
    let target_volume_id = payload
        .get("target_volume_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing target_volume_id".into()))?
        .to_string();
    // The clone's durable result is the target volume; name it as the
    // request subject before dispatch/refusal.
    ticket.set_resource(Some("volume"), Some(&target_volume_id));

    let response = state
        .mutations
        .clone_volume_with_audit(
            source_volume_id,
            target_volume_id,
            claims.sub,
            ticket.as_ref(),
        )
        .await?;

    state.cache.invalidate("volumes:").await;
    state.cache.invalidate("overview").await;
    Ok(Json(json!({
        "accepted": response.accepted,
        "task_id": response.task_id,
        "volume_id": response.volume_id,
        "summary": response.summary,
    })))
}

/// #990: admin-only audited reclaim of a retained re-dispatched clone
/// target. The route is deliberately not exposed in the UI: it is an
/// operator repair behind an explicit `confirm: true`, and the service
/// probes the node's artifact before the guarded delete.
pub async fn reclaim_clone_target(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_admin(&claims)?;
    let volume_id = payload
        .get("volume_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing volume_id".into()))?
        .to_string();
    // #1017: the route segment is an action word, so the middleware cannot
    // derive the subject from the path. Name the reclaimed volume before the
    // confirm gate and the mutation call, so a refusal still audits the real
    // subject. (The admin gate runs earlier and has no parsed subject.)
    ticket.set_resource(Some("volume"), Some(&volume_id));
    if payload.get("confirm").and_then(|v| v.as_bool()) != Some(true) {
        return Err(BffError::BadRequest(
            "confirm: true is required; the service first probes the target artifact \
             and refuses when it exists or a .part publish is in flight"
                .into(),
        ));
    }

    let response = state
        .mutations
        .reclaim_clone_target_with_audit(volume_id, claims.sub, ticket.as_ref())
        .await?;
    // The reclaim journals its own durable operation; link the audit row to
    // it so the audit trail can be joined back to the state change.
    ticket.set_operation_id(&response.reclaim_operation_id);

    state.cache.invalidate("volumes:").await;
    state.cache.invalidate("overview").await;
    Ok(Json(json!({
        "accepted": true,
        "task_id": response.reclaim_operation_id,
        "volume_id": response.volume_id,
        "node_id": response.node_id,
        "backend_class": response.backend_class,
        "locator": response.locator,
        "probe": {
            "exists": response.exists,
            "part_in_flight": response.part_in_flight,
            "size_bytes": response.size_bytes,
        },
        "removed_rows": [response.volume_id.clone()],
        "reclaim_operation_id": response.reclaim_operation_id,
        "summary": response.summary,
    })))
}

/// #522 PR 2 (the adopted design's DP1/DP5–DP10): the volume-delete
/// route — the first producer of the PR 1 `DeleteVolume` dispatch
/// carrier (#534). The platform's first data-destroying operator
/// surface: after the first accepted delete, operator-visible
/// `lvs`/directory output on the node SHRINKS — real LVs and files are
/// destroyed, irreversibly, by design (the CONTRIBUTING high-risk
/// disclosure; the design doc §7 carries it too).
///
/// Journaling is BFF-direct, mirroring `POST /v1/vms/delete` (DP1): one
/// `BEGIN IMMEDIATE` transaction writing the TOMBSTONE — `UPDATE
/// volume_desired_state SET desired_status = 'Deleting',
/// desired_generation = <reserved>` (the `vms.rs` delete statement,
/// volume-shaped; the generation comes from the #972 durable sequence,
/// not a row-local `+ 1`) — plus an `Accepted` `DeleteVolume` operation
/// (idempotency key `delete-volume-{volume_id}`) that the PR 1
/// orchestrator arm claims and dispatches as the agent's
/// close→destroy→evict. **The `volumes` row is NOT deleted** — two
/// tree facts force the tombstone (the design's DP1): the orchestrator's
/// claim query resolves the dispatch class from the `volumes` row, and
/// clone replay assumes "materialized volume rows are never deleted"
/// (the #979 exception discards only an unmaterialized clone target
/// before any artifact exists). The task surfaces read `operations`
/// directly, so they do not depend on a living `volumes` row.
///
/// Guard order, every rejection journaling zero rows: operator tier;
/// `volume_id` required; existence → 404; then `BEGIN IMMEDIATE`, and
/// inside it (on core-managed nodes the journaled `DeleteVolume` is
/// executed by Core, while legacy nodes keep the direct-stord path —
/// #1080 made standalone data-volume deletion delete-only supported on
/// both; standalone create is qualified only for local raw `data`
/// volumes on core-managed nodes, row 1):
/// ownership (`require_volume_owner`, the #386/#481 gate), the #406
/// idempotent replay (a retried delete replays the recorded outcome
/// BEFORE any guard or mutation can refuse it — the guards below would
/// otherwise 409 against the delete's own in-flight operation), DP6
/// kind gate (`volume_kind = 'data'` only — the gate is also the
/// locator gate: an embedded disk's vm-dir-nested path is one the
/// carrier locator would miss, so a delete would tombstone the row and
/// reclaim nothing), DP5 attached guard (a non-NULL `attached_vm_id`
/// rejects naming the mutate-detach path, no force flag — with the
/// design's refinement that an attachment to a VM whose own
/// `desired_status` is 'Deleting' does NOT count, the `networks.rs`
/// liveness predicate: without it a volume whose VM was deleted could
/// never be deleted, because VM delete never clears volume VDS
/// `attached_vm_id`), and DP7's reference guards (an in-flight
/// operation → 409, a transient condition; an enabled backup schedule
/// naming the volume → 400 naming the schedule, or the worker would
/// keep minting jobs against a destroyed volume).
///
/// DP9's quota release is implicit: the tombstone's `'Deleting'`
/// desired_status drops the volume out of the canonical
/// `storage_usage_bytes` count (one predicate on the #525/#526 query —
/// see `quotas.rs`), releasing the owner's AND the attacher's accrual
/// at once, at accept time.
pub async fn delete_volume(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    Extension(correlation_id): Extension<Option<String>>,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;

    let volume_id = payload
        .get("volume_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing volume_id".into()))?
        .to_string();
    ticket.set_resource(Some("volume"), Some(&volume_id));

    // Contract §4 rule 10: the caller must state the generation it observed.
    // The value is compared inside the tombstone transaction (below) and
    // stored on the operation for the dispatch/agent equality check. A
    // missing/zero value is a caller error, never an implicit "current".
    let expected_generation = payload
        .get("expected_generation")
        .and_then(|v| v.as_u64())
        .filter(|generation| *generation > 0)
        .ok_or_else(|| {
            BffError::BadRequest(
                "missing expected_generation: send the volume's current desired_generation \
                 (the value /v1/volumes/get reports as summary.desired_generation)"
                    .into(),
            )
        })?;

    let requested_by = claims.sub.clone();

    // Existence + placement read (the delete_vm shape): a missing
    // volume is a 404 before anything else. The kind read here is
    // only for the response summary; the DP6 gate itself re-reads the
    // row inside the transaction below.
    let volume: Option<(Option<String>, String)> =
        sqlx::query_as("SELECT node_id, display_name FROM volumes WHERE volume_id = ?")
            .bind(&volume_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| BffError::Internal(format!("failed to check volume existence: {}", e)))?;

    let Some((node_id, display_name)) = volume else {
        return Err(BffError::NotFound(format!(
            "volume {} not found",
            volume_id
        )));
    };

    // BEGIN IMMEDIATE (the delete_vm discipline): acquire SQLite's
    // RESERVED lock at tx start, serializing concurrent writers — a
    // concurrent attach cannot slip between the DP5 read and the
    // tombstone write, and the #406 check-then-insert pair on the
    // idempotency key is race-free against a concurrent delete.
    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin transaction: {}", e)))?;

    // Ownership inside the transaction (the #386/#481 gate — delete is
    // the most consequential caller `require_volume_owner` has).
    require_volume_owner(&mut tx, &volume_id, &claims.sub, claims.role == "admin").await?;

    // #406: idempotent retry, BEFORE the guards — the DP7 in-flight
    // check below would otherwise 409 against this delete's own
    // recorded operation, and the DP5 check would see the attachment
    // the first (accepted) delete already governs. A hit replays the
    // original outcome (200 with the recorded task_id and status)
    // without re-running the tombstone or bumping the generation.
    let idempotency_key = format!("delete-volume-{}", volume_id);
    if let Some(recorded) =
        crate::handlers::operations::find_recorded_operation(&mut tx, &idempotency_key).await?
    {
        // Contract §6.1: a replay is only a replay for the SAME request.
        // The delete payload carries the caller's observed
        // `expected_generation` (journaled by migration 0084), so a retry
        // that presents a different precondition is a conflicting request,
        // not a replay: 409 without re-running the tombstone or bumping
        // the generation again. A NULL journal value means the row predates
        // 0084, where the delete request had no generation at all; replay
        // it rather than block a pre-upgrade retry, and say so in the log.
        match recorded.expected_generation {
            Some(recorded_generation) => {
                if u64::try_from(recorded_generation).ok() != Some(expected_generation) {
                    tracing::warn!(
                        %volume_id,
                        operation_id = %recorded.operation_id,
                        recorded_generation,
                        expected_generation,
                        "delete_volume: refusing an idempotent retry whose expected_generation \
                         differs from the recorded request"
                    );
                    return Err(BffError::Conflict(format!(
                        "idempotency key {} is recorded for expected_generation {} but this \
                         request sends {}; a replay must repeat the original payload — refresh \
                         the volume and inspect the recorded task {}",
                        idempotency_key,
                        recorded_generation,
                        expected_generation,
                        recorded.operation_id
                    )));
                }
            }
            None => {
                tracing::warn!(
                    %volume_id,
                    operation_id = %recorded.operation_id,
                    expected_generation,
                    "delete_volume: replaying a delete recorded before expected_generation was \
                     journaled; the recorded payload cannot be compared"
                );
            }
        }
        tracing::info!(
            %volume_id,
            operation_id = %recorded.operation_id,
            status = %recorded.status,
            "delete_volume: idempotent retry of a recorded delete; replaying original outcome"
        );
        return Ok(Json(json!({
            "accepted": true,
            "task_id": recorded.operation_id,
            "volume_id": volume_id,
            "recorded_status": recorded.status,
            "summary": format!("Deleting volume '{}'", display_name),
            "next_refresh_path": format!("/api/v1/tasks/{}", recorded.operation_id),
        })));
    }

    // One in-tx read feeding both row-state guards. DP6 first (the
    // cheap immutable gate), then DP5 (the racy one this tx exists to
    // close). LEFT-JOINed: a volume with no VDS row (no reachable
    // producer mints one) reads NULL kind and NULL attachment and is
    // refused by DP6 below — the fail-closed direction on a removal
    // path.
    let (volume_kind, attached_vm_id): (Option<String>, Option<String>) = sqlx::query_as(
        r#"
        SELECT v.volume_kind, vd.attached_vm_id
        FROM volumes v
        LEFT JOIN volume_desired_state vd ON v.volume_id = vd.volume_id
        WHERE v.volume_id = ?
        "#,
    )
    .bind(&volume_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to read volume guards: {}", e)))?;

    // DP6: only standalone `volume_kind = 'data'` volumes are
    // deletable. NULL-kind = every VM-embedded/boot disk (and every
    // pre-#513 volume) — refusing loudly is also the locator gate: an
    // embedded local disk lives at the vm-dir-nested path the carrier
    // locator would MISS, so accepting it would tombstone the row and
    // reclaim nothing (the silent-leak failure class this design
    // exists to kill). Clones inherit the source's kind, so a clone
    // of a standalone volume passes this gate — and since #540 its
    // backing file IS at the carrier locator (the stord local backend
    // materializes the clone at `{clone_id}.img`, the target's own
    // carrier — the pre-#540 bug minted `{source_id}-{clone_id}.img`,
    // a name no open path navigated, so a delete reclaimed the wrong
    // file), so deleting a 'data'-kind clone target reclaims the
    // clone's real data. Residue, disclosed: clones materialized
    // BEFORE #540 keep their data at the unreachable old name (no
    // sweep, the #533 stray-population precedent), and an embedded
    // (NULL-kind) clone target's data now also lands at
    // `{clone_id}.img` but its attach path (A1 vm-dir-nested / A4
    // bare-id) still does not navigate that locator — pre-existing,
    // disclosed in #540; those volumes are refused here regardless.
    if volume_kind.as_deref() != Some("data") {
        tracing::warn!(%volume_id, kind = ?volume_kind, "delete_volume: rejecting non-data volume kind");
        return Err(BffError::BadRequest(format!(
            "volume {} is not a standalone data volume (volume_kind is {}): boot disks and \
             VM-embedded volumes are managed by their VM's lifecycle — delete the VM, or detach \
             and reclassify the volume first",
            volume_id,
            volume_kind.as_deref().unwrap_or("unset")
        )));
    }

    // DP5: an attached volume rejects at accept, naming the
    // detach-first path — no force flag in v1 (force-on-delete is
    // data-loss-plus-live-disk in one key). Refinement: an attachment
    // to a VM whose own desired_status is 'Deleting' can count as
    // detached — VM delete tombstones the VM rows and never clears
    // volume VDS `attached_vm_id`, so without this a volume whose VM
    // was deleted could never be deleted. But desired_status is only
    // the *intent*: the delete is journaled while the guest may still
    // be executing, so it is not evidence the disk is free. The
    // observed runtime status decides. It lives in
    // `vm_observed_state.runtime_status` (`vms` has no runtime
    // status). Only an observed non-executing state (`Stopped`,
    // `Failed`, or `Deleted`, which the VM-delete completion writes
    // after it clears `attached_vm_id`) frees the volume; absent,
    // unknown, `Running`, `Paused`, `Created`, and any other value
    // remain attached — fail closed on the removal path. This applies
    // to every storage class: unlinking a local or LVM disk under a
    // live guest loses data exactly like unlinking an nfs disk does.
    if let Some(attached_vm_id) = attached_vm_id {
        let vm_status: Option<String> =
            sqlx::query_scalar("SELECT desired_status FROM vm_desired_state WHERE vm_id = ?")
                .bind(&attached_vm_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| {
                    BffError::Internal(format!("failed to read attaching VM status: {}", e))
                })?;
        if vm_status.as_deref() != Some("Deleting") {
            tracing::warn!(%volume_id, %attached_vm_id, "delete_volume: rejecting delete of an attached volume");
            return Err(BffError::BadRequest(format!(
                "volume {} is attached to VM {}: detach it via POST /v1/volumes/mutate with \
                 action 'detach' and vm_id first (there is no force delete)",
                volume_id, attached_vm_id
            )));
        }

        let observed_state: Option<(Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT runtime_status, observed_power_state FROM vm_observed_state WHERE vm_id = ?",
        )
        .bind(&attached_vm_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| {
            BffError::Internal(format!("failed to read attaching VM observed state: {}", e))
        })?;
        let (observed_runtime_status, observed_power_state) =
            observed_state.unwrap_or((None, None));
        // Authority Failed/Pending wins over stale explicit observation; else
        // explicit observed power wins over legacy runtime_status.
        let effective_status: Option<&str> =
            if is_authority_state(observed_runtime_status.as_deref()) {
                observed_runtime_status.as_deref()
            } else {
                explicit_observed_power(observed_power_state.as_deref())
                    .or(observed_runtime_status.as_deref())
            };
        let observed_non_executing = effective_status.is_some_and(is_volume_freeing_state);
        if !observed_non_executing {
            tracing::warn!(
                %volume_id,
                %attached_vm_id,
                runtime_status = ?observed_runtime_status,
                observed_power_state = ?observed_power_state,
                effective_status = ?effective_status,
                "delete_volume: rejecting delete of a volume attached to a deleting VM that is still observed executing"
            );
            return Err(BffError::BadRequest(format!(
                "volume {} is attached to VM {}: the VM is marked for deletion, but its observed \
                 runtime status is {} — a VM delete is not proof the guest stopped. Wait for the \
                 VM to reach Stopped/Failed (or detach the volume) before deleting it; there is \
                 no force delete",
                volume_id,
                attached_vm_id,
                effective_status.unwrap_or("unknown")
            )));
        }
    }

    // DP7(i): an in-flight operation on the volume rejects with 409 —
    // a transient condition, not a validation error. Covers the
    // Pending-with-in-flight-create case (a volume whose CreateVolume
    // never dispatched) and RetryPending backoff (review S2: a create
    // sitting in dispatch backoff must block the delete too — its
    // retry would otherwise re-dispatch and open-with-size a fresh
    // backing file on the now-'Deleting' volume, leaking storage the
    // delete's destroy already reclaimed). The #406 replay above has
    // already returned for this delete's own recorded operation.
    let in_flight: Option<String> = sqlx::query_scalar(
        r#"
        SELECT operation_id FROM operations
        WHERE resource_kind = 'volume' AND resource_id = ? AND status IN ('Accepted', 'Running', 'RetryPending')
        LIMIT 1
        "#,
    )
    .bind(&volume_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to check in-flight operations: {}", e)))?;
    if let Some(operation_id) = in_flight {
        tracing::warn!(%volume_id, %operation_id, "delete_volume: rejecting delete with an operation in flight");
        return Err(BffError::Conflict(format!(
            "volume {} has an in-flight operation ({}); wait for it to reach a terminal state \
             before deleting",
            volume_id, operation_id
        )));
    }

    // DP7(ii): an enabled backup schedule naming the volume rejects
    // with a 400 naming the schedule — `backup_schedules.volume_id` is
    // a plain TEXT reference with no FK, and the worker would keep
    // claiming the schedule into jobs against a destroyed volume.
    // What happens to schedules on deleted volumes long-term is a
    // follow-up judgment (the design's §8); the guard is the accept-
    // time half.
    let scheduled: Option<String> = sqlx::query_scalar(
        "SELECT schedule_id FROM backup_schedules WHERE volume_id = ? AND enabled = 1 LIMIT 1",
    )
    .bind(&volume_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to check backup schedules: {}", e)))?;
    if let Some(schedule_id) = scheduled {
        tracing::warn!(%volume_id, %schedule_id, "delete_volume: rejecting delete of a scheduled volume");
        return Err(BffError::BadRequest(format!(
            "volume {} is covered by enabled backup schedule {}: disable or delete the schedule \
             first (PATCH or DELETE /v1/backups/schedules/{})",
            volume_id, schedule_id, schedule_id
        )));
    }

    // cluster-1.0 E07 (D-CL1; contract §4 rule 10): a destroy requires the
    // caller's expected generation to match the current desired generation.
    // Read and compare inside the same `BEGIN IMMEDIATE` transaction as the
    // tombstone so a concurrent mutation cannot invalidate the caller's
    // observation between the check and the generation bump. A mismatch is a
    // typed 409; refresh the volume read and retry with the new generation.
    let current_generation: Option<i64> = sqlx::query_scalar(
        "SELECT desired_generation FROM volume_desired_state WHERE volume_id = ?",
    )
    .bind(&volume_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to read volume generation: {}", e)))?;
    let current_generation =
        current_generation.and_then(|generation| u64::try_from(generation).ok());
    if current_generation != Some(expected_generation) {
        tracing::warn!(
            %volume_id,
            expected_generation,
            current_generation = ?current_generation,
            "delete_volume: refusing a destroy whose expected_generation does not match"
        );
        return Err(BffError::ClusterApi {
            status: 409,
            code: "NFS_DESTROY_GENERATION_MISMATCH".to_string(),
            message: format!(
                "volume {} generation changed: expected {}, current {} — refresh the volume \
                 and retry the delete with the new desired_generation",
                volume_id,
                expected_generation,
                current_generation
                    .map(|generation| generation.to_string())
                    .unwrap_or_else(|| "unknown".to_string())
            ),
        });
    }

    // cluster-1.0 E07 (D-CL1; contract §4 rule 10): a destroy requires a
    // released or expired lease. The `volume_lease` live row
    // (`released_unix_ms IS NULL`) is the cluster-wide authority for "someone
    // may still have this volume open" — neither the local cache nor the DP5
    // attachment can see a session on another host. Read it inside this
    // `BEGIN IMMEDIATE` transaction so a concurrent acquire/release serializes
    // against the tombstone, and refuse before writing the tombstone or the
    // operation (a rejected delete journals nothing). An unexpired `held`
    // lease is `NFS_LEASE_HELD`; `fenced`/`suspect` and a handoff in flight
    // refuse regardless of expiry (operator reconciliation / finish-or-abort
    // the migration); an expired `held` row clears per rule 10 and the
    // reliance is logged. The control-plane dispatch re-checks this row and
    // the agent fails closed if it cannot release its own cached claim, so
    // this accept gate is the first of three checks, not the only one.
    let lease_row: Option<(String, i64, String, i64)> = sqlx::query_as(
        r#"
        SELECT owner_node_id, epoch, state, expires_unix_ms
        FROM volume_lease
        WHERE volume_id = ? AND released_unix_ms IS NULL
        "#,
    )
    .bind(&volume_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to read the live volume lease: {}", e)))?;
    if let Some((owner_node_id, epoch, state, expires_unix_ms)) = lease_row {
        let epoch = u64::try_from(epoch).map_err(|_| {
            BffError::Internal(format!(
                "volume {} has an invalid live lease epoch {}",
                volume_id, epoch
            ))
        })?;
        let state = state
            .parse::<chv_controlplane_store::LeaseState>()
            .map_err(|error| {
                BffError::Conflict(format!(
                    "NFS_LEASE_SUSPECT: volume {} has an unreadable live lease state ({}); \
                     operator reconciliation is required before the volume can be destroyed",
                    volume_id, error
                ))
            })?;
        let lease = chv_controlplane_store::DestroyLeaseRow {
            owner_node_id,
            epoch,
            state,
            expires_unix_ms,
        };
        let now_unix_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
            .unwrap_or(0);
        match chv_controlplane_store::destroy_lease_gate(&volume_id, Some(lease), now_unix_ms) {
            Ok(chv_controlplane_store::DestroyLeaseClearance::Expired) => {
                tracing::warn!(
                    %volume_id,
                    "delete_volume: the live volume lease has expired; proceeding with the destroy per contract rule 10"
                );
            }
            Ok(_) => {}
            Err(refusal) => {
                tracing::warn!(
                    %volume_id,
                    code = refusal.code,
                    "delete_volume: refusing a destroy under a live volume lease"
                );
                return Err(BffError::Conflict(refusal.message));
            }
        }
    }

    // cluster-1.0 E02: a volume whose node was removed cannot be reclaimed by
    // any agent. The delete tombstone is still the right control-plane state
    // (it drops the volume from reads and releases quota), so journal the
    // operation already `Succeeded` instead of stranding an Accepted task
    // that the claim query excludes.
    let node_removed = sqlx::query_scalar::<_, Option<String>>(
        r#"
        SELECT n.removed_at
        FROM volumes v
        LEFT JOIN nodes n ON n.node_id = v.node_id
        WHERE v.volume_id = ?
        "#,
    )
    .bind(&volume_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to check volume node: {}", e)))?
    .is_some();

    // E07: a linked NFS volume resolves its durable export identity in
    // cleanup mode before the tombstone is accepted. A disabled export is
    // still deletable when its canonical identity matches the node's fresh
    // observation; unknown/ambiguous identity and unavailable facts fail
    // closed with the stable codes. A removed node has no agent dispatch to
    // target, so its tombstone is already `Succeeded` without this gate.
    if !node_removed {
        let linked: (Option<String>, Option<String>) =
            sqlx::query_as("SELECT storage_class, export_ref FROM volumes WHERE volume_id = ?")
                .bind(&volume_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| {
                    BffError::Internal(format!("failed to read linked export_ref: {}", e))
                })?;
        if linked.0.as_deref() == Some("nfs") {
            if let Some(export_ref) = linked.1.as_deref() {
                let node_id = node_id.as_deref().ok_or_else(|| {
                    BffError::BadRequest(format!(
                        "volume {volume_id} has no node_id for linked export resolution"
                    ))
                })?;
                let node = chv_controlplane_types::domain::NodeId::new(node_id.to_string())
                    .map_err(|e| {
                        BffError::BadRequest(format!("invalid node_id for volume delete: {e}"))
                    })?;
                chv_controlplane_store::StorageExportRepository::resolve_for_node_on_in_mode(
                    &mut tx,
                    export_ref,
                    &node,
                    "volume delete",
                    chv_controlplane_store::ExportResolveMode::Cleanup,
                )
                .await
                .map_err(export_resolve_error)?;
            }
        }
    }

    // DP1: the tombstone — the `vms.rs` delete statement, volume-
    // shaped. The `volumes` row is deliberately untouched (claim-time
    // class resolution and clone replay depend on living rows).
    //
    // #972: reserve the acceptance generation from the durable sequence
    // inside this `BEGIN IMMEDIATE` transaction. A row-local `+ 1` could
    // read the pre-attach value and land at or below a generation the
    // control plane already reserved for an attach, inverting acceptance
    // order at the agent's #801 fence.
    let new_generation = crate::handlers::operations::reserve_generation(&mut tx).await?;
    sqlx::query(
        r#"
        UPDATE volume_desired_state
        SET desired_status = 'Deleting', desired_generation = ?, updated_by = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
        WHERE volume_id = ?
        "#,
    )
    .bind(new_generation)
    .bind(&requested_by)
    .bind(&volume_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to update volume_desired_state: {}", e)))?;

    let operation_id = correlation_id.unwrap_or_else(chv_common::gen_resource_id);
    // The Accepted operation the PR 1 arm dispatches. resource_kind
    // 'volume' (lowercase) — the BFF's volume display surfaces read
    // that exact spelling, and the orchestrator's claim query resolves
    // the node by resource_id regardless of kind.
    let insert_operation = sqlx::query(
        r#"
        INSERT INTO operations (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, requested_by, desired_generation, expected_generation, requested_at, created_at, updated_at, completed_at)
        VALUES (?, ?, 'volume', ?, 'DeleteVolume', ?, ?, ?, ?,
                strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                CASE WHEN ? = 'Succeeded' THEN strftime('%Y-%m-%dT%H:%M:%SZ','now') ELSE NULL END)
        "#,
    )
    .bind(&operation_id)
    .bind(&idempotency_key)
    .bind(&volume_id)
    .bind(if node_removed { "Succeeded" } else { "Accepted" })
    .bind(&requested_by)
    .bind(new_generation)
    .bind(i64::try_from(expected_generation).map_err(|_| {
        BffError::BadRequest("expected_generation does not fit the journal".into())
    })?)
    .bind(if node_removed { "Succeeded" } else { "Accepted" })
    .execute(&mut *tx)
    .await;
    if let Err(e) = insert_operation {
        // #406: an idempotency-key collision here must never surface as
        // an opaque 500 — fail closed with a 409 naming the condition
        // (and the tx rolls back, so the tombstone is not re-executed).
        return Err(crate::handlers::operations::map_operation_insert_error(
            &mut tx,
            &idempotency_key,
            e,
        )
        .await);
    }

    // #706: the mutation and its audit evidence share this commit.
    commit_adopted_mutation(tx, ticket.as_ref()).await?;

    tracing::info!(%volume_id, %operation_id, "delete_volume: transaction committed successfully");
    // The tombstone changes the volume list/detail rows and the
    // overview's storage accounting (DP9) — the #524 create-route
    // invalidation set.
    state.cache.invalidate("volumes:").await;
    state.cache.invalidate("overview").await;
    Ok(Json(json!({
        "accepted": true,
        "task_id": operation_id,
        "volume_id": volume_id,
        "summary": format!("Deleting volume '{}'", display_name),
        "next_refresh_path": format!("/api/v1/tasks/{}", operation_id),
    })))
}

/// #522 DP8: `'Deleting'` is terminal for volume verbs — once a delete
/// is journaled, the sibling mutation surfaces (mutate / snapshot /
/// restore-snapshot / delete-snapshot / clone) refuse the volume. The
/// one-predicate guard exists for a race the delete itself
/// manufactures: an attach accepted against a volume being deleted
/// would create-on-open a fresh default-size file behind the tombstone
/// (the #533 stray-file failure class). 409, not 400: the request is
/// well-formed and the volume row still exists — the resource's state
/// conflicts with the verb (the in-flight guard's transient 409 is the
/// sibling convention; this one is terminal, and the message says so).
pub(crate) async fn require_volume_not_deleting(
    conn: &mut sqlx::SqliteConnection,
    volume_id: &str,
) -> Result<(), BffError> {
    let status: Option<String> =
        sqlx::query_scalar("SELECT desired_status FROM volume_desired_state WHERE volume_id = ?")
            .bind(volume_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| {
                BffError::Internal(format!("failed to check volume desired status: {}", e))
            })?;
    if status.as_deref() == Some("Deleting") {
        return Err(BffError::Conflict(format!(
            "volume {} is being deleted: a delete is terminal for volume verbs — mutate, \
             snapshot, restore-snapshot, delete-snapshot and clone refuse a 'Deleting' volume",
            volume_id
        )));
    }
    Ok(())
}

/// Check if the user is the owner of a volume or an admin.
/// Returns Ok(()) if allowed, Err(BffError::Forbidden) if not.
pub(crate) async fn require_volume_owner(
    conn: &mut sqlx::SqliteConnection,
    volume_id: &str,
    user_id: &str,
    is_admin: bool,
) -> Result<(), BffError> {
    if is_admin {
        return Ok(());
    }
    let owner: Option<String> =
        sqlx::query_scalar("SELECT owner_id FROM volumes WHERE volume_id = ?")
            .bind(volume_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| BffError::Internal(format!("failed to check volume owner: {}", e)))?;
    match owner {
        Some(o) if o == user_id => Ok(()),
        None => {
            tracing::warn!(resource_id = %volume_id, "ownership check failed: resource has no owner_id set");
            Err(BffError::Forbidden(
                "resource has no owner; admin access required".into(),
            ))
        }
        Some(_) => Err(BffError::Forbidden("you do not own this volume".into())),
    }
}

#[derive(sqlx::FromRow)]
struct VolumeRow {
    volume_id: String,
    name: String,
    node_id: Option<String>,
    health: String,
    size: String,
    attached_vm_id: String,
    attached_vm_name: String,
    status: String,
    desired_generation: i64,
    last_task: String,
    max_bytes_per_sec: Option<i64>,
    max_iops: Option<i64>,
    max_bytes_burst: Option<i64>,
    max_iops_burst: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct VolumeSummaryRow {
    volume_id: String,
    name: String,
    node_id: Option<String>,
    health: String,
    size: String,
    capacity_bytes: Option<i64>,
    status: String,
    desired_generation: i64,
    attached_vm_id: String,
    attached_vm_name: String,
    device_name: String,
    read_only: bool,
    volume_kind: String,
    storage_class: String,
    image_type: String,
    migratable: bool,
    owner_id: String,
    export_ref: String,
    resize_operation_id: Option<String>,
    resize_to_bytes: Option<i64>,
    attached_vm_present: Option<String>,
    attached_vm_node_id: Option<String>,
    attached_desired_power_state: Option<String>,
    attached_observed_power_state: Option<String>,
    last_task: String,
    max_bytes_per_sec: Option<i64>,
    max_iops: Option<i64>,
    max_bytes_burst: Option<i64>,
    max_iops_burst: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct RecentTaskRow {
    task_id: String,
    status: String,
    summary: String,
    operation: String,
    started_unix_ms: i64,
    // #502: the terminal-failure cause the fast-fail work journals.
    error_code: Option<String>,
    error_message: Option<String>,
}

#[cfg(test)]
mod placement_error_tests {
    use super::*;

    #[test]
    fn uid_mismatch_is_403_while_other_nfs_gates_stay_503() {
        match nfs_placement_error(
            "NFS_UID_MISMATCH: node a reports export owner 9001:9002".to_string(),
        ) {
            BffError::ClusterApi { status, code, .. } => {
                assert_eq!(status, 403, "UID divergence is an access refusal");
                assert_eq!(code, "NFS_UID_MISMATCH");
            }
            other => panic!("unexpected error for UID mismatch: {other:?}"),
        }
        match nfs_placement_error("NFS_FACTS_STALE: no report".to_string()) {
            BffError::ClusterApi { status, code, .. } => {
                assert_eq!(status, 503, "missing facts still degrade to unavailable");
                assert_eq!(code, "NFS_FACTS_STALE");
            }
            other => panic!("unexpected error for stale facts: {other:?}"),
        }
    }
}

#[cfg(test)]
mod attach_online_ingress_parser_tests {
    use super::*;
    use serde_json::json;

    fn assert_bad_request(payload: serde_json::Value) {
        match parse_attach_online_fields(&payload) {
            Ok(parsed) => panic!("expected BadRequest for {payload}, got {parsed:?}"),
            Err(BffError::BadRequest(_)) => {}
            Err(other) => panic!("expected BadRequest for {payload}, got {other:?}"),
        }
    }

    #[test]
    fn attach_parser_accepts_explicit_online_pair_and_offline_absent() {
        let offline = json!({
            "volume_id": "vol-1",
            "action": "attach",
            "force": false,
            "vm_id": "vm-1",
        });
        assert_eq!(
            parse_attach_online_fields(&offline).expect("offline attach"),
            (false, None)
        );
        let online = json!({
            "volume_id": "vol-1",
            "action": "attach",
            "force": false,
            "vm_id": "vm-1",
            "online": true,
            "attachment_id": "disk-safe-1",
        });
        assert_eq!(
            parse_attach_online_fields(&online).expect("online attach"),
            (true, Some("disk-safe-1".to_string()))
        );
    }

    #[test]
    fn attach_parser_refuses_malformed_partial_unknown_and_derived_fields() {
        for payload in [
            json!({"volume_id":"v","action":"attach","online":true}),
            json!({"volume_id":"v","action":"attach","online":true,"attachment_id":""}),
            json!({"volume_id":"v","action":"attach","online":true,"attachment_id":"../disk"}),
            json!({"volume_id":"v","action":"attach","online":true,"attachment_id":"disk 1"}),
            json!({"volume_id":"v","action":"attach","online":true,"attachment_id":7}),
            json!({"volume_id":"v","action":"attach","online":true,"attachment_id":null}),
            json!({"volume_id":"v","action":"attach","online":"true","attachment_id":"disk-1"}),
            json!({"volume_id":"v","action":"attach","online":null}),
            json!({"volume_id":"v","action":"attach","attachment_id":"disk-1"}),
            json!({"volume_id":"v","action":"attach","online":false,"attachment_id":"disk-1"}),
            json!({"volume_id":"v","action":"attach","onlin":true,"online":true,"attachment_id":"disk-1","vm_id":"vm-1"}),
            json!({"volume_id":"v","action":"attach","online":true,"attachment_id":"disk-1"}),
            json!({"volume_id":"v","action":"attach","online":true,"attachment_id":"disk-1","vm_id":"../vm"}),
            json!({"volume_id":"v","action":"attach","online":true,"attachment_id":"v","vm_id":"vm-1"}),
            json!({"volume_id":"v","action":"attach","online":true,"attachment_id":"vm-1","vm_id":"vm-1"}),
            json!({"volume_id":"v","action":"attach","online":true,"attachment_id":"disk-1","vm_id":"vm-1","extra":1}),
            json!({"volume_id":"v","action":"attach","online":true,"attachment_id":"disk-1","vm_id":"vm-1","resize_bytes":2048}),
        ] {
            assert_bad_request(payload);
        }
    }
}

#[cfg(test)]
mod resize_online_ingress_parser_tests {
    use super::*;
    use serde_json::json;

    fn assert_bad_request(payload: serde_json::Value) {
        match parse_resize_online_fields(&payload) {
            Ok(parsed) => panic!("expected BadRequest for {payload}, got {parsed:?}"),
            Err(BffError::BadRequest(_)) => {}
            Err(other) => panic!("expected BadRequest for {payload}, got {other:?}"),
        }
    }

    #[test]
    fn resize_parser_defaults_offline_and_accepts_explicit_online_pair() {
        let base = json!({
            "volume_id": "vol-1",
            "action": "resize",
            "resize_bytes": 2048,
            "expected_generation": 1,
        });
        assert_eq!(
            parse_resize_online_fields(&base).expect("offline default"),
            (false, None)
        );
        let explicit_offline = json!({
            "volume_id": "vol-1",
            "action": "resize",
            "resize_bytes": 2048,
            "expected_generation": 1,
            "online": false,
            "force": false,
            "vm_id": "vm-1",
        });
        assert_eq!(
            parse_resize_online_fields(&explicit_offline).expect("explicit offline"),
            (false, None)
        );
        let online = json!({
            "volume_id": "vol-1",
            "action": "resize",
            "resize_bytes": 4096,
            "expected_generation": 1,
            "online": true,
            "attachment_id": "disk-safe-1",
            "force": false,
            "vm_id": "vm-1",
        });
        assert_eq!(
            parse_resize_online_fields(&online).expect("online pair"),
            (true, Some("disk-safe-1".to_string()))
        );
    }

    #[test]
    fn resize_parser_refuses_malformed_partial_and_unknown_fields() {
        for payload in [
            json!({"volume_id":"v","action":"resize","online":true}),
            json!({"volume_id":"v","action":"resize","online":true,"attachment_id":""}),
            json!({"volume_id":"v","action":"resize","online":true,"attachment_id":"../disk"}),
            json!({"volume_id":"v","action":"resize","online":true,"attachment_id":"disk 1"}),
            json!({"volume_id":"v","action":"resize","online":true,"attachment_id":7}),
            json!({"volume_id":"v","action":"resize","online":true,"attachment_id":null}),
            json!({"volume_id":"v","action":"resize","online":"true","attachment_id":"disk-1"}),
            json!({"volume_id":"v","action":"resize","online":null}),
            json!({"volume_id":"v","action":"resize","attachment_id":"disk-1"}),
            json!({"volume_id":"v","action":"resize","online":false,"attachment_id":"disk-1"}),
            json!({"volume_id":"v","action":"resize","onlin":true,"attachment_id":"disk-1"}),
            json!({"volume_id":"v","action":"resize","online":true,"attachment_id":"disk-1","extra":1}),
            json!({"volume_id":"v","action":"resize","resize_bytes":"2048"}),
            json!({"volume_id":"v","action":"resize","resize_bytes":0}),
            json!({"volume_id":"v","action":"resize","force":"false"}),
            json!({"volume_id":"v","action":"resize","vm_id":1}),
        ] {
            assert_bad_request(payload);
        }
        assert_bad_request(json!(["not", "an", "object"]));
    }
}
