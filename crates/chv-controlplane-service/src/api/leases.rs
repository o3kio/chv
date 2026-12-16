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
//! * a second confirmation that re-types the inspected `holder_node_id`
//!   (and, for a `suspect` row, its durable `violation_reason`), so a
//!   copy/paste or stale UI cannot clear the row without the operator
//!   naming exactly what they saw;
//! * a non-empty reason, recorded durably in `volume_lease.release_reason`;
//! * the request itself is an `/admin/*` mutation, so the BFF audit
//!   middleware writes one `audit_log` row with the admin actor and final
//!   status (the request body is redacted by the classifier's normal rules).
//!
//! This is an **operator attestation, not a mechanical proof of death**. A
//! partitioned holder can keep writing until its renewal ladder self-pauses
//! (see the NFS cluster storage spec §5.6/§9.4). The API cannot observe the
//! holder's liveness; it records who asserted what, and the epoch fence plus
//! the holder's own self-pause are what bound the dual-write window.
//!
//! A healthy `held`/handoff row is refused; use the ordinary detach/release
//! path for those.

use axum::{extract::State, http::StatusCode, response::IntoResponse, Json};
use chv_controlplane_store::VolumeLeaseError;
use chv_controlplane_store::VolumeLeaseRepository;
use chv_controlplane_types::domain::{NodeId, ResourceId};
use chv_webui_bff::audit::AuditTicket;
use chv_webui_bff::AppState;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct ForceReleaseBody {
    /// The holder the operator observed in `GetVolumeLease`/the UI.
    pub holder_node_id: String,
    /// The epoch the operator observed. Must equal the live row's epoch.
    pub epoch: u64,
    /// Second confirmation: the operator re-types the `holder_node_id` they
    /// inspected. Must equal `holder_node_id` exactly.
    pub confirm_holder_node_id: String,
    /// For a `suspect` row, the operator echoes the `violation_reason` the
    /// lease status reported (the durable write-unfenced evidence). Required
    /// when the live row carries one; ignored for `fenced` rows.
    #[serde(default)]
    pub confirm_violation_reason: Option<String>,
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
    ticket: AuditTicket,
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
    // Second confirmation: the operator must re-type the holder they
    // inspected, and for a `suspect` row echo the durable
    // `violation_reason` the lease status reported. This is a deliberate
    // speed bump against a copy/pasted or stale command, not a proof of the
    // holder's liveness.
    let repo = VolumeLeaseRepository::new(state.pool.clone());
    let live = match repo.get(&volume).await {
        Ok(lease) => lease,
        Err(error) => {
            let (status, code) = lease_refusal(&error);
            return (
                status,
                Json(serde_json::json!({
                    "error": {
                        "code": code,
                        "message": error.to_string(),
                    }
                })),
            );
        }
    };
    let live_confirmation = live
        .as_ref()
        .map(|lease| (lease.state, lease.violation_reason.as_deref()));
    if let Some((code, message)) = force_release_confirmation_error(
        &body.holder_node_id,
        &body.confirm_holder_node_id,
        body.confirm_violation_reason.as_deref(),
        live_confirmation,
    ) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": {"code": code, "message": message}})),
        );
    }
    ticket.set_resource(Some("volume"), Some(volume.as_str()));
    ticket.set_final_outcome(chv_controlplane_store::AUDIT_OUTCOME_SUCCESS, 200);
    let insert = ticket.as_ref().map(|t| t.outbox_insert());
    match repo
        .force_release_with_audit(
            &volume,
            &claims.sub,
            &body.reason,
            &holder,
            body.epoch,
            chv_common::now_unix_ms(),
            insert.as_ref(),
        )
        .await
    {
        Ok(cleared) => {
            if insert.is_some() {
                ticket.mark_committed();
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "volume_id": volume.as_str(),
                    "holder_node_id": holder.as_str(),
                    "epoch": body.epoch,
                    "cleared": cleared,
                    "operator": claims.sub,
                })),
            )
        }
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

/// Pure confirmation gate for the admin force-release body. Returns the
/// `(code, message)` to refuse with, or `None` when the operator named the
/// holder it inspected (and, for a `suspect` row with durable evidence, echoed
/// that evidence).
fn force_release_confirmation_error(
    holder_node_id: &str,
    confirm_holder_node_id: &str,
    confirm_violation_reason: Option<&str>,
    live: Option<(chv_controlplane_store::LeaseState, Option<&str>)>,
) -> Option<(&'static str, &'static str)> {
    if confirm_holder_node_id != holder_node_id {
        return Some((
            "NFS_FORCE_RELEASE_HOLDER_CONFIRMATION_REQUIRED",
            "confirm_holder_node_id must repeat holder_node_id exactly",
        ));
    }
    if let Some((chv_controlplane_store::LeaseState::Suspect, Some(expected))) = live {
        let expected = expected.trim();
        if !expected.is_empty() && confirm_violation_reason.map(str::trim) != Some(expected) {
            return Some((
                "NFS_FORCE_RELEASE_VIOLATION_CONFIRMATION_REQUIRED",
                "confirm_violation_reason must echo the suspect row's reported violation_reason",
            ));
        }
    }
    None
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
        VolumeLeaseError::Corrupt { .. }
        | VolumeLeaseError::Database(_)
        | VolumeLeaseError::Audit(_) => (StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL"),
        _ => (StatusCode::CONFLICT, "NFS_LEASE_REFUSED"),
    }
}

#[cfg(test)]
mod tests {
    use super::force_release_confirmation_error;
    use chv_controlplane_store::LeaseState;

    #[test]
    fn force_release_requires_the_holder_to_be_retyped() {
        assert_eq!(
            force_release_confirmation_error("node-a", "node-b", None, None).map(|(code, _)| code),
            Some("NFS_FORCE_RELEASE_HOLDER_CONFIRMATION_REQUIRED")
        );
        assert!(force_release_confirmation_error("node-a", "node-a", None, None).is_none());
    }

    #[test]
    fn suspect_force_release_requires_the_violation_reason_echo() {
        let suspect = Some((LeaseState::Suspect, Some("write_unfenced: pause failed")));
        assert_eq!(
            force_release_confirmation_error("node-a", "node-a", None, suspect)
                .map(|(code, _)| code),
            Some("NFS_FORCE_RELEASE_VIOLATION_CONFIRMATION_REQUIRED")
        );
        assert_eq!(
            force_release_confirmation_error("node-a", "node-a", Some("different"), suspect)
                .map(|(code, _)| code),
            Some("NFS_FORCE_RELEASE_VIOLATION_CONFIRMATION_REQUIRED")
        );
        assert!(force_release_confirmation_error(
            "node-a",
            "node-a",
            Some("write_unfenced: pause failed"),
            suspect
        )
        .is_none());
        // Fenced rows carry no violation evidence; the holder re-type alone
        // is the confirmation.
        assert!(force_release_confirmation_error(
            "node-a",
            "node-a",
            None,
            Some((LeaseState::Fenced, None))
        )
        .is_none());
        // A suspect row without recorded evidence cannot demand an echo it
        // never reported.
        assert!(force_release_confirmation_error(
            "node-a",
            "node-a",
            None,
            Some((LeaseState::Suspect, None))
        )
        .is_none());
    }
}
