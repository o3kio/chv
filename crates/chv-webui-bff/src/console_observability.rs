//! Audit and metric emission for the BFF console/boot-log relay (#1348).
//!
//! Console issuance, WebSocket attach/close, and boot-log reads happen on
//! routes the generic mutating-request audit middleware does not cover
//! (`GET /v1/vms/:vm_id/console-url`, the read-shaped
//! `POST /v1/vms/console`, and the unauthenticated-by-JWT `/ws/vms/...`
//! upgrade). They therefore emit explicit audit rows here through the same
//! `audit_log` schema and allowlisted-metadata contract as the middleware.
//!
//! Metadata is body-free and content-free by construction: only the bounded
//! transport/result/mode vocabulary, the node id, and the server-minted
//! non-credential ticket `jti` can be recorded. Ticket bytes, console frames,
//! boot-log content, user-supplied error text, query strings, and raw paths
//! are never read or stored. Metrics likewise carry only fixed operation/
//! result/direction/reason labels and numeric counts — never an id, ticket,
//! or console/log byte.

use chv_controlplane_store::{
    AuditLogInsert, AuditLogRepository, StorePool, AUDIT_ANONYMOUS_ACTOR_ID, AUDIT_ANONYMOUS_ROLE,
    AUDIT_ANONYMOUS_USERNAME, AUDIT_OUTCOME_DENIED, AUDIT_OUTCOME_FAILED, AUDIT_OUTCOME_SUCCESS,
};
use serde_json::{Map, Value};

use crate::auth::Claims;
use crate::BffError;

pub const ACTION_CONSOLE_ISSUE: &str = "console.issue";
pub const ACTION_CONSOLE_ATTACH: &str = "console.attach";
pub const ACTION_CONSOLE_CLOSE: &str = "console.close";
pub const ACTION_CONSOLE_BOOT_LOG_READ: &str = "console.boot_log_read";

pub const CONSOLE_ISSUE_ROUTE_PATH: &str = "/v1/vms/:vm_id/console-url";
pub const CONSOLE_BOOT_LOG_ROUTE_PATH: &str = "/v1/vms/console";
pub const CONSOLE_WS_ROUTE_PATH: &str = "/ws/vms/:node_id/:vm_id/console";

pub const RESULT_SUCCESS: &str = "success";
pub const RESULT_INVALID_REQUEST: &str = "invalid_request";
pub const RESULT_UNAUTHORIZED: &str = "unauthorized";
pub const RESULT_TICKET_INVALID: &str = "ticket_invalid";
pub const RESULT_TICKET_REPLAYED: &str = "ticket_replayed";
pub const RESULT_FORBIDDEN: &str = "forbidden";
pub const RESULT_NOT_FOUND: &str = "not_found";
pub const RESULT_NODE_MISMATCH: &str = "node_mismatch";
pub const RESULT_ROUTE_UNAVAILABLE: &str = "route_unavailable";
pub const RESULT_CAPACITY: &str = "capacity";
pub const RESULT_RATE_LIMITED: &str = "rate_limited";
pub const RESULT_AGENT_ERROR: &str = "agent_error";
pub const RESULT_AUDIT_FAILED: &str = "audit_failed";
pub const RESULT_FAILED: &str = "failed";

pub const CLOSE_BROWSER_CLOSED: &str = "browser_closed";
pub const CLOSE_BROWSER_ERROR: &str = "browser_error";
pub const CLOSE_BROWSER_DISCONNECTED: &str = "browser_disconnected";
pub const CLOSE_INPUT_IDLE_TIMEOUT: &str = "input_idle_timeout";
pub const CLOSE_OUTPUT_IDLE_TIMEOUT: &str = "output_idle_timeout";
pub const CLOSE_FRAME_LIMIT: &str = "frame_limit";
pub const CLOSE_AGENT_STREAM_CLOSED: &str = "agent_stream_closed";
pub const CLOSE_AGENT_STREAM_ERROR: &str = "agent_stream_error";
pub const CLOSE_VM_STOPPED: &str = "vm_stopped";
pub const CLOSE_CLIENT_CLOSED: &str = "client_closed";
pub const CLOSE_IDLE_TIMEOUT: &str = "idle_timeout";
pub const CLOSE_PTY_UNAVAILABLE: &str = "pty_unavailable";
pub const CLOSE_AGENT_CLOSED: &str = "agent_closed";

pub const DIR_BROWSER_TO_AGENT: &str = "browser_to_agent";
pub const DIR_AGENT_TO_BROWSER: &str = "agent_to_browser";

pub const OP_ISSUE: &str = "console_issue";
pub const OP_ATTACH: &str = "console_attach";
pub const OP_BOOT_LOG: &str = "console_boot_log";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsoleIssueMode {
    Proxied,
    LegacyDirect,
}

impl ConsoleIssueMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Proxied => "proxied",
            Self::LegacyDirect => "legacy_direct",
        }
    }
}

/// Verified audit actor. Constructed only from an authenticated session/ticket
/// identity, or the explicit anonymous marker when no credential validated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsoleAuditActor {
    pub id: String,
    pub username: String,
    pub role: String,
}

impl ConsoleAuditActor {
    pub fn anonymous() -> Self {
        Self {
            id: AUDIT_ANONYMOUS_ACTOR_ID.to_string(),
            username: AUDIT_ANONYMOUS_USERNAME.to_string(),
            role: AUDIT_ANONYMOUS_ROLE.to_string(),
        }
    }

    pub fn from_claims(claims: &Claims) -> Self {
        Self {
            id: claims.sub.clone(),
            username: claims.username.clone(),
            role: claims.role.clone(),
        }
    }
}

/// One explicit console audit event.
#[derive(Clone, Debug)]
pub struct ConsoleAuditEvent {
    pub actor: ConsoleAuditActor,
    pub action: &'static str,
    pub method: &'static str,
    pub path: &'static str,
    pub vm_id: Option<String>,
    pub node_id: Option<String>,
    pub ticket_jti: Option<String>,
    pub mode: Option<ConsoleIssueMode>,
    pub outcome: &'static str,
    pub status_code: u16,
    pub result: &'static str,
}

impl ConsoleAuditEvent {
    pub fn new(
        actor: ConsoleAuditActor,
        action: &'static str,
        method: &'static str,
        path: &'static str,
        vm_id: Option<String>,
    ) -> Self {
        Self {
            actor,
            action,
            method,
            path,
            vm_id,
            node_id: None,
            ticket_jti: None,
            mode: None,
            outcome: AUDIT_OUTCOME_SUCCESS,
            status_code: 200,
            result: RESULT_SUCCESS,
        }
    }

    pub fn with_outcome(
        mut self,
        outcome: &'static str,
        status_code: u16,
        result: &'static str,
    ) -> Self {
        self.outcome = outcome;
        self.status_code = status_code;
        self.result = result;
        self
    }

    pub fn with_node_id(mut self, node_id: Option<String>) -> Self {
        self.node_id = node_id;
        self
    }

    pub fn with_ticket_jti(mut self, ticket_jti: Option<String>) -> Self {
        self.ticket_jti = ticket_jti;
        self
    }

    pub fn with_mode(mut self, mode: Option<ConsoleIssueMode>) -> Self {
        self.mode = mode;
        self
    }
}

fn capped(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

/// Build the allowlisted JSON metadata object. Exposed inside the crate so a
/// unit test can pin the key/value discipline without a database.
pub(crate) fn build_console_audit_metadata(event: &ConsoleAuditEvent) -> String {
    let transport = match event.action {
        ACTION_CONSOLE_ATTACH | ACTION_CONSOLE_CLOSE => "bff-websocket",
        _ => "bff-http",
    };
    let mut map = Map::new();
    map.insert(
        "transport".to_string(),
        Value::String(transport.to_string()),
    );
    map.insert(
        "result".to_string(),
        Value::String(event.result.to_string()),
    );
    if let Some(node_id) = event.node_id.as_deref().filter(|value| !value.is_empty()) {
        if chv_common::validate_safe_id(node_id).is_ok() {
            map.insert("node_id".to_string(), Value::String(capped(node_id, 128)));
        } else {
            map.insert("node_id".to_string(), Value::String("invalid".to_string()));
        }
    }
    if let Some(jti) = event
        .ticket_jti
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        map.insert("ticket_jti".to_string(), Value::String(capped(jti, 128)));
    }
    if let Some(mode) = event.mode {
        map.insert("mode".to_string(), Value::String(mode.as_str().to_string()));
    }
    Value::Object(map).to_string()
}

/// Append one console audit row. `occurred_at_ms` is stamped at completion;
/// `metadata` is constructed only from the allowlist above. A write failure is
/// counted/logged and returned so successful issuance/attach/boot-log callers
/// can fail closed instead of returning a ticket, stream, or log content with
/// no durable evidence.
pub async fn record_console_event(
    pool: &StorePool,
    event: ConsoleAuditEvent,
) -> Result<(), BffError> {
    let metadata = build_console_audit_metadata(&event);
    let entry = AuditLogInsert {
        occurred_at_ms: chv_common::now_unix_ms(),
        actor_id: capped(&event.actor.id, 256),
        actor_username: capped(&event.actor.username, 256),
        actor_role: capped(&event.actor.role, 256),
        action: capped(event.action, 256),
        method: capped(event.method, 32),
        path: capped(event.path, 256),
        resource_kind: Some("vm".to_string()),
        resource_id: event
            .vm_id
            .as_deref()
            .filter(|value| !value.is_empty())
            .map(|value| capped(value, 256)),
        outcome: capped(event.outcome, 32),
        status_code: i64::from(event.status_code),
        correlation_id: None,
        operation_id: None,
        source_ip: None,
        metadata,
    };
    match AuditLogRepository::new(pool.clone()).insert(&entry).await {
        Ok(audit_id) => {
            tracing::debug!(
                target: "audit",
                audit_id = %audit_id,
                action = %entry.action,
                vm_id = ?entry.resource_id,
                result = %event.result,
                status = entry.status_code,
                outcome = %entry.outcome,
                "console audit row recorded"
            );
            Ok(())
        }
        Err(error) => {
            metrics::counter!("chv_bff_audit_write_failures_total").increment(1);
            tracing::error!(
                target: "audit",
                error = %error,
                action = %entry.action,
                method = %entry.method,
                path = %entry.path,
                vm_id = ?entry.resource_id,
                result = %event.result,
                status = entry.status_code,
                outcome = %entry.outcome,
                "AUDIT LOG WRITE FAILED — console event may not be durably recorded"
            );
            Err(BffError::ClusterApi {
                status: 500,
                code: "AUDIT_LOG_WRITE_FAILED".to_string(),
                message: "console action completed but its audit record could not be persisted"
                    .to_string(),
            })
        }
    }
}

/// Record an explicit console audit event for an already-failed operation.
/// The original typed error is preserved even if the audit write itself
/// fails (the failure is still counted and logged), mirroring the HTTP
/// middleware's behavior for 4xx/5xx responses.
pub async fn audit_failure_preserving_error(
    pool: &StorePool,
    event: ConsoleAuditEvent,
    error: BffError,
) -> BffError {
    let _ = record_console_event(pool, event).await;
    error
}

pub fn outcome_for_console_status(status: u16) -> &'static str {
    match status {
        401 | 403 => AUDIT_OUTCOME_DENIED,
        200..=399 => AUDIT_OUTCOME_SUCCESS,
        _ => AUDIT_OUTCOME_FAILED,
    }
}

/// HTTP status for the BFF error variants the console handlers can produce.
pub fn console_error_status(error: &BffError) -> u16 {
    match error {
        BffError::Internal(_) => 500,
        BffError::NotFound(_) => 404,
        BffError::BadRequest(_) => 400,
        BffError::Unauthorized(_) => 401,
        BffError::Forbidden(_) => 403,
        BffError::Conflict(_) => 409,
        BffError::TooManyRequests(_) => 429,
        BffError::ClusterApi { status, .. } => *status,
        BffError::MonitoringUnavailable(_) => 503,
        BffError::NotImplemented(_) | BffError::FeatureDisabled(_) => 501,
        BffError::TopologyMismatch(_) => 409,
        _ => 500,
    }
}

/// Map an error to a fixed, bounded audit/metric result category. The raw
/// error message or arbitrary code is never copied into an audit row or a
/// metric label.
pub fn console_error_result(error: &BffError) -> &'static str {
    match error {
        BffError::BadRequest(_) => RESULT_INVALID_REQUEST,
        BffError::Unauthorized(_) => RESULT_UNAUTHORIZED,
        BffError::Forbidden(_) => RESULT_FORBIDDEN,
        BffError::NotFound(_) => RESULT_NOT_FOUND,
        BffError::TooManyRequests(_) => RESULT_CAPACITY,
        BffError::Internal(_) => RESULT_FAILED,
        BffError::ClusterApi { code, .. } => match code.as_str() {
            "CONSOLE_TICKET_INVALID" => RESULT_TICKET_INVALID,
            "CONSOLE_TICKET_REPLAYED" => RESULT_TICKET_REPLAYED,
            "CONSOLE_NODE_MISMATCH" | "CONSOLE_BOOT_LOG_REFUSED" => RESULT_NODE_MISMATCH,
            "CONSOLE_CAPACITY_EXCEEDED" => RESULT_CAPACITY,
            "CONSOLE_RATE_LIMITED" => RESULT_RATE_LIMITED,
            "CONSOLE_ROUTE_UNAVAILABLE" | "CONSOLE_UNAVAILABLE" => RESULT_ROUTE_UNAVAILABLE,
            "AUDIT_LOG_WRITE_FAILED" => RESULT_AUDIT_FAILED,
            _ => RESULT_FAILED,
        },
        _ => RESULT_FAILED,
    }
}

pub fn record_console_operation(operation: &'static str, result: &'static str) {
    metrics::counter!(
        "chv_bff_console_operations_total",
        "operation" => operation,
        "result" => result
    )
    .increment(1);
}

pub fn record_console_session_closed(reason: &'static str) {
    metrics::counter!(
        "chv_bff_console_sessions_closed_total",
        "reason" => reason
    )
    .increment(1);
}

pub fn record_console_frames(direction: &'static str, bytes: usize) {
    metrics::counter!(
        "chv_bff_console_frames_total",
        "direction" => direction
    )
    .increment(1);
    metrics::counter!(
        "chv_bff_console_bytes_total",
        "direction" => direction
    )
    .increment(bytes as u64);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_event() -> ConsoleAuditEvent {
        ConsoleAuditEvent::new(
            ConsoleAuditActor::from_claims(&Claims {
                sub: "u-1".into(),
                username: "owner".into(),
                role: "operator".into(),
                exp: 0,
                must_change_password: false,
                aud: None,
                token_version: None,
            }),
            ACTION_CONSOLE_ATTACH,
            "GET",
            CONSOLE_WS_ROUTE_PATH,
            Some("abcdef".into()),
        )
        .with_outcome(AUDIT_OUTCOME_SUCCESS, 101, RESULT_SUCCESS)
        .with_node_id(Some("node-a".into()))
        .with_ticket_jti(Some("jti-abc123".into()))
    }

    #[test]
    fn console_audit_metadata_is_allowlisted_and_body_free() {
        let metadata = build_console_audit_metadata(&sample_event());
        let parsed: Value = serde_json::from_str(&metadata).expect("metadata JSON");
        let map = parsed.as_object().expect("metadata object");
        let mut keys: Vec<_> = map.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["node_id", "result", "ticket_jti", "transport"]);
        assert_eq!(map["transport"], "bff-websocket");
        assert_eq!(map["result"], "success");
        assert_eq!(map["node_id"], "node-a");
        assert_eq!(map["ticket_jti"], "jti-abc123");

        let issue = ConsoleAuditEvent::new(
            ConsoleAuditActor::anonymous(),
            ACTION_CONSOLE_ISSUE,
            "GET",
            CONSOLE_ISSUE_ROUTE_PATH,
            Some("abcdef".into()),
        )
        .with_node_id(Some("node-a".into()))
        .with_mode(Some(ConsoleIssueMode::Proxied));
        let parsed: Value =
            serde_json::from_str(&build_console_audit_metadata(&issue)).expect("issue metadata");
        assert_eq!(parsed["transport"], "bff-http");
        assert_eq!(parsed["mode"], "proxied");
        assert!(parsed.get("ticket_jti").is_none());
    }

    #[test]
    fn audit_metadata_rejects_non_safe_node_ids_and_caps_ticket_ids() {
        let event = sample_event()
            .with_node_id(Some("node id with spaces".into()))
            .with_ticket_jti(Some("x".repeat(500)));
        let parsed: Value =
            serde_json::from_str(&build_console_audit_metadata(&event)).expect("metadata JSON");
        assert_eq!(parsed["node_id"], "invalid");
        assert_eq!(parsed["ticket_jti"].as_str().unwrap().chars().count(), 128);
    }

    #[test]
    fn error_mapping_is_bounded_and_never_uses_raw_messages() {
        let sensitive = "SECRET_CONSOLE_CONTENT";
        let error = BffError::ClusterApi {
            status: 503,
            code: "CONSOLE_ROUTE_UNAVAILABLE".into(),
            message: sensitive.into(),
        };
        assert_eq!(console_error_result(&error), RESULT_ROUTE_UNAVAILABLE);
        assert_eq!(console_error_status(&error), 503);
        let error = BffError::BadRequest(sensitive.into());
        assert_eq!(console_error_result(&error), RESULT_INVALID_REQUEST);
        assert!(!format!("{:?}", console_error_result(&error)).contains(sensitive));
    }

    #[test]
    fn console_metrics_emit_only_fixed_labels_and_numeric_values() {
        let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        let _guard = metrics::set_default_local_recorder(&recorder);
        record_console_operation("attach", RESULT_SUCCESS);
        record_console_session_closed(CLOSE_VM_STOPPED);
        record_console_frames(DIR_BROWSER_TO_AGENT, 7);

        let rendered = handle.render();
        assert!(rendered.contains("chv_bff_console_operations_total"));
        assert!(rendered.contains("operation=\"attach\""));
        assert!(rendered.contains("result=\"success\""));
        assert!(rendered.contains("chv_bff_console_sessions_closed_total"));
        assert!(rendered.contains("reason=\"vm_stopped\""));
        assert!(rendered.contains("chv_bff_console_frames_total"));
        assert!(rendered.contains("direction=\"browser_to_agent\""));
        assert!(rendered.contains("chv_bff_console_bytes_total"));
        assert!(!rendered.contains("ticket"));
        assert!(!rendered.contains("abcdef"));
    }
}
