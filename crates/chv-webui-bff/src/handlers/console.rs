//! Browser-facing managed serial-console WebSocket relay (#1348).
//!
//! `/ws/vms/:node_id/:vm_id/console` is same-origin on the existing BFF HTTP
//! listener. It is deliberately outside the session-JWT and CSRF routers: the
//! short-lived ticket in `Sec-WebSocket-Protocol` is the credential, validated
//! here and then forwarded unchanged to the owning agent's gRPC
//! `ConsoleService`. The relay never dials a node's legacy `:8444` port.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path, State,
    },
    http::{header::SEC_WEBSOCKET_PROTOCOL, HeaderMap},
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;

use crate::console::{
    ConsoleAttachRequest, ConsoleClientFrame, ConsoleServerFrame, ConsoleSession,
};
use crate::router::AppState;
use crate::BffError;

/// Matches the agent's WebSocket/gRPC frame cap.
const CONSOLE_MAX_FRAME_BYTES: usize = 64 * 1024;
/// Matches the agent's idle session bound.
const CONSOLE_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
/// Mirrors the agent's per-VM / per-user / per-node admission caps so the BFF
/// refuses excess browser sockets before consuming a single-use ticket.
const MAX_SESSIONS_PER_VM: usize = 1;
const MAX_SESSIONS_PER_USER: usize = 8;
const MAX_SESSIONS_PER_NODE: usize = 64;

#[derive(Default)]
struct BridgeCounters {
    by_vm: HashMap<String, usize>,
    by_user: HashMap<String, usize>,
    by_node: HashMap<String, usize>,
}

/// RAII bridge admission lease. Dropping it (normal close, error, or failed
/// upgrade) releases every counter slot.
struct BridgeLease {
    vm_id: String,
    username: String,
    node_id: String,
}

impl Drop for BridgeLease {
    fn drop(&mut self) {
        let mut counters = BRIDGE_LIMITER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        decrement(&mut counters.by_vm, &self.vm_id);
        decrement(&mut counters.by_user, &self.username);
        decrement(&mut counters.by_node, &self.node_id);
    }
}

fn decrement(map: &mut HashMap<String, usize>, key: &str) {
    if let Some(count) = map.get_mut(key) {
        *count = count.saturating_sub(1);
        if *count == 0 {
            map.remove(key);
        }
    }
}

static BRIDGE_LIMITER: LazyLock<Mutex<BridgeCounters>> =
    LazyLock::new(|| Mutex::new(BridgeCounters::default()));

fn acquire_bridge_lease(
    node_id: &str,
    vm_id: &str,
    username: &str,
) -> Result<BridgeLease, BffError> {
    let mut counters = BRIDGE_LIMITER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let vm_count = counters.by_vm.get(vm_id).copied().unwrap_or(0);
    let user_count = counters.by_user.get(username).copied().unwrap_or(0);
    let node_count = counters.by_node.get(node_id).copied().unwrap_or(0);
    if vm_count >= MAX_SESSIONS_PER_VM
        || user_count >= MAX_SESSIONS_PER_USER
        || node_count >= MAX_SESSIONS_PER_NODE
    {
        return Err(BffError::ClusterApi {
            status: 503,
            code: "CONSOLE_CAPACITY_EXCEEDED".into(),
            message: "console session capacity exceeded".into(),
        });
    }
    *counters.by_vm.entry(vm_id.to_string()).or_insert(0) += 1;
    *counters.by_user.entry(username.to_string()).or_insert(0) += 1;
    *counters.by_node.entry(node_id.to_string()).or_insert(0) += 1;
    Ok(BridgeLease {
        vm_id: vm_id.to_string(),
        username: username.to_string(),
        node_id: node_id.to_string(),
    })
}

fn route_unavailable(node_id: &str, detail: &str) -> BffError {
    BffError::ClusterApi {
        status: 503,
        code: "CONSOLE_ROUTE_UNAVAILABLE".into(),
        message: format!("console unavailable: node {node_id} {detail}"),
    }
}

fn ticket_error(detail: &str) -> BffError {
    BffError::ClusterApi {
        status: 401,
        code: "CONSOLE_TICKET_INVALID".into(),
        message: format!("console ticket rejected: {detail}"),
    }
}

/// Extract the first JWT-shaped subprotocol candidate. Mirrors the agent's
/// legacy WebSocket handshake extraction so non-JWT protocol names are skipped.
fn ticket_from_headers(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(SEC_WEBSOCKET_PROTOCOL)?.to_str().ok()?;
    raw.split(',')
        .map(str::trim)
        .find(|candidate| candidate.matches('.').count() == 2)
        .map(str::to_string)
}

#[derive(Deserialize)]
struct ResizeMsg {
    #[serde(rename = "type")]
    msg_type: String,
    cols: u32,
    rows: u32,
}

struct WsAuditContext {
    actor: crate::console_observability::ConsoleAuditActor,
    vm_id: Option<String>,
    node_id: Option<String>,
    ticket_jti: Option<String>,
    result_override: Option<&'static str>,
}

struct BridgeAudit {
    pool: chv_controlplane_store::StorePool,
    actor: crate::console_observability::ConsoleAuditActor,
    vm_id: String,
    node_id: String,
    ticket_jti: String,
}

fn map_agent_close_code(code: &str) -> &'static str {
    match code {
        "CLIENT_CLOSED" => crate::console_observability::CLOSE_CLIENT_CLOSED,
        "VM_STOPPED" => crate::console_observability::CLOSE_VM_STOPPED,
        "IDLE_TIMEOUT" => crate::console_observability::CLOSE_IDLE_TIMEOUT,
        "PTY_UNAVAILABLE" => crate::console_observability::CLOSE_PTY_UNAVAILABLE,
        "FRAME_TOO_LARGE" => crate::console_observability::CLOSE_FRAME_LIMIT,
        _ => crate::console_observability::CLOSE_AGENT_CLOSED,
    }
}

/// Typed input-pump outcomes. Browser-side exits terminate the bridge with a
/// bounded close reason; an agent-side sink failure lets the output loop
/// drain the agent's terminal close frame (or clean stream end) instead of
/// inventing a browser reason for an agent-side close.
enum BrowserInputExit {
    Close(&'static str),
    AgentSinkClosed,
}

/// Classify a WebSocket read error. Frames above the bridge's 64 KiB cap
/// surface from tungstenite as `Capacity(MessageTooLong)`; everything else
/// is a browser disconnect/protocol error.
fn ws_read_error_reason(error: axum::Error) -> &'static str {
    let inner = error.into_inner();
    if let Some(tungstenite::Error::Capacity(tungstenite::error::CapacityError::MessageTooLong {
        ..
    })) = inner.downcast_ref::<tungstenite::Error>()
    {
        return crate::console_observability::CLOSE_FRAME_LIMIT;
    }
    crate::console_observability::CLOSE_BROWSER_DISCONNECTED
}

async fn pump_browser_input<R>(
    mut ws_rx: R,
    mut sink: Box<dyn crate::console::ConsoleSink>,
    vm_id: String,
    node_id: String,
    idle_timeout: Duration,
) -> BrowserInputExit
where
    R: futures_util::Stream<Item = Result<Message, axum::Error>> + Unpin,
{
    loop {
        let message = match tokio::time::timeout(idle_timeout, ws_rx.next()).await {
            Ok(Some(Ok(message))) => message,
            Ok(Some(Err(error))) => {
                let reason = ws_read_error_reason(error);
                tracing::debug!(
                    vm_id = %vm_id,
                    node_id = %node_id,
                    reason,
                    "console bridge browser read ended"
                );
                return BrowserInputExit::Close(reason);
            }
            Ok(None) => {
                tracing::debug!(vm_id = %vm_id, node_id = %node_id, "console bridge browser disconnected");
                return BrowserInputExit::Close(
                    crate::console_observability::CLOSE_BROWSER_DISCONNECTED,
                );
            }
            Err(_) => {
                tracing::debug!(vm_id = %vm_id, node_id = %node_id, "console bridge input idle timeout");
                return BrowserInputExit::Close(
                    crate::console_observability::CLOSE_INPUT_IDLE_TIMEOUT,
                );
            }
        };
        let frame = match message {
            Message::Text(text) => {
                let bytes = text.as_bytes().to_vec();
                if bytes.len() > CONSOLE_MAX_FRAME_BYTES {
                    tracing::debug!(
                        vm_id = %vm_id,
                        node_id = %node_id,
                        "console bridge browser frame exceeded limit"
                    );
                    return BrowserInputExit::Close(
                        crate::console_observability::CLOSE_FRAME_LIMIT,
                    );
                }
                match serde_json::from_slice::<ResizeMsg>(&bytes) {
                    Ok(resize) if resize.msg_type == "resize" => ConsoleClientFrame::Resize {
                        cols: resize.cols,
                        rows: resize.rows,
                    },
                    _ => ConsoleClientFrame::Input(bytes),
                }
            }
            Message::Binary(data) => {
                if data.len() > CONSOLE_MAX_FRAME_BYTES {
                    tracing::debug!(
                        vm_id = %vm_id,
                        node_id = %node_id,
                        "console bridge browser frame exceeded limit"
                    );
                    return BrowserInputExit::Close(
                        crate::console_observability::CLOSE_FRAME_LIMIT,
                    );
                }
                ConsoleClientFrame::Input(data.to_vec())
            }
            Message::Close(_) => {
                tracing::debug!(vm_id = %vm_id, node_id = %node_id, "console bridge browser closed");
                return BrowserInputExit::Close(crate::console_observability::CLOSE_BROWSER_CLOSED);
            }
            _ => continue,
        };
        let frame_bytes = match &frame {
            ConsoleClientFrame::Input(data) => data.len(),
            ConsoleClientFrame::Resize { .. } => 0,
        };
        if sink.send(frame).await.is_err() {
            tracing::debug!(
                vm_id = %vm_id,
                node_id = %node_id,
                "console bridge agent stream closed to input"
            );
            return BrowserInputExit::AgentSinkClosed;
        }
        crate::console_observability::record_console_frames(
            crate::console_observability::DIR_BROWSER_TO_AGENT,
            frame_bytes,
        );
    }
}

pub async fn console_ws(
    State(state): State<AppState>,
    Path((node_id, vm_id)): Path<(String, String)>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, BffError> {
    let mut ctx = WsAuditContext {
        actor: crate::console_observability::ConsoleAuditActor::anonymous(),
        vm_id: chv_common::validate_id(&vm_id).then(|| vm_id.clone()),
        node_id: chv_common::validate_safe_id(&node_id)
            .is_ok()
            .then(|| node_id.clone()),
        ticket_jti: None,
        result_override: None,
    };

    let prepared: Result<(ConsoleSession, BridgeLease, String, String, String), BffError> = async {
        if !chv_common::validate_id(&vm_id) {
            return Err(BffError::BadRequest("invalid vm_id format".into()));
        }
        if chv_common::validate_safe_id(&node_id).is_err() {
            return Err(BffError::BadRequest("invalid node_id format".into()));
        }

        // Managed-only gate: require a hardened signer and a wired transport.
        // There is deliberately no fallback to a node-local :8444 address.
        let signer = state
            .console_ticket_signer
            .as_ref()
            .filter(|signer| signer.is_hardened())
            .ok_or_else(|| {
                route_unavailable(
                    &node_id,
                    "managed relay requires hardened console ticket signing",
                )
            })?;
        let transport = state
            .console_transport
            .clone()
            .ok_or_else(|| route_unavailable(&node_id, "console transport is not configured"))?;

        let token = ticket_from_headers(&headers)
            .ok_or_else(|| ticket_error("missing Sec-WebSocket-Protocol ticket"))?;
        let verifier = signer.verifier(node_id.clone()).map_err(|error| {
            tracing::warn!(node_id = %node_id, error = ?error, "failed to build console verifier");
            BffError::Internal("failed to verify console ticket".into())
        })?;
        let claims = verifier
            .validate(&token, chv_common::CONSOLE_AUDIENCE)
            .map_err(|error| {
                tracing::warn!(vm_id = %vm_id, node_id = %node_id, error = ?error, "console ticket rejected");
                ticket_error("invalid ticket")
            })?;
        ctx.ticket_jti = Some(claims.jti.clone());
        if claims.sub != vm_id || claims.node_id != node_id {
            tracing::warn!(
                vm_id = %vm_id,
                node_id = %node_id,
                ticket_vm = %claims.sub,
                ticket_node = %claims.node_id,
                "console ticket binding mismatch"
            );
            return Err(ticket_error("ticket path binding mismatch"));
        }

        // Resolve the owning node from live_vms and authorize ownership using
        // the ticket's authenticated username. The DB connection is released
        // before any agent RPC.
        {
            let mut conn = state
                .pool
                .acquire()
                .await
                .map_err(|e| BffError::Internal(format!("db connection: {e}")))?;
            let live_node: Option<Option<String>> =
                sqlx::query_scalar("SELECT node_id FROM live_vms WHERE vm_id = ?")
                    .bind(&vm_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(|e| BffError::Internal(format!("failed to look up vm: {e}")))?;
            let live_node =
                live_node.ok_or_else(|| BffError::NotFound(format!("vm {vm_id} not found")))?;

            // Authorize ownership before probing node routing so a different
            // user cannot use this route to learn a VM's owning node or
            // capabilities.
            let user: Option<(String, String)> =
                sqlx::query_as("SELECT user_id, role FROM users WHERE username = ?")
                    .bind(&claims.username)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(|e| BffError::Internal(format!("failed to look up user: {e}")))?;
            let (user_id, role) =
                user.ok_or_else(|| ticket_error("ticket user no longer exists"))?;
            ctx.actor = crate::console_observability::ConsoleAuditActor {
                id: user_id.clone(),
                username: claims.username.clone(),
                role: role.clone(),
            };
            super::vms::require_vm_owner(&mut conn, &vm_id, &user_id, role == "admin").await?;

            let live_node =
                live_node.ok_or_else(|| route_unavailable(&node_id, "VM has no owning node"))?;
            if live_node != node_id {
                tracing::warn!(
                    vm_id = %vm_id,
                    path_node_id = %node_id,
                    owning_node_id = %live_node,
                    "console WebSocket node path mismatch"
                );
                ctx.result_override = Some(crate::console_observability::RESULT_NODE_MISMATCH);
                return Err(route_unavailable(
                    &node_id,
                    "VM is not hosted on the requested node",
                ));
            }

            let node_row: Option<i64> = sqlx::query_scalar(
                "SELECT CASE WHEN removed_at IS NULL THEN 0 ELSE 1 END \
                 FROM nodes WHERE node_id = ?",
            )
            .bind(&node_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| BffError::Internal(format!("failed to look up node: {e}")))?;
            let is_removed = node_row.ok_or_else(|| BffError::NotFound("node not found".into()))?;
            if is_removed != 0 {
                return Err(route_unavailable(&node_id, "node has been removed"));
            }

            let node = chv_controlplane_types::domain::NodeId::new(node_id.clone())
                .map_err(|e| BffError::BadRequest(format!("invalid node_id: {e}")))?;
            let advertised = chv_controlplane_store::NodeRepository::has_feature_capability_on(
                &mut conn,
                &node,
                chv_common::console_ticket::CONSOLE_RPC_CAPABILITY,
            )
            .await
            .map_err(|e| BffError::Internal(format!("failed to read node features: {e}")))?;
            if !advertised {
                return Err(route_unavailable(
                    &node_id,
                    "does not advertise console.rpc-v1",
                ));
            }
        }

        let lease = acquire_bridge_lease(&node_id, &vm_id, &claims.username)?;
        let session = transport
            .attach_console(ConsoleAttachRequest {
                node_id: node_id.clone(),
                vm_id: vm_id.clone(),
                ticket: token.clone(),
                cols: 0,
                rows: 0,
            })
            .await?;

        Ok((session, lease, token, claims.jti, claims.username))
    }
    .await;

    let (session, lease, token, ticket_jti, _username) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            let status = crate::console_observability::console_error_status(&error);
            let result = ctx
                .result_override
                .unwrap_or_else(|| crate::console_observability::console_error_result(&error));
            let event = crate::console_observability::ConsoleAuditEvent::new(
                ctx.actor,
                crate::console_observability::ACTION_CONSOLE_ATTACH,
                "GET",
                crate::console_observability::CONSOLE_WS_ROUTE_PATH,
                ctx.vm_id,
            )
            .with_outcome(
                crate::console_observability::outcome_for_console_status(status),
                status,
                result,
            )
            .with_node_id(ctx.node_id)
            .with_ticket_jti(ctx.ticket_jti);
            crate::console_observability::record_console_operation(
                crate::console_observability::OP_ATTACH,
                result,
            );
            return Err(
                crate::console_observability::audit_failure_preserving_error(
                    &state.pool,
                    event,
                    error,
                )
                .await,
            );
        }
    };

    let attach_event = crate::console_observability::ConsoleAuditEvent::new(
        ctx.actor.clone(),
        crate::console_observability::ACTION_CONSOLE_ATTACH,
        "GET",
        crate::console_observability::CONSOLE_WS_ROUTE_PATH,
        Some(vm_id.clone()),
    )
    .with_outcome(
        chv_controlplane_store::AUDIT_OUTCOME_SUCCESS,
        101,
        crate::console_observability::RESULT_SUCCESS,
    )
    .with_node_id(Some(node_id.clone()))
    .with_ticket_jti(Some(ticket_jti.clone()));
    if let Err(error) =
        crate::console_observability::record_console_event(&state.pool, attach_event).await
    {
        crate::console_observability::record_console_operation(
            crate::console_observability::OP_ATTACH,
            crate::console_observability::RESULT_AUDIT_FAILED,
        );
        drop(session);
        drop(lease);
        return Err(error);
    }
    crate::console_observability::record_console_operation(
        crate::console_observability::OP_ATTACH,
        crate::console_observability::RESULT_SUCCESS,
    );

    let bridge_audit = BridgeAudit {
        pool: state.pool.clone(),
        actor: ctx.actor,
        vm_id: vm_id.clone(),
        node_id: node_id.clone(),
        ticket_jti,
    };
    let node_for_bridge = node_id.clone();
    let vm_for_bridge = vm_id.clone();
    Ok(ws
        // Echo the accepted ticket as the negotiated subprotocol; browsers
        // only deliver the upgrade when the server selects one offered value.
        .protocols([token])
        .max_message_size(CONSOLE_MAX_FRAME_BYTES)
        .max_frame_size(CONSOLE_MAX_FRAME_BYTES)
        .on_upgrade(move |socket| {
            bridge_socket(
                socket,
                session,
                lease,
                bridge_audit,
                node_for_bridge,
                vm_for_bridge,
            )
        })
        .into_response())
}

async fn bridge_socket(
    socket: WebSocket,
    session: ConsoleSession,
    _lease: BridgeLease,
    audit: BridgeAudit,
    node_id: String,
    vm_id: String,
) {
    let ConsoleSession { sink, mut source } = session;
    let (mut ws_tx, ws_rx) = socket.split();

    // Browser -> agent. Bounded by the agent-side stream channel; each send
    // awaits capacity instead of buffering unbounded console input.
    let input_vm_id = vm_id.clone();
    let input_node_id = node_id.clone();
    let mut input_task = tokio::spawn(pump_browser_input(
        ws_rx,
        sink,
        input_vm_id,
        input_node_id,
        CONSOLE_IDLE_TIMEOUT,
    ));
    let mut input_finished = false;

    // Agent -> browser, racing the browser input task so browser-side close
    // reasons reach the close audit/metric instead of waiting for the agent
    // to echo CLIENT_CLOSED or the output idle timeout to fire.
    let close_reason = loop {
        let output = if input_finished {
            tokio::time::timeout(CONSOLE_IDLE_TIMEOUT, source.next()).await
        } else {
            tokio::select! {
                biased;
                input = &mut input_task => {
                    input_finished = true;
                    match input {
                        Ok(BrowserInputExit::Close(reason)) => break reason,
                        Ok(BrowserInputExit::AgentSinkClosed) => continue,
                        Err(error) => {
                            tracing::warn!(
                                vm_id = %vm_id,
                                node_id = %node_id,
                                error = ?error,
                                "console bridge input task failed"
                            );
                            break crate::console_observability::CLOSE_BROWSER_ERROR;
                        }
                    }
                }
                output = tokio::time::timeout(CONSOLE_IDLE_TIMEOUT, source.next()) => output,
            }
        };
        match output {
            Ok(Ok(Some(ConsoleServerFrame::Output(data)))) => {
                crate::console_observability::record_console_frames(
                    crate::console_observability::DIR_AGENT_TO_BROWSER,
                    data.len(),
                );
                if ws_tx.send(Message::Binary(data)).await.is_err() {
                    break crate::console_observability::CLOSE_BROWSER_ERROR;
                }
            }
            Ok(Ok(Some(ConsoleServerFrame::Closed { code, message }))) => {
                tracing::debug!(
                    vm_id = %vm_id,
                    node_id = %node_id,
                    code = %code,
                    summary = %message,
                    "console bridge agent closed session"
                );
                break map_agent_close_code(&code);
            }
            Ok(Ok(None)) => break crate::console_observability::CLOSE_AGENT_STREAM_CLOSED,
            Ok(Err(error)) => {
                tracing::warn!(
                    vm_id = %vm_id,
                    node_id = %node_id,
                    error = ?error,
                    "console bridge agent stream failed"
                );
                break crate::console_observability::CLOSE_AGENT_STREAM_ERROR;
            }
            Err(_) => {
                tracing::debug!(vm_id = %vm_id, node_id = %node_id, "console bridge output idle timeout");
                break crate::console_observability::CLOSE_OUTPUT_IDLE_TIMEOUT;
            }
        }
    };
    if !input_finished {
        input_task.abort();
        let _ = input_task.await;
    }
    let _ = ws_tx.send(Message::Close(None)).await;

    crate::console_observability::record_console_session_closed(close_reason);
    let outcome = if close_reason == crate::console_observability::CLOSE_AGENT_STREAM_ERROR {
        chv_controlplane_store::AUDIT_OUTCOME_FAILED
    } else {
        chv_controlplane_store::AUDIT_OUTCOME_SUCCESS
    };
    let close_event = crate::console_observability::ConsoleAuditEvent::new(
        audit.actor,
        crate::console_observability::ACTION_CONSOLE_CLOSE,
        "GET",
        crate::console_observability::CONSOLE_WS_ROUTE_PATH,
        Some(audit.vm_id),
    )
    .with_outcome(outcome, 101, close_reason)
    .with_node_id(Some(audit.node_id))
    .with_ticket_jti(Some(audit.ticket_jti));
    if let Err(error) =
        crate::console_observability::record_console_event(&audit.pool, close_event).await
    {
        tracing::warn!(error = ?error, "console close audit write failed after socket terminated");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::ConsoleSink;
    use crate::BffError;
    use tokio_stream::wrappers::ReceiverStream;

    struct NullSink;

    #[async_trait::async_trait]
    impl ConsoleSink for NullSink {
        async fn send(&mut self, _frame: ConsoleClientFrame) -> Result<(), BffError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn browser_input_idle_timeout_reports_typed_reason() {
        let (_tx, rx) = tokio::sync::mpsc::channel::<Result<Message, axum::Error>>(1);
        let exit = pump_browser_input(
            ReceiverStream::new(rx),
            Box::new(NullSink),
            "vm-1".into(),
            "node-1".into(),
            Duration::from_millis(10),
        )
        .await;
        match exit {
            BrowserInputExit::Close(reason) => {
                assert_eq!(
                    reason,
                    crate::console_observability::CLOSE_INPUT_IDLE_TIMEOUT
                )
            }
            BrowserInputExit::AgentSinkClosed => panic!("expected input idle timeout close"),
        }
    }

    #[test]
    fn agent_close_codes_map_to_declared_close_reasons() {
        use crate::console_observability as obs;
        assert_eq!(
            map_agent_close_code("FRAME_TOO_LARGE"),
            obs::CLOSE_FRAME_LIMIT
        );
        assert_eq!(
            map_agent_close_code("CLIENT_CLOSED"),
            obs::CLOSE_CLIENT_CLOSED
        );
        assert_eq!(map_agent_close_code("VM_STOPPED"), obs::CLOSE_VM_STOPPED);
        assert_eq!(
            map_agent_close_code("IDLE_TIMEOUT"),
            obs::CLOSE_IDLE_TIMEOUT
        );
        assert_eq!(
            map_agent_close_code("PTY_UNAVAILABLE"),
            obs::CLOSE_PTY_UNAVAILABLE
        );
        assert_eq!(
            map_agent_close_code("CONSOLE_INVALID_ARGUMENT"),
            obs::CLOSE_AGENT_CLOSED
        );
        assert_eq!(map_agent_close_code("UNKNOWN"), obs::CLOSE_AGENT_CLOSED);
    }
}
