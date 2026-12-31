//! Control-plane implementation of the BFF console/boot-log transport seam
//! (#1348).
//!
//! This adapter is the only place that opens an agent console stream or
//! performs a remote boot-log read. It rides the existing agent mTLS/UDS gRPC
//! listener through [`NodeClientPool`] and [`resolve_node_endpoint`], keeping
//! the per-node credential metadata, presented-certificate serial/revocation
//! checks, circuit breaker, and deadlines identical to lifecycle dispatch.
//! It never dials a node's legacy `:8444` console listener and never reads a
//! control-plane-local runtime directory.

use std::sync::Arc;

use async_trait::async_trait;
use chv_config::AgentTransportConfig;
use chv_controlplane_store::NodeRepository;
use chv_controlplane_types::NodeId;
use chv_errors::ChvError;
use chv_webui_bff::console::{
    BootLogRequest, BootLogResponse, ConsoleAttachRequest, ConsoleClientFrame, ConsoleServerFrame,
    ConsoleSession, ConsoleSink, ConsoleSource, ConsoleTransport,
};
use chv_webui_bff::BffError;
use control_plane_node_api::control_plane_node_api as proto;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::node_client::{map_console_status, NodeClient};
use crate::node_client_pool::NodeClientPool;
use crate::node_endpoint::resolve_node_endpoint;

const CONSOLE_INPUT_CHANNEL_CAPACITY: usize = 16;
/// Hard BFF-side response bound matching the agent's 256 KiB boot-log cap.
const CONSOLE_MAX_BOOT_LOG_BYTES: usize = 256 * 1024;

#[derive(Clone)]
pub struct ControlPlaneConsoleTransport {
    pool: NodeClientPool,
    node_repo: NodeRepository,
    agent_transport: AgentTransportConfig,
}

impl ControlPlaneConsoleTransport {
    pub fn new(
        pool: NodeClientPool,
        node_repo: NodeRepository,
        agent_transport: AgentTransportConfig,
    ) -> Self {
        Self {
            pool,
            node_repo,
            agent_transport,
        }
    }

    async fn connect_for_console(&self, node_id: &str) -> Result<NodeClient, BffError> {
        let node = NodeId::new(node_id.to_string())
            .map_err(|error| BffError::BadRequest(format!("invalid node_id: {error}")))?;
        let advertised = self
            .node_repo
            .has_feature_capability(&node, chv_common::console_ticket::CONSOLE_RPC_CAPABILITY)
            .await
            .map_err(|error| {
                tracing::warn!(
                    node_id = %node_id,
                    error = %error,
                    "failed to read node console capability; failing closed"
                );
                route_unavailable(node_id, "capability lookup failed")
            })?;
        if !advertised {
            return Err(route_unavailable(
                node_id,
                "does not advertise console.rpc-v1",
            ));
        }

        let resolved = resolve_node_endpoint(&self.node_repo, &self.agent_transport, node_id)
            .await
            .map_err(|error| map_transport_error(node_id, error))?;
        self.pool
            .get_or_connect(node_id, &resolved)
            .await
            .map_err(|error| map_transport_error(node_id, error))
    }
}

fn route_unavailable(node_id: &str, detail: &str) -> BffError {
    BffError::ClusterApi {
        status: 503,
        code: "CONSOLE_ROUTE_UNAVAILABLE".into(),
        message: format!("console unavailable: node {node_id} {detail}"),
    }
}

fn map_transport_error(node_id: &str, error: ChvError) -> BffError {
    match error {
        ChvError::Precondition { code, reason } if code.starts_with("CONSOLE_") => {
            map_console_code(code, reason)
        }
        ChvError::Unimplemented { .. } => route_unavailable(
            node_id,
            "does not support console.rpc-v1 or console is unavailable",
        ),
        ChvError::BackendUnavailable { .. } => route_unavailable(node_id, "agent is unreachable"),
        ChvError::Unauthorized { reason } | ChvError::AccessDenied { reason, .. } => {
            tracing::warn!(node_id = %node_id, reason = %reason, "console transport authorization refused");
            BffError::ClusterApi {
                status: 403,
                code: "CONSOLE_ROUTE_UNAVAILABLE".into(),
                message: format!("console unavailable: node {node_id} authorization refused"),
            }
        }
        ChvError::InvalidArgument { reason, .. } => BffError::ClusterApi {
            status: 400,
            code: "CONSOLE_INVALID_ARGUMENT".into(),
            message: reason,
        },
        ChvError::NotFound { .. } => route_unavailable(node_id, "agent reported VM not found"),
        ChvError::ResourceExhausted { reason } => BffError::ClusterApi {
            status: 429,
            code: "CONSOLE_CAPACITY_EXCEEDED".into(),
            message: reason,
        },
        other => {
            tracing::warn!(node_id = %node_id, error = %other, "console transport failed");
            route_unavailable(node_id, "agent dispatch failed")
        }
    }
}

fn map_console_code(code: String, reason: String) -> BffError {
    let status = match code.as_str() {
        "CONSOLE_TICKET_INVALID" | "CONSOLE_TICKET_REPLAYED" => 401,
        "CONSOLE_NODE_MISMATCH" | "CONSOLE_BOOT_LOG_REFUSED" => 403,
        "CONSOLE_RATE_LIMITED" | "CONSOLE_REPLAY_SET_FULL" | "CONSOLE_CAPACITY_EXCEEDED" => 429,
        "CONSOLE_INVALID_VM_ID" | "CONSOLE_INVALID_ARGUMENT" | "CONSOLE_STREAM_PROTOCOL" => 400,
        "CONSOLE_VM_UNAVAILABLE" => 404,
        _ => 503,
    };
    if code == "CONSOLE_UNAVAILABLE" {
        return BffError::ClusterApi {
            status: 503,
            code: "CONSOLE_ROUTE_UNAVAILABLE".into(),
            message: format!("console unavailable: {}", reason),
        };
    }
    BffError::ClusterApi {
        status,
        code,
        message: reason,
    }
}

fn map_stream_error(error: ChvError) -> BffError {
    match error {
        ChvError::Precondition { code, reason } if code.starts_with("CONSOLE_") => {
            map_console_code(code, reason)
        }
        ChvError::Unimplemented { .. } => BffError::ClusterApi {
            status: 503,
            code: "CONSOLE_ROUTE_UNAVAILABLE".into(),
            message: "console unavailable: agent does not support console.rpc-v1".into(),
        },
        ChvError::BackendUnavailable { .. } => BffError::ClusterApi {
            status: 503,
            code: "CONSOLE_ROUTE_UNAVAILABLE".into(),
            message: "console unavailable: agent stream interrupted".into(),
        },
        ChvError::Unauthorized { reason } => BffError::ClusterApi {
            status: 401,
            code: "CONSOLE_TICKET_INVALID".into(),
            message: reason,
        },
        ChvError::AccessDenied { reason, .. } => BffError::ClusterApi {
            status: 403,
            code: "CONSOLE_ROUTE_UNAVAILABLE".into(),
            message: reason,
        },
        ChvError::ResourceExhausted { reason } => BffError::ClusterApi {
            status: 429,
            code: "CONSOLE_CAPACITY_EXCEEDED".into(),
            message: reason,
        },
        other => BffError::ClusterApi {
            status: 503,
            code: "CONSOLE_ROUTE_UNAVAILABLE".into(),
            message: format!("console unavailable: {other}"),
        },
    }
}

fn proto_client_frame(frame: ConsoleClientFrame) -> proto::ConsoleClientFrame {
    let frame = match frame {
        ConsoleClientFrame::Input(input) => proto::console_client_frame::Frame::Input(input),
        ConsoleClientFrame::Resize { cols, rows } => {
            proto::console_client_frame::Frame::Resize(proto::ConsoleResize { cols, rows })
        }
    };
    proto::ConsoleClientFrame { frame: Some(frame) }
}

fn bff_server_frame(frame: proto::ConsoleServerFrame) -> Option<ConsoleServerFrame> {
    match frame.frame? {
        proto::console_server_frame::Frame::Output(output) => {
            Some(ConsoleServerFrame::Output(output.data))
        }
        proto::console_server_frame::Frame::Closed(closed) => Some(ConsoleServerFrame::Closed {
            code: closed.code,
            message: closed.message,
        }),
    }
}

struct GrpcConsoleSink {
    tx: mpsc::Sender<proto::ConsoleClientFrame>,
}

#[async_trait]
impl ConsoleSink for GrpcConsoleSink {
    async fn send(&mut self, frame: ConsoleClientFrame) -> Result<(), BffError> {
        self.tx
            .send(proto_client_frame(frame))
            .await
            .map_err(|_| BffError::ClusterApi {
                status: 503,
                code: "CONSOLE_ROUTE_UNAVAILABLE".into(),
                message: "console unavailable: agent stream is closed".into(),
            })
    }
}

struct GrpcConsoleSource {
    stream: tonic::Streaming<proto::ConsoleServerFrame>,
}

#[async_trait]
impl ConsoleSource for GrpcConsoleSource {
    async fn next(&mut self) -> Result<Option<ConsoleServerFrame>, BffError> {
        // No per-message RPC deadline here: an interactive console may sit
        // idle between keystrokes for the full 300s session idle bound. The
        // BFF owns that timeout and drops the stream when it fires; the
        // stream-establishment RPC deadline is enforced in `NodeClient`.
        match self
            .stream
            .message()
            .await
            .map_err(map_console_status)
            .map_err(map_stream_error)?
        {
            Some(frame) => Ok(bff_server_frame(frame)),
            None => Ok(None),
        }
    }
}

#[async_trait]
impl ConsoleTransport for ControlPlaneConsoleTransport {
    async fn attach_console(
        &self,
        request: ConsoleAttachRequest,
    ) -> Result<ConsoleSession, BffError> {
        if chv_common::validate_safe_id(&request.vm_id).is_err() {
            return Err(BffError::BadRequest("invalid vm_id format".into()));
        }
        let mut client = self.connect_for_console(&request.node_id).await?;

        let (tx, rx) = mpsc::channel::<proto::ConsoleClientFrame>(CONSOLE_INPUT_CHANNEL_CAPACITY);
        let attach = proto::ConsoleAttach {
            meta: Some(proto::RequestMeta {
                operation_id: format!("console-{}", chv_common::now_unix_ms()),
                requested_by: "control-plane".to_string(),
                target_node_id: request.node_id.clone(),
                desired_state_version: String::new(),
                request_unix_ms: chv_common::now_unix_ms(),
            }),
            node_id: request.node_id.clone(),
            vm_id: request.vm_id.clone(),
            ticket: request.ticket,
            cols: request.cols,
            rows: request.rows,
        };
        let first = futures::stream::once(async move {
            proto::ConsoleClientFrame {
                frame: Some(proto::console_client_frame::Frame::Attach(attach)),
            }
        });
        let frames = futures::StreamExt::chain(first, ReceiverStream::new(rx));
        let stream = client
            .attach_console(&request.node_id, &request.vm_id, frames)
            .await
            .map_err(|error| map_transport_error(&request.node_id, error))?;

        Ok(ConsoleSession {
            sink: Box::new(GrpcConsoleSink { tx }),
            source: Box::new(GrpcConsoleSource { stream }),
        })
    }

    async fn read_boot_log(&self, request: BootLogRequest) -> Result<BootLogResponse, BffError> {
        if chv_common::validate_safe_id(&request.vm_id).is_err() {
            return Err(BffError::BadRequest("invalid vm_id format".into()));
        }
        let mut client = self.connect_for_console(&request.node_id).await?;
        let operation_id = format!("console-log-{}", chv_common::now_unix_ms());
        let response = client
            .read_boot_log(
                &request.node_id,
                &request.vm_id,
                &request.ticket,
                request.max_bytes,
                request.max_lines,
                &operation_id,
                "control-plane",
            )
            .await
            .map_err(|error| map_transport_error(&request.node_id, error))?;
        if response.vm_id != request.vm_id {
            tracing::warn!(
                node_id = %request.node_id,
                requested_vm_id = %request.vm_id,
                returned_vm_id = %response.vm_id,
                "agent boot-log response vm_id mismatch"
            );
            return Err(route_unavailable(
                &request.node_id,
                "agent boot-log response vm_id mismatch",
            ));
        }
        if response.content.len() > CONSOLE_MAX_BOOT_LOG_BYTES {
            tracing::warn!(
                node_id = %request.node_id,
                vm_id = %request.vm_id,
                bytes = response.content.len(),
                "agent boot-log response exceeded BFF bound"
            );
            return Err(route_unavailable(
                &request.node_id,
                "agent boot-log response too large",
            ));
        }
        Ok(BootLogResponse {
            vm_id: response.vm_id,
            content: response.content,
            lines: response.lines,
            truncated_bytes: response.truncated_bytes,
            truncated_lines: response.truncated_lines,
            log_present: response.log_present,
        })
    }
}

/// Keep the unused import warning honest in non-test builds when the adapter
/// is constructed with an `Arc<dyn ConsoleTransport>` coercion at bootstrap.
#[allow(dead_code)]
fn _assert_object_safe(transport: Arc<dyn ConsoleTransport>) -> Arc<dyn ConsoleTransport> {
    transport
}

#[cfg(test)]
mod tests {
    use super::*;
    use chv_config::AgentTransportMode;
    use chv_controlplane_store::{NodeUpsertInput, StorePool};
    use chv_controlplane_types::transport::NodeTransport;
    use control_plane_node_api::control_plane_node_api::console_service_server::{
        ConsoleService, ConsoleServiceServer,
    };
    use std::sync::Mutex;
    use tokio::sync::mpsc;
    use tonic::{Request, Response, Status, Streaming};

    const TEST_TOKEN: &str = "legacy-agent-token";

    fn transport_config(socket: impl Into<String>) -> AgentTransportConfig {
        AgentTransportConfig {
            mode: AgentTransportMode::Auto,
            socket_pattern: Some(socket.into()),
            tls: None,
            require_tcp: false,
        }
    }

    async fn seed_node(repo: &NodeRepository, node_id: &str, capability: bool) {
        repo.upsert_node(&NodeUpsertInput {
            node_id: NodeId::new(node_id).expect("node id"),
            hostname: "host".into(),
            display_name: node_id.into(),
            certificate_serial: None,
            server_certificate_serial: None,
            agent_version: Some("test".into()),
            control_plane_version: Some("test".into()),
            agent_transport: Some(NodeTransport::Unix),
            agent_grpc_address: None,
            agent_grpc_port: None,
            agent_advertise_addr: None,
            enrolled_unix_ms: 1_000,
            last_seen_unix_ms: 1_000,
        })
        .await
        .expect("seed node");
        if capability {
            repo.set_feature_capabilities(
                &NodeId::new(node_id).expect("node id"),
                &[chv_common::console_ticket::CONSOLE_RPC_CAPABILITY.to_string()],
                1_000,
            )
            .await
            .expect("advertise console.rpc-v1");
        }
    }

    fn build_transport(
        pool: NodeClientPool,
        pool_handle: &StorePool,
        socket_pattern: &str,
    ) -> ControlPlaneConsoleTransport {
        ControlPlaneConsoleTransport::new(
            pool,
            NodeRepository::new(pool_handle.clone()),
            transport_config(socket_pattern),
        )
    }

    fn assert_cluster_error(error: &BffError, status: u16, code: &str) {
        match error {
            BffError::ClusterApi {
                status: actual_status,
                code: actual_code,
                ..
            } => {
                assert_eq!(*actual_status, status, "error: {error:?}");
                assert_eq!(actual_code, code, "error: {error:?}");
            }
            other => panic!("expected typed ClusterApi error, got {other:?}"),
        }
    }

    #[derive(Default)]
    struct MockState {
        attach: Mutex<Option<(proto::ConsoleAttach, Option<String>)>>,
        frames: Mutex<Vec<proto::ConsoleClientFrame>>,
        boot: Mutex<Option<(proto::ReadBootLogRequest, Option<String>)>>,
    }

    struct MockConsole {
        state: Arc<MockState>,
    }

    impl MockConsole {
        fn new() -> (Self, Arc<MockState>) {
            let state = Arc::new(MockState::default());
            (
                Self {
                    state: state.clone(),
                },
                state,
            )
        }
    }

    fn output(data: &[u8]) -> proto::ConsoleServerFrame {
        proto::ConsoleServerFrame {
            frame: Some(proto::console_server_frame::Frame::Output(
                proto::ConsoleOutput {
                    data: data.to_vec(),
                },
            )),
        }
    }

    fn auth_token(metadata: &tonic::metadata::MetadataMap) -> Option<String> {
        metadata
            .get(chv_common::NODE_AUTH_METADATA_KEY)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    }

    #[tonic::async_trait]
    impl ConsoleService for MockConsole {
        type AttachConsoleStream =
            tokio_stream::wrappers::ReceiverStream<Result<proto::ConsoleServerFrame, Status>>;

        async fn attach_console(
            &self,
            request: Request<Streaming<proto::ConsoleClientFrame>>,
        ) -> Result<Response<Self::AttachConsoleStream>, Status> {
            let auth = auth_token(request.metadata());
            let mut stream = request.into_inner();
            let first = stream
                .message()
                .await?
                .ok_or_else(|| Status::invalid_argument("missing attach frame"))?;
            let attach = match first.frame {
                Some(proto::console_client_frame::Frame::Attach(attach)) => attach,
                _ => return Err(Status::invalid_argument("first frame must be attach")),
            };
            *self.state.attach.lock().expect("attach lock") = Some((attach, auth));
            let (tx, rx) = mpsc::channel(8);
            tx.send(Ok(output(b"boot\n")))
                .await
                .map_err(|_| Status::internal("test stream closed"))?;
            let state_for_task = self.state.clone();
            let tx_for_task = tx.clone();
            drop(tx);
            tokio::spawn(async move {
                while let Ok(Some(frame)) = stream.message().await {
                    state_for_task
                        .frames
                        .lock()
                        .expect("frames lock")
                        .push(frame.clone());
                    match frame.frame {
                        Some(proto::console_client_frame::Frame::Input(data)) => {
                            let mut echoed = b"echo:".to_vec();
                            echoed.extend_from_slice(&data);
                            let _ = tx_for_task.send(Ok(output(&echoed))).await;
                        }
                        Some(proto::console_client_frame::Frame::Resize(resize)) => {
                            if resize.cols == 120 && resize.rows == 40 {
                                let _ = tx_for_task.send(Ok(output(b"resized\n"))).await;
                            } else {
                                let _ = tx_for_task
                                    .send(Err(Status::invalid_argument("bad resize")))
                                    .await;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                let _ = tx_for_task
                    .send(Ok(proto::ConsoleServerFrame {
                        frame: Some(proto::console_server_frame::Frame::Closed(
                            proto::ConsoleClosed {
                                code: "CLIENT_CLOSED".into(),
                                message: "test stream closed".into(),
                            },
                        )),
                    }))
                    .await;
            });
            Ok(Response::new(tokio_stream::wrappers::ReceiverStream::new(
                rx,
            )))
        }

        async fn read_boot_log(
            &self,
            request: Request<proto::ReadBootLogRequest>,
        ) -> Result<Response<proto::ReadBootLogResponse>, Status> {
            let auth = auth_token(request.metadata());
            let req = request.into_inner();
            if req.ticket == "refusal-ticket" {
                let mut status = Status::permission_denied("node binding mismatch");
                status.metadata_mut().insert(
                    chv_errors::REFUSAL_CODE_METADATA_KEY,
                    tonic::metadata::MetadataValue::from_static("CONSOLE_NODE_MISMATCH"),
                );
                return Err(status);
            }
            let response_vm_id = if req.ticket == "mismatch-ticket" {
                "other-vm".to_string()
            } else {
                req.vm_id.clone()
            };
            let content = if req.ticket == "large-ticket" {
                "x".repeat(CONSOLE_MAX_BOOT_LOG_BYTES + 1)
            } else {
                "line1\nline2\n".to_string()
            };
            *self.state.boot.lock().expect("boot lock") = Some((req, auth));
            Ok(Response::new(proto::ReadBootLogResponse {
                vm_id: response_vm_id,
                content,
                lines: 2,
                truncated_bytes: false,
                truncated_lines: false,
                log_present: true,
            }))
        }
    }

    async fn spawn_uds_mock(
        socket: &std::path::Path,
        service: MockConsole,
    ) -> tokio::task::JoinHandle<()> {
        let listener = tokio::net::UnixListener::bind(socket).expect("bind mock console agent");
        let incoming = tokio_stream::wrappers::UnixListenerStream::new(listener);
        tokio::spawn(async move {
            let _ = tonic::transport::Server::builder()
                .add_service(ConsoleServiceServer::new(service))
                .serve_with_incoming(incoming)
                .await;
        })
    }

    #[tokio::test]
    async fn capability_gate_fails_closed_and_never_falls_back_to_8444() {
        let db = chv_controlplane_store::test_util::TestDb::new().await;
        let repo = NodeRepository::new(db.pool.clone());
        let dir = tempfile::tempdir().expect("tempdir");
        let missing_socket = dir.path().join("agent-missing.sock");
        let socket_pattern = missing_socket.to_string_lossy().to_string();
        seed_node(&repo, "node-console-gate", false).await;
        let transport = build_transport(
            NodeClientPool::new().with_auth_token(TEST_TOKEN),
            &db.pool,
            &socket_pattern,
        );

        let Err(attach_error) = transport
            .attach_console(ConsoleAttachRequest {
                node_id: "node-console-gate".into(),
                vm_id: "vm-console-gate".into(),
                ticket: "ticket".into(),
                cols: 0,
                rows: 0,
            })
            .await
        else {
            panic!("attach must fail closed without console.rpc-v1");
        };
        assert_cluster_error(&attach_error, 503, "CONSOLE_ROUTE_UNAVAILABLE");
        assert!(
            format!("{attach_error:?}").contains("console.rpc-v1"),
            "capability refusal must be explicit: {attach_error:?}"
        );

        let Err(log_error) = transport
            .read_boot_log(BootLogRequest {
                node_id: "node-console-gate".into(),
                vm_id: "vm-console-gate".into(),
                ticket: "log-ticket".into(),
                max_bytes: 0,
                max_lines: 0,
            })
            .await
        else {
            panic!("boot-log must fail closed without console.rpc-v1");
        };
        assert_cluster_error(&log_error, 503, "CONSOLE_ROUTE_UNAVAILABLE");
        assert!(
            format!("{log_error:?}").contains("console.rpc-v1"),
            "capability refusal must be explicit: {log_error:?}"
        );
        assert!(
            !missing_socket.exists(),
            "the adapter must not dial a node endpoint when capability is absent"
        );

        // Once the node advertises the RPC, an unreachable UDS is still a
        // typed route error with no legacy :8444 fallback.
        repo.set_feature_capabilities(
            &NodeId::new("node-console-gate").expect("node id"),
            &[chv_common::console_ticket::CONSOLE_RPC_CAPABILITY.to_string()],
            2_000,
        )
        .await
        .expect("advertise console.rpc-v1");
        let Err(unreachable_error) = transport
            .attach_console(ConsoleAttachRequest {
                node_id: "node-console-gate".into(),
                vm_id: "vm-console-gate".into(),
                ticket: "ticket".into(),
                cols: 0,
                rows: 0,
            })
            .await
        else {
            panic!("unreachable agent must fail");
        };
        assert_cluster_error(&unreachable_error, 503, "CONSOLE_ROUTE_UNAVAILABLE");
        assert!(
            format!("{unreachable_error:?}").contains("agent is unreachable"),
            "unreachable refusal must be explicit: {unreachable_error:?}"
        );

        let Err(invalid_vm_error) = transport
            .attach_console(ConsoleAttachRequest {
                node_id: "node-console-gate".into(),
                vm_id: "../escape".into(),
                ticket: "ticket".into(),
                cols: 0,
                rows: 0,
            })
            .await
        else {
            panic!("invalid vm_id must be refused");
        };
        assert!(matches!(invalid_vm_error, BffError::BadRequest(_)));
    }

    #[tokio::test]
    async fn uds_console_attach_and_boot_log_round_trip_through_console_rpc() {
        let db = chv_controlplane_store::test_util::TestDb::new().await;
        let repo = NodeRepository::new(db.pool.clone());
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("agent.sock");
        let socket_pattern = socket.to_string_lossy().to_string();
        let (mock, state) = MockConsole::new();
        let server = spawn_uds_mock(&socket, mock).await;
        seed_node(&repo, "node-console-uds", true).await;
        let transport = build_transport(
            NodeClientPool::new().with_auth_token(TEST_TOKEN),
            &db.pool,
            &socket_pattern,
        );

        let session = transport
            .attach_console(ConsoleAttachRequest {
                node_id: "node-console-uds".into(),
                vm_id: "vm-console-uds".into(),
                ticket: "attach-ticket".into(),
                cols: 80,
                rows: 24,
            })
            .await
            .expect("attach over UDS");
        let (attach, auth) = state
            .attach
            .lock()
            .expect("attach lock")
            .clone()
            .expect("attach frame captured");
        assert_eq!(attach.node_id, "node-console-uds");
        assert_eq!(attach.vm_id, "vm-console-uds");
        assert_eq!(attach.ticket, "attach-ticket");
        assert_eq!((attach.cols, attach.rows), (80, 24));
        assert_eq!(auth.as_deref(), Some(TEST_TOKEN), "dispatch auth metadata");
        assert_eq!(
            attach.meta.expect("request meta").target_node_id,
            "node-console-uds"
        );

        let ConsoleSession {
            mut sink,
            mut source,
        } = session;
        let boot = tokio::time::timeout(std::time::Duration::from_secs(5), source.next())
            .await
            .expect("boot output timeout")
            .expect("boot output error");
        assert_eq!(boot, Some(ConsoleServerFrame::Output(b"boot\n".to_vec())));

        sink.send(ConsoleClientFrame::Input(b"hello\n".to_vec()))
            .await
            .expect("send input");
        let echoed = tokio::time::timeout(std::time::Duration::from_secs(5), source.next())
            .await
            .expect("echo timeout")
            .expect("echo error");
        assert_eq!(
            echoed,
            Some(ConsoleServerFrame::Output(b"echo:hello\n".to_vec()))
        );

        sink.send(ConsoleClientFrame::Resize {
            cols: 120,
            rows: 40,
        })
        .await
        .expect("send resize");
        let resized = tokio::time::timeout(std::time::Duration::from_secs(5), source.next())
            .await
            .expect("resize timeout")
            .expect("resize error");
        assert_eq!(
            resized,
            Some(ConsoleServerFrame::Output(b"resized\n".to_vec()))
        );
        drop(sink);
        let closed = tokio::time::timeout(std::time::Duration::from_secs(5), source.next())
            .await
            .expect("close timeout")
            .expect("close error");
        assert_eq!(
            closed,
            Some(ConsoleServerFrame::Closed {
                code: "CLIENT_CLOSED".into(),
                message: "test stream closed".into(),
            })
        );

        {
            let frames = state.frames.lock().expect("frames lock");
            assert!(
                matches!(
                    frames.first().and_then(|frame| frame.frame.as_ref()),
                    Some(proto::console_client_frame::Frame::Input(data)) if data == b"hello\n"
                ),
                "input frame must reach the agent: {frames:?}"
            );
            assert!(
                matches!(
                    frames.get(1).and_then(|frame| frame.frame.as_ref()),
                    Some(proto::console_client_frame::Frame::Resize(resize))
                        if resize.cols == 120 && resize.rows == 40
                ),
                "resize frame must reach the agent: {frames:?}"
            );
        }

        let boot_log = transport
            .read_boot_log(BootLogRequest {
                node_id: "node-console-uds".into(),
                vm_id: "vm-console-uds".into(),
                ticket: "log-ticket".into(),
                max_bytes: 0,
                max_lines: 0,
            })
            .await
            .expect("boot log over UDS");
        assert_eq!(boot_log.vm_id, "vm-console-uds");
        assert_eq!(boot_log.content, "line1\nline2\n");
        assert_eq!(boot_log.lines, 2);
        assert!(boot_log.log_present);
        assert!(!boot_log.truncated_bytes);
        assert!(!boot_log.truncated_lines);

        let (request, auth) = state
            .boot
            .lock()
            .expect("boot lock")
            .clone()
            .expect("boot-log request captured");
        assert_eq!(request.node_id, "node-console-uds");
        assert_eq!(request.vm_id, "vm-console-uds");
        assert_eq!(request.ticket, "log-ticket");
        assert_eq!(
            request.meta.expect("boot-log meta").target_node_id,
            "node-console-uds"
        );
        assert_eq!(auth.as_deref(), Some(TEST_TOKEN));

        let refusal = transport
            .read_boot_log(BootLogRequest {
                node_id: "node-console-uds".into(),
                vm_id: "vm-console-uds".into(),
                ticket: "refusal-ticket".into(),
                max_bytes: 0,
                max_lines: 0,
            })
            .await
            .expect_err("refusal ticket must fail");
        assert_cluster_error(&refusal, 403, "CONSOLE_NODE_MISMATCH");

        let mismatch = transport
            .read_boot_log(BootLogRequest {
                node_id: "node-console-uds".into(),
                vm_id: "vm-console-uds".into(),
                ticket: "mismatch-ticket".into(),
                max_bytes: 0,
                max_lines: 0,
            })
            .await
            .expect_err("mismatched vm_id response must fail");
        assert_cluster_error(&mismatch, 503, "CONSOLE_ROUTE_UNAVAILABLE");

        let large = transport
            .read_boot_log(BootLogRequest {
                node_id: "node-console-uds".into(),
                vm_id: "vm-console-uds".into(),
                ticket: "large-ticket".into(),
                max_bytes: 0,
                max_lines: 0,
            })
            .await
            .expect_err("oversized boot-log response must fail");
        assert_cluster_error(&large, 503, "CONSOLE_ROUTE_UNAVAILABLE");

        server.abort();
    }

    #[test]
    fn console_refusal_mapping_is_typed_and_fail_closed() {
        let cases: &[(&str, u16, &str)] = &[
            ("CONSOLE_TICKET_INVALID", 401, "CONSOLE_TICKET_INVALID"),
            ("CONSOLE_TICKET_REPLAYED", 401, "CONSOLE_TICKET_REPLAYED"),
            ("CONSOLE_NODE_MISMATCH", 403, "CONSOLE_NODE_MISMATCH"),
            ("CONSOLE_BOOT_LOG_REFUSED", 403, "CONSOLE_BOOT_LOG_REFUSED"),
            ("CONSOLE_RATE_LIMITED", 429, "CONSOLE_RATE_LIMITED"),
            ("CONSOLE_REPLAY_SET_FULL", 429, "CONSOLE_REPLAY_SET_FULL"),
            (
                "CONSOLE_CAPACITY_EXCEEDED",
                429,
                "CONSOLE_CAPACITY_EXCEEDED",
            ),
            ("CONSOLE_INVALID_VM_ID", 400, "CONSOLE_INVALID_VM_ID"),
            ("CONSOLE_INVALID_ARGUMENT", 400, "CONSOLE_INVALID_ARGUMENT"),
            ("CONSOLE_STREAM_PROTOCOL", 400, "CONSOLE_STREAM_PROTOCOL"),
            ("CONSOLE_VM_UNAVAILABLE", 404, "CONSOLE_VM_UNAVAILABLE"),
            ("CONSOLE_UNAVAILABLE", 503, "CONSOLE_ROUTE_UNAVAILABLE"),
            (
                "CONSOLE_UNKNOWN_FUTURE_CODE",
                503,
                "CONSOLE_UNKNOWN_FUTURE_CODE",
            ),
        ];
        for (code, status, expected) in cases {
            let mapped = map_console_code((*code).into(), "detail".into());
            assert_cluster_error(&mapped, *status, expected);
        }

        let transport_cases: Vec<(ChvError, u16, &str)> = vec![
            (
                ChvError::Precondition {
                    code: "CONSOLE_TICKET_INVALID".into(),
                    reason: "expired".into(),
                },
                401,
                "CONSOLE_TICKET_INVALID",
            ),
            (
                ChvError::Unimplemented {
                    reason: "old agent".into(),
                },
                503,
                "CONSOLE_ROUTE_UNAVAILABLE",
            ),
            (
                ChvError::BackendUnavailable {
                    backend: "agent".into(),
                    reason: "down".into(),
                },
                503,
                "CONSOLE_ROUTE_UNAVAILABLE",
            ),
            (
                ChvError::Unauthorized {
                    reason: "node auth".into(),
                },
                403,
                "CONSOLE_ROUTE_UNAVAILABLE",
            ),
            (
                ChvError::AccessDenied {
                    resource: "node".into(),
                    reason: "revoked".into(),
                },
                403,
                "CONSOLE_ROUTE_UNAVAILABLE",
            ),
            (
                ChvError::InvalidArgument {
                    field: "vm_id".into(),
                    reason: "bad".into(),
                },
                400,
                "CONSOLE_INVALID_ARGUMENT",
            ),
            (
                ChvError::NotFound {
                    resource: "vm".into(),
                    id: "vm-1".into(),
                },
                503,
                "CONSOLE_ROUTE_UNAVAILABLE",
            ),
            (
                ChvError::ResourceExhausted {
                    reason: "busy".into(),
                },
                429,
                "CONSOLE_CAPACITY_EXCEEDED",
            ),
            (
                ChvError::Conflict {
                    resource: "vm".into(),
                    id: "vm-1".into(),
                },
                503,
                "CONSOLE_ROUTE_UNAVAILABLE",
            ),
        ];
        for (error, status, expected) in transport_cases {
            let mapped = map_transport_error("node-1", error);
            assert_cluster_error(&mapped, status, expected);
        }

        let stream_cases: Vec<(ChvError, u16, &str)> = vec![
            (
                ChvError::Precondition {
                    code: "CONSOLE_NODE_MISMATCH".into(),
                    reason: "wrong node".into(),
                },
                403,
                "CONSOLE_NODE_MISMATCH",
            ),
            (
                ChvError::Unimplemented {
                    reason: "old agent".into(),
                },
                503,
                "CONSOLE_ROUTE_UNAVAILABLE",
            ),
            (
                ChvError::BackendUnavailable {
                    backend: "agent".into(),
                    reason: "stream interrupted".into(),
                },
                503,
                "CONSOLE_ROUTE_UNAVAILABLE",
            ),
            (
                ChvError::Unauthorized {
                    reason: "bad ticket".into(),
                },
                401,
                "CONSOLE_TICKET_INVALID",
            ),
            (
                ChvError::AccessDenied {
                    resource: "node".into(),
                    reason: "revoked".into(),
                },
                403,
                "CONSOLE_ROUTE_UNAVAILABLE",
            ),
            (
                ChvError::ResourceExhausted {
                    reason: "busy".into(),
                },
                429,
                "CONSOLE_CAPACITY_EXCEEDED",
            ),
            (
                ChvError::Conflict {
                    resource: "vm".into(),
                    id: "vm-1".into(),
                },
                503,
                "CONSOLE_ROUTE_UNAVAILABLE",
            ),
        ];
        for (error, status, expected) in stream_cases {
            let mapped = map_stream_error(error);
            assert_cluster_error(&mapped, status, expected);
        }
    }
}
