//! gRPC `ConsoleService` adapter (#1348) on the existing agent mTLS/UDS
//! listener. All ticket validation, replay, rate-limit, admission, PTY and
//! boot-log bounds live in the shared `console_server` core; this module only
//! translates protobuf frames and maps typed failures to gRPC statuses.

use crate::agent_server::AgentServer;
use crate::console_server::{
    BootLogError, ConsoleAuthError, ConsoleInput, ConsoleOutputEvent, CONSOLE_MAX_FRAME_BYTES,
};
use chv_errors::REFUSAL_CODE_METADATA_KEY;
use control_plane_node_api::control_plane_node_api as proto;
use std::time::Duration;
use tonic::{Request, Response, Status};

const ATTACH_FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(5);
const CONSOLE_INPUT_CHANNEL_CAPACITY: usize = 16;
const CONSOLE_EVENT_CHANNEL_CAPACITY: usize = 32;

/// Build a typed gRPC status with the stable console code in both the status
/// message prefix and the refusal-code metadata key. Messages are body-free
/// and never include tickets or host paths.
pub(crate) fn console_status(code: &'static str, message: impl Into<String>) -> Status {
    let tonic_code = match code {
        "CONSOLE_INVALID_VM_ID" | "CONSOLE_INVALID_ARGUMENT" | "CONSOLE_STREAM_PROTOCOL" => {
            tonic::Code::InvalidArgument
        }
        "CONSOLE_TICKET_INVALID" | "CONSOLE_TICKET_REPLAYED" => tonic::Code::Unauthenticated,
        "CONSOLE_RATE_LIMITED" | "CONSOLE_REPLAY_SET_FULL" | "CONSOLE_CAPACITY_EXCEEDED" => {
            tonic::Code::ResourceExhausted
        }
        "CONSOLE_VM_UNAVAILABLE" => tonic::Code::NotFound,
        "CONSOLE_BOOT_LOG_REFUSED" => tonic::Code::PermissionDenied,
        "CONSOLE_NODE_MISMATCH" => tonic::Code::PermissionDenied,
        "CONSOLE_UNAVAILABLE" => tonic::Code::Unimplemented,
        _ => tonic::Code::Internal,
    };
    let mut status = Status::new(tonic_code, format!("{code}: {}", message.into()));
    if let Ok(value) = tonic::metadata::MetadataValue::try_from(code) {
        status
            .metadata_mut()
            .insert(REFUSAL_CODE_METADATA_KEY, value);
    }
    status
}

fn console_auth_status(error: &ConsoleAuthError) -> Status {
    console_status(error.code(), error.message())
}

fn console_boot_log_status(error: &BootLogError) -> Status {
    console_status(error.code(), error.message())
}

/// Validate the request meta + node identity shared by both console RPCs.
async fn validate_console_request_target(
    server: &AgentServer,
    meta: Option<&proto::RequestMeta>,
    node_id: &str,
    method: &'static str,
) -> Result<(), Status> {
    let meta = meta.ok_or_else(|| {
        console_status(
            "CONSOLE_INVALID_ARGUMENT",
            format!("missing request meta for {method}"),
        )
    })?;
    if node_id.is_empty() {
        return Err(console_status(
            "CONSOLE_INVALID_ARGUMENT",
            "node_id must be non-empty",
        ));
    }
    if meta.target_node_id != node_id {
        return Err(console_status(
            "CONSOLE_INVALID_ARGUMENT",
            "meta.target_node_id must match node_id",
        ));
    }
    let agent_node_id = server.cache.lock().await.node_id.clone();
    if node_id != agent_node_id {
        tracing::warn!(
            asserted_node_id = %node_id,
            agent_node_id = %agent_node_id,
            method,
            "rejecting console request: node_id does not match this agent"
        );
        return Err(console_status(
            "CONSOLE_NODE_MISMATCH",
            "request node_id does not match this agent's enrolled identity",
        ));
    }
    Ok(())
}

fn validate_initial_size(cols: u32, rows: u32) -> Result<Option<(u16, u16)>, Status> {
    if cols == 0 && rows == 0 {
        return Ok(None);
    }
    if cols == 0 || rows == 0 || cols > 1000 || rows > 1000 {
        return Err(console_status(
            "CONSOLE_INVALID_ARGUMENT",
            "terminal size must be 1..=1000 on both axes, or 0/0 to keep current",
        ));
    }
    Ok(Some((cols as u16, rows as u16)))
}

/// Every mid-session resize frame must carry bounded concrete dimensions on
/// both axes. Unlike the initial attach frame, 0/0 is not a keep-current
/// sentinel for a resize; saturation to u16::MAX or silently ignoring bad
/// values is not acceptable.
fn validate_resize_dimensions(cols: u32, rows: u32) -> Result<(u16, u16), Status> {
    if cols == 0 || rows == 0 || cols > 1000 || rows > 1000 {
        return Err(console_status(
            "CONSOLE_INVALID_ARGUMENT",
            "resize dimensions must be 1..=1000 on both axes",
        ));
    }
    Ok((cols as u16, rows as u16))
}

fn output_frame(event: ConsoleOutputEvent) -> proto::ConsoleServerFrame {
    let frame = match event {
        ConsoleOutputEvent::Data(data) => {
            proto::console_server_frame::Frame::Output(proto::ConsoleOutput { data })
        }
        ConsoleOutputEvent::Closed { code, message } => {
            proto::console_server_frame::Frame::Closed(proto::ConsoleClosed {
                code: code.to_string(),
                message: message.to_string(),
            })
        }
    };
    proto::ConsoleServerFrame { frame: Some(frame) }
}

#[tonic::async_trait]
impl proto::console_service_server::ConsoleService for AgentServer {
    type AttachConsoleStream =
        tokio_stream::wrappers::ReceiverStream<Result<proto::ConsoleServerFrame, Status>>;

    async fn attach_console(
        &self,
        request: Request<tonic::Streaming<proto::ConsoleClientFrame>>,
    ) -> Result<Response<Self::AttachConsoleStream>, Status> {
        let console = self.console_server().cloned().ok_or_else(|| {
            console_status(
                "CONSOLE_UNAVAILABLE",
                "console service is not configured on this agent",
            )
        })?;
        let mut upstream = request.into_inner();
        let first = tokio::time::timeout(ATTACH_FIRST_FRAME_TIMEOUT, upstream.message())
            .await
            .map_err(|_| {
                console_status(
                    "CONSOLE_STREAM_PROTOCOL",
                    "timed out waiting for initial attach frame",
                )
            })?
            .map_err(|status| {
                console_status(
                    "CONSOLE_STREAM_PROTOCOL",
                    format!("attach stream error: {}", status.code()),
                )
            })?
            .ok_or_else(|| {
                console_status(
                    "CONSOLE_STREAM_PROTOCOL",
                    "attach stream ended before attach frame",
                )
            })?;
        let attach = match first.frame {
            Some(proto::console_client_frame::Frame::Attach(attach)) => attach,
            _ => {
                return Err(console_status(
                    "CONSOLE_STREAM_PROTOCOL",
                    "first client frame must carry attach",
                ))
            }
        };
        validate_console_request_target(
            self,
            attach.meta.as_ref(),
            &attach.node_id,
            "attach_console",
        )
        .await?;
        let initial_size = validate_initial_size(attach.cols, attach.rows)?;
        let claims = console
            .authorize_attach(&attach.vm_id, &attach.ticket)
            .await
            .map_err(|error| console_auth_status(&error))?;
        let lease = console
            .acquire_session_lease(&attach.vm_id, &claims.username)
            .map_err(|error| console_auth_status(&error))?;
        let session = console
            .prepare_session(&attach.vm_id)
            .await
            .map_err(|error| console_auth_status(&error))?;

        tracing::info!(
            vm_id = %attach.vm_id,
            node_id = %attach.node_id,
            username = %claims.username,
            jti = %claims.jti,
            "console gRPC session attached"
        );

        let (input_tx, input_rx) =
            tokio::sync::mpsc::channel::<ConsoleInput>(CONSOLE_INPUT_CHANNEL_CAPACITY);
        let (event_tx, event_rx) =
            tokio::sync::mpsc::channel::<ConsoleOutputEvent>(CONSOLE_EVENT_CHANNEL_CAPACITY);
        let (failure_tx, failure_rx) = tokio::sync::mpsc::channel::<Status>(1);
        let failure_keepalive = failure_tx.clone();
        let cancel = tokio_util::sync::CancellationToken::new();
        let session_cancel = cancel.clone();

        let input_pump = tokio::spawn(async move {
            loop {
                match upstream.message().await {
                    Ok(Some(frame)) => match frame.frame {
                        Some(proto::console_client_frame::Frame::Input(data)) => {
                            if data.len() > CONSOLE_MAX_FRAME_BYTES {
                                // Feed an oversized payload to the shared core so
                                // it enforces the single frame-limit policy.
                                let _ = input_tx.send(ConsoleInput::Data(data)).await;
                                break;
                            }
                            if input_tx.send(ConsoleInput::Data(data)).await.is_err() {
                                break;
                            }
                        }
                        Some(proto::console_client_frame::Frame::Resize(resize)) => {
                            match validate_resize_dimensions(resize.cols, resize.rows) {
                                Ok((cols, rows)) => {
                                    if input_tx
                                        .send(ConsoleInput::Resize { cols, rows })
                                        .await
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                                Err(status) => {
                                    let _ = failure_tx.send(status).await;
                                    break;
                                }
                            }
                        }
                        Some(proto::console_client_frame::Frame::Attach(_)) | None => {
                            let _ = input_tx.send(ConsoleInput::Close).await;
                            break;
                        }
                    },
                    Ok(None) => {
                        let _ = input_tx.send(ConsoleInput::Close).await;
                        break;
                    }
                    Err(_) => break,
                }
            }
        });

        let session_task = tokio::spawn(async move {
            crate::console_server::run_console_session(
                session,
                input_rx,
                event_tx,
                initial_size,
                session_cancel,
            )
            .await;
            // Stop and join the upstream reader before releasing the session
            // lease; `run_console_session` has already stopped and joined its
            // read/write tasks before returning.
            input_pump.abort();
            let _ = input_pump.await;
            drop(lease);
        });

        let (response_tx, response_rx) = tokio::sync::mpsc::channel::<
            Result<proto::ConsoleServerFrame, Status>,
        >(CONSOLE_EVENT_CHANNEL_CAPACITY);
        tokio::spawn(async move {
            let mut event_rx = event_rx;
            let mut failure_rx = failure_rx;
            let _failure_keepalive = failure_keepalive;
            loop {
                tokio::select! {
                    biased;
                    failure = failure_rx.recv() => {
                        if let Some(status) = failure {
                            let _ = response_tx.send(Err(status)).await;
                        }
                        break;
                    }
                    event = event_rx.recv() => {
                        match event {
                            Some(event) => {
                                if response_tx.send(Ok(output_frame(event))).await.is_err() {
                                    break;
                                }
                            }
                            None => break,
                        }
                    }
                    _ = response_tx.closed() => break,
                }
            }
            // Dropping the event receiver unblocks any in-flight session
            // output send; cancelling then joining the session task guarantees
            // upstream/read/write tasks have stopped before its lease drops.
            drop(event_rx);
            drop(_failure_keepalive);
            cancel.cancel();
            let _ = session_task.await;
        });

        Ok(Response::new(tokio_stream::wrappers::ReceiverStream::new(
            response_rx,
        )))
    }

    async fn read_boot_log(
        &self,
        request: Request<proto::ReadBootLogRequest>,
    ) -> Result<Response<proto::ReadBootLogResponse>, Status> {
        let console = self.console_server().cloned().ok_or_else(|| {
            console_status(
                "CONSOLE_UNAVAILABLE",
                "console service is not configured on this agent",
            )
        })?;
        let request = request.into_inner();
        validate_console_request_target(
            self,
            request.meta.as_ref(),
            &request.node_id,
            "read_boot_log",
        )
        .await?;
        let claims = console
            .authorize_console_log(&request.vm_id, &request.ticket)
            .await
            .map_err(|error| console_auth_status(&error))?;
        tracing::info!(
            vm_id = %request.vm_id,
            node_id = %request.node_id,
            username = %claims.username,
            jti = %claims.jti,
            "boot-log read authorized"
        );
        let tail = console
            .read_boot_log_tail(
                &request.vm_id,
                request.max_bytes as u64,
                request.max_lines as u64,
            )
            .await
            .map_err(|error| console_boot_log_status(&error))?;
        Ok(Response::new(proto::ReadBootLogResponse {
            vm_id: tail.vm_id,
            content: tail.content,
            lines: tail.lines,
            truncated_bytes: tail.truncated_bytes,
            truncated_lines: tail.truncated_lines,
            log_present: tail.log_present,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NodeCache, VmRuntime};
    use chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter;
    use std::sync::Arc;

    fn test_agent_server(node_id: &str) -> AgentServer {
        let cache = NodeCache::new(node_id);
        AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            std::path::PathBuf::from("/run/chv/stord/api.sock"),
            std::path::PathBuf::from("/run/chv/nwd/api.sock"),
            None,
            std::path::PathBuf::from("/var/lib/chv/agent"),
        )
    }

    fn assert_no_sensitive_leak(status: &Status, sensitive: &str) {
        let message = status.message();
        assert!(
            !message.contains(sensitive),
            "status leaked input detail: {message:?}"
        );
        assert!(
            !message.contains("eyJ"),
            "status leaked a ticket-like token: {message:?}"
        );
        assert!(
            !message.contains("/etc/chv"),
            "status leaked a host path: {message:?}"
        );
        assert!(
            !message.contains("jwt.secret"),
            "status leaked a secret path: {message:?}"
        );
    }

    fn assert_status_code(status: &Status, grpc: tonic::Code, refusal: &'static str) {
        assert_eq!(status.code(), grpc, "status: {status:?}");
        assert!(
            status.message().starts_with(&format!("{refusal}: ")),
            "status message must carry the stable code prefix: {status:?}"
        );
        let metadata = status
            .metadata()
            .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
            .and_then(|value| value.to_str().ok());
        assert_eq!(metadata, Some(refusal), "refusal metadata: {status:?}");
    }

    #[test]
    fn console_status_maps_every_refusal_class_to_typed_grpc_codes() {
        let cases: &[(&'static str, tonic::Code)] = &[
            ("CONSOLE_INVALID_VM_ID", tonic::Code::InvalidArgument),
            ("CONSOLE_INVALID_ARGUMENT", tonic::Code::InvalidArgument),
            ("CONSOLE_STREAM_PROTOCOL", tonic::Code::InvalidArgument),
            ("CONSOLE_TICKET_INVALID", tonic::Code::Unauthenticated),
            ("CONSOLE_TICKET_REPLAYED", tonic::Code::Unauthenticated),
            ("CONSOLE_RATE_LIMITED", tonic::Code::ResourceExhausted),
            ("CONSOLE_REPLAY_SET_FULL", tonic::Code::ResourceExhausted),
            ("CONSOLE_CAPACITY_EXCEEDED", tonic::Code::ResourceExhausted),
            ("CONSOLE_VM_UNAVAILABLE", tonic::Code::NotFound),
            ("CONSOLE_BOOT_LOG_REFUSED", tonic::Code::PermissionDenied),
            ("CONSOLE_NODE_MISMATCH", tonic::Code::PermissionDenied),
            ("CONSOLE_UNAVAILABLE", tonic::Code::Unimplemented),
            ("CONSOLE_UNKNOWN_FUTURE_CODE", tonic::Code::Internal),
        ];
        for (code, grpc) in cases {
            let status = console_status(code, "detail-only");
            assert_status_code(&status, *grpc, code);
            // `console_status` formats a caller-supplied body-free detail;
            // external-input refusal tests below verify callers never echo
            // ticket/path input into it.
            assert_eq!(status.message(), format!("{code}: detail-only"));
        }
    }

    #[tokio::test]
    async fn console_target_validation_refuses_sensitive_input_with_fixed_messages() {
        let server = test_agent_server("node-1");
        let sensitive =
            "node-2/eyJhbGciOiJFZERTQSJ9.eyJzdWIiOiJ2bS0xIn0.signature/etc/chv/jwt.secret";
        let matching_meta = proto::RequestMeta {
            operation_id: "op-1".into(),
            requested_by: "test".into(),
            target_node_id: sensitive.into(),
            desired_state_version: String::new(),
            request_unix_ms: 0,
        };
        let mismatched_meta = proto::RequestMeta {
            target_node_id: "other-node".into(),
            ..matching_meta.clone()
        };

        for method in ["attach_console", "read_boot_log"] {
            let missing = validate_console_request_target(&server, None, sensitive, method)
                .await
                .expect_err("missing meta must be refused");
            assert_status_code(
                &missing,
                tonic::Code::InvalidArgument,
                "CONSOLE_INVALID_ARGUMENT",
            );
            assert_eq!(
                missing.message(),
                format!("CONSOLE_INVALID_ARGUMENT: missing request meta for {method}")
            );
            assert_no_sensitive_leak(&missing, sensitive);

            let empty = validate_console_request_target(&server, Some(&matching_meta), "", method)
                .await
                .expect_err("empty node_id must be refused");
            assert_status_code(
                &empty,
                tonic::Code::InvalidArgument,
                "CONSOLE_INVALID_ARGUMENT",
            );
            assert_eq!(
                empty.message(),
                "CONSOLE_INVALID_ARGUMENT: node_id must be non-empty"
            );
            assert_no_sensitive_leak(&empty, sensitive);

            let meta_mismatch =
                validate_console_request_target(&server, Some(&mismatched_meta), sensitive, method)
                    .await
                    .expect_err("meta target mismatch must be refused");
            assert_status_code(
                &meta_mismatch,
                tonic::Code::InvalidArgument,
                "CONSOLE_INVALID_ARGUMENT",
            );
            assert_eq!(
                meta_mismatch.message(),
                "CONSOLE_INVALID_ARGUMENT: meta.target_node_id must match node_id"
            );
            assert_no_sensitive_leak(&meta_mismatch, sensitive);

            let node_mismatch =
                validate_console_request_target(&server, Some(&matching_meta), sensitive, method)
                    .await
                    .expect_err("foreign node id must be refused");
            assert_status_code(
                &node_mismatch,
                tonic::Code::PermissionDenied,
                "CONSOLE_NODE_MISMATCH",
            );
            assert_eq!(
                node_mismatch.message(),
                "CONSOLE_NODE_MISMATCH: request node_id does not match this agent's enrolled identity"
            );
            assert_no_sensitive_leak(&node_mismatch, sensitive);
        }
    }

    #[test]
    fn console_initial_and_resize_dimensions_enforce_bounds() {
        assert_eq!(validate_initial_size(0, 0).expect("0/0 sentinel"), None);
        assert_eq!(
            validate_initial_size(80, 24).expect("valid initial size"),
            Some((80, 24))
        );
        for (cols, rows) in [
            (0, 24),
            (80, 0),
            (1001, 24),
            (80, 1001),
            (u32::MAX, 24),
            (80, u32::MAX),
        ] {
            let status = validate_initial_size(cols, rows)
                .expect_err("out-of-range initial size must be refused");
            assert_status_code(
                &status,
                tonic::Code::InvalidArgument,
                "CONSOLE_INVALID_ARGUMENT",
            );
            assert_eq!(
                status.message(),
                "CONSOLE_INVALID_ARGUMENT: terminal size must be 1..=1000 on both axes, or 0/0 to keep current"
            );
        }

        assert_eq!(
            validate_resize_dimensions(120, 40).expect("valid resize"),
            (120, 40)
        );
        for (cols, rows) in [
            (0, 0),
            (0, 24),
            (80, 0),
            (1001, 24),
            (80, 1001),
            (u32::MAX, 24),
            (80, u32::MAX),
        ] {
            let status = validate_resize_dimensions(cols, rows)
                .expect_err("out-of-range resize must be refused");
            assert_status_code(
                &status,
                tonic::Code::InvalidArgument,
                "CONSOLE_INVALID_ARGUMENT",
            );
            assert_eq!(
                status.message(),
                "CONSOLE_INVALID_ARGUMENT: resize dimensions must be 1..=1000 on both axes"
            );
        }
    }
}
