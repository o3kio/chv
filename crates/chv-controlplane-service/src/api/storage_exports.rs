//! Admin API for the portable NFS export registry (E07, #893).
//!
//! The registry is deliberately admin-owned: an `export_ref` is the stable
//! identity a volume links to, while the actual per-node mount path is an
//! observation in `node_nfs_mounts`. These routes manage the stable
//! `(server, export_path)` identity and its policy fields; they never mount
//! anything and never manufacture a per-node path. The canonical identity is
//! immutable for an existing `export_id`: `PUT`/`PATCH` may replace mutable
//! fields only, and a request that changes `(server, export_path)` is
//! refused with `409` (register a new `export_id` to move identity).
//!
//! Routes (all under the router's `admin_middleware`):
//!
//! * `GET    /admin/storage/exports`
//! * `POST   /admin/storage/exports`
//! * `GET    /admin/storage/exports/:export_id`
//! * `PUT    /admin/storage/exports/:export_id` (also `PATCH`, full replace of mutable fields)
//! * `DELETE /admin/storage/exports/:export_id`
//!
//! A delete is refused while any **live** volume (the shared `live_volumes`
//! view: a `volumes` row without a terminal `Succeeded` `DeleteVolume`
//! tombstone) still names the export. Operators should disable an in-use
//! export instead; disabling refuses new linked placement (volume create,
//! VM create, attach, and VM start) with `NFS_EXPORT_DISABLED`, while cleanup
//! paths (detach and delete) continue to resolve the disabled export when the
//! target node's fresh canonical identity still matches. All other resolver
//! safety gates (unknown/ambiguous identity, freshness, eligibility, UID/GID,
//! and advertised `nfs`) remain fail-closed in both modes. If only terminal
//! `DeleteVolume` tombstones remain, `DELETE` clears their `export_ref` and
//! deletes the registry row in one `BEGIN IMMEDIATE` transaction, preserving
//! the historical volume rows for idempotency/audit.
//!
//! Every successful mutation commits its audit-outbox row in the same
//! `BEGIN IMMEDIATE` transaction as the registry change; create pre-stamps
//! `success`/201 and replace/delete pre-stamp `success`/200. A failed or
//! no-op request enqueues nothing and is recorded by the middleware's direct
//! failed-row path.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use chv_controlplane_store::{
    ExportIdentity, StorageExportInput, StorageExportRecord, StorageExportRepository, StoreError,
    AUDIT_OUTCOME_SUCCESS,
};
use chv_webui_bff::{audit::AuditTicket, AppState, BffError};
use serde::Deserialize;
use serde_json::{json, Value};

const MAX_EXPORT_ID_BYTES: usize = 128;
const MAX_TEXT_FIELD_BYTES: usize = 4096;

#[derive(Debug, Deserialize)]
pub struct StorageExportBody {
    /// Required for create; optional on update, where it must match the path.
    #[serde(default)]
    pub export_id: Option<String>,
    pub server: String,
    pub export_path: String,
    #[serde(default)]
    pub mount_path: Option<String>,
    #[serde(default)]
    pub nfs_version: Option<String>,
    #[serde(default)]
    pub options: Option<String>,
    #[serde(default)]
    pub uid: Option<i64>,
    #[serde(default)]
    pub gid: Option<i64>,
    #[serde(default = "default_overcommit_ratio")]
    pub overcommit_ratio: f64,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_overcommit_ratio() -> f64 {
    1.0
}

fn default_enabled() -> bool {
    true
}

fn bad_request(message: impl Into<String>) -> BffError {
    BffError::BadRequest(message.into())
}

fn validate_export_id(export_id: &str) -> Result<(), BffError> {
    if export_id.is_empty()
        || export_id.len() > MAX_EXPORT_ID_BYTES
        || !chv_common::is_safe_id(export_id)
    {
        return Err(bad_request(format!(
            "export_id must be 1..={MAX_EXPORT_ID_BYTES} ASCII alphanumeric, '.', '_' or '-' \
             characters and must not contain '..'"
        )));
    }
    Ok(())
}

fn clean_optional(value: Option<&str>, field: &str) -> Result<Option<String>, BffError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if value.len() > MAX_TEXT_FIELD_BYTES || value.contains('\0') {
        return Err(bad_request(format!(
            "{field} must be at most {MAX_TEXT_FIELD_BYTES} bytes and contain no NUL bytes"
        )));
    }
    Ok(Some(value.to_string()))
}

fn input_from_body(
    export_id: String,
    body: StorageExportBody,
) -> Result<StorageExportInput, BffError> {
    validate_export_id(&export_id)?;

    let server = body.server.trim().to_string();
    let export_path = body.export_path.trim().to_string();
    if ExportIdentity::new(&server, &export_path).is_none() {
        return Err(bad_request(
            "server must be a non-empty NFS server name/address without slashes or whitespace; \
             export_path must be absolute",
        ));
    }

    let mount_path = clean_optional(body.mount_path.as_deref(), "mount_path")?;
    if let Some(path) = mount_path.as_deref() {
        if !path.starts_with('/') {
            return Err(bad_request(
                "mount_path is informational and must be an absolute path when supplied",
            ));
        }
    }
    let nfs_version = clean_optional(body.nfs_version.as_deref(), "nfs_version")?;
    let options = clean_optional(body.options.as_deref(), "options")?;

    for (field, value) in [("uid", body.uid), ("gid", body.gid)] {
        if let Some(value) = value {
            if !(0..=i64::from(u32::MAX)).contains(&value) {
                return Err(bad_request(format!(
                    "{field} must be a numeric NFS owner/group id between 0 and {}",
                    u32::MAX
                )));
            }
        }
    }
    if !body.overcommit_ratio.is_finite() || body.overcommit_ratio <= 0.0 {
        return Err(bad_request(
            "overcommit_ratio must be a finite number greater than zero",
        ));
    }

    Ok(StorageExportInput {
        export_id,
        server,
        export_path,
        mount_path,
        nfs_version,
        options,
        uid: body.uid,
        gid: body.gid,
        overcommit_ratio: body.overcommit_ratio,
        enabled: body.enabled,
    })
}

fn store_error(context: &str, error: StoreError) -> BffError {
    match error {
        StoreError::Conflict { .. } => BffError::Conflict(error.to_string()),
        StoreError::InvalidConfiguration { .. } => BffError::BadRequest(error.to_string()),
        other => {
            tracing::error!(error = %other, context, "storage export registry operation failed");
            BffError::Internal(format!("{context}: {other}"))
        }
    }
}

fn export_json(record: &StorageExportRecord) -> Value {
    json!({ "export": record })
}

pub async fn list_exports(State(state): State<AppState>) -> Result<Json<Value>, BffError> {
    let exports = StorageExportRepository::new(state.pool.clone())
        .list()
        .await
        .map_err(|error| store_error("failed to list exports", error))?;
    Ok(Json(json!({ "exports": exports })))
}

pub async fn get_export(
    State(state): State<AppState>,
    Path(export_id): Path<String>,
) -> Result<Json<Value>, BffError> {
    validate_export_id(&export_id)?;
    let export = StorageExportRepository::new(state.pool.clone())
        .get(&export_id)
        .await
        .map_err(|error| store_error("failed to read export", error))?
        .ok_or_else(|| BffError::NotFound(format!("export '{export_id}' not found")))?;
    Ok(Json(export_json(&export)))
}

pub async fn create_export(
    State(state): State<AppState>,
    ticket: AuditTicket,
    Json(body): Json<StorageExportBody>,
) -> Result<impl IntoResponse, BffError> {
    let export_id = body
        .export_id
        .clone()
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| bad_request("missing export_id"))?;
    let input = input_from_body(export_id.clone(), body)?;
    ticket.set_resource(Some("export"), Some(&export_id));
    ticket.set_final_outcome(AUDIT_OUTCOME_SUCCESS, 201);
    let audit = ticket.as_ref().map(|ticket| ticket.outbox_insert());

    let repo = StorageExportRepository::new(state.pool.clone());
    let export = repo
        .create_with_audit(&input, audit.as_ref())
        .await
        .map_err(|error| store_error("failed to create export", error))?;
    ticket.mark_committed();
    Ok((StatusCode::CREATED, Json(export_json(&export))))
}

pub async fn replace_export(
    State(state): State<AppState>,
    ticket: AuditTicket,
    Path(export_id): Path<String>,
    Json(body): Json<StorageExportBody>,
) -> Result<Json<Value>, BffError> {
    validate_export_id(&export_id)?;
    if let Some(body_id) = body.export_id.as_deref() {
        if body_id.trim() != export_id {
            return Err(bad_request(
                "export_id in the body must match the path export_id (ids are immutable)",
            ));
        }
    }
    let input = input_from_body(export_id.clone(), body)?;
    ticket.set_resource(Some("export"), Some(&export_id));
    ticket.set_final_outcome(AUDIT_OUTCOME_SUCCESS, 200);
    let audit = ticket.as_ref().map(|ticket| ticket.outbox_insert());

    let repo = StorageExportRepository::new(state.pool.clone());
    let replaced = repo
        .replace_with_audit(&input, audit.as_ref())
        .await
        .map_err(|error| store_error("failed to update export", error))?;
    let Some(export) = replaced else {
        return Err(BffError::NotFound(format!(
            "export '{export_id}' not found"
        )));
    };
    ticket.mark_committed();
    Ok(Json(export_json(&export)))
}

pub async fn delete_export(
    State(state): State<AppState>,
    ticket: AuditTicket,
    Path(export_id): Path<String>,
) -> Result<Json<Value>, BffError> {
    validate_export_id(&export_id)?;
    ticket.set_resource(Some("export"), Some(&export_id));
    ticket.set_final_outcome(AUDIT_OUTCOME_SUCCESS, 200);
    let audit = ticket.as_ref().map(|ticket| ticket.outbox_insert());

    let deleted = StorageExportRepository::new(state.pool.clone())
        .delete_with_audit(&export_id, audit.as_ref())
        .await
        .map_err(|error| store_error("failed to delete export", error))?;
    if !deleted {
        return Err(BffError::NotFound(format!(
            "export '{export_id}' not found"
        )));
    }
    ticket.mark_committed();
    Ok(Json(json!({ "deleted": true, "export_id": export_id })))
}
