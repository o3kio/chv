//! Browser-authenticated (BFF) routes for the optional guest
//! monitoring agent (query/alerts contract v1's
//! `/v1/monitoring/agents` surface; ADR-026, campaign #602 prompt 03).
//!
//! These are the operator surfaces: agent inventory (viewer tier),
//! claim issuance and credential lifecycle actions (operator tier).
//! They live beside — never inside — the agent-authenticated ingest
//! routes (`agent_routes.rs`): browser sessions and agent credentials
//! are different authentication domains and must never share a
//! middleware.
//!
//! Honesty rules:
//! - The enrollment claim is shown exactly once at issuance and never
//!   persisted in plaintext or echoed back afterwards.
//! - Agent state uses the security contract's wire vocabulary
//!   (`unenrolled`, `enrolling`, `active`, `renewal_due`, `offline`,
//!   `expired`, `revoked`) plus one documented extension,
//!   `identity_conflict`, for the cloned-image signal (a flagged agent
//!   is blocked from reporting until an authorized reset — that is
//!   neither `active` nor honestly `revoked`).
//! - When guest ingestion is not configured, these routes answer
//!   typed `guest_ingestion_disabled` errors, not empty lists that
//!   would read as "no agents enrolled".
//!
//! Known limitation (documented, not papered over): these routes scope
//! by the operator's auth tier only, matching the single-tenant BFF —
//! any operator may act on any VM's agent. The security contract's
//! cross-project isolation clause applies once the BFF grows
//! multi-tenant authorization; wiring it here must not be forgotten.

use crate::audit_coupling::AdoptedAudit;
use crate::monitoring_agent::MonitoringAgentService;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use chv_controlplane_store::{MonitoringAgentRow, AUDIT_OUTCOME_SUCCESS};
use chv_webui_bff::audit::AuditTicket;
use chv_webui_bff::auth::BearerToken;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

/// Cap on the inventory listing (paginated in v1 by `limit`).
const MAX_LIST_AGENTS: u32 = 200;

pub struct AgentAdminState {
    pub service: Arc<MonitoringAgentService>,
    /// Derived-state thresholds mirrored from the guest ingestion
    /// config (kept here so the wire state derivation is testable
    /// without a live service).
    pub offline_after_ms: i64,
    pub enrollment_grace_ms: i64,
    pub renewal_window_ms: i64,
}

/// Viewer-tier routes (read-only inventory and per-VM status).
pub fn agent_viewer_router(state: Arc<AgentAdminState>) -> Router<chv_webui_bff::router::AppState> {
    Router::new()
        .route("/v1/monitoring/agents", post(list_agents))
        .layer(Extension(state))
}

/// Operator-tier routes (claim issuance, revoke, force-rotate, reset).
pub fn agent_operator_router(
    state: Arc<AgentAdminState>,
) -> Router<chv_webui_bff::router::AppState> {
    Router::new()
        .route("/v1/monitoring/agents/claim", post(issue_claim))
        .route("/v1/monitoring/agents/revoke", post(revoke_agent))
        .route("/v1/monitoring/agents/rotate", post(force_rotation))
        .route("/v1/monitoring/agents/reset", post(reset_agent))
        .layer(Extension(state))
}

fn err(status: StatusCode, code: &str, message: impl std::fmt::Display) -> Response {
    // The BFF client's error convention (`ui/src/lib/bff/client.ts`):
    // top-level `message` + `code` — NOT the nested `{"error": {...}}`
    // shape, which the UI would parse as UNKNOWN_ERROR.
    (
        status,
        Json(json!({
            "message": message.to_string(),
            "code": code,
        })),
    )
        .into_response()
}

/// The same paths as [`agent_viewer_router`] +
/// [`agent_operator_router`], answering the typed
/// `guest_ingestion_disabled` error when the deployment has not
/// enabled `[monitoring.guest_ingestion]`. Mounted unconditionally:
/// an unconfigured feature must surface as an honest "disabled"
/// state in the UI, never a 404 that reads as a broken page.
///
/// Returns the same disjoint (viewer, operator) pair shape as the
/// enabled arm: the two routers are merged into the same outer router
/// (`admin_router_with_guest_agents`), so a router carrying both the
/// inventory path and the action paths in one piece would double-mount
/// them — axum panics at build time (`Overlapping method route`), which
/// is exactly a control-plane that cannot boot.
pub fn agent_admin_disabled_routers() -> (
    Router<chv_webui_bff::router::AppState>,
    Router<chv_webui_bff::router::AppState>,
) {
    async fn disabled() -> Response {
        err(
            StatusCode::SERVICE_UNAVAILABLE,
            "guest_ingestion_disabled",
            "guest monitoring agent ingestion is not enabled on this manager \
             ([monitoring.guest_ingestion] in the control-plane config)",
        )
    }
    let viewer = Router::new().route("/v1/monitoring/agents", post(disabled));
    let operator = Router::new()
        .route("/v1/monitoring/agents/claim", post(disabled))
        .route("/v1/monitoring/agents/revoke", post(disabled))
        .route("/v1/monitoring/agents/rotate", post(disabled))
        .route("/v1/monitoring/agents/reset", post(disabled));
    (viewer, operator)
}

/// The security contract's wire-state vocabulary (plus the documented
/// `identity_conflict` extension for the cloned-image signal).
fn wire_state(row: &MonitoringAgentRow, st: &AgentAdminState, now_ms: i64) -> &'static str {
    if row.status == "revoked" {
        return "revoked";
    }
    if row.identity_conflict {
        return "identity_conflict";
    }
    if now_ms >= row.cert_not_after_ms {
        return "expired";
    }
    // renewal_due is a sub-state of active: valid credential, rotation
    // window open (operator-forced or the expiry window).
    let renewal_due =
        row.rotation_pending || (row.cert_not_after_ms - now_ms) <= st.renewal_window_ms;
    match row.last_seen_at_ms {
        Some(seen) if now_ms.saturating_sub(seen) <= st.offline_after_ms => {
            if renewal_due {
                "renewal_due"
            } else {
                "active"
            }
        }
        // Fresh enrollment: active within the grace window even before
        // the first accepted batch (security contract state table).
        None if now_ms.saturating_sub(row.enrolled_at_ms) <= st.enrollment_grace_ms => {
            if renewal_due {
                "renewal_due"
            } else {
                "active"
            }
        }
        _ => "offline",
    }
}

fn agent_json(row: &MonitoringAgentRow, st: &AgentAdminState, now_ms: i64) -> serde_json::Value {
    json!({
        "agent_id": row.agent_id,
        "vm_id": row.vm_id,
        "state": wire_state(row, st, now_ms),
        "install_id": row.install_id,
        "credential_epoch": row.credential_epoch,
        "credential_expires_at_ms": row.cert_not_after_ms,
        "rotation_pending": row.rotation_pending,
        "identity_conflict": row.identity_conflict,
        "conflict_reason": row.conflict_reason,
        "enrolled_at_ms": row.enrolled_at_ms,
        "last_seen_at_ms": row.last_seen_at_ms,
        "last_seen_age_seconds": row.last_seen_at_ms
            .map(|seen| ((now_ms - seen) / 1000).max(0)),
        "os": {
            "name": row.os_name,
            "version": row.os_version,
            "kernel_release": row.os_kernel_release,
        },
    })
}

#[derive(Deserialize)]
struct ListAgentsRequest {
    #[serde(default)]
    vm_id: Option<String>,
    #[serde(default)]
    limit: Option<u32>,
}

async fn list_agents(
    Extension(st): Extension<Arc<AgentAdminState>>,
    _token: BearerToken,
    Json(req): Json<ListAgentsRequest>,
) -> Response {
    let limit = req.limit.unwrap_or(50).min(MAX_LIST_AGENTS);
    let now_ms = chv_common::datetime::unix_timestamp_millis(time::OffsetDateTime::now_utc());
    match st
        .service
        .repo()
        .list_agents(req.vm_id.as_deref(), limit)
        .await
    {
        Ok(rows) => {
            let mut agents: Vec<serde_json::Value> =
                rows.iter().map(|r| agent_json(r, &st, now_ms)).collect();
            // The `enrolling` state (security contract vocabulary): a
            // claim was issued for this VM but not yet redeemed — no
            // agent row exists yet. Synthesize the inventory entry
            // from the live claim so the operator sees the window
            // between issuance and redemption instead of a bare
            // "not enrolled". Only for vm-scoped queries: the global
            // inventory lists agents, not pending claims.
            let has_live_agent = rows.iter().any(|r| r.status != "revoked");
            if !has_live_agent {
                if let Some(vm_id) = req.vm_id.as_deref() {
                    if let Ok(Some(claim)) =
                        st.service.repo().find_live_claim_by_vm(vm_id, now_ms).await
                    {
                        agents.push(json!({
                            "agent_id": null,
                            "vm_id": claim.vm_id,
                            "state": "enrolling",
                            "install_id": null,
                            "credential_epoch": null,
                            "credential_expires_at_ms": null,
                            "rotation_pending": false,
                            "identity_conflict": false,
                            "conflict_reason": null,
                            "enrolled_at_ms": null,
                            "last_seen_at_ms": null,
                            "last_seen_age_seconds": null,
                            "os": {"name": null, "version": null, "kernel_release": null},
                            "claim_expires_at_ms": claim.expires_at_ms,
                            "claim_issued_by": claim.issued_by,
                        }));
                    }
                }
            }
            (
                StatusCode::OK,
                Json(json!({
                    "schema_version": 1,
                    "agents": agents,
                    "generated_at_ms": now_ms,
                    "truncated": rows.len() as u32 == limit,
                })),
            )
                .into_response()
        }
        Err(e) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            format!("agent inventory query failed: {e}"),
        ),
    }
}

#[derive(Deserialize)]
pub(crate) struct ClaimRequest {
    pub(crate) vm_id: String,
}

pub(crate) async fn issue_claim(
    Extension(st): Extension<Arc<AgentAdminState>>,
    token: BearerToken,
    ticket: AuditTicket,
    Json(req): Json<ClaimRequest>,
) -> Response {
    let now_ms = chv_common::datetime::unix_timestamp_millis(time::OffsetDateTime::now_utc());
    // The issued claim belongs to a VM (the claim itself has no separate
    // public id); name that subject explicitly so the audit row is
    // queryable by VM rather than the path segment `claim`.
    ticket.set_resource(Some("monitoring_agent"), Some(&req.vm_id));
    // Claim issuance deterministically answers 201 Created. Stamp that on
    // the ticket before enqueueing so the committed outbox row already
    // carries the final outcome/status even if the dispatcher runs before
    // the middleware's post-handler check.
    ticket.set_final_outcome(AUDIT_OUTCOME_SUCCESS, 201);
    let insert = ticket.as_ref().map(|t| t.outbox_insert());
    let committed = ticket.as_ref().map(|t| t.committed_flag());
    let adopted = insert
        .as_ref()
        .zip(committed)
        .map(|(insert, committed)| AdoptedAudit::new(insert, committed));
    match st
        .service
        .issue_claim_with_audit(&req.vm_id, &token.0.username, now_ms, adopted.as_ref())
        .await
    {
        Ok(claim) => {
            // The plaintext claim is returned exactly once. The UI
            // renders it immediately; it is never persisted server-side
            // and cannot be re-displayed.
            (
                StatusCode::CREATED,
                Json(json!({
                    "schema_version": 1,
                    "vm_id": claim.vm_id,
                    "claim_token": claim.token,
                    "expires_at_ms": claim.expires_at_ms,
                    "server_url": st.service.public_base_url(),
                    "ca_fingerprint": st.service.issuer().ca_fingerprint(),
                })),
            )
                .into_response()
        }
        Err(crate::error::ControlPlaneServiceError::Store(
            chv_controlplane_store::StoreError::NotFound { .. },
        )) => err(
            StatusCode::NOT_FOUND,
            "vm_not_found",
            format!("vm {} does not exist", req.vm_id),
        ),
        Err(e) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            format!("claim issuance failed: {e}"),
        ),
    }
}

#[derive(Deserialize)]
struct AgentActionRequest {
    agent_id: String,
}

async fn revoke_agent(
    Extension(st): Extension<Arc<AgentAdminState>>,
    token: BearerToken,
    ticket: AuditTicket,
    Json(req): Json<AgentActionRequest>,
) -> Response {
    let now_ms = chv_common::datetime::unix_timestamp_millis(time::OffsetDateTime::now_utc());
    ticket.set_resource(Some("monitoring_agent"), Some(&req.agent_id));
    let insert = ticket.as_ref().map(|t| t.outbox_insert());
    let committed = ticket.as_ref().map(|t| t.committed_flag());
    let adopted = insert
        .as_ref()
        .zip(committed)
        .map(|(insert, committed)| AdoptedAudit::new(insert, committed));
    match st
        .service
        .revoke_agent_with_audit(&req.agent_id, &token.0.username, now_ms, adopted.as_ref())
        .await
    {
        Ok(row) => {
            st.service
                .audit(
                    now_ms,
                    Some(&row.vm_id),
                    &token.0.username,
                    "monitoring_agent.revoked",
                    format!("guest monitoring agent {} revoked", req.agent_id),
                )
                .await;
            (
                StatusCode::OK,
                Json(json!({
                    "schema_version": 1,
                    "agent_id": row.agent_id,
                    "state": "revoked",
                })),
            )
                .into_response()
        }
        Err(chv_controlplane_store::StoreError::NotFound { .. }) => err(
            StatusCode::NOT_FOUND,
            "agent_not_found",
            format!("agent {} does not exist or is not active", req.agent_id),
        ),
        Err(e) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            format!("revoke failed: {e}"),
        ),
    }
}

async fn force_rotation(
    Extension(st): Extension<Arc<AgentAdminState>>,
    token: BearerToken,
    ticket: AuditTicket,
    Json(req): Json<AgentActionRequest>,
) -> Response {
    let now_ms = chv_common::datetime::unix_timestamp_millis(time::OffsetDateTime::now_utc());
    ticket.set_resource(Some("monitoring_agent"), Some(&req.agent_id));
    let insert = ticket.as_ref().map(|t| t.outbox_insert());
    let committed = ticket.as_ref().map(|t| t.committed_flag());
    let adopted = insert
        .as_ref()
        .zip(committed)
        .map(|(insert, committed)| AdoptedAudit::new(insert, committed));
    match st
        .service
        .set_rotation_pending_with_audit(&req.agent_id, adopted.as_ref())
        .await
    {
        Ok(()) => {
            st.service
                .audit(
                    now_ms,
                    None,
                    &token.0.username,
                    "monitoring_agent.rotation_forced",
                    format!(
                        "credential rotation forced for guest monitoring agent {}",
                        req.agent_id
                    ),
                )
                .await;
            (
                StatusCode::OK,
                Json(json!({
                    "schema_version": 1,
                    "agent_id": req.agent_id,
                    "rotation_pending": true,
                })),
            )
                .into_response()
        }
        Err(chv_controlplane_store::StoreError::NotFound { .. }) => err(
            StatusCode::NOT_FOUND,
            "agent_not_found",
            format!("agent {} does not exist or is not active", req.agent_id),
        ),
        Err(e) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            format!("forcing rotation failed: {e}"),
        ),
    }
}

async fn reset_agent(
    Extension(st): Extension<Arc<AgentAdminState>>,
    token: BearerToken,
    ticket: AuditTicket,
    Json(req): Json<AgentActionRequest>,
) -> Response {
    // An explicit authorized reset: clear the cloned-image conflict
    // flag so the credential may report again. Only meaningful for a
    // flagged agent — resetting a healthy one is a no-op error, not a
    // silent success.
    ticket.set_resource(Some("monitoring_agent"), Some(&req.agent_id));
    let row = match st.service.repo().find_agent(&req.agent_id).await {
        Ok(Some(row)) => row,
        _ => {
            return err(
                StatusCode::NOT_FOUND,
                "agent_not_found",
                format!("agent {} does not exist", req.agent_id),
            )
        }
    };
    if !row.identity_conflict {
        return err(
            StatusCode::CONFLICT,
            "no_conflict",
            format!("agent {} has no identity conflict to reset", req.agent_id),
        );
    }
    let insert = ticket.as_ref().map(|t| t.outbox_insert());
    let committed = ticket.as_ref().map(|t| t.committed_flag());
    let adopted = insert
        .as_ref()
        .zip(committed)
        .map(|(insert, committed)| AdoptedAudit::new(insert, committed));
    match st
        .service
        .clear_conflict_with_audit(&req.agent_id, adopted.as_ref())
        .await
    {
        Ok(()) => {
            st.service
                .audit(
                    chv_common::datetime::unix_timestamp_millis(time::OffsetDateTime::now_utc()),
                    Some(&row.vm_id),
                    &token.0.username,
                    "monitoring_agent.conflict_cleared",
                    format!(
                        "identity conflict cleared for guest monitoring agent {}",
                        req.agent_id
                    ),
                )
                .await;
            (
                StatusCode::OK,
                Json(json!({
                    "schema_version": 1,
                    "agent_id": req.agent_id,
                    "identity_conflict": false,
                })),
            )
                .into_response()
        }
        Err(e) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            format!("reset failed: {e}"),
        ),
    }
}
