use axum::{
    extract::{Extension, Path, State},
    response::Json,
};
use serde_json::{json, Value};

use crate::audit::{commit_adopted_mutation, AuditTicket};
use crate::router::AppState;
use crate::BffError;
use chv_controlplane_store::{PlacementRepository, PlacementRequest};

/// Sanity ceilings for user-supplied template/volume sizes (S2 overflow
/// hardening): memory ≤ 1 TiB, volume size ≤ 64 TiB. The volume ceiling
/// derives from the single shared constant
/// (`chv_hypervisor_api::resources::MAX_VOLUME_BYTES` — the #513 PR 3
/// consolidation; previously a BFF-local `64 * 1024` literal), stated
/// here in the GiB units this handler's `volume_size_gb` field uses.
const MAX_MEMORY_MB: i64 = 1024 * 1024;
const MAX_VOLUME_SIZE_GB: i64 =
    chv_hypervisor_api::resources::MAX_VOLUME_BYTES / 1024 / 1024 / 1024;

// ---------------------------------------------------------------------------
// VM Templates
// ---------------------------------------------------------------------------

#[derive(sqlx::FromRow)]
struct VMTemplateRow {
    template_id: String,
    name: String,
    description: Option<String>,
    cpu_count: i64,
    memory_bytes: i64,
    image_id: Option<String>,
    network_id: Option<String>,
    cloud_init_userdata: Option<String>,
    created_at: String,
}

pub async fn list_vm_templates(
    crate::auth::BearerToken(_claims): crate::auth::BearerToken,
    State(state): State<AppState>,
) -> Result<Json<Value>, BffError> {
    let rows = sqlx::query_as::<_, VMTemplateRow>(
        r#"
        SELECT
            template_id,
            name,
            description,
            cpu_count,
            memory_bytes,
            image_id,
            network_id,
            cloud_init_userdata,
            created_at
        FROM vm_templates
        ORDER BY created_at DESC
        "#,
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to list vm_templates: {}", e)))?;

    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            // Convert memory_bytes -> memory_mb for the UI type
            let memory_mb = r.memory_bytes / (1024 * 1024);
            json!({
                "id": r.template_id,
                "node_id": "",
                "name": r.name,
                "description": r.description.unwrap_or_default(),
                "vcpu": r.cpu_count,
                "memory_mb": memory_mb,
                "image_id": r.image_id.unwrap_or_default(),
                "network_id": r.network_id.unwrap_or_default(),
                "storage_pool_id": "",
                "cloud_init_config": r.cloud_init_userdata,
                "tags": [],
                "created_at": r.created_at,
            })
        })
        .collect();

    Ok(Json(json!(items)))
}

pub async fn create_vm_template(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    super::vms::reject_compute_reservation_payload(&payload, "create vm template")?;
    let name = payload
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing name".into()))?;

    let description = payload
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let vcpu = payload.get("vcpu").and_then(|v| v.as_i64()).unwrap_or(2);

    let memory_mb = payload
        .get("memory_mb")
        .and_then(|v| v.as_i64())
        .unwrap_or(2048);

    if memory_mb <= 0 || memory_mb > MAX_MEMORY_MB {
        return Err(BffError::BadRequest(format!(
            "memory_mb must be between 1 and {} (1 TiB)",
            MAX_MEMORY_MB
        )));
    }
    // checked_mul: an oversized memory_mb wrapped to a negative value in
    // release builds, corrupting stored state and bypassing quota.
    let memory_bytes = memory_mb
        .checked_mul(1024 * 1024)
        .ok_or_else(|| BffError::BadRequest("memory_mb too large".into()))?;

    let image_id = payload.get("image_id").and_then(|v| v.as_str());

    let network_id = payload.get("network_id").and_then(|v| v.as_str());

    let cloud_init_config = payload.get("cloud_init_config").and_then(|v| v.as_str());

    let template_id = chv_common::gen_resource_id();

    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin transaction: {}", e)))?;
    // #1208: refuse binding a template to an image that has been soft-deleted
    // or whose delete/reclaim claim is in progress, inside the same write
    // transaction that inserts the reference. Missing legacy image references
    // keep their historical behavior.
    if let Some(image_id) = image_id
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != "default")
    {
        let status: Option<String> =
            sqlx::query_scalar("SELECT status FROM images WHERE image_id = ?")
                .bind(image_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| BffError::Internal(format!("failed to re-check image: {}", e)))?;
        if let Some(status) = status {
            match status.trim().to_ascii_lowercase().as_str() {
                "deleted" => {
                    return Err(BffError::ClusterApi {
                        status: 409,
                        code: "IMAGE_NOT_FOUND".to_string(),
                        message: format!(
                            "image '{image_id}' was deleted before template creation committed"
                        ),
                    });
                }
                "deleting" => {
                    return Err(BffError::ClusterApi {
                        status: 409,
                        code: "IMAGE_DELETE_IN_PROGRESS".to_string(),
                        message: format!(
                            "image '{image_id}' is being deleted; retry template creation after the delete finishes"
                        ),
                    });
                }
                _ => {}
            }
        }
    }
    sqlx::query(
        r#"INSERT INTO vm_templates
           (template_id, name, description, cpu_count, memory_bytes, image_id, network_id, cloud_init_userdata,
            created_at, updated_at)
           VALUES (?, ?, ?, ?, ?, ?, ?, ?,
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
    )
    .bind(&template_id)
    .bind(name)
    .bind(description)
    .bind(vcpu)
    .bind(memory_bytes)
    .bind(image_id)
    .bind(network_id)
    .bind(cloud_init_config)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to create vm_template: {}", e)))?;
    ticket.set_resource(Some("vm_template"), Some(&template_id));
    commit_adopted_mutation(tx, ticket.as_ref()).await?;
    state.cache.invalidate("overview").await;

    Ok(Json(json!({
        "id": template_id,
        "node_id": "",
        "name": name,
        "description": description,
        "vcpu": vcpu,
        "memory_mb": memory_mb,
        "image_id": image_id.unwrap_or(""),
        "network_id": network_id.unwrap_or(""),
        "storage_pool_id": "",
        "cloud_init_config": cloud_init_config,
        "tags": [],
        "created_at": chv_common::datetime::format_rfc3339_seconds(time::OffsetDateTime::now_utc()),
    })))
}

pub async fn delete_vm_template(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    Path(template_id): Path<String>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin transaction: {}", e)))?;
    let exists: bool =
        sqlx::query_scalar("SELECT COUNT(*) > 0 FROM vm_templates WHERE template_id = ?")
            .bind(&template_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| BffError::Internal(format!("db error: {}", e)))?;

    if !exists {
        return Err(BffError::NotFound(format!(
            "vm template {} not found",
            template_id
        )));
    }

    // Refuse deletion if any VMs reference this template's image
    let vm_count: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM vm_desired_state vds
           JOIN live_vms v ON v.vm_id = vds.vm_id
           JOIN vm_templates t ON t.image_id IS NOT NULL AND vds.image_ref = t.image_id
           WHERE t.template_id = ?"#,
    )
    .bind(&template_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("db error: {}", e)))?;

    if vm_count > 0 {
        return Err(BffError::Conflict(format!(
            "Template is in use by {} VM(s)",
            vm_count
        )));
    }

    sqlx::query("DELETE FROM vm_templates WHERE template_id = ?")
        .bind(&template_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("failed to delete vm_template: {}", e)))?;
    ticket.set_resource(Some("vm_template"), Some(&template_id));
    commit_adopted_mutation(tx, ticket.as_ref()).await?;
    state.cache.invalidate("overview").await;

    Ok(Json(json!({
        "deleted": true,
        "id": template_id,
    })))
}

// ---------------------------------------------------------------------------
// VM Template Clone / Preview
// ---------------------------------------------------------------------------

pub async fn preview_vm_template(
    crate::auth::BearerToken(_claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    Path(template_id): Path<String>,
) -> Result<Json<Value>, BffError> {
    let row = sqlx::query_as::<_, VMTemplateRow>(
        r#"
        SELECT
            template_id,
            name,
            description,
            cpu_count,
            memory_bytes,
            image_id,
            network_id,
            cloud_init_userdata,
            created_at
        FROM vm_templates
        WHERE template_id = ?
        "#,
    )
    .bind(&template_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to fetch vm_template: {}", e)))?;

    let row =
        row.ok_or_else(|| BffError::NotFound(format!("vm template {} not found", template_id)))?;

    Ok(Json(json!({
        "id": row.template_id,
        "name": row.name,
        "description": row.description.unwrap_or_default(),
        "vcpu": row.cpu_count,
        "memory_mb": row.memory_bytes / (1024 * 1024),
        "image_id": row.image_id.unwrap_or_default(),
        "network_id": row.network_id.unwrap_or_default(),
        "cloud_init_config": row.cloud_init_userdata,
        "created_at": row.created_at,
    })))
}

pub async fn clone_vm_template(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    Extension(correlation_id): Extension<Option<String>>,
    Path(template_id): Path<String>,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    super::vms::reject_compute_reservation_payload(&payload, "clone vm template")?;

    let display_name = payload
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing name".into()))?
        .to_string();

    // cluster-1.0 E05: template instantiation is a VM create and obeys the
    // same placement contract as `POST /v1/vms` (chv-cluster-api-v1 §3.6).
    let requested_node_id = payload
        .get("node_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let (policy, anti_affinity_group, expected_placement_generation) =
        super::vms::parse_placement_fields(&payload, requested_node_id.as_deref())?;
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

    // Fetch template
    let template = sqlx::query_as::<_, VMTemplateRow>(
        r#"
        SELECT
            template_id,
            name,
            description,
            cpu_count,
            memory_bytes,
            image_id,
            network_id,
            cloud_init_userdata,
            created_at
        FROM vm_templates
        WHERE template_id = ?
        "#,
    )
    .bind(&template_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to fetch vm_template: {}", e)))?
    .ok_or_else(|| BffError::NotFound(format!("vm template {} not found", template_id)))?;

    // Placement is resolved inside the create transaction below; there is no
    // "newest node" default (contract §3.6 rule 1, D-MH7).

    // Resolve image_ref
    let mut image_ref = template.image_id.clone().unwrap_or_default();
    let mut template_image_node_id: Option<String> = None;
    let mut template_image_found = false;
    if !image_ref.is_empty() && image_ref != "default" {
        if let Some((source_url, node_id)) = sqlx::query_as::<_, (Option<String>, Option<String>)>(
            "SELECT source_url, node_id FROM images WHERE image_id = ?",
        )
        .bind(&image_ref)
        .fetch_optional(&state.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to look up image: {}", e)))?
        {
            template_image_found = true;
            template_image_node_id = node_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            if let Some(source_url) = source_url {
                if source_url.starts_with('/') {
                    image_ref = source_url;
                }
            }
        }
    }
    if image_ref.is_empty() {
        image_ref = "default".to_string();
    }

    // Cloud-init: custom_user_data > rendered template variables > template default
    let cloud_init_userdata =
        if let Some(custom) = payload.get("custom_user_data").and_then(|v| v.as_str()) {
            Some(custom.to_string())
        } else {
            let vars = payload.get("variables").and_then(|v| v.as_object());
            if let (Some(base), Some(vars)) = (template.cloud_init_userdata.as_ref(), vars) {
                let mut rendered = base.clone();
                for (key, value) in vars {
                    let placeholder = format!("{{{{{}}}}}", key);
                    rendered = rendered.replace(&placeholder, value.as_str().unwrap_or(""));
                }
                Some(rendered)
            } else {
                template.cloud_init_userdata.clone()
            }
        };

    let network_id = template
        .network_id
        .clone()
        .unwrap_or_else(|| "default".to_string());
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
    // checked_mul: same overflow guard as vms.rs::create_vm (S2 hardening).
    let volume_size_bytes = volume_size_gb
        .checked_mul(1024 * 1024 * 1024)
        .ok_or_else(|| BffError::BadRequest("volume_size_gb too large".into()))?;

    // BEGIN IMMEDIATE: serialize concurrent writers to close the quota-check TOCTOU
    // window on template-driven VM creation. See S2-1 / vms.rs::create_vm for context.
    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin transaction: {}", e)))?;

    // Enforce quota inside the transaction to avoid races
    crate::handlers::vms::enforce_user_quota(
        &mut tx,
        &claims.sub,
        template.cpu_count,
        template.memory_bytes,
        volume_size_bytes,
        1, // vm_count_delta: creating 1 new VM from template
    )
    .await?;

    let vm_id = chv_common::gen_resource_id();
    let volume_id = chv_common::gen_resource_id();
    let operation_id = correlation_id.unwrap_or_else(chv_common::gen_resource_id);

    // Resolve one placement before any row is written. A refusal rolls back
    // to zero rows, exactly like `POST /v1/vms`.
    let network_binding = super::vms::request_network_binding(&mut tx, &network_id).await?;
    // #1204 B4.1: shared effective-demand projection. Template rows carry no
    // reservation ceiling in B4.1, so current values are charged unchanged.
    let (placement_cpu_count, placement_memory_bytes) =
        cellhv_core_types::project_placement_compute_demand(
            template.cpu_count,
            template.memory_bytes,
            None,
            None,
        )
        .map_err(|error| BffError::BadRequest(error.to_string()))?;
    let placement_request = PlacementRequest {
        vm_id: vm_id.clone(),
        policy,
        node_id: requested_node_id.clone(),
        anti_affinity_group: anti_affinity_group.clone(),
        cpu_count: placement_cpu_count,
        memory_bytes: placement_memory_bytes,
        storage_class: None,
        // Legacy templates do not select an ADR-022 v1 boot identity, so they
        // impose no boot-architecture placement constraint.
        required_architecture: None,
        network_class: network_binding.class,
        network_uplink: network_binding.uplink_iface,
        network_legacy_compatible: network_binding.legacy_compatible,
    };
    let placement = match PlacementRepository::decide_on(&mut tx, &placement_request).await {
        Ok(placement) => placement,
        Err(error) => {
            super::vms::record_placement_refusal(placement_request.policy.as_str(), &error);
            return Err(super::vms::placement_error(error));
        }
    };
    super::vms::record_placement_decision(placement.policy);
    let node_id = placement.chosen_node_id.clone();

    // #1208: re-read the template's resolved image inside the create
    // transaction so a concurrent delete cannot race the pre-transaction
    // lookup and leave a live VM referencing a soft-deleted image.
    if template_image_found {
        let lookup_image_id = template.image_id.as_deref().unwrap_or_default();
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
                    "template image '{}' was deleted before VM creation committed",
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
                        "template image '{}' was deleted before VM creation committed",
                        lookup_image_id
                    ),
                });
            }
            "deleting" => {
                return Err(BffError::ClusterApi {
                    status: 409,
                    code: "IMAGE_DELETE_IN_PROGRESS".to_string(),
                    message: format!(
                        "template image '{}' is being deleted; retry VM creation after the delete finishes",
                        lookup_image_id
                    ),
                });
            }
            _ => {}
        }
        template_image_node_id = live_node_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
    }

    // #1208 D2: refuse template instantiation when the template's uploaded
    // image is node-local on a different node than placement selected.
    if let Some(image_node_id) = template_image_node_id.as_deref() {
        if image_node_id != node_id {
            return Err(BffError::ClusterApi {
                status: 409,
                code: "IMAGE_NODE_MISMATCH".to_string(),
                message: format!(
                    "template image '{}' is stored on node '{}' but placement selected node '{}'",
                    template.image_id.as_deref().unwrap_or(&image_ref),
                    image_node_id,
                    node_id
                ),
            });
        }
    }

    // Insert VM. This is the VM's first placement commit, so the generation
    // starts at 1.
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

    // The decision row references the VM, so it is written after the insert.
    PlacementRepository::record_decision_on(
        &mut tx,
        &chv_common::gen_resource_id(),
        &operation_id,
        &placement_request,
        &placement,
    )
    .await
    .map_err(super::vms::placement_error)?;

    // #972: initial resource creation writes generation 1. Both the vm_id and
    // its boot volume_id are new, so there is no prior intent to order
    // against; generations are scoped per resource and later mutations
    // reserve from the durable sequence.
    // Insert VM desired state. #1250: assign the stable platform UUID once.
    let platform_uuid = chv_common::platform::generate_platform_uuid();
    sqlx::query(
        r#"
        INSERT INTO vm_desired_state (vm_id, desired_generation, desired_status, desired_power_state, requested_by, target_node_id, cpu_count, memory_bytes, image_ref, cloud_init_userdata, platform_uuid, requested_at, updated_at)
        VALUES (?, 1, 'Pending', 'Running', ?, ?, ?, ?, ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))
        "#,
    )
    .bind(&vm_id)
    .bind(&claims.sub)
    .bind(&node_id)
    .bind(template.cpu_count)
    .bind(template.memory_bytes)
    .bind(&image_ref)
    .bind(&cloud_init_userdata)
    .bind(&platform_uuid)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to insert vm_desired_state: {}", e)))?;

    // Insert volume
    //
    // E07.2b (ADR-031 §3): the template's boot volume is a cluster-created
    // volume, so it takes the API default `migratable = true` on raw, not
    // the schema's legacy-row backfill (`raw` / `0`). Without this, every
    // template-created VM would be permanently ineligible for migration.
    sqlx::query(
        r#"
        INSERT INTO volumes (volume_id, node_id, display_name, owner_id, capacity_bytes, image_type, migratable, updated_at)
        VALUES (?, ?, ?, ?, ?, 'raw', 1, strftime('%Y-%m-%dT%H:%M:%SZ','now'))
        "#,
    )
    .bind(&volume_id)
    .bind(&node_id)
    .bind(format!("{}-disk", display_name))
    .bind(&claims.sub)
    .bind(volume_size_bytes)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to insert volume: {}", e)))?;

    // Insert volume desired state
    sqlx::query(
        r#"
        INSERT INTO volume_desired_state (volume_id, desired_generation, desired_status, requested_by, attached_vm_id, device_name, read_only, requested_at, updated_at)
        VALUES (?, 1, 'Pending', ?, ?, 'vda', 0, strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))
        "#,
    )
    .bind(&volume_id)
    .bind(&claims.sub)
    .bind(&vm_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to insert volume_desired_state: {}", e)))?;

    // Ensure network exists
    // #499: a tombstoned (deleted) network is treated as ABSENT here
    // (the NULL-safe DP9 predicate) — but its physical row survives as
    // the tombstone's anchor, so the re-create INSERT below would die
    // on the PK. The tombstone check right after turns that into the
    // clean refusal: instantiating a template whose network was deleted
    // fails loudly instead of resurrecting the network.
    let network_exists: Option<String> = sqlx::query_scalar(
        r#"
        SELECT n.network_id FROM networks n
        LEFT JOIN network_desired_state nds ON nds.network_id = n.network_id
        WHERE n.network_id = ?
          AND (nds.desired_status IS NULL OR nds.desired_status != 'Deleting')
        "#,
    )
    .bind(&network_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to check network: {}", e)))?;

    if network_exists.is_none() {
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
                "network '{}' has been deleted; create a network with this id first, \
                 or rebind the template",
                network_id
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
            VALUES (?, 1, 'Pending', '10.200.0.0/24', '10.200.0.1', 1, 'internal', 0, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))
            "#,
        )
        .bind(&network_id)
        .bind(&claims.sub)
        .execute(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("failed to insert network_desired_state: {}", e)))?;
    }

    // Fetch network CIDR for IP generation
    let network_cidr: String = sqlx::query_scalar(
        "SELECT COALESCE(cidr, '') FROM network_desired_state WHERE network_id = ?",
    )
    .bind(&network_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to fetch network cidr: {}", e)))?;

    // Insert NIC
    let nic_id = format!("{}-{}", vm_id, network_id);
    let mac_address = crate::handlers::vms::generate_mac(&vm_id, &network_id);
    let ip_address = crate::handlers::vms::generate_ip(&vm_id, &network_id, &network_cidr)
        .map_err(|reason| {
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
    let idempotency_key = format!("clone-vm-{}", vm_id);
    sqlx::query(
        r#"
        INSERT INTO operations (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, requested_by, desired_generation, requested_at, created_at, updated_at)
        VALUES (?, ?, 'vm', ?, 'CreateVm', 'Accepted', ?, 1, strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))
        "#,
    )
    .bind(&operation_id)
    .bind(&idempotency_key)
    .bind(&vm_id)
    .bind(&claims.sub)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to insert operation: {}", e)))?;

    ticket.set_resource(Some("vm"), Some(&vm_id));
    ticket.set_operation_id(&operation_id);
    commit_adopted_mutation(tx, ticket.as_ref()).await?;
    state.cache.invalidate("vms:").await;
    state.cache.invalidate("volumes:").await;
    state.cache.invalidate("networks:").await;
    state.cache.invalidate("overview").await;

    Ok(Json(json!({
        "vm_id": vm_id,
        "name": display_name,
        "operation_id": operation_id,
        "status": "Accepted",
    })))
}

// ---------------------------------------------------------------------------
// Cloud-init Templates
// ---------------------------------------------------------------------------

#[derive(sqlx::FromRow)]
struct CloudInitTemplateRow {
    template_id: String,
    name: String,
    description: Option<String>,
    content: String,
    created_at: String,
}

pub async fn list_cloud_init_templates(
    crate::auth::BearerToken(_claims): crate::auth::BearerToken,
    State(state): State<AppState>,
) -> Result<Json<Value>, BffError> {
    let rows = sqlx::query_as::<_, CloudInitTemplateRow>(
        r#"
        SELECT
            template_id,
            name,
            description,
            content,
            created_at
        FROM cloud_init_templates
        ORDER BY created_at DESC
        "#,
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to list cloud_init_templates: {}", e)))?;

    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            // Extract template variables ({{variable_name}} pattern)
            let variables = extract_template_variables(&r.content);
            json!({
                "id": r.template_id,
                "name": r.name,
                "description": r.description.unwrap_or_default(),
                "content": r.content,
                "variables": variables,
                "created_at": r.created_at,
            })
        })
        .collect();

    Ok(Json(json!(items)))
}

pub async fn create_cloud_init_template(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let name = payload
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| BffError::BadRequest("missing name".into()))?;

    let description = payload
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let content = payload
        .get("content")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let template_id = chv_common::gen_resource_id();

    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin transaction: {}", e)))?;
    sqlx::query(
        r#"INSERT INTO cloud_init_templates
           (template_id, name, description, content, created_at, updated_at)
           VALUES (?, ?, ?, ?,
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
    )
    .bind(&template_id)
    .bind(name)
    .bind(description)
    .bind(content)
    .execute(&mut *tx)
    .await
    .map_err(|e| BffError::Internal(format!("failed to create cloud_init_template: {}", e)))?;
    ticket.set_resource(Some("cloud_init_template"), Some(&template_id));
    commit_adopted_mutation(tx, ticket.as_ref()).await?;

    let variables = extract_template_variables(content);
    state.cache.invalidate("overview").await;

    Ok(Json(json!({
        "id": template_id,
        "name": name,
        "description": description,
        "content": content,
        "variables": variables,
        "created_at": chv_common::datetime::format_rfc3339_seconds(time::OffsetDateTime::now_utc()),
    })))
}

pub async fn delete_cloud_init_template(
    crate::auth::BearerToken(claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    ticket: AuditTicket,
    Path(template_id): Path<String>,
) -> Result<Json<Value>, BffError> {
    crate::auth::require_operator_or_admin(&claims)?;
    let mut tx = state
        .pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| BffError::Internal(format!("failed to begin transaction: {}", e)))?;
    let exists: bool =
        sqlx::query_scalar("SELECT COUNT(*) > 0 FROM cloud_init_templates WHERE template_id = ?")
            .bind(&template_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| BffError::Internal(format!("db error: {}", e)))?;

    if !exists {
        return Err(BffError::NotFound(format!(
            "cloud-init template {} not found",
            template_id
        )));
    }

    sqlx::query("DELETE FROM cloud_init_templates WHERE template_id = ?")
        .bind(&template_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("failed to delete cloud_init_template: {}", e)))?;
    ticket.set_resource(Some("cloud_init_template"), Some(&template_id));
    commit_adopted_mutation(tx, ticket.as_ref()).await?;
    state.cache.invalidate("overview").await;

    Ok(Json(json!({
        "deleted": true,
        "id": template_id,
    })))
}

pub async fn render_cloud_init_template(
    crate::auth::BearerToken(_claims): crate::auth::BearerToken,
    State(state): State<AppState>,
    Path(template_id): Path<String>,
    axum::Json(payload): axum::Json<Value>,
) -> Result<Json<Value>, BffError> {
    let row = sqlx::query_as::<_, CloudInitTemplateRow>(
        r#"
        SELECT
            template_id,
            name,
            description,
            content,
            created_at
        FROM cloud_init_templates
        WHERE template_id = ?
        "#,
    )
    .bind(&template_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("failed to fetch cloud_init_template: {}", e)))?
    .ok_or_else(|| BffError::NotFound(format!("cloud-init template {} not found", template_id)))?;

    let mut rendered = row.content;
    if let Some(vars) = payload.get("variables").and_then(|v| v.as_object()) {
        for (key, value) in vars {
            let placeholder = format!("{{{{{}}}}}", key);
            rendered = rendered.replace(&placeholder, value.as_str().unwrap_or(""));
        }
    }

    Ok(Json(json!({
        "rendered": rendered,
        "template_id": template_id,
        "template_name": row.name,
    })))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Extract `{{variable}}` placeholders from a template content string.
fn extract_template_variables(content: &str) -> Vec<String> {
    let mut vars = Vec::new();
    let mut remaining = content;
    while let Some(start) = remaining.find("{{") {
        remaining = &remaining[start + 2..];
        if let Some(end) = remaining.find("}}") {
            let var = remaining[..end].trim().to_string();
            if !var.is_empty() && !vars.contains(&var) {
                vars.push(var);
            }
            remaining = &remaining[end + 2..];
        } else {
            break;
        }
    }
    vars
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_no_variables() {
        assert!(extract_template_variables("no vars here").is_empty());
    }

    #[test]
    fn extract_single_variable() {
        let vars = extract_template_variables("hello {{name}}!");
        assert_eq!(vars, vec!["name"]);
    }

    #[test]
    fn extract_multiple_variables() {
        let vars = extract_template_variables("{{a}} and {{b}} and {{a}}");
        assert_eq!(vars, vec!["a", "b"]);
    }
}
