//! Browser-authenticated (BFF) routes for online node enrollment (#1350).
//!
//! These routes live beside the BFF's `/v1` surface and follow the same
//! authentication, CSRF, audit-adoption, and error conventions as
//! [`crate::api::agent_admin`]. The read routes are viewer-tier; invitation
//! creation/cancellation is admin-only and audited through the BFF mutation
//! middleware. Every response — success or error — is marked `no-store` so a
//! one-time join bundle can never be retained by a browser or intermediary.

use crate::audit_coupling::AdoptedAudit;
use crate::error::ControlPlaneServiceError;
use crate::node_enrollment::{
    CreateInvitationRequest, CreateJoinTokenRequest, NodeEnrollmentService,
};
use axum::extract::{Path, Query, Request};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use chv_controlplane_store::{EnrollmentInvitationView, NodeJoinTokenView, AUDIT_OUTCOME_SUCCESS};
use chv_webui_bff::audit::AuditTicket;
use chv_webui_bff::auth::{require_admin, BearerToken};
use chv_webui_bff::AppState;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

pub struct NodeEnrollmentAdminState {
    pub service: Arc<NodeEnrollmentService>,
}

fn err(status: StatusCode, code: &str, message: impl std::fmt::Display) -> Response {
    (
        status,
        Json(json!({
            "message": message.to_string(),
            "code": code,
        })),
    )
        .into_response()
}

fn service_error(error: ControlPlaneServiceError) -> Response {
    match error {
        ControlPlaneServiceError::ClusterApi {
            status,
            code,
            message,
        } => err(
            StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            &code,
            message,
        ),
        ControlPlaneServiceError::InvalidArgument(message) => {
            err(StatusCode::BAD_REQUEST, "INVALID_ARGUMENT", message)
        }
        ControlPlaneServiceError::PermissionDenied(message) => {
            err(StatusCode::FORBIDDEN, "PERMISSION_DENIED", message)
        }
        ControlPlaneServiceError::Unauthorized(message) => {
            err(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", message)
        }
        ControlPlaneServiceError::NotFound(message) => {
            err(StatusCode::NOT_FOUND, "NOT_FOUND", message)
        }
        ControlPlaneServiceError::Conflict(message) => {
            err(StatusCode::CONFLICT, "CONFLICT", message)
        }
        other => {
            tracing::warn!(error = %other, "node enrollment request failed");
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "INTERNAL_ERROR",
                "node enrollment request failed",
            )
        }
    }
}

pub async fn no_store_headers(req: Request, next: Next) -> Response {
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    headers.insert(
        header::HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    response
}

fn invitation_json(row: &EnrollmentInvitationView) -> serde_json::Value {
    json!({
        "invitation_id": row.invitation_id,
        "node_id": row.node_id,
        "display_name": row.display_name,
        "expected_advertise_addr": row.expected_advertise_addr,
        "intent_kind": row.intent_kind,
        "bootstrap_certificate_serial": row.bootstrap_certificate_serial,
        "bootstrap_not_after": row.bootstrap_not_after,
        "status": row.status,
        "expires_at": row.expires_at,
        "created_at": row.created_at,
        "created_by": row.created_by,
        "consumed_at": row.consumed_at,
        "consumed_by_node_id": row.consumed_by_node_id,
        "cancelled_at": row.cancelled_at,
        "cancelled_by": row.cancelled_by,
        "cancel_reason": row.cancel_reason,
    })
}

fn join_token_json(row: &NodeJoinTokenView) -> serde_json::Value {
    json!({
        "token_id": row.token_id,
        "label": row.label,
        "intended_node_id": row.intended_node_id,
        "max_uses": row.max_uses,
        "use_count": row.use_count,
        "expires_at": row.expires_at,
        "created_at": row.created_at,
        "created_by": row.created_by,
        "last_used_at": row.last_used_at,
        "revoked_at": row.revoked_at,
        "revoked_by": row.revoked_by,
        "revoke_reason": row.revoke_reason,
    })
}

#[derive(Deserialize)]
struct ListInvitationsQuery {
    #[serde(default)]
    limit: Option<i64>,
}

async fn capabilities(
    Extension(st): Extension<Arc<NodeEnrollmentAdminState>>,
    _token: BearerToken,
) -> Response {
    (
        StatusCode::OK,
        Json(json!({
            "schema_version": 1,
            "capabilities": st.service.capabilities(),
        })),
    )
        .into_response()
}

async fn list_invitations(
    Extension(st): Extension<Arc<NodeEnrollmentAdminState>>,
    _token: BearerToken,
    Query(query): Query<ListInvitationsQuery>,
) -> Response {
    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    match st.service.list_invitations(limit).await {
        Ok(rows) => {
            let invitations: Vec<serde_json::Value> = rows.iter().map(invitation_json).collect();
            (
                StatusCode::OK,
                Json(json!({
                    "schema_version": 1,
                    "invitations": invitations,
                    "capabilities": st.service.capabilities(),
                })),
            )
                .into_response()
        }
        Err(error) => service_error(error),
    }
}

async fn get_invitation(
    Extension(st): Extension<Arc<NodeEnrollmentAdminState>>,
    _token: BearerToken,
    Path(invitation_id): Path<String>,
) -> Response {
    if invitation_id.trim().is_empty() {
        return err(
            StatusCode::BAD_REQUEST,
            "NODE_ENROLLMENT_ID_INVALID",
            "invitation_id must not be empty",
        );
    }
    match st.service.get_invitation(&invitation_id).await {
        Ok(Some(row)) => (
            StatusCode::OK,
            Json(json!({
                "schema_version": 1,
                "invitation": invitation_json(&row),
            })),
        )
            .into_response(),
        Ok(None) => err(
            StatusCode::NOT_FOUND,
            "NODE_ENROLLMENT_INVITATION_NOT_FOUND",
            format!("enrollment invitation {invitation_id} does not exist"),
        ),
        Err(error) => service_error(error),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateInvitationBody {
    node_id: String,
    #[serde(default)]
    display_name: Option<String>,
    expected_advertise_addr: String,
    #[serde(default)]
    expires_in_seconds: Option<u64>,
}

async fn create_invitation(
    Extension(st): Extension<Arc<NodeEnrollmentAdminState>>,
    token: BearerToken,
    ticket: AuditTicket,
    Json(body): Json<CreateInvitationBody>,
) -> Response {
    if let Err(response) = admin_and_password(&token) {
        return response;
    }
    // The invitation id is minted inside the service transaction; the node
    // id is the deterministic subject known before the call. Bodies,
    // tokens, private keys, and PEM material are never placed in audits.
    ticket.set_resource(Some("node_enrollment_invitation"), Some(&body.node_id));
    ticket.set_final_outcome(AUDIT_OUTCOME_SUCCESS, 201);
    let insert = ticket.as_ref().map(|t| t.outbox_insert());
    let committed = ticket.as_ref().map(|t| t.committed_flag());
    let adopted = insert
        .as_ref()
        .zip(committed)
        .map(|(insert, committed)| AdoptedAudit::new(insert, committed));
    let request = CreateInvitationRequest {
        node_id: body.node_id,
        display_name: body.display_name,
        expected_advertise_addr: body.expected_advertise_addr,
        expires_in_seconds: body.expires_in_seconds,
    };
    match st
        .service
        .create_invitation(request, &token.0.username, adopted.as_ref())
        .await
    {
        Ok(created) => {
            ticket.set_resource(
                Some("node_enrollment_invitation"),
                Some(&created.invitation.invitation_id),
            );
            (
                StatusCode::CREATED,
                Json(json!({
                    "schema_version": 1,
                    "invitation": invitation_json(&created.invitation),
                    "bundle_filename": created.bundle_filename,
                    "join_bundle": created.join_bundle,
                })),
            )
                .into_response()
        }
        Err(error) => service_error(error),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelInvitationBody {
    invitation_id: String,
    #[serde(default)]
    reason: Option<String>,
}

async fn cancel_invitation(
    Extension(st): Extension<Arc<NodeEnrollmentAdminState>>,
    token: BearerToken,
    ticket: AuditTicket,
    Json(body): Json<CancelInvitationBody>,
) -> Response {
    if let Err(response) = admin_and_password(&token) {
        return response;
    }
    ticket.set_resource(
        Some("node_enrollment_invitation"),
        Some(&body.invitation_id),
    );
    ticket.set_final_outcome(AUDIT_OUTCOME_SUCCESS, 200);
    let insert = ticket.as_ref().map(|t| t.outbox_insert());
    let committed = ticket.as_ref().map(|t| t.committed_flag());
    let adopted = insert
        .as_ref()
        .zip(committed)
        .map(|(insert, committed)| AdoptedAudit::new(insert, committed));
    match st
        .service
        .cancel_invitation(
            &body.invitation_id,
            &token.0.username,
            body.reason.as_deref(),
            adopted.as_ref(),
        )
        .await
    {
        Ok(cancelled) => (
            StatusCode::OK,
            Json(json!({
                "schema_version": 1,
                "invitation": invitation_json(&cancelled.invitation),
                "changed": cancelled.changed,
            })),
        )
            .into_response(),
        Err(error) => service_error(error),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateJoinTokenBody {
    label: String,
    #[serde(default)]
    intended_node_id: Option<String>,
    #[serde(default)]
    ttl_seconds: Option<u64>,
    #[serde(default)]
    max_uses: Option<i64>,
}

async fn create_join_token(
    Extension(st): Extension<Arc<NodeEnrollmentAdminState>>,
    token: BearerToken,
    ticket: AuditTicket,
    Json(body): Json<CreateJoinTokenBody>,
) -> Response {
    if let Err(response) = admin_and_password(&token) {
        return response;
    }
    ticket.set_resource(Some("node_join_token"), body.intended_node_id.as_deref());
    ticket.set_final_outcome(AUDIT_OUTCOME_SUCCESS, 201);
    let insert = ticket.as_ref().map(|t| t.outbox_insert());
    let committed = ticket.as_ref().map(|t| t.committed_flag());
    let adopted = insert
        .as_ref()
        .zip(committed)
        .map(|(insert, committed)| AdoptedAudit::new(insert, committed));
    let request = CreateJoinTokenRequest {
        label: body.label,
        intended_node_id: body.intended_node_id,
        ttl_seconds: body.ttl_seconds,
        max_uses: body.max_uses,
    };
    match st
        .service
        .create_join_token(request, &token.0.username, adopted.as_ref())
        .await
    {
        Ok(created) => {
            ticket.set_resource(Some("node_join_token"), Some(&created.token_id));
            (
                StatusCode::CREATED,
                Json(json!({
                    "schema_version": 1,
                    "token": created.token,
                    "token_id": created.token_id,
                    "expires_at": created.expires_at,
                    "max_uses": created.max_uses,
                    "control_plane_url": created.control_plane_url,
                    "ca_fingerprint_sha256": created.ca_fingerprint_sha256,
                    "one_liner": created.one_liner,
                    "join_token": join_token_json(&created.token_view),
                })),
            )
                .into_response()
        }
        Err(error) => service_error(error),
    }
}

async fn list_join_tokens(
    Extension(st): Extension<Arc<NodeEnrollmentAdminState>>,
    token: BearerToken,
) -> Response {
    if let Err(response) = admin_and_password(&token) {
        return response;
    }
    match st.service.list_join_tokens().await {
        Ok(rows) => {
            let tokens: Vec<serde_json::Value> = rows.iter().map(join_token_json).collect();
            (
                StatusCode::OK,
                Json(json!({
                    "schema_version": 1,
                    "join_tokens": tokens,
                })),
            )
                .into_response()
        }
        Err(error) => service_error(error),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevokeJoinTokenBody {
    token_id: String,
    #[serde(default)]
    reason: Option<String>,
}

async fn revoke_join_token(
    Extension(st): Extension<Arc<NodeEnrollmentAdminState>>,
    token: BearerToken,
    ticket: AuditTicket,
    Json(body): Json<RevokeJoinTokenBody>,
) -> Response {
    if let Err(response) = admin_and_password(&token) {
        return response;
    }
    ticket.set_resource(Some("node_join_token"), Some(&body.token_id));
    ticket.set_final_outcome(AUDIT_OUTCOME_SUCCESS, 200);
    let insert = ticket.as_ref().map(|t| t.outbox_insert());
    let committed = ticket.as_ref().map(|t| t.committed_flag());
    let adopted = insert
        .as_ref()
        .zip(committed)
        .map(|(insert, committed)| AdoptedAudit::new(insert, committed));
    match st
        .service
        .revoke_join_token(
            &body.token_id,
            &token.0.username,
            body.reason.as_deref(),
            adopted.as_ref(),
        )
        .await
    {
        Ok((view, changed)) => (
            StatusCode::OK,
            Json(json!({
                "schema_version": 1,
                "changed": changed,
                "join_token": join_token_json(&view),
            })),
        )
            .into_response(),
        Err(error) => service_error(error),
    }
}

fn admin_and_password(token: &BearerToken) -> Result<(), Response> {
    if token.0.must_change_password {
        return Err(err(
            StatusCode::FORBIDDEN,
            "PASSWORD_CHANGE_REQUIRED",
            "password change required before any other action",
        ));
    }
    require_admin(&token.0)
        .map_err(|_| err(StatusCode::FORBIDDEN, "FORBIDDEN", "admin role required"))
}

/// Viewer-tier routes (capabilities, invitation list/status polling).
///
/// The caller (`api::router`) attaches CSRF, role, and no-store middleware
/// around these routes; keeping the router layer-free lets the BFF state be
/// shared with the rest of the `/v1` surface without type gymnastics.
pub fn node_enrollment_viewer_router(state: Arc<NodeEnrollmentAdminState>) -> Router<AppState> {
    Router::new()
        .route("/v1/nodes/enrollment-capabilities", get(capabilities))
        .route("/v1/nodes/enrollment-invitations", get(list_invitations))
        .route(
            "/v1/nodes/enrollment-invitations/:invitation_id",
            get(get_invitation),
        )
        .layer(Extension(state))
}

/// Admin-tier routes (create/cancel invitation).
pub fn node_enrollment_admin_router(state: Arc<NodeEnrollmentAdminState>) -> Router<AppState> {
    Router::new()
        .route("/v1/nodes/enrollment-invitations", post(create_invitation))
        .route(
            "/v1/nodes/enrollment-invitations/cancel",
            post(cancel_invitation),
        )
        .route(
            "/v1/nodes/join-tokens",
            get(list_join_tokens).post(create_join_token),
        )
        .route("/v1/nodes/join-tokens/revoke", post(revoke_join_token))
        .layer(Extension(state))
}

/// Unauthenticated installer script served to fresh compute nodes by the
/// one-liner printed by `chvctl node join-token create`. This is the same
/// `scripts/install.sh` shipped in the release tarball; the companion
/// checksum lets the one-liner fail closed on a truncated/rewritten response.
const INSTALL_NODE_SCRIPT: &str = include_str!("../../../../scripts/install.sh");

pub async fn install_node_script() -> Response {
    (
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/x-shellscript; charset=utf-8"),
            ),
            (
                header::CONTENT_DISPOSITION,
                HeaderValue::from_static("attachment; filename=\"chv-install-node.sh\""),
            ),
        ],
        INSTALL_NODE_SCRIPT,
    )
        .into_response()
}

pub async fn install_node_checksum() -> Response {
    let digest = chv_common::sha256_hex_bytes(INSTALL_NODE_SCRIPT.as_bytes());
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        )],
        format!("{digest}  chv-install-node.sh\n"),
    )
        .into_response()
}
