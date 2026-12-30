use chv_controlplane_store::CertificateRevocationRepository;
use chv_errors::{
    ChvError, CORE_OPERATION_ID_METADATA_KEY, CORE_OPERATION_PENDING_MARKER,
    REFUSAL_CODE_METADATA_KEY, REFUSAL_REASON_METADATA_KEY, STALE_GENERATION_REFUSAL,
};
use control_plane_node_api::control_plane_node_api as proto;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::net::{TcpStream, UnixStream};
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;
use tracing::Instrument;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CircuitState {
    Closed,
    Open,
    HalfOpen,
}

struct MethodCircuit {
    state: CircuitState,
    failures: Vec<Instant>,
    opened_at: Option<Instant>,
    /// Limits HalfOpen state to a single concurrent probe request.
    probe_in_flight: bool,
}

pub struct CircuitBreaker {
    inner: Mutex<HashMap<String, MethodCircuit>>,
    failure_threshold: usize,
    failure_window: Duration,
    open_duration: Duration,
}

impl CircuitBreaker {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            failure_threshold: 5,
            failure_window: Duration::from_secs(30),
            open_duration: Duration::from_secs(30),
        }
    }

    pub fn check(&self, method: &str) -> Result<(), ChvError> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let entry = inner
            .entry(method.to_string())
            .or_insert_with(|| MethodCircuit {
                state: CircuitState::Closed,
                failures: Vec::new(),
                opened_at: None,
                probe_in_flight: false,
            });

        match entry.state {
            CircuitState::Closed => Ok(()),
            CircuitState::Open => {
                if let Some(opened_at) = entry.opened_at {
                    if now.duration_since(opened_at) >= self.open_duration {
                        entry.state = CircuitState::HalfOpen;
                        entry.opened_at = None;
                        entry.probe_in_flight = true;
                        Ok(())
                    } else {
                        Err(ChvError::BackendUnavailable {
                            backend: "agent".to_string(),
                            reason: format!("circuit breaker open for {method}"),
                        })
                    }
                } else {
                    entry.state = CircuitState::HalfOpen;
                    entry.probe_in_flight = true;
                    Ok(())
                }
            }
            CircuitState::HalfOpen => {
                if entry.probe_in_flight {
                    // Only one probe request allowed in HalfOpen state
                    Err(ChvError::BackendUnavailable {
                        backend: "agent".to_string(),
                        reason: format!("circuit breaker half-open probe in flight for {method}"),
                    })
                } else {
                    entry.probe_in_flight = true;
                    Ok(())
                }
            }
        }
    }

    /// Release a half-open probe reservation when the caller admitted the
    /// probe but then provably did not invoke the RPC (for example a durable
    /// pre-send bookkeeping write failed). A closed breaker is unchanged.
    pub fn release_probe(&self, method: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = inner.get_mut(method) {
            if entry.state == CircuitState::HalfOpen {
                entry.probe_in_flight = false;
            }
        }
    }

    pub fn record_success(&self, method: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = inner.get_mut(method) {
            entry.state = CircuitState::Closed;
            entry.failures.clear();
            entry.opened_at = None;
            entry.probe_in_flight = false;
        }
    }

    pub fn record_failure(&self, method: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let entry = inner
            .entry(method.to_string())
            .or_insert_with(|| MethodCircuit {
                state: CircuitState::Closed,
                failures: Vec::new(),
                opened_at: None,
                probe_in_flight: false,
            });

        match entry.state {
            CircuitState::HalfOpen => {
                entry.state = CircuitState::Open;
                entry.opened_at = Some(now);
                entry.probe_in_flight = false;
                metrics::counter!(
                    "chv_node_client_circuit_breaker_trips_total",
                    "method" => method.to_string(),
                )
                .increment(1);
            }
            CircuitState::Closed => {
                entry
                    .failures
                    .retain(|&t| now.duration_since(t) < self.failure_window);
                entry.failures.push(now);
                if entry.failures.len() >= self.failure_threshold {
                    entry.state = CircuitState::Open;
                    entry.opened_at = Some(now);
                    entry.failures.clear();
                    metrics::counter!(
                        "chv_node_client_circuit_breaker_trips_total",
                        "method" => method.to_string(),
                    )
                    .increment(1);
                }
            }
            CircuitState::Open => {}
        }
    }
}

/// Fixed deadline for every administrative dispatch RPC (every method except
/// the legacy copy family, which #959 will bound by target capacity).
///
/// This is the historical 30 s bound, named so a caller can state — and a test
/// can assert — which deadline a request used instead of hard-coding a number
/// in several places.
pub(crate) const ADMINISTRATIVE_RPC_TIMEOUT: Duration = Duration::from_secs(30);

/// Start/reboot dispatch bound. The legacy (non-core-managed) agent awaits
/// the boot-liveness gate synchronously inside these two RPCs, so this must
/// exceed `chv_config::MAX_BOOT_LIVENESS_TIMEOUT_SECS` plus the ordinary
/// administrative headroom. Core-managed agents return at submit-ack.
pub(crate) const LIFECYCLE_BOOT_RPC_TIMEOUT: Duration = Duration::from_secs(150);

/// Stop dispatch bound. A legacy agent awaits the full explicit-stop
/// teardown inside this RPC: the 60 s graceful guest window, the orderly
/// `vmm.shutdown` confirmation, and (for a wedged VMM) the identity-checked
/// SIGKILL confirmation. The 30 s administrative bound would cancel the RPC
/// in the middle of that teardown, so the CP must keep waiting for the
/// agent's truthful terminal ack. Core-managed agents use the same RPC but
/// return `in_progress` while the executor works, so the longer bound is
/// only an upper bound, not added latency.
pub(crate) const LIFECYCLE_STOP_RPC_TIMEOUT: Duration = Duration::from_secs(150);

/// Run one agent RPC under an explicit deadline.
///
/// The tonic status → [`ChvError`] mapping is shared by every deadline so a
/// shorter or longer bound can never change *how* a failure is classified —
/// only when the RPC gives up. `method` also names the timeout's reason text.
async fn with_deadline<F, T>(
    future: F,
    backend: &str,
    method: &str,
    deadline: Duration,
) -> Result<T, ChvError>
where
    F: std::future::Future<Output = Result<tonic::Response<T>, tonic::Status>>,
{
    timeout(deadline, future)
        .await
        .map_err(|_| ChvError::BackendUnavailable {
            backend: backend.to_string(),
            reason: format!("{method} timed out after {}s", deadline.as_secs()),
        })?
        .map_err(|e| {
            // Preserve the error's identity for gRPC UNIMPLEMENTED (#378
            // §7 fast-fail piece): it is terminal-class for this method on
            // this peer — a verbatim retry can never succeed — so callers
            // (the orchestrator's dispatch-retry machinery) must be able to
            // distinguish it from retryable failures without string-matching
            // the status text. The message text is kept byte-identical to
            // the Internal flattening below so the agent's refusal
            // explanation (e.g. "snapshot_volume is unsupported in
            // core-managed mode") still rides the error. Every other tonic
            // code flattens exactly as before.
            //
            // E08: a typed `ChvError::Precondition` relayed from an agent
            // carries its contract code (`VOLUME_MIGRATION_*`,
            // `NFS_*`) as metadata. Recover it here so the operation
            // terminalises with the contract code instead of retrying a
            // deterministic refusal as a generic `Internal`.
            if let Some(code) = e
                .metadata()
                .get(REFUSAL_CODE_METADATA_KEY)
                .and_then(|value| value.to_str().ok())
            {
                return ChvError::Precondition {
                    code: code.to_string(),
                    reason: format!("{method} failed: {e}"),
                };
            }
            match e.code() {
                tonic::Code::Unimplemented => ChvError::Unimplemented {
                    reason: format!("{method} failed: {e}"),
                },
                // A misrouted/rejected request is permanent too. The
                // migration reaper parks such a cancel instead of retrying
                // forever, which only works if the code survives the
                // flattening below.
                tonic::Code::InvalidArgument => ChvError::InvalidArgument {
                    field: method.to_string(),
                    reason: format!("{method} failed: {e}"),
                },
                // Preserve a deterministic already-exists admission refusal as
                // its own typed error instead of flattening into an ambiguous
                // Internal outcome. Keep the historical `AlreadyExists` class
                // (not `Conflict`) so non-resize Core-managed operations do not
                // accidentally match existing `Conflict` pre-send predicates
                // and enter the generic bounded-retry arm; ResizeVolume
                // explicitly classifies `AlreadyExists` as a deterministic
                // pre-execution refusal. Unrelated unmarked preconditions keep
                // their historical flattening below.
                tonic::Code::AlreadyExists => ChvError::AlreadyExists {
                    resource: method.to_string(),
                    id: e.message().to_string(),
                },
                // #951: the agent accepted the mutation into the Core
                // journal but the operation was still non-terminal at its
                // bounded wait. This is neither a rejection nor a generic
                // `Internal`/`Unavailable`: keep the typed retryable class so
                // the orchestrator can re-dispatch without writing a
                // terminal `Failed/AGENT_REJECTED` row. The agent carries
                // the Core operation id in dedicated metadata.
                tonic::Code::FailedPrecondition
                    if e.metadata()
                        .get(REFUSAL_REASON_METADATA_KEY)
                        .and_then(|value| value.to_str().ok())
                        == Some(CORE_OPERATION_PENDING_MARKER) =>
                {
                    let operation_id = e
                        .metadata()
                        .get(CORE_OPERATION_ID_METADATA_KEY)
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("unknown")
                        .to_string();
                    ChvError::CoreOperationPending {
                        operation_id,
                        waited_secs: 0,
                    }
                }
                // #801: the agent's journal already holds a higher
                // generation than the intent we offered. The refusal is
                // deterministic for this intent, and the agent marks it in
                // response metadata precisely so it does not have to be
                // re-derived here (or matched against the message text).
                // The unmarked `FAILED_PRECONDITION` statuses stay
                // `Internal`: several of them are explicitly retryable
                // ("create is still in flight", cache lag).
                tonic::Code::FailedPrecondition
                    if e.metadata()
                        .get(REFUSAL_REASON_METADATA_KEY)
                        .and_then(|value| value.to_str().ok())
                        == Some(STALE_GENERATION_REFUSAL) =>
                {
                    ChvError::StaleGenerationRefused {
                        reason: format!("{method} failed: {e}"),
                    }
                }
                _ => ChvError::Internal {
                    reason: format!("{method} failed: {e}"),
                },
            }
        })
        .map(|r| r.into_inner())
}

/// [`with_deadline`] with the administrative 30 s bound. Every pre-#959 caller
/// uses this unchanged.
async fn with_timeout<F, T>(future: F, backend: &str, method: &str) -> Result<T, ChvError>
where
    F: std::future::Future<Output = Result<tonic::Response<T>, tonic::Status>>,
{
    with_deadline(future, backend, method, ADMINISTRATIVE_RPC_TIMEOUT).await
}

/// Per-dispatch agent authentication material.
///
/// The per-node credential (#1054) is bound to the node id/audience and is the
/// only credential the new/multi-host path accepts. The legacy shared bearer
/// token is carried only for single-host backward compatibility with agents or
/// control planes that predate per-node credentials; it is never attached in
/// multi-host mode.
#[derive(Clone, Default)]
pub struct DispatchAuth {
    legacy_token: Option<Arc<str>>,
    node_credential: Option<Arc<chv_common::NodeAgentCredential>>,
}

impl DispatchAuth {
    pub fn legacy(token: Option<&str>) -> Self {
        Self {
            legacy_token: token
                .map(str::trim)
                .filter(|token| !token.is_empty())
                .map(Arc::<str>::from),
            node_credential: None,
        }
    }

    pub fn node_credential(
        credential: chv_common::NodeAgentCredential,
        legacy_token: Option<&str>,
    ) -> Self {
        Self {
            legacy_token: legacy_token
                .map(str::trim)
                .filter(|token| !token.is_empty())
                .map(Arc::<str>::from),
            node_credential: Some(Arc::new(credential)),
        }
    }

    #[cfg(test)]
    pub(crate) fn test_legacy_token(&self) -> Option<&str> {
        self.legacy_token.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn test_node_credential(&self) -> Option<&chv_common::NodeAgentCredential> {
        self.node_credential.as_deref()
    }

    fn apply(&self, metadata: &mut tonic::metadata::MetadataMap) {
        if let Some(token) = &self.legacy_token {
            if let Ok(val) = tonic::metadata::MetadataValue::try_from(token.as_ref()) {
                metadata.insert(chv_common::NODE_AUTH_METADATA_KEY, val);
            }
        }
        let Some(credential) = &self.node_credential else {
            return;
        };
        let mut insert = |key: &'static str, value: &str| {
            if let Ok(val) = tonic::metadata::MetadataValue::try_from(value) {
                metadata.insert(key, val);
            }
        };
        insert(
            chv_common::NODE_CREDENTIAL_ID_METADATA_KEY,
            &credential.credential_id,
        );
        insert(
            chv_common::NODE_CREDENTIAL_SECRET_METADATA_KEY,
            &credential.secret,
        );
        insert(
            chv_common::NODE_CREDENTIAL_NODE_METADATA_KEY,
            &credential.node_id,
        );
        insert(
            chv_common::NODE_CREDENTIAL_AUDIENCE_METADATA_KEY,
            &credential.audience,
        );
        insert(
            chv_common::NODE_CREDENTIAL_EPOCH_METADATA_KEY,
            &credential.epoch.to_string(),
        );
    }
}

#[derive(Clone)]
pub struct NodeClient {
    reconcile: proto::reconcile_service_client::ReconcileServiceClient<Channel>,
    lifecycle: proto::lifecycle_service_client::LifecycleServiceClient<Channel>,
    migration_control:
        proto::migration_control_service_client::MigrationControlServiceClient<Channel>,
    /// #1208: separate additive ImageService on the same channel.
    image: proto::image_service_client::ImageServiceClient<Channel>,
    /// #1348: node-bound serial console and boot-log RPCs on the same channel.
    console: proto::console_service_client::ConsoleServiceClient<Channel>,
    circuit_breaker: Arc<CircuitBreaker>,
    /// Per-dispatch agent authentication material: the node-bound credential
    /// (#1054) and, only on the single-host compatibility path, the legacy
    /// shared bearer token (#662).
    auth: DispatchAuth,
    /// Serial of the leaf certificate the agent presented during the TLS
    /// handshake (`None` for Unix sockets). The pool records it and re-checks
    /// the denylist on every cache hit, so a channel pooled before a
    /// revocation cannot be reused (ADR-029 §3).
    presented_server_serial: Option<String>,
}

impl NodeClient {
    pub async fn connect(socket_path: &Path) -> Result<Self, ChvError> {
        Self::connect_with_breaker(socket_path, Arc::new(CircuitBreaker::new())).await
    }

    /// Connect with an explicit agent authentication token (#662).
    pub async fn connect_with_token(socket_path: &Path, token: &str) -> Result<Self, ChvError> {
        Self::connect_with_breaker_and_token(
            socket_path,
            Arc::new(CircuitBreaker::new()),
            Some(token),
        )
        .await
    }

    pub async fn connect_with_breaker(
        socket_path: &Path,
        circuit_breaker: Arc<CircuitBreaker>,
    ) -> Result<Self, ChvError> {
        Self::connect_with_breaker_and_token(socket_path, circuit_breaker, None).await
    }

    pub async fn connect_with_breaker_and_token(
        socket_path: &Path,
        circuit_breaker: Arc<CircuitBreaker>,
        token: Option<&str>,
    ) -> Result<Self, ChvError> {
        Self::connect_with_breaker_and_auth(
            socket_path,
            circuit_breaker,
            DispatchAuth::legacy(token),
        )
        .await
    }

    /// Connect with explicit per-node/legacy authentication material.
    pub async fn connect_with_breaker_and_auth(
        socket_path: &Path,
        circuit_breaker: Arc<CircuitBreaker>,
        auth: DispatchAuth,
    ) -> Result<Self, ChvError> {
        let path = socket_path.to_path_buf();
        let channel = Endpoint::try_from("http://[::]:50051")
            .map_err(|e| ChvError::InvalidArgument {
                field: "node_socket".to_string(),
                reason: e.to_string(),
            })?
            .connect_with_connector(service_fn(move |_: Uri| {
                let p = path.clone();
                async move {
                    let stream = UnixStream::connect(p).await?;
                    Ok::<_, std::io::Error>(hyper_util::rt::tokio::TokioIo::new(stream))
                }
            }))
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "agent".to_string(),
                reason: e.to_string(),
            })?;
        Ok(Self::from_channel_with_auth(channel, circuit_breaker, auth))
    }

    /// Connect to a node agent over mTLS (ADR-029 §1/§3).
    ///
    /// `server_name` is the node id and is set explicitly as the TLS server
    /// name: certificate verification is pinned to identity, so an address
    /// change never breaks (or bypasses) verification. An IP literal is
    /// refused — the endpoint's learned address is for dialling only.
    ///
    /// After the handshake the presented leaf is parsed with the same
    /// canonicalization as [`crate::peer_identity`]. Its subject `CN` must
    /// equal the expected node id byte-exactly (ADR-029 I3); a SAN-only match
    /// with a different or absent CN is refused as `NODE_IDENTITY_MISMATCH`
    /// before the denylist is consulted. The serial is then checked against
    /// the certificate denylist. A denied, unparseable, or unreadable-identity
    /// peer aborts the connection; an unreadable denylist also fails closed
    /// (`NODE_IDENTITY_REVOKED:` / `Internal`). The captured serial is kept on
    /// the returned client so the pool can re-check it on every cache reuse.
    ///
    /// Every TLS material problem is an error. There is no fallback to a Unix
    /// socket: a failed TCP dial must not be hidden behind a local success.
    #[allow(clippy::too_many_arguments)]
    pub async fn connect_tcp(
        host: &str,
        port: u16,
        server_name: &str,
        client_cert_path: &Path,
        client_key_path: &Path,
        ca_cert_path: &Path,
        revocation: &CertificateRevocationRepository,
        circuit_breaker: Arc<CircuitBreaker>,
        token: Option<&str>,
    ) -> Result<Self, ChvError> {
        Self::connect_tcp_with_auth(
            host,
            port,
            server_name,
            client_cert_path,
            client_key_path,
            ca_cert_path,
            revocation,
            circuit_breaker,
            DispatchAuth::legacy(token),
        )
        .await
    }

    /// Connect over mTLS with explicit per-node/legacy authentication material.
    #[allow(clippy::too_many_arguments)]
    pub async fn connect_tcp_with_auth(
        host: &str,
        port: u16,
        server_name: &str,
        client_cert_path: &Path,
        client_key_path: &Path,
        ca_cert_path: &Path,
        revocation: &CertificateRevocationRepository,
        circuit_breaker: Arc<CircuitBreaker>,
        auth: DispatchAuth,
    ) -> Result<Self, ChvError> {
        let server_name = server_name.trim();
        if server_name.is_empty() {
            return Err(ChvError::InvalidArgument {
                field: "agent_transport.server_name".to_string(),
                reason: "the agent TLS server name must be the node id, not empty".to_string(),
            });
        }
        if server_name.parse::<std::net::IpAddr>().is_ok() {
            return Err(ChvError::InvalidArgument {
                field: "agent_transport.server_name".to_string(),
                reason: format!(
                    "agent TLS server name {server_name:?} is an IP address; it must be the \
                     node id so endpoint changes cannot break certificate verification \
                     (ADR-029 §4)"
                ),
            });
        }

        let host = host.trim();
        if host.is_empty() {
            return Err(ChvError::InvalidArgument {
                field: "agent_transport.address".to_string(),
                reason: "the agent TCP host must not be empty".to_string(),
            });
        }
        let authority = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };

        let client_cert = read_tls_pem(client_cert_path, "agent_transport.tls.client_cert_path")?;
        let client_key = read_tls_pem(client_key_path, "agent_transport.tls.client_key_path")?;
        let ca_cert = read_tls_pem(ca_cert_path, "agent_transport.tls.ca_cert_path")?;
        let tls_config = Arc::new(build_dispatch_client_config(
            &client_cert,
            &client_key,
            &ca_cert,
        )?);

        let revocation = revocation.clone();
        let server_name_owned = server_name.to_string();
        let host_owned = host.to_string();
        // `connect_with_connector` reports connector failures as a generic
        // transport error. Keep the typed refusal (and the presented serial)
        // out-of-band so the caller sees `NODE_IDENTITY_REVOKED:` and the
        // pool can record exactly what the peer proved.
        let failure: Arc<Mutex<Option<ChvError>>> = Arc::new(Mutex::new(None));
        let presented: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        let connector = {
            let tls_config = tls_config.clone();
            let failure = failure.clone();
            let presented = presented.clone();
            move |uri: Uri| {
                let _ = uri;
                let tls_config = tls_config.clone();
                let failure = failure.clone();
                let presented = presented.clone();
                let revocation = revocation.clone();
                let server_name = server_name_owned.clone();
                let host = host_owned.clone();
                async move {
                    let outcome: Result<_, ChvError> = async {
                        let tcp = TcpStream::connect((host.as_str(), port))
                            .await
                            .map_err(|e| ChvError::BackendUnavailable {
                                backend: "agent".to_string(),
                                reason: format!("tcp connect to {host}:{port} failed: {e}"),
                            })?;
                        let expected_node_id = server_name.clone();
                        let server_name = ServerName::try_from(server_name).map_err(|e| {
                            ChvError::InvalidArgument {
                                field: "agent_transport.server_name".to_string(),
                                reason: format!("invalid TLS server name: {e}"),
                            }
                        })?;
                        let stream = TlsConnector::from(tls_config.clone())
                            .connect(server_name, tcp)
                            .await
                            .map_err(|e| ChvError::BackendUnavailable {
                                backend: "agent".to_string(),
                                reason: format!("mTLS handshake with {host}:{port} failed: {e}"),
                            })?;
                        let leaf = presented_leaf_identity(
                            stream.get_ref().1.peer_certificates(),
                            &expected_node_id,
                        )?;
                        ensure_serial_not_revoked(&revocation, &leaf.serial).await?;
                        *presented.lock().unwrap_or_else(|e| e.into_inner()) = Some(leaf.serial);
                        Ok(stream)
                    }
                    .await;

                    match outcome {
                        Ok(stream) => Ok(hyper_util::rt::tokio::TokioIo::new(stream)),
                        Err(err) => {
                            *failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(err);
                            Err(std::io::Error::other(
                                "agent dispatch TLS connection refused",
                            ))
                        }
                    }
                }
            }
        };

        // The connector performs TLS itself (with the node id as the server
        // name), so the tonic endpoint uses `http` purely to hand the URI to
        // the connector without tonic wrapping it in another TLS layer.
        let channel = Endpoint::try_from(format!("http://{authority}"))
            .map_err(|e| ChvError::InvalidArgument {
                field: "agent_transport.address".to_string(),
                reason: format!("invalid agent TCP endpoint {authority:?}: {e}"),
            })?
            .connect_with_connector(service_fn(connector))
            .await
            .map_err(|e| {
                let typed = failure.lock().unwrap_or_else(|e| e.into_inner()).take();
                typed.unwrap_or_else(|| ChvError::BackendUnavailable {
                    backend: "agent".to_string(),
                    reason: format!("mTLS dial to {authority} failed: {e}"),
                })
            })?;

        let presented = presented.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(presented) = presented else {
            return Err(ChvError::Internal {
                reason: format!(
                    "the agent at {authority} completed a TLS handshake without a captured \
                     node-server serial; refusing a channel whose identity could not be checked \
                     (ADR-029 §3)"
                ),
            });
        };

        let mut client = Self::from_channel_with_auth(channel, circuit_breaker, auth);
        client.presented_server_serial = Some(presented);
        Ok(client)
    }

    /// Serial of the node-server leaf the agent presented during the TLS
    /// handshake, or `None` for a Unix socket. The pool re-checks it against
    /// the denylist on every cache hit.
    pub fn presented_server_serial(&self) -> Option<&str> {
        self.presented_server_serial.as_deref()
    }

    fn from_channel_with_auth(
        channel: Channel,
        circuit_breaker: Arc<CircuitBreaker>,
        auth: DispatchAuth,
    ) -> Self {
        Self {
            reconcile: proto::reconcile_service_client::ReconcileServiceClient::new(
                channel.clone(),
            ),
            lifecycle: proto::lifecycle_service_client::LifecycleServiceClient::new(
                channel.clone(),
            ),
            migration_control:
                proto::migration_control_service_client::MigrationControlServiceClient::new(
                    channel.clone(),
                ),
            console: proto::console_service_client::ConsoleServiceClient::new(channel.clone()),
            image: proto::image_service_client::ImageServiceClient::new(channel),
            circuit_breaker,
            auth,
            presented_server_serial: None,
        }
    }

    /// #1208: stream an image to the node's ImageService. No fixed unary
    /// deadline is applied (bytes scale with image size); cancellation and
    /// idle/progress bounds are enforced by the relay and stord.
    pub async fn import_image<S>(
        &mut self,
        stream: S,
        operation_id: &str,
    ) -> Result<proto::ImageUploadResponse, ChvError>
    where
        S: futures::Stream<Item = proto::ImageUploadRequest> + Send + 'static,
    {
        let method = "import_image";
        let span = tracing::info_span!("import_image", operation_id);
        self.circuit_breaker.check(method)?;
        let request = with_operation_id_metadata(stream, operation_id, &self.auth);
        let result = self
            .image
            .import_image(request)
            .instrument(span)
            .await
            .map_err(map_stream_status)
            .and_then(|response| {
                let response = response.into_inner();
                check_image_result_meta(response.result.as_ref(), method)?;
                Ok(response)
            });
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        }
        result
    }

    /// #1208: idempotently delete a node-local image artifact via the agent
    /// ImageService (bounded administrative RPC).
    pub async fn delete_image(
        &mut self,
        node_id: &str,
        image_id: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::ImageDeleteResponse, ChvError> {
        let method = "delete_image";
        let req = proto::ImageDeleteRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: String::new(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            image_id: image_id.to_string(),
        };
        let span = tracing::info_span!("delete_image", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.image
                .delete_image(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await
        .and_then(|response| {
            check_image_result_meta(response.result.as_ref(), method)?;
            Ok(response)
        });
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        }
        result
    }

    /// #1348: open one serial-console stream on the owning agent over the
    /// existing mTLS/UDS gRPC channel. The caller supplies the already-
    /// ordered client frame stream (first frame MUST be `attach`); this
    /// attaches dispatch auth metadata, applies the administrative RPC
    /// deadline to stream establishment, and maps agent console refusals to
    /// typed errors preserving their `CONSOLE_*` code.
    pub async fn attach_console<S>(
        &mut self,
        node_id: &str,
        vm_id: &str,
        frames: S,
    ) -> Result<tonic::Streaming<proto::ConsoleServerFrame>, ChvError>
    where
        S: futures::Stream<Item = proto::ConsoleClientFrame> + Send + 'static,
    {
        let method = "attach_console";
        let span = tracing::info_span!("attach_console", node_id, vm_id);
        self.circuit_breaker.check(method)?;
        let mut request = tonic::Request::new(frames);
        self.auth.apply(request.metadata_mut());
        let result = timeout(
            ADMINISTRATIVE_RPC_TIMEOUT,
            self.console.attach_console(request),
        )
        .instrument(span)
        .await
        .map_err(|_| ChvError::BackendUnavailable {
            backend: "agent".to_string(),
            reason: format!(
                "{method} timed out after {}s",
                ADMINISTRATIVE_RPC_TIMEOUT.as_secs()
            ),
        })?
        .map_err(map_console_status)
        .map(|response| response.into_inner());
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        }
        result
    }

    /// #1348: read a bounded boot-log tail from the owning agent over the
    /// existing mTLS/UDS gRPC channel.
    #[allow(clippy::too_many_arguments)]
    pub async fn read_boot_log(
        &mut self,
        node_id: &str,
        vm_id: &str,
        ticket: &str,
        max_bytes: u32,
        max_lines: u32,
        operation_id: &str,
        requested_by: &str,
    ) -> Result<proto::ReadBootLogResponse, ChvError> {
        let method = "read_boot_log";
        let span = tracing::info_span!("read_boot_log", node_id, vm_id);
        self.circuit_breaker.check(method)?;
        let req = proto::ReadBootLogRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: String::new(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
            ticket: ticket.to_string(),
            max_bytes,
            max_lines,
        };
        let mut request = tonic::Request::new(req);
        self.auth.apply(request.metadata_mut());
        let result = timeout(
            ADMINISTRATIVE_RPC_TIMEOUT,
            self.console.read_boot_log(request),
        )
        .instrument(span)
        .await
        .map_err(|_| ChvError::BackendUnavailable {
            backend: "agent".to_string(),
            reason: format!(
                "{method} timed out after {}s",
                ADMINISTRATIVE_RPC_TIMEOUT.as_secs()
            ),
        })?
        .map_err(map_console_status)
        .map(|response| response.into_inner());
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        }
        result
    }

    pub async fn apply_vm_desired_state(
        &mut self,
        node_id: &str,
        vm_id: &str,
        generation: &str,
        spec_json: Vec<u8>,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::ApplyVmDesiredStateRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
            fragment: Some(proto::DesiredStateFragment {
                id: vm_id.to_string(),
                kind: "vm".to_string(),
                generation: generation.to_string(),
                spec_json,
                policy_json: vec![],
                updated_at: now_iso(),
                updated_by: requested_by.unwrap_or("control-plane").to_string(),
            }),
        };
        let method = "apply_vm_desired_state";
        let span = tracing::info_span!("apply_vm_desired_state", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.reconcile
                .apply_vm_desired_state(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    pub async fn apply_volume_desired_state(
        &mut self,
        node_id: &str,
        volume_id: &str,
        generation: &str,
        spec_json: Vec<u8>,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::ApplyVolumeDesiredStateRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            volume_id: volume_id.to_string(),
            fragment: Some(proto::DesiredStateFragment {
                id: volume_id.to_string(),
                kind: "volume".to_string(),
                generation: generation.to_string(),
                spec_json,
                policy_json: vec![],
                updated_at: now_iso(),
                updated_by: requested_by.unwrap_or("control-plane").to_string(),
            }),
        };
        let method = "apply_volume_desired_state";
        let span = tracing::info_span!("apply_volume_desired_state", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.reconcile
                .apply_volume_desired_state(with_operation_id_metadata(
                    req,
                    operation_id,
                    &self.auth,
                ))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    /// Backfill the agent's observed volume generation before a destroy.
    ///
    /// `ObserveVolumeGeneration` is side-effect-free: it records the
    /// generation without opening, mounting, attaching, or destroying
    /// anything. Delete dispatch calls it with the operation's journaled
    /// caller generation so a volume created or attached before the agent
    /// recorded volume generations can still satisfy the agent's equality
    /// check. The control plane's accept-time comparison is the authoritative
    /// guard; this call never decides whether the caller may delete.
    pub async fn observe_volume_generation(
        &mut self,
        node_id: &str,
        volume_id: &str,
        generation: u64,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::ObserveVolumeGenerationRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            volume_id: volume_id.to_string(),
            generation,
        };
        let method = "observe_volume_generation";
        let span = tracing::info_span!("observe_volume_generation", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.reconcile
                .observe_volume_generation(with_operation_id_metadata(
                    req,
                    operation_id,
                    &self.auth,
                ))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    /// P7-5: read-only observation of one VM's Core state on the owning node.
    ///
    /// Bound to the node identity inside the request; the CP re-binds the
    /// echoed node_id/vm_id to refuse a stale or misrouted answer. This call
    /// is side-effect-free and carries no definition payload or secrets.
    pub async fn observe_vm_core_state(
        &mut self,
        node_id: &str,
        vm_id: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::ObserveVmCoreStateResponse, ChvError> {
        self.observe_vm_core_state_with_staging_scope(
            node_id,
            vm_id,
            operation_id,
            requested_by,
            None,
        )
        .await
    }

    /// Read-only observation scoped to one exact destination migration
    /// operation so clean staging tombstone provenance can be verified.
    pub async fn observe_vm_core_state_for_destination_migration(
        &mut self,
        node_id: &str,
        vm_id: &str,
        operation_id: &str,
        requested_by: Option<&str>,
        migration_id: &str,
        destination_operation_id: &str,
    ) -> Result<proto::ObserveVmCoreStateResponse, ChvError> {
        self.observe_vm_core_state_with_staging_scope(
            node_id,
            vm_id,
            operation_id,
            requested_by,
            Some((migration_id, destination_operation_id)),
        )
        .await
    }

    async fn observe_vm_core_state_with_staging_scope(
        &mut self,
        node_id: &str,
        vm_id: &str,
        operation_id: &str,
        requested_by: Option<&str>,
        staging_scope: Option<(&str, &str)>,
    ) -> Result<proto::ObserveVmCoreStateResponse, ChvError> {
        let req = proto::ObserveVmCoreStateRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: String::new(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
            staging_migration_id: staging_scope
                .map(|(migration_id, _)| migration_id.to_string())
                .unwrap_or_default(),
            staging_operation_id: staging_scope
                .map(|(_, operation_id)| operation_id.to_string())
                .unwrap_or_default(),
            staging_role: if staging_scope.is_some() {
                proto::MigrationRole::Destination as i32
            } else {
                proto::MigrationRole::Unspecified as i32
            },
        };
        let method = "observe_vm_core_state";
        let span = tracing::info_span!("observe_vm_core_state", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .observe_vm_core_state(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    pub async fn apply_network_desired_state(
        &mut self,
        node_id: &str,
        network_id: &str,
        generation: &str,
        spec_json: Vec<u8>,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::ApplyNetworkDesiredStateRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            network_id: network_id.to_string(),
            fragment: Some(proto::DesiredStateFragment {
                id: network_id.to_string(),
                kind: "network".to_string(),
                generation: generation.to_string(),
                spec_json,
                policy_json: vec![],
                updated_at: now_iso(),
                updated_by: requested_by.unwrap_or("control-plane").to_string(),
            }),
        };
        let method = "apply_network_desired_state";
        let span = tracing::info_span!("apply_network_desired_state", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.reconcile
                .apply_network_desired_state(with_operation_id_metadata(
                    req,
                    operation_id,
                    &self.auth,
                ))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    pub async fn create_vm(
        &mut self,
        node_id: &str,
        vm_id: &str,
        generation: &str,
        vm_spec_json: Vec<u8>,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::CreateVmRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: vm_id.to_string(),
                vm_spec_json,
            }),
        };
        let method = "create_vm";
        let span = tracing::info_span!("create_vm", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .create_vm(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    pub async fn start_vm(
        &mut self,
        node_id: &str,
        vm_id: &str,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::StartVmRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
        };
        let method = "start_vm";
        let span = tracing::info_span!("start_vm", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_deadline(
            self.lifecycle
                .start_vm(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
            LIFECYCLE_BOOT_RPC_TIMEOUT,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    pub async fn stop_vm(
        &mut self,
        node_id: &str,
        vm_id: &str,
        generation: &str,
        force: bool,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::StopVmRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
            force,
        };
        let method = "stop_vm";
        let span = tracing::info_span!("stop_vm", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_deadline(
            self.lifecycle
                .stop_vm(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
            LIFECYCLE_STOP_RPC_TIMEOUT,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    pub async fn reboot_vm(
        &mut self,
        node_id: &str,
        vm_id: &str,
        generation: &str,
        force: bool,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::RebootVmRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
            force,
        };
        let method = "reboot_vm";
        let span = tracing::info_span!("reboot_vm", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_deadline(
            self.lifecycle
                .reboot_vm(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
            LIFECYCLE_BOOT_RPC_TIMEOUT,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    pub async fn delete_vm(
        &mut self,
        node_id: &str,
        vm_id: &str,
        generation: &str,
        force: bool,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::DeleteVmRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
            force,
        };
        let method = "delete_vm";
        let span = tracing::info_span!("delete_vm", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .delete_vm(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    pub async fn snapshot_vm(
        &mut self,
        node_id: &str,
        vm_id: &str,
        generation: &str,
        destination: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::SnapshotVmRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
            destination: destination.to_string(),
        };
        let method = "snapshot_vm";
        let span = tracing::info_span!("snapshot_vm", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .snapshot_vm(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn restore_snapshot(
        &mut self,
        node_id: &str,
        vm_id: &str,
        generation: &str,
        expected_generation: u64,
        source: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        self.restore_snapshot_with_options(
            node_id,
            vm_id,
            generation,
            expected_generation,
            source,
            &chv_common::restore_options::RestoreOptions::default(),
            operation_id,
            requested_by,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn restore_snapshot_with_options(
        &mut self,
        node_id: &str,
        vm_id: &str,
        generation: &str,
        expected_generation: u64,
        source: &str,
        restore_options: &chv_common::restore_options::RestoreOptions,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        restore_options
            .validate()
            .map_err(|error| ChvError::InvalidArgument {
                field: error.field.to_string(),
                reason: error.reason,
            })?;
        let memory_restore_mode = match restore_options.memory_restore_mode {
            None => proto::MemoryRestoreMode::Unspecified as i32,
            Some(chv_common::restore_options::MemoryRestoreMode::Copy) => {
                proto::MemoryRestoreMode::Copy as i32
            }
            Some(chv_common::restore_options::MemoryRestoreMode::OnDemand) => {
                proto::MemoryRestoreMode::Ondemand as i32
            }
        };
        let req = proto::RestoreSnapshotRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
            source: source.to_string(),
            expected_generation,
            prefault: restore_options.prefault,
            memory_restore_mode,
        };
        let method = "restore_snapshot";
        let span = tracing::info_span!("restore_snapshot", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .restore_snapshot(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn attach_volume(
        &mut self,
        node_id: &str,
        volume_id: &str,
        vm_id: &str,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
        backend_class: Option<&str>,
        volume_kind: Option<&str>,
        image_type: Option<&str>,
        nfs: Option<&NfsSpec>,
        qos: Option<&chv_hypervisor_api::DiskQos>,
    ) -> Result<proto::AckResponse, ChvError> {
        self.attach_volume_with_online(
            node_id,
            volume_id,
            vm_id,
            generation,
            operation_id,
            requested_by,
            backend_class,
            volume_kind,
            image_type,
            nfs,
            false,
            None,
            qos,
        )
        .await
    }

    /// ADR-053 O2b: `AttachVolume` dispatch carrying explicit online intent
    /// and the exact safe attachment id. Absent/false/empty preserves the
    /// historical stopped/offline wire shape byte-for-byte. Online dispatch
    /// carries the canonical writable local raw data carrier (`backend_class:
    /// local`, locator `{volume_id}.img`, `image_type: raw`) and never omits
    /// the explicit attachment id.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn attach_volume_with_online(
        &mut self,
        node_id: &str,
        volume_id: &str,
        vm_id: &str,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
        backend_class: Option<&str>,
        volume_kind: Option<&str>,
        image_type: Option<&str>,
        nfs: Option<&NfsSpec>,
        online: bool,
        attachment_id: Option<&str>,
        qos: Option<&chv_hypervisor_api::DiskQos>,
    ) -> Result<proto::AckResponse, ChvError> {
        let volume_spec_json = if online {
            volume_attach_spec_json_with_qos(
                volume_id,
                Some("local"),
                Some("data"),
                Some("raw"),
                None,
                qos,
            )
        } else {
            volume_attach_spec_json_with_qos(
                volume_id,
                backend_class,
                volume_kind,
                image_type,
                nfs,
                qos,
            )
        };
        let req = proto::AttachVolumeRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            volume: Some(proto::VolumeMutationSpec {
                volume_id: volume_id.to_string(),
                vm_id: vm_id.to_string(),
                // #379 PR 2 (A8): the volume's class rides the attach
                // dispatch — see [`volume_attach_spec_json`]. #533: the
                // volume's KIND rides it too, so a standalone volume's
                // attach opens at the #513 create carrier's locator
                // instead of the bare-id default's second file.
                volume_spec_json,
            }),
            attachment_id: attachment_id.unwrap_or("").to_string(),
            online,
        };
        let method = "attach_volume";
        let span = tracing::info_span!("attach_volume", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .attach_volume(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    /// #513 PR 1 (DP2): dispatch the standalone volume-create carrier.
    /// Dead-but-live with this PR — the only future caller is the
    /// orchestrator's `"CreateVolume"` arm, and no producer journals
    /// that operation type until the BFF route lands (PR 2). The
    /// `volume_spec_json` is built by [`volume_create_spec_json`]: the
    /// requested capacity (REQUIRED — the agent's open provisions the
    /// backing store; the attach path's option-less open cannot) plus
    /// the class through the documented #511 `backend_class` wire-key
    /// seam (NULL = local = no key materialized).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn create_volume(
        &mut self,
        node_id: &str,
        volume_id: &str,
        size_bytes: u64,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
        backend_class: Option<&str>,
        image_type: Option<&str>,
        nfs: Option<&NfsSpec>,
        owner_id: &str,
        volume_kind: &str,
        migratable: Option<bool>,
        qos: Option<&chv_hypervisor_api::DiskQos>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::CreateVolumeRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            volume: Some(proto::VolumeMutationSpec {
                volume_id: volume_id.to_string(),
                // Standalone volumes have no VM (DP4 defers
                // attach-at-create); the field is part of the shared
                // mutation-spec shape, unused here.
                vm_id: String::new(),
                volume_spec_json: volume_create_spec_json_with_migratable_and_qos(
                    size_bytes,
                    backend_class,
                    image_type,
                    nfs,
                    migratable,
                    qos,
                ),
            }),
            owner_id: owner_id.to_string(),
            volume_kind: volume_kind.to_string(),
        };
        let method = "create_volume";
        let span = tracing::info_span!("create_volume", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .create_volume(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    /// #522 PR 1 (DP2): dispatch the volume-delete carrier. Dead-but-
    /// live with this PR — the only future caller is the
    /// orchestrator's `"DeleteVolume"` arm, and no producer journals
    /// that operation type until the BFF route lands (PR 2). The
    /// volume's class rides the dispatch (resolved in the claim query
    /// like the attach arm's) so the agent can shape the DP4 carrier
    /// locator; a NULL class emits the empty string, never a
    /// materialized `"local"` (the #511 wire-key discipline). No size
    /// rides a delete, and the destroy is idempotent by stord's
    /// contract, so a redriven dispatch re-acks.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn delete_volume(
        &mut self,
        node_id: &str,
        volume_id: &str,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
        backend_class: Option<&str>,
        nfs: Option<&NfsSpec>,
        expected_generation: u64,
        owner_id: &str,
        volume_kind: &str,
        create_reclaim_operation_id: Option<&str>,
        create_reclaim_vm_id: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::DeleteVolumeRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            volume_id: volume_id.to_string(),
            backend_class: backend_class.unwrap_or("").to_string(),
            volume_spec_json: volume_delete_spec_json(nfs),
            expected_generation,
            owner_id: owner_id.to_string(),
            volume_kind: volume_kind.to_string(),
            create_reclaim_operation_id: create_reclaim_operation_id.map(str::to_owned),
            create_reclaim_vm_id: create_reclaim_vm_id.map(str::to_owned),
        };
        let method = "delete_volume";
        let span = tracing::info_span!("delete_volume", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .delete_volume(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    /// #355 (PR 1 of the decomposition): dispatch the network's stored
    /// firewall ruleset to one node's agent. `policy_json` is the NDS
    /// `firewall_rules_json` verbatim; `generation` rides
    /// `meta.desired_state_version` (the DP7 fence, enforced from PR 3).
    /// Dead-but-live with this PR: no producer journals an
    /// `UpdateNetworkPolicy` operation until the BFF route lands (PR 2).
    pub async fn apply_network_policy(
        &mut self,
        node_id: &str,
        network_id: &str,
        generation: &str,
        policy_json: &[u8],
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::ApplyNetworkPolicyRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            network_id: network_id.to_string(),
            policy_json: policy_json.to_vec(),
        };
        let method = "apply_network_policy";
        let span = tracing::info_span!("apply_network_policy", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .apply_network_policy(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    /// Relays the operator's terminal resolution of a restart-interrupted
    /// (`InspectRequired`) operation to the owning agent's core journal.
    /// Pure relay: the agent validates disposition/note and owns the
    /// terminal persistence; the control plane stays a desired-state
    /// authority.
    pub async fn resolve_inspect_required_operation(
        &mut self,
        node_id: &str,
        vm_id: &str,
        operation_id: &str,
        disposition: &str,
        note: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::ResolveInspectRequiredOperationRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: String::new(),
                request_unix_ms: now_unix_ms(),
            }),
            vm_id: vm_id.to_string(),
            operation_id: operation_id.to_string(),
            disposition: disposition.to_string(),
            note: note.to_string(),
        };
        let method = "resolve_inspect_required_operation";
        let span = tracing::info_span!("resolve_inspect_required_operation", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .resolve_inspect_required_operation(with_operation_id_metadata(
                    req,
                    operation_id,
                    &self.auth,
                ))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    /// #990: read-only artifact probe relayed to the agent's
    /// `ProbeVolumeArtifact`. The response is the observed fact set; an
    /// unavailable node/agent stays a retryable [`ChvError::BackendUnavailable`]
    /// so the caller can never treat an unreachable probe as absence.
    pub async fn probe_volume_artifact(
        &mut self,
        node_id: &str,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        operation_id: &str,
    ) -> Result<proto::ProbeVolumeArtifactResponse, ChvError> {
        let req = proto::ProbeVolumeArtifactRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: "control-plane".to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: String::new(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            volume_id: volume_id.to_string(),
            locator: locator.to_string(),
            backend_class: backend_class.to_string(),
        };
        let method = "probe_volume_artifact";
        let span = tracing::info_span!("probe_volume_artifact", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .probe_volume_artifact(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    /// Read-only snapshot existence/ambiguity probe relayed to the owning
    /// agent. A transport failure stays retryable and is never an absence.
    pub async fn stat_volume_snapshot(
        &mut self,
        node_id: &str,
        volume_id: &str,
        snapshot_name: &str,
        operation_id: &str,
    ) -> Result<proto::StatVolumeSnapshotResponse, ChvError> {
        let req = proto::StatVolumeSnapshotRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: "control-plane".to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: String::new(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            volume_id: volume_id.to_string(),
            snapshot_name: snapshot_name.to_string(),
        };
        let method = "stat_volume_snapshot";
        let span = tracing::info_span!("stat_volume_snapshot", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .stat_volume_snapshot(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    /// #947: read one core-managed execution operation's Core journal state
    /// from the owning agent (`GetOperationStatus`).
    ///
    /// Read-only relay: the agent derives the journal identity from the same
    /// persisted request data the dispatch used and reports the row's state.
    /// The client does not interpret any state — terminalisation is the
    /// orchestrator's decision, guarded by an identity match. gRPC
    /// `UNIMPLEMENTED` (an agent that predates the RPC) is preserved as
    /// [`ChvError::Unimplemented`] so the caller can keep polling instead of
    /// confusing it with a dispatch fast-fail. Timeouts and transport failures
    /// surface as ordinary retryable errors.
    pub async fn get_operation_status(
        &mut self,
        node_id: &str,
        operation_id: &str,
        kind: proto::CoreOperationKind,
        subject_id: &str,
        generation: u64,
        requested_by: Option<&str>,
    ) -> Result<proto::GetOperationStatusResponse, ChvError> {
        let req = proto::GetOperationStatusRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            kind: kind as i32,
            subject_id: subject_id.to_string(),
            generation,
            ..Default::default()
        };
        let method = "get_operation_status";
        let span = tracing::info_span!("get_operation_status", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .get_operation_status(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    /// P7-5: migration-aware `GetOperationStatus` read. Carries the additive
    /// migration identity (`migration_id`, `role`) so the agent can answer
    /// with a durable `MigrationObservation` bound to that exact identity.
    #[allow(clippy::too_many_arguments)]
    pub async fn get_migration_operation_status(
        &mut self,
        node_id: &str,
        operation_id: &str,
        kind: proto::CoreOperationKind,
        subject_id: &str,
        generation: u64,
        migration_id: &str,
        role: proto::MigrationRole,
        requested_by: Option<&str>,
    ) -> Result<proto::GetOperationStatusResponse, ChvError> {
        let req = proto::GetOperationStatusRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            kind: kind as i32,
            subject_id: subject_id.to_string(),
            generation,
            migration_id: migration_id.to_string(),
            role: role as i32,
        };
        let method = "get_operation_status";
        let span = tracing::info_span!("get_operation_status", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .get_operation_status(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn detach_volume(
        &mut self,
        node_id: &str,
        volume_id: &str,
        vm_id: &str,
        generation: &str,
        force: bool,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::DetachVolumeRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
            volume_id: volume_id.to_string(),
            force,
        };
        let method = "detach_volume";
        let span = tracing::info_span!("detach_volume", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .detach_volume(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    /// B1 (#1201): dispatch an explicit Core-managed stopped-VM network
    /// attachment. The agent requires `meta.operation_id` to be the CP
    /// operation row id, `meta.target_node_id` to be this node, and a
    /// canonical positive `meta.desired_state_version`.
    #[allow(clippy::too_many_arguments)]
    pub async fn attach_network(
        &mut self,
        node_id: &str,
        vm_id: &str,
        attachment: proto::NetworkAttachmentSpec,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        self.attach_network_with_online(
            node_id,
            vm_id,
            attachment,
            generation,
            operation_id,
            requested_by,
            false,
        )
        .await
    }

    /// ADR-053 O2c: dispatch an explicit online NIC attach. Absent/false
    /// preserves the stopped B1 wire shape byte-for-byte; online intent is
    /// carried only on the distinct live Core path with no legacy fallback.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn attach_network_with_online(
        &mut self,
        node_id: &str,
        vm_id: &str,
        attachment: proto::NetworkAttachmentSpec,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
        online: bool,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::AttachNetworkRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
            attachment: Some(attachment),
            online,
        };
        let method = "attach_network";
        let span = tracing::info_span!("attach_network", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .attach_network(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn detach_network(
        &mut self,
        node_id: &str,
        vm_id: &str,
        attachment_id: &str,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::DetachNetworkRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
            attachment_id: attachment_id.to_string(),
        };
        let method = "detach_network";
        let span = tracing::info_span!("detach_network", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .detach_network(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn replace_network_attachment(
        &mut self,
        node_id: &str,
        vm_id: &str,
        attachment_id: &str,
        attachment: proto::NetworkAttachmentSpec,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::ReplaceNetworkAttachmentRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
            attachment_id: attachment_id.to_string(),
            attachment: Some(attachment),
        };
        let method = "replace_network_attachment";
        let span = tracing::info_span!("replace_network_attachment", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .replace_network_attachment(with_operation_id_metadata(
                    req,
                    operation_id,
                    &self.auth,
                ))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    /// #1213: dispatch stopped-VM ISO media attach as a read-only raw disk.
    #[allow(clippy::too_many_arguments)]
    pub async fn attach_iso_media(
        &mut self,
        node_id: &str,
        vm_id: &str,
        attachment: proto::IsoMediaAttachmentSpec,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::AttachIsoMediaRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
            attachment: Some(attachment),
            // #1213: CP-only caller observation fence; the dispatch authority
            // generation stays in `meta.desired_state_version`.
            expected_generation: 0,
        };
        let method = "attach_iso_media";
        let span = tracing::info_span!("attach_iso_media", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .attach_iso_media(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn detach_iso_media(
        &mut self,
        node_id: &str,
        vm_id: &str,
        attachment_id: &str,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::DetachIsoMediaRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
            attachment_id: attachment_id.to_string(),
            // #1213: CP-only caller observation fence; the dispatch authority
            // generation stays in `meta.desired_state_version`.
            expected_generation: 0,
        };
        let method = "detach_iso_media";
        let span = tracing::info_span!("detach_iso_media", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .detach_iso_media(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_boot_order(
        &mut self,
        node_id: &str,
        vm_id: &str,
        ordered_attachment_ids: Vec<String>,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::UpdateBootOrderRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
            ordered_attachment_ids,
            expected_generation: 0,
        };
        let method = "update_boot_order";
        let span = tracing::info_span!("update_boot_order", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .update_boot_order(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    /// Row 16: `ResizeVolume` dispatch. Legacy callers pass zero/empty/`None`
    /// additive fields, keeping the pre-Row-16 wire request unchanged. The
    /// Core-managed path forwards the durable provenance the agent/runtime
    /// revalidates (local/raw/growth-only, detached or stopped-attached via
    /// `attached_vm_id`) and the caller-observed `expected_generation`
    /// precondition.
    #[allow(clippy::too_many_arguments)]
    pub async fn resize_volume(
        &mut self,
        node_id: &str,
        volume_id: &str,
        generation: &str,
        new_size_bytes: u64,
        operation_id: &str,
        requested_by: Option<&str>,
        expected_generation: u64,
        backend_class: Option<&str>,
        image_type: Option<&str>,
        migratable: Option<bool>,
        owner_id: &str,
        volume_kind: &str,
        current_size_bytes: u64,
        attached_vm_id: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        self.resize_volume_with_online(
            node_id,
            volume_id,
            generation,
            new_size_bytes,
            operation_id,
            requested_by,
            expected_generation,
            backend_class,
            image_type,
            migratable,
            owner_id,
            volume_kind,
            current_size_bytes,
            attached_vm_id,
            false,
            None,
        )
        .await
    }

    /// ADR-053 O2a: `ResizeVolume` dispatch carrying explicit online intent
    /// and the exact safe attachment id. Absent/false/empty preserves the
    /// pre-O2a offline wire shape.
    #[allow(clippy::too_many_arguments)]
    pub async fn resize_volume_with_online(
        &mut self,
        node_id: &str,
        volume_id: &str,
        generation: &str,
        new_size_bytes: u64,
        operation_id: &str,
        requested_by: Option<&str>,
        expected_generation: u64,
        backend_class: Option<&str>,
        image_type: Option<&str>,
        migratable: Option<bool>,
        owner_id: &str,
        volume_kind: &str,
        current_size_bytes: u64,
        attached_vm_id: Option<&str>,
        online: bool,
        attachment_id: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::ResizeVolumeRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            volume_id: volume_id.to_string(),
            new_size_bytes,
            expected_generation,
            backend_class: backend_class.unwrap_or("").to_string(),
            volume_spec_json: volume_resize_spec_json(image_type, migratable),
            owner_id: owner_id.to_string(),
            volume_kind: volume_kind.to_string(),
            current_size_bytes,
            attached_vm_id: attached_vm_id.unwrap_or("").to_string(),
            attachment_id: attachment_id.unwrap_or("").to_string(),
            online,
        };
        let method = "resize_volume";
        let span = tracing::info_span!("resize_volume", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .resize_volume(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    pub async fn snapshot_volume(
        &mut self,
        node_id: &str,
        volume_id: &str,
        generation: &str,
        snapshot_name: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        self.snapshot_volume_with_deadline(
            node_id,
            volume_id,
            generation,
            snapshot_name,
            operation_id,
            requested_by,
            ADMINISTRATIVE_RPC_TIMEOUT,
        )
        .await
    }

    /// #959 copy-budget variant: the same request and error mapping as
    /// [`Self::snapshot_volume`], bounded by an explicit deadline instead of
    /// the fixed 30 s administrative one.
    ///
    /// This variant carries no replay marker: it keeps the pre-#959 wire
    /// shape and is what a test or a future non-offloaded caller uses. The
    /// supervised legacy-copy lane calls
    /// [`Self::snapshot_volume_with_deadline_and_replay`] instead.
    // The request fields mirror the administrative wrapper exactly; the
    // explicit deadline is the deliberate eighth argument (#959).
    #[allow(clippy::too_many_arguments)]
    pub async fn snapshot_volume_with_deadline(
        &mut self,
        node_id: &str,
        volume_id: &str,
        generation: &str,
        snapshot_name: &str,
        operation_id: &str,
        requested_by: Option<&str>,
        deadline: Duration,
    ) -> Result<proto::AckResponse, ChvError> {
        self.snapshot_volume_with_deadline_impl(
            node_id,
            volume_id,
            generation,
            snapshot_name,
            operation_id,
            requested_by,
            deadline,
            false,
        )
        .await
    }

    /// #959 PR 3: the supervised legacy-copy dispatch. Identical to
    /// [`Self::snapshot_volume_with_deadline`] but sets the
    /// `x-chv-legacy-copy-replay: 1` marker, opting the dispatched operation
    /// into the agent's PR 2 replay fence (a re-dispatch observes the live
    /// copy or replays its cached terminal ack).
    #[allow(clippy::too_many_arguments)]
    pub async fn snapshot_volume_with_deadline_and_replay(
        &mut self,
        node_id: &str,
        volume_id: &str,
        generation: &str,
        snapshot_name: &str,
        operation_id: &str,
        requested_by: Option<&str>,
        deadline: Duration,
    ) -> Result<proto::AckResponse, ChvError> {
        self.snapshot_volume_with_deadline_impl(
            node_id,
            volume_id,
            generation,
            snapshot_name,
            operation_id,
            requested_by,
            deadline,
            true,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn snapshot_volume_with_deadline_impl(
        &mut self,
        node_id: &str,
        volume_id: &str,
        generation: &str,
        snapshot_name: &str,
        operation_id: &str,
        requested_by: Option<&str>,
        deadline: Duration,
        legacy_copy_replay: bool,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::SnapshotVolumeRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            volume_id: volume_id.to_string(),
            snapshot_name: snapshot_name.to_string(),
        };
        let method = "snapshot_volume";
        let span = tracing::info_span!("snapshot_volume", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_deadline(
            self.lifecycle
                .snapshot_volume(with_legacy_copy_metadata(
                    req,
                    operation_id,
                    &self.auth,
                    legacy_copy_replay,
                ))
                .instrument(span),
            "agent",
            method,
            deadline,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    pub async fn restore_volume(
        &mut self,
        node_id: &str,
        volume_id: &str,
        generation: &str,
        snapshot_name: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        self.restore_volume_with_deadline(
            node_id,
            volume_id,
            generation,
            snapshot_name,
            operation_id,
            requested_by,
            ADMINISTRATIVE_RPC_TIMEOUT,
        )
        .await
    }

    /// #959 copy-budget variant: the same request and error mapping as
    /// [`Self::restore_volume`], bounded by an explicit deadline instead of
    /// the fixed 30 s administrative one.
    ///
    /// This variant carries no replay marker (the pre-#959 wire shape).
    /// The supervised legacy-copy lane calls
    /// [`Self::restore_volume_with_deadline_and_replay`].
    // The request fields mirror the administrative wrapper exactly; the
    // explicit deadline is the deliberate eighth argument (#959).
    #[allow(clippy::too_many_arguments)]
    pub async fn restore_volume_with_deadline(
        &mut self,
        node_id: &str,
        volume_id: &str,
        generation: &str,
        snapshot_name: &str,
        operation_id: &str,
        requested_by: Option<&str>,
        deadline: Duration,
    ) -> Result<proto::AckResponse, ChvError> {
        self.restore_volume_with_deadline_impl(
            node_id,
            volume_id,
            generation,
            snapshot_name,
            operation_id,
            requested_by,
            deadline,
            false,
        )
        .await
    }

    /// #959 PR 3: the supervised legacy-copy dispatch with the
    /// `x-chv-legacy-copy-replay: 1` marker. The marker is what makes a
    /// legacy restore observe a live duplicate instead of starting a second
    /// copy (PR 2's deliberate restore asymmetry).
    #[allow(clippy::too_many_arguments)]
    pub async fn restore_volume_with_deadline_and_replay(
        &mut self,
        node_id: &str,
        volume_id: &str,
        generation: &str,
        snapshot_name: &str,
        operation_id: &str,
        requested_by: Option<&str>,
        deadline: Duration,
    ) -> Result<proto::AckResponse, ChvError> {
        self.restore_volume_with_deadline_impl(
            node_id,
            volume_id,
            generation,
            snapshot_name,
            operation_id,
            requested_by,
            deadline,
            true,
        )
        .await
    }

    /// Row 3: Core-managed restore dispatch carrying the caller-observed
    /// generation and durable provenance. Legacy callers keep
    /// [`Self::restore_volume`] / deadline wrappers with zero/empty fields.
    #[allow(clippy::too_many_arguments)]
    pub async fn restore_volume_core(
        &mut self,
        node_id: &str,
        volume_id: &str,
        generation: &str,
        expected_generation: u64,
        snapshot_name: &str,
        operation_id: &str,
        requested_by: Option<&str>,
        backend_class: &str,
        volume_spec_json: Vec<u8>,
        owner_id: &str,
        volume_kind: &str,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::RestoreVolumeRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            volume_id: volume_id.to_string(),
            snapshot_name: snapshot_name.to_string(),
            expected_generation,
            backend_class: backend_class.to_string(),
            volume_spec_json,
            owner_id: owner_id.to_string(),
            volume_kind: volume_kind.to_string(),
        };
        let method = "restore_volume";
        let span = tracing::info_span!("restore_volume", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .restore_volume(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn restore_volume_with_deadline_impl(
        &mut self,
        node_id: &str,
        volume_id: &str,
        generation: &str,
        snapshot_name: &str,
        operation_id: &str,
        requested_by: Option<&str>,
        deadline: Duration,
        legacy_copy_replay: bool,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::RestoreVolumeRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            volume_id: volume_id.to_string(),
            snapshot_name: snapshot_name.to_string(),
            expected_generation: 0,
            backend_class: String::new(),
            volume_spec_json: Vec::new(),
            owner_id: String::new(),
            volume_kind: String::new(),
        };
        let method = "restore_volume";
        let span = tracing::info_span!("restore_volume", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_deadline(
            self.lifecycle
                .restore_volume(with_legacy_copy_metadata(
                    req,
                    operation_id,
                    &self.auth,
                    legacy_copy_replay,
                ))
                .instrument(span),
            "agent",
            method,
            deadline,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn delete_volume_snapshot(
        &mut self,
        node_id: &str,
        volume_id: &str,
        generation: &str,
        expected_generation: u64,
        snapshot_name: &str,
        operation_id: &str,
        requested_by: Option<&str>,
        backend_class: &str,
        volume_spec_json: Vec<u8>,
        owner_id: &str,
        volume_kind: &str,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::DeleteVolumeSnapshotRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                // `generation` is the auto-reserved dispatch generation;
                // `expected_generation` is the caller-observed volume
                // generation and is deliberately carried in its own field.
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            volume_id: volume_id.to_string(),
            snapshot_name: snapshot_name.to_string(),
            expected_generation,
            backend_class: backend_class.to_string(),
            volume_spec_json,
            owner_id: owner_id.to_string(),
            volume_kind: volume_kind.to_string(),
        };
        let method = "delete_volume_snapshot";
        let span = tracing::info_span!("delete_volume_snapshot", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .delete_volume_snapshot(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    pub async fn clone_volume(
        &mut self,
        node_id: &str,
        source_volume_id: &str,
        target_volume_id: &str,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        self.clone_volume_with_deadline(
            node_id,
            source_volume_id,
            target_volume_id,
            generation,
            operation_id,
            requested_by,
            ADMINISTRATIVE_RPC_TIMEOUT,
        )
        .await
    }

    /// #959 copy-budget variant: the same request and error mapping as
    /// [`Self::clone_volume`], bounded by an explicit deadline instead of the
    /// fixed 30 s administrative one.
    ///
    /// This variant carries no replay marker (the pre-#959 wire shape).
    /// The supervised legacy-copy lane calls
    /// [`Self::clone_volume_with_deadline_and_replay`].
    // The request fields mirror the administrative wrapper exactly; the
    // explicit deadline is the deliberate eighth argument (#959).
    #[allow(clippy::too_many_arguments)]
    pub async fn clone_volume_with_deadline(
        &mut self,
        node_id: &str,
        source_volume_id: &str,
        target_volume_id: &str,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
        deadline: Duration,
    ) -> Result<proto::AckResponse, ChvError> {
        self.clone_volume_with_deadline_impl(
            node_id,
            source_volume_id,
            target_volume_id,
            generation,
            operation_id,
            requested_by,
            deadline,
            false,
        )
        .await
    }

    /// #959 PR 3: the supervised legacy-copy dispatch with the
    /// `x-chv-legacy-copy-replay: 1` marker.
    #[allow(clippy::too_many_arguments)]
    pub async fn clone_volume_with_deadline_and_replay(
        &mut self,
        node_id: &str,
        source_volume_id: &str,
        target_volume_id: &str,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
        deadline: Duration,
    ) -> Result<proto::AckResponse, ChvError> {
        self.clone_volume_with_deadline_impl(
            node_id,
            source_volume_id,
            target_volume_id,
            generation,
            operation_id,
            requested_by,
            deadline,
            true,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn clone_volume_with_deadline_impl(
        &mut self,
        node_id: &str,
        source_volume_id: &str,
        target_volume_id: &str,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
        deadline: Duration,
        legacy_copy_replay: bool,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::CloneVolumeRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            source_volume_id: source_volume_id.to_string(),
            target_volume_id: target_volume_id.to_string(),
        };
        let method = "clone_volume";
        let span = tracing::info_span!("clone_volume", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_deadline(
            self.lifecycle
                .clone_volume(with_legacy_copy_metadata(
                    req,
                    operation_id,
                    &self.auth,
                    legacy_copy_replay,
                ))
                .instrument(span),
            "agent",
            method,
            deadline,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    pub async fn start_network(
        &mut self,
        node_id: &str,
        network_id: &str,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::StartNetworkRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            network_id: network_id.to_string(),
        };
        let method = "start_network";
        let span = tracing::info_span!("start_network", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .start_network(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    pub async fn stop_network(
        &mut self,
        node_id: &str,
        network_id: &str,
        generation: &str,
        force: bool,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::StopNetworkRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            network_id: network_id.to_string(),
            force,
        };
        let method = "stop_network";
        let span = tracing::info_span!("stop_network", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .stop_network(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    pub async fn restart_network(
        &mut self,
        node_id: &str,
        network_id: &str,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::RestartNetworkRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            network_id: network_id.to_string(),
        };
        let method = "restart_network";
        let span = tracing::info_span!("restart_network", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .restart_network(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    pub async fn pause_vm(
        &mut self,
        node_id: &str,
        vm_id: &str,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::PauseVmRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
        };
        let method = "pause_vm";
        let span = tracing::info_span!("pause_vm", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .pause_vm(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    /// E09: probe whether the agent knows the VM's VMM. Used to prove the
    /// destination standby definition exists before dispatching
    /// `receive-migration` — the legacy create is asynchronous, so the
    /// `ApplyVmDesiredState` ack only means "fragment stored".
    ///
    /// The RPC carries no `RequestMeta`; the transport metadata still carries
    /// the operation id and node auth token. A failure means "not created yet"
    /// (or the VMM is wedged); the caller polls with a bounded deadline.
    pub async fn ping_vmm(
        &mut self,
        node_id: &str,
        vm_id: &str,
        operation_id: &str,
    ) -> Result<proto::PingVmmResponse, ChvError> {
        let req = proto::PingVmmRequest {
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
        };
        let method = "ping_vmm";
        let span = tracing::info_span!("ping_vmm", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .ping_vmm(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    pub async fn resume_vm(
        &mut self,
        node_id: &str,
        vm_id: &str,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::ResumeVmRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
        };
        let method = "resume_vm";
        let span = tracing::info_span!("resume_vm", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .resume_vm(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    pub async fn power_button_vm(
        &mut self,
        node_id: &str,
        vm_id: &str,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::PowerButtonVmRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
        };
        let method = "power_button_vm";
        let span = tracing::info_span!("power_button_vm", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .power_button_vm(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    /// Admit one `inject_nmi_vm` call through the node circuit breaker.
    /// The orchestrator calls this immediately before recording the dispatch
    /// attempt and marks its `nmi_send_started` phase only after admission,
    /// then uses [`Self::inject_nmi_vm_admitted`] so the half-open probe is
    /// not consumed and re-checked twice.
    pub fn admit_inject_nmi_vm(&self) -> Result<(), ChvError> {
        self.circuit_breaker.check("inject_nmi_vm")
    }

    /// Release a half-open admission reserved by [`Self::admit_inject_nmi_vm`]
    /// when a local pre-send step failed before the RPC was invoked.
    pub fn release_inject_nmi_vm_admission(&self) {
        self.circuit_breaker.release_probe("inject_nmi_vm");
    }

    pub async fn inject_nmi_vm(
        &mut self,
        node_id: &str,
        vm_id: &str,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        self.admit_inject_nmi_vm()?;
        self.inject_nmi_vm_admitted(node_id, vm_id, generation, operation_id, requested_by)
            .await
    }

    /// Send `inject_nmi_vm` after the caller already admitted it through
    /// [`Self::admit_inject_nmi_vm`]. Performs no second circuit check.
    pub async fn inject_nmi_vm_admitted(
        &mut self,
        node_id: &str,
        vm_id: &str,
        generation: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::InjectNmiVmRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
        };
        let method = "inject_nmi_vm";
        let span = tracing::info_span!("inject_nmi_vm", operation_id);
        let result = with_timeout(
            self.lifecycle
                .inject_nmi_vm(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Ok(_) | Err(_) => {
                // A typed refusal or application error means the agent
                // answered and the transport is reachable. Clear any consumed
                // half-open probe reservation (closing the circuit) instead of
                // leaving `probe_in_flight` wedged forever.
                self.circuit_breaker.record_success(method);
            }
        };
        result
    }

    pub async fn coredump_vm(
        &mut self,
        node_id: &str,
        vm_id: &str,
        generation: &str,
        destination: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::CoredumpVmRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
            destination: destination.to_string(),
        };
        let method = "coredump_vm";
        let span = tracing::info_span!("coredump_vm", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .coredump_vm(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    /// E08: start (or idempotently replay) the offline local→nfs copy on the
    /// copying node. The request carries the export identity and lease, never
    /// a path (D-E08-10).
    #[allow(clippy::too_many_arguments)]
    pub async fn migrate_volume(
        &mut self,
        node_id: &str,
        volume_id: &str,
        operation_id: &str,
        source_class: &str,
        target_class: &str,
        nfs_mount_path: &str,
        nfs_fsid: &str,
        lease: proto::VolumeMigrationLease,
        capacity_bytes: u64,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::MigrateVolumeRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                // The copy is an offline operation with no desired VM
                // generation; the volume generation is journaled on the
                // CP operation row instead.
                desired_state_version: String::new(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            volume_id: volume_id.to_string(),
            operation_id: operation_id.to_string(),
            source_class: source_class.to_string(),
            target_class: target_class.to_string(),
            nfs_mount_path: nfs_mount_path.to_string(),
            nfs_fsid: nfs_fsid.to_string(),
            lease: Some(lease),
            capacity_bytes,
            digest_algo: "sha256".to_string(),
            chunk_bytes: 0,
        };
        let method = "migrate_volume";
        let span = tracing::info_span!("migrate_volume", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .migrate_volume(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    pub async fn get_volume_migration_status(
        &mut self,
        node_id: &str,
        volume_id: &str,
        operation_id: &str,
    ) -> Result<proto::VolumeMigrationStatusResponse, ChvError> {
        let req = proto::GetVolumeMigrationStatusRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: "control-plane".to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: String::new(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            volume_id: volume_id.to_string(),
            operation_id: operation_id.to_string(),
        };
        let method = "get_volume_migration_status";
        let span = tracing::info_span!("get_volume_migration_status", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .get_volume_migration_status(with_operation_id_metadata(
                    req,
                    operation_id,
                    &self.auth,
                ))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    pub async fn cancel_volume_migration(
        &mut self,
        node_id: &str,
        volume_id: &str,
        operation_id: &str,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::CancelVolumeMigrationRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: "control-plane".to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: String::new(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            volume_id: volume_id.to_string(),
            operation_id: operation_id.to_string(),
        };
        let method = "cancel_volume_migration";
        let span = tracing::info_span!("cancel_volume_migration", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .cancel_volume_migration(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn commit_volume_migration(
        &mut self,
        node_id: &str,
        volume_id: &str,
        operation_id: &str,
        nfs_mount_path: &str,
        nfs_fsid: &str,
        temp_locator: &str,
        expected_digest: &str,
    ) -> Result<proto::CommitVolumeMigrationResponse, ChvError> {
        let req = proto::CommitVolumeMigrationRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: "control-plane".to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: String::new(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            volume_id: volume_id.to_string(),
            operation_id: operation_id.to_string(),
            nfs_mount_path: nfs_mount_path.to_string(),
            nfs_fsid: nfs_fsid.to_string(),
            temp_locator: temp_locator.to_string(),
            expected_digest: expected_digest.to_string(),
        };
        let method = "commit_volume_migration";
        let span = tracing::info_span!("commit_volume_migration", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .commit_volume_migration(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    pub async fn close_volume_migration(
        &mut self,
        node_id: &str,
        volume_id: &str,
        operation_id: &str,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::CloseVolumeMigrationRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: "control-plane".to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: String::new(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            volume_id: volume_id.to_string(),
            operation_id: operation_id.to_string(),
        };
        let method = "close_volume_migration";
        let span = tracing::info_span!("close_volume_migration", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .close_volume_migration(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn destroy_volume_migration(
        &mut self,
        node_id: &str,
        volume_id: &str,
        operation_id: &str,
        nfs_mount_path: &str,
        nfs_fsid: &str,
        temp_locator: &str,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::DestroyVolumeMigrationRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: "control-plane".to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: String::new(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            volume_id: volume_id.to_string(),
            operation_id: operation_id.to_string(),
            nfs_mount_path: nfs_mount_path.to_string(),
            nfs_fsid: nfs_fsid.to_string(),
            temp_locator: temp_locator.to_string(),
        };
        let method = "destroy_volume_migration";
        let span = tracing::info_span!("destroy_volume_migration", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .destroy_volume_migration(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn migrate_vm(
        &mut self,
        node_id: &str,
        vm_id: &str,
        generation: &str,
        source_node_id: &str,
        destination_node_id: &str,
        config: proto::MigrationConfig,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::MigrateVmRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
            source_node_id: source_node_id.to_string(),
            destination_node_id: destination_node_id.to_string(),
            config: Some(config),
            ..Default::default()
        };
        let method = "migrate_vm";
        let span = tracing::info_span!("migrate_vm", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .migrate_vm(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    /// P7-5: dispatch a Core-managed migration role request carrying the
    /// additive durable fences and (destination only) canonical Core VM
    /// definition JSON. The legacy `migrate_vm` wrapper above stays
    /// byte-identical with empty/zero Core fields for explicit legacy rows.
    #[allow(clippy::too_many_arguments)]
    pub async fn migrate_vm_core(
        &mut self,
        node_id: &str,
        vm_id: &str,
        generation: &str,
        source_node_id: &str,
        destination_node_id: &str,
        config: proto::MigrationConfig,
        operation_id: &str,
        requested_by: Option<&str>,
        migration_id: &str,
        expected_placement_generation: u64,
        handoff_epoch: u64,
        expected_vm_version: u64,
        role: proto::MigrationRole,
        destination_vm_definition_json: Vec<u8>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::MigrateVmRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
            source_node_id: source_node_id.to_string(),
            destination_node_id: destination_node_id.to_string(),
            config: Some(config),
            migration_id: migration_id.to_string(),
            expected_placement_generation,
            handoff_epoch,
            expected_vm_version,
            role: role as i32,
            destination_vm_definition_json,
        };
        let method = "migrate_vm";
        let span = tracing::info_span!("migrate_vm", operation_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .migrate_vm(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    /// Ask the source agent to abort a detached migration task (#656).
    ///
    /// The response is meaningful even on success: `cancelled == false`
    /// (`outcome == "not_tracked"`) means the agent has no task for this
    /// operation, which is the expected agent-restart case and must be
    /// treated as terminal by the caller. Only a transport error is retryable.
    pub async fn cancel_migration(
        &mut self,
        node_id: &str,
        operation_id: &str,
        migration_id: &str,
    ) -> Result<proto::CancelMigrationResponse, ChvError> {
        let req = proto::CancelMigrationRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: "control-plane".to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: String::new(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            operation_id: operation_id.to_string(),
            migration_id: migration_id.to_string(),
            ..Default::default()
        };
        let method = "cancel_migration";
        let span = tracing::info_span!("cancel_migration", operation_id, migration_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.migration_control
                .cancel_migration(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    /// P7-5: dispatch a Core-managed cancellation control carrying the
    /// additive identity/fence fields. The legacy `cancel_migration` wrapper
    /// above stays byte-identical for explicit legacy rows.
    #[allow(clippy::too_many_arguments)]
    pub async fn cancel_migration_core(
        &mut self,
        node_id: &str,
        operation_id: &str,
        migration_id: &str,
        vm_id: &str,
        target_role: proto::MigrationRole,
        expected_placement_generation: u64,
        migration_generation: u64,
        handoff_epoch: u64,
        expected_vm_version: u64,
    ) -> Result<proto::CancelMigrationResponse, ChvError> {
        if expected_placement_generation == 0 {
            return Err(ChvError::InvalidArgument {
                field: "expected_placement_generation".to_string(),
                reason: "Core cancel requires a positive placement generation".to_string(),
            });
        }
        if migration_generation == 0 {
            return Err(ChvError::InvalidArgument {
                field: "desired_state_version".to_string(),
                reason: "Core cancel requires the migration operation's positive global generation"
                    .to_string(),
            });
        }
        let req = proto::CancelMigrationRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: "control-plane".to_string(),
                target_node_id: node_id.to_string(),
                // Lifecycle metadata carries the migration operation's global
                // generation (the same domain as Core dispatch/observation),
                // never the placement generation. `expected_placement_generation`
                // below remains the strictly placement-scoped fence field.
                desired_state_version: migration_generation.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            operation_id: operation_id.to_string(),
            migration_id: migration_id.to_string(),
            vm_id: vm_id.to_string(),
            target_role: target_role as i32,
            expected_placement_generation,
            handoff_epoch,
            expected_vm_version,
        };
        let method = "cancel_migration";
        let span = tracing::info_span!("cancel_migration", operation_id, migration_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.migration_control
                .cancel_migration(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    /// Dispatch an ADR-021 fabric plan to a node agent's UpdateOverlay RPC.
    ///
    /// The legacy pre-ADR-021 VTEP/FDB variants were retired; `fabric` is
    /// required (nwd rejects a fabric-less UpdateOverlay in-band).
    #[allow(clippy::too_many_arguments)]
    pub async fn update_overlay(
        &mut self,
        node_id: &str,
        network_id: &str,
        vni: u32,
        operation_id: &str,
        requested_by: Option<&str>,
        fabric: Option<proto::FabricPlan>,
        desired_state_version: &str,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::UpdateOverlayRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: desired_state_version.to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            network_id: network_id.to_string(),
            vni,
            // Deprecated legacy fields (pre-ADR-021): never populated.
            vtep_endpoints: Vec::new(),
            fdb_entries: Vec::new(),
            fabric,
        };
        let method = "update_overlay";
        let span = tracing::info_span!("update_overlay", operation_id, network_id);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .update_overlay(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }

    pub async fn send_gratuitous_arp(
        &mut self,
        node_id: &str,
        network_id: &str,
        vm_ip: &str,
        bridge_name: &str,
        operation_id: &str,
        requested_by: Option<&str>,
    ) -> Result<proto::AckResponse, ChvError> {
        let req = proto::SendGratuitousArpRequest {
            meta: Some(proto::RequestMeta {
                operation_id: operation_id.to_string(),
                requested_by: requested_by.unwrap_or("control-plane").to_string(),
                target_node_id: node_id.to_string(),
                desired_state_version: "".to_string(),
                request_unix_ms: now_unix_ms(),
            }),
            node_id: node_id.to_string(),
            network_id: network_id.to_string(),
            vm_ip: vm_ip.to_string(),
            bridge_name: bridge_name.to_string(),
        };
        let method = "send_gratuitous_arp";
        let span = tracing::info_span!("send_gratuitous_arp", operation_id, network_id, vm_ip);
        self.circuit_breaker.check(method)?;
        let result = with_timeout(
            self.lifecycle
                .send_gratuitous_arp(with_operation_id_metadata(req, operation_id, &self.auth))
                .instrument(span),
            "agent",
            method,
        )
        .await;
        match &result {
            Ok(_) => self.circuit_breaker.record_success(method),
            Err(ChvError::BackendUnavailable { .. }) => self.circuit_breaker.record_failure(method),
            Err(_) => {}
        };
        result
    }
}

fn read_tls_pem(path: &Path, field: &str) -> Result<Vec<u8>, ChvError> {
    std::fs::read(path).map_err(|e| ChvError::InvalidArgument {
        field: field.to_string(),
        reason: format!("cannot read {}: {e}", path.display()),
    })
}

/// Build the rustls client config used for TCP agent dispatch.
///
/// The three PEM files are the same ones tonic's `ClientTlsConfig` previously
/// consumed: the node CA as the only trust anchor, the control-plane client
/// identity, and exactly `h2` ALPN. `with_client_auth_cert` rejects a key that
/// does not match the certificate, so a mismatched pair fails at connect.
fn build_dispatch_client_config(
    client_cert_pem: &[u8],
    client_key_pem: &[u8],
    ca_cert_pem: &[u8],
) -> Result<rustls::ClientConfig, ChvError> {
    let mut roots = rustls::RootCertStore::empty();
    let mut ca_count = 0usize;
    for cert in CertificateDer::pem_slice_iter(ca_cert_pem) {
        let cert = cert.map_err(|e| ChvError::InvalidArgument {
            field: "agent_transport.tls.ca_cert_path".to_string(),
            reason: format!("cannot parse the node CA PEM: {e}"),
        })?;
        roots.add(cert).map_err(|e| ChvError::InvalidArgument {
            field: "agent_transport.tls.ca_cert_path".to_string(),
            reason: format!("cannot trust the node CA certificate: {e}"),
        })?;
        ca_count += 1;
    }
    if ca_count == 0 {
        return Err(ChvError::InvalidArgument {
            field: "agent_transport.tls.ca_cert_path".to_string(),
            reason: "the node CA PEM contains no certificate".to_string(),
        });
    }

    let client_certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(client_cert_pem)
            .collect::<Result<_, _>>()
            .map_err(|e| ChvError::InvalidArgument {
                field: "agent_transport.tls.client_cert_path".to_string(),
                reason: format!("cannot parse the control-plane client certificate PEM: {e}"),
            })?;
    if client_certs.is_empty() {
        return Err(ChvError::InvalidArgument {
            field: "agent_transport.tls.client_cert_path".to_string(),
            reason: "the control-plane client certificate PEM contains no certificate".to_string(),
        });
    }
    let client_key =
        PrivateKeyDer::from_pem_slice(client_key_pem).map_err(|e| ChvError::InvalidArgument {
            field: "agent_transport.tls.client_key_path".to_string(),
            reason: format!("cannot parse the control-plane client private key PEM: {e}"),
        })?;

    // ring is the workspace-wide provider (root Cargo.toml; sqlx
    // `tls-rustls-ring`). The 0.23.48 deprecation only prefers a
    // post-quantum-capable provider; that migration is separate.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| ChvError::InvalidArgument {
            field: "agent_transport.tls".to_string(),
            reason: format!("cannot enable the default TLS protocol versions: {e}"),
        })?
        .with_root_certificates(roots)
        .with_client_auth_cert(client_certs, client_key)
        .map_err(|e| ChvError::InvalidArgument {
            field: "agent_transport.tls.client_key_path".to_string(),
            reason: format!(
                "the control-plane client key does not match \
             agent_transport.tls.client_cert_path: {e}"
            ),
        })?;
    config.alpn_protocols = vec![b"h2".to_vec()];
    Ok(config)
}

/// Serial of the leaf the peer presented, canonicalized exactly like the
/// certificate issued to and recorded for CHV node identities.
///
/// A TCP peer without a certificate, without a parseable leaf, or without a
/// serial fails closed: CHV-issued node-server identities always carry one, so
/// a missing value cannot be an acceptable agent.
/// The node-server leaf the agent presented, after the ADR-029 I3 checks.
struct PresentedNodeServer {
    serial: String,
}

/// Parse the presented node-server leaf and enforce `CN == expected_node_id`.
///
/// Chain and SAN verification already ran inside the rustls handshake
/// (`server_name` is pinned to the node id). This is the independent subject
/// enforcement ADR-029 I3 requires: a node-CA-signed `serverAuth` certificate
/// carrying the dialled node's DNS SAN but a different subject CN must be
/// refused, and the refusal must be distinguishable from a denylist refusal.
/// An absent or unparseable CN fails closed for the same reason.
fn presented_leaf_identity(
    peer_certs: Option<&[CertificateDer<'_>]>,
    expected_node_id: &str,
) -> Result<PresentedNodeServer, ChvError> {
    use x509_parser::prelude::*;

    let leaf = peer_certs
        .and_then(|certs| certs.first())
        .ok_or_else(|| ChvError::Internal {
            reason: "the agent completed a TLS handshake without a node-server certificate; \
                     refusing the channel (ADR-029 §3)"
                .to_string(),
        })?;
    let (_, cert) = X509Certificate::from_der(leaf.as_ref()).map_err(|e| ChvError::Internal {
        reason: format!("the agent's presented node-server certificate is not valid X.509: {e}"),
    })?;

    match crate::peer_identity::common_name_from_cert(&cert) {
        Some(common_name) if common_name == expected_node_id => {}
        other => {
            return Err(node_identity_cn_mismatch(
                expected_node_id,
                other.as_deref(),
            ))
        }
    }

    let serial =
        crate::peer_identity::serial_from_cert(&cert).ok_or_else(|| ChvError::Internal {
            reason: "the agent's presented node-server certificate carries no serial; CHV-issued \
                 identities always do, so this peer cannot be checked against the denylist \
                 (ADR-029 §3)"
                .to_string(),
        })?;
    Ok(PresentedNodeServer { serial })
}

/// Refusal for a presented node-server leaf whose subject CN is not the
/// expected node id.
///
/// Deliberately a different error class from [`node_identity_revoked`]: a CN
/// mismatch is an identity substitution refusal (`NODE_IDENTITY_MISMATCH`,
/// unauthenticated), not a denylist hit. Telemetry and tests can therefore
/// attribute the refusal to the subject check rather than to SAN or
/// revocation.
fn node_identity_cn_mismatch(expected_node_id: &str, presented: Option<&str>) -> ChvError {
    let described = presented
        .map(|cn| format!("CN {cn:?}"))
        .unwrap_or_else(|| "no subject CN".to_string());
    ChvError::Unauthorized {
        reason: format!(
            "NODE_IDENTITY_MISMATCH: the certificate presented while dialling node \
             {expected_node_id} has {described}, which is not the expected node id; refusing the \
             channel (ADR-029 §3, I3)"
        ),
    }
}

/// Refuse a presented node-server serial that is on the certificate denylist.
///
/// A store error fails closed: an unreadable denylist must not silently
/// authorise a channel. The refusal text uses the same
/// `NODE_IDENTITY_REVOKED:` operator class as the pre-dial dispatch check.
async fn ensure_serial_not_revoked(
    revocation: &CertificateRevocationRepository,
    serial: &str,
) -> Result<(), ChvError> {
    match revocation.get(serial).await {
        Ok(None) => Ok(()),
        Ok(Some(revocation)) => Err(node_identity_revoked(&revocation.node_id)),
        // Never bypass an unreadable denylist: treat it as a refusal to trust
        // the peer rather than as "not revoked".
        Err(e) => Err(ChvError::Internal {
            reason: format!(
                "cannot read the certificate denylist while verifying the presented \
                 node-server serial; refusing the channel: {e}"
            ),
        }),
    }
}

/// Refusal for a presented node-server leaf whose serial is denylisted.
///
/// Shared with the client pool's reuse check so both the connect-time and
/// every-pooled-reuse refusal carry the same `NODE_IDENTITY_REVOKED:` operator
/// class as the pre-dial dispatch refusal (ADR-029 §3).
pub(crate) fn node_identity_revoked(node_id: &str) -> ChvError {
    ChvError::AccessDenied {
        resource: "node".to_string(),
        reason: format!(
            "NODE_IDENTITY_REVOKED: the node-server certificate presented by node {node_id} is \
             denylisted; re-enrollment with a fresh bootstrap token is required (ADR-029 §3)"
        ),
    }
}

/// Map an agent `ConsoleService` status to a typed error. Console refusals
/// carry their stable `CONSOLE_*` code in refusal metadata; preserve it so
/// the BFF can surface the exact typed code without matching message text.
pub(crate) fn map_console_status(status: tonic::Status) -> ChvError {
    if let Some(code) = status
        .metadata()
        .get(REFUSAL_CODE_METADATA_KEY)
        .and_then(|value| value.to_str().ok())
    {
        if !code.is_empty() {
            return ChvError::Precondition {
                code: code.to_string(),
                reason: status.message().to_string(),
            };
        }
    }
    match status.code() {
        tonic::Code::Unimplemented => ChvError::Unimplemented {
            reason: format!("agent console RPC failed: {status}"),
        },
        tonic::Code::InvalidArgument => ChvError::InvalidArgument {
            field: "agent console RPC".to_string(),
            reason: status.message().to_string(),
        },
        tonic::Code::Unauthenticated => ChvError::Unauthorized {
            reason: status.message().to_string(),
        },
        tonic::Code::PermissionDenied => ChvError::AccessDenied {
            resource: "console".to_string(),
            reason: status.message().to_string(),
        },
        tonic::Code::ResourceExhausted => ChvError::ResourceExhausted {
            reason: status.message().to_string(),
        },
        tonic::Code::NotFound => ChvError::NotFound {
            resource: "console".to_string(),
            id: status.message().to_string(),
        },
        tonic::Code::Unavailable | tonic::Code::DeadlineExceeded => ChvError::BackendUnavailable {
            backend: "agent".to_string(),
            reason: status.message().to_string(),
        },
        _ => ChvError::Internal {
            reason: format!("agent console RPC failed: {status}"),
        },
    }
}

fn map_stream_status(status: tonic::Status) -> ChvError {
    if let Some(code) = status
        .metadata()
        .get(REFUSAL_CODE_METADATA_KEY)
        .and_then(|value| value.to_str().ok())
    {
        if !code.is_empty() {
            return ChvError::Precondition {
                code: code.to_string(),
                reason: format!("agent image RPC failed: {status}"),
            };
        }
    }
    match status.code() {
        tonic::Code::Unimplemented => ChvError::Unimplemented {
            reason: format!("agent image RPC failed: {status}"),
        },
        tonic::Code::InvalidArgument => ChvError::InvalidArgument {
            field: "agent image RPC".to_string(),
            reason: status.to_string(),
        },
        tonic::Code::Unavailable | tonic::Code::DeadlineExceeded => ChvError::BackendUnavailable {
            backend: "agent".to_string(),
            reason: status.to_string(),
        },
        _ => ChvError::Internal {
            reason: format!("agent image RPC failed: {status}"),
        },
    }
}

/// #1208: decode the agent's in-band ResultMeta for image upload/delete.
/// Preserves the stable contract code (FEATURE_UNAVAILABLE for old nodes,
/// coded upload/delete refusals) as a typed error.
fn check_image_result_meta(
    result: Option<&proto::ResultMeta>,
    operation: &str,
) -> Result<(), ChvError> {
    let result = result.ok_or_else(|| ChvError::InvalidArgument {
        field: format!("{operation} result"),
        reason: "agent returned no ResultMeta".to_string(),
    })?;
    if result.status.eq_ignore_ascii_case("ok")
        || result.status.eq_ignore_ascii_case("0")
        || result.status.is_empty()
    {
        return Ok(());
    }
    let code = if result.error_code.trim().is_empty() {
        "FAILED_PRECONDITION"
    } else {
        result.error_code.trim()
    };
    let reason = if result.human_summary.trim().is_empty() {
        format!("agent {operation} failed ({code})")
    } else {
        result.human_summary.clone()
    };
    match code {
        "FEATURE_UNAVAILABLE" | "UNIMPLEMENTED" => Err(ChvError::Unimplemented { reason }),
        "OUTCOME_UNKNOWN" => Err(ChvError::OutcomeUnknown {
            operation: format!("agent {operation}"),
            reason,
        }),
        "INVALID_ARGUMENT" => Err(ChvError::InvalidArgument {
            field: format!("agent {operation}"),
            reason,
        }),
        "RESOURCE_EXHAUSTED" => Err(ChvError::ResourceExhausted { reason }),
        "ALREADY_EXISTS" => Err(ChvError::AlreadyExists {
            resource: format!("agent {operation}"),
            id: result.human_summary.clone(),
        }),
        "NOT_FOUND" => Err(ChvError::NotFound {
            resource: format!("agent {operation}"),
            id: result.human_summary.clone(),
        }),
        "CONFLICT" => Err(ChvError::Conflict {
            resource: format!("agent {operation}"),
            id: result.human_summary.clone(),
        }),
        custom => Err(ChvError::Precondition {
            code: custom.to_string(),
            reason,
        }),
    }
}

fn with_operation_id_metadata<T>(
    req: T,
    operation_id: &str,
    auth: &DispatchAuth,
) -> tonic::Request<T> {
    with_legacy_copy_metadata(req, operation_id, auth, false)
}

/// Build the common dispatch metadata and, for a supervised legacy-copy
/// dispatch (#959), the replay opt-in marker.
///
/// The marker is deliberately a parameter rather than unconditional: the
/// administrative 30 s copy wrappers must keep the pre-#959 wire shape so an
/// old control plane/agent pair never sees the restore fence.
fn with_legacy_copy_metadata<T>(
    req: T,
    operation_id: &str,
    auth: &DispatchAuth,
    legacy_copy_replay: bool,
) -> tonic::Request<T> {
    let mut grpc_req = tonic::Request::new(req);
    if let Ok(val) = tonic::metadata::MetadataValue::try_from(operation_id) {
        grpc_req
            .metadata_mut()
            .insert(chv_common::OPERATION_ID_METADATA_KEY, val);
    }
    auth.apply(grpc_req.metadata_mut());
    if legacy_copy_replay {
        if let Ok(val) = tonic::metadata::MetadataValue::try_from("1") {
            grpc_req
                .metadata_mut()
                .insert(chv_common::LEGACY_COPY_REPLAY_METADATA_KEY, val);
        }
    }
    grpc_req
}

fn now_unix_ms() -> i64 {
    chv_common::now_unix_ms()
}

/// The top-level `image_type` a legacy volume spec JSON carries for a
/// known non-`nfs` declaration.
///
/// - an `nfs` volume already carries its format inside the export block, so
///   it stays absent at the top level;
/// - a known `raw` or `qcow2` row emits its normalized declaration so stord,
///   the Core attachment projection, and Cloud Hypervisor use the effective
///   format explicitly (in particular raw local disks must not fall back to
///   Cloud Hypervisor autodetection, which disables sector-0 writes);
/// - an absent/unknown declaration emits NO key, never guessing a type, so
///   legacy callers retain the absent-field payload shape.
///
/// The agent normalises a value it does receive; this producer never guesses
/// at an unrecognised row value.
pub(crate) fn declared_spec_image_type<'a>(
    storage_class: Option<&str>,
    image_type: Option<&'a str>,
) -> Option<&'a str> {
    if storage_class == Some("nfs") {
        return None;
    }
    match image_type {
        Some(value) if value.eq_ignore_ascii_case("raw") => Some("raw"),
        Some(value) if value.eq_ignore_ascii_case("qcow2") => Some("qcow2"),
        _ => None,
    }
}

/// Build the `AttachVolume` RPC's `volume_spec_json` payload (#379 PR 2,
/// the A8/A9 shared producer; NULL-class bytes corrected in PR 3; the
/// #533 standalone locator key added on top).
///
/// The agent's attach handler (A4) parses `backend_class` and `locator`
/// out of this JSON, defaulting both. PR 2 populated ONLY
/// `{"backend_class": …}` and only when the volume carries a class:
///
/// - **NULL class → empty bytes** — byte-exact with the pre-#379
///   dispatch (every existing volume), so the NULL = local contract
///   holds end-to-end and the string `"local"` is never materialized
///   into the payload (the agent's B5 default resolves it instead).
/// - **class present → `{"backend_class": "<class>"}`** — no `locator`
///   key, so A4's default locator applies; the class-dependent dm-path
///   locator convention is DP5, deliberately scoped to PR 3.
///
/// **PR 3 correction (disclosed, design §2.1):** the NULL-class leg now
/// emits `{}` instead of empty bytes. PR 2 disclosed that the empty
/// payload does not parse at the agent's A4 seam (serde_json `from_slice`
/// on empty bytes is an EOF error — the design doc's "the parser always
/// takes the defaults" was inaccurate at the letter), and chose to
/// preserve the pre-existing behavior rather than change it inside the
/// carry PR. With LVM-class attach dispatch now real (DP5), a NULL-class
/// attach must actually reach the open, so the payload is the empty JSON
/// object: still no `backend_class` key, still no `"local"` string
/// materialized — the agent's B5 default resolves it, and A4's explicit
/// `locator` key remains absent.
///
/// **#533 (the #513 design's DP2 locator guard, §8):** a STANDALONE
/// volume (`volume_kind = 'data'` — the #513 DP8 stamp, the same
/// discriminator the #522 delete's kind gate rides) now carries the
/// CARRIER's relative `{volume_id}.img` locator, because the A4
/// parser's non-LVM default is the bare volume id — an option-less
/// create-on-open at `runtime_dir/{volume_id}` that mints a SECOND
/// default-size file and permanently orphans the file the #513 create
/// carrier minted (and that the #522 delete's DP4 destroy targets
/// exactly, by design). LVM is the one class that keeps NO locator
/// key: the agent's LVM default already shapes the carrier's
/// `/dev/mapper/{vg}-{vid}` dm-path token, and an explicit `.img`
/// locator would be the wrong shape for that open. Every embedded
/// volume (NULL kind — all pre-#513 lineage, boot disks, imports,
/// templates) keeps the pre-#533 bytes byte-exactly: no locator key,
/// the A4 bare-id default, the vm-nested A1 path untouched.
///
/// **E07/E09 (`nfs` attach carrier):** an `nfs`-class volume carries the
/// same `nfs` object the create carrier sends (`mount_path`, `fsid`,
/// `image_type`, `migratable`), resolved by the caller from the same
/// fresh NFS-facts resolver the create/delete arms use, plus the create
/// path's O_DIRECT intent (`direct: true` for a migratable volume).
/// Non-`nfs` calls pass `None` and stay byte-identical to the pre-E07
/// payload.
#[cfg(test)]
pub(crate) fn volume_attach_spec_json(
    volume_id: &str,
    storage_class: Option<&str>,
    volume_kind: Option<&str>,
    image_type: Option<&str>,
    nfs: Option<&NfsSpec>,
) -> Vec<u8> {
    volume_attach_spec_json_with_qos(volume_id, storage_class, volume_kind, image_type, nfs, None)
}

/// #1258: attach carrier with optional per-volume disk QoS. QoS is emitted
/// only when configured so unconfigured attaches stay byte-identical to the
/// pre-#1258 payload.
pub(crate) fn volume_attach_spec_json_with_qos(
    volume_id: &str,
    storage_class: Option<&str>,
    volume_kind: Option<&str>,
    image_type: Option<&str>,
    nfs: Option<&NfsSpec>,
    qos: Option<&chv_hypervisor_api::DiskQos>,
) -> Vec<u8> {
    let standalone = volume_kind == Some("data");
    let mut payload = serde_json::Map::new();
    if let Some(class) = storage_class {
        payload.insert("backend_class".to_string(), serde_json::json!(class));
    }
    if standalone && storage_class != Some("lvm") {
        payload.insert(
            "locator".to_string(),
            serde_json::json!(format!("{}.img", volume_id)),
        );
    }
    if let Some(declared) = declared_spec_image_type(storage_class, image_type) {
        payload.insert("image_type".to_string(), serde_json::json!(declared));
    }
    if let Some(qos) = chv_hypervisor_api::DiskQos::normalize_option(qos.copied()) {
        if let Ok(value) = serde_json::to_value(qos) {
            payload.insert("qos".to_string(), value);
        }
    }
    if let Some(nfs) = nfs {
        // Infallible for this field set; a serialization failure would
        // only drop the block, which the agent then refuses (fail closed).
        if let Ok(value) = serde_json::to_value(nfs) {
            payload.insert("nfs".to_string(), value);
        }
        // B2: mirror the create carrier's O_DIRECT intent. A migratable
        // `nfs` volume is created with `direct=true`; without the same key
        // on the attach carrier the Core definition would carry
        // `direct: None` and the runtime would reopen it buffered, so the
        // attach-then-migrate flow would be refused by the buffered-I/O
        // preflight. Emitted only for the `nfs` class and only when true:
        // a non-migratable volume stays byte-identical to the pre-fix
        // payload.
        if storage_class == Some("nfs") && nfs.migratable {
            payload.insert("direct".to_string(), serde_json::json!(true));
        }
    }
    // Infallible for these string-valued keys; an empty fallback would
    // merely mean the agent's default path.
    serde_json::to_vec(&serde_json::Value::Object(payload)).unwrap_or_default()
}

/// The export identity a standalone `nfs`-class create dispatch carries.
/// Serializes as the agent's `nfs` block (`mount_path`, `fsid`,
/// `image_type`, `migratable`); the agent derives the locator itself.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct NfsSpec {
    pub mount_path: String,
    pub fsid: String,
    pub image_type: String,
    pub migratable: bool,
}

/// Build the `CreateVolume` RPC's `volume_spec_json` payload (#513 PR 1,
/// DP2/DP3 — the dispatch-carrier producer; the agent half of the pin is
/// `create_volume_parses_the_cp_spec_json_shape` in chv-agent-core).
///
/// The agent's create handler parses `size_bytes` and `backend_class`
/// out of this JSON. The keys are the whole contract:
///
/// - **`size_bytes` is always present** — the load-bearing #513
///   finding: the local backend's create-on-open only provisions on a
///   sized open, and an LVM open of an absent LV without a size is
///   rejected, so a create that dispatches without a size mints a
///   volume the attach path can never materialize (journal-only is not
///   viable; design §2.4).
/// - **NULL class → no `backend_class` key** — the same never-materialize-
///   `"local"` discipline as [`volume_attach_spec_json`] (the #511
///   wire-key seam: the CP-side store name is `storage_class`, the
///   agent-bound key is `backend_class`); the agent's absent-field
///   default resolves local.
/// - **`nfs` → an extra `nfs` block** — E07.2b carries the operator-
///   validated export identity so the agent can derive
///   `{mount_path}/{volume_id}.img` and its locator options. Every other
///   class omits the key and stays byte-identical to the pre-E07 payload.
#[cfg(test)]
pub(crate) fn volume_create_spec_json(
    size_bytes: u64,
    storage_class: Option<&str>,
    image_type: Option<&str>,
    nfs: Option<&NfsSpec>,
) -> Vec<u8> {
    volume_create_spec_json_with_migratable(size_bytes, storage_class, image_type, nfs, None)
}

/// Row 1: Core-managed local create carries the durable `migratable` fact so
/// the Core journal/adapter/runtime validate the same metadata the row holds.
/// Legacy dispatch passes `None`, keeping its wire bytes unchanged.
#[cfg(test)]
pub(crate) fn volume_create_spec_json_with_migratable(
    size_bytes: u64,
    storage_class: Option<&str>,
    image_type: Option<&str>,
    nfs: Option<&NfsSpec>,
    migratable: Option<bool>,
) -> Vec<u8> {
    volume_create_spec_json_with_migratable_and_qos(
        size_bytes,
        storage_class,
        image_type,
        nfs,
        migratable,
        None,
    )
}

/// #1258: create carrier with optional per-volume disk QoS. Emitted only
/// when configured so unconfigured creates keep the historical bytes.
pub(crate) fn volume_create_spec_json_with_migratable_and_qos(
    size_bytes: u64,
    storage_class: Option<&str>,
    image_type: Option<&str>,
    nfs: Option<&NfsSpec>,
    migratable: Option<bool>,
    qos: Option<&chv_hypervisor_api::DiskQos>,
) -> Vec<u8> {
    let mut payload = serde_json::Map::new();
    if let Some(qos) = chv_hypervisor_api::DiskQos::normalize_option(qos.copied()) {
        if let Ok(value) = serde_json::to_value(qos) {
            payload.insert("qos".to_string(), value);
        }
    }
    if let Some(class) = storage_class {
        payload.insert("backend_class".to_string(), serde_json::json!(class));
    }
    if let Some(declared) = declared_spec_image_type(storage_class, image_type) {
        payload.insert("image_type".to_string(), serde_json::json!(declared));
    }
    if let Some(nfs) = nfs {
        // Infallible for this field set; a serialization failure would
        // only drop the block, which the agent then refuses (fail closed).
        if let Ok(value) = serde_json::to_value(nfs) {
            payload.insert("nfs".to_string(), value);
        }
    }
    if let Some(migratable) = migratable {
        payload.insert("migratable".to_string(), serde_json::json!(migratable));
    }
    payload.insert("size_bytes".to_string(), serde_json::json!(size_bytes));
    // Infallible for these value types; an empty fallback would merely
    // mean the agent's default path.
    serde_json::to_vec(&serde_json::Value::Object(payload)).unwrap_or_default()
}

/// Build the `DeleteVolume` RPC's `volume_spec_json` payload (E07.2c —
/// the destroy half of the create carrier's export identity).
///
/// A delete has no `VolumeMutationSpec`, and `backend_class` alone cannot
/// shape a safe absolute `nfs` locator, so the CP carries the same `nfs`
/// block the create producer embeds. `None` is EMPTY bytes (not `{}`), so
/// a non-`nfs` delete stays on-the-wire identical to the pre-E07 shape and
/// the agent's empty-means-no-block rule is the single discriminator. A
/// serialization failure also yields empty bytes: the agent's `nfs`
/// delete then refuses the missing identity rather than guessing a path.
/// Row 16: build the `ResizeVolume` carrier's `volume_spec_json` from the
/// durable row facts (`image_type`/`migratable`). Empty bytes when neither is
/// supplied, preserving the legacy wire request; Core-managed dispatch always
/// supplies both facts so the agent/runtime revalidates the same qualification
/// the CP checked.
pub(crate) fn volume_resize_spec_json(
    image_type: Option<&str>,
    migratable: Option<bool>,
) -> Vec<u8> {
    if image_type.is_none() && migratable.is_none() {
        return Vec::new();
    }
    let mut payload = serde_json::Map::new();
    if let Some(declared) = image_type {
        payload.insert("image_type".to_string(), serde_json::json!(declared));
    }
    if let Some(migratable) = migratable {
        payload.insert("migratable".to_string(), serde_json::json!(migratable));
    }
    serde_json::to_vec(&serde_json::Value::Object(payload)).unwrap_or_default()
}

pub(crate) fn volume_delete_spec_json(nfs: Option<&NfsSpec>) -> Vec<u8> {
    let Some(nfs) = nfs else {
        return Vec::new();
    };
    // Infallible for this field set; the empty fallback fails closed.
    serde_json::to_vec(&serde_json::json!({ "nfs": nfs })).unwrap_or_default()
}

fn now_iso() -> String {
    // RFC 3339-ish format using current unix millis as a simple timestamp string.
    // Sufficient for fragment updated_at; agent does not parse this field.
    let ms = now_unix_ms();
    format!("{ms}")
}

#[cfg(test)]
mod tests {
    use super::{
        ensure_serial_not_revoked, volume_attach_spec_json, volume_attach_spec_json_with_qos,
        volume_create_spec_json, volume_create_spec_json_with_migratable,
        volume_create_spec_json_with_migratable_and_qos, volume_delete_spec_json, with_deadline,
        with_operation_id_metadata, with_timeout, DispatchAuth, NfsSpec, NodeClient,
        ADMINISTRATIVE_RPC_TIMEOUT, LIFECYCLE_BOOT_RPC_TIMEOUT,
    };
    use chv_controlplane_store::{
        test_util::TestDb, CertificateRevocationRepository, NodeRepository, NodeUpsertInput,
    };
    use chv_controlplane_types::domain::NodeId;
    use chv_errors::{
        ChvError, CORE_OPERATION_ID_METADATA_KEY, CORE_OPERATION_PENDING_MARKER,
        REFUSAL_CODE_METADATA_KEY, REFUSAL_REASON_METADATA_KEY, STALE_GENERATION_REFUSAL,
    };
    use rustls::pki_types::pem::PemObject;
    use std::sync::Arc;
    use std::time::Duration;

    /// #959 PR 1: the administrative dispatch bound is still exactly the
    /// historical 30 s, and every pre-existing caller reaches it through the
    /// same `with_timeout` shim. A 31 s RPC is cancelled at 30 s; the copy
    /// wrappers delegate here with the same constant.
    #[tokio::test(start_paused = true)]
    async fn administrative_rpcs_still_use_30s() {
        assert_eq!(ADMINISTRATIVE_RPC_TIMEOUT, Duration::from_secs(30));

        let err = with_timeout(
            async {
                tokio::time::sleep(Duration::from_secs(31)).await;
                Ok::<_, tonic::Status>(tonic::Response::new(7u8))
            },
            "agent",
            "start_vm",
        )
        .await
        .expect_err("31 s of work must exceed the 30 s administrative bound");
        match err {
            ChvError::BackendUnavailable { backend, reason } => {
                assert_eq!(backend, "agent");
                assert!(
                    reason.contains("start_vm timed out after 30s"),
                    "the administrative reason text must still name 30s: {reason}"
                );
            }
            other => panic!("expected a timeout, got {other:?}"),
        }
    }

    /// #1064: the legacy agent awaits the whole boot-liveness gate inside
    /// start/reboot, so their dispatch deadline must cover the maximum
    /// configured window plus ordinary administrative headroom.
    #[test]
    fn lifecycle_boot_rpc_timeout_covers_the_maximum_liveness_window() {
        assert!(
            LIFECYCLE_BOOT_RPC_TIMEOUT
                >= Duration::from_secs(chv_config::MAX_BOOT_LIVENESS_TIMEOUT_SECS)
                    + ADMINISTRATIVE_RPC_TIMEOUT
        );
    }

    /// #959 PR 1: the copy seams accept a deadline past the administrative
    /// 30 s. A 45 s `snapshot_volume` response under a 2-minute deadline is a
    /// success, proving the send phase can outlive the fixed bound.
    #[tokio::test(start_paused = true)]
    async fn copy_rpc_accepts_a_deadline_past_30s() {
        use control_plane_node_api::control_plane_node_api as proto;

        let response = with_deadline(
            async {
                tokio::time::sleep(Duration::from_secs(45)).await;
                Ok::<_, tonic::Status>(tonic::Response::new(proto::AckResponse {
                    result: Some(proto::ResultMeta {
                        operation_id: "op-959".to_string(),
                        status: chv_common::ACK_STATUS_OK.to_string(),
                        node_observed_generation: "1".to_string(),
                        error_code: String::new(),
                        human_summary: "copy complete".to_string(),
                        receiver_url: String::new(),
                    }),
                }))
            },
            "agent",
            "snapshot_volume",
            Duration::from_secs(120),
        )
        .await
        .expect("a 2-minute copy deadline must survive a 45 s mock delay");
        assert_eq!(
            response.result.expect("ack meta").status,
            chv_common::ACK_STATUS_OK
        );
    }

    /// Round-1 review of #959 PR 1: the three copy wrappers must forward the
    /// caller's deadline. The mock agent delays every copy past the
    /// administrative 30 s bound but inside the supplied 2-minute deadline, so
    /// a wrapper that dropped `deadline` (falling back to the 30 s shim) would
    /// time out here.
    #[tokio::test(start_paused = true)]
    async fn legacy_copy_wrappers_forward_their_deadline_past_30s() {
        use control_plane_node_api::control_plane_node_api as proto;
        use tonic::transport::Server;

        const COPY_DELAY: Duration = Duration::from_secs(45);
        const COPY_DEADLINE: Duration = Duration::from_secs(120);

        fn copy_ack(meta: Option<proto::RequestMeta>) -> proto::AckResponse {
            proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: meta.map(|meta| meta.operation_id).unwrap_or_default(),
                    status: chv_common::ACK_STATUS_OK.to_string(),
                    node_observed_generation: "1".to_string(),
                    error_code: String::new(),
                    human_summary: "copy complete".to_string(),
                    receiver_url: String::new(),
                }),
            }
        }

        // A full-trait impl is macro-generated so `#[tonic::async_trait]` runs
        // on the expanded methods (an inner `macro_rules!` invocation is not
        // rewritten by the attribute). Only the three copy verbs answer; every
        // other RPC fails closed as unimplemented.
        macro_rules! slow_copy_agent_impl {
            ($($stub:ident($request:ty)),* $(,)?) => {
                #[tonic::async_trait]
                impl proto::lifecycle_service_server::LifecycleService for SlowCopyAgent {
                    async fn snapshot_volume(
                        &self,
                        request: tonic::Request<proto::SnapshotVolumeRequest>,
                    ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                        tokio::time::sleep(COPY_DELAY).await;
                        Ok(tonic::Response::new(copy_ack(request.into_inner().meta)))
                    }

                    async fn restore_volume(
                        &self,
                        request: tonic::Request<proto::RestoreVolumeRequest>,
                    ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                        tokio::time::sleep(COPY_DELAY).await;
                        Ok(tonic::Response::new(copy_ack(request.into_inner().meta)))
                    }

                    async fn clone_volume(
                        &self,
                        request: tonic::Request<proto::CloneVolumeRequest>,
                    ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                        tokio::time::sleep(COPY_DELAY).await;
                        Ok(tonic::Response::new(copy_ack(request.into_inner().meta)))
                    }

                    async fn ping_vmm(
                        &self,
                        _request: tonic::Request<proto::PingVmmRequest>,
                    ) -> Result<tonic::Response<proto::PingVmmResponse>, tonic::Status> {
                        Err(tonic::Status::unimplemented("not exercised by this test"))
                    }

                    async fn get_operation_status(
                        &self,
                        _request: tonic::Request<proto::GetOperationStatusRequest>,
                    ) -> Result<tonic::Response<proto::GetOperationStatusResponse>, tonic::Status>
                    {
                        Err(tonic::Status::unimplemented("not exercised by this test"))
                    }

                    async fn observe_vm_core_state(
                        &self,
                        _request: tonic::Request<proto::ObserveVmCoreStateRequest>,
                    ) -> Result<tonic::Response<proto::ObserveVmCoreStateResponse>, tonic::Status>
                    {
                        Err(tonic::Status::unimplemented("not exercised by this test"))
                    }

                    async fn probe_volume_artifact(
                        &self,
                        _request: tonic::Request<proto::ProbeVolumeArtifactRequest>,
                    ) -> Result<tonic::Response<proto::ProbeVolumeArtifactResponse>, tonic::Status>
                    {
                        Err(tonic::Status::unimplemented("not exercised by this test"))
                    }

                    async fn stat_volume_snapshot(
                        &self,
                        _request: tonic::Request<proto::StatVolumeSnapshotRequest>,
                    ) -> Result<tonic::Response<proto::StatVolumeSnapshotResponse>, tonic::Status>
                    {
                        Err(tonic::Status::unimplemented("not exercised by this test"))
                    }

                    async fn get_volume_migration_status(
                        &self,
                        _request: tonic::Request<proto::GetVolumeMigrationStatusRequest>,
                    ) -> Result<
                        tonic::Response<proto::VolumeMigrationStatusResponse>,
                        tonic::Status,
                    > {
                        Err(tonic::Status::unimplemented("not exercised by this test"))
                    }

                    async fn commit_volume_migration(
                        &self,
                        _request: tonic::Request<proto::CommitVolumeMigrationRequest>,
                    ) -> Result<
                        tonic::Response<proto::CommitVolumeMigrationResponse>,
                        tonic::Status,
                    > {
                        Err(tonic::Status::unimplemented("not exercised by this test"))
                    }

                    $(
                        async fn $stub(
                            &self,
                            _request: tonic::Request<$request>,
                        ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                            Err(tonic::Status::unimplemented("not exercised by this test"))
                        }
                    )*
                }
            };
        }

        struct SlowCopyAgent;

        slow_copy_agent_impl!(
            create_vm(proto::CreateVmRequest),
            create_volume(proto::CreateVolumeRequest),
            delete_volume(proto::DeleteVolumeRequest),
            apply_network_policy(proto::ApplyNetworkPolicyRequest),
            start_vm(proto::StartVmRequest),
            stop_vm(proto::StopVmRequest),
            reboot_vm(proto::RebootVmRequest),
            delete_vm(proto::DeleteVmRequest),
            resize_vm(proto::ResizeVmRequest),
            pause_vm(proto::PauseVmRequest),
            resume_vm(proto::ResumeVmRequest),
            power_button_vm(proto::PowerButtonVmRequest),
            inject_nmi_vm(proto::InjectNmiVmRequest),
            attach_volume(proto::AttachVolumeRequest),
            detach_volume(proto::DetachVolumeRequest),
            resize_volume(proto::ResizeVolumeRequest),
            delete_volume_snapshot(proto::DeleteVolumeSnapshotRequest),
            add_disk(proto::AddDiskRequest),
            remove_device(proto::RemoveDeviceRequest),
            add_net(proto::AddNetRequest),
            attach_network(proto::AttachNetworkRequest),
            detach_network(proto::DetachNetworkRequest),
            replace_network_attachment(proto::ReplaceNetworkAttachmentRequest),
            attach_iso_media(proto::AttachIsoMediaRequest),
            detach_iso_media(proto::DetachIsoMediaRequest),
            update_boot_order(proto::UpdateBootOrderRequest),
            resize_disk(proto::ResizeDiskRequest),
            snapshot_vm(proto::SnapshotVmRequest),
            restore_snapshot(proto::RestoreSnapshotRequest),
            coredump_vm(proto::CoredumpVmRequest),
            pause_node_scheduling(proto::PauseNodeSchedulingRequest),
            resume_node_scheduling(proto::ResumeNodeSchedulingRequest),
            drain_node(proto::DrainNodeRequest),
            enter_maintenance(proto::EnterMaintenanceRequest),
            exit_maintenance(proto::ExitMaintenanceRequest),
            remove_node(proto::RemoveNodeRequest),
            start_network(proto::StartNetworkRequest),
            stop_network(proto::StopNetworkRequest),
            restart_network(proto::RestartNetworkRequest),
            migrate_vm(proto::MigrateVmRequest),
            update_overlay(proto::UpdateOverlayRequest),
            send_gratuitous_arp(proto::SendGratuitousArpRequest),
            resolve_inspect_required_operation(proto::ResolveInspectRequiredOperationRequest),
            migrate_volume(proto::MigrateVolumeRequest),
            cancel_volume_migration(proto::CancelVolumeMigrationRequest),
            close_volume_migration(proto::CloseVolumeMigrationRequest),
            destroy_volume_migration(proto::DestroyVolumeMigrationRequest),
        );

        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("agent.sock");
        let listener = tokio::net::UnixListener::bind(&socket).expect("bind agent uds");
        tokio::spawn(async move {
            let _ = Server::builder()
                .add_service(
                    proto::lifecycle_service_server::LifecycleServiceServer::new(SlowCopyAgent),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(listener))
                .await;
        });

        let mut client = NodeClient::connect(&socket)
            .await
            .expect("connect to mock agent");

        let ack = client
            .snapshot_volume_with_deadline(
                "node-1",
                "vol-1",
                "7",
                "snap-1",
                "op-snap",
                None,
                COPY_DEADLINE,
            )
            .await
            .expect("snapshot_volume_with_deadline must honour its 2-minute deadline");
        assert_eq!(
            ack.result.expect("snapshot ack").operation_id,
            "op-snap",
            "the mock's snapshot ack must come back"
        );

        let ack = client
            .restore_volume_with_deadline(
                "node-1",
                "vol-1",
                "8",
                "snap-1",
                "op-restore",
                None,
                COPY_DEADLINE,
            )
            .await
            .expect("restore_volume_with_deadline must honour its 2-minute deadline");
        assert_eq!(
            ack.result.expect("restore ack").operation_id,
            "op-restore",
            "the mock's restore ack must come back"
        );

        let ack = client
            .clone_volume_with_deadline(
                "node-1",
                "vol-source",
                "vol-target",
                "9",
                "op-clone",
                None,
                COPY_DEADLINE,
            )
            .await
            .expect("clone_volume_with_deadline must honour its 2-minute deadline");
        assert_eq!(
            ack.result.expect("clone ack").operation_id,
            "op-clone",
            "the mock's clone ack must come back"
        );
    }

    /// #662: every dispatch request carries both the operation id and the
    /// control-plane agent token, so no RPC can be sent unauthenticated once
    /// the pool is configured.
    #[test]
    fn dispatch_metadata_carries_operation_id_and_agent_token() {
        let token: Option<Arc<str>> = Some(Arc::from("agent-token-0123456789abcdef"));
        let auth = DispatchAuth::legacy(token.as_deref());
        let request = with_operation_id_metadata((), "op-42", &auth);
        let metadata = request.metadata();
        assert_eq!(
            metadata
                .get(chv_common::OPERATION_ID_METADATA_KEY)
                .expect("operation id")
                .to_str()
                .unwrap(),
            "op-42"
        );
        assert_eq!(
            metadata
                .get(chv_common::NODE_AUTH_METADATA_KEY)
                .expect("agent token")
                .to_str()
                .unwrap(),
            "agent-token-0123456789abcdef"
        );
    }

    /// Token-less clients (health probes / tests) must not emit an empty
    /// credential header: absence is a clean `Unauthenticated`, whereas an
    /// empty value would look like a malformed credential.
    #[test]
    fn dispatch_metadata_omits_absent_token() {
        let request = with_operation_id_metadata((), "op-42", &DispatchAuth::default());
        assert!(request
            .metadata()
            .get(chv_common::NODE_AUTH_METADATA_KEY)
            .is_none());
    }

    #[test]
    fn dispatch_metadata_carries_per_node_credential_binding_without_requiring_legacy_token() {
        let credential = chv_common::NodeAgentCredential {
            credential_id: "chv-cred-node-a".into(),
            secret: "0123456789abcdef0123456789abcdef".into(),
            node_id: "node-a".into(),
            audience: chv_common::node_agent_audience("node-a"),
            epoch: 4,
        };
        let request = with_operation_id_metadata(
            (),
            "op-43",
            &DispatchAuth::node_credential(credential.clone(), None),
        );
        let metadata = request.metadata();
        assert_eq!(
            metadata
                .get(chv_common::NODE_CREDENTIAL_ID_METADATA_KEY)
                .unwrap()
                .to_str()
                .unwrap(),
            credential.credential_id
        );
        assert_eq!(
            metadata
                .get(chv_common::NODE_CREDENTIAL_SECRET_METADATA_KEY)
                .unwrap()
                .to_str()
                .unwrap(),
            credential.secret
        );
        assert_eq!(
            metadata
                .get(chv_common::NODE_CREDENTIAL_NODE_METADATA_KEY)
                .unwrap()
                .to_str()
                .unwrap(),
            "node-a"
        );
        assert_eq!(
            metadata
                .get(chv_common::NODE_CREDENTIAL_AUDIENCE_METADATA_KEY)
                .unwrap()
                .to_str()
                .unwrap(),
            "chv:agent:node-a"
        );
        assert_eq!(
            metadata
                .get(chv_common::NODE_CREDENTIAL_EPOCH_METADATA_KEY)
                .unwrap()
                .to_str()
                .unwrap(),
            "4"
        );
        assert!(
            metadata.get(chv_common::NODE_AUTH_METADATA_KEY).is_none(),
            "multi-host/new path must not carry the legacy shared token"
        );

        // Single-host old-agent compatibility may additionally carry the
        // legacy token; the per-node credential remains present.
        let compat = with_operation_id_metadata(
            (),
            "op-44",
            &DispatchAuth::node_credential(credential, Some("legacy-shared-token")),
        );
        assert_eq!(
            compat
                .metadata()
                .get(chv_common::NODE_AUTH_METADATA_KEY)
                .unwrap()
                .to_str()
                .unwrap(),
            "legacy-shared-token"
        );
    }

    /// #801: a generation-fence refusal arrives as `FAILED_PRECONDITION`
    /// with the machine-readable marker, so it stays typed on the way to
    /// the orchestrator. Every *unmarked* `FAILED_PRECONDITION` — several
    /// of which are explicitly retryable, e.g. "create is still in
    /// flight" — keeps the historical `Internal` flattening and the
    /// ordinary retry arm.
    #[tokio::test]
    async fn with_timeout_types_only_the_marked_stale_generation_refusal() {
        let mut marked = tonic::Status::failed_precondition(
            "stale generation for vm vm-1: offered 100 is below journaled 101",
        );
        marked.metadata_mut().insert(
            REFUSAL_REASON_METADATA_KEY,
            STALE_GENERATION_REFUSAL.parse().expect("static ASCII"),
        );
        let err = with_timeout(
            async move { Err::<tonic::Response<()>, _>(marked) },
            "agent",
            "stop_vm",
        )
        .await
        .expect_err("the refusal must propagate");
        assert!(
            matches!(
                &err,
                ChvError::StaleGenerationRefused { reason }
                    if reason.contains("offered 100 is below journaled 101")
            ),
            "a marked fence refusal must be typed, got {err:?}"
        );

        let unmarked = tonic::Status::failed_precondition(
            "create for this VM is incomplete (in flight or inspect-required); retry after it resolves",
        );
        let err = with_timeout(
            async move { Err::<tonic::Response<()>, _>(unmarked) },
            "agent",
            "create_vm",
        )
        .await
        .expect_err("the refusal must propagate");
        assert!(
            matches!(
                &err,
                ChvError::Internal { reason } if reason.contains("incomplete")
            ),
            "an unmarked retryable precondition must keep the historical flattening, got {err:?}"
        );
    }

    /// #951: a still-pending Core topology operation arrives as
    /// `FAILED_PRECONDITION` **with** the pending marker and the Core
    /// operation id in dedicated metadata. It must stay a typed retryable
    /// `CoreOperationPending`, not flatten to `Internal`. An unmarked
    /// `FAILED_PRECONDITION` keeps the historical `Internal` mapping (it may
    /// be an explicitly retryable "create still in flight" precondition).
    #[tokio::test]
    async fn with_timeout_types_the_marked_core_operation_pending_status() {
        let mut marked = tonic::Status::failed_precondition(
            "core operation core-op-951 is still pending after 20s",
        );
        marked.metadata_mut().insert(
            REFUSAL_REASON_METADATA_KEY,
            CORE_OPERATION_PENDING_MARKER.parse().expect("static ASCII"),
        );
        marked.metadata_mut().insert(
            CORE_OPERATION_ID_METADATA_KEY,
            "core-op-951".parse().expect("static ASCII"),
        );
        let err = with_timeout(
            async move { Err::<tonic::Response<()>, _>(marked) },
            "agent",
            "attach_volume",
        )
        .await
        .expect_err("the pending class must propagate");
        assert!(
            matches!(
                &err,
                ChvError::CoreOperationPending { operation_id, .. }
                    if operation_id == "core-op-951"
            ),
            "a marked pending operation must stay typed, got {err:?}"
        );

        let unmarked = tonic::Status::failed_precondition(
            "create for this VM is incomplete (in flight or inspect-required); retry after it resolves",
        );
        let err = with_timeout(
            async move { Err::<tonic::Response<()>, _>(unmarked) },
            "agent",
            "create_vm",
        )
        .await
        .expect_err("the refusal must propagate");
        assert!(
            matches!(
                &err,
                ChvError::Internal { reason } if reason.contains("incomplete")
            ),
            "an unmarked retryable precondition must keep the historical flattening, got {err:?}"
        );
    }

    /// E08: a contract refusal relayed from an agent (e.g.
    /// `VOLUME_MIGRATION_CHECKSUM_MISMATCH`) arrives as
    /// `FAILED_PRECONDITION` tagged with `chv-refusal-code`. The CP must
    /// recover the typed code so the operation terminalises instead of
    /// retrying a deterministic refusal as a generic `Internal`.
    #[tokio::test]
    async fn with_timeout_recovers_the_relayed_contract_refusal_code() {
        let mut marked = tonic::Status::failed_precondition(
            "VOLUME_MIGRATION_CHECKSUM_MISMATCH: source and destination differ",
        );
        marked.metadata_mut().insert(
            REFUSAL_CODE_METADATA_KEY,
            "VOLUME_MIGRATION_CHECKSUM_MISMATCH"
                .parse()
                .expect("static ASCII"),
        );
        let err = with_timeout(
            async move { Err::<tonic::Response<()>, _>(marked) },
            "agent",
            "commit_volume_migration",
        )
        .await
        .expect_err("the refusal must propagate");
        assert!(
            matches!(
                &err,
                ChvError::Precondition { code, .. }
                    if code == "VOLUME_MIGRATION_CHECKSUM_MISMATCH"
            ),
            "a marked contract refusal must keep its code, got {err:?}"
        );
    }
    /// Wave 8 L2 / #1203 review: a typed agent `ALREADY_EXISTS` refusal keeps
    /// its own typed class instead of flattening into an ambiguous `Internal`
    /// or a generic `Conflict`. ResizeVolume terminalises it through its
    /// explicit refusal classification, while non-resize Core-managed
    /// operations retain their historical Core-journal observation path.
    /// Unrelated unmarked preconditions keep their historical flattening.
    #[tokio::test]
    async fn with_timeout_preserves_already_exists_as_typed_already_exists() {
        let conflict = tonic::Status::already_exists(
            "RESIZE_OPERATION_CONFLICT: volume already has a resize operation in flight",
        );
        let err = with_timeout(
            async move { Err::<tonic::Response<()>, _>(conflict) },
            "agent",
            "resize_volume",
        )
        .await
        .expect_err("the refusal must propagate");
        assert!(
            matches!(
                &err,
                ChvError::AlreadyExists { resource, id }
                    if resource == "resize_volume" && id.contains("RESIZE_OPERATION_CONFLICT")
            ),
            "a typed AlreadyExists refusal must stay AlreadyExists, got {err:?}"
        );
    }

    /// The reaper parks a cancel that the agent rejects as `InvalidArgument`
    /// instead of retrying it forever. That branch is only reachable if
    /// `with_timeout` preserves the tonic code through the real client stack.
    #[tokio::test]
    async fn cancel_migration_preserves_invalid_argument_refusal() {
        use control_plane_node_api::control_plane_node_api as proto;
        use tonic::transport::Server;

        struct InvalidCancel;

        #[tonic::async_trait]
        impl proto::migration_control_service_server::MigrationControlService for InvalidCancel {
            async fn cancel_migration(
                &self,
                _request: tonic::Request<proto::CancelMigrationRequest>,
            ) -> Result<tonic::Response<proto::CancelMigrationResponse>, tonic::Status>
            {
                Err(tonic::Status::invalid_argument(
                    "this node is not the migration target",
                ))
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("agent.sock");
        let listener = tokio::net::UnixListener::bind(&socket).expect("bind agent uds");
        tokio::spawn(async move {
            let _ = Server::builder()
                .add_service(
                    proto::migration_control_service_server::MigrationControlServiceServer::new(
                        InvalidCancel,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(listener))
                .await;
        });

        let mut client = super::NodeClient::connect(&socket)
            .await
            .expect("connect to mock agent");
        let err = client
            .cancel_migration("node-1", "op-1", "mig-1")
            .await
            .expect_err("invalid argument must surface as an error");
        assert!(
            matches!(err, chv_errors::ChvError::InvalidArgument { .. }),
            "a permanent refusal must not flatten to Internal: {err:?}"
        );
    }

    #[tokio::test]
    async fn cancel_migration_core_keeps_placement_fence_and_stamps_migration_generation() {
        use control_plane_node_api::control_plane_node_api as proto;
        use std::sync::{Arc, Mutex};
        use tonic::transport::Server;

        #[derive(Clone)]
        struct CaptureCancel {
            captured: Arc<Mutex<Option<proto::CancelMigrationRequest>>>,
        }

        #[tonic::async_trait]
        impl proto::migration_control_service_server::MigrationControlService for CaptureCancel {
            async fn cancel_migration(
                &self,
                request: tonic::Request<proto::CancelMigrationRequest>,
            ) -> Result<tonic::Response<proto::CancelMigrationResponse>, tonic::Status>
            {
                *self.captured.lock().unwrap() = Some(request.into_inner());
                Ok(tonic::Response::new(proto::CancelMigrationResponse {
                    cancelled: false,
                    outcome: "not_tracked".to_string(),
                }))
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("agent.sock");
        let listener = tokio::net::UnixListener::bind(&socket).expect("bind agent uds");
        let captured = Arc::new(Mutex::new(None));
        let service = CaptureCancel {
            captured: captured.clone(),
        };
        tokio::spawn(async move {
            let _ = Server::builder()
                .add_service(
                    proto::migration_control_service_server::MigrationControlServiceServer::new(
                        service,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(listener))
                .await;
        });

        let mut client = super::NodeClient::connect(&socket)
            .await
            .expect("connect to mock agent");
        let response = client
            .cancel_migration_core(
                "node-1",
                "op-1",
                "mig-1",
                "vm-1",
                proto::MigrationRole::Source,
                7,
                9000,
                8,
                11,
            )
            .await
            .expect("Core cancel RPC succeeds");
        assert!(!response.cancelled);
        assert_eq!(response.outcome, "not_tracked");
        let request = captured
            .lock()
            .unwrap()
            .clone()
            .expect("agent captured cancel request");
        assert_eq!(
            request
                .meta
                .as_ref()
                .map(|meta| meta.desired_state_version.as_str()),
            Some("9000"),
            "lifecycle metadata carries the migration global generation"
        );
        assert_eq!(request.expected_placement_generation, 7);
        assert_eq!(request.handoff_epoch, 8);
        assert_eq!(request.expected_vm_version, 11);

        for (placement, migration) in [(0, 9000), (7, 0)] {
            let err = client
                .cancel_migration_core(
                    "node-1",
                    "op-1",
                    "mig-1",
                    "vm-1",
                    proto::MigrationRole::Source,
                    placement,
                    migration,
                    8,
                    11,
                )
                .await
                .expect_err("missing/non-positive generation must fail closed");
            assert!(matches!(err, chv_errors::ChvError::InvalidArgument { .. }));
        }
        let last = captured.lock().unwrap().clone().expect("prior request");
        assert_eq!(
            last.meta
                .as_ref()
                .map(|meta| meta.desired_state_version.as_str()),
            Some("9000"),
            "invalid requests must fail before reaching the agent"
        );
    }

    /// #513 PR 1 (DP2/DP3, the dispatch-carrier producer): the create
    /// spec_json is `{"size_bytes": N}` — and ONLY that key — for a
    /// NULL-class volume (the never-materialize-`"local"` discipline
    /// the attach producer set in #379 PR 3), and adds exactly the
    /// `backend_class` key for a class-carrying one (the #511 wire-key
    /// seam). The size key is unconditional: the agent's open cannot
    /// provision without it (design §2.4, the load-bearing finding).
    /// The agent half of the contract pair is
    /// `create_volume_parses_the_cp_spec_json_shape` (chv-agent-core).
    #[test]
    fn volume_create_spec_json_carries_size_and_only_the_class_key() {
        assert_eq!(
            volume_create_spec_json(1073741824, None, None, None),
            br#"{"size_bytes":1073741824}"#.to_vec(),
            "a NULL-class create carries exactly the size key — no backend_class, no materialized \"local\""
        );
        assert_eq!(
            volume_create_spec_json(1073741824, Some("lvm"), None, None),
            br#"{"backend_class":"lvm","size_bytes":1073741824}"#.to_vec(),
            "a class-carrying create adds exactly the backend_class key"
        );
        let nfs = NfsSpec {
            mount_path: "/mnt/chv-shared".into(),
            fsid: "00000000000000ab".into(),
            image_type: "raw".into(),
            migratable: true,
        };
        assert_eq!(
            volume_create_spec_json(1073741824, Some("nfs"), None, Some(&nfs)),
            br#"{"backend_class":"nfs","nfs":{"fsid":"00000000000000ab","image_type":"raw","migratable":true,"mount_path":"/mnt/chv-shared"},"size_bytes":1073741824}"#.to_vec(),
            "an nfs create carries the export identity and its format"
        );
        // The attach producer's embedded legs are unchanged beside the
        // new one (re-pinned here so the #533 change cannot drift them).
        assert_eq!(
            volume_attach_spec_json("vol-x", None, None, None, None),
            b"{}".to_vec()
        );
        assert_eq!(
            volume_attach_spec_json("vol-x", Some("lvm"), None, None, None),
            br#"{"backend_class":"lvm"}"#.to_vec()
        );
    }

    /// #1258: configured disk QoS rides both create and attach carriers
    /// exactly once; absent/empty QoS keeps the historical carrier bytes.
    #[test]
    fn disk_qos_rides_create_and_attach_carriers_only_when_configured() {
        let qos = chv_hypervisor_api::DiskQos {
            max_bytes_per_sec: Some(1_048_576),
            max_iops: Some(500),
            max_bytes_burst: Some(2_097_152),
            max_iops_burst: None,
        };
        let expected_qos = serde_json::json!({
            "max_bytes_per_sec": 1_048_576,
            "max_iops": 500,
            "max_bytes_burst": 2_097_152
        });

        let create = volume_create_spec_json_with_migratable_and_qos(
            1073741824,
            Some("local"),
            Some("raw"),
            None,
            Some(true),
            Some(&qos),
        );
        let create: serde_json::Value = serde_json::from_slice(&create).unwrap();
        assert_eq!(create["qos"], expected_qos);

        let attach = volume_attach_spec_json_with_qos(
            "vol-qos",
            Some("local"),
            Some("data"),
            Some("raw"),
            None,
            Some(&qos),
        );
        let attach: serde_json::Value = serde_json::from_slice(&attach).unwrap();
        assert_eq!(attach["qos"], expected_qos);

        let empty = chv_hypervisor_api::DiskQos::default();
        let create_none = volume_create_spec_json_with_migratable_and_qos(
            1073741824,
            Some("local"),
            Some("raw"),
            None,
            Some(true),
            Some(&empty),
        );
        assert_eq!(
            create_none,
            volume_create_spec_json_with_migratable(
                1073741824,
                Some("local"),
                Some("raw"),
                None,
                Some(true)
            ),
            "all-absent QoS must preserve byte-identical create carrier"
        );
        let attach_none = volume_attach_spec_json_with_qos(
            "vol-qos",
            Some("local"),
            Some("data"),
            Some("raw"),
            None,
            Some(&empty),
        );
        assert_eq!(
            attach_none,
            volume_attach_spec_json("vol-qos", Some("local"), Some("data"), Some("raw"), None),
            "all-absent QoS must preserve byte-identical attach carrier"
        );
    }

    /// Row 1: Core-managed local create materializes the durable class and
    /// `migratable` fact in the wire spec plus the explicit effective format
    /// for a known declaration; an undeclared/NULL/unknown shape still omits
    /// `image_type` and keeps the historical bytes.
    #[test]
    fn core_managed_create_spec_carries_local_class_and_migratable_fact() {
        assert_eq!(
            volume_create_spec_json_with_migratable(
                1073741824,
                Some("local"),
                Some("raw"),
                None,
                Some(true),
            ),
            br#"{"backend_class":"local","image_type":"raw","migratable":true,"size_bytes":1073741824}"#.to_vec()
        );
        assert_eq!(
            volume_create_spec_json_with_migratable(
                1073741824,
                Some("local"),
                Some("raw"),
                None,
                Some(false),
            ),
            br#"{"backend_class":"local","image_type":"raw","migratable":false,"size_bytes":1073741824}"#.to_vec()
        );
        assert_eq!(
            volume_create_spec_json(1073741824, Some("local"), None, None),
            br#"{"backend_class":"local","size_bytes":1073741824}"#.to_vec(),
            "an undeclared format must not materialize an image_type key"
        );
    }

    /// #984 / Wave 8 L2: the top-level `image_type` is emitted for a
    /// non-`nfs` row with a known `raw`/`qcow2` declaration so local disks
    /// (including raw) never fall back to Cloud Hypervisor path autodetect.
    /// An `nfs` row carries its format inside the export block only, and an
    /// absent/unknown declaration emits no key at all.
    #[test]
    fn volume_spec_json_carries_known_non_nfs_declared_image_type() {
        assert_eq!(
            volume_create_spec_json(1073741824, Some("local"), Some("raw"), None),
            br#"{"backend_class":"local","image_type":"raw","size_bytes":1073741824}"#.to_vec(),
            "a known raw row carries the explicit effective type"
        );
        assert_eq!(
            volume_create_spec_json(1073741824, Some("local"), Some("RAW"), None),
            br#"{"backend_class":"local","image_type":"raw","size_bytes":1073741824}"#.to_vec(),
            "a known raw declaration is normalized case-insensitively"
        );
        assert_eq!(
            volume_create_spec_json(1073741824, Some("local"), Some("qcow2"), None),
            br#"{"backend_class":"local","image_type":"qcow2","size_bytes":1073741824}"#.to_vec(),
            "a non-nfs qcow2 create carries the declared type"
        );
        assert_eq!(
            volume_create_spec_json(1073741824, None, Some("qcow2"), None),
            br#"{"image_type":"qcow2","size_bytes":1073741824}"#.to_vec(),
            "a NULL-class qcow2 create carries the declared type without materializing \"local\""
        );
        assert_eq!(
            volume_create_spec_json(1073741824, Some("local"), Some("unknown"), None),
            br#"{"backend_class":"local","size_bytes":1073741824}"#.to_vec(),
            "an unknown declaration must not invent an image_type"
        );
        assert_eq!(
            volume_create_spec_json(1073741824, Some("local"), None, None),
            br#"{"backend_class":"local","size_bytes":1073741824}"#.to_vec(),
            "an absent declaration must preserve the absent-field payload"
        );

        let nfs = NfsSpec {
            mount_path: "/mnt/chv-shared".into(),
            fsid: "00000000000000ab".into(),
            image_type: "qcow2".into(),
            migratable: false,
        };
        assert_eq!(
            volume_create_spec_json(1073741824, Some("nfs"), Some("qcow2"), Some(&nfs)),
            br#"{"backend_class":"nfs","nfs":{"fsid":"00000000000000ab","image_type":"qcow2","migratable":false,"mount_path":"/mnt/chv-shared"},"size_bytes":1073741824}"#.to_vec(),
            "an nfs row carries the format in its export block, not twice"
        );

        assert_eq!(
            volume_attach_spec_json("vol-x", Some("local"), None, Some("raw"), None),
            br#"{"backend_class":"local","image_type":"raw"}"#.to_vec(),
            "a known raw attach carries the explicit effective type"
        );
        assert_eq!(
            volume_attach_spec_json("vol-x", Some("local"), None, Some("qcow2"), None),
            br#"{"backend_class":"local","image_type":"qcow2"}"#.to_vec(),
            "a non-nfs qcow2 attach carries the declared type"
        );
        assert_eq!(
            volume_attach_spec_json("vol-x", Some("local"), None, Some("unknown"), None),
            br#"{"backend_class":"local"}"#.to_vec(),
            "an unknown attach declaration must not invent an image_type"
        );
    }

    /// E07.2c: the delete carrier's spec_json is EMPTY for a non-`nfs`
    /// delete (byte-identical to the pre-E07 request) and exactly the
    /// create payload's `nfs` block for an `nfs` one. The agent's
    /// empty-means-no-block rule is the single discriminator.
    #[test]
    fn volume_delete_spec_json_is_empty_or_the_nfs_block() {
        assert_eq!(
            volume_delete_spec_json(None),
            Vec::<u8>::new(),
            "a local/lvm delete must carry empty spec bytes"
        );
        let nfs = NfsSpec {
            mount_path: "/mnt/chv-shared".into(),
            fsid: "00000000000000ab".into(),
            image_type: "raw".into(),
            migratable: true,
        };
        assert_eq!(
            volume_delete_spec_json(Some(&nfs)),
            br#"{"nfs":{"fsid":"00000000000000ab","image_type":"raw","migratable":true,"mount_path":"/mnt/chv-shared"}}"#.to_vec(),
            "an nfs delete carries the exact export identity block"
        );
    }

    /// #533 (the #513 design's DP2 locator guard): the attach producer
    /// shapes a STANDALONE volume's (`volume_kind = 'data'`, the #513
    /// DP8 stamp / the #522 delete gate's discriminator) open locator
    /// as the create carrier's relative `{volume_id}.img` — the A4
    /// parser's bare-id default would create-on-open a second
    /// default-size file at `runtime_dir/{volume_id}` and orphan the
    /// carrier-minted one. LVM keeps no locator key (the agent's LVM
    /// default already shapes the carrier's dm-path token); embedded
    /// volumes (NULL kind) keep the pre-#533 bytes byte-exactly.
    #[test]
    fn volume_attach_spec_json_shapes_the_standalone_carrier_locator() {
        // Standalone + NULL class (the #513 route's own row shape):
        // exactly the locator key — no backend_class, no "local".
        assert_eq!(
            volume_attach_spec_json("vol-std", None, Some("data"), None, None),
            br#"{"locator":"vol-std.img"}"#.to_vec(),
            "a standalone NULL-class attach carries exactly the carrier locator key"
        );
        // Standalone + LVM: no locator key — the agent's LVM default
        // shapes the carrier's dm-path token itself.
        assert_eq!(
            volume_attach_spec_json("vol-std", Some("lvm"), Some("data"), None, None),
            br#"{"backend_class":"lvm"}"#.to_vec(),
            "a standalone LVM attach keeps the class-only shape (the agent's LVM default is the carrier locator)"
        );
        // Standalone + a non-LVM class: the class key AND the locator.
        assert_eq!(
            volume_attach_spec_json("vol-std", Some("ceph"), Some("data"), None, None),
            br#"{"backend_class":"ceph","locator":"vol-std.img"}"#.to_vec(),
            "a standalone class-carrying attach adds the carrier locator beside the class"
        );
        // Embedded (NULL kind): byte-exact pre-#533 legs — the A4
        // bare-id default applies, the A1 vm-nested path is untouched.
        assert_eq!(
            volume_attach_spec_json("vol-emb", None, None, None, None),
            b"{}".to_vec(),
            "an embedded NULL-class attach stays the empty object"
        );
        assert_eq!(
            volume_attach_spec_json("vol-emb", Some("lvm"), None, None, None),
            br#"{"backend_class":"lvm"}"#.to_vec(),
            "an embedded LVM attach stays the class-only shape"
        );
        // A non-'data' kind value (none exists in production today) is
        // NOT standalone: only the DP8 stamp discriminates.
        assert_eq!(
            volume_attach_spec_json("vol-disk", None, Some("disk"), None, None),
            b"{}".to_vec(),
            "a non-'data' kind keeps the embedded shape (the DP8 stamp is the discriminator)"
        );
    }

    // -----------------------------------------------------------------------
    // ADR-029 §1/§3: TCP dispatch mTLS (E01.4)
    // -----------------------------------------------------------------------

    struct TcpTestCa {
        params: rcgen::CertificateParams,
        key: rcgen::KeyPair,
        cert_der: rustls::pki_types::CertificateDer<'static>,
        cert_pem: String,
    }

    impl TcpTestCa {
        fn new(common_name: &str) -> Self {
            let key = rcgen::KeyPair::generate().expect("CA keypair");
            let mut params = rcgen::CertificateParams::default();
            params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
            params.key_usages = vec![
                rcgen::KeyUsagePurpose::KeyCertSign,
                rcgen::KeyUsagePurpose::CrlSign,
                rcgen::KeyUsagePurpose::DigitalSignature,
            ];
            params.distinguished_name = rcgen::DistinguishedName::new();
            params
                .distinguished_name
                .push(rcgen::DnType::CommonName, common_name);
            let cert = params.self_signed(&key).expect("CA certificate");
            let cert_der = rustls::pki_types::CertificateDer::from(cert.der().to_vec());
            let cert_pem = cert.pem();
            Self {
                params,
                key,
                cert_der,
                cert_pem,
            }
        }

        fn issue(&self, common_name: &str, server: bool) -> (String, String) {
            self.issue_with_identity(Some(common_name), server.then_some(common_name), server)
        }

        /// Issue a server leaf whose subject CN and DNS SAN can differ.
        ///
        /// ADR-029 I3/I10 need the case the ordinary negative test cannot
        /// reach: a certificate that satisfies SAN pinning for the dialled
        /// node while naming a different subject.
        fn issue_with_identity(
            &self,
            common_name: Option<&str>,
            dns_san: Option<&str>,
            server: bool,
        ) -> (String, String) {
            use rcgen::string::Ia5String;

            let key = rcgen::KeyPair::generate().expect("leaf keypair");
            let mut params = rcgen::CertificateParams::default();
            params.distinguished_name = rcgen::DistinguishedName::new();
            if let Some(common_name) = common_name {
                params
                    .distinguished_name
                    .push(rcgen::DnType::CommonName, common_name);
            }
            params.is_ca = rcgen::IsCa::NoCa;
            params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
            params.extended_key_usages = vec![if server {
                rcgen::ExtendedKeyUsagePurpose::ServerAuth
            } else {
                rcgen::ExtendedKeyUsagePurpose::ClientAuth
            }];
            if let Some(dns_san) = dns_san {
                // ADR-029 §3: the first DNS SAN is exactly the node id, which
                // is also the TLS server name the control plane pins.
                params.subject_alt_names.push(rcgen::SanType::DnsName(
                    Ia5String::try_from(dns_san).expect("DNS SAN"),
                ));
            }
            let issuer = rcgen::Issuer::from_params(&self.params, &self.key);
            let cert = params.signed_by(&key, &issuer).expect("leaf certificate");
            (cert.pem(), key.serialize_pem())
        }
    }

    struct TcpTestPki {
        node_ca: TcpTestCa,
        client_ca: TcpTestCa,
        server_cert: String,
        server_key: String,
    }

    impl TcpTestPki {
        fn new() -> Self {
            static INSTALL: std::sync::Once = std::sync::Once::new();
            INSTALL.call_once(|| {
                #[allow(deprecated)]
                let _ = rustls::crypto::ring::default_provider().install_default();
            });
            let node_ca = TcpTestCa::new("agent-node-ca");
            let client_ca = TcpTestCa::new("control-plane-client-ca");
            let (server_cert, server_key) = node_ca.issue("node-1", true);
            Self {
                node_ca,
                client_ca,
                server_cert,
                server_key,
            }
        }

        fn client_identity(&self) -> (String, String) {
            self.client_ca.issue("chv-controlplane-client", false)
        }

        fn server_config(&self, server_cert: &str, server_key: &str) -> rustls::ServerConfig {
            #[allow(deprecated)]
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let mut roots = rustls::RootCertStore::empty();
            roots
                .add(self.client_ca.cert_der.clone())
                .expect("trust the client CA");
            // No `allow_unauthenticated()`: a dispatch client MUST present a
            // certificate, exactly like the agent listener (ADR-029 §3).
            let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
                Arc::new(roots),
                provider.clone(),
            )
            .build()
            .expect("client verifier");
            let certs = rustls::pki_types::CertificateDer::pem_slice_iter(server_cert.as_bytes())
                .collect::<Result<Vec<_>, _>>()
                .expect("server cert PEM");
            let key = rustls::pki_types::PrivateKeyDer::from_pem_slice(server_key.as_bytes())
                .expect("server key PEM");
            let mut config = rustls::ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("protocol versions")
                .with_client_cert_verifier(verifier)
                .with_single_cert(certs, key)
                .expect("server TLS config");
            config.alpn_protocols.push(b"h2".to_vec());
            config
        }
    }

    /// A TLS acceptor is enough to prove the dial: `Endpoint::connect`
    /// performs the handshake eagerly, so certificate and client-identity
    /// failures surface before any gRPC method is called.
    async fn spawn_tls_acceptor(pki: &TcpTestPki) -> (u16, tokio::task::JoinHandle<()>) {
        spawn_tls_acceptor_with(pki, &pki.server_cert, &pki.server_key).await
    }

    async fn spawn_tls_acceptor_with(
        pki: &TcpTestPki,
        server_cert: &str,
        server_key: &str,
    ) -> (u16, tokio::task::JoinHandle<()>) {
        use tokio::io::AsyncReadExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral TCP port");
        let port = listener.local_addr().expect("listener addr").port();
        let acceptor =
            tokio_rustls::TlsAcceptor::from(Arc::new(pki.server_config(server_cert, server_key)));
        let handle = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(mut tls) = acceptor.accept(stream).await {
                        // Keep the transport open for the client's lifetime.
                        let mut buf = [0u8; 64];
                        while matches!(tls.read(&mut buf).await, Ok(n) if n > 0) {}
                    }
                });
            }
        });
        (port, handle)
    }

    fn write_pem(dir: &std::path::Path, name: &str, contents: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, contents).expect("write PEM file");
        path
    }

    async fn test_revocation_repository() -> (TestDb, CertificateRevocationRepository) {
        let db = TestDb::new().await;
        let repo = CertificateRevocationRepository::new(db.pool.clone());
        (db, repo)
    }

    /// HIGH review finding: the presented node-server leaf is denylist-checked,
    /// not pinned to `server_certificate_serial`. A node that rotated several
    /// times therefore still has older server leaves that authenticate until
    /// expiry unless the default compromise revocation covers the issuance
    /// history. Prove the old leaf is accepted before and refused after.
    #[tokio::test]
    async fn superseded_server_leaf_is_accepted_before_default_revocation_and_denied_after() {
        let db = TestDb::new().await;
        let node_repo = NodeRepository::new(db.pool.clone());
        let revocation = CertificateRevocationRepository::new(db.pool.clone());
        let node_id = NodeId::new("node-rotated-server").unwrap();
        node_repo
            .upsert_node(&NodeUpsertInput {
                node_id: node_id.clone(),
                hostname: "host".into(),
                display_name: "node-rotated-server".into(),
                certificate_serial: Some("old-client".into()),
                server_certificate_serial: Some("old-server".into()),
                agent_version: None,
                control_plane_version: None,
                agent_transport: None,
                agent_grpc_address: None,
                agent_grpc_port: None,
                agent_advertise_addr: None,
                enrolled_unix_ms: 1_000,
                last_seen_unix_ms: 1_000,
            })
            .await
            .unwrap();
        for (expected, new_client, new_server) in [
            ("old-client", "gen2-client", "gen2-server"),
            ("gen2-client", "gen3-client", "gen3-server"),
        ] {
            assert!(node_repo
                .rotate_certificate_serials(&node_id, expected, new_client, Some(new_server), None)
                .await
                .unwrap());
        }
        let stored = node_repo.get_certificate_serials(&node_id).await.unwrap();
        assert_eq!(
            stored.server_certificate_serial.as_deref(),
            Some("gen3-server")
        );
        assert_ne!(
            stored.server_certificate_serial.as_deref(),
            Some("old-server")
        );
        assert_ne!(
            stored.previous_server_certificate_serial.as_deref(),
            Some("old-server")
        );

        ensure_serial_not_revoked(&revocation, "old-server")
            .await
            .expect("an older, never-denylisted server leaf is accepted before containment");

        revocation
            .revoke_node_identities(
                node_id.as_str(),
                "host compromise",
                Some("admin"),
                None,
                None,
            )
            .await
            .expect("default containment");

        let err = ensure_serial_not_revoked(&revocation, "old-server")
            .await
            .expect_err("the same superseded server leaf must be denied after containment");
        assert!(
            matches!(err, ChvError::AccessDenied { .. }),
            "expected the NODE_IDENTITY_REVOKED refusal class, got {err:?}"
        );
        assert!(err.to_string().contains("NODE_IDENTITY_REVOKED:"), "{err}");
    }

    #[tokio::test]
    async fn tcp_dispatch_pins_the_node_identity_and_presents_the_client_cert() {
        let pki = TcpTestPki::new();
        let (port, server) = spawn_tls_acceptor(&pki).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (client_cert_pem, client_key_pem) = pki.client_identity();
        let client_cert = write_pem(dir.path(), "client.crt", &client_cert_pem);
        let client_key = write_pem(dir.path(), "client.key", &client_key_pem);
        let ca_cert = write_pem(dir.path(), "node-ca.crt", &pki.node_ca.cert_pem);
        let (_db, revocation) = test_revocation_repository().await;

        let client = NodeClient::connect_tcp(
            "127.0.0.1",
            port,
            "node-1",
            &client_cert,
            &client_key,
            &ca_cert,
            &revocation,
            Arc::new(super::CircuitBreaker::new()),
            Some("agent-token-0123456789abcdef"),
        )
        .await
        .expect("mTLS dial with the node CA and the CP client identity");
        assert!(
            client.presented_server_serial().is_some(),
            "the pool needs the presented serial to re-check the denylist on reuse"
        );
        drop(client);
        server.abort();
    }

    /// ADR-029 I3/I10 and qualification gate 3: the certificate carries the
    /// dialled node's DNS SAN (so ordinary webpki SAN verification succeeds)
    /// but a different subject CN. The refusal must come from the CN check,
    /// not from SAN verification or the denylist.
    #[tokio::test]
    async fn tcp_dispatch_refuses_a_server_san_match_with_the_wrong_cn() {
        let pki = TcpTestPki::new();
        let (server_cert, server_key) = pki.node_ca.issue_with_identity(
            Some("node-a"),
            Some("node-1"), // SAN is the dialled node; CN names another node
            true,
        );
        let (port, server) = spawn_tls_acceptor_with(&pki, &server_cert, &server_key).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (client_cert_pem, client_key_pem) = pki.client_identity();
        let client_cert = write_pem(dir.path(), "client.crt", &client_cert_pem);
        let client_key = write_pem(dir.path(), "client.key", &client_key_pem);
        let ca_cert = write_pem(dir.path(), "node-ca.crt", &pki.node_ca.cert_pem);
        let (_db, revocation) = test_revocation_repository().await;

        let err = match NodeClient::connect_tcp(
            "127.0.0.1",
            port,
            "node-1", // SAN matches this; CN is node-a
            &client_cert,
            &client_key,
            &ca_cert,
            &revocation,
            Arc::new(super::CircuitBreaker::new()),
            None,
        )
        .await
        {
            Ok(_) => panic!("a SAN-only identity match must not be accepted"),
            Err(err) => err,
        };

        assert!(
            matches!(err, ChvError::Unauthorized { .. }),
            "the refusal must be the CN-mismatch class, not a TLS/denylist failure: {err:?}"
        );
        let text = err.to_string();
        assert!(text.contains("NODE_IDENTITY_MISMATCH:"), "{text}");
        assert!(
            text.contains("node-a"),
            "the presented CN must be named: {text}"
        );
        assert!(
            !text.contains("NODE_IDENTITY_REVOKED:"),
            "a CN mismatch must not be reported as a denylist refusal: {text}"
        );
        server.abort();
    }

    /// I10: absent subject CN fails closed even when the SAN and chain are
    /// valid for the dialled node.
    #[tokio::test]
    async fn tcp_dispatch_refuses_a_server_certificate_without_a_cn() {
        let pki = TcpTestPki::new();
        let (server_cert, server_key) = pki.node_ca.issue_with_identity(None, Some("node-1"), true);
        let (port, server) = spawn_tls_acceptor_with(&pki, &server_cert, &server_key).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (client_cert_pem, client_key_pem) = pki.client_identity();
        let client_cert = write_pem(dir.path(), "client.crt", &client_cert_pem);
        let client_key = write_pem(dir.path(), "client.key", &client_key_pem);
        let ca_cert = write_pem(dir.path(), "node-ca.crt", &pki.node_ca.cert_pem);
        let (_db, revocation) = test_revocation_repository().await;

        let err = match NodeClient::connect_tcp(
            "127.0.0.1",
            port,
            "node-1",
            &client_cert,
            &client_key,
            &ca_cert,
            &revocation,
            Arc::new(super::CircuitBreaker::new()),
            None,
        )
        .await
        {
            Ok(_) => panic!("a certificate without a CN must fail closed"),
            Err(err) => err,
        };

        assert!(
            matches!(err, ChvError::Unauthorized { .. }),
            "expected the CN-mismatch class, got {err:?}"
        );
        assert!(
            err.to_string().contains("no subject CN"),
            "the refusal must name the missing CN: {err}"
        );
        server.abort();
    }

    #[tokio::test]
    async fn tcp_dispatch_refuses_the_wrong_server_name_without_a_unix_fallback() {
        let pki = TcpTestPki::new();
        let (port, server) = spawn_tls_acceptor(&pki).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (client_cert_pem, client_key_pem) = pki.client_identity();
        let client_cert = write_pem(dir.path(), "client.crt", &client_cert_pem);
        let client_key = write_pem(dir.path(), "client.key", &client_key_pem);
        let ca_cert = write_pem(dir.path(), "node-ca.crt", &pki.node_ca.cert_pem);
        let (_db, revocation) = test_revocation_repository().await;

        let err = match NodeClient::connect_tcp(
            "127.0.0.1",
            port,
            "node-2", // certificate SAN is node-1
            &client_cert,
            &client_key,
            &ca_cert,
            &revocation,
            Arc::new(super::CircuitBreaker::new()),
            None,
        )
        .await
        {
            Ok(_) => panic!("a node-1 certificate must not verify as node-2"),
            Err(err) => err,
        };
        let text = err.to_string();
        assert!(
            matches!(err, ChvError::BackendUnavailable { .. }),
            "expected a TLS dial failure, got {text}"
        );
        assert!(!text.contains("/run/chv"), "{text}");
        server.abort();
    }

    #[tokio::test]
    async fn tcp_dispatch_refuses_a_missing_client_identity_without_a_unix_fallback() {
        let pki = TcpTestPki::new();
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("absent-client.crt");
        let client_key = write_pem(dir.path(), "client.key", "not used");
        let ca_cert = write_pem(dir.path(), "node-ca.crt", &pki.node_ca.cert_pem);
        let (_db, revocation) = test_revocation_repository().await;

        let err = match NodeClient::connect_tcp(
            "127.0.0.1",
            1,
            "node-1",
            &missing,
            &client_key,
            &ca_cert,
            &revocation,
            Arc::new(super::CircuitBreaker::new()),
            None,
        )
        .await
        {
            Ok(_) => panic!("a missing client certificate must fail closed"),
            Err(err) => err,
        };
        let text = err.to_string();
        assert!(
            matches!(err, ChvError::InvalidArgument { .. }),
            "expected an identity error, got {text}"
        );
        assert!(text.contains("client_cert_path"), "{text}");
        assert!(!text.contains("/run/chv"), "{text}");
    }

    #[tokio::test]
    async fn tcp_dispatch_refuses_an_ip_literal_as_the_server_name() {
        let (_db, revocation) = test_revocation_repository().await;
        let err = match NodeClient::connect_tcp(
            "127.0.0.1",
            9443,
            "192.168.10.20",
            std::path::Path::new("/nonexistent.crt"),
            std::path::Path::new("/nonexistent.key"),
            std::path::Path::new("/nonexistent-ca.crt"),
            &revocation,
            Arc::new(super::CircuitBreaker::new()),
            None,
        )
        .await
        {
            Ok(_) => panic!("the TLS server name must be the node id, never the IP"),
            Err(err) => err,
        };
        assert!(err.to_string().contains("IP address"), "{err}");
    }

    /// #1249 review: an admitted half-open probe is a single slot. If the
    /// dispatch fails before the RPC (for example the durable
    /// dispatch-attempt write fails), `release_probe` must return the slot so
    /// the next tick can retry admission instead of wedging the node.
    #[test]
    fn half_open_probe_release_allows_retry_after_pre_send_failure() {
        let breaker = super::CircuitBreaker {
            inner: std::sync::Mutex::new(std::collections::HashMap::new()),
            failure_threshold: 1,
            failure_window: Duration::from_secs(30),
            open_duration: Duration::ZERO,
        };
        breaker.record_failure("inject_nmi_vm");
        assert!(
            breaker.check("inject_nmi_vm").is_ok(),
            "the opened circuit admits one half-open probe"
        );
        assert!(
            breaker.check("inject_nmi_vm").is_err(),
            "a second concurrent probe must be refused"
        );

        breaker.release_probe("inject_nmi_vm");
        assert!(
            breaker.check("inject_nmi_vm").is_ok(),
            "a released probe slot can be re-admitted"
        );
        assert!(
            breaker.check("inject_nmi_vm").is_err(),
            "the re-admitted probe still occupies the single slot"
        );

        let closed = super::CircuitBreaker::new();
        closed.release_probe("inject_nmi_vm");
        assert!(
            closed.check("inject_nmi_vm").is_ok(),
            "releasing on a closed breaker leaves it closed"
        );
    }

    /// #1249 re-review Medium 2: a half-open NMI probe that receives a typed
    /// application refusal (Precondition/InvalidArgument/Unimplemented) must
    /// release its single probe slot. The agent answered, so the breaker closes
    /// instead of remaining HalfOpen with `probe_in_flight` set forever.
    #[tokio::test]
    async fn half_open_probe_is_cleared_by_typed_inject_nmi_rpc_errors() {
        use control_plane_node_api::control_plane_node_api as proto;
        use tonic::transport::Server;

        struct TypedErrorNmiAgent;

        #[tonic::async_trait]
        impl proto::lifecycle_service_server::LifecycleService for TypedErrorNmiAgent {
            async fn inject_nmi_vm(
                &self,
                request: tonic::Request<proto::InjectNmiVmRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                let operation_id = request
                    .into_inner()
                    .meta
                    .map(|meta| meta.operation_id)
                    .unwrap_or_default();
                match operation_id.as_str() {
                    "nmi-refuse-precondition" => {
                        let mut status = tonic::Status::failed_precondition(
                            "INJECT_NMI_VM_NOT_RUNNING: vm must be running",
                        );
                        status.metadata_mut().insert(
                            REFUSAL_CODE_METADATA_KEY,
                            "INJECT_NMI_VM_NOT_RUNNING".parse().expect("static ASCII"),
                        );
                        Err(status)
                    }
                    "nmi-refuse-invalid-argument" => {
                        Err(tonic::Status::invalid_argument("bad vm id"))
                    }
                    "nmi-refuse-unimplemented" => Err(tonic::Status::unimplemented(
                        "NMI unsupported by this agent",
                    )),
                    other => Err(tonic::Status::unimplemented(format!(
                        "unexpected test operation {other}"
                    ))),
                }
            }

            async fn ping_vmm(
                &self,
                _request: tonic::Request<proto::PingVmmRequest>,
            ) -> Result<tonic::Response<proto::PingVmmResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn get_operation_status(
                &self,
                _request: tonic::Request<proto::GetOperationStatusRequest>,
            ) -> Result<tonic::Response<proto::GetOperationStatusResponse>, tonic::Status>
            {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn observe_vm_core_state(
                &self,
                _request: tonic::Request<proto::ObserveVmCoreStateRequest>,
            ) -> Result<tonic::Response<proto::ObserveVmCoreStateResponse>, tonic::Status>
            {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn probe_volume_artifact(
                &self,
                _request: tonic::Request<proto::ProbeVolumeArtifactRequest>,
            ) -> Result<tonic::Response<proto::ProbeVolumeArtifactResponse>, tonic::Status>
            {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn stat_volume_snapshot(
                &self,
                _request: tonic::Request<proto::StatVolumeSnapshotRequest>,
            ) -> Result<tonic::Response<proto::StatVolumeSnapshotResponse>, tonic::Status>
            {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn get_volume_migration_status(
                &self,
                _request: tonic::Request<proto::GetVolumeMigrationStatusRequest>,
            ) -> Result<tonic::Response<proto::VolumeMigrationStatusResponse>, tonic::Status>
            {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn commit_volume_migration(
                &self,
                _request: tonic::Request<proto::CommitVolumeMigrationRequest>,
            ) -> Result<tonic::Response<proto::CommitVolumeMigrationResponse>, tonic::Status>
            {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn create_vm(
                &self,
                _request: tonic::Request<proto::CreateVmRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn create_volume(
                &self,
                _request: tonic::Request<proto::CreateVolumeRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn delete_volume(
                &self,
                _request: tonic::Request<proto::DeleteVolumeRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn apply_network_policy(
                &self,
                _request: tonic::Request<proto::ApplyNetworkPolicyRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn start_vm(
                &self,
                _request: tonic::Request<proto::StartVmRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn stop_vm(
                &self,
                _request: tonic::Request<proto::StopVmRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn reboot_vm(
                &self,
                _request: tonic::Request<proto::RebootVmRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn delete_vm(
                &self,
                _request: tonic::Request<proto::DeleteVmRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn resize_vm(
                &self,
                _request: tonic::Request<proto::ResizeVmRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn pause_vm(
                &self,
                _request: tonic::Request<proto::PauseVmRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn resume_vm(
                &self,
                _request: tonic::Request<proto::ResumeVmRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn power_button_vm(
                &self,
                _request: tonic::Request<proto::PowerButtonVmRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn attach_volume(
                &self,
                _request: tonic::Request<proto::AttachVolumeRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn detach_volume(
                &self,
                _request: tonic::Request<proto::DetachVolumeRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn resize_volume(
                &self,
                _request: tonic::Request<proto::ResizeVolumeRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn delete_volume_snapshot(
                &self,
                _request: tonic::Request<proto::DeleteVolumeSnapshotRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn add_disk(
                &self,
                _request: tonic::Request<proto::AddDiskRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn remove_device(
                &self,
                _request: tonic::Request<proto::RemoveDeviceRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn add_net(
                &self,
                _request: tonic::Request<proto::AddNetRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn attach_network(
                &self,
                _request: tonic::Request<proto::AttachNetworkRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn detach_network(
                &self,
                _request: tonic::Request<proto::DetachNetworkRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn replace_network_attachment(
                &self,
                _request: tonic::Request<proto::ReplaceNetworkAttachmentRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn attach_iso_media(
                &self,
                _request: tonic::Request<proto::AttachIsoMediaRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn detach_iso_media(
                &self,
                _request: tonic::Request<proto::DetachIsoMediaRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn update_boot_order(
                &self,
                _request: tonic::Request<proto::UpdateBootOrderRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn resize_disk(
                &self,
                _request: tonic::Request<proto::ResizeDiskRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn snapshot_vm(
                &self,
                _request: tonic::Request<proto::SnapshotVmRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn restore_snapshot(
                &self,
                _request: tonic::Request<proto::RestoreSnapshotRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn coredump_vm(
                &self,
                _request: tonic::Request<proto::CoredumpVmRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn pause_node_scheduling(
                &self,
                _request: tonic::Request<proto::PauseNodeSchedulingRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn resume_node_scheduling(
                &self,
                _request: tonic::Request<proto::ResumeNodeSchedulingRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn drain_node(
                &self,
                _request: tonic::Request<proto::DrainNodeRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn enter_maintenance(
                &self,
                _request: tonic::Request<proto::EnterMaintenanceRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn exit_maintenance(
                &self,
                _request: tonic::Request<proto::ExitMaintenanceRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn remove_node(
                &self,
                _request: tonic::Request<proto::RemoveNodeRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn start_network(
                &self,
                _request: tonic::Request<proto::StartNetworkRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn stop_network(
                &self,
                _request: tonic::Request<proto::StopNetworkRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn restart_network(
                &self,
                _request: tonic::Request<proto::RestartNetworkRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn migrate_vm(
                &self,
                _request: tonic::Request<proto::MigrateVmRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn update_overlay(
                &self,
                _request: tonic::Request<proto::UpdateOverlayRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn send_gratuitous_arp(
                &self,
                _request: tonic::Request<proto::SendGratuitousArpRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn resolve_inspect_required_operation(
                &self,
                _request: tonic::Request<proto::ResolveInspectRequiredOperationRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn snapshot_volume(
                &self,
                _request: tonic::Request<proto::SnapshotVolumeRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn restore_volume(
                &self,
                _request: tonic::Request<proto::RestoreVolumeRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn clone_volume(
                &self,
                _request: tonic::Request<proto::CloneVolumeRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn migrate_volume(
                &self,
                _request: tonic::Request<proto::MigrateVolumeRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn cancel_volume_migration(
                &self,
                _request: tonic::Request<proto::CancelVolumeMigrationRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn close_volume_migration(
                &self,
                _request: tonic::Request<proto::CloseVolumeMigrationRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }

            async fn destroy_volume_migration(
                &self,
                _request: tonic::Request<proto::DestroyVolumeMigrationRequest>,
            ) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
                Err(tonic::Status::unimplemented("not exercised by this test"))
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("agent.sock");
        let listener = tokio::net::UnixListener::bind(&socket).expect("bind agent uds");
        tokio::spawn(async move {
            let _ = Server::builder()
                .add_service(
                    proto::lifecycle_service_server::LifecycleServiceServer::new(
                        TypedErrorNmiAgent,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(listener))
                .await;
        });

        let breaker = Arc::new(super::CircuitBreaker {
            inner: std::sync::Mutex::new(std::collections::HashMap::new()),
            failure_threshold: 1,
            failure_window: Duration::from_secs(30),
            open_duration: Duration::ZERO,
        });
        let mut client = NodeClient::connect_with_breaker(&socket, breaker.clone())
            .await
            .expect("connect to mock agent");

        for operation_id in [
            "nmi-refuse-precondition",
            "nmi-refuse-invalid-argument",
            "nmi-refuse-unimplemented",
        ] {
            breaker.record_failure("inject_nmi_vm");
            client
                .admit_inject_nmi_vm()
                .expect("the opened circuit must admit one half-open probe");
            let err = client
                .inject_nmi_vm_admitted("node-1", "vm-1", "1", operation_id, None)
                .await
                .expect_err("the mock agent must return a typed refusal");
            match operation_id {
                "nmi-refuse-precondition" => assert!(
                    matches!(
                        &err,
                        ChvError::Precondition { code, .. }
                            if code == "INJECT_NMI_VM_NOT_RUNNING"
                    ),
                    "expected typed precondition, got {err:?}"
                ),
                "nmi-refuse-invalid-argument" => assert!(
                    matches!(err, ChvError::InvalidArgument { .. }),
                    "expected InvalidArgument, got {err:?}"
                ),
                "nmi-refuse-unimplemented" => assert!(
                    matches!(err, ChvError::Unimplemented { .. }),
                    "expected Unimplemented, got {err:?}"
                ),
                other => panic!("unexpected case {other}"),
            }
            client
                .admit_inject_nmi_vm()
                .expect("the next NMI admission must not be wedged by the typed error");
            client
                .admit_inject_nmi_vm()
                .expect("an answered RPC must close the half-open breaker");
        }
    }

    /// #1259: restore option validation happens before any agent RPC. Using a
    /// lazy channel with no server proves an invalid combination returns a
    /// typed InvalidArgument instead of BackendUnavailable.
    #[tokio::test]
    async fn restore_snapshot_with_options_rejects_invalid_options_before_rpc() {
        let channel = tonic::transport::Channel::from_static("http://127.0.0.1:1").connect_lazy();
        let mut client = super::NodeClient::from_channel_with_auth(
            channel,
            Arc::new(super::CircuitBreaker::new()),
            super::DispatchAuth::legacy(None),
        );
        let options = chv_common::restore_options::RestoreOptions {
            prefault: Some(true),
            memory_restore_mode: Some(chv_common::restore_options::MemoryRestoreMode::OnDemand),
        };
        let err = client
            .restore_snapshot_with_options(
                "node-opt-invalid",
                "vm-opt-invalid",
                "1",
                1,
                "snap-opt-invalid",
                &options,
                "op-opt-invalid",
                None,
            )
            .await
            .expect_err("invalid restore options must be refused before RPC");
        assert!(
            matches!(
                &err,
                ChvError::InvalidArgument { field, reason }
                    if field == "memory_restore_mode"
                        && reason.contains("'prefault' cannot be combined with 'memory_restore_mode=ondemand'")
            ),
            "unexpected error: {err:?}"
        );
    }
}
