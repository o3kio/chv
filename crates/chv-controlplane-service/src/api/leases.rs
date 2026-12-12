//! Operator reconciliation for a stuck volume lease (E07, D-CL1).
//!
//! `suspect` and `fenced` rows are deliberately terminal for the automatic
//! paths: expiry never frees them, and no agent may clear them. The only
//! escape hatch is this admin-only surface. It is fail-closed by design:
//!
//! * admin role (the router's `admin_middleware`);
//! * an explicit `confirm: "force-release"` body marker, so an accidental
//!   or replayed request cannot clear authority;
//! * the holder node + epoch the operator inspected, so a stale command
//!   never clears a newer claim;
//! * a non-empty reason, recorded durably in `volume_lease.release_reason`;
//! * the request itself is an `/admin/*` mutation, so the BFF audit
//!   middleware writes one `audit_log` row with the admin actor and final
//!   status (the request body is redacted by the classifier's normal rules).
//!
//! A healthy `held`/handoff row is refused; use the ordinary detach/release
//! path for those.

use axum::{extract::State, http::StatusCode, response::IntoResponse, Json};
use chv_controlplane_store::VolumeLeaseError;
use chv_controlplane_store::VolumeLeaseRepository;
use chv_controlplane_types::domain::{NodeId, ResourceId};
use chv_webui_bff::AppState;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct ForceReleaseBody {
    /// The holder the operator observed in `GetVolumeLease`/the UI.
    pub holder_node_id: String,
    /// The epoch the operator observed. Must equal the live row's epoch.
    pub epoch: u64,
    /// Why the operator is clearing the row. Required, non-empty, recorded.
    pub reason: String,
    /// Explicit destructive-action marker: exactly `"force-release"`.
    pub confirm: String,
}

pub async fn force_release_volume_lease(
    State(state): State<AppState>,
    // The router layers `admin_middleware` over this route; the extractor
    // gives the audited admin identity rather than a client-supplied
    // "operator" field.
    chv_webui_bff::auth::BearerToken(claims): chv_webui_bff::auth::BearerToken,
    axum::extract::Path(volume_id): axum::extract::Path<String>,
    Json(body): Json<ForceReleaseBody>,
) -> impl IntoResponse {
    if body.confirm != "force-release" {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": {
                    "code": "NFS_FORCE_RELEASE_CONFIRMATION_REQUIRED",
                    "message": "confirm must be exactly \"force-release\"",
                }
            })),
        );
    }
    let volume = match ResourceId::new(volume_id.clone()) {
        Ok(volume) => volume,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": {
                        "code": "INVALID_VOLUME_ID",
                        "message": error.to_string(),
                    }
                })),
            )
        }
    };
    let holder = match NodeId::new(body.holder_node_id.clone()) {
        Ok(node) => node,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": {
                        "code": "INVALID_NODE_ID",
                        "message": error.to_string(),
                    }
                })),
            )
        }
    };
    let repo = VolumeLeaseRepository::new(state.pool.clone());
    match repo
        .force_release(
            &volume,
            &claims.sub,
            &body.reason,
            &holder,
            body.epoch,
            chv_common::now_unix_ms(),
        )
        .await
    {
        Ok(cleared) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "volume_id": volume.as_str(),
                "holder_node_id": holder.as_str(),
                "epoch": body.epoch,
                "cleared": cleared,
                "operator": claims.sub,
            })),
        ),
        Err(error) => {
            let (status, code) = lease_refusal(&error);
            (
                status,
                Json(serde_json::json!({
                    "error": {
                        "code": code,
                        "message": error.to_string(),
                    }
                })),
            )
        }
    }
}

fn lease_refusal(error: &VolumeLeaseError) -> (StatusCode, &'static str) {
    match error {
        VolumeLeaseError::Stale { .. } => (StatusCode::CONFLICT, "NFS_LEASE_STALE"),
        VolumeLeaseError::Fenced { .. } => (StatusCode::CONFLICT, "NFS_LEASE_FENCED"),
        VolumeLeaseError::Suspect { .. } => (StatusCode::CONFLICT, "NFS_LEASE_SUSPECT"),
        VolumeLeaseError::Invalid { reason } if reason.contains("NFS_FORCE_RELEASE_REFUSED") => {
            (StatusCode::CONFLICT, "NFS_FORCE_RELEASE_REFUSED")
        }
        VolumeLeaseError::Invalid { .. } => (StatusCode::BAD_REQUEST, "NFS_LEASE_INVALID"),
        VolumeLeaseError::NotFound { .. } => (StatusCode::NOT_FOUND, "NOT_FOUND"),
        VolumeLeaseError::Corrupt { .. } | VolumeLeaseError::Database(_) => {
            (StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL")
        }
        _ => (StatusCode::CONFLICT, "NFS_LEASE_REFUSED"),
    }
}
