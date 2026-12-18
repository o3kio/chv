use crate::cache::{NodeCache, VmNicAttachment};

use crate::control_plane::ControlPlaneClient;
use crate::migration_registry::{MigrationTaskRegistry, TransferWindow};
use crate::reconcile::{bridge_name_for_network, cleanup_vm_resources, vm_runtime_dir};
use crate::state_machine::NodeState;
use crate::vm_runtime::VmRuntime;
use crate::volume_lease_client::{
    VolumeLeaseManager, REASON_CREATE_PROVISIONING_COMPLETE, REASON_CREATE_PROVISIONING_FAILED,
    REASON_CREATE_PROVISIONING_REPAIR, REASON_VM_DELETE, REASON_VM_STOP, REASON_VOLUME_DELETE,
};
use crate::volume_unwind::{PreparedVolumes, UnwindContext};
use chv_errors::{ChvError, REFUSAL_REASON_METADATA_KEY, STALE_GENERATION_REFUSAL};
use chv_hypervisor_api::{NetworkL2Spec, VmConfig};
use control_plane_node_api::control_plane_node_api as proto;
use futures_util::StreamExt as _;
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, UnixListener};
use tokio_stream::wrappers::{TcpListenerStream, UnixListenerStream};
use tokio_util::sync::CancellationToken;
use tonic::service::InterceptorLayer;
use tonic::transport::{Certificate, Identity, ServerTlsConfig};
use tonic::{Request, Response, Status};
use tracing::{info, warn};

use crate::controlplane_identity::ControlPlaneIdentity;

/// Map a legacy create failure to a tonic status.
///
/// The legacy surface has no machine-typed code field, so the stable code is
/// kept as a human-readable `"{code}: {display}"` prefix. The ESP refusal also
/// keeps the contract's status class (`FAILED_PRECONDITION`); probe failures
/// and all other errors remain `INTERNAL`.
fn legacy_create_failure_status(error: &ChvError) -> Status {
    let message = format!("{}: {error}", error.error_code());
    match error {
        ChvError::BootArtifactMissingEsp { .. } => Status::failed_precondition(message),
        _ => Status::internal(message),
    }
}

/// E03: decode the access-mode L2 identity from a cached network fragment.
/// Returns `None` when the fragment carries the historical tenant topology.
fn network_l2_from_fragment(spec: &serde_json::Value) -> Option<NetworkL2Spec> {
    let l2 = NetworkL2Spec {
        vlan_id: spec
            .get("vlan_id")
            .and_then(|v| v.as_u64())
            .map(|v| v as u32),
        uplink_iface: spec
            .get("uplink_iface")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        l2_segment_id: spec
            .get("l2_segment_id")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        mtu: spec.get("mtu").and_then(|v| v.as_u64()).map(|v| v as u32),
        dhcp_mode: spec
            .get("dhcp_mode")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        migratable: spec
            .get("migratable")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        role: spec
            .get("role")
            .and_then(|v| v.as_str())
            .map(str::to_string),
    };
    (l2 != NetworkL2Spec::default()).then_some(l2)
}

/// Report a terminal source/destination migration outcome to the control
/// plane.
///
/// The destination's `Completed` report is the only authoritative evidence
/// that the handoff finished: Cloud Hypervisor exits the source VMM after a
/// successful send, so the source's own probe can lose the API channel and
/// report an unknown outcome for a transfer that actually completed. The CP
/// holds an unverified source failure and waits for this report (bounded by
/// its cutover deadline). Best-effort: if the queue cannot be touched here
/// the CP's post-send timeout path remains the backstop.
fn enqueue_migration_phase(
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
    node_id: &str,
    vm_id: &str,
    operation_id: &str,
    phase: proto::MigrationPhase,
) {
    let progress =
        crate::migration::build_progress(node_id, vm_id, operation_id, phase, 0, 0, 0, 0, 0.0);
    if let Ok(mut cache) = cache.try_lock() {
        cache.enqueue_pending_message(
            crate::cache::PendingControlPlaneMessage::migration_progress(progress),
        );
    } else {
        tracing::warn!(
            vm_id = %vm_id,
            operation_id = %operation_id,
            phase = ?phase,
            "cache locked, dropping the migration outcome report"
        );
    }
}

fn enqueue_migration_failure(
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
    node_id: &str,
    vm_id: &str,
    operation_id: &str,
) {
    enqueue_migration_phase(
        cache,
        node_id,
        vm_id,
        operation_id,
        proto::MigrationPhase::Failed,
    );
}

fn enqueue_migration_completed(
    cache: &Arc<tokio::sync::Mutex<NodeCache>>,
    node_id: &str,
    vm_id: &str,
    operation_id: &str,
) {
    enqueue_migration_phase(
        cache,
        node_id,
        vm_id,
        operation_id,
        proto::MigrationPhase::Completed,
    );
}

/// Interval between agent-auth rejection warnings. Prevents a broken or
/// hostile local client from flooding the log while still surfacing the
/// first failure and a suppressed count on the next interval.
const AUTH_REJECTION_WARN_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Default)]
struct AuthWarnState {
    last_warn: Option<Instant>,
    suppressed: u64,
}

/// Application-layer authentication for the control-plane → agent hop
/// (#662, #1054).
///
/// The transport is a local Unix-domain socket (0600) or the mTLS TCP
/// listener (ADR-029). This layer adds:
///
/// 1. Unix peer credentials: only the configured UID set (default: the
///    agent's own effective UID) may complete a connection.
/// 2. A per-node credential bound to this node id and audience
///    (`chv:agent:<node_id>`), compared in constant time before any handler
///    runs (#1054). A credential issued to node A is rejected by node B.
///    Rotation updates the shared state in place; the previous credential is
///    rejected as soon as the new generation commits.
/// 3. Legacy single-host compatibility: the shared `x-chv-agent-token`
///    bearer token is accepted only when the deployment explicitly allows it
///    and no per-node credential header is presented. Multi-host deployments
///    set `allow_legacy_token = false` and fail closed without a per-node
///    credential.
///
/// `allow_insecure` is an explicit local-development bypass. It is refused
/// when the config declares `security.production = true` (the default).
#[derive(Clone)]
struct AgentAuthState {
    legacy_token: Option<Arc<str>>,
    node_credential: Option<Arc<chv_common::NodeAgentCredential>>,
    allow_legacy_token: bool,
    /// True once a per-node credential has ever been installed. Clearing the
    /// credential afterwards must never reopen the legacy shared-token path.
    credential_adopted: bool,
}

#[derive(Clone)]
pub struct AgentAuth {
    state: Arc<std::sync::RwLock<AgentAuthState>>,
    allow_insecure: bool,
    allowed_peer_uids: Arc<Vec<u32>>,
    warn_state: Arc<std::sync::Mutex<AuthWarnState>>,
}

impl AgentAuth {
    /// Legacy shared-token constructor kept for single-host compatibility and
    /// tests. Production wiring uses [`Self::with_node_credential`] (or this
    /// constructor when an old single-host control plane issues no per-node
    /// credential).
    pub fn new(
        token: impl Into<String>,
        allow_insecure: bool,
        allowed_peer_uids: Vec<u32>,
    ) -> Self {
        let token = token.into();
        let token = token.trim();
        Self {
            state: Arc::new(std::sync::RwLock::new(AgentAuthState {
                legacy_token: (!token.is_empty()).then(|| Arc::<str>::from(token)),
                node_credential: None,
                allow_legacy_token: true,
                credential_adopted: false,
            })),
            allow_insecure,
            allowed_peer_uids: Arc::new(allowed_peer_uids),
            warn_state: Arc::new(std::sync::Mutex::new(AuthWarnState::default())),
        }
    }

    /// Construct with a per-node credential (#1054). `allow_legacy_token`
    /// must be `false` for multi-host deployments; `true` retains single-host
    /// compatibility with older control planes that only send the shared
    /// token.
    pub fn with_node_credential(
        token: impl Into<String>,
        credential: chv_common::NodeAgentCredential,
        allow_legacy_token: bool,
        allow_insecure: bool,
        allowed_peer_uids: Vec<u32>,
    ) -> Self {
        let token = token.into();
        let token = token.trim();
        Self {
            state: Arc::new(std::sync::RwLock::new(AgentAuthState {
                legacy_token: (!token.is_empty()).then(|| Arc::<str>::from(token)),
                node_credential: Some(Arc::new(credential)),
                allow_legacy_token,
                credential_adopted: true,
            })),
            allow_insecure,
            allowed_peer_uids: Arc::new(allowed_peer_uids),
            warn_state: Arc::new(std::sync::Mutex::new(AuthWarnState::default())),
        }
    }

    /// Replace (or clear) the accepted per-node credential after enrollment
    /// or rotation. All clones share the same state, so a running server
    /// switches immediately and the previous credential stops authenticating.
    ///
    /// Once a per-node credential has been adopted, clearing it does not
    /// re-enable the legacy shared token; that state fails closed instead of
    /// downgrading.
    pub fn set_node_credential(
        &self,
        credential: Option<chv_common::NodeAgentCredential>,
    ) -> Result<(), &'static str> {
        let mut state = self
            .state
            .write()
            .map_err(|_| "agent authentication state lock is poisoned")?;
        match credential {
            Some(credential) => {
                state.node_credential = Some(Arc::new(credential));
                state.credential_adopted = true;
            }
            None => {
                state.node_credential = None;
                if state.credential_adopted {
                    state.allow_legacy_token = false;
                    state.legacy_token = None;
                }
            }
        }
        Ok(())
    }

    /// Permanently reject every request on this shared auth state. Used when
    /// a rotation/enrollment leaves the live credential unusable and the
    /// process is about to shut down for supervisor restart.
    pub fn fail_closed(&self) -> Result<(), &'static str> {
        let mut state = self
            .state
            .write()
            .map_err(|_| "agent authentication state lock is poisoned")?;
        state.legacy_token = None;
        state.node_credential = None;
        state.allow_legacy_token = false;
        state.credential_adopted = true;
        Ok(())
    }

    /// Fail-closed default used by direct constructors and tests that do
    /// not exercise the transport: every request is rejected. Production
    /// startup always installs concrete authentication via
    /// [`AgentServer::with_agent_auth`].
    pub fn deny_all() -> Self {
        Self {
            state: Arc::new(std::sync::RwLock::new(AgentAuthState {
                legacy_token: None,
                node_credential: None,
                allow_legacy_token: false,
                credential_adopted: false,
            })),
            allow_insecure: false,
            allowed_peer_uids: Arc::new(Vec::new()),
            warn_state: Arc::new(std::sync::Mutex::new(AuthWarnState::default())),
        }
    }

    fn peer_uid_allowed(&self, uid: u32) -> bool {
        if self.allow_insecure {
            return true;
        }
        if self.allowed_peer_uids.is_empty() {
            return uid == nix::unistd::geteuid().as_raw();
        }
        self.allowed_peer_uids.contains(&uid)
    }

    /// Log a rejection at most once per [`AUTH_REJECTION_WARN_INTERVAL`].
    /// The `reason` is always a static string; token/credential material is
    /// never logged.
    fn warn_rejection(&self, reason: &'static str) {
        let now = Instant::now();
        let Ok(mut state) = self.warn_state.lock() else {
            // A poisoned lock must not turn a rejected RPC into a panic.
            return;
        };
        let should_warn = state
            .last_warn
            .map(|last| now.duration_since(last) >= AUTH_REJECTION_WARN_INTERVAL)
            .unwrap_or(true);
        if !should_warn {
            state.suppressed = state.suppressed.saturating_add(1);
            return;
        }
        let suppressed = state.suppressed;
        state.last_warn = Some(now);
        state.suppressed = 0;
        drop(state);
        warn!(
            reason,
            suppressed, "agent rejected a control-plane RPC authentication attempt"
        );
    }

    fn reject(&self, reason: &'static str, message: &'static str) -> Status {
        self.warn_rejection(reason);
        Status::unauthenticated(message)
    }
}

/// Read one metadata header as bytes, rejecting duplicate values for the key
/// instead of silently trusting the first one.
fn metadata_single_bytes<'a>(
    metadata: &'a tonic::metadata::MetadataMap,
    key: &str,
) -> Result<Option<&'a [u8]>, ()> {
    let mut values = metadata.get_all(key).iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(());
    }
    Ok(Some(first.as_bytes()))
}

fn node_credential_headers_present(metadata: &tonic::metadata::MetadataMap) -> bool {
    metadata.contains_key(chv_common::NODE_CREDENTIAL_ID_METADATA_KEY)
        || metadata.contains_key(chv_common::NODE_CREDENTIAL_SECRET_METADATA_KEY)
        || metadata.contains_key(chv_common::NODE_CREDENTIAL_NODE_METADATA_KEY)
        || metadata.contains_key(chv_common::NODE_CREDENTIAL_AUDIENCE_METADATA_KEY)
        || metadata.contains_key(chv_common::NODE_CREDENTIAL_EPOCH_METADATA_KEY)
}

impl tonic::service::Interceptor for AgentAuth {
    fn call(&mut self, req: Request<()>) -> Result<Request<()>, Status> {
        if self.allow_insecure {
            return Ok(req);
        }
        let state = match self.state.read() {
            Ok(state) => state,
            Err(_) => {
                return Err(self.reject(
                    "agent authentication state lock is poisoned",
                    "agent authentication is unavailable",
                ));
            }
        };

        // If any per-node credential header is present, authenticate strictly
        // with the per-node credential. A bad per-node credential is never
        // rescued by a valid legacy shared token.
        if node_credential_headers_present(req.metadata()) {
            let Some(expected) = state.node_credential.as_ref() else {
                return Err(self.reject(
                    "per-node agent credential presented but none is configured",
                    "invalid per-node agent credential",
                ));
            };
            if expected.node_id.trim().is_empty()
                || expected.audience != chv_common::node_agent_audience(&expected.node_id)
            {
                return Err(self.reject(
                    "configured per-node agent credential is not bound to this node/audience",
                    "agent authentication is misconfigured",
                ));
            }
            let presented_secret = metadata_single_bytes(
                req.metadata(),
                chv_common::NODE_CREDENTIAL_SECRET_METADATA_KEY,
            );
            let presented_id =
                metadata_single_bytes(req.metadata(), chv_common::NODE_CREDENTIAL_ID_METADATA_KEY);
            let presented_node = metadata_single_bytes(
                req.metadata(),
                chv_common::NODE_CREDENTIAL_NODE_METADATA_KEY,
            );
            let presented_audience = metadata_single_bytes(
                req.metadata(),
                chv_common::NODE_CREDENTIAL_AUDIENCE_METADATA_KEY,
            );
            let presented_epoch = metadata_single_bytes(
                req.metadata(),
                chv_common::NODE_CREDENTIAL_EPOCH_METADATA_KEY,
            );
            let (
                Ok(Some(presented_secret)),
                Ok(Some(presented_id)),
                Ok(Some(presented_node)),
                Ok(Some(presented_audience)),
                Ok(Some(presented_epoch)),
            ) = (
                presented_secret,
                presented_id,
                presented_node,
                presented_audience,
                presented_epoch,
            )
            else {
                return Err(self.reject(
                    "incomplete per-node agent credential metadata",
                    "invalid per-node agent credential",
                ));
            };
            let epoch_matches = std::str::from_utf8(presented_epoch)
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                == Some(expected.epoch);
            let matches =
                chv_common::constant_time_eq(presented_secret, expected.secret.as_bytes())
                    && chv_common::constant_time_eq(
                        presented_id,
                        expected.credential_id.as_bytes(),
                    )
                    && chv_common::constant_time_eq(presented_node, expected.node_id.as_bytes())
                    && chv_common::constant_time_eq(
                        presented_audience,
                        expected.audience.as_bytes(),
                    )
                    && epoch_matches;
            if matches {
                return Ok(req);
            }
            return Err(self.reject(
                "invalid per-node agent credential",
                "invalid per-node agent credential",
            ));
        }

        // Legacy shared-token path: only allowed on explicitly single-host
        // deployments AND only when no per-node credential is configured. A
        // node that has a per-node credential must never accept the shared
        // token as a downgrade (missing/stale/revoked credential fails
        // closed). Multi-host fails closed here too.
        if state.node_credential.is_some() {
            return Err(self.reject(
                "missing per-node agent credential",
                "missing per-node agent credential",
            ));
        }
        if !state.allow_legacy_token {
            return Err(self.reject(
                "agent authentication is not configured",
                "agent authentication is not configured",
            ));
        }
        let Some(expected) = state.legacy_token.as_deref() else {
            return Err(self.reject(
                "agent authentication is not configured",
                "agent authentication is not configured",
            ));
        };
        let Some(presented) =
            (match metadata_single_bytes(req.metadata(), chv_common::NODE_AUTH_METADATA_KEY) {
                Ok(value) => value,
                Err(()) => {
                    return Err(self.reject(
                        "duplicate agent authentication token metadata",
                        "invalid agent authentication token",
                    ));
                }
            })
        else {
            return Err(self.reject(
                "missing agent authentication token",
                "missing agent authentication token",
            ));
        };
        if chv_common::constant_time_eq(presented, expected.as_bytes()) {
            Ok(req)
        } else {
            Err(self.reject(
                "invalid agent authentication token",
                "invalid agent authentication token",
            ))
        }
    }
}

#[derive(Clone)]
pub struct AgentServer {
    pub cache: Arc<tokio::sync::Mutex<NodeCache>>,
    pub vm_runtime: VmRuntime,
    pub stord_socket: std::path::PathBuf,
    pub nwd_socket: std::path::PathBuf,
    pub cache_path: Option<std::path::PathBuf>,
    pub runtime_dir: std::path::PathBuf,
    /// #379 DP5: the node's stord backend info (class + LVM volume
    /// group, from `AgentConfig.stord_config_path`) — the source the
    /// LVM locator shaping uses. Defaults to local/no-VG; set via
    /// [`AgentServer::with_stord_backend`].
    pub stord_backend: crate::stord_backend::StordBackendInfo,
    /// Tracks in-flight migration tasks for cancellation and shutdown.
    ///
    /// Before this field existed, `migrate_vm` spawned a `JoinHandle` that
    /// was dropped on the floor — meaning the agent could not abort, reap, or
    /// observe failures of long-running migration tasks. The registry closes
    /// that gap. See [`MigrationTaskRegistry`] and ADR-008 / ADR-009.
    pub migration_tasks: Arc<MigrationTaskRegistry>,
    /// #355 PR 3 (DP7 — dispatch fencing): the last APPLIED network
    /// policy generation per network id. A dispatch whose
    /// `meta.desired_state_version` parses below the recorded
    /// generation is an idempotent no-op Ack, so an out-of-order
    /// fan-out result (or a retry of an older operation after a newer
    /// one succeeded) can never regress a newer policy with an older
    /// one. In-memory by design (nwd's policy_state is not queryable
    /// over RPC): after an agent restart the fence starts empty and
    /// the first dispatch applies — safe, because the CP journals
    /// operations per-generation and retries the newest, and nwd's
    /// apply is idempotent. Entries advance ONLY on successful nwd
    /// applies (a failed generation must not block an older one that
    /// still matches the last applied state).
    pub network_policy_fence: Arc<tokio::sync::Mutex<std::collections::HashMap<String, u64>>>,
    /// #959: bounded, per-process replay/single-flight fence for the legacy
    /// volume snapshot/clone/restore copies. Per-server (not a process
    /// global) so tests and independent servers do not share state; the
    /// Core-managed paths bypass it because they journal.
    pub legacy_copy_replay: Arc<crate::legacy_copy_replay::LegacyCopyReplay>,
    pub core_authority: Option<cellhv_core_operations::AuthorityHandle>,
    /// Inbound control-plane authentication (#662). Deny-all until
    /// production wiring calls [`AgentServer::with_agent_auth`].
    pub auth: AgentAuth,
    /// Development-only gate for the control plane's explicit tokenless
    /// disk-migration marker (issue #663). Default false; set via
    /// [`AgentServer::with_allow_insecure_migration_dispatch`] from the
    /// agent config.
    pub allow_insecure_migration_dispatch: bool,
    /// E07.3: class-`nfs` lease coordinator. `None` fails closed for `nfs`
    /// opens (no grant can be obtained); non-`nfs` paths are byte-identical.
    pub volume_leases: Option<VolumeLeaseManager>,
    /// E09 §5.7: the parsed `[migration] advertise_address`. The destination
    /// role binds exactly this address; `None` refuses every shared-storage
    /// migration destination on this node. Never defaulted to a management
    /// address or `0.0.0.0`.
    pub migration_advertise_addr: Option<Ipv4Addr>,
    /// Defence in depth for ADR-029: when the deployment is `multi-host`, the
    /// Unix-only `serve` entry point refuses to start if no TCP listener was
    /// configured. Config validation already enforces this; the flag makes a
    /// mis-wired caller fail closed too.
    require_tcp: bool,
}

/// Resolved mTLS material for the agent's TCP listener.
///
/// Paths are read by the caller at startup; this type only carries the PEM
/// bytes. `from_pem` refuses empty material so a mis-resolution can never
/// produce a listener that silently trusts nobody (or falls back to plaintext).
#[derive(Clone)]
pub struct TcpListenerConfig {
    cert_pem: Vec<u8>,
    key_pem: Vec<u8>,
    client_ca_pem: Vec<u8>,
    allowed_client_identity: String,
}

impl TcpListenerConfig {
    pub fn from_pem(
        cert_pem: Vec<u8>,
        key_pem: Vec<u8>,
        client_ca_pem: Vec<u8>,
        allowed_client_identity: impl Into<String>,
    ) -> Result<Self, ChvError> {
        if cert_pem.is_empty() {
            return Err(ChvError::InvalidArgument {
                field: "[agent.grpc].cert_path".to_string(),
                reason: "node-server certificate PEM is empty".to_string(),
            });
        }
        if key_pem.is_empty() {
            return Err(ChvError::InvalidArgument {
                field: "[agent.grpc].key_path".to_string(),
                reason: "node-server private key PEM is empty".to_string(),
            });
        }
        if client_ca_pem.is_empty() {
            return Err(ChvError::InvalidArgument {
                field: "[agent.grpc].client_ca_path".to_string(),
                reason: "control-plane client CA PEM is empty; refusing to build a TCP \
                         listener without client-certificate verification"
                    .to_string(),
            });
        }
        let allowed_client_identity = allowed_client_identity.into();
        if allowed_client_identity.trim().is_empty() {
            return Err(ChvError::InvalidArgument {
                field: "[agent.grpc].allowed_client_identity".to_string(),
                reason: "must be a non-empty control-plane client certificate CN".to_string(),
            });
        }
        Ok(Self {
            cert_pem,
            key_pem,
            client_ca_pem,
            allowed_client_identity,
        })
    }

    /// Read the listener material from disk and validate the bundle before it
    /// replaces a running identity.
    ///
    /// This is the only path a certificate rotation uses to build a new
    /// [`TcpListenerConfig`]: the files are read after the rotation write has
    /// been made durable, and a malformed certificate, key, or CA returns
    /// `Err` here rather than reaching a live listener. Callers keep serving
    /// the previous configuration on `Err`.
    pub async fn from_files(
        cert_path: &Path,
        key_path: &Path,
        client_ca_path: &Path,
        allowed_client_identity: impl Into<String>,
    ) -> Result<Self, ChvError> {
        let cert_pem = read_listener_pem(cert_path, "node-server certificate").await?;
        let key_pem = read_listener_pem(key_path, "node-server private key").await?;
        let client_ca_pem = read_listener_pem(client_ca_path, "control-plane client CA").await?;
        let config = Self::from_pem(
            cert_pem,
            key_pem,
            client_ca_pem,
            allowed_client_identity.into(),
        )?;
        // Prove the cert/key/CA parse and the key matches the certificate
        // before the caller signals a reload. The bytes are never logged.
        config.validate()?;
        Ok(config)
    }

    /// Parse the configured material exactly as [`AgentServer::serve_tcp`]
    /// will, without binding a socket. Startup tests use this to prove that
    /// persisted key material is accepted before a listener is assembled.
    pub fn validate(&self) -> Result<(), ChvError> {
        tonic::transport::Server::builder()
            .tls_config(self.server_tls_config())
            .map(|_| ())
            .map_err(|e| ChvError::InvalidArgument {
                field: "[agent.grpc] tls".to_string(),
                reason: format!(
                    "cannot build the mTLS server configuration (cert/key/client_ca): {e}"
                ),
            })
    }

    fn server_tls_config(&self) -> ServerTlsConfig {
        // `client_ca_root` is what makes rustls require a client certificate;
        // `client_auth_optional` is deliberately never set. A missing or
        // unparseable CA/identity makes `Server::tls_config` fail in
        // `serve_tcp`, so a broken TLS configuration can never serve.
        ServerTlsConfig::new()
            .identity(Identity::from_pem(
                self.cert_pem.clone(),
                self.key_pem.clone(),
            ))
            .client_ca_root(Certificate::from_pem(self.client_ca_pem.clone()))
    }
}

/// Read one listener PEM file. The role and path are included in the error;
/// contents are never logged.
async fn read_listener_pem(path: &Path, role: &str) -> Result<Vec<u8>, ChvError> {
    tokio::fs::read(path).await.map_err(|e| ChvError::Io {
        path: format!("{role} at {}", path.display()),
        source: e,
    })
}

/// Why [`AgentServer::open_and_attach_volume`] did not attach a volume.
///
/// A spec-level refusal is a deterministic caller error: the RPC handler must
/// return it as an in-band terminal ack (`typed_refusal_meta`) so the control
/// plane records `Failed/INVALID_ARGUMENT` without consuming its dispatch
/// retry budget. A [`Status`] is a transport, lease-authority, or stord
/// failure whose existing retry behaviour must not change.
#[derive(Debug)]
enum AttachOpenError {
    Refusal(ChvError),
    Status(Status),
}

impl From<Status> for AttachOpenError {
    fn from(status: Status) -> Self {
        Self::Status(status)
    }
}

impl AttachOpenError {
    fn invalid_argument(field: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::Refusal(ChvError::InvalidArgument {
            field: field.into(),
            reason: reason.into(),
        })
    }
}

impl AgentServer {
    pub fn new(
        cache: Arc<tokio::sync::Mutex<NodeCache>>,
        vm_runtime: VmRuntime,
        stord_socket: std::path::PathBuf,
        nwd_socket: std::path::PathBuf,
        cache_path: Option<std::path::PathBuf>,
        runtime_dir: std::path::PathBuf,
    ) -> Self {
        Self {
            cache,
            vm_runtime,
            stord_socket,
            nwd_socket,
            cache_path,
            runtime_dir,
            stord_backend: crate::stord_backend::StordBackendInfo::default(),
            migration_tasks: Arc::new(MigrationTaskRegistry::new()),
            network_policy_fence: Arc::new(tokio::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            legacy_copy_replay: Arc::new(crate::legacy_copy_replay::LegacyCopyReplay::new()),
            core_authority: None,
            auth: AgentAuth::deny_all(),
            allow_insecure_migration_dispatch: false,
            volume_leases: None,
            migration_advertise_addr: None,
            require_tcp: false,
        }
    }

    /// Install the agent's class-`nfs` lease coordinator (E07.3).
    pub fn with_volume_leases(mut self, volume_leases: VolumeLeaseManager) -> Self {
        self.volume_leases = Some(volume_leases);
        self
    }

    /// Install the parsed `[migration] advertise_address` (E09 §5.7). The
    /// destination role binds exactly this address; leaving it unset refuses
    /// every shared-storage migration destination on this node.
    pub fn with_migration_advertise_addr(mut self, advertise_addr: Option<Ipv4Addr>) -> Self {
        self.migration_advertise_addr = advertise_addr;
        self
    }

    /// Acquire the CP grant an `nfs` open must present. Non-`nfs` classes
    /// return `None` without contacting the CP; an `nfs` class with no
    /// configured authority fails closed.
    async fn lease_for_open(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: &std::collections::HashMap<String, String>,
        operation_id: &str,
        read_only: bool,
    ) -> Result<Option<chv_stord_api::chv_stord_api::VolumeLeaseGrant>, Status> {
        match &self.volume_leases {
            Some(manager) => manager
                .grant_for_open_with_options(
                    volume_id,
                    backend_class,
                    locator,
                    options,
                    operation_id,
                    read_only,
                )
                .await
                .map_err(Status::from),
            None if backend_class == "nfs" => Err(Status::unavailable(
                "class nfs open requires a volume lease authority, and none is configured",
            )),
            None => Ok(None),
        }
    }

    /// Release class-`nfs` authority after a stord handle has closed.
    ///
    /// Most callers are unwinds where authority loss must not block the
    /// operation (VM stop/delete, a failed create): use
    /// [`Self::release_volume_lease_best_effort`] there. The one caller that
    /// must fail closed is the volume-destroy path — contract §4 rule 10
    /// requires a released or expired lease before the backing store is
    /// unlinked, so `delete_volume` propagates this error and refuses the
    /// destroy.
    ///
    /// `Ok(())` means the release was confirmed, or there was no local claim
    /// to release (no manager / no cached hint / already absent): the manager
    /// treats each of those as safe to proceed.
    async fn release_volume_lease(&self, volume_id: &str, reason: &str) -> Result<(), ChvError> {
        match &self.volume_leases {
            Some(manager) => manager.release(volume_id, reason).await,
            None => Ok(()),
        }
    }

    /// Best-effort release for unwinds: log and continue. A stop or VM delete
    /// must never be blocked by authority loss; the safe direction is a lease
    /// that remains.
    async fn release_volume_lease_best_effort(&self, volume_id: &str, reason: &str) {
        if let Err(error) = self.release_volume_lease(volume_id, reason).await {
            tracing::warn!(
                volume_id,
                reason,
                error = %error,
                "volume lease release failed; the volume may stay leased"
            );
        }
    }

    /// D-CL1 rule 8: an explicit start/reboot of a lease-fenced VM may only
    /// boot under the **current** epoch held by this node.
    ///
    /// The fence alone says enforcement stopped the VM under some epoch; it
    /// does not prove authority returned. This re-reads the CP `volume_lease`
    /// row for every attached `nfs` volume before any runtime/Core call. Both
    /// authority modes use it (the Core executor additionally consults the
    /// fence through its own oracle). A non-fenced VM is unchanged, and the
    /// verifier performs no acquire/renew/release.
    async fn require_current_start_authority(
        &self,
        vm_id: &str,
        fence_action: &str,
    ) -> Result<(), Status> {
        // E09 (contract §4 rule 8): a VM whose attached `nfs` volume still
        // has a prepared handoff ticket is a standby destination. A prepared
        // hint grants no write authority, so an explicit boot must be refused
        // exactly like a fenced one — the migration activates at E+1 before
        // any guest vCPU may run. VMs with only write hints (or no nfs hints)
        // are unchanged.
        let prepared_volume = {
            let cache = self.cache.lock().await;
            cache.vm_attachment_state(vm_id).and_then(|state| {
                state
                    .volume_ids
                    .iter()
                    .find(|volume_id| {
                        cache
                            .volume_leases
                            .get(*volume_id)
                            .is_some_and(|hint| hint.is_prepared() && hint.backend_class == "nfs")
                    })
                    .cloned()
            })
        };
        if let Some(volume_id) = prepared_volume {
            tracing::warn!(
                marker = "NFS_LEASE_FENCED",
                vm_id,
                volume_id = %volume_id,
                fence_action,
                "refusing an explicit start/reboot: the VM only has a prepared standby ticket"
            );
            return Err(Status::failed_precondition(format!(
                "NFS_LEASE_FENCED: vm {vm_id} is a standby destination holding only a prepared \
                 handoff ticket on volume {volume_id}; it must not be booted before the control \
                 plane promotes the destination at the next epoch"
            )));
        }
        let fence = {
            let cache = self.cache.lock().await;
            cache.lease_fence(vm_id).cloned()
        };
        let Some(fence) = fence else {
            return Ok(());
        };
        let Some(manager) = self.volume_leases.as_ref() else {
            return Err(Status::failed_precondition(format!(
                "NFS_LEASE_FENCED: vm {vm_id} is lease-fenced (volume {} epoch {} action {}) \
                 and no volume lease authority is configured, so the current epoch cannot be verified",
                fence.volume_id,
                fence.epoch,
                fence.action.as_str()
            )));
        };
        manager
            .verify_start_authority(vm_id)
            .await
            .map_err(|error| {
                tracing::warn!(
                    marker = "NFS_LEASE_FENCED",
                    vm_id,
                    fence_action,
                    volume_id = %fence.volume_id,
                    epoch = fence.epoch,
                    error = %error,
                    "explicit lifecycle action refused: the current nfs write epoch is not held by this node"
                );
                Status::failed_precondition(format!("NFS_LEASE_FENCED: {error}"))
            })
    }

    /// Require this process to serve the TCP listener. Set for
    /// `deployment.topology = multi-host`; a Unix-only [`AgentServer::serve`]
    /// then fails instead of running a node the control plane cannot dial.
    pub fn with_require_tcp(mut self, require_tcp: bool) -> Self {
        self.require_tcp = require_tcp;
        self
    }

    /// Install the inbound control-plane authentication policy (#662).
    pub fn with_agent_auth(mut self, auth: AgentAuth) -> Self {
        self.auth = auth;
        self
    }

    /// Enable the explicit, development-only tokenless migration dispatch
    /// path (issue #663). This is a second gate on top of the control
    /// plane's marker: production deployments leave it false, so a missing
    /// per-volume token is always refused before stord is contacted.
    pub fn with_allow_insecure_migration_dispatch(mut self, enabled: bool) -> Self {
        self.allow_insecure_migration_dispatch = enabled;
        self
    }

    /// Set the node's stord backend info (#379 DP5): the LVM volume
    /// group LVM-class open locators are shaped against. Mirrors
    /// [`AgentServer::with_core_authority`]'s builder shape.
    pub fn with_stord_backend(
        mut self,
        stord_backend: crate::stord_backend::StordBackendInfo,
    ) -> Self {
        self.stord_backend = stord_backend;
        self
    }

    pub fn with_core_authority(
        mut self,
        authority: cellhv_core_operations::AuthorityHandle,
    ) -> Self {
        self.core_authority = Some(authority);
        self
    }

    /// Cancel a tracked migration task by its `operation_id`.
    ///
    /// Triggers both the cooperative `CancellationToken` (so phase boundaries
    /// in the migration future bail out cleanly) and the `AbortHandle` (so the
    /// future is force-dropped at its next `.await` if it doesn't honor the
    /// token quickly). Returns `true` if a task was found and signalled.
    pub fn cancel_migration(&self, operation_id: &str) -> bool {
        self.migration_tasks.cancel(operation_id)
    }

    /// Abort every in-flight migration task. Used on agent shutdown.
    pub fn shutdown_migrations(&self) {
        self.migration_tasks.abort_all();
    }

    async fn persist_cache(&self, cache: &NodeCache) {
        if let Some(ref path) = self.cache_path {
            if let Err(e) = cache.save(path).await {
                tracing::warn!(error = %e, "failed to persist cache");
            }
        }
    }

    /// Record that a lifecycle intent was applied under the control plane's
    /// generation (#860). Both readers must agree: legacy telemetry reports
    /// the `VmRuntime` record while the Core projection reports the fragment,
    /// so update the runtime record and the cache before the next tick.
    async fn record_applied_vm_generation(&self, vm_id: &str, generation: &str) {
        self.vm_runtime.observe_generation(vm_id, generation).await;
        let mut cache = self.cache.lock().await;
        cache.observe_vm_generation(vm_id, generation);
        self.persist_cache(&cache).await;
    }

    /// Reject a control-plane request whose asserted `node_id` is not this
    /// agent's identity, before any side effect.
    ///
    /// The control plane is trusted-but-buggy, and a fleet mix-up (a dispatch
    /// addressed to the wrong node) must never let one node's request mutate
    /// another node's cache or provider state. The cache's `node_id` is the
    /// enrolled identity this process serves; a mismatch is an authorization
    /// failure, not a retryable precondition. Runs before `into_inner()` and
    /// before any lock/provider call, so a refusal provably writes nothing.
    async fn ensure_request_targets_this_node(
        &self,
        asserted_node_id: &str,
        method: &'static str,
    ) -> Result<(), Status> {
        let agent_node_id = self.cache.lock().await.node_id.clone();
        if asserted_node_id == agent_node_id {
            return Ok(());
        }
        tracing::warn!(
            asserted_node_id = %asserted_node_id,
            agent_node_id = %agent_node_id,
            method,
            "rejecting request: node_id does not match this agent"
        );
        Err(Status::permission_denied(format!(
            "request node_id does not match this agent's enrolled identity; refusing {method}"
        )))
    }

    /// Persist whatever the shared create/unwind helper just changed. The
    /// helper mutates the cache while holding its own guard; this re-locks
    /// only to hand the same cache to `persist_cache`.
    async fn persist_cache_after_unwind(&self) {
        let cache = self.cache.lock().await;
        self.persist_cache(&cache).await;
    }

    async fn open_and_attach_volume(
        &self,
        volume_id: &str,
        vm_id: &str,
        spec_json: &[u8],
        operation_id: &str,
    ) -> Result<String, AttachOpenError> {
        let spec = serde_json::from_slice::<serde_json::Value>(spec_json).map_err(|e| {
            AttachOpenError::invalid_argument("spec_json", format!("invalid volume spec_json: {e}"))
        })?;
        let backend_class = spec
            .get("backend_class")
            .and_then(|v| v.as_str())
            .unwrap_or("local");
        // E07.3: the attach spec may carry the disk's read-only intent. It
        // is absent from today's CP attach carrier, but parse it when
        // present so the lease check below cannot be bypassed by one.
        let read_only = spec
            .get("read_only")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        // #984: the attach carrier may declare the volume format at the top
        // level for any class (the `nfs` block carries its own). Absent
        // keeps the historical autodetect; an unknown token is refused
        // here, before any lease or stord side effect.
        let declared_image_type = match spec.get("image_type") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(raw)) => Some(
                chv_hypervisor_api::resources::normalize_declared_image_type(raw)
                    .map_err(|reason| AttachOpenError::invalid_argument("image_type", reason))?,
            ),
            Some(other) => {
                return Err(AttachOpenError::invalid_argument(
                    "image_type",
                    format!("image_type must be a string, got {other}"),
                ))
            }
        };
        // E09 (contract §4 rule 3): a migration destination attaches its
        // standby disks under a prepared handoff ticket. Absent/null/"write"
        // is the historical write lease; anything else is refused by the one
        // spec validation seam. The top-level carrier is a string, so a
        // non-string value is refused here rather than silently ignored.
        let lease_purpose = match spec.get("lease_purpose") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(purpose)) => Some(purpose.as_str()),
            Some(other) => {
                return Err(AttachOpenError::invalid_argument(
                    "lease_purpose",
                    format!("NFS_LEASE_INVALID: lease_purpose must be a string, got {other}"),
                ))
            }
        };
        let handoff_prepare = crate::spec::lease_purpose_is_handoff_prepare(lease_purpose)
            .map_err(AttachOpenError::Refusal)?;
        // #1004: a spec carrying an `nfs` export block is an `nfs`-class
        // attach. The legacy carrier's `locator` is the create path's
        // relative `{volume_id}.img`, which (a) stord's nfs open refuses to
        // resolve and (b) the lease witness records verbatim, so the release
        // logs `must be an absolute path` and the export stays fenced.
        // Derive the one absolute locator the Core-managed path uses and
        // thread the export options into the open. A malformed block is a
        // caller error, never a silent local-options fallback.
        let nfs_spec = match spec.get("nfs") {
            None | Some(serde_json::Value::Null) => None,
            Some(value) => Some(
                serde_json::from_value::<crate::spec::NfsVolumeSpec>(value.clone()).map_err(
                    |e| {
                        AttachOpenError::invalid_argument(
                            "nfs",
                            format!("invalid nfs export block in volume spec_json: {e}"),
                        )
                    },
                )?,
            ),
        };
        // The create path's shared class/identity invariant: only an
        // `nfs`-class volume may carry the export block. Refuse a non-nfs
        // attach before any lease or stord open, so an `nfs` block can never
        // be turned into an NFS locator/options open against local/lvm.
        if nfs_spec.is_some() && backend_class != "nfs" {
            return Err(AttachOpenError::invalid_argument(
                "backend_class",
                format!("backend class '{backend_class}' must not carry the nfs export identity"),
            ));
        }
        let (locator, nfs_options) = match nfs_spec.as_ref() {
            Some(nfs) => {
                let locator = nfs
                    .volume_locator(volume_id)
                    .map_err(|reason| AttachOpenError::invalid_argument("nfs", reason))?;
                let options = nfs
                    .locator_options()
                    .map_err(|reason| AttachOpenError::invalid_argument("nfs", reason))?;
                // #984: an explicit top-level declaration must agree with
                // the export block rather than silently overriding it.
                if let Some(declared) = declared_image_type {
                    if options.get("image_type").map(String::as_str) != Some(declared) {
                        return Err(AttachOpenError::invalid_argument(
                            "image_type",
                            format!(
                                "image_type '{declared}' does not match the nfs export block's \
                                 image_type '{}'",
                                options
                                    .get("image_type")
                                    .map(String::as_str)
                                    .unwrap_or("unresolved")
                            ),
                        ));
                    }
                }
                (locator.to_string_lossy().into_owned(), options)
            }
            None => {
                // #1004: a class-`nfs` attach without the export block can
                // never open. Refuse it terminally here instead of letting
                // stord return an in-band failure the CP retries. The CP
                // attach carrier does send the block
                // (`node_client::volume_attach_spec_json`).
                if backend_class == "nfs" {
                    return Err(AttachOpenError::invalid_argument(
                        "nfs",
                        "class nfs attach requires the nfs export block (nfs.mount_path, \
                         nfs.fsid, nfs.image_type, nfs.migratable)",
                    ));
                }
                // Non-nfs specs stay byte-identical: the historical locator
                // shape and the empty options map.
                //
                // #379 DP5: an LVM-class open carries a
                // /dev/mapper/{vg}-{vid} dm-path locator (VG from the same
                // stord-config source as DP4) so the standard
                // device_allowlist admits it — the backend itself ignores the
                // locator and derives /dev/{vg}/{vid}. Every other class
                // keeps the historical bare-volume-id default.
                let locator = match spec.get("locator").and_then(|v| v.as_str()) {
                    Some(explicit) => explicit.to_string(),
                    None if backend_class == "lvm" => chv_hypervisor_api::resources::lvm_locator(
                        self.stord_backend.volume_group(),
                        volume_id,
                    ),
                    None => volume_id.to_string(),
                };
                let mut options = std::collections::HashMap::new();
                // #984: forward the generic declaration for a non-nfs
                // attach. Absent stays the historical empty option map.
                if let Some(declared) = declared_image_type {
                    options.insert("image_type".to_string(), declared.to_string());
                }
                (locator, options)
            }
        };

        let lease = if handoff_prepare {
            // E09: acquire the destination ticket first. It grants nothing;
            // the standby open carries no lease at all, so stord never sees
            // (and never fences on) E+1.
            let manager = self.volume_leases.as_ref().ok_or_else(|| {
                Status::unavailable(
                    "class nfs standby open requires a volume lease authority, and none is \
                     configured",
                )
            })?;
            manager
                .acquire_handoff_prepare_with_options(
                    volume_id,
                    backend_class,
                    &locator,
                    &nfs_options,
                    operation_id,
                )
                .await
                .map_err(Status::from)?;
            None
        } else {
            self.lease_for_open(
                volume_id,
                backend_class,
                &locator,
                &nfs_options,
                operation_id,
                read_only,
            )
            .await?
        };
        let mut stord = match crate::daemon_clients::StordClient::connect(&self.stord_socket).await
        {
            Ok(stord) => stord,
            Err(e) => {
                self.release_volume_lease_best_effort(volume_id, REASON_VM_DELETE)
                    .await;
                return Err(Status::unavailable(format!("stord unavailable: {}", e)).into());
            }
        };
        // #1004: the nfs open carries the export identity. #984: a non-nfs
        // attach may carry the generic `image_type` declaration in the same
        // options map; when it is absent the map is empty and this call is the
        // historical option-less open byte-for-byte (`open_volume` is the
        // empty-map wrapper).
        let opened = stord
            .open_volume_with_options(
                volume_id,
                backend_class,
                &locator,
                nfs_options,
                lease,
                handoff_prepare,
                Some(operation_id),
            )
            .await;
        let (_, handle, _) = match opened {
            Ok(opened) => {
                if handoff_prepare {
                    if let Some(manager) = self.volume_leases.as_ref() {
                        manager.note_prepared_open(volume_id);
                    }
                }
                opened
            }
            Err(e) => {
                // The CP grant committed but stord did not open: the
                // authority ends without an attachment, so release it. A
                // prepared path releases only the ticket.
                self.release_volume_lease_best_effort(volume_id, REASON_VM_DELETE)
                    .await;
                return Err(Status::internal(format!("open_volume failed: {}", e)).into());
            }
        };
        if let Err(e) = stord
            .attach_volume_to_vm(volume_id, vm_id, &handle, Some(operation_id))
            .await
        {
            // The attach failed after the open succeeded. Close the session
            // best-effort: a stranded `open` row is spared by the detached
            // sweep and makes destroy_volume refuse forever (#711 review).
            let closed = match stord
                .close_volume(volume_id, &handle, Some(operation_id))
                .await
            {
                Ok(()) => true,
                Err(close_err) => {
                    tracing::warn!(
                        volume_id,
                        vm_id,
                        error = %close_err,
                        "close after failed attach also failed; session may leak"
                    );
                    false
                }
            };
            // Only a closed handle ends this node's write authority. If the
            // close failed the session may still hold the export, so keeping
            // the lease is the safe direction.
            if closed {
                self.release_volume_lease_best_effort(volume_id, REASON_VM_DELETE)
                    .await;
            }
            return Err(Status::internal(format!("attach_volume_to_vm failed: {}", e)).into());
        }
        if let Some(manager) = self.volume_leases.as_ref() {
            manager.mark_attached(volume_id, vm_id);
        }
        Ok(handle)
    }

    /// Build the complete agent gRPC service set once, so the Unix and TCP
    /// listeners cannot drift.
    fn agent_services<L: Clone>(
        mut builder: tonic::transport::Server<L>,
        server: &AgentServer,
    ) -> tonic::transport::server::Router<L> {
        builder
            .add_service(
                proto::reconcile_service_server::ReconcileServiceServer::new(server.clone()),
            )
            .add_service(
                proto::lifecycle_service_server::LifecycleServiceServer::new(server.clone()),
            )
            .add_service(
                proto::migration_control_service_server::MigrationControlServiceServer::new(
                    server.clone(),
                ),
            )
    }

    /// Serve the control plane over the Unix socket (the default transport).
    ///
    /// Behaviour is unchanged from E01: 0600 socket, peer-UID gate, and the
    /// bearer-token interceptor. Used directly by existing callers/tests and
    /// by [`AgentServer::serve`], which additionally enforces the multi-host
    /// "TCP must be configured" defence.
    pub async fn serve_unix(self, socket_path: &Path) -> Result<(), ChvError> {
        if let Some(parent) = socket_path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| ChvError::Io {
                    path: parent.to_string_lossy().to_string(),
                    source: e,
                })?;
        }
        if socket_path.exists() {
            tokio::fs::remove_file(socket_path)
                .await
                .map_err(|e| ChvError::Io {
                    path: socket_path.to_string_lossy().to_string(),
                    source: e,
                })?;
        }
        let uds = UnixListener::bind(socket_path).map_err(|e| ChvError::Io {
            path: socket_path.to_string_lossy().to_string(),
            source: e,
        })?;
        // Restrict the socket to the agent's own user; the control plane runs
        // as the same user, so no group access is required. Log a failure
        // rather than silently keeping a wider mode; the peer-UID gate still
        // applies, but operators should know the filesystem boundary is weak.
        if let Err(err) =
            std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))
        {
            warn!(
                error = %err,
                path = %socket_path.display(),
                "failed to restrict agent socket permissions to 0600"
            );
        }
        // Pre-auth peer-credential gate (#662): a peer whose UID is not in
        // the allowlist is dropped before HTTP/2 is spoken, so an
        // unauthorized local process cannot even reach the token check.
        // Unix-only: TCP peers have no peer credentials.
        let auth_for_peers = self.auth.clone();
        let uds_stream = UnixListenerStream::new(uds).filter_map(move |item| {
            let auth = auth_for_peers.clone();
            async move {
                match item {
                    Ok(stream) => match stream.peer_cred() {
                        Ok(cred) => {
                            if auth.peer_uid_allowed(cred.uid()) {
                                Some(Ok(stream))
                            } else {
                                warn!(
                                    peer_uid = cred.uid(),
                                    peer_pid = cred.pid(),
                                    "agent rejected Unix peer outside the allowed UID set"
                                );
                                None
                            }
                        }
                        Err(error) => {
                            warn!(
                                error = %error,
                                "agent could not read Unix peer credentials; connection dropped"
                            );
                            None
                        }
                    },
                    Err(error) => Some(Err(error)),
                }
            }
        });
        let builder = tonic::transport::Server::builder()
            .layer(chv_observability::GrpcMetricsLayer::new())
            .layer(InterceptorLayer::new(self.auth.clone()));
        Self::agent_services(builder, &self)
            .serve_with_incoming(uds_stream)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("agent server error: {e}"),
            })
    }

    /// Serve the control plane over an mTLS TCP listener (ADR-029 §1–§3).
    ///
    /// The Unix path is not modified or disabled by this method; callers that
    /// need both transports must run [`AgentServer::serve_unix`] and
    /// [`AgentServer::serve_tcp`] concurrently. A TLS-build failure or a bind
    /// failure returns `Err` synchronously enough that the caller can abort the
    /// Unix future instead of running a Unix-only agent.
    pub async fn serve_tcp(self, bind: SocketAddr, tls: TcpListenerConfig) -> Result<(), ChvError> {
        let listener = TcpListener::bind(bind).await.map_err(|e| ChvError::Io {
            path: bind.to_string(),
            source: e,
        })?;
        self.serve_tcp_listener(listener, tls).await
    }

    /// Serve an already-bound listening socket and reload its TLS identity
    /// whenever a new [`TcpListenerConfig`] arrives on `reload`.
    ///
    /// The caller binds the socket once (`std::net::TcpListener`, non-blocking)
    /// and this future owns it for the process lifetime. Every serve iteration
    /// clones that socket (`try_clone` shares the kernel listen queue) and
    /// hands the clone to a fresh tonic server, so a rotation changes the
    /// presented certificate without closing the port or racing a rebind.
    ///
    /// A reload is a drain, not a cut. The outgoing iteration stops accepting
    /// and finishes every connection it already accepted, so an in-flight
    /// migration or lifecycle RPC is never reset by a twelve-hourly
    /// certificate rotation; the incoming iteration accepts new connections
    /// from the same kernel queue as soon as the swap begins.
    ///
    /// The configuration must be fully built and validated before it is sent:
    /// a malformed replacement is rejected by the sender and never reaches
    /// this loop. Errors from the listener itself are fatal — the caller's
    /// both-transports-or-exit invariant still applies. A closed reload
    /// channel is not an error: the current identity keeps serving.
    pub async fn serve_tcp_with_reload(
        self,
        listener: std::net::TcpListener,
        initial: TcpListenerConfig,
        mut reload: tokio::sync::watch::Receiver<TcpListenerConfig>,
    ) -> Result<(), ChvError> {
        // `from_std` requires a non-blocking socket. The caller normally sets
        // this at bind time; doing it here as well keeps the public entry point
        // honest for any caller and is idempotent.
        listener.set_nonblocking(true).map_err(|e| ChvError::Io {
            path: "agent gRPC TCP listener".to_string(),
            source: e,
        })?;
        let mut current = initial;
        loop {
            // Each iteration owns its own dup of the process socket, so the
            // spawned drain below borrows nothing from this stack frame.
            let iteration_listener = listener.try_clone().map_err(|e| ChvError::Io {
                path: "agent gRPC TCP listener".to_string(),
                source: e,
            })?;
            let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
            let mut serving = Box::pin(self.clone().serve_tcp_bound(
                iteration_listener,
                current.clone(),
                async move {
                    let _ = stop_rx.await;
                },
            ));
            tokio::select! {
                result = &mut serving => return result,
                changed = reload.changed() => {
                    match changed {
                        Ok(()) => {
                            let next = reload.borrow_and_update().clone();
                            // Signal the outgoing iteration to stop accepting
                            // and drain its accepted connections. It is not
                            // aborted: tonic finishes the in-flight RPCs and
                            // then closes idle pooled connections. The
                            // process-owned listening socket stays bound.
                            let _ = stop_tx.send(());
                            tokio::spawn(async move {
                                match serving.await {
                                    Ok(()) => info!(
                                        "agent gRPC TCP listener drained the previous \
                                         node-server identity"
                                    ),
                                    Err(e) => warn!(
                                        error = %e,
                                        "draining agent gRPC TCP listener exited with an error"
                                    ),
                                }
                            });
                            info!(
                                "agent gRPC TCP listener reloaded its node-server identity"
                            );
                            current = next;
                        }
                        Err(_) => {
                            // No sender remains, so no further reload can
                            // arrive. Keep serving the last valid identity
                            // rather than exiting the agent. `stop_tx` is
                            // still alive here, so the current iteration is
                            // never asked to shut down.
                            info!(
                                "agent gRPC TCP listener reload channel closed; \
                                 continuing with the current identity"
                            );
                            return serving.await;
                        }
                    }
                }
            }
        }
    }

    /// Serve one iteration on a clone of the process-owned socket.
    ///
    /// Kept private: callers go through [`AgentServer::serve_tcp_with_reload`]
    /// and never assemble raw TLS plumbing.
    async fn serve_tcp_bound<F>(
        self,
        listener: std::net::TcpListener,
        tls: TcpListenerConfig,
        shutdown: F,
    ) -> Result<(), ChvError>
    where
        F: std::future::Future<Output = ()> + Send,
    {
        let listener = TcpListener::from_std(listener).map_err(|e| ChvError::Io {
            path: "agent gRPC TCP listener".to_string(),
            source: e,
        })?;
        self.serve_tcp_listener_until(listener, tls, shutdown).await
    }

    /// Serve on an already-bound TCP listener. Private so tests can bind
    /// `127.0.0.1:0` and learn the ephemeral port before serving; production
    /// always goes through [`AgentServer::serve_tcp`].
    async fn serve_tcp_listener(
        self,
        listener: TcpListener,
        tls: TcpListenerConfig,
    ) -> Result<(), ChvError> {
        self.serve_tcp_listener_until(listener, tls, std::future::pending::<()>())
            .await
    }

    /// Serve a TCP listener until `shutdown` resolves, then stop accepting and
    /// drain the connections already accepted.
    async fn serve_tcp_listener_until<F>(
        self,
        listener: TcpListener,
        tls: TcpListenerConfig,
        shutdown: F,
    ) -> Result<(), ChvError>
    where
        F: std::future::Future<Output = ()> + Send,
    {
        let local_addr = listener.local_addr().map_err(|e| ChvError::Io {
            path: "agent gRPC TCP listener".to_string(),
            source: e,
        })?;
        // `Server::tls_config` parses the identity/key/CA and is where a bad
        // PEM bundle is refused. It runs before any connection is accepted;
        // `client_ca_root` is mandatory and `client_auth_optional` is never
        // set, so rustls requires a trusted client certificate at handshake.
        let tls_builder = tonic::transport::Server::builder()
            .layer(chv_observability::GrpcMetricsLayer::new())
            .layer(InterceptorLayer::new(self.auth.clone()))
            .layer(InterceptorLayer::new(ControlPlaneIdentity::new(
                tls.allowed_client_identity.clone(),
            )))
            .tls_config(tls.server_tls_config())
            .map_err(|e| ChvError::InvalidArgument {
                field: "[agent.grpc] tls".to_string(),
                reason: format!(
                    "cannot build the mTLS server configuration (cert/key/client_ca): {e}"
                ),
            })?;

        info!(
            listener = %local_addr,
            transport = "tcp",
            tls = "mutual",
            allowed_client_identity = %tls.allowed_client_identity,
            "agent gRPC TCP listener bound (mTLS required; client certificate CN enforced)"
        );

        Self::agent_services(tls_builder, &self)
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), shutdown)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("agent TCP server error: {e}"),
            })
    }

    /// Unix-only entry point kept for existing callers. In a `multi-host`
    /// deployment ([`AgentServer::with_require_tcp`]) it refuses to start,
    /// because the control plane cannot dial a node that never bound TCP.
    pub async fn serve(self, socket_path: &Path) -> Result<(), ChvError> {
        if self.require_tcp {
            return Err(ChvError::TopologyMismatch {
                reason: "deployment.topology = multi-host requires the agent TCP listener, \
                         but no TCP configuration was supplied"
                    .to_string(),
            });
        }
        self.serve_unix(socket_path).await
    }

    /// #1005: record the preflight refusal tombstone only while this dispatch
    /// is still current. The preflight runs without the cache lock, so a newer
    /// accepted create may have journaled (and cleared the tombstone) while it
    /// ran; writing then would resurrect local evidence for a VM this node no
    /// longer owns and could absorb a later misrouted delete. An existing
    /// fragment is itself sufficient delete evidence, so it also suppresses
    /// the tombstone.
    async fn record_refused_tombstone_if_current(
        &self,
        meta: &proto::RequestMeta,
        vm_id: &str,
    ) -> Result<(), Status> {
        let mut cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "vm", vm_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        if cache.get_fragment("vm", vm_id).is_none() {
            cache.record_local_vm_tombstone(vm_id, "create_refused");
            self.persist_cache(&cache).await;
        }
        Ok(())
    }
}

#[tonic::async_trait]
impl proto::reconcile_service_server::ReconcileService for AgentServer {
    async fn apply_node_desired_state(
        &self,
        req: Request<proto::ApplyNodeDesiredStateRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "apply_node_desired_state")
            .await?;
        // M2.2b single-writer enforcement: fail closed in core-managed
        // mode so this legacy node desired-state write side effect can never run behind the
        // Core authority (Core M1 does not model it).
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "apply_node_desired_state is unsupported in core-managed mode",
            ));
        }
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let mut cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "node", &inner.node_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        if let Some(frag) = inner.fragment {
            cache.observe_generation("node", &inner.node_id, &frag.generation);
            self.persist_cache(&cache).await;
        }
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: cache.observed_generation.clone(),
                error_code: "".to_string(),
                human_summary: "node desired state accepted".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn apply_vm_desired_state(
        &self,
        req: Request<proto::ApplyVmDesiredStateRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "apply_vm_desired_state")
            .await?;
        // M2.5 dispatch shim: in core-managed mode the NodeCache VM axis is
        // a projection of Core execution only, so this legacy desired-state
        // dispatch never writes the cache directly — it routes through the
        // Core authority BEFORE any provider side effect, exactly like the
        // direct lifecycle RPCs. The control plane dispatches both creates
        // and resizes through this entry point; the task's target
        // generation (fixed at accept, retried verbatim) selects the Core
        // command: 1 = CreateVm, anything higher is a spec update.
        if let Some(ref authority) = self.core_authority {
            let inner = req.into_inner();
            if !chv_common::is_safe_id(&inner.vm_id) {
                return Err(Status::invalid_argument("invalid vm_id"));
            }
            let meta = inner
                .meta
                .as_ref()
                .ok_or_else(|| Status::invalid_argument("missing meta"))?;
            let frag = inner
                .fragment
                .as_ref()
                .ok_or_else(|| Status::invalid_argument("missing fragment"))?;
            if frag.id != inner.vm_id || frag.kind != "vm" {
                return Err(Status::invalid_argument(
                    "fragment identity or kind mismatch",
                ));
            }
            // The fragment's generation must agree with the task's: the
            // control plane sets both from the same accept-time value, and
            // the routing decision below must never arbitrate between two
            // disagreeing inputs (a divergence is rejected, not averaged,
            // guessed, or silently dropped).
            if frag.generation != meta.desired_state_version {
                return Err(Status::invalid_argument(
                    "fragment generation must match desired_state_version",
                ));
            }
            // Canonical generation parse BEFORE the stale gate, so a
            // malformed generation is always InvalidArgument — never a
            // stale-gate FailedPrecondition that depends on projection
            // state. The same strict parse the adapter applies to direct
            // mutations (no zero, no leading zeros, no signed or
            // non-canonical forms); generations are control-plane i64
            // sequence values, so anything above i64::MAX is out of range
            // rather than an update task. The routing decision never
            // guesses.
            let generation =
                crate::legacy_core_adapter::parse_generation(&meta.desired_state_version)
                    .map_err(|e| Status::invalid_argument(e.to_string()))?;
            if generation > i64::MAX as u64 {
                return Err(Status::invalid_argument(
                    "desired_state_version is out of range",
                ));
            }
            // Same stale-generation gate as the legacy branch, against the
            // projection (never the authority): a dispatch older than the
            // last projected outcome is rejected before Core sees it. A
            // create retry lands equal to the projection (both "1") and
            // passes; Core's idempotency journal then replays it.
            {
                let cache = self.cache.lock().await;
                ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
                    .map_err(|e| Status::failed_precondition(e.to_string()))?;
            }
            let spec =
                crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap_or(""))
                    .map_err(|e| {
                        Status::invalid_argument(format!("invalid fragment spec_json: {}", e))
                    })?;
            let legacy_meta = crate::legacy_core_adapter::LegacyRequestMeta {
                operation_id: meta.operation_id.clone(),
                requested_by: meta.requested_by.clone(),
                target_node_id: meta.target_node_id.clone(),
                desired_state_version: meta.desired_state_version.clone(),
                request_unix_ms: meta.request_unix_ms,
            };
            let vm_id = cellhv_core_types::VmId::new(inner.vm_id.clone())
                .map_err(|e| Status::invalid_argument(e.to_string()))?;
            if generation != 1 {
                // Generations >= 2 are compute-only definition updates
                // (resize). They route through the same durable UpdateVm
                // contract as the native API: immutable legacy fields are
                // rejected before Core accepts anything, and the ack waits
                // for the executor's terminal journal state rather than
                // claiming success at accept time.
                let observed_generation = self.cache.lock().await.observed_generation.clone();
                let replay_spec = spec.clone();
                let replay_meta = legacy_meta.clone();
                let replay_vm_id = vm_id.clone();
                if let Some(response) = try_replay_core_update_ack(
                    authority,
                    meta,
                    &meta.target_node_id,
                    &vm_id,
                    &legacy_meta,
                    generation,
                    &observed_generation,
                    |journaled| {
                        let previous = journaled
                            .resource_version
                            .get()
                            .checked_sub(1)
                            .filter(|value| *value > 0)
                            .and_then(|value| cellhv_core_types::ResourceVersion::new(value).ok())
                            .ok_or_else(|| ChvError::InvalidArgument {
                                field: "resource_version".to_owned(),
                                reason: "journaled update version has no valid predecessor"
                                    .to_owned(),
                            })?;
                        let intent = crate::legacy_core_adapter::adapt_legacy_vm_update(
                            &replay_meta,
                            &replay_meta.target_node_id,
                            replay_vm_id.as_str(),
                            replay_spec.clone(),
                            journaled,
                            previous,
                        )?;
                        match intent.submission.command {
                            cellhv_core_operations::MutationCommand::UpdateVm { definition }
                                if definition == *journaled =>
                            {
                                Ok(())
                            }
                            _ => Err(ChvError::InvalidArgument {
                                field: "fragment.spec_json".to_owned(),
                                reason: "retry payload differs from the journaled UpdateVm"
                                    .to_owned(),
                            }),
                        }
                    },
                )
                .await?
                {
                    return Ok(Response::new(response));
                }
                let current = authority
                    .vm(vm_id.clone())
                    .await
                    .map_err(map_authority_error)?;
                let intent = crate::legacy_core_adapter::adapt_legacy_vm_update(
                    &legacy_meta,
                    &meta.target_node_id,
                    vm_id.as_str(),
                    spec,
                    &current,
                    current.resource_version,
                )
                .map_err(|e| Status::invalid_argument(e.to_string()))?;
                let accepted = authority
                    .submit(intent.submission)
                    .await
                    .map_err(map_authority_error)?;
                let (status, error_code, human_summary) =
                    core_accept_ack_result_wait_for_terminal(authority, &accepted).await;
                return Ok(Response::new(proto::AckResponse {
                    result: Some(proto::ResultMeta {
                        operation_id: meta.operation_id.clone(),
                        status,
                        node_observed_generation: self
                            .cache
                            .lock()
                            .await
                            .observed_generation
                            .clone(),
                        error_code,
                        human_summary,
                        receiver_url: String::new(),
                    }),
                }));
            }
            // #368 C1 create-vs-redrive routing. A generation-1 task for a
            // VM id whose Core journal already holds a create is never a
            // fresh create (the `vms` row is durable — a re-submitted
            // create would PK-conflict): it is a re-drive task, routed on
            // the journal-derived state of the latest create.
            // Coupling with the generation gate above: this routing is
            // reachable only at generation 1 (creates always dispatch at
            // gen 1). If create-family ops ever dispatch at a higher
            // generation, that gate must be revisited or this re-drive
            // routing becomes unreachable.
            // Task-identity replay comes FIRST: a verbatim retry of a
            // control-plane task (same operation id and generation — what
            // the dispatcher retries) must replay through Core
            // idempotency whatever the latest create's CURRENT state.
            // Routing purely on that state would turn a retry of an
            // in-flight create (or of an already-accepted re-drive) into
            // a FailedPrecondition refusal instead of a replay — a
            // dispatch retry is not a re-drive, and a re-drive retry is
            // not a second re-drive. The two derivations below are the
            // task's own journal identities: the create form every
            // create task journals under, and the `:requeue` form every
            // re-drive task journals under.
            let create_operation_id = crate::legacy_core_adapter::legacy_operation_id(
                &meta.target_node_id,
                &vm_id,
                &meta.operation_id,
            )
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
            let requeue_operation_id = crate::legacy_core_adapter::legacy_requeue_operation_id(
                &meta.target_node_id,
                &vm_id,
                &meta.operation_id,
            )
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
            // A verbatim retry of a re-drive task: replay the requeue
            // (its idempotency key converges on the one requeued
            // operation, whatever state that operation has since
            // reached).
            if journaled_operation_exists(authority, requeue_operation_id).await? {
                return Ok(Response::new(
                    dispatch_create_redrive(self, authority, &legacy_meta, &inner.vm_id, &vm_id)
                        .await?,
                ));
            }
            // A verbatim retry of the original create task: replay the
            // submission through Core idempotency — the journal answers
            // whether the create is in flight, inspect-required, or
            // already terminal; the shim does not guess and never
            // inserts a second create.
            if journaled_operation_exists(authority, create_operation_id).await? {
                let intent = crate::legacy_core_adapter::adapt_legacy_vm_mutation(
                    &legacy_meta,
                    &meta.target_node_id,
                    crate::legacy_core_adapter::LegacyVmMutation::Create {
                        vm_id: inner.vm_id.clone(),
                        spec: Box::new(spec),
                    },
                    // The submission pins version 1 like the fresh-create
                    // path; on replay the idempotency lookup short-circuits
                    // before any version check, so the pin only matters
                    // for a task the journal has never seen.
                    cellhv_core_types::ResourceVersion::ONE,
                )
                .map_err(|e| Status::invalid_argument(e.to_string()))?;
                let accepted = authority
                    .submit(intent.submission)
                    .await
                    .map_err(map_authority_error)?;
                let (status, error_code, human_summary) =
                    core_accept_ack_result(authority, &accepted).await;
                return Ok(Response::new(proto::AckResponse {
                    result: Some(proto::ResultMeta {
                        operation_id: meta.operation_id.clone(),
                        status,
                        node_observed_generation: self
                            .cache
                            .lock()
                            .await
                            .observed_generation
                            .clone(),
                        error_code,
                        human_summary,
                        receiver_url: String::new(),
                    }),
                }));
            }
            let latest = authority
                .latest_create_state(vm_id.clone())
                .await
                .map_err(map_authority_error)?;
            match latest.map(|state| state.status) {
                // No journaled create for this id: the original path —
                // submit a fresh create pinned at Core version 1.
                None => {}
                // The latest create terminally failed: re-drive it through
                // the requeue primitive. The definition is re-derived by
                // the store from the live journal row (the spec in this
                // fragment is the same generation-1 spec the original
                // create journaled — it is deliberately not re-converted).
                Some(cellhv_core_types::OperationStatus::Failed) => {
                    return Ok(Response::new(
                        dispatch_create_redrive(
                            self,
                            authority,
                            &legacy_meta,
                            &inner.vm_id,
                            &vm_id,
                        )
                        .await?,
                    ));
                }
                // The create already converged: a duplicate dispatch is an
                // idempotent success (the desired state is journaled and
                // projected — there is nothing to re-drive).
                Some(cellhv_core_types::OperationStatus::Succeeded) => {
                    return Ok(Response::new(proto::AckResponse {
                        result: Some(proto::ResultMeta {
                            operation_id: meta.operation_id.clone(),
                            status: "ok".to_string(),
                            node_observed_generation: self
                                .cache
                                .lock()
                                .await
                                .observed_generation
                                .clone(),
                            error_code: "".to_string(),
                            human_summary: "create already converged".to_string(),
                            receiver_url: String::new(),
                        }),
                    }));
                }
                // A terminally unsupported create is permanent (the Core
                // requeue only re-drives `failed`): refuse visibly instead
                // of looping re-drives the store would refuse anyway.
                Some(cellhv_core_types::OperationStatus::Unsupported) => {
                    return Err(Status::failed_precondition(
                        "create for this VM terminally failed as unsupported; \
                         resolve the spec before retrying",
                    ));
                }
                // An incomplete create (in flight, or inspect-required
                // after a crash): never re-driven concurrently. The
                // control plane retries the dispatch later; an
                // inspect-required create stays resolvable through the
                // operator resolve RPC.
                Some(cellhv_core_types::OperationStatus::Accepted)
                | Some(cellhv_core_types::OperationStatus::Running) => {
                    return Err(Status::failed_precondition(
                        "create for this VM is incomplete (in flight or inspect-required); \
                         retry after it resolves",
                    ));
                }
            }
            let intent = crate::legacy_core_adapter::adapt_legacy_vm_mutation(
                &legacy_meta,
                &meta.target_node_id,
                crate::legacy_core_adapter::LegacyVmMutation::Create {
                    vm_id: inner.vm_id.clone(),
                    spec: Box::new(spec),
                },
                // A generation-1 task targets a VM Core has never accepted;
                // the create submission pins expected version 1 (validated
                // by Core; a duplicate create surfaces as already_exists).
                cellhv_core_types::ResourceVersion::ONE,
            )
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
            let accepted = authority
                .submit(intent.submission)
                .await
                .map_err(map_authority_error)?;
            let (status, error_code, human_summary) =
                core_accept_ack_result(authority, &accepted).await;
            return Ok(Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: meta.operation_id.clone(),
                    status,
                    node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                    error_code,
                    human_summary,
                    receiver_url: String::new(),
                }),
            }));
        }
        let inner = req.into_inner();
        if !chv_common::is_safe_id(&inner.vm_id) {
            return Err(Status::invalid_argument("invalid vm_id"));
        }
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        // #1005: the legacy create is an accept-only shim — the reconciler
        // opens the disk later. A deterministic seed/capacity mismatch must
        // therefore be refused HERE, before the fragment is journaled, or the
        // operation is advertised Succeeded/Running while every reconcile
        // tick fails the stord seed guard. Check the stale gate first so a
        // stale dispatch keeps its existing FAILED_PRECONDITION outcome.
        let observed_generation = {
            let cache = self.cache.lock().await;
            ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
                .map_err(|e| Status::failed_precondition(e.to_string()))?;
            cache.observed_generation.clone()
        };
        if let Some(ref frag) = inner.fragment {
            if frag.generation == "1" {
                // The qcow2 branch shells out to `qemu-img`; keep it off the
                // async worker (stord runs the same helper under
                // `spawn_blocking`).
                let spec_json = frag.spec_json.clone();
                let runtime_dir = self.runtime_dir.clone();
                let vm_id = inner.vm_id.clone();
                let preflight = tokio::task::spawn_blocking(move || {
                    preflight_legacy_create_seed_capacity(&spec_json, &runtime_dir, &vm_id)
                })
                .await
                .map_err(|e| Status::internal(format!("seed preflight join error: {e}")))?;
                if let Err(error) = preflight {
                    // Record node-local evidence before refusing: this VM id
                    // is now known here, so a later DeleteVm (the control
                    // plane keeps the VM row) converges instead of treating
                    // the runtime's NotFound as a misroute. The write is
                    // gated on this dispatch still being current.
                    self.record_refused_tombstone_if_current(meta, &inner.vm_id)
                        .await?;
                    // A spec-level refusal is terminal: ack it in-band so the
                    // CP records `Failed/INVALID_ARGUMENT` on this dispatch
                    // instead of retrying a deterministic caller error. The
                    // fragment is deliberately NOT journaled and the cache is
                    // NOT mutated: nothing claims this VM is Running and no
                    // reconcile tick is armed. An unreadable qcow2 seed maps
                    // to `BackendUnavailable`, for which `typed_refusal_meta`
                    // returns `None`; that keeps today's transport/retry class
                    // instead of inventing a terminal refusal.
                    return match typed_refusal_meta(&meta.operation_id, observed_generation, &error)
                    {
                        Some(meta) => Ok(Response::new(proto::AckResponse { result: Some(meta) })),
                        None => Err(Status::unavailable(error.to_string())),
                    };
                }
            }
        }
        let mut cache = self.cache.lock().await;
        // Re-check under the lock that guards the journal write: the
        // preflight runs outside it, and a newer fragment must never be
        // overwritten by this older dispatch.
        ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        if let Some(frag) = inner.fragment {
            cache.observe_generation("vm", &inner.vm_id, &frag.generation);
            cache.clear_local_vm_tombstone(&inner.vm_id);
            cache.store_fragment(
                "vm",
                &inner.vm_id,
                crate::cache::DesiredStateFragment {
                    id: frag.id,
                    kind: frag.kind,
                    generation: frag.generation,
                    spec_json: frag.spec_json,
                    policy_json: frag.policy_json,
                    updated_at: frag.updated_at,
                    updated_by: frag.updated_by,
                },
            );
            self.persist_cache(&cache).await;
        }
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: cache.observed_generation.clone(),
                error_code: "".to_string(),
                human_summary: "vm desired state accepted".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn apply_volume_desired_state(
        &self,
        req: Request<proto::ApplyVolumeDesiredStateRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "apply_volume_desired_state")
            .await?;
        // M2.2b single-writer enforcement: this legacy path performs a direct
        // stord open+attach provider side effect and writes the cache behind
        // the Core authority's back. In core-managed mode it must fail closed
        // so volume lifecycle is enforced solely through Core execution.
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "apply_volume_desired_state is unsupported in core-managed mode",
            ));
        }
        let inner = req.into_inner();
        if !chv_common::is_safe_id(&inner.volume_id) {
            return Err(Status::invalid_argument("invalid volume_id"));
        }
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;

        let (spec_json, generation) = {
            let mut cache = self.cache.lock().await;
            ControlPlaneClient::stale_generation_check(meta, &cache, "volume", &inner.volume_id)
                .map_err(|e| Status::failed_precondition(e.to_string()))?;
            let mut spec_json = None;
            let mut generation = None;
            if let Some(frag) = inner.fragment {
                spec_json = Some(frag.spec_json.clone());
                generation = Some(frag.generation.clone());
                cache.store_fragment(
                    "volume",
                    &inner.volume_id,
                    crate::cache::DesiredStateFragment {
                        id: frag.id,
                        kind: frag.kind,
                        generation: frag.generation,
                        spec_json: frag.spec_json,
                        policy_json: frag.policy_json,
                        updated_at: frag.updated_at,
                        updated_by: frag.updated_by,
                    },
                );
                self.persist_cache(&cache).await;
            }
            (spec_json, generation)
            // lock dropped here
        };

        if let Some(spec_json) = spec_json {
            let spec = match serde_json::from_slice::<serde_json::Value>(&spec_json) {
                Ok(spec) => spec,
                Err(e) => {
                    // A malformed fragment is a spec-level refusal, not a
                    // transport failure: ack it terminally so the CP does
                    // not retry a deterministic caller error.
                    let error = ChvError::InvalidArgument {
                        field: "spec_json".to_string(),
                        reason: format!("invalid spec_json: {e}"),
                    };
                    let observed_generation = self.cache.lock().await.observed_generation.clone();
                    return Ok(Response::new(proto::AckResponse {
                        result: typed_refusal_meta(&meta.operation_id, observed_generation, &error),
                    }));
                }
            };
            let vm_id = spec
                .get("vm_id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty());
            if let Some(vm_id) = vm_id {
                let handle = match self
                    .open_and_attach_volume(&inner.volume_id, vm_id, &spec_json, &meta.operation_id)
                    .await
                {
                    Ok(handle) => handle,
                    Err(AttachOpenError::Status(status)) => return Err(status),
                    Err(AttachOpenError::Refusal(error)) => {
                        // A spec-level refusal is terminal: ack it in-band so
                        // the CP records `Failed/INVALID_ARGUMENT` on this
                        // dispatch instead of retrying a deterministic caller
                        // error through `AGENT_REJECTED`/`DISPATCH_FAILED`.
                        let observed_generation =
                            self.cache.lock().await.observed_generation.clone();
                        return Ok(Response::new(proto::AckResponse {
                            result: typed_refusal_meta(
                                &meta.operation_id,
                                observed_generation,
                                &error,
                            ),
                        }));
                    }
                };

                let mut cache = self.cache.lock().await;
                cache.volume_handles.insert(inner.volume_id.clone(), handle);
                if let Some(generation) = generation.as_deref() {
                    cache.observe_generation("volume", &inner.volume_id, generation);
                    cache.observe_vm_attachment_with_generation(
                        vm_id,
                        std::slice::from_ref(&inner.volume_id),
                        &[],
                        generation,
                    );
                }
                self.persist_cache(&cache).await;
            }
            // A fragment without a VM attach is only desired state: nothing
            // was created or opened here, so recording its generation would
            // report a volume this node has not observed and hide drift. The
            // standalone CreateVolume handler records the generation once the
            // backing store actually exists.
        }

        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "volume desired state accepted".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn observe_volume_generation(
        &self,
        req: Request<proto::ObserveVolumeGenerationRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        // Review R2-2: a volume created or attached before this agent
        // recorded volume generations has no local observation, so the
        // destroy equality check would deterministically refuse it after the
        // control plane has already tombstoned and journaled the delete. This
        // RPC is the side-effect-free backfill: it records the generation the
        // caller observed and touches no storage. It is safe in core-managed
        // mode (unlike apply_volume_desired_state) because it never opens or
        // attaches anything.
        //
        // The control plane's accept-time equality against
        // volume_desired_state.desired_generation is the authoritative guard;
        // this only makes the agent's defense-in-depth check applicable to
        // pre-upgrade volumes. A caller cannot use it to bypass the CP check,
        // because the CP seeds the journaled caller value and still refuses a
        // stale observation before journaling the operation.
        let inner = req.into_inner();
        self.ensure_request_targets_this_node(&inner.node_id, "observe_volume_generation")
            .await?;
        if !chv_common::is_safe_id(&inner.volume_id) {
            return Err(Status::invalid_argument("invalid volume_id"));
        }
        if inner.generation == 0 {
            return Err(Status::invalid_argument(
                "generation must be greater than zero",
            ));
        }
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        if meta.target_node_id != inner.node_id {
            return Err(Status::invalid_argument(
                "meta.target_node_id must match request node_id",
            ));
        }
        let mut cache = self.cache.lock().await;
        // #1080 F1: the RPC seeds this node's authoritative last-observed
        // generation for the volume. In core-managed mode it writes only the
        // dedicated node-bound observation map, because the compatibility
        // projection requires `volume_generations` and `volume_fragments` to
        // have identical id sets and a fragment-less generation entry would
        // corrupt it. In legacy mode it also seeds `volume_generations` so
        // the legacy direct-stord delete equality check sees the same value.
        let previous = if self.core_authority.is_some() {
            cache
                .observed_volume_generation(&inner.volume_id)
                .and_then(|value| value.parse::<u64>().ok())
        } else {
            cache
                .get_generation("volume", &inner.volume_id)
                .and_then(|value| value.parse::<u64>().ok())
                .into_iter()
                .chain(
                    cache
                        .observed_volume_generation(&inner.volume_id)
                        .and_then(|value| value.parse::<u64>().ok()),
                )
                .max()
        };
        // Idempotent and monotonic: re-seeding the same value is a no-op and
        // an older value never replaces a newer observation. A node that
        // already observed a newer generation still refuses a stale caller
        // value (including one seeded through this backfill) at delete time.
        if previous.is_none_or(|current| current < inner.generation) {
            if self.core_authority.is_some() {
                cache.record_observed_volume_generation(
                    &inner.volume_id,
                    inner.generation.to_string(),
                );
            } else {
                cache.observe_generation("volume", &inner.volume_id, inner.generation.to_string());
            }
            self.persist_cache(&cache).await;
        }
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: cache.observed_generation.clone(),
                error_code: "".to_string(),
                human_summary: format!(
                    "volume {} generation {} observed",
                    inner.volume_id, inner.generation
                ),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn apply_network_desired_state(
        &self,
        req: Request<proto::ApplyNetworkDesiredStateRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(
            &req.get_ref().node_id,
            "apply_network_desired_state",
        )
        .await?;
        // M2.2b single-writer enforcement: this legacy path performs nwd
        // provider side effects and writes the network axis behind the Core
        // authority's back. In core-managed mode it must fail closed.
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "apply_network_desired_state is unsupported in core-managed mode",
            ));
        }
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;

        let (spec_json_for_nwd, observed_generation) = {
            let mut cache = self.cache.lock().await;
            ControlPlaneClient::stale_generation_check(meta, &cache, "network", &inner.network_id)
                .map_err(|e| Status::failed_precondition(e.to_string()))?;
            let mut spec_json_out = None;
            if let Some(ref frag) = inner.fragment {
                cache.observe_generation("network", &inner.network_id, &frag.generation);
                cache.store_fragment(
                    "network",
                    &inner.network_id,
                    crate::cache::DesiredStateFragment {
                        id: frag.id.clone(),
                        kind: frag.kind.clone(),
                        generation: frag.generation.clone(),
                        spec_json: frag.spec_json.clone(),
                        policy_json: frag.policy_json.clone(),
                        updated_at: frag.updated_at.clone(),
                        updated_by: frag.updated_by.clone(),
                    },
                );
                self.persist_cache(&cache).await;
                spec_json_out = Some(frag.spec_json.clone());
            }
            (spec_json_out, cache.observed_generation.clone())
            // lock dropped here
        };

        if let Some(spec_json) = spec_json_for_nwd {
            let spec = match serde_json::from_slice::<serde_json::Value>(&spec_json) {
                Ok(v) => v,
                Err(e) => {
                    warn!(
                        network_id = %inner.network_id,
                        error = %e,
                        fragment = %String::from_utf8_lossy(&spec_json),
                        "failed to parse network spec_json, falling back to defaults (bridge=br0, cidr=10.0.0.0/24)"
                    );
                    serde_json::Value::default()
                }
            };
            let bridge = spec
                .get("bridge_name")
                .and_then(|v| v.as_str())
                .unwrap_or("br0");
            let cidr = spec
                .get("cidr")
                .and_then(|v| v.as_str())
                .unwrap_or("10.0.0.0/24");
            let gateway = spec.get("gateway").and_then(|v| v.as_str()).unwrap_or("");
            let l2 = network_l2_from_fragment(&spec);

            let mut nwd = crate::daemon_clients::NwdClient::connect(&self.nwd_socket)
                .await
                .map_err(|e| Status::unavailable(format!("nwd unavailable: {}", e)))?;

            nwd.ensure_network_topology(
                &inner.network_id,
                bridge,
                cidr,
                gateway,
                l2.as_ref(),
                Some(&meta.operation_id),
            )
            .await
            .map_err(|e| Status::internal(format!("ensure_network_topology failed: {}", e)))?;

            if let Some(exposures) = spec.get("exposures").and_then(|v| v.as_array()) {
                for exp in exposures {
                    let eid = exp
                        .get("exposure_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let proto_str = exp
                        .get("protocol")
                        .and_then(|v| v.as_str())
                        .unwrap_or("tcp");
                    let ext_port = exp
                        .get("external_port")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as u32;
                    let tip = exp.get("target_ip").and_then(|v| v.as_str()).unwrap_or("");
                    let tport = exp.get("target_port").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                    let mode = exp.get("mode").and_then(|v| v.as_str()).unwrap_or("nat");
                    if !eid.is_empty() {
                        if let Err(e) = nwd
                            .expose_service(
                                &inner.network_id,
                                eid,
                                proto_str,
                                ext_port,
                                tip,
                                tport,
                                mode,
                                Some(&meta.operation_id),
                            )
                            .await
                        {
                            warn!(network_id = %inner.network_id, exposure_id = %eid, error = %e, "failed to expose service");
                        }
                    }
                }
            }

            // Firewall policy
            if let Some(rules) = spec.get("firewall_rules") {
                let fw_op_id = format!("{}-firewall", meta.operation_id);
                let policy_json = serde_json::to_vec(rules).unwrap_or_default();
                // #360: only dispatch a SEMANTICALLY non-empty ruleset —
                // nwd's engine engages default-deny even for an empty
                // ruleset, which would cut a rule-less network's guests
                // off entirely (including DHCP). #355 PR 3 note: the
                // core-managed paths no longer share this predicate —
                // they resolve the DP4 baseline for empty rulesets —
                // but the legacy path keeps the #360 skip (design §6:
                // legacy paths unchanged).
                if chv_common::firewall_ruleset_is_empty(&String::from_utf8_lossy(&policy_json)) {
                    warn!(network_id = %inner.network_id, "skipping empty firewall ruleset: applying it would engage default-deny with zero allows");
                } else if let Err(e) = nwd
                    .set_firewall_policy(&inner.network_id, "v1", policy_json, Some(&fw_op_id))
                    .await
                {
                    warn!(network_id = %inner.network_id, error = %e, "failed to set firewall policy");
                }
            }

            // NAT policy
            if spec
                .get("nat_enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                let nat_op_id = format!("{}-nat", meta.operation_id);
                let policy_json = spec
                    .get("nat_rules")
                    .map(|v| serde_json::to_vec(v).unwrap_or_default())
                    .unwrap_or_default();
                if let Err(e) = nwd
                    .set_nat_policy(&inner.network_id, "v1", policy_json, Some(&nat_op_id))
                    .await
                {
                    warn!(network_id = %inner.network_id, error = %e, "failed to set NAT policy");
                }
            }

            // DHCP scope
            if spec
                .get("dhcp_enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                if let Some(scope) = spec.get("dhcp_scope") {
                    let dhcp_op_id = format!("{}-dhcp", meta.operation_id);
                    let range_start = scope
                        .get("range_start")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let range_end = scope
                        .get("range_end")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let dns_servers: Vec<String> = scope
                        .get("dns_servers")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(String::from))
                                .collect()
                        })
                        .unwrap_or_default();
                    if let Err(e) = nwd
                        .ensure_dhcp_scope(
                            &inner.network_id,
                            cidr,
                            range_start,
                            range_end,
                            dns_servers,
                            Some(&dhcp_op_id),
                        )
                        .await
                    {
                        warn!(network_id = %inner.network_id, error = %e, "failed to ensure DHCP scope");
                    }
                }
            }

            // DNS scope
            if spec
                .get("dns_enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                if let Some(scope) = spec.get("dns_scope") {
                    let dns_op_id = format!("{}-dns", meta.operation_id);
                    let forwarders: Vec<String> = scope
                        .get("forwarders")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(String::from))
                                .collect()
                        })
                        .unwrap_or_default();
                    let static_records: std::collections::HashMap<String, String> = scope
                        .get("static_records")
                        .and_then(|v| v.as_object())
                        .map(|obj| {
                            obj.iter()
                                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                                .collect()
                        })
                        .unwrap_or_default();
                    if let Err(e) = nwd
                        .ensure_dns_scope(
                            &inner.network_id,
                            forwarders,
                            static_records,
                            Some(&dns_op_id),
                        )
                        .await
                    {
                        warn!(network_id = %inner.network_id, error = %e, "failed to ensure DNS scope");
                    }
                }
            }
        }
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "network desired state accepted".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn acknowledge_desired_state_version(
        &self,
        req: Request<proto::AcknowledgeDesiredStateVersionRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(
            &req.get_ref().node_id,
            "acknowledge_desired_state_version",
        )
        .await?;
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let cache = self.cache.lock().await;
        let observed = cache
            .get_generation(&inner.fragment_kind, &inner.fragment_id)
            .cloned()
            .unwrap_or_default();
        if observed != inner.observed_generation {
            return Err(Status::failed_precondition(format!(
                "generation mismatch: observed {}, got {}",
                observed, inner.observed_generation
            )));
        }
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: cache.observed_generation.clone(),
                error_code: "".to_string(),
                human_summary: "desired state version acknowledged".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }
}

/// Whether the Core journal already holds an operation under this id —
/// the task-identity probe for the #368 create-vs-redrive routing. A
/// missing operation is `false`; every other authority failure surfaces.
async fn journaled_operation_exists(
    authority: &cellhv_core_operations::AuthorityHandle,
    id: cellhv_core_types::OperationId,
) -> Result<bool, Status> {
    match authority.operation(id).await {
        Ok(_) => Ok(true),
        Err(cellhv_core_operations::AuthorityActorError::Service(err))
            if err.class() == cellhv_core_operations::ErrorClass::NotFound =>
        {
            Ok(false)
        }
        Err(e) => Err(map_authority_error(e)),
    }
}

/// #368 C1: submit a create re-drive through the Core requeue primitive
/// and build the legacy ack. This is also the replay path for a verbatim
/// retry of a re-drive task: the requeue's own idempotency key converges
/// on the one requeued operation instead of inserting another.
async fn dispatch_create_redrive(
    server: &AgentServer,
    authority: &cellhv_core_operations::AuthorityHandle,
    legacy_meta: &crate::legacy_core_adapter::LegacyRequestMeta,
    vm_id_str: &str,
    vm_id: &cellhv_core_types::VmId,
) -> Result<proto::AckResponse, Status> {
    // The requeue CASes the live row's version: read it, and let a raced
    // mutation surface as a retryable failed-precondition instead of
    // guessing.
    let live = authority
        .vm(vm_id.clone())
        .await
        .map_err(map_authority_error)?;
    let redrive = crate::legacy_core_adapter::adapt_legacy_create_redrive(
        legacy_meta,
        &legacy_meta.target_node_id,
        vm_id_str,
        live.resource_version,
    )
    .map_err(|e| Status::invalid_argument(e.to_string()))?;
    let accepted = authority
        .requeue_failed_create(redrive)
        .await
        .map_err(map_authority_error)?;
    let (status, error_code, human_summary) = core_accept_ack_result(authority, &accepted).await;
    Ok(proto::AckResponse {
        result: Some(proto::ResultMeta {
            operation_id: legacy_meta.operation_id.clone(),
            status,
            node_observed_generation: server.cache.lock().await.observed_generation.clone(),
            error_code,
            human_summary,
            receiver_url: String::new(),
        }),
    })
}

/// Maps a core-operation submit error into a gRPC [`Status`] for the legacy
/// lifecycle handlers.
///
/// Every legacy lifecycle handler (create_vm, start_vm, stop_vm, reboot_vm,
/// delete_vm) submits through [`cellhv_core_operations::AuthorityHandle`].
/// M2.1b metadata validation (empty `requested_by`, `request_unix_ms <= 0`)
/// surfaces as [`cellhv_core_operations::ErrorClass::Invalid`] here, so this
/// helper guarantees such validation errors are reported to legacy clients as
/// `invalid_argument` instead of a 500 for *every* lifecycle handler — not
/// just the ones that happen to carry the `Invalid` arm inline.
/// Build the source-side disk pre-copy config for a `MigrateVm` dispatch.
///
/// E09 (live-migration spec §5.5/§5.6, ADR-033 D-CL2): shared-storage mode
/// moves memory only. The destination already opened every volume standby
/// under its prepared ticket, so the source must not start stord's disk
/// migration — that would be a second transport over the same export.
/// `source_migration_with_disk_precopy` already skips its entire disk phase
/// for an empty volume list, so forcing `volumes`, `volume_authorizations`,
/// `dest_stord_endpoint`, and `pause_first` empty/false here is the
/// memory-only path. `local_precopy` (and `UNSPECIFIED`) is unchanged.
fn build_source_disk_config(
    config: Option<&proto::MigrationConfig>,
    attached_volumes: Vec<crate::migration::MigrationVolume>,
    dest_host: &str,
    stord_socket: std::path::PathBuf,
    allow_insecure_unauthenticated: bool,
) -> crate::migration::DiskPrecopyConfig {
    let shared_storage = config
        .is_some_and(|config| config.mode == proto::MigrationMode::SharedStorageMemory as i32);
    let (volumes, dest_stord_endpoint, volume_authorizations) = if shared_storage {
        (Vec::new(), String::new(), std::collections::HashMap::new())
    } else {
        (
            attached_volumes,
            format!("https://{}:50052", dest_host),
            config
                .map(|config| {
                    config
                        .volume_authorizations
                        .iter()
                        .filter(|auth| !auth.token.is_empty())
                        .map(|auth| (auth.volume_id.clone(), auth.token.clone()))
                        .collect()
                })
                .unwrap_or_default(),
        )
    };
    crate::migration::DiskPrecopyConfig {
        stord_socket,
        dest_stord_endpoint,
        volumes,
        volume_authorizations,
        allow_insecure_unauthenticated,
        // Issue #394 Option C: the operator's opt-in stop-the-world mode is
        // a local-pre-copy concept; shared mode is never pause-first.
        pause_first: !shared_storage && config.is_some_and(|config| config.pause_first),
    }
}

/// M6a: translate a Core acceptance into the legacy AckResponse fields for
/// the submit-only lifecycle verbs.
///
/// These handlers report the acceptance, not the executor outcome: a first
/// submit is `Accepted`/`Running` (or already `Succeeded`), so `"ok"` is the
/// truthful accept ack the control plane expects from this family. An
/// idempotent REPLAY can, however, return an operation that is already
/// terminally `Failed`/`Unsupported`; acking `"ok"` there would report a
/// success the Core journal does not claim. Such a replay returns a non-ok
/// status plus the journaled error code and message so the CP records the
/// terminal failure instead of a false success.
async fn core_accept_ack_result(
    authority: &cellhv_core_operations::AuthorityHandle,
    accepted: &cellhv_core_operations::AcceptedOperation,
) -> (String, String, String) {
    use cellhv_core_types::OperationStatus;
    let terminal_failure = matches!(
        accepted.operation.status,
        OperationStatus::Failed | OperationStatus::Unsupported
    );
    if !terminal_failure {
        return (
            chv_common::ACK_STATUS_OK.to_string(),
            String::new(),
            format!("{:?}", accepted.disposition),
        );
    }

    let (code, reason) = core_terminal_failure_details(authority, accepted).await;
    (
        chv_common::ACK_STATUS_FAILED.to_string(),
        code,
        format!(
            "core operation {} is terminally {:?}: {}",
            accepted.operation.id, accepted.operation.status, reason
        ),
    )
}

/// Translate a Core acceptance for the executor-backed handlers whose ack
/// reports the execution outcome: `snapshot_volume`, `clone_volume`,
/// `snapshot_vm`, and explicit `stop_vm` (#1079).
///
/// `authority.submit` only journals the command; the Core executor applies it
/// asynchronously. Acking `"ok"` for a merely `Accepted`/`Running` row would
/// tell the control plane the operation succeeded before the executor ran —
/// exactly the E04 defect where a refused snapshot (`SNAPSHOT_IN_USE`) was
/// recorded as CP `Succeeded`. An explicit stop has the same requirement: a
/// `--no-shutdown` VMM is still alive until the executor tears it down. This
/// variant therefore reports:
///
/// * `Succeeded` → `"ok"`;
/// * `Accepted`/`Running` → `"in_progress"`, so the control plane re-dispatches
///   the same operation id on a short cadence; the Core store replays the
///   existing journal row (it never re-executes) until a terminal status is
///   observed;
/// * `Failed`/`Unsupported` → `"failed"` plus the journaled typed code.
async fn core_accept_ack_result_wait_for_terminal(
    authority: &cellhv_core_operations::AuthorityHandle,
    accepted: &cellhv_core_operations::AcceptedOperation,
) -> (String, String, String) {
    use cellhv_core_types::OperationStatus;
    match accepted.operation.status {
        OperationStatus::Succeeded => (
            chv_common::ACK_STATUS_OK.to_string(),
            String::new(),
            format!("core operation {} succeeded", accepted.operation.id),
        ),
        OperationStatus::Failed | OperationStatus::Unsupported => {
            let (code, reason) = core_terminal_failure_details(authority, accepted).await;
            (
                chv_common::ACK_STATUS_FAILED.to_string(),
                code,
                format!(
                    "core operation {} is terminally {:?}: {}",
                    accepted.operation.id, accepted.operation.status, reason
                ),
            )
        }
        OperationStatus::Accepted | OperationStatus::Running => (
            chv_common::ACK_STATUS_IN_PROGRESS.to_string(),
            String::new(),
            format!(
                "core operation {} is {:?}; the executor has not reached a terminal state",
                accepted.operation.id, accepted.operation.status
            ),
        ),
    }
}

/// Build the legacy ack tuple from an already-journaled Core operation row.
/// Used by replay paths that bypass a second `submit` after reading the
/// durable row, so the ack still reflects the journal's terminal/non-terminal
/// state instead of assuming acceptance equals success.
fn core_journal_entry_ack(
    entry: &cellhv_core_operations::OperationJournalEntry,
) -> (String, String, String) {
    use cellhv_core_types::OperationStatus;
    match entry.operation.status {
        OperationStatus::Succeeded => (
            chv_common::ACK_STATUS_OK.to_string(),
            String::new(),
            format!("core operation {} succeeded", entry.operation.id),
        ),
        OperationStatus::Failed | OperationStatus::Unsupported => {
            let (code, reason) = core_terminal_failure_details_from_entry(entry);
            (
                chv_common::ACK_STATUS_FAILED.to_string(),
                code,
                format!(
                    "core operation {} is terminally {:?}: {}",
                    entry.operation.id, entry.operation.status, reason
                ),
            )
        }
        OperationStatus::Accepted | OperationStatus::Running => (
            chv_common::ACK_STATUS_IN_PROGRESS.to_string(),
            String::new(),
            format!(
                "core operation {} is {:?}; the executor has not reached a terminal state",
                entry.operation.id, entry.operation.status
            ),
        ),
    }
}

/// Replay an already-journaled legacy UpdateVm task without reconstructing it
/// from the live VM row (which may have advanced past the original target).
/// `validate_target` compares the incoming retry payload against the
/// journaled target so a changed payload under the same operation id is
/// rejected rather than silently treated as an idempotent replay.
#[allow(clippy::too_many_arguments)]
async fn try_replay_core_update_ack(
    authority: &cellhv_core_operations::AuthorityHandle,
    meta: &proto::RequestMeta,
    node_id: &str,
    vm_id: &cellhv_core_types::VmId,
    legacy_meta: &crate::legacy_core_adapter::LegacyRequestMeta,
    generation: u64,
    observed_generation: &str,
    validate_target: impl FnOnce(&cellhv_core_types::VmDefinition) -> Result<(), ChvError>,
) -> Result<Option<proto::AckResponse>, Status> {
    let derived =
        crate::legacy_core_adapter::legacy_operation_id(node_id, vm_id, &legacy_meta.operation_id)
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
    let entry = match authority.operation(derived).await {
        Ok(entry) => entry,
        Err(cellhv_core_operations::AuthorityActorError::Service(err))
            if err.class() == cellhv_core_operations::ErrorClass::NotFound =>
        {
            return Ok(None);
        }
        Err(error) => return Err(map_authority_error(error)),
    };
    if entry.operation.kind != cellhv_core_types::OperationKind::UpdateVm
        || entry.operation.subject != cellhv_core_types::OperationSubject::Vm(vm_id.clone())
    {
        return Err(Status::failed_precondition(
            "operation id is already journaled for a different Core operation",
        ));
    }
    let metadata = entry
        .request_metadata
        .as_ref()
        .ok_or_else(|| Status::internal("journaled operation has no request metadata"))?;
    if metadata.external_operation_id != meta.operation_id
        || metadata.legacy_generation != Some(generation)
    {
        return Err(Status::failed_precondition(
            "operation id is already journaled with a different legacy identity",
        ));
    }
    let envelope = cellhv_core_operations::CanonicalRequest::try_from_value(&entry.request)
        .map_err(|error| Status::internal(format!("journaled request is malformed: {error}")))?
        .ok_or_else(|| Status::internal("journaled request is not a canonical envelope"))?;
    let cellhv_core_operations::MutationCommand::UpdateVm {
        definition: journaled,
    } = envelope.command
    else {
        return Err(Status::internal(
            "journaled UpdateVm operation carries a different command",
        ));
    };
    validate_target(&journaled).map_err(|error| {
        Status::invalid_argument(format!(
            "retry payload does not match the journaled update: {error}"
        ))
    })?;
    let (status, error_code, human_summary) = core_journal_entry_ack(&entry);
    Ok(Some(proto::AckResponse {
        result: Some(proto::ResultMeta {
            operation_id: meta.operation_id.clone(),
            status,
            node_observed_generation: observed_generation.to_owned(),
            error_code,
            human_summary,
            receiver_url: String::new(),
        }),
    }))
}

/// Read the journaled terminal failure code/reason for an accepted operation
/// that the Core store already reports `Failed`/`Unsupported`.
async fn core_terminal_failure_details(
    authority: &cellhv_core_operations::AuthorityHandle,
    accepted: &cellhv_core_operations::AcceptedOperation,
) -> (String, String) {
    match authority.operation(accepted.operation.id.clone()).await {
        Ok(entry) => core_terminal_failure_details_from_entry(&entry),
        Err(_) => (
            "CORE_OPERATION_FAILED".to_string(),
            "core operation is terminal".to_string(),
        ),
    }
}

/// Extract the terminal failure code/reason from an already-read journal row.
///
/// This is the single extraction used by both the terminal ack path and the
/// #947 status read, so a missing or malformed `error` body yields the same
/// deterministic fallback on both surfaces (a terminal failure is never
/// reported as success).
fn core_terminal_failure_details_from_entry(
    entry: &cellhv_core_operations::OperationJournalEntry,
) -> (String, String) {
    let code = entry
        .error
        .as_ref()
        .and_then(|error| error.get("code"))
        .and_then(|value| value.as_str())
        .unwrap_or("CORE_OPERATION_FAILED")
        .to_string();
    let reason = entry
        .error
        .as_ref()
        .and_then(|error| error.get("reason"))
        .and_then(|value| value.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| "core operation is terminal".to_string());
    (code, reason)
}

/// Map a stored Core journal status (plus the durable restart-interruption
/// marker) to the #947 read-only observation state.
///
/// This is the single state mapping used by `GetOperationStatus`. It is total
/// over [`cellhv_core_types::OperationStatus`], so the wire-only
/// `CORE_OPERATION_STATE_UNSPECIFIED` value is never produced from a stored
/// row — a defensive value the control plane must keep treating as
/// non-terminal.
fn core_operation_state_for(
    status: cellhv_core_types::OperationStatus,
    restart_interrupted: bool,
) -> proto::CoreOperationState {
    use cellhv_core_types::OperationStatus;
    match status {
        OperationStatus::Accepted => proto::CoreOperationState::Accepted,
        OperationStatus::Running if restart_interrupted => {
            proto::CoreOperationState::InspectRequired
        }
        OperationStatus::Running => proto::CoreOperationState::Running,
        OperationStatus::Succeeded => proto::CoreOperationState::Succeeded,
        OperationStatus::Failed => proto::CoreOperationState::Failed,
        OperationStatus::Unsupported => proto::CoreOperationState::Unsupported,
    }
}

/// #1032: the legacy direct create/start surfaces answer with a tonic
/// `Status`, which cannot carry the Core typed code. Keep the existing
/// `Internal` class (the legacy control-plane path terminalises on it) but
/// prefix the human-readable Display with the stable error code, so a
/// `BOOT_DID_NOT_EXECUTE` failure is greppable and the log/status agree.
fn legacy_effector_error_status(error: &ChvError) -> Status {
    Status::internal(format!("{}: {}", error.error_code(), error))
}

fn map_authority_error(e: cellhv_core_operations::AuthorityActorError) -> Status {
    match e {
        cellhv_core_operations::AuthorityActorError::Service(err) => {
            // #801: the acceptance fence's refusal is deterministic — the
            // offered generation is below the journal high-water — so tag
            // it with a machine-readable reason. Every other precondition
            // ("create is still in flight", cache lag) stays an untagged
            // `failed_precondition`, which the control plane keeps
            // retrying.
            if err.is_stale_generation() {
                let mut status = Status::failed_precondition(err.to_string());
                status.metadata_mut().insert(
                    REFUSAL_REASON_METADATA_KEY,
                    tonic::metadata::MetadataValue::from_static(STALE_GENERATION_REFUSAL),
                );
                return status;
            }
            match err.class() {
                cellhv_core_operations::ErrorClass::Invalid => {
                    Status::invalid_argument(err.to_string())
                }
                cellhv_core_operations::ErrorClass::NotFound => Status::not_found(err.to_string()),
                cellhv_core_operations::ErrorClass::Conflict => {
                    Status::already_exists(err.to_string())
                }
                cellhv_core_operations::ErrorClass::Precondition => {
                    Status::failed_precondition(err.to_string())
                }
                _ => Status::internal(err.to_string()),
            }
        }

        // The actor is draining (shutdown) or its queue is gone: the caller
        // resolved ambiguity by retrying the same idempotent request, so
        // surface retryability instead of a 500.
        cellhv_core_operations::AuthorityActorError::Unavailable => {
            Status::unavailable("core authority is shutting down; retry the idempotent request")
        }
        _ => Status::internal(e.to_string()),
    }
}

/// Whether a stord close error says the session is already gone.
///
/// `check_stord_result` maps an in-band `NOT_FOUND` to
/// `BackendUnavailable { reason: "stord close_volume failed (code NOT_FOUND):
/// ..." }`. The destroy path and reconcile's attachment repair treat that as
/// "already gone" rather than a failure: the session this agent wanted to
/// close does not exist, so the lease may be released. Any other error keeps
/// the handle and the lease.
fn stord_session_already_gone(error: &ChvError) -> bool {
    matches!(
        error,
        ChvError::BackendUnavailable { reason, .. } if reason.contains("(code NOT_FOUND)")
    )
}

/// #978: map a typed stord copy refusal to the legacy ack's non-ok
/// `ResultMeta`.
///
/// The legacy `prepare_*`/`restore_snapshot`/`delete_snapshot` wrappers now
/// surface an in-band refusal as a typed [`ChvError`]. The legacy
/// snapshot/clone/restore/delete handlers must report that refusal instead of
/// hardcoding `ok`, or the control plane ends the operation `Succeeded` while
/// the copy never happened. The non-ok status is the agent-ack contract's
/// [`chv_common::ACK_STATUS_FAILED`]; `"error"` is the generic `ChvError`
/// status and is not part of that vocabulary. `BackendUnavailable` and
/// `Internal` return `None` and keep today's gRPC status: they are
/// transport/RPC failures where retrying on the dispatch curve is right and
/// there is no trustworthy typed refusal to report. Since #981 the only
/// retryable stord in-band codes (`BACKEND_UNAVAILABLE`/`IO_ERROR`) map to
/// `BackendUnavailable`; every other unknown in-band code is a terminal
/// `InvalidArgument` here, not a retry-transport error.
fn typed_refusal_meta(
    operation_id: &str,
    observed_generation: String,
    error: &ChvError,
) -> Option<proto::ResultMeta> {
    if matches!(
        error,
        ChvError::BackendUnavailable { .. } | ChvError::Internal { .. }
    ) {
        return None;
    }
    let (_, error_code, human_summary) = error.to_result_fields();
    Some(proto::ResultMeta {
        operation_id: operation_id.to_string(),
        status: chv_common::ACK_STATUS_FAILED.to_string(),
        node_observed_generation: observed_generation,
        error_code: error_code.to_string(),
        human_summary,
        receiver_url: String::new(),
    })
}

/// #1005: refuse a generation-1 legacy create whose declared boot-disk
/// capacity is smaller than the seed image will occupy once materialised.
///
/// The rule is deliberately the SAME helper (and message) the stord
/// materialisation guard uses ([`chv_hypervisor_api::seed::seed_materialized_len`]
/// plus the comparison in `LocalFileBackend::open`), so the accept-time
/// preflight and the reconcile-time guard cannot drift. A qcow2 seed needs
/// `qemu-img` (`qemu-utils`, already a stord dependency); a raw seed is
/// stat-only. Callers run this under `spawn_blocking`.
///
/// The check mirrors the backend's **destination** condition as well: stord
/// only applies the seed guard when the volume's artifact does not exist yet
/// (`LocalFileBackend::open` seeds only `!path_exists`). An already-populated
/// volume attached while a retrying create awaits dispatch must therefore not
/// be compared against the VM seed — the backend would leave it untouched.
/// Locators are resolved with the same helper reconcile uses; only the local
/// carrier and the nfs class seed at all (lvm rejects `seed_from` outright).
/// A destination created between this check and the reconciler's open is
/// caught by the backend guard itself, so the residual race degrades to the
/// pre-fix reconcile behaviour rather than a false refusal.
///
/// The check is narrow by design: no seed path, no disk that declares
/// `size_bytes`, or a missing seed file returns `Ok(())` and leaves today's
/// behaviour unchanged (`seed_missing` remains a reconcile-time `NotFound`).
/// A malformed fragment, or one whose locators do not resolve, is likewise
/// left to the reconciler rather than turning this preflight into a new
/// refusal class. An unreadable or unparseable seed image is
/// `BackendUnavailable`, which the caller keeps as a gRPC status so the
/// dispatch stays on its existing retry class.
fn preflight_legacy_create_seed_capacity(
    spec_json: &[u8],
    runtime_dir: &std::path::Path,
    vm_id: &str,
) -> Result<(), ChvError> {
    let Ok(spec) = crate::spec::VmSpec::from_json(std::str::from_utf8(spec_json).unwrap_or(""))
    else {
        return Ok(());
    };
    let Some(seed_path) = spec
        .disk_seed_path
        .as_deref()
        .filter(|path| !path.is_empty())
    else {
        return Ok(());
    };
    if !spec.disks.iter().any(|disk| disk.size_bytes.is_some()) {
        return Ok(());
    }
    let seed_path = std::path::Path::new(seed_path);
    if !seed_path.exists() {
        return Ok(());
    }
    // Resolve the destinations exactly like reconcile's open plans. If any
    // locator is invalid, leave the refusal to the reconciler (today's
    // behaviour) instead of introducing an accept-time error class here.
    let vm_dir = crate::reconcile::vm_runtime_dir(runtime_dir, vm_id);
    let Ok(plans) = crate::spec::preflight_disk_opens(&spec.disks, "", |volume_id| {
        vm_dir
            .join(format!("{}.img", volume_id))
            .to_string_lossy()
            .into_owned()
    }) else {
        return Ok(());
    };
    // Collect the capacities that will actually be materialised before
    // inspecting the seed: when every artifact already exists (or no class
    // seeds), stord never reads the seed, so a qcow2 probe failure must not
    // abort a create the backend would complete.
    let mut materialising = Vec::new();
    for (disk, plan) in spec.disks.iter().zip(plans.iter()) {
        let Some(size_bytes) = disk.size_bytes else {
            continue;
        };
        // Only carriers that seed a fresh destination apply the guard.
        if plan.backend_class != "local" && plan.backend_class != "nfs" {
            continue;
        }
        if std::path::Path::new(&plan.locator).exists() {
            continue;
        }
        materialising.push(size_bytes);
    }
    if materialising.is_empty() {
        return Ok(());
    }
    let seed_len = chv_hypervisor_api::seed::seed_materialized_len(seed_path)?;
    for size_bytes in materialising {
        if seed_len > size_bytes {
            return Err(ChvError::InvalidArgument {
                field: "size_bytes".to_string(),
                reason: format!(
                    "requested size_bytes {size_bytes} is smaller than the materialized seed image {seed_len} bytes ({}); refusing to materialize more than the recorded capacity",
                    seed_path.display()
                ),
            });
        }
    }
    Ok(())
}

/// True when a control plane opted this legacy-copy dispatch into terminal
/// replay (#959). See [`chv_common::LEGACY_COPY_REPLAY_METADATA_KEY`].
///
/// Marker absent is the pre-#959 control plane: a first dispatch is
/// byte-identical to before, `SnapshotVolume`/`CloneVolume` still suppress a
/// concurrent duplicate, and a completed operation is not replayed.
/// `RestoreVolume` is different — without the marker it bypasses the fence
/// entirely so an old CP keeps the exact pre-#959 restore path (see the
/// `restore_volume` handler).
fn legacy_copy_replay_requested<T>(request: &tonic::Request<T>) -> bool {
    request
        .metadata()
        .get(chv_common::LEGACY_COPY_REPLAY_METADATA_KEY)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == "1")
}

/// The `in_progress` ack the fence returns when it refuses to start a second
/// concurrent copy. This is the existing ack vocabulary (the same status the
/// Core-managed execution path returns), not a new failure spelling; the CP
/// already treats it as a retryable observation.
fn legacy_copy_in_progress_meta(
    operation_id: &str,
    observed_generation: String,
    reason: crate::legacy_copy_replay::BusyReason,
) -> proto::ResultMeta {
    proto::ResultMeta {
        operation_id: operation_id.to_string(),
        status: chv_common::ACK_STATUS_IN_PROGRESS.to_string(),
        node_observed_generation: observed_generation,
        error_code: String::new(),
        human_summary: reason.summary().to_string(),
        receiver_url: String::new(),
    }
}

/// Maps a control-plane `FabricPlan` (chv.controlplane.node.v1) to the nwd
/// `FabricPlan` (chv.node.nwd.v1) for the update_overlay relay, field by
/// field including every peer (ADR-021 plan carriage).
fn fabric_plan_to_nwd(plan: &proto::FabricPlan) -> chv_nwd_api::chv_nwd_api::FabricPlan {
    chv_nwd_api::chv_nwd_api::FabricPlan {
        fabric_domain_id: plan.fabric_domain_id.clone(),
        local_host_id: plan.local_host_id.clone(),
        local_fabric_ip: plan.local_fabric_ip.clone(),
        tenant_mtu: plan.tenant_mtu,
        fabric_mtu: plan.fabric_mtu,
        binding_generation: plan.binding_generation,
        plan_generation: plan.plan_generation,
        peers: plan
            .peers
            .iter()
            .map(|peer| chv_nwd_api::chv_nwd_api::FabricPeer {
                node_id: peer.node_id.clone(),
                public_key: peer.public_key.clone(),
                underlay_endpoint: peer.underlay_endpoint.clone(),
                fabric_ip: peer.fabric_ip.clone(),
            })
            .collect(),
    }
}

/// Bound on the post-submit wait for a core-managed attach/detach to reach a
/// terminal journal state (B1). Deliberately below the control plane's 30 s
/// dispatch timeout so the timeout arm is returned as a retryable status
/// instead of racing the transport deadline.
const CORE_TOPOLOGY_TERMINAL_WAIT: Duration = Duration::from_secs(20);
/// Initial poll cadence while waiting for the executor's terminal journal
/// state. Doubles up to [`CORE_TOPOLOGY_MAX_POLL_INTERVAL`] so a 20 s wait
/// costs tens of reads instead of hundreds, without delaying the common
/// fast-executor case.
const CORE_TOPOLOGY_POLL_INTERVAL: Duration = Duration::from_millis(25);
/// Upper bound on the poll cadence.
const CORE_TOPOLOGY_MAX_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// The outcome an attach/detach handler reports for a core-managed operation.
struct CoreTopologyOutcome {
    status: String,
    error_code: String,
    human_summary: String,
}

/// B1: `authority.submit` only accepts the mutation; the executor applies it
/// asynchronously. Reporting `"ok"` at accept time would tell the control
/// plane an attach/detach succeeded before the disk was hot-plugged (or even
/// after the executor terminally refused it). Wait, bounded, for the journal
/// row to become terminal and report the real outcome:
///
/// * `Succeeded` → `"ok"`;
/// * `Failed`/`Unsupported` → that status plus the journaled typed code
///   (`{"code": …}`) in `error_code`, which the control plane persists as the
///   operation's machine-readable cause;
/// * still accepted/running at the deadline → a distinct retryable,
///   **non-terminal** [`ChvError::CoreOperationPending`] (`FAILED_PRECONDITION`
///   with the pending marker). The control plane must treat it as "not finished
///   yet" and keep observing/re-dispatching the same operation id, never as an
///   `AGENT_REJECTED` refusal — the Core operation may still complete;
/// * an unreadable journal row → a retryable `unavailable`, which is a genuine
///   agent-side failure, so the control plane re-dispatches the same operation
///   id (a terminal journal row replays, it does not re-execute).
async fn await_core_topology_outcome(
    authority: &cellhv_core_operations::AuthorityHandle,
    id: &cellhv_core_types::OperationId,
) -> Result<CoreTopologyOutcome, Status> {
    use cellhv_core_types::OperationStatus;

    let operation_id = id.as_str();
    // Use tokio's clock so the bounded wait is testable with paused time; it
    // is a monotonic wrapper over the wall clock in production.
    let deadline = tokio::time::Instant::now() + CORE_TOPOLOGY_TERMINAL_WAIT;
    let mut poll_interval = CORE_TOPOLOGY_POLL_INTERVAL;
    loop {
        let entry = authority.operation(id.clone()).await.map_err(|error| {
            // Fail closed and let the control plane retry: a journal row this
            // process cannot read is not evidence of success.
            Status::unavailable(format!(
                "core operation {operation_id} state unavailable: {error}"
            ))
        })?;
        match entry.operation.status {
            OperationStatus::Succeeded => {
                return Ok(CoreTopologyOutcome {
                    status: "ok".to_string(),
                    error_code: String::new(),
                    human_summary: format!("core operation {operation_id} succeeded"),
                });
            }
            OperationStatus::Failed | OperationStatus::Unsupported => {
                let status_word = if entry.operation.status == OperationStatus::Unsupported {
                    "unsupported"
                } else {
                    "failed"
                };
                let code = entry
                    .error
                    .as_ref()
                    .and_then(|error| error.get("code"))
                    .and_then(|code| code.as_str())
                    .unwrap_or(match entry.operation.status {
                        OperationStatus::Unsupported => "UNSUPPORTED",
                        _ => "INTERNAL",
                    })
                    .to_string();
                return Ok(CoreTopologyOutcome {
                    status: status_word.to_string(),
                    error_code: code.clone(),
                    human_summary: format!(
                        "core operation {operation_id} terminally {status_word} ({code})"
                    ),
                });
            }
            OperationStatus::Accepted | OperationStatus::Running => {}
        }
        if tokio::time::Instant::now() >= deadline {
            // #951: the op is still accepted/running, not rejected. Report a
            // dedicated retryable class so the control plane keeps observing
            // instead of writing a terminal `Failed/AGENT_REJECTED` row.
            return Err(ChvError::CoreOperationPending {
                operation_id: operation_id.to_string(),
                waited_secs: CORE_TOPOLOGY_TERMINAL_WAIT.as_secs(),
            }
            .into());
        }
        tokio::time::sleep(poll_interval).await;
        poll_interval = (poll_interval * 2).min(CORE_TOPOLOGY_MAX_POLL_INTERVAL);
    }
}

/// Resolves the current core-journal version of a VM for an expected-version
/// CAS. The authority error is mapped by class: a VM unknown to the core
/// journal is a `not_found`, an authority outage is `unavailable`, and
/// internal authority failures are `internal` — never a silently guessed
/// version 1, which would turn an authority outage into a misleading
/// stale-version rejection.
async fn authority_vm_version_or_status(
    authority: &cellhv_core_operations::AuthorityHandle,
    vm_id: cellhv_core_types::VmId,
) -> Result<cellhv_core_types::ResourceVersion, Status> {
    match authority.vm(vm_id.clone()).await {
        Ok(vm) => Ok(vm.resource_version),
        Err(error) => Err(map_authority_error(error)),
    }
}

/// B1 replay: a retried legacy dispatch derives the same durable Core
/// operation id. Because the first accept advanced the VM version, re-reading
/// the live version would change the idempotency fingerprint and the retry
/// would be refused as `IdempotencyConflict` (then `AGENT_REJECTED` /
/// `DISPATCH_FAILED`). Prefer the expected version recorded in the
/// already-journaled request; only a first arrival reads the live version. A
/// genuinely different payload under the same operation id still conflicts
/// because the fingerprint covers the command.
async fn legacy_expected_core_version(
    authority: &cellhv_core_operations::AuthorityHandle,
    node_id: &str,
    vm_id: &cellhv_core_types::VmId,
    operation_id: &str,
) -> Result<cellhv_core_types::ResourceVersion, Status> {
    let derived = crate::legacy_core_adapter::legacy_operation_id(node_id, vm_id, operation_id)
        .map_err(|error| Status::invalid_argument(error.to_string()))?;
    if let Ok(entry) = authority.operation(derived).await {
        if let Some(version) = entry
            .request
            .get("expected_vm_version")
            .and_then(|value| value.as_u64())
            .and_then(|value| cellhv_core_types::ResourceVersion::new(value).ok())
        {
            return Ok(version);
        }
    }
    authority_vm_version_or_status(authority, vm_id.clone()).await
}

#[tonic::async_trait]
impl proto::lifecycle_service_server::LifecycleService for AgentServer {
    async fn create_vm(
        &self,
        req: Request<proto::CreateVmRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "create_vm")
            .await?;
        if let Some(ref authority) = self.core_authority {
            let inner = req.into_inner();
            let meta = inner
                .meta
                .as_ref()
                .ok_or_else(|| Status::invalid_argument("missing meta"))?;
            let vm = inner
                .vm
                .as_ref()
                .ok_or_else(|| Status::invalid_argument("missing vm"))?;
            let legacy_meta = crate::legacy_core_adapter::LegacyRequestMeta {
                operation_id: meta.operation_id.clone(),
                requested_by: meta.requested_by.clone(),
                target_node_id: meta.target_node_id.clone(),
                desired_state_version: meta.desired_state_version.clone(),
                request_unix_ms: meta.request_unix_ms,
            };
            let spec =
                crate::spec::VmSpec::from_json(std::str::from_utf8(&vm.vm_spec_json).unwrap_or(""))
                    .map_err(|e| {
                        Status::invalid_argument(format!("invalid vm_spec_json: {}", e))
                    })?;
            let intent = crate::legacy_core_adapter::adapt_legacy_vm_mutation(
                &legacy_meta,
                &meta.target_node_id,
                crate::legacy_core_adapter::LegacyVmMutation::Create {
                    vm_id: vm.vm_id.clone(),
                    spec: Box::new(spec),
                },
                cellhv_core_types::ResourceVersion::ONE,
            )
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
            let accepted = authority
                .submit(intent.submission)
                .await
                .map_err(map_authority_error)?;
            let (status, error_code, human_summary) =
                core_accept_ack_result(authority, &accepted).await;
            return Ok(Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: meta.operation_id.clone(),
                    status,
                    node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                    error_code,
                    human_summary,
                    receiver_url: String::new(),
                }),
            }));
        }

        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let vm = inner
            .vm
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing vm"))?;
        {
            let cache = self.cache.lock().await;
            ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &vm.vm_id)
                .map_err(|e| Status::failed_precondition(e.to_string()))?;
            let node_state = cache
                .node_state
                .parse::<crate::state_machine::NodeState>()
                .unwrap_or(crate::state_machine::NodeState::Bootstrapping);
            if node_state != crate::state_machine::NodeState::TenantReady {
                return Err(Status::failed_precondition(format!(
                    "node not schedulable: {}",
                    cache.node_state
                )));
            }
            if cache.connectivity_state == crate::connectivity::ConnectivityState::Disconnected {
                return Err(Status::failed_precondition(
                    "control plane unreachable — VM creation denied to prevent split-brain",
                ));
            }
        }
        let vm_spec =
            crate::spec::VmSpec::from_json(std::str::from_utf8(&vm.vm_spec_json).unwrap_or(""))
                .map_err(|e| Status::invalid_argument(format!("invalid vm_spec_json: {}", e)))?;
        vm_spec
            .validate()
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
        let op_id = meta.operation_id.as_str();
        let mut disks = Vec::new();
        let mut prepared = PreparedVolumes::new();
        prepared.bind(
            &self.cache,
            None,
            None,
            self.volume_leases.as_ref(),
            &vm.vm_id,
            op_id,
            REASON_VM_DELETE,
        );
        // Validate every disk before contacting stord or opening anything: a
        // later disk's refusal must leave no earlier session or lease behind.
        let open_plans = crate::spec::preflight_disk_opens(
            &vm_spec.disks,
            self.stord_backend.volume_group(),
            |volume_id| format!("{}.img", volume_id),
        )
        .map_err(|e| Status::invalid_argument(e.to_string()))?;
        let mut stord_client: Option<crate::daemon_clients::StordClient> = None;
        if !vm_spec.disks.is_empty() {
            let mut stord = crate::daemon_clients::StordClient::connect(&self.stord_socket)
                .await
                .map_err(|e| Status::unavailable(format!("stord unavailable: {}", e)))?;
            prepared.bind(
                &self.cache,
                Some(&stord),
                None,
                self.volume_leases.as_ref(),
                &vm.vm_id,
                op_id,
                REASON_VM_DELETE,
            );
            for (disk, plan) in vm_spec.disks.iter().zip(open_plans) {
                let backend_class = plan.backend_class.as_str();
                let options = plan.options;
                let locator = plan.locator;
                // E09: a migration destination's prepared disk is opened
                // standby under a non-writable ticket; every other disk keeps
                // the E07.3 acquire-before-open write path.
                let handoff_prepare = match disk.handoff_prepare() {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        prepared
                            .unwind(UnwindContext {
                                stord: Some(&mut stord),
                                nwd: None,
                                cache: &self.cache,
                                leases: self.volume_leases.as_ref(),
                                vm_id: &vm.vm_id,
                                operation_id: op_id,
                                reason: REASON_VM_DELETE,
                            })
                            .await;
                        self.persist_cache_after_unwind().await;
                        return Err(Status::invalid_argument(error.to_string()));
                    }
                };
                // E07.3: acquire the CP grant BEFORE stord is contacted. A
                // refusal or an unreachable CP returns here, so no open (and
                // no volume create) happens for a class-`nfs` disk. E09: a
                // prepared disk acquires only the destination ticket and
                // opens with no lease at all.
                let lease = if handoff_prepare {
                    let manager = match self.volume_leases.as_ref() {
                        Some(manager) => manager,
                        None => {
                            prepared
                                .unwind(UnwindContext {
                                    stord: Some(&mut stord),
                                    nwd: None,
                                    cache: &self.cache,
                                    leases: self.volume_leases.as_ref(),
                                    vm_id: &vm.vm_id,
                                    operation_id: op_id,
                                    reason: REASON_VM_DELETE,
                                })
                                .await;
                            self.persist_cache_after_unwind().await;
                            return Err(Status::unavailable(
                                "class nfs standby open requires a volume lease authority, and \
                                 none is configured",
                            ));
                        }
                    };
                    if let Err(error) = manager
                        .acquire_handoff_prepare_with_options(
                            &disk.volume_id,
                            backend_class,
                            &locator,
                            &options,
                            op_id,
                        )
                        .await
                    {
                        prepared
                            .unwind(UnwindContext {
                                stord: Some(&mut stord),
                                nwd: None,
                                cache: &self.cache,
                                leases: self.volume_leases.as_ref(),
                                vm_id: &vm.vm_id,
                                operation_id: op_id,
                                reason: REASON_VM_DELETE,
                            })
                            .await;
                        self.persist_cache_after_unwind().await;
                        return Err(Status::from(error));
                    }
                    // A prepared disk has no write grant: record it as such
                    // so the unwind releases only the ticket after a
                    // confirmed close, never pretending a write lease exists.
                    prepared.record_prepared(&disk.volume_id, backend_class, &locator);
                    None
                } else {
                    let lease = match self
                        .lease_for_open(
                            &disk.volume_id,
                            backend_class,
                            &locator,
                            &options,
                            op_id,
                            disk.read_only,
                        )
                        .await
                    {
                        Ok(lease) => lease,
                        Err(status) => {
                            // A later disk's refusal must not strand the
                            // volumes already opened for this VM.
                            prepared
                                .unwind(UnwindContext {
                                    stord: Some(&mut stord),
                                    nwd: None,
                                    cache: &self.cache,
                                    leases: self.volume_leases.as_ref(),
                                    vm_id: &vm.vm_id,
                                    operation_id: op_id,
                                    reason: REASON_VM_DELETE,
                                })
                                .await;
                            self.persist_cache_after_unwind().await;
                            return Err(status);
                        }
                    };
                    prepared.record_grant(
                        &disk.volume_id,
                        lease.as_ref().map(|grant| grant.lease_epoch),
                        backend_class,
                        &locator,
                    );
                    lease
                };
                let open_result = if options.is_empty() {
                    stord
                        .open_volume(
                            &disk.volume_id,
                            // #379 PR 1 (A10): the class value from the disk
                            // spec instead of the inline "local" literal
                            // (absent → local).
                            backend_class,
                            &locator,
                            lease,
                            handoff_prepare,
                            Some(op_id),
                        )
                        .await
                } else {
                    stord
                        .open_volume_with_options(
                            &disk.volume_id,
                            backend_class,
                            &locator,
                            options,
                            lease,
                            handoff_prepare,
                            Some(op_id),
                        )
                        .await
                };
                let (_, handle, export_path) = match open_result {
                    Ok(opened) => {
                        if handoff_prepare {
                            if let Some(manager) = self.volume_leases.as_ref() {
                                manager.note_prepared_open(&disk.volume_id);
                            }
                        }
                        opened
                    }
                    Err(e) => {
                        // The shared unwind releases the committed grant(s)
                        // and any earlier disk's session; no session exists
                        // for this one, so there is nothing to close.
                        prepared
                            .unwind(UnwindContext {
                                stord: Some(&mut stord),
                                nwd: None,
                                cache: &self.cache,
                                leases: self.volume_leases.as_ref(),
                                vm_id: &vm.vm_id,
                                operation_id: op_id,
                                reason: REASON_VM_DELETE,
                            })
                            .await;
                        self.persist_cache_after_unwind().await;
                        return Err(Status::internal(format!("open_volume failed: {}", e)));
                    }
                };
                prepared.record_open(&disk.volume_id, &handle);
                if let Err(e) = stord
                    .attach_volume_to_vm(&disk.volume_id, &vm.vm_id, &handle, Some(op_id))
                    .await
                {
                    // The shared unwind closes every session this path
                    // opened and releases authority only after a confirmed
                    // close; a failed close keeps the lease so another node
                    // cannot write (#711 review).
                    prepared
                        .unwind(UnwindContext {
                            stord: Some(&mut stord),
                            nwd: None,
                            cache: &self.cache,
                            leases: self.volume_leases.as_ref(),
                            vm_id: &vm.vm_id,
                            operation_id: op_id,
                            reason: REASON_VM_DELETE,
                        })
                        .await;
                    self.persist_cache_after_unwind().await;
                    return Err(Status::internal(format!(
                        "attach_volume_to_vm failed: {}",
                        e
                    )));
                }
                prepared.record_attached(&disk.volume_id);
                if let Some(manager) = self.volume_leases.as_ref() {
                    manager.mark_attached(&disk.volume_id, &vm.vm_id);
                }
                disks.push(chv_hypervisor_api::VmDiskConfig {
                    path: std::path::PathBuf::from(export_path),
                    read_only: disk.read_only,
                    id: Some(disk.volume_id.clone()),
                    // E07.2d: the spec decides the open mode. #961: the
                    // declared nfs type must reach Cloud Hypervisor too —
                    // stord already opened the volume as that type.
                    image_type: disk
                        .declared_image_type()
                        .map_err(|e| Status::invalid_argument(e.to_string()))?
                        .map(str::to_string),
                    direct: disk.direct_io(),
                });
                {
                    let mut cache = self.cache.lock().await;
                    cache.volume_handles.insert(disk.volume_id.clone(), handle);
                    self.persist_cache(&cache).await;
                }
                prepared.record_cache_handle(&disk.volume_id);
            }
            stord_client = Some(stord);
        }

        let mut nics = Vec::new();
        let mut nwd_client: Option<crate::daemon_clients::NwdClient> = None;
        if !vm_spec.nics.is_empty() {
            let mut nwd = match crate::daemon_clients::NwdClient::connect(&self.nwd_socket).await {
                Ok(nwd) => nwd,
                Err(e) => {
                    // The disks are already open+attached; a missing nwd is a
                    // NIC-phase failure and must not strand them.
                    prepared
                        .unwind(UnwindContext {
                            stord: stord_client.as_mut(),
                            nwd: None,
                            cache: &self.cache,
                            leases: self.volume_leases.as_ref(),
                            vm_id: &vm.vm_id,
                            operation_id: op_id,
                            reason: REASON_VM_DELETE,
                        })
                        .await;
                    self.persist_cache_after_unwind().await;
                    return Err(Status::unavailable(format!("nwd unavailable: {}", e)));
                }
            };
            prepared.bind(
                &self.cache,
                stord_client.as_ref(),
                Some(&nwd),
                self.volume_leases.as_ref(),
                &vm.vm_id,
                op_id,
                REASON_VM_DELETE,
            );
            for nic in &vm_spec.nics {
                let nic_cidr = if nic.cidr.is_empty() {
                    "10.0.0.0/24".to_string()
                } else {
                    nic.cidr.clone()
                };
                let nic_gateway = nic.gateway.clone();
                let bridge = bridge_name_for_network(&nic.network_id);
                let l2 = NetworkL2Spec {
                    vlan_id: nic.vlan_id,
                    uplink_iface: nic.uplink_iface.clone(),
                    l2_segment_id: nic.l2_segment_id.clone(),
                    mtu: nic.mtu,
                    dhcp_mode: nic.dhcp_mode.clone(),
                    migratable: nic.migratable.unwrap_or(false),
                    role: nic.role.clone(),
                };
                let l2 = (l2 != NetworkL2Spec::default()).then_some(l2);
                if let Err(e) = nwd
                    .ensure_network_topology(
                        &nic.network_id,
                        &bridge,
                        &nic_cidr,
                        &nic_gateway,
                        l2.as_ref(),
                        Some(op_id),
                    )
                    .await
                {
                    warn!(network_id = %nic.network_id, error = %e, "failed to ensure network topology in create_vm");
                }
                let nic_id = format!("{}-{}", vm.vm_id, nic.network_id);
                let nic_result = nwd
                    .attach_vm_nic(
                        &nic_id,
                        &vm.vm_id,
                        &nic.network_id,
                        &nic.mac_address,
                        &nic.ip_address,
                        Some(op_id),
                    )
                    .await;
                let (_ns, tap_handle) = match nic_result {
                    Ok(attached) => attached,
                    Err(e) => {
                        prepared
                            .unwind(UnwindContext {
                                stord: stord_client.as_mut(),
                                nwd: Some(&mut nwd),
                                cache: &self.cache,
                                leases: self.volume_leases.as_ref(),
                                vm_id: &vm.vm_id,
                                operation_id: op_id,
                                reason: REASON_VM_DELETE,
                            })
                            .await;
                        self.persist_cache_after_unwind().await;
                        return Err(Status::internal(format!("attach_vm_nic failed: {}", e)));
                    }
                };
                prepared.record_nic(&nic_id, &nic.network_id, &nic.mac_address);
                nics.push(chv_hypervisor_api::VmNicConfig {
                    network_id: nic.network_id.clone(),
                    mac_address: nic.mac_address.clone(),
                    ip_address: nic.ip_address.clone(),
                    tap_name: tap_handle,
                    cidr: nic.cidr.clone(),
                    gateway: nic.gateway.clone(),
                });
            }
            nwd_client = Some(nwd);
        }

        {
            let mut cache = self.cache.lock().await;
            let volume_ids = vm_spec
                .disks
                .iter()
                .map(|disk| disk.volume_id.clone())
                .collect::<Vec<_>>();
            let nics = vm_spec
                .nics
                .iter()
                .map(|nic| VmNicAttachment {
                    nic_id: format!("{}-{}", vm.vm_id, nic.network_id),
                    network_id: nic.network_id.clone(),
                    mac_address: nic.mac_address.clone(),
                })
                .collect::<Vec<_>>();
            cache.observe_vm_generation(&vm.vm_id, &meta.desired_state_version);
            // #876: the CreateVm carrier opens these raw disks, but there is
            // no per-volume attach intent to record their generation. Freeze
            // the create generation as the disk's attach generation.
            cache.observe_vm_attachment_with_generation(
                &vm.vm_id,
                &volume_ids,
                &nics,
                &meta.desired_state_version,
            );
            self.persist_cache(&cache).await;
        }
        prepared.record_attachment_observed();

        let vm_dir = vm_runtime_dir(&self.runtime_dir, &vm.vm_id);
        // G5 vsock device (legacy direct-RPC path): same node-authority
        // semantics as the reconciler and the Core runtime — strictly
        // opt-in, durable monotonic node-scoped CID, device socket
        // under the VM's runtime dir, fail closed. The allocator does
        // blocking I/O (flock cursor); it runs on the blocking pool
        // because this is an async context.
        let vsock = match vm_spec.vsock {
            Some(_) => {
                let runtime_dir = self.runtime_dir.clone();
                let vm_dir_for_vsock = vm_dir.clone();
                let prepared_device = tokio::task::spawn_blocking(move || {
                    chv_hypervisor_api::prepare_vm_vsock_device(&runtime_dir, &vm_dir_for_vsock)
                })
                .await
                .map_err(|e| Status::internal(format!("vsock device preparation task failed: {e}")))
                .and_then(|device| {
                    device.map_err(|e| {
                        Status::internal(format!("vsock device preparation failed: {e}"))
                    })
                });
                match prepared_device {
                    Ok(device) => Some(device),
                    Err(status) => {
                        // The volumes/NICs are attached but the VM never
                        // takes them; give them back through the same
                        // unwind the create failure uses.
                        prepared
                            .unwind(UnwindContext {
                                stord: stord_client.as_mut(),
                                nwd: nwd_client.as_mut(),
                                cache: &self.cache,
                                leases: self.volume_leases.as_ref(),
                                vm_id: &vm.vm_id,
                                operation_id: op_id,
                                reason: REASON_VM_DELETE,
                            })
                            .await;
                        self.persist_cache_after_unwind().await;
                        return Err(status);
                    }
                }
            }
            None => None,
        };
        let config = VmConfig {
            vm_id: vm.vm_id.clone(),
            cpus: vm_spec.cpus,
            memory_bytes: vm_spec.memory_bytes,
            kernel_path: std::path::PathBuf::from(vm_spec.kernel_path),
            firmware_path: vm_spec.firmware_path.as_ref().map(std::path::PathBuf::from),
            disks,
            nics,
            api_socket_path: vm_dir.join("vm.sock"),
            cloud_init_userdata: vm_spec.cloud_init_userdata.clone(),
            hypervisor_overrides: vm_spec.hypervisor_overrides.clone(),
            vsock,
        };
        if let Err(e) = self
            .vm_runtime
            .create_vm(&vm.vm_id, &meta.desired_state_version, &config, Some(op_id))
            .await
        {
            // The runtime never took the VM: release the volumes/NICs and
            // their leases instead of leaving an open session behind.
            prepared
                .unwind(UnwindContext {
                    stord: stord_client.as_mut(),
                    nwd: nwd_client.as_mut(),
                    cache: &self.cache,
                    leases: self.volume_leases.as_ref(),
                    vm_id: &vm.vm_id,
                    operation_id: op_id,
                    reason: REASON_VM_DELETE,
                })
                .await;
            self.persist_cache_after_unwind().await;
            return Err(legacy_create_failure_status(&e));
        }
        // #1036: a create whose spec requests `Running` must issue the boot
        // before the operation reports success. The runtime create only spawns
        // the VMM (CH state `Created`); this is the same call the explicit
        // StartVm path makes. A failure is surfaced, never a false success.
        //
        // #1015/#1036 review: the legacy handler answers with a tonic
        // `Status`, which cannot carry the Core typed `BOOT_DID_NOT_EXECUTE`
        // code. The control plane therefore terminalises this create as a
        // generic failure and releases the still-`Pending`, unobserved boot
        // volume as never materialised. Retaining a legacy VM whose storage
        // the CP just detached would leave the two sides disagreeing, so
        // compensate here: delete the VMM and, only once that delete is proven,
        // unwind the prepared volumes/NICs before returning the error. If the
        // delete itself fails the VMM may still be alive, so those resources
        // are retained for explicit cleanup instead of being detached from a
        // live guest. This is safe only because the resources are still owned
        // by `prepared` (not yet committed); commit after a successful boot.
        if vm_spec.desired_state == "Running" {
            if let Err(e) = self.vm_runtime.start_vm(&vm.vm_id, Some(op_id)).await {
                warn!(
                    vm_id = %vm.vm_id,
                    operation_id = op_id,
                    error = %e,
                    "vm created but boot failed; compensating before the control plane releases \
                     the boot volume"
                );
                match self.vm_runtime.delete_vm(&vm.vm_id, Some(op_id)).await {
                    Ok(()) => {
                        // The VMM is proven gone, so no guest can still own the
                        // prepared attachments. Release them before returning.
                        prepared
                            .unwind(UnwindContext {
                                stord: stord_client.as_mut(),
                                nwd: nwd_client.as_mut(),
                                cache: &self.cache,
                                leases: self.volume_leases.as_ref(),
                                vm_id: &vm.vm_id,
                                operation_id: op_id,
                                reason: REASON_VM_DELETE,
                            })
                            .await;
                        self.persist_cache_after_unwind().await;
                    }
                    Err(cleanup_error) => {
                        // The VMM may still be alive. Detaching its storage or
                        // releasing its leases now could corrupt a running
                        // guest, so retain the prepared resources for explicit
                        // cleanup and surface BOTH errors. The original boot
                        // failure stays the RPC error; the cleanup failure is
                        // logged, never swallowed or substituted.
                        warn!(
                            vm_id = %vm.vm_id,
                            operation_id = op_id,
                            boot_error = %e,
                            error = %cleanup_error,
                            "boot failure compensation could not delete the VMM; retaining the \
                             prepared storage/NIC ownership for explicit cleanup"
                        );
                        prepared.retain_for_cleanup();
                    }
                }
                return Err(Status::internal(format!(
                    "vm created but boot failed: {}: {}",
                    e.error_code(),
                    e
                )));
            }
        }
        // The runtime now owns the VM and its attached resources.
        prepared.commit();
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "vm created".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    /// #513 PR 1 (DP2/DP5/DP7): the standalone volume-create dispatch
    /// carrier — `prepare_vm_resources`' open minus the attach. The
    /// load-bearing finding (design §2.4): the open MUST carry the
    /// requested capacity, because the local backend's create-on-open
    /// only provisions on a sized open and an LVM open of an absent LV
    /// without a size is rejected — this is NOT the attach path's
    /// option-less open. Dead-but-live with this PR: nothing dispatches
    /// it until the BFF route lands (PR 2).
    async fn create_volume(
        &self,
        req: Request<proto::CreateVolumeRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "create_volume")
            .await?;
        // #513 DP7 (the #378/#495 posture): standalone volume
        // provisioning is a legacy-path stord side effect; on a
        // core-managed node the single writer is Core, which cannot
        // express it (its StorageAttachmentRef has no standalone-volume
        // concept). Fail closed exactly like the sibling legacy volume
        // RPCs — the orchestrator's Unimplemented fast-fail takes the
        // refused operation terminal without retry.
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "create_volume is unsupported in core-managed mode",
            ));
        }

        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let vol = inner
            .volume
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing volume"))?;
        // The volume id becomes a path component of the stord locator
        // (`{volume_id}.img` under stord's runtime dir for local,
        // `/dev/mapper/{vg}-{vid}` for LVM): a crafted id (`../..`) is a
        // write traversal. Reject anything that is not a single safe
        // component at the node boundary — the prepare_vm_resources
        // discipline (the control plane is a trusted-but-buggy peer).
        if !chv_common::is_safe_id(&vol.volume_id) {
            return Err(Status::invalid_argument(format!(
                "'{}' is not a safe volume id (must be a single path component)",
                vol.volume_id
            )));
        }
        {
            let cache = self.cache.lock().await;
            ControlPlaneClient::stale_generation_check(meta, &cache, "volume", &vol.volume_id)
                .map_err(|e| Status::failed_precondition(e.to_string()))?;
            // The applied generation is recorded only after the volume exists:
            // an ack for a failed open would make the node's telemetry claim a
            // generation the backing store never reached.
        }
        let spec = serde_json::from_slice::<serde_json::Value>(&vol.volume_spec_json)
            .map_err(|e| Status::invalid_argument(format!("invalid volume spec_json: {}", e)))?;
        // The size is REQUIRED (not the attach path's optional-everything
        // parse): a create that opens without a size mints a volume the
        // attach path can never materialize — the local backend would
        // fall back to its default sparse size and an absent LVM LV is
        // refused outright.
        let size_bytes = spec
            .get("size_bytes")
            .and_then(|v| v.as_u64())
            .filter(|n| *n > 0)
            .ok_or_else(|| {
                Status::invalid_argument(
                    "volume spec_json requires a positive integer size_bytes (a standalone \
                     create must provision its backing store)",
                )
            })?;
        // #510's #379 DP5 class consumption (the attach parser's seam):
        // absent `backend_class` key → local; the stord backend fails
        // closed on a class it does not serve.
        let backend_class = spec
            .get("backend_class")
            .and_then(|v| v.as_str())
            .unwrap_or("local");
        // E07.2b: the standalone create spec_json is a map, not a DiskSpec.
        // Parse the same `nfs` object and run it through the same
        // `DiskSpec::locator_options` seam so both create paths enforce one
        // contract.
        let nfs = match spec.get("nfs") {
            Some(value) => Some(
                serde_json::from_value::<crate::spec::NfsVolumeSpec>(value.clone()).map_err(
                    |e| {
                        Status::invalid_argument(format!("invalid volume spec_json nfs block: {e}"))
                    },
                )?,
            ),
            None => None,
        };
        // #984: the standalone create carrier may declare a non-nfs format
        // at the top level. Absent keeps today's autodetect; an unknown
        // token is a caller error.
        let image_type = match spec.get("image_type") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(raw)) => Some(
                chv_hypervisor_api::resources::normalize_declared_image_type(raw)
                    .map_err(|reason| Status::invalid_argument(format!("image_type {reason}")))?
                    .to_string(),
            ),
            Some(other) => {
                return Err(Status::invalid_argument(format!(
                    "volume spec_json image_type must be a string, got {other}"
                )))
            }
        };
        let disk = crate::spec::DiskSpec {
            volume_id: vol.volume_id.clone(),
            read_only: false,
            size_bytes: Some(size_bytes),
            backend_class: Some(backend_class.to_string()),
            image_type,
            nfs,
            // E07.2d: a standalone volume attach carries no VM disk mode.
            direct: None,
            // A standalone volume create/attach is never a handoff carrier.
            lease_purpose: None,
        };
        let open_options_from_spec = disk.locator_options().map_err(Status::invalid_argument)?;
        // #379 DP5: class-dependent locator shaping — an LVM-class open
        // carries a /dev/mapper/{vg}-{vid} dm-path token the standard
        // device_allowlist admits (VG from the same stord-config source
        // as the VM path); an `nfs` open carries an absolute path under
        // its validated mount (E07.2a refuses a relative nfs locator);
        // every other class keeps the legacy CreateVm branch's
        // `{volume_id}.img` default (relative — the local backend resolves
        // it under its own runtime dir; a standalone volume has no VM dir).
        let locator = if backend_class == "lvm" {
            chv_hypervisor_api::resources::lvm_locator(
                self.stord_backend.volume_group(),
                &vol.volume_id,
            )
        } else if backend_class == "nfs" {
            disk.nfs_volume_locator()
                .map_err(Status::invalid_argument)?
                .ok_or_else(|| {
                    Status::invalid_argument(
                        "class nfs requires the export identity \
                         (nfs.mount_path, nfs.fsid, nfs.image_type, nfs.migratable)",
                    )
                })?
                .to_string_lossy()
                .into_owned()
        } else {
            format!("{}.img", vol.volume_id)
        };
        let mut open_options = open_options_from_spec;
        open_options.insert("size_bytes".to_string(), size_bytes.to_string());

        // E07 round-4: a retried create must not open a second provisioning
        // session. When the first attempt's close failed, the handle and the
        // lease were kept: `live_opens == 1`, the volume is attached to no VM,
        // and the cached handle names the stale session. Opening again would
        // make it 2; the retry's successful close would then decrement to 1
        // and release nothing, leaving the agent to renew the lease forever
        // while reporting success. Repair the leftover instead: close the
        // cached handle once, release, evict, and report the create complete.
        if backend_class == "nfs" {
            if let Some(manager) = self.volume_leases.as_ref() {
                if manager.has_live_open(&vol.volume_id)
                    && !manager.is_attached_to_any(&vol.volume_id)
                {
                    let cached_handle = {
                        let cache = self.cache.lock().await;
                        cache.volume_handles.get(&vol.volume_id).cloned()
                    };
                    if let Some(handle) = cached_handle {
                        let mut stord =
                            crate::daemon_clients::StordClient::connect(&self.stord_socket)
                                .await
                                .map_err(|e| {
                                    Status::unavailable(format!("stord unavailable: {}", e))
                                })?;
                        match stord
                            .close_volume(&vol.volume_id, &handle, Some(&meta.operation_id))
                            .await
                        {
                            Ok(()) => {}
                            // Already gone is success for the same reason the
                            // destroy path and reconcile's attachment repair
                            // treat an in-band NOT_FOUND as stale: there is no
                            // session left to close, so the local authority is
                            // the only thing keeping the volume leased.
                            Err(error) if stord_session_already_gone(&error) => {
                                tracing::warn!(
                                    volume_id = %vol.volume_id,
                                    handle,
                                    error = %error,
                                    "retried create: the leftover provisioning session was already gone"
                                );
                            }
                            Err(error) => {
                                // Keep the handle and the lease; the create
                                // fails exactly as the first attempt did.
                                return Err(Status::internal(format!(
                                    "volume created but the leftover provisioning session could not \
                                     be closed; the handle and lease are retained and the create \
                                     must be retried or deleted: {error}"
                                )));
                            }
                        }
                        self.release_volume_lease(
                            &vol.volume_id,
                            REASON_CREATE_PROVISIONING_REPAIR,
                        )
                        .await
                        .map_err(|error| {
                            Status::unavailable(format!(
                                "NFS_LEASE_RELEASE_UNCONFIRMED: volume {} was created and closed \
                                 but its lease release was not confirmed: {}",
                                vol.volume_id, error
                            ))
                        })?;
                        let mut cache = self.cache.lock().await;
                        cache.volume_handles.remove(&vol.volume_id);
                        self.persist_cache(&cache).await;
                        let observed_generation = cache.observed_generation.clone();
                        return Ok(Response::new(proto::AckResponse {
                            result: Some(proto::ResultMeta {
                                operation_id: meta.operation_id.clone(),
                                status: "ok".to_string(),
                                node_observed_generation: observed_generation,
                                error_code: "".to_string(),
                                human_summary: "volume created".to_string(),
                                receiver_url: String::new(),
                            }),
                        }));
                    }
                }
            }
        }

        // E07.3: a class-`nfs` standalone create needs the committed CP grant
        // before stord creates/opens anything. A refusal leaves no volume.
        let lease = self
            .lease_for_open(
                &vol.volume_id,
                backend_class,
                &locator,
                &open_options,
                &meta.operation_id,
                disk.read_only,
            )
            .await?;
        let mut stord = match crate::daemon_clients::StordClient::connect(&self.stord_socket).await
        {
            Ok(stord) => stord,
            Err(e) => {
                self.release_volume_lease_best_effort(
                    &vol.volume_id,
                    REASON_CREATE_PROVISIONING_FAILED,
                )
                .await;
                return Err(Status::unavailable(format!("stord unavailable: {}", e)));
            }
        };
        let (_, handle, _) = match stord
            .open_volume_with_options(
                &vol.volume_id,
                backend_class,
                &locator,
                open_options,
                lease,
                false,
                Some(&meta.operation_id),
            )
            .await
        {
            Ok(opened) => opened,
            Err(e) => {
                // The grant committed but the volume was never created/opened.
                self.release_volume_lease_best_effort(
                    &vol.volume_id,
                    REASON_CREATE_PROVISIONING_FAILED,
                )
                .await;
                return Err(Status::internal(format!("open_volume failed: {}", e)));
            }
        };

        // The provisioning session ends here: a standalone volume must not
        // stay open (or leased) on its creation node after a successful
        // create. The later attach path opens it again, and an unattached
        // volume must be acquirable by another node.
        if let Err(e) = stord
            .close_volume(&vol.volume_id, &handle, Some(&meta.operation_id))
            .await
        {
            // Keep the handle and the lease: the session may still be open,
            // so a later delete must be able to close it, and releasing
            // authority now could hand a second writer the same export. The
            // create fails, so the caller does not treat the volume as ready.
            let mut cache = self.cache.lock().await;
            cache.volume_handles.insert(vol.volume_id.clone(), handle);
            self.persist_cache(&cache).await;
            return Err(Status::internal(format!(
                "volume created but the provisioning session could not be closed; \
                 the handle and lease are retained and the create must be retried or deleted: {e}"
            )));
        }
        self.release_volume_lease(&vol.volume_id, REASON_CREATE_PROVISIONING_COMPLETE)
            .await
            .map_err(|error| {
                Status::unavailable(format!(
                    "NFS_LEASE_RELEASE_UNCONFIRMED: volume {} was created and closed but its \
                     lease release was not confirmed: {}",
                    vol.volume_id, error
                ))
            })?;

        let mut cache = self.cache.lock().await;
        // A create never leaves a cached handle: the handle it just closed is
        // not a live session, and storing it would make a later close/destroy
        // target a dead handle.
        cache.volume_handles.remove(&vol.volume_id);
        // Record the successfully applied generation (contract §4 rule 10's
        // equality check for a later destroy), and keep the volume in the
        // telemetry inventory now that its provisioning session is closed.
        cache.observe_generation("volume", &vol.volume_id, &meta.desired_state_version);
        self.persist_cache(&cache).await;
        let observed_generation = cache.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "volume created".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    /// #522 (DP2, PR 1 of the decomposition): the volume-delete
    /// dispatch carrier's agent half — close → destroy → evict.
    /// Dead-but-live with this PR: no producer journals a
    /// `DeleteVolume` operation until the BFF route lands (PR 2).
    ///
    /// The sequence is the design's DP2/DP3 contract: the cached
    /// stord handle (if any) is closed FIRST (stord's
    /// `destroy_volume` refuses while a session is open — the agent
    /// is the cooperative caller), then the backing store is
    /// destroyed through stord at the DP4 CARRIER locator
    /// (byte-identical to the create handler's shaping — the
    /// relative `{volume_id}.img` for local, the
    /// `/dev/mapper/{vg}-{vid}` dm-path token for LVM; NEVER the
    /// attach path's stray bare-id file, which is #533's to fix), then
    /// the cache entry is evicted and persisted. The destroy is
    /// idempotent by stord's contract, so a redriven delete of an
    /// already-gone volume re-acks.
    async fn delete_volume(
        &self,
        req: Request<proto::DeleteVolumeRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "delete_volume")
            .await?;
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        if meta.target_node_id != inner.node_id {
            return Err(Status::invalid_argument(
                "meta.target_node_id must match request node_id",
            ));
        }
        // #1080: on a core-managed node the standalone data-volume delete is
        // journaled and executed by Core under the volume's single-writer
        // lock. The runtime owns session close, lease release, any-attachment
        // refusal, path validation, destroy, and cache projection. The legacy
        // direct-stord path below remains unchanged for non-core-managed nodes.
        if let Some(ref authority) = self.core_authority {
            let legacy_meta = crate::legacy_core_adapter::LegacyRequestMeta {
                operation_id: meta.operation_id.clone(),
                requested_by: meta.requested_by.clone(),
                target_node_id: meta.target_node_id.clone(),
                desired_state_version: meta.desired_state_version.clone(),
                request_unix_ms: meta.request_unix_ms,
            };
            let intent = crate::legacy_core_adapter::adapt_legacy_volume_mutation(
                &legacy_meta,
                &inner.node_id,
                crate::legacy_core_adapter::LegacyVolumeMutation::Delete {
                    volume_id: inner.volume_id.clone(),
                    expected_generation: inner.expected_generation,
                    backend_class: inner.backend_class.clone(),
                    volume_spec_json: inner.volume_spec_json.clone(),
                    owner_id: inner.owner_id.clone(),
                    volume_kind: inner.volume_kind.clone(),
                },
            )
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
            let accepted = authority
                .submit(intent.submission)
                .await
                .map_err(map_authority_error)?;
            let (status, error_code, human_summary) =
                core_accept_ack_result_wait_for_terminal(authority, &accepted).await;
            return Ok(Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: meta.operation_id.clone(),
                    status,
                    node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                    error_code,
                    human_summary,
                    receiver_url: String::new(),
                }),
            }));
        }
        // The volume id becomes a path component of the destroy
        // locator (`{volume_id}.img` under stord's runtime dir for
        // local, `/dev/mapper/{vg}-{vid}` for LVM): a crafted id
        // (`../..`) is a REMOVAL traversal — worse than the write
        // traversal the create handler guards. Reject anything that
        // is not a single safe component at the node boundary.
        if !chv_common::is_safe_id(&inner.volume_id) {
            return Err(Status::invalid_argument(format!(
                "'{}' is not a safe volume id (must be a single path component)",
                inner.volume_id
            )));
        }
        {
            let cache = self.cache.lock().await;
            ControlPlaneClient::stale_generation_check(meta, &cache, "volume", &inner.volume_id)
                .map_err(|e| Status::failed_precondition(e.to_string()))?;
            // lock dropped here
        }
        // Contract §4 rule 10: the caller-supplied expected generation must
        // equal the generation this node last observed for the volume. An
        // empty cache fails closed: this node has no proof the destroy targets
        // the state the caller saw. The check is deliberately equality (not
        // `is_stale`'s `<`): a newer request is not evidence that earlier
        // observations are safe to unlink.
        let observed = {
            let cache = self.cache.lock().await;
            cache
                .get_generation("volume", &inner.volume_id)
                .cloned()
                .unwrap_or_default()
        };
        let expected = inner.expected_generation;
        let observed_matches = expected > 0
            && observed
                .parse::<u64>()
                .map(|current| current == expected)
                .unwrap_or(false);
        if !observed_matches {
            return Err(Status::failed_precondition(format!(
                "NFS_DESTROY_GENERATION_MISMATCH: volume {} delete expected generation {}, \
                 but this node last observed {:?}; refusing to destroy without a matching \
                 expected_generation (contract rule 10)",
                inner.volume_id,
                expected,
                if observed.is_empty() {
                    "no generation".to_string()
                } else {
                    observed.clone()
                }
            )));
        }
        // The class rides the dispatch (resolved in the CP's claim
        // query like the attach arm's) so the DP4 locator can be
        // shaped byte-identically to the create handler's; an empty
        // class is the NULL-class discipline (local, never
        // materialized).
        let backend_class = if inner.backend_class.is_empty() {
            "local"
        } else {
            inner.backend_class.as_str()
        };
        // E07.2c: an `nfs` destroy needs the same export identity the
        // create carries. The delete carrier has no `VolumeMutationSpec`,
        // so the CP sends the create payload's `nfs` block as
        // `volume_spec_json` (empty bytes = no block, the pre-E07 shape).
        // Parsing it through the same `NfsVolumeSpec` seam as create
        // keeps one contract; a malformed block is refused here.
        let nfs = if inner.volume_spec_json.is_empty() {
            None
        } else {
            let spec = serde_json::from_slice::<serde_json::Value>(&inner.volume_spec_json)
                .map_err(|e| {
                    Status::invalid_argument(format!("invalid volume spec_json: {}", e))
                })?;
            match spec.get("nfs") {
                Some(value) => Some(
                    serde_json::from_value::<crate::spec::NfsVolumeSpec>(value.clone()).map_err(
                        |e| {
                            Status::invalid_argument(format!(
                                "invalid volume spec_json nfs block: {e}"
                            ))
                        },
                    )?,
                ),
                None => None,
            }
        };
        // The same `DiskSpec` seam create uses: a block with a non-`nfs`
        // class is the existing `locator_options` refusal, and `nfs`
        // without a block is the missing-export-identity refusal. Every
        // other class yields an empty map (byte-identical stord request).
        let disk = crate::spec::DiskSpec {
            volume_id: inner.volume_id.clone(),
            read_only: false,
            size_bytes: None,
            backend_class: Some(backend_class.to_string()),
            // A destroy carrier carries no declared format: the `nfs` block
            // is the only identity the destroy contract needs.
            image_type: None,
            nfs,
            // E07.2d: a standalone volume attach carries no VM disk mode.
            direct: None,
            // A destroy carrier is never a handoff carrier.
            lease_purpose: None,
        };
        let destroy_options = disk.locator_options().map_err(Status::invalid_argument)?;
        // #379 DP5 class-dependent locator shaping, byte-identical to
        // create_volume: an LVM-class destroy carries the dm-path token;
        // an `nfs` destroy carries the absolute path under its validated
        // mount (never the relative default, which would resolve under
        // stord's runtime dir and delete the wrong file); every other
        // class keeps the relative `{volume_id}.img`.
        let locator = if backend_class == "lvm" {
            chv_hypervisor_api::resources::lvm_locator(
                self.stord_backend.volume_group(),
                &inner.volume_id,
            )
        } else if backend_class == "nfs" {
            disk.nfs_volume_locator()
                .map_err(Status::invalid_argument)?
                .ok_or_else(|| {
                    Status::invalid_argument(
                        "class nfs delete requires the export identity \
                         (nfs.mount_path, nfs.fsid, nfs.image_type, nfs.migratable); \
                         refusing to fall back to a relative locator",
                    )
                })?
                .to_string_lossy()
                .into_owned()
        } else {
            format!("{}.img", inner.volume_id)
        };

        let mut stord = crate::daemon_clients::StordClient::connect(&self.stord_socket)
            .await
            .map_err(|e| Status::unavailable(format!("stord unavailable: {}", e)))?;

        // Close the cached handle first (cooperative half of stord's
        // session refusal). A volume with no cached handle skips the
        // close — stord's own session table is the authority, and an
        // uncached-but-open session is stord's refusal to make, not
        // ours to paper over. The handle is cloned and the cache lock
        // dropped BEFORE the stord round-trip (review NIT — the create
        // handler's scoping: never hold the NodeCache mutex across an
        // await on another daemon, it serializes every cache-dependent
        // request behind the RPC).
        let cached_handle = {
            let cache = self.cache.lock().await;
            cache.volume_handles.get(&inner.volume_id).cloned()
        };
        if let Some(handle) = cached_handle {
            stord
                .close_volume(&inner.volume_id, &handle, Some(&meta.operation_id))
                .await
                .map_err(|e| Status::internal(format!("close_volume failed: {}", e)))?;
        }

        // stord refuses to destroy while any session row exists. The cached
        // handle above covers the normal path; this sweep reclaims an
        // unattached row that has no cached handle — a pre-#711 detach, or a
        // crash between open and attach — which would otherwise block the
        // volume's destroy forever (#711 review). Rows still attached to a
        // VM keep the refusal intact.
        stord
            .close_unattached_volume_sessions(&inner.volume_id, Some(&meta.operation_id))
            .await
            .map_err(|e| {
                Status::internal(format!("close_unattached_volume_sessions failed: {}", e))
            })?;

        // E07.3 + contract §4 rule 10: authority ends here. Release the CP
        // row (then the export witness) BEFORE the backing store is
        // destroyed — the witness lives beside it. A destroy requires the
        // full confirmation: the CP accepted this node's release, no local
        // live open remains, and no cached lease hint survives. The first
        // part is the `release()` result; the other two are local facts this
        // handler must check, because `release()` is deliberately
        // best-effort: it returns `Ok` after decrementing only one of
        // several same-epoch opens, and it also returns `Ok` for a hint owned
        // by another node, no hint, or a hint epoch that differs from an
        // active open. A best-effort `Ok` is therefore not proof the export
        // is free. "No local claim" is safe only because acquisition refuses
        // a volume tombstoned `Deleting` in the same store transaction as the
        // grant (review B2), so a late acquirer cannot slip in after this
        // node's dispatch read. Any unconfirmed state means this node may
        // still hold the export (a live open, an unreachable CP, a
        // fenced/suspect row), so the destroy MUST NOT run: unlinking a file
        // another writer can still reach is the data-loss direction. Fail
        // closed with a retryable UNAVAILABLE naming the contract family and
        // the volume. The cached session was already closed above and the
        // manager keeps the unresolved authority as `release_pending`, so the
        // renewal worker retries the release.
        self.release_volume_lease(&inner.volume_id, REASON_VOLUME_DELETE)
            .await
            .map_err(|error| {
                Status::unavailable(format!(
                    "NFS_LEASE_RELEASE_UNCONFIRMED: volume {} delete refused: the volume lease \
                     release was not confirmed, so the backing store was not destroyed: {}",
                    inner.volume_id, error
                ))
            })?;
        if let Some(manager) = &self.volume_leases {
            if manager.has_live_open(&inner.volume_id) {
                return Err(Status::unavailable(format!(
                    "NFS_LEASE_RELEASE_UNCONFIRMED: volume {} delete refused: a local live \
                     open remains after the release, so the backing store was not destroyed",
                    inner.volume_id
                )));
            }
            if let Some(epoch) = manager.cached_epoch(&inner.volume_id).await {
                return Err(Status::unavailable(format!(
                    "NFS_LEASE_RELEASE_UNCONFIRMED: volume {} delete refused: cached lease \
                     authority for epoch {} is still present after the release, so the backing \
                     store was not destroyed",
                    inner.volume_id, epoch
                )));
            }
        }

        stord
            .destroy_volume(
                &inner.volume_id,
                backend_class,
                &locator,
                destroy_options,
                Some(&meta.operation_id),
            )
            .await
            .map_err(|e| Status::internal(format!("destroy_volume failed: {}", e)))?;

        // Evict every local fact (handle, attachment, created-volume
        // inventory) and persist: nothing may keep reporting a volume whose
        // backing store is gone.
        let observed_generation = {
            let mut cache = self.cache.lock().await;
            cache.forget_volume(&inner.volume_id);
            self.persist_cache(&cache).await;
            cache.observed_generation.clone()
        };
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "volume deleted".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    /// #355 (design docs/design/issue-355-network-policy-dispatch.md,
    /// §3 Option A + DP3, PR 1 of the decomposition): the network
    /// firewall-policy dispatch carrier's agent half — apply the
    /// network's stored ruleset through nwd's existing
    /// `SetFirewallPolicy`, the same call the attach-time path makes
    /// (`core_runtime.rs::ensure_and_attach_nic`). Dead-but-live with
    /// this PR: no producer journals an `UpdateNetworkPolicy` operation
    /// until the BFF route lands (PR 2).
    ///
    /// Deliberately ACCEPTED in core-managed mode — the M2.2b carve-out
    /// the design rules on, and the one load-bearing difference from
    /// every sibling legacy nwd-side-effect RPC: policy application
    /// already runs behind the Core authority at VM attach (the core
    /// executor's set_firewall_policy call), the Core store models no
    /// network state to journal into, and the CP
    /// operations row is the journal. What M2.2b refuses is the legacy
    /// fragment path's NodeCache network-axis writes and unprompted
    /// topology ensure — this handler does neither: it applies policy
    /// to an EXISTING topology (nwd fails closed on an unknown
    /// topology) and writes no cache.
    async fn apply_network_policy(
        &self,
        req: Request<proto::ApplyNetworkPolicyRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "apply_network_policy")
            .await?;
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        // The network id becomes the nft table name and rides nwd's
        // topology locator: reject anything that is not a single safe
        // component at the node boundary (the prepare_vm_resources
        // discipline — the control plane is a trusted-but-buggy peer).
        if !chv_common::is_safe_id(&inner.network_id) {
            return Err(Status::invalid_argument(format!(
                "'{}' is not a safe network id (must be a single path component)",
                inner.network_id
            )));
        }
        // Fail closed on malformed policy bytes BEFORE nwd: the CP is a
        // trusted-but-buggy peer, and the M4.4 N7 lesson (a UI-dialect
        // rule rode the spec) is exactly the class a node-boundary
        // parse catches. nwd re-validates the vocabulary on apply.
        let policy: serde_json::Value = serde_json::from_slice(&inner.policy_json)
            .map_err(|e| Status::invalid_argument(format!("invalid policy_json: {}", e)))?;
        if !policy.is_array() {
            return Err(Status::invalid_argument(
                "policy_json must be a JSON array of firewall rules",
            ));
        }
        // DP4 (ruled 2026-10-08): `[]` = no user rules → the shared
        // BASELINE (DHCP UDP 67/68, DNS UDP/TCP 53, conntrack from the
        // engine) on top of default-deny — replacing the pre-DP4 no-op
        // (the #360 cutoff: a bare default-deny with zero allows would
        // cut the network's guests off entirely, which is why empty
        // used to mean "never apply"). The orchestrator resolves the
        // same baseline before dispatching, so this branch is
        // belt-and-suspenders for a direct RPC caller (or a future
        // second producer): everyone gets the DP4 boundary, never a
        // blackout, never an unfiltered skip.
        let policy_json: Vec<u8> = if chv_common::firewall_ruleset_is_empty(
            &String::from_utf8_lossy(&inner.policy_json),
        ) {
            chv_common::firewall::baseline_policy_json().into_bytes()
        } else {
            inner.policy_json.clone()
        };
        // DP7 — dispatch fencing (#355 PR 3): `desired_state_version`
        // carries the NDS generation (the carrier sends it numeric).
        // Parse it AS A NUMBER — never string-compare ("policy-9" vs
        // "policy-10" sorts the wrong way) — and no-op any dispatch
        // below the last APPLIED generation for this network, so an
        // out-of-order fan-out result or an older operation's retry
        // cannot regress a newer policy. Unparseable versions fail
        // closed (the CP is a trusted-but-buggy peer).
        let requested_generation: u64 = meta.desired_state_version.parse().map_err(|_| {
            Status::invalid_argument(format!(
                "desired_state_version '{}' is not a numeric generation (the DP7 fence)",
                meta.desired_state_version
            ))
        })?;
        let last_applied: u64 = self
            .network_policy_fence
            .lock()
            .await
            .get(&inner.network_id)
            .copied()
            .unwrap_or(0);
        if requested_generation < last_applied {
            info!(
                network_id = %inner.network_id,
                requested_generation,
                last_applied,
                "network policy dispatch is stale; idempotent no-op"
            );
            let observed_generation = {
                let cache = self.cache.lock().await;
                cache.observed_generation.clone()
            };
            return Ok(Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: meta.operation_id.clone(),
                    status: "ok".to_string(),
                    node_observed_generation: observed_generation,
                    error_code: "".to_string(),
                    human_summary: format!(
                        "network policy unchanged (generation {requested_generation} is stale; \
                         generation {last_applied} is already applied)"
                    ),
                    receiver_url: String::new(),
                }),
            }));
        }
        // policy_version is nwd bookkeeping only (recorded for
        // re-scoping on attach/overlay refresh); the generation string
        // is a stable, per-update discriminator.
        let policy_version = format!("policy-{}", meta.desired_state_version);
        let mut nwd = crate::daemon_clients::NwdClient::connect(&self.nwd_socket)
            .await
            .map_err(|e| Status::unavailable(format!("nwd unavailable: {}", e)))?;
        // The CHECKED variant: nwd reports semantic refusals (unknown
        // topology, engine failure, vocabulary rejection) as a gRPC Ok
        // wrapping an err_result — an unchecked call would ack a false
        // success, the exact #355 lie in task form. The failure fails
        // the operation (retryable on the shared curve), never a
        // silent drop. The error's own Display already carries the
        // full cause chain ("network unavailable: nwd —
        // set_firewall_policy failed: {summary} ({code}))" — no
        // wrapper prefix, no double-wrap. The CP flattens every
        // non-Unimplemented code onto the shared retry curve, so the
        // single Internal mapping is the deliberate PR-1 shape; PR 2/3
        // may key off nwd's error_code if the surfaces ever need to
        // distinguish permanent-absence from transient.
        nwd.set_firewall_policy_checked(
            &inner.network_id,
            &policy_version,
            policy_json,
            Some(&meta.operation_id),
        )
        .await
        .map_err(|e| Status::internal(e.to_string()))?;
        // DP7: the fence advances ONLY on a successful apply — a
        // failed generation must not block a subsequent dispatch of an
        // older generation that still matches the last applied state —
        // and MONOTONICALLY (max, never plain insert): the read above
        // is separated from this write by the awaited nwd apply, so
        // two concurrent dispatches to the same network could both
        // have read the old mark; a plain insert would let the slower,
        // older generation regress the high-water mark.
        {
            let mut fence = self.network_policy_fence.lock().await;
            let current = fence.get(&inner.network_id).copied().unwrap_or(0);
            if requested_generation > current {
                fence.insert(inner.network_id.clone(), requested_generation);
            }
        }
        let observed_generation = {
            let cache = self.cache.lock().await;
            cache.observed_generation.clone()
        };
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "network policy applied".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn start_vm(
        &self,
        req: Request<proto::StartVmRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "start_vm")
            .await?;
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        // D-CL1 rule 8, before any runtime/Core submission in BOTH authority
        // modes: a fenced VM may boot only under the current epoch this node
        // holds.
        self.require_current_start_authority(&inner.vm_id, "start")
            .await?;
        if let Some(ref authority) = self.core_authority {
            let legacy_meta = crate::legacy_core_adapter::LegacyRequestMeta {
                operation_id: meta.operation_id.clone(),
                requested_by: meta.requested_by.clone(),
                target_node_id: meta.target_node_id.clone(),
                desired_state_version: meta.desired_state_version.clone(),
                request_unix_ms: meta.request_unix_ms,
            };
            let vm_id = cellhv_core_types::VmId::new(&inner.vm_id)
                .map_err(|e| Status::invalid_argument(e.to_string()))?;
            let expected_version = legacy_expected_core_version(
                authority,
                &meta.target_node_id,
                &vm_id,
                &meta.operation_id,
            )
            .await?;
            let intent = crate::legacy_core_adapter::adapt_legacy_vm_mutation(
                &legacy_meta,
                &meta.target_node_id,
                crate::legacy_core_adapter::LegacyVmMutation::Start {
                    vm_id: inner.vm_id.clone(),
                },
                expected_version,
            )
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
            // Keep the fence (the executor clears it only after the adapter
            // start succeeds) and scope the authorization to this operation.
            {
                let mut cache = self.cache.lock().await;
                if cache.authorize_lease_fence_start(&inner.vm_id, &meta.operation_id) {
                    self.persist_cache(&cache).await;
                }
            }
            let accepted = match authority.submit(intent.submission).await {
                Ok(accepted) => accepted,
                Err(error) => {
                    // The spent authorization must not admit a later start;
                    // the fence itself stays.
                    let mut cache = self.cache.lock().await;
                    if cache.clear_lease_fence_authorization(&inner.vm_id) {
                        self.persist_cache(&cache).await;
                    }
                    return Err(map_authority_error(error));
                }
            };
            let (status, error_code, human_summary) =
                core_accept_ack_result(authority, &accepted).await;
            return Ok(Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: meta.operation_id.clone(),
                    status,
                    node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                    error_code,
                    human_summary,
                    receiver_url: String::new(),
                }),
            }));
        }

        let mut cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        let node_state = cache
            .node_state
            .parse::<crate::state_machine::NodeState>()
            .unwrap_or(crate::state_machine::NodeState::Bootstrapping);
        if node_state != crate::state_machine::NodeState::TenantReady {
            return Err(Status::failed_precondition(format!(
                "node not schedulable: {}",
                cache.node_state
            )));
        }
        cache.update_vm_desired_state(&inner.vm_id, "Running");
        self.persist_cache(&cache).await;
        drop(cache);
        self.vm_runtime
            .start_vm(&inner.vm_id, Some(&meta.operation_id))
            .await
            .map_err(|e| match e {
                // Preserve the existing `not_found` class for an unknown VM;
                // every other start failure is an internal effect failure.
                ChvError::NotFound { .. } => {
                    Status::not_found(format!("{}: {}", e.error_code(), e))
                }
                _ => legacy_effector_error_status(&e),
            })?;
        self.record_applied_vm_generation(&inner.vm_id, &meta.desired_state_version)
            .await;
        // An explicit, successful operator start is one of the only two ways
        // to lift a lease fence (the other is a successful reboot). A failed
        // start returns above and keeps the fence, and no automatic path
        // (reconcile, renewal, recovery, attach) may clear it.
        {
            let mut cache = self.cache.lock().await;
            if cache.clear_lease_fence(&inner.vm_id) {
                self.persist_cache(&cache).await;
            }
        }
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "vm started".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn stop_vm(
        &self,
        req: Request<proto::StopVmRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "stop_vm")
            .await?;
        if let Some(ref authority) = self.core_authority {
            let inner = req.into_inner();
            let meta = inner
                .meta
                .as_ref()
                .ok_or_else(|| Status::invalid_argument("missing meta"))?;
            let legacy_meta = crate::legacy_core_adapter::LegacyRequestMeta {
                operation_id: meta.operation_id.clone(),
                requested_by: meta.requested_by.clone(),
                target_node_id: meta.target_node_id.clone(),
                desired_state_version: meta.desired_state_version.clone(),
                request_unix_ms: meta.request_unix_ms,
            };
            let vm_id = cellhv_core_types::VmId::new(&inner.vm_id)
                .map_err(|e| Status::invalid_argument(e.to_string()))?;
            let expected_version = legacy_expected_core_version(
                authority,
                &meta.target_node_id,
                &vm_id,
                &meta.operation_id,
            )
            .await?;
            let intent = crate::legacy_core_adapter::adapt_legacy_vm_mutation(
                &legacy_meta,
                &meta.target_node_id,
                crate::legacy_core_adapter::LegacyVmMutation::Stop {
                    vm_id: inner.vm_id.clone(),
                    force: inner.force,
                },
                expected_version,
            )
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
            let accepted = authority
                .submit(intent.submission)
                .await
                .map_err(map_authority_error)?;
            // #1079: a stop is not complete when the journal accepts it. The
            // executor may still be waiting out the guest's graceful
            // window, issuing `vmm.shutdown`, or verifying the kill; only
            // a terminal journal state is a truthful ack. `in_progress`
            // makes the control plane re-dispatch the same operation id
            // (the Core store replays the journal row) until the actual
            // stop outcome is known.
            let (status, error_code, human_summary) =
                core_accept_ack_result_wait_for_terminal(authority, &accepted).await;
            return Ok(Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: meta.operation_id.clone(),
                    status,
                    node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                    error_code,
                    human_summary,
                    receiver_url: String::new(),
                }),
            }));
        }

        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let mut cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        cache.update_vm_desired_state(&inner.vm_id, "Stopped");
        self.persist_cache(&cache).await;
        drop(cache);
        self.vm_runtime
            .stop_vm(&inner.vm_id, inner.force, Some(&meta.operation_id))
            .await
            .map_err(|e| match e {
                // Unknown VM keeps the legacy not-found class. A real
                // teardown failure (VMM still alive, unreadable liveness
                // evidence) is an internal effect failure, not a missing
                // resource: misreporting it as NotFound hides the live VMM
                // and drives the CP into retry-to-DISPATCH_FAILED.
                ChvError::NotFound { .. } => {
                    Status::not_found(format!("{}: {}", e.error_code(), e))
                }
                _ => legacy_effector_error_status(&e),
            })?;
        self.record_applied_vm_generation(&inner.vm_id, &meta.desired_state_version)
            .await;
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "vm stopped".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn reboot_vm(
        &self,
        req: Request<proto::RebootVmRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "reboot_vm")
            .await?;
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        // Same rule as StartVm: verify the current epoch before either mode
        // can submit or call the runtime.
        self.require_current_start_authority(&inner.vm_id, "reboot")
            .await?;
        if let Some(ref authority) = self.core_authority {
            let legacy_meta = crate::legacy_core_adapter::LegacyRequestMeta {
                operation_id: meta.operation_id.clone(),
                requested_by: meta.requested_by.clone(),
                target_node_id: meta.target_node_id.clone(),
                desired_state_version: meta.desired_state_version.clone(),
                request_unix_ms: meta.request_unix_ms,
            };
            let vm_id = cellhv_core_types::VmId::new(&inner.vm_id)
                .map_err(|e| Status::invalid_argument(e.to_string()))?;
            let expected_version = legacy_expected_core_version(
                authority,
                &meta.target_node_id,
                &vm_id,
                &meta.operation_id,
            )
            .await?;
            let intent = crate::legacy_core_adapter::adapt_legacy_vm_mutation(
                &legacy_meta,
                &meta.target_node_id,
                crate::legacy_core_adapter::LegacyVmMutation::Reboot {
                    vm_id: inner.vm_id.clone(),
                    force: false,
                },
                expected_version,
            )
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
            {
                let mut cache = self.cache.lock().await;
                if cache.authorize_lease_fence_start(&inner.vm_id, &meta.operation_id) {
                    self.persist_cache(&cache).await;
                }
            }
            let accepted = match authority.submit(intent.submission).await {
                Ok(accepted) => accepted,
                Err(error) => {
                    let mut cache = self.cache.lock().await;
                    if cache.clear_lease_fence_authorization(&inner.vm_id) {
                        self.persist_cache(&cache).await;
                    }
                    return Err(map_authority_error(error));
                }
            };
            let (status, error_code, human_summary) =
                core_accept_ack_result(authority, &accepted).await;
            return Ok(Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: meta.operation_id.clone(),
                    status,
                    node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                    error_code,
                    human_summary,
                    receiver_url: String::new(),
                }),
            }));
        }

        {
            let cache = self.cache.lock().await;
            ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
                .map_err(|e| Status::failed_precondition(e.to_string()))?;
        }
        // The runtime reboot awaits the bounded boot-liveness gate; never hold
        // the global cache lock across it (an unrelated request would queue).
        self.vm_runtime
            .reboot_vm(&inner.vm_id, Some(&meta.operation_id))
            .await
            .map_err(|e| match e {
                // Preserve the existing `not_found` class for an unknown VM;
                // every other reboot failure (including a boot-liveness
                // timeout) is an internal effect failure with its code.
                ChvError::NotFound { .. } => {
                    Status::not_found(format!("{}: {}", e.error_code(), e))
                }
                _ => legacy_effector_error_status(&e),
            })?;
        self.vm_runtime
            .observe_generation(&inner.vm_id, &meta.desired_state_version)
            .await;
        let mut cache = self.cache.lock().await;
        cache.observe_vm_generation(&inner.vm_id, &meta.desired_state_version);
        // As with `StartVm`: only a successful explicit reboot lifts the
        // lease fence; a failure keeps it.
        cache.clear_lease_fence(&inner.vm_id);
        let observed_generation = cache.observed_generation.clone();
        self.persist_cache(&cache).await;
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "vm rebooted".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn delete_vm(
        &self,
        req: Request<proto::DeleteVmRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "delete_vm")
            .await?;
        if let Some(ref authority) = self.core_authority {
            let inner = req.into_inner();
            let meta = inner
                .meta
                .as_ref()
                .ok_or_else(|| Status::invalid_argument("missing meta"))?;
            let legacy_meta = crate::legacy_core_adapter::LegacyRequestMeta {
                operation_id: meta.operation_id.clone(),
                requested_by: meta.requested_by.clone(),
                target_node_id: meta.target_node_id.clone(),
                desired_state_version: meta.desired_state_version.clone(),
                request_unix_ms: meta.request_unix_ms,
            };
            let vm_id = cellhv_core_types::VmId::new(&inner.vm_id)
                .map_err(|e| Status::invalid_argument(e.to_string()))?;
            let expected_version = legacy_expected_core_version(
                authority,
                &meta.target_node_id,
                &vm_id,
                &meta.operation_id,
            )
            .await?;
            let intent = crate::legacy_core_adapter::adapt_legacy_vm_mutation(
                &legacy_meta,
                &meta.target_node_id,
                crate::legacy_core_adapter::LegacyVmMutation::Delete {
                    vm_id: inner.vm_id.clone(),
                    force: false,
                },
                expected_version,
            )
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
            let accepted = authority
                .submit(intent.submission)
                .await
                .map_err(map_authority_error)?;
            let (status, error_code, human_summary) =
                core_accept_ack_result(authority, &accepted).await;
            return Ok(Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: meta.operation_id.clone(),
                    status,
                    node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                    error_code,
                    human_summary,
                    receiver_url: String::new(),
                }),
            }));
        }

        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let observed_generation = {
            let cache = self.cache.lock().await;
            ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
                .map_err(|e| Status::failed_precondition(e.to_string()))?;
            cache.observed_generation.clone()
        };
        // #1005 review: absorbing NotFound is only safe when this node has
        // local evidence that it accepted/created this VM. A delete misrouted
        // to a node that never heard of the VM must keep surfacing instead of
        // acking `ok` while the guest runs elsewhere (the Core authority path
        // uses the same rule via its runtime-dir evidence).
        // Mirror create's guard first: a traversal-shaped id must never reach
        // the runtime-dir evidence check (`vm_runtime_dir` joins it as a path
        // component), or `..` would resolve to an existing parent and make the
        // delete look locally known.
        if !chv_common::is_safe_id(&inner.vm_id) {
            return Err(Status::invalid_argument("invalid vm_id"));
        }
        let locally_known = {
            let cache = self.cache.lock().await;
            cache.get_fragment("vm", &inner.vm_id).is_some()
                || cache.has_local_vm_tombstone(&inner.vm_id)
        } || crate::reconcile::vm_runtime_dir(&self.runtime_dir, &inner.vm_id)
            .is_dir();
        cleanup_vm_resources(
            &self.cache,
            &self.stord_socket,
            &self.nwd_socket,
            self.volume_leases.as_ref(),
            &inner.vm_id,
            Some(&meta.operation_id),
        )
        .await
        .map_err(|e| Status::internal(format!("vm cleanup failed: {}", e)))?;
        // #1005: deleting a VM that was never materialized (or whose runtime
        // entry was already force-stopped/removed) makes the runtime report
        // `NotFound { resource: "vm" }`. That is the idempotent end state of
        // the delete, not a retryable failure: the CP otherwise treats the
        // not-found rejection as `AGENT_REJECTED` and retries forever.
        // `cleanup_vm_resources` above already tolerates absent artifacts, so
        // the cache/lifecycle cleanup below is the only remaining work.
        // Every other runtime error keeps its current failure mapping. The
        // Core-authority branch above is deliberately untouched: it routes
        // through `authority.submit` and has a different tombstone contract.
        match self
            .vm_runtime
            .delete_vm(&inner.vm_id, Some(&meta.operation_id))
            .await
        {
            Ok(()) => {}
            Err(ChvError::NotFound { resource, .. }) if resource == "vm" && locally_known => {
                info!(
                    vm_id = %inner.vm_id,
                    operation_id = %meta.operation_id,
                    "delete_vm: runtime VM is already absent; treating delete as idempotent success"
                );
            }
            Err(e) => return Err(Status::not_found(e.to_string())),
        }
        {
            let mut cache = self.cache.lock().await;
            // A delete ends the VM, so its lease fence has nothing left to
            // protect. `remove_vm_state` clears it for every delete path (this
            // handler, legacy reconcile's delete pass, and the Core
            // projection); no automatic start/recovery path calls it.
            cache.remove_vm_state(&inner.vm_id);
            // Keep local proof of the delete: a retry after a lost ack finds
            // no fragment and no runtime dir, and must still converge.
            cache.record_local_vm_tombstone(&inner.vm_id, "deleted");
            self.persist_cache(&cache).await;
        }
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "vm deleted".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn resize_vm(
        &self,
        req: Request<proto::ResizeVmRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "resize_vm")
            .await?;
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        drop(cache);
        if let Some(ref authority) = self.core_authority {
            if !chv_common::is_safe_id(&inner.vm_id) {
                return Err(Status::invalid_argument("invalid vm_id"));
            }
            let vm_id = cellhv_core_types::VmId::new(inner.vm_id.clone())
                .map_err(|e| Status::invalid_argument(e.to_string()))?;
            let legacy_meta = crate::legacy_core_adapter::LegacyRequestMeta {
                operation_id: meta.operation_id.clone(),
                requested_by: meta.requested_by.clone(),
                target_node_id: meta.target_node_id.clone(),
                desired_state_version: meta.desired_state_version.clone(),
                request_unix_ms: meta.request_unix_ms,
            };
            let generation =
                crate::legacy_core_adapter::parse_generation(&meta.desired_state_version)
                    .map_err(|e| Status::invalid_argument(e.to_string()))?;
            let observed_generation = self.cache.lock().await.observed_generation.clone();
            let desired_vcpus = inner.desired_vcpus;
            let desired_memory_bytes = inner.desired_memory_bytes;
            let replay_meta = legacy_meta.clone();
            let replay_vm_id = vm_id.clone();
            if let Some(response) = try_replay_core_update_ack(
                authority,
                meta,
                &meta.target_node_id,
                &vm_id,
                &legacy_meta,
                generation,
                &observed_generation,
                |journaled| {
                    let previous = journaled
                        .resource_version
                        .get()
                        .checked_sub(1)
                        .filter(|value| *value > 0)
                        .and_then(|value| cellhv_core_types::ResourceVersion::new(value).ok())
                        .ok_or_else(|| ChvError::InvalidArgument {
                            field: "resource_version".to_owned(),
                            reason: "journaled update version has no valid predecessor".to_owned(),
                        })?;
                    let intent = crate::legacy_core_adapter::adapt_legacy_vm_resize(
                        &replay_meta,
                        &replay_meta.target_node_id,
                        replay_vm_id.as_str(),
                        desired_vcpus,
                        desired_memory_bytes,
                        journaled,
                        previous,
                    )?;
                    match intent.submission.command {
                        cellhv_core_operations::MutationCommand::UpdateVm { definition }
                            if definition == *journaled =>
                        {
                            Ok(())
                        }
                        _ => Err(ChvError::InvalidArgument {
                            field: "resize".to_owned(),
                            reason: "retry payload differs from the journaled UpdateVm".to_owned(),
                        }),
                    }
                },
            )
            .await?
            {
                return Ok(Response::new(response));
            }
            let current = authority
                .vm(vm_id.clone())
                .await
                .map_err(map_authority_error)?;
            let intent = crate::legacy_core_adapter::adapt_legacy_vm_resize(
                &legacy_meta,
                &meta.target_node_id,
                vm_id.as_str(),
                inner.desired_vcpus,
                inner.desired_memory_bytes,
                &current,
                current.resource_version,
            )
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
            let accepted = authority
                .submit(intent.submission)
                .await
                .map_err(map_authority_error)?;
            let (status, error_code, human_summary) =
                core_accept_ack_result_wait_for_terminal(authority, &accepted).await;
            return Ok(Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: meta.operation_id.clone(),
                    status,
                    node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                    error_code,
                    human_summary,
                    receiver_url: String::new(),
                }),
            }));
        }
        if let Err(error) = self
            .vm_runtime
            .resize_vm(
                &inner.vm_id,
                inner.desired_vcpus,
                inner.desired_memory_bytes,
                Some(&meta.operation_id),
            )
            .await
        {
            // Never flatten a typed failure into an opaque internal status:
            // `OutcomeUnknown` in particular must keep its error code and
            // remain a non-terminal dispatch failure so the control plane can
            // retry the idempotent request instead of recording a definitive
            // Failed outcome for a resize that may already have applied.
            return Err(match error {
                ChvError::NotFound { .. } => {
                    Status::not_found(format!("{}: {}", error.error_code(), error))
                }
                other => legacy_effector_error_status(&other),
            });
        }
        self.record_applied_vm_generation(&inner.vm_id, &meta.desired_state_version)
            .await;
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "vm resized".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn attach_volume(
        &self,
        req: Request<proto::AttachVolumeRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "attach_volume")
            .await?;
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let vol = inner
            .volume
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing volume"))?;
        if let Some(ref authority) = self.core_authority {
            // E07: core-managed authority owns the topology change. Translate
            // the legacy carrier into a durable Core AttachVolume through the
            // shared adapter (never an inline stord open), preserving the CP
            // operation id, idempotency key, and VM subject; the executor
            // then opens under the lease and hot-plugs the disk.
            let legacy_meta = crate::legacy_core_adapter::LegacyRequestMeta {
                operation_id: meta.operation_id.clone(),
                requested_by: meta.requested_by.clone(),
                target_node_id: meta.target_node_id.clone(),
                desired_state_version: meta.desired_state_version.clone(),
                request_unix_ms: meta.request_unix_ms,
            };
            let vm_id = cellhv_core_types::VmId::new(&vol.vm_id)
                .map_err(|e| Status::invalid_argument(e.to_string()))?;
            let expected_version = legacy_expected_core_version(
                authority,
                &meta.target_node_id,
                &vm_id,
                &meta.operation_id,
            )
            .await?;
            let intent = crate::legacy_core_adapter::adapt_legacy_vm_mutation(
                &legacy_meta,
                &meta.target_node_id,
                crate::legacy_core_adapter::LegacyVmMutation::AttachVolume {
                    vm_id: vol.vm_id.clone(),
                    volume_id: vol.volume_id.clone(),
                    spec_json: vol.volume_spec_json.clone(),
                },
                expected_version,
            )
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
            // B1: the submit only accepted the mutation. Wait for the
            // executor's terminal journal state so the ack never claims a
            // disk is attached before it was hot-plugged. The journal id is
            // the adapters' derived Core id (not the control-plane id).
            let core_operation_id = intent.submission.operation_id.clone();
            authority
                .submit(intent.submission)
                .await
                .map_err(map_authority_error)?;
            let outcome = await_core_topology_outcome(authority, &core_operation_id).await?;
            return Ok(Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: meta.operation_id.clone(),
                    status: outcome.status,
                    node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                    error_code: outcome.error_code,
                    human_summary: outcome.human_summary,
                    receiver_url: String::new(),
                }),
            }));
        }
        {
            let cache = self.cache.lock().await;
            ControlPlaneClient::stale_generation_check(meta, &cache, "volume", &vol.volume_id)
                .map_err(|e| Status::failed_precondition(e.to_string()))?;
        }

        let handle = match self
            .open_and_attach_volume(
                &vol.volume_id,
                &vol.vm_id,
                &vol.volume_spec_json,
                &meta.operation_id,
            )
            .await
        {
            Ok(handle) => handle,
            Err(AttachOpenError::Status(status)) => return Err(status),
            Err(AttachOpenError::Refusal(error)) => {
                // #1004: spec-level attach problems (malformed/missing nfs
                // block, relative mount path, cross-class export identity)
                // are deterministic refusals. Ack them in-band so the CP
                // terminalises `Failed/INVALID_ARGUMENT` on the first
                // dispatch instead of exhausting the retry budget.
                let observed_generation = self.cache.lock().await.observed_generation.clone();
                return Ok(Response::new(proto::AckResponse {
                    result: typed_refusal_meta(&meta.operation_id, observed_generation, &error),
                }));
            }
        };

        let mut cache = self.cache.lock().await;
        cache.volume_handles.insert(vol.volume_id.clone(), handle);
        cache.observe_generation("volume", &vol.volume_id, &meta.desired_state_version);
        cache.observe_vm_attachment_with_generation(
            &vol.vm_id,
            std::slice::from_ref(&vol.volume_id),
            &[],
            &meta.desired_state_version,
        );
        self.persist_cache(&cache).await;

        let observed_generation = cache.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "volume attached".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn detach_volume(
        &self,
        req: Request<proto::DetachVolumeRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "detach_volume")
            .await?;
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        if let Some(ref authority) = self.core_authority {
            // E07: core-managed authority owns the topology change. Translate
            // the legacy carrier into a durable Core DetachVolume through the
            // shared adapter (never an inline stord detach), preserving the
            // CP operation id, idempotency key, and VM subject. A forced
            // detach stays a legacy-only escape hatch; core mode refuses it
            // rather than silently downgrading to a non-forced detach.
            if inner.force {
                return Err(Status::invalid_argument(
                    "force detach is not supported on core-managed nodes",
                ));
            }
            let legacy_meta = crate::legacy_core_adapter::LegacyRequestMeta {
                operation_id: meta.operation_id.clone(),
                requested_by: meta.requested_by.clone(),
                target_node_id: meta.target_node_id.clone(),
                desired_state_version: meta.desired_state_version.clone(),
                request_unix_ms: meta.request_unix_ms,
            };
            let vm_id = cellhv_core_types::VmId::new(&inner.vm_id)
                .map_err(|e| Status::invalid_argument(e.to_string()))?;
            let expected_version = legacy_expected_core_version(
                authority,
                &meta.target_node_id,
                &vm_id,
                &meta.operation_id,
            )
            .await?;
            let intent = crate::legacy_core_adapter::adapt_legacy_vm_mutation(
                &legacy_meta,
                &meta.target_node_id,
                crate::legacy_core_adapter::LegacyVmMutation::DetachVolume {
                    vm_id: inner.vm_id.clone(),
                    volume_id: inner.volume_id.clone(),
                },
                expected_version,
            )
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
            // B1: same as attach — the ack reports the executor's terminal
            // outcome, not the submit-time acceptance. The journal id is the
            // adapters' derived Core id (not the control-plane id).
            let core_operation_id = intent.submission.operation_id.clone();
            authority
                .submit(intent.submission)
                .await
                .map_err(map_authority_error)?;
            let outcome = await_core_topology_outcome(authority, &core_operation_id).await?;
            return Ok(Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: meta.operation_id.clone(),
                    status: outcome.status,
                    node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                    error_code: outcome.error_code,
                    human_summary: outcome.human_summary,
                    receiver_url: String::new(),
                }),
            }));
        }

        // Extract what we need from cache, then drop the lock before I/O
        let volume_handle = {
            let cache = self.cache.lock().await;
            ControlPlaneClient::stale_generation_check(meta, &cache, "volume", &inner.volume_id)
                .map_err(|e| Status::failed_precondition(e.to_string()))?;
            cache.volume_handles.get(&inner.volume_id).cloned()
        };

        let mut stord = crate::daemon_clients::StordClient::connect(&self.stord_socket)
            .await
            .map_err(|e| Status::unavailable(format!("stord unavailable: {}", e)))?;

        stord
            .detach_volume_from_vm(
                &inner.volume_id,
                &inner.vm_id,
                inner.force,
                Some(&meta.operation_id),
            )
            .await
            .map_err(|e| Status::internal(format!("detach_volume_from_vm failed: {}", e)))?;
        // The detach is confirmed: this process no longer holds an attachment
        // proof for the pair, even if the close below fails.
        if let Some(manager) = self.volume_leases.as_ref() {
            manager.mark_detached(&inner.volume_id, &inner.vm_id);
        }

        let mut closed = true;
        if let Some(handle) = volume_handle {
            if let Err(e) = stord
                .close_volume(&inner.volume_id, &handle, Some(&meta.operation_id))
                .await
            {
                tracing::warn!(
                    volume_id = %inner.volume_id,
                    error = %e,
                    "close_volume failed after detach"
                );
                closed = false;
            }
        }
        // The volume has left the VM, so its write authority ends here. Only
        // release once the session is closed: a failed close can leave the
        // export held open, and keeping the lease is the safe direction. The
        // release is best-effort: a stale/fenced CP row is logged, never fatal.
        if closed {
            self.release_volume_lease_best_effort(&inner.volume_id, REASON_VM_STOP)
                .await;
        }

        // Re-acquire lock only for cache mutation. The detach is confirmed
        // (stord acknowledged it), so the attachment must disappear before
        // this RPC acks: otherwise the next telemetry tick would keep
        // reporting the volume as Attached at the detach generation and hide
        // a real detach failure as converged drift.
        let observed_generation = {
            let mut cache = self.cache.lock().await;
            cache.volume_handles.remove(&inner.volume_id);
            cache.observe_generation("volume", &inner.volume_id, &meta.desired_state_version);
            cache.observe_vm_detachment(&inner.vm_id, std::slice::from_ref(&inner.volume_id), &[]);
            cache.forget_pre_existing_volume(&inner.vm_id, &inner.volume_id);
            self.persist_cache(&cache).await;
            cache.observed_generation.clone()
        };

        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "volume detached".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn resize_volume(
        &self,
        req: Request<proto::ResizeVolumeRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "resize_volume")
            .await?;
        // M2.2b single-writer enforcement: fail closed in core-managed
        // mode so this legacy stord volume resize (+ hypervisor disk resize) side effect can never run behind the
        // Core authority (Core M1 does not model it).
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "resize_volume is unsupported in core-managed mode",
            ));
        }
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        {
            let cache = self.cache.lock().await;
            ControlPlaneClient::stale_generation_check(meta, &cache, "volume", &inner.volume_id)
                .map_err(|e| Status::failed_precondition(e.to_string()))?;
        }

        let mut stord = crate::daemon_clients::StordClient::connect(&self.stord_socket)
            .await
            .map_err(|e| Status::unavailable(format!("stord unavailable: {}", e)))?;

        stord
            .resize_volume(
                &inner.volume_id,
                inner.new_size_bytes,
                Some(&meta.operation_id),
            )
            .await
            .map_err(|e| Status::internal(format!("resize_volume failed: {}", e)))?;

        // Find which VM (if any) has this volume attached and notify CH
        let attached_vm = {
            let cache = self.cache.lock().await;
            cache
                .vm_attachments
                .iter()
                .find(|(_, state)| state.volume_ids.contains(&inner.volume_id))
                .map(|(vm_id, _)| vm_id.clone())
        };

        if let Some(vm_id) = attached_vm {
            if let Err(e) = self
                .vm_runtime
                .resize_disk(
                    &vm_id,
                    &inner.volume_id,
                    inner.new_size_bytes,
                    Some(&meta.operation_id),
                )
                .await
            {
                tracing::warn!(
                    vm_id = %vm_id,
                    volume_id = %inner.volume_id,
                    error = %e,
                    "vm.resize-zone failed; volume resized on disk but VM may need restart"
                );
            }
        }

        let observed_generation = {
            let mut cache = self.cache.lock().await;
            cache.observe_generation("volume", &inner.volume_id, &meta.desired_state_version);
            self.persist_cache(&cache).await;
            cache.observed_generation.clone()
        };
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "volume resized".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn snapshot_volume(
        &self,
        req: Request<proto::SnapshotVolumeRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "snapshot_volume")
            .await?;
        let replay_mode =
            crate::legacy_copy_replay::ReplayMode::from_marker(legacy_copy_replay_requested(&req));
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        // E04: the snapshot family is an execution operation, not a side
        // channel. In core-managed mode it is journaled as a Core
        // `SnapshotVolume` command and executed by the Core executor under
        // the source volume's single-writer lock. The legacy direct-stord
        // path below is unchanged for non-core-managed nodes.
        if let Some(ref authority) = self.core_authority {
            let legacy_meta = crate::legacy_core_adapter::LegacyRequestMeta {
                operation_id: meta.operation_id.clone(),
                requested_by: meta.requested_by.clone(),
                target_node_id: meta.target_node_id.clone(),
                desired_state_version: meta.desired_state_version.clone(),
                request_unix_ms: meta.request_unix_ms,
            };
            let intent = crate::legacy_core_adapter::adapt_legacy_volume_mutation(
                &legacy_meta,
                &meta.target_node_id,
                crate::legacy_core_adapter::LegacyVolumeMutation::Snapshot {
                    volume_id: inner.volume_id.clone(),
                    snapshot_name: inner.snapshot_name.clone(),
                },
            )
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
            let accepted = authority
                .submit(intent.submission)
                .await
                .map_err(map_authority_error)?;
            let (status, error_code, human_summary) =
                core_accept_ack_result_wait_for_terminal(authority, &accepted).await;
            return Ok(Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: meta.operation_id.clone(),
                    status,
                    node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                    error_code,
                    human_summary,
                    receiver_url: String::new(),
                }),
            }));
        }
        let copy_guard = match self.legacy_copy_replay.admit(
            &meta.operation_id,
            crate::legacy_copy_replay::CopyResource::Volume(inner.volume_id.clone()),
            replay_mode,
        ) {
            crate::legacy_copy_replay::Admission::Replay(result) => {
                return Ok(Response::new(proto::AckResponse {
                    result: Some(result),
                }));
            }
            crate::legacy_copy_replay::Admission::Busy(reason) => {
                let observed_generation = self.cache.lock().await.observed_generation.clone();
                return Ok(Response::new(proto::AckResponse {
                    result: Some(legacy_copy_in_progress_meta(
                        &meta.operation_id,
                        observed_generation,
                        reason,
                    )),
                }));
            }
            crate::legacy_copy_replay::Admission::Start(guard) => guard,
        };
        {
            let cache = self.cache.lock().await;
            ControlPlaneClient::stale_generation_check(meta, &cache, "volume", &inner.volume_id)
                .map_err(|e| Status::failed_precondition(e.to_string()))?;
        }

        let mut stord = crate::daemon_clients::StordClient::connect(&self.stord_socket)
            .await
            .map_err(|e| Status::unavailable(format!("stord unavailable: {}", e)))?;

        if let Err(e) = stord
            .prepare_snapshot(
                &inner.volume_id,
                &inner.snapshot_name,
                Some(&meta.operation_id),
            )
            .await
        {
            let observed_generation = self.cache.lock().await.observed_generation.clone();
            return match typed_refusal_meta(&meta.operation_id, observed_generation, &e) {
                Some(result) => {
                    copy_guard.complete(result.clone());
                    Ok(Response::new(proto::AckResponse {
                        result: Some(result),
                    }))
                }
                // Transport/internal failures stay gRPC statuses; the CP
                // retries them instead of recording a terminal refusal. The
                // guard's drop releases the operation/resource so that retry
                // can start.
                None => Err(Status::internal(format!("prepare_snapshot failed: {}", e))),
            };
        }

        let observed_generation = {
            let mut cache = self.cache.lock().await;
            cache.observe_generation("volume", &inner.volume_id, &meta.desired_state_version);
            self.persist_cache(&cache).await;
            cache.observed_generation.clone()
        };
        let result = proto::ResultMeta {
            operation_id: meta.operation_id.clone(),
            status: "ok".to_string(),
            node_observed_generation: observed_generation,
            error_code: "".to_string(),
            human_summary: "volume snapshot created".to_string(),
            receiver_url: String::new(),
        };
        copy_guard.complete(result.clone());
        Ok(Response::new(proto::AckResponse {
            result: Some(result),
        }))
    }

    async fn restore_volume(
        &self,
        req: Request<proto::RestoreVolumeRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "restore_volume")
            .await?;
        // M2.2b single-writer enforcement: fail closed in core-managed
        // mode so this legacy stord volume restore side effect can never run behind the
        // Core authority (Core M1 does not model it).
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "restore_volume is unsupported in core-managed mode",
            ));
        }
        let marker_present = legacy_copy_replay_requested(&req);
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        // #959 PR 2 restore asymmetry: a pre-#959 control plane maps every
        // non-`ok` RestoreVolume ack to terminal `Failed`/`DISPATCH_FAILED`
        // and clears the in-flight marker, so an `in_progress` ack here would
        // stop the CP observing a copy that is still running. Until PR 3
        // teaches the CP to observe legacy restores, fence restore only when
        // this dispatch carries the replay marker; without it the handler
        // keeps the exact pre-#959 behaviour (a duplicate starts the copy
        // again — no `in_progress`, no cached replay). Snapshot/clone fence in
        // both modes because the existing CP already treats their
        // `in_progress` as a non-terminal observation.
        let mut copy_guard = if marker_present {
            match self.legacy_copy_replay.admit(
                &meta.operation_id,
                crate::legacy_copy_replay::CopyResource::Volume(inner.volume_id.clone()),
                crate::legacy_copy_replay::ReplayMode::LiveAndTerminal,
            ) {
                crate::legacy_copy_replay::Admission::Replay(result) => {
                    return Ok(Response::new(proto::AckResponse {
                        result: Some(result),
                    }));
                }
                crate::legacy_copy_replay::Admission::Busy(reason) => {
                    let observed_generation = self.cache.lock().await.observed_generation.clone();
                    return Ok(Response::new(proto::AckResponse {
                        result: Some(legacy_copy_in_progress_meta(
                            &meta.operation_id,
                            observed_generation,
                            reason,
                        )),
                    }));
                }
                crate::legacy_copy_replay::Admission::Start(guard) => Some(guard),
            }
        } else {
            None
        };
        {
            let cache = self.cache.lock().await;
            ControlPlaneClient::stale_generation_check(meta, &cache, "volume", &inner.volume_id)
                .map_err(|e| Status::failed_precondition(e.to_string()))?;
        }

        let mut stord = crate::daemon_clients::StordClient::connect(&self.stord_socket)
            .await
            .map_err(|e| Status::unavailable(format!("stord unavailable: {}", e)))?;

        if let Err(e) = stord
            .restore_snapshot(
                &inner.volume_id,
                &inner.snapshot_name,
                Some(&meta.operation_id),
            )
            .await
        {
            let observed_generation = self.cache.lock().await.observed_generation.clone();
            return match typed_refusal_meta(&meta.operation_id, observed_generation, &e) {
                Some(result) => {
                    if let Some(guard) = copy_guard.take() {
                        guard.complete(result.clone());
                    }
                    Ok(Response::new(proto::AckResponse {
                        result: Some(result),
                    }))
                }
                // Transport/internal failures stay gRPC statuses; the CP
                // retries them instead of recording a terminal refusal. The
                // guard's drop releases the operation/resource so that retry
                // can start.
                None => Err(Status::internal(format!("restore_snapshot failed: {}", e))),
            };
        }

        let observed_generation = {
            let mut cache = self.cache.lock().await;
            cache.observe_generation("volume", &inner.volume_id, &meta.desired_state_version);
            self.persist_cache(&cache).await;
            cache.observed_generation.clone()
        };
        let result = proto::ResultMeta {
            operation_id: meta.operation_id.clone(),
            status: "ok".to_string(),
            node_observed_generation: observed_generation,
            error_code: "".to_string(),
            human_summary: "volume snapshot restored".to_string(),
            receiver_url: String::new(),
        };
        if let Some(guard) = copy_guard.take() {
            guard.complete(result.clone());
        }
        Ok(Response::new(proto::AckResponse {
            result: Some(result),
        }))
    }

    async fn delete_volume_snapshot(
        &self,
        req: Request<proto::DeleteVolumeSnapshotRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "delete_volume_snapshot")
            .await?;
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        // Core-managed snapshot deletion is journaled and executed by Core
        // under the volume's single-writer lock. The runtime owns the
        // provenance/generation/attachment/lease gates and calls the same
        // typed stord `DeleteSnapshot` effector the legacy path uses.
        if let Some(ref authority) = self.core_authority {
            if meta.target_node_id != inner.node_id {
                return Err(Status::invalid_argument(
                    "meta.target_node_id must match request node_id",
                ));
            }
            let legacy_meta = crate::legacy_core_adapter::LegacyRequestMeta {
                operation_id: meta.operation_id.clone(),
                requested_by: meta.requested_by.clone(),
                target_node_id: meta.target_node_id.clone(),
                desired_state_version: meta.desired_state_version.clone(),
                request_unix_ms: meta.request_unix_ms,
            };
            let intent = crate::legacy_core_adapter::adapt_legacy_volume_mutation(
                &legacy_meta,
                &inner.node_id,
                crate::legacy_core_adapter::LegacyVolumeMutation::DeleteSnapshot {
                    volume_id: inner.volume_id.clone(),
                    snapshot_name: inner.snapshot_name.clone(),
                    expected_generation: inner.expected_generation,
                    backend_class: inner.backend_class.clone(),
                    volume_spec_json: inner.volume_spec_json.clone(),
                    owner_id: inner.owner_id.clone(),
                    volume_kind: inner.volume_kind.clone(),
                },
            )
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
            let accepted = authority
                .submit(intent.submission)
                .await
                .map_err(map_authority_error)?;
            let (status, error_code, human_summary) =
                core_accept_ack_result_wait_for_terminal(authority, &accepted).await;
            return Ok(Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: meta.operation_id.clone(),
                    status,
                    node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                    error_code,
                    human_summary,
                    receiver_url: String::new(),
                }),
            }));
        }
        // Non-core-managed nodes keep the legacy direct-stord path.
        {
            let cache = self.cache.lock().await;
            ControlPlaneClient::stale_generation_check(meta, &cache, "volume", &inner.volume_id)
                .map_err(|e| Status::failed_precondition(e.to_string()))?;
        }

        let mut stord = crate::daemon_clients::StordClient::connect(&self.stord_socket)
            .await
            .map_err(|e| Status::unavailable(format!("stord unavailable: {}", e)))?;

        if let Err(e) = stord
            .delete_snapshot(
                &inner.volume_id,
                &inner.snapshot_name,
                Some(&meta.operation_id),
            )
            .await
        {
            let observed_generation = self.cache.lock().await.observed_generation.clone();
            return match typed_refusal_meta(&meta.operation_id, observed_generation, &e) {
                Some(result) => Ok(Response::new(proto::AckResponse {
                    result: Some(result),
                })),
                // Transport/internal failures stay gRPC statuses; the CP
                // retries them instead of recording a terminal refusal.
                None => Err(Status::internal(format!("delete_snapshot failed: {}", e))),
            };
        }

        let observed_generation = {
            let mut cache = self.cache.lock().await;
            cache.observe_generation("volume", &inner.volume_id, &meta.desired_state_version);
            self.persist_cache(&cache).await;
            cache.observed_generation.clone()
        };
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "volume snapshot deleted".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn clone_volume(
        &self,
        req: Request<proto::CloneVolumeRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "clone_volume")
            .await?;
        let replay_mode =
            crate::legacy_copy_replay::ReplayMode::from_marker(legacy_copy_replay_requested(&req));
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        // E04: journal the clone as a Core `CloneVolume` command. The
        // executor holds BOTH the target and source volume locks for the
        // copy window; the legacy direct-stord path below stays unchanged
        // for non-core-managed nodes.
        if let Some(ref authority) = self.core_authority {
            let legacy_meta = crate::legacy_core_adapter::LegacyRequestMeta {
                operation_id: meta.operation_id.clone(),
                requested_by: meta.requested_by.clone(),
                target_node_id: meta.target_node_id.clone(),
                desired_state_version: meta.desired_state_version.clone(),
                request_unix_ms: meta.request_unix_ms,
            };
            let intent = crate::legacy_core_adapter::adapt_legacy_volume_mutation(
                &legacy_meta,
                &meta.target_node_id,
                crate::legacy_core_adapter::LegacyVolumeMutation::Clone {
                    source_volume_id: inner.source_volume_id.clone(),
                    target_volume_id: inner.target_volume_id.clone(),
                    // The legacy clone RPC names the materialized artifact by
                    // the target volume id; the Core command carries that same
                    // name so the stord backend writes `{target}.img`.
                    clone_name: inner.target_volume_id.clone(),
                },
            )
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
            let accepted = authority
                .submit(intent.submission)
                .await
                .map_err(map_authority_error)?;
            let (status, error_code, human_summary) =
                core_accept_ack_result_wait_for_terminal(authority, &accepted).await;
            return Ok(Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: meta.operation_id.clone(),
                    status,
                    node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                    error_code,
                    human_summary,
                    receiver_url: String::new(),
                }),
            }));
        }
        let copy_guard = match self.legacy_copy_replay.admit(
            &meta.operation_id,
            crate::legacy_copy_replay::CopyResource::Clone {
                source_volume_id: inner.source_volume_id.clone(),
                target_volume_id: inner.target_volume_id.clone(),
            },
            replay_mode,
        ) {
            crate::legacy_copy_replay::Admission::Replay(result) => {
                return Ok(Response::new(proto::AckResponse {
                    result: Some(result),
                }));
            }
            crate::legacy_copy_replay::Admission::Busy(reason) => {
                let observed_generation = self.cache.lock().await.observed_generation.clone();
                return Ok(Response::new(proto::AckResponse {
                    result: Some(legacy_copy_in_progress_meta(
                        &meta.operation_id,
                        observed_generation,
                        reason,
                    )),
                }));
            }
            crate::legacy_copy_replay::Admission::Start(guard) => guard,
        };
        {
            let cache = self.cache.lock().await;
            ControlPlaneClient::stale_generation_check(
                meta,
                &cache,
                "volume",
                &inner.source_volume_id,
            )
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        }

        let mut stord = crate::daemon_clients::StordClient::connect(&self.stord_socket)
            .await
            .map_err(|e| Status::unavailable(format!("stord unavailable: {}", e)))?;

        if let Err(e) = stord
            .prepare_clone(
                &inner.source_volume_id,
                &inner.target_volume_id,
                Some(&meta.operation_id),
            )
            .await
        {
            let observed_generation = self.cache.lock().await.observed_generation.clone();
            return match typed_refusal_meta(&meta.operation_id, observed_generation, &e) {
                Some(result) => {
                    copy_guard.complete(result.clone());
                    Ok(Response::new(proto::AckResponse {
                        result: Some(result),
                    }))
                }
                // Transport/internal failures stay gRPC statuses; the CP
                // retries them instead of recording a terminal refusal. The
                // guard's drop releases the operation/resource so that retry
                // can start.
                None => Err(Status::internal(format!("prepare_clone failed: {}", e))),
            };
        }

        let observed_generation = {
            let mut cache = self.cache.lock().await;
            cache.observe_generation(
                "volume",
                &inner.source_volume_id,
                &meta.desired_state_version,
            );
            self.persist_cache(&cache).await;
            cache.observed_generation.clone()
        };
        let result = proto::ResultMeta {
            operation_id: meta.operation_id.clone(),
            status: "ok".to_string(),
            node_observed_generation: observed_generation,
            error_code: "".to_string(),
            human_summary: "volume cloned".to_string(),
            receiver_url: String::new(),
        };
        copy_guard.complete(result.clone());
        Ok(Response::new(proto::AckResponse {
            result: Some(result),
        }))
    }

    /// Read-only accept-time snapshot existence proof. This is the agent half
    /// of the control plane's pre-journal Core-managed delete fence; it never
    /// writes the cache, a generation, a session, a lease, or an artifact.
    async fn stat_volume_snapshot(
        &self,
        req: Request<proto::StatVolumeSnapshotRequest>,
    ) -> Result<Response<proto::StatVolumeSnapshotResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "stat_volume_snapshot")
            .await?;
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        if meta.target_node_id != inner.node_id {
            return Err(Status::invalid_argument(
                "meta.target_node_id must match request node_id",
            ));
        }
        let mut stord = crate::daemon_clients::StordClient::connect(&self.stord_socket)
            .await
            .map_err(|e| Status::unavailable(format!("stord unavailable: {e}")))?;
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        match stord
            .stat_snapshot(
                &inner.volume_id,
                &inner.snapshot_name,
                true,
                Some(&meta.operation_id),
            )
            .await
        {
            Ok(exists) => Ok(Response::new(proto::StatVolumeSnapshotResponse {
                result: Some(proto::ResultMeta {
                    operation_id: meta.operation_id.clone(),
                    status: chv_common::ACK_STATUS_OK.to_string(),
                    node_observed_generation: observed_generation,
                    error_code: String::new(),
                    human_summary: if exists {
                        "snapshot exists".to_string()
                    } else {
                        "snapshot does not exist".to_string()
                    },
                    receiver_url: String::new(),
                }),
                exists,
            })),
            Err(error) => match typed_refusal_meta(&meta.operation_id, observed_generation, &error)
            {
                Some(result) => Ok(Response::new(proto::StatVolumeSnapshotResponse {
                    result: Some(result),
                    exists: false,
                })),
                None => Err(Status::unavailable(format!(
                    "stat_volume_snapshot failed: {error}"
                ))),
            },
        }
    }

    /// #990: read-only artifact probe for the operator clone-target reclaim.
    ///
    /// It forwards the class/locator to stord and returns the observed facts.
    /// Deliberately no cache mutation and no generation write: the probe is
    /// not a reconcile observation of the volume. A stord/agent transport
    /// failure is a retryable gRPC status, so the caller can never mistake an
    /// unreachable backend for `exists=false`.
    async fn probe_volume_artifact(
        &self,
        req: Request<proto::ProbeVolumeArtifactRequest>,
    ) -> Result<Response<proto::ProbeVolumeArtifactResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "probe_volume_artifact")
            .await?;
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;

        let mut stord = crate::daemon_clients::StordClient::connect(&self.stord_socket)
            .await
            .map_err(|e| Status::unavailable(format!("stord unavailable: {}", e)))?;
        let stat = stord
            .stat_volume(
                &inner.volume_id,
                &inner.backend_class,
                &inner.locator,
                Some(&meta.operation_id),
            )
            .await
            .map_err(|e| match e {
                // A transport/backend outage stays retryable: the caller
                // must not free a target id on an unknown artifact state.
                ChvError::BackendUnavailable { .. } => Status::unavailable(e.to_string()),
                other => Status::failed_precondition(other.to_string()),
            })?;

        Ok(Response::new(proto::ProbeVolumeArtifactResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                error_code: "".to_string(),
                human_summary: "volume artifact probed".to_string(),
                receiver_url: String::new(),
            }),
            exists: stat.exists,
            part_in_flight: stat.part_in_flight,
            size_bytes: stat.size_bytes,
        }))
    }

    async fn pause_node_scheduling(
        &self,
        req: Request<proto::PauseNodeSchedulingRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "pause_node_scheduling")
            .await?;
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let mut cache = self.cache.lock().await;
        if let Err(e) = cache.transition_node_state(NodeState::Degraded) {
            return Err(Status::failed_precondition(e.to_string()));
        }
        self.persist_cache(&cache).await;
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: cache.observed_generation.clone(),
                error_code: "".to_string(),
                human_summary: "node scheduling paused".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn resume_node_scheduling(
        &self,
        req: Request<proto::ResumeNodeSchedulingRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "resume_node_scheduling")
            .await?;
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let mut cache = self.cache.lock().await;
        if let Err(e) = cache.transition_node_state(NodeState::TenantReady) {
            return Err(Status::failed_precondition(e.to_string()));
        }
        self.persist_cache(&cache).await;
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: cache.observed_generation.clone(),
                error_code: "".to_string(),
                human_summary: "node scheduling resumed".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn drain_node(
        &self,
        req: Request<proto::DrainNodeRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "drain_node")
            .await?;
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let mut cache = self.cache.lock().await;
        if let Err(e) = cache.transition_node_state(NodeState::Draining) {
            return Err(Status::failed_precondition(e.to_string()));
        }
        self.persist_cache(&cache).await;
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: cache.observed_generation.clone(),
                error_code: "".to_string(),
                human_summary: "node draining".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn enter_maintenance(
        &self,
        req: Request<proto::EnterMaintenanceRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "enter_maintenance")
            .await?;
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let mut cache = self.cache.lock().await;
        if let Err(e) = cache.transition_node_state(NodeState::Maintenance) {
            return Err(Status::failed_precondition(e.to_string()));
        }
        self.persist_cache(&cache).await;
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: cache.observed_generation.clone(),
                error_code: "".to_string(),
                human_summary: "node entering maintenance".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn exit_maintenance(
        &self,
        req: Request<proto::ExitMaintenanceRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "exit_maintenance")
            .await?;
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let mut cache = self.cache.lock().await;
        if let Err(e) = cache.transition_node_state(NodeState::Bootstrapping) {
            return Err(Status::failed_precondition(e.to_string()));
        }
        self.persist_cache(&cache).await;
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: cache.observed_generation.clone(),
                error_code: "".to_string(),
                human_summary: "node exiting maintenance".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn remove_node(
        &self,
        _req: Request<proto::RemoveNodeRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        // Node removal is a control-plane lifecycle authority: the control
        // plane tombstones identity after stop-and-confirm. An agent must
        // never remove the node it runs on (and cannot revoke its own
        // certificate as a fence).
        Err(Status::unimplemented(
            "remove_node is a control-plane lifecycle action",
        ))
    }

    async fn pause_vm(
        &self,
        req: Request<proto::PauseVmRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "pause_vm")
            .await?;
        // M2.2b single-writer enforcement: fail closed in core-managed
        // mode so this legacy hypervisor pause side effect can never run behind the
        // Core authority (Core M1 does not model it).
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "pause_vm is unsupported in core-managed mode",
            ));
        }
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        drop(cache);
        self.vm_runtime
            .pause_vm(&inner.vm_id, Some(&meta.operation_id))
            .await
            .map_err(|e| Status::internal(e.to_string()))?;
        self.record_applied_vm_generation(&inner.vm_id, &meta.desired_state_version)
            .await;
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "vm paused".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn resume_vm(
        &self,
        req: Request<proto::ResumeVmRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "resume_vm")
            .await?;
        // M2.2b single-writer enforcement: fail closed in core-managed
        // mode so this legacy hypervisor resume side effect can never run behind the
        // Core authority (Core M1 does not model it).
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "resume_vm is unsupported in core-managed mode",
            ));
        }
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        // D-CL1 rule 8: resuming a guest whose vCPUs were paused under a lost
        // epoch puts them back on a stale writer, exactly like StartVm. A
        // confirmed pause fences the VM and the ladder does not advance to a
        // stop, so this explicit gate is the only thing between a `paused`
        // fence and a resuming guest. A successful resume does NOT lift the
        // fence: contract §4 rule 8 names only a successful explicit
        // StartVm/RebootVm or a delete.
        let fence = {
            let cache = self.cache.lock().await;
            cache.lease_fence(&inner.vm_id).cloned()
        };
        self.require_current_start_authority(&inner.vm_id, "resume")
            .await?;
        if let Some(fence) = fence {
            tracing::info!(
                marker = "NFS_LEASE_FENCED",
                vm_id = %inner.vm_id,
                volume_id = %fence.volume_id,
                epoch = fence.epoch,
                operation_id = %meta.operation_id,
                "explicit resume admitted under the current nfs write epoch; the lease fence is retained"
            );
        }
        let cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        drop(cache);
        self.vm_runtime
            .resume_vm(&inner.vm_id, Some(&meta.operation_id))
            .await
            .map_err(|e| Status::internal(e.to_string()))?;
        self.record_applied_vm_generation(&inner.vm_id, &meta.desired_state_version)
            .await;
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "vm resumed".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn power_button_vm(
        &self,
        req: Request<proto::PowerButtonVmRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "power_button_vm")
            .await?;
        // M2.2b single-writer enforcement: fail closed in core-managed
        // mode so this legacy hypervisor power-button side effect can never run behind the
        // Core authority (Core M1 does not model it).
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "power_button_vm is unsupported in core-managed mode",
            ));
        }
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        drop(cache);
        self.vm_runtime
            .power_button(&inner.vm_id, Some(&meta.operation_id))
            .await
            .map_err(|e| Status::internal(e.to_string()))?;
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "vm power button pressed".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn add_disk(
        &self,
        req: Request<proto::AddDiskRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "add_disk")
            .await?;
        // M2.2b single-writer enforcement: fail closed in core-managed
        // mode so this legacy live device topology side effect can never run behind the
        // Core authority (Core M1 does not model it).
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "add_disk is unsupported in core-managed mode",
            ));
        }
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        drop(cache);
        // #985: the request may carry a declared volume format. Normalise it
        // through the same shared helper Cloud Hypervisor config building
        // uses; an unknown token is a caller error, never passed through.
        // Absent keeps autodetect (old CP/old agent shape).
        let image_type = match inner.image_type.as_deref() {
            None => None,
            Some(raw) => Some(
                chv_hypervisor_api::resources::normalize_declared_image_type(raw)
                    .map_err(|reason| Status::invalid_argument(format!("image_type {reason}")))?
                    .to_string(),
            ),
        };
        let params = chv_hypervisor_api::AddDiskParams {
            path: std::path::PathBuf::from(&inner.disk_path),
            read_only: inner.read_only,
            id: if inner.disk_id.is_empty() {
                None
            } else {
                Some(inner.disk_id.clone())
            },
            image_type,
            direct: false,
        };
        self.vm_runtime
            .add_disk(&inner.vm_id, &params, Some(&meta.operation_id))
            .await
            .map_err(|e| Status::internal(e.to_string()))?;
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "disk added".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn remove_device(
        &self,
        req: Request<proto::RemoveDeviceRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "remove_device")
            .await?;
        // M2.2b single-writer enforcement: fail closed in core-managed
        // mode so this legacy live device topology side effect can never run behind the
        // Core authority (Core M1 does not model it).
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "remove_device is unsupported in core-managed mode",
            ));
        }
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        drop(cache);
        self.vm_runtime
            .remove_device(&inner.vm_id, &inner.device_id, Some(&meta.operation_id))
            .await
            .map_err(|e| Status::internal(e.to_string()))?;
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "device removed".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn add_net(
        &self,
        req: Request<proto::AddNetRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "add_net")
            .await?;
        // M2.2b single-writer enforcement: fail closed in core-managed
        // mode so this legacy live device topology side effect can never run behind the
        // Core authority (Core M1 does not model it).
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "add_net is unsupported in core-managed mode",
            ));
        }
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        drop(cache);
        let params = chv_hypervisor_api::AddNetParams {
            tap_name: inner.tap_name.clone(),
            mac_address: inner.mac_address.clone(),
            id: if inner.net_id.is_empty() {
                None
            } else {
                Some(inner.net_id.clone())
            },
        };
        self.vm_runtime
            .add_net(&inner.vm_id, &params, Some(&meta.operation_id))
            .await
            .map_err(|e| Status::internal(e.to_string()))?;
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "network interface added".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn resize_disk(
        &self,
        req: Request<proto::ResizeDiskRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "resize_disk")
            .await?;
        // M2.2b single-writer enforcement: fail closed in core-managed
        // mode so this legacy live device topology side effect can never run behind the
        // Core authority (Core M1 does not model it).
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "resize_disk is unsupported in core-managed mode",
            ));
        }
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        drop(cache);
        self.vm_runtime
            .resize_disk(
                &inner.vm_id,
                &inner.disk_id,
                inner.new_size_bytes,
                Some(&meta.operation_id),
            )
            .await
            .map_err(|e| Status::internal(e.to_string()))?;
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "disk resized".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn snapshot_vm(
        &self,
        req: Request<proto::SnapshotVmRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "snapshot_vm")
            .await?;
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        // E04: journal the VM snapshot as a Core `SnapshotVm` command. The
        // executor pauses a running guest, snapshots the consistent paused
        // state, and resumes it; the legacy direct-hypervisor path below is
        // unchanged for non-core-managed nodes.
        if let Some(ref authority) = self.core_authority {
            let legacy_meta = crate::legacy_core_adapter::LegacyRequestMeta {
                operation_id: meta.operation_id.clone(),
                requested_by: meta.requested_by.clone(),
                target_node_id: meta.target_node_id.clone(),
                desired_state_version: meta.desired_state_version.clone(),
                request_unix_ms: meta.request_unix_ms,
            };
            let vm_id = cellhv_core_types::VmId::new(&inner.vm_id)
                .map_err(|e| Status::invalid_argument(e.to_string()))?;
            let expected_version = authority_vm_version_or_status(authority, vm_id).await?;
            let intent = crate::legacy_core_adapter::adapt_legacy_vm_mutation(
                &legacy_meta,
                &meta.target_node_id,
                crate::legacy_core_adapter::LegacyVmMutation::Snapshot {
                    vm_id: inner.vm_id.clone(),
                    // The legacy RPC carries the artifact path in
                    // `destination`; the Core command carries that same path
                    // as its snapshot name so the hypervisor writes the
                    // caller-selected artifact.
                    snapshot_name: inner.destination.clone(),
                },
                expected_version,
            )
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
            let accepted = authority
                .submit(intent.submission)
                .await
                .map_err(map_authority_error)?;
            let (status, error_code, human_summary) =
                core_accept_ack_result_wait_for_terminal(authority, &accepted).await;
            return Ok(Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: meta.operation_id.clone(),
                    status,
                    node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                    error_code,
                    human_summary,
                    receiver_url: String::new(),
                }),
            }));
        }
        let cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        drop(cache);
        self.vm_runtime
            .snapshot_vm(&inner.vm_id, &inner.destination, Some(&meta.operation_id))
            .await
            .map_err(|e| Status::internal(e.to_string()))?;
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "vm snapshot taken".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn restore_snapshot(
        &self,
        req: Request<proto::RestoreSnapshotRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "restore_snapshot")
            .await?;
        // M2.2b single-writer enforcement: fail closed in core-managed
        // mode so this legacy hypervisor snapshot restore side effect can never run behind the
        // Core authority (Core M1 does not model it).
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "restore_snapshot is unsupported in core-managed mode",
            ));
        }
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        drop(cache);
        self.vm_runtime
            .restore_snapshot(&inner.vm_id, &inner.source, Some(&meta.operation_id))
            .await
            .map_err(|e| Status::internal(e.to_string()))?;
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "snapshot restored".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn coredump_vm(
        &self,
        req: Request<proto::CoredumpVmRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "coredump_vm")
            .await?;
        // M2.2b single-writer enforcement: fail closed in core-managed
        // mode so this legacy hypervisor coredump side effect can never run behind the
        // Core authority (Core M1 does not model it).
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "coredump_vm is unsupported in core-managed mode",
            ));
        }
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        drop(cache);
        self.vm_runtime
            .coredump(&inner.vm_id, &inner.destination, Some(&meta.operation_id))
            .await
            .map_err(|e| Status::internal(e.to_string()))?;
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "vm coredump complete".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn start_network(
        &self,
        req: Request<proto::StartNetworkRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "start_network")
            .await?;
        // M2.2b single-writer enforcement: fail closed in core-managed mode so
        // no legacy nwd side effect runs behind the Core authority.
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "start_network is unsupported in core-managed mode",
            ));
        }
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "network", &inner.network_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        let spec_json = cache
            .get_fragment("network", &inner.network_id)
            .map(|f| f.spec_json.clone())
            .unwrap_or_default();
        let spec = serde_json::from_slice::<serde_json::Value>(&spec_json).unwrap_or_default();
        let bridge = spec
            .get("bridge_name")
            .and_then(|v| v.as_str())
            .unwrap_or("br0");
        let cidr = spec
            .get("cidr")
            .and_then(|v| v.as_str())
            .unwrap_or("10.0.0.0/24");
        let gateway = spec.get("gateway").and_then(|v| v.as_str()).unwrap_or("");
        let l2 = network_l2_from_fragment(&spec);
        drop(cache);

        let mut nwd = crate::daemon_clients::NwdClient::connect(&self.nwd_socket)
            .await
            .map_err(|e| Status::unavailable(format!("nwd unavailable: {}", e)))?;

        nwd.ensure_network_topology(
            &inner.network_id,
            bridge,
            cidr,
            gateway,
            l2.as_ref(),
            Some(&meta.operation_id),
        )
        .await
        .map_err(|e| Status::internal(format!("ensure_network_topology failed: {}", e)))?;

        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "network started".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn stop_network(
        &self,
        req: Request<proto::StopNetworkRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "stop_network")
            .await?;
        // M2.2b single-writer enforcement: fail closed in core-managed mode so
        // no legacy nwd side effect runs behind the Core authority.
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "stop_network is unsupported in core-managed mode",
            ));
        }
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "network", &inner.network_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        drop(cache);

        let mut nwd = crate::daemon_clients::NwdClient::connect(&self.nwd_socket)
            .await
            .map_err(|e| Status::unavailable(format!("nwd unavailable: {}", e)))?;

        nwd.delete_network_topology(&inner.network_id, Some(&meta.operation_id))
            .await
            .map_err(|e| Status::internal(format!("delete_network_topology failed: {}", e)))?;

        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "network stopped".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn restart_network(
        &self,
        req: Request<proto::RestartNetworkRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "restart_network")
            .await?;
        // M2.2b single-writer enforcement: fail closed in core-managed mode so
        // no legacy nwd side effect runs behind the Core authority.
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "restart_network is unsupported in core-managed mode",
            ));
        }
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "network", &inner.network_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        let spec_json = cache
            .get_fragment("network", &inner.network_id)
            .map(|f| f.spec_json.clone())
            .unwrap_or_default();
        let spec = serde_json::from_slice::<serde_json::Value>(&spec_json).unwrap_or_default();
        let bridge = spec
            .get("bridge_name")
            .and_then(|v| v.as_str())
            .unwrap_or("br0");
        let cidr = spec
            .get("cidr")
            .and_then(|v| v.as_str())
            .unwrap_or("10.0.0.0/24");
        let gateway = spec.get("gateway").and_then(|v| v.as_str()).unwrap_or("");
        let l2 = network_l2_from_fragment(&spec);
        drop(cache);

        let mut nwd = crate::daemon_clients::NwdClient::connect(&self.nwd_socket)
            .await
            .map_err(|e| Status::unavailable(format!("nwd unavailable: {}", e)))?;

        nwd.delete_network_topology(&inner.network_id, Some(&meta.operation_id))
            .await
            .map_err(|e| Status::internal(format!("delete_network_topology failed: {}", e)))?;
        nwd.ensure_network_topology(
            &inner.network_id,
            bridge,
            cidr,
            gateway,
            l2.as_ref(),
            Some(&meta.operation_id),
        )
        .await
        .map_err(|e| Status::internal(format!("ensure_network_topology failed: {}", e)))?;

        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "network restarted".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn ping_vmm(
        &self,
        req: Request<proto::PingVmmRequest>,
    ) -> Result<Response<proto::PingVmmResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "ping_vmm")
            .await?;
        let inner = req.into_inner();
        let result = self
            .vm_runtime
            .ping(&inner.vm_id)
            .await
            .map_err(|e| Status::internal(e.to_string()))?;
        Ok(Response::new(proto::PingVmmResponse { alive: result }))
    }

    async fn migrate_vm(
        &self,
        req: Request<proto::MigrateVmRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        // E09: the dispatch instant scopes cancel tombstones to the attempt
        // they can target. A `CancelMigration` left over from a failed attempt
        // reuses the same stable operation id and must not abort a retry's
        // freshly-registered task.
        let dispatch_started = Instant::now();
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "migrate_vm")
            .await?;
        // M2.2b single-writer enforcement: fail closed in core-managed
        // mode so this legacy live migration side effect can never run behind the
        // Core authority (Core M1 does not model it).
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "migrate_vm is unsupported in core-managed mode",
            ));
        }
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let operation_id = meta.operation_id.clone();

        let my_node_id = {
            let cache = self.cache.lock().await;
            if cache.connectivity_state == crate::connectivity::ConnectivityState::Disconnected {
                return Err(Status::failed_precondition(
                    "control plane unreachable — VM migration denied to prevent split-brain",
                ));
            }
            cache.node_id.clone()
        };

        let role = crate::migration::determine_role(
            &my_node_id,
            &inner.source_node_id,
            &inner.destination_node_id,
        )
        .ok_or_else(|| {
            Status::invalid_argument(format!(
                "this node ({}) is neither source ({}) nor destination ({})",
                my_node_id, inner.source_node_id, inner.destination_node_id
            ))
        })?;

        let vm_id = inner.vm_id.clone();
        let vm_runtime = self.vm_runtime.clone();
        // E09: only the destination arm binds a receiver socket; its bound
        // URL rides the ack so the CP can hand it to the source. Every
        // other ack (and the source arm) leaves it empty.
        let mut receiver_url_for_ack = String::new();

        match role {
            crate::migration::MigrationRole::Source => {
                // Source agent: initiate disk pre-copy then send-migration.
                let dest_host = crate::migration::extract_destination_host(&inner);
                // E09: prefer the destination agent's bound receiver URL
                // carried by the CP in the config; an empty value keeps the
                // legacy fixed-port fallback.
                let destination_url = crate::migration::resolve_source_destination_url(
                    &dest_host,
                    inner.config.as_ref(),
                );

                // Build the cache-derived candidate volume list. Shared-
                // storage mode ignores it (see build_source_disk_config):
                // the destination already holds standby opens, so the source
                // must not run a disk migration at all.
                let attached_volumes = {
                    let cache = self.cache.lock().await;
                    let vol_ids = cache
                        .vm_attachment_state(&vm_id)
                        .map(|a| a.volume_ids.clone())
                        .unwrap_or_default();
                    let mut volumes = Vec::new();
                    for vol_id in vol_ids {
                        if let Some(handle) = cache.volume_handles.get(&vol_id).cloned() {
                            volumes.push(crate::migration::MigrationVolume {
                                volume_id: vol_id,
                                attachment_handle: handle,
                            });
                        }
                    }
                    volumes
                };

                // Issue #663 MEDIUM-1: the control plane's explicit
                // tokenless marker is honored only when this agent's own
                // development gate is also on. A CP that (wrongly) asks for
                // tokenless dispatch against a production agent fails here,
                // before any volume is handed to stord.
                let cp_requested_insecure = inner
                    .config
                    .as_ref()
                    .is_some_and(|c| c.allow_insecure_unauthenticated);
                if cp_requested_insecure && !self.allow_insecure_migration_dispatch {
                    return Err(Status::failed_precondition(
                        "control plane requested a tokenless disk migration \
                         (allow_insecure_unauthenticated = true) but this agent has \
                         allow_insecure_migration_dispatch = false; refusing the migration",
                    ));
                }
                let allow_insecure_unauthenticated =
                    cp_requested_insecure && self.allow_insecure_migration_dispatch;

                let disk_config = build_source_disk_config(
                    inner.config.as_ref(),
                    attached_volumes,
                    &dest_host,
                    self.stord_socket.clone(),
                    allow_insecure_unauthenticated,
                );

                // E09 B1/H6: source-side guards before any transfer starts.
                //
                // - An unresolved intent means an earlier dispatch may already
                //   have entered `send-migration`; a second memory stream for
                //   the same guest must never be started.
                // - Shared-storage mode requires O_DIRECT on every migratable
                //   disk (contract §5.1, `MIGRATION_DISK_BUFFERED_IO`). The CP
                //   computes `direct=true` from the volume row, but the agent
                //   refuses on what it actually applied: buffered page-cache
                //   pages on the source would be invisible to the destination.
                if inner
                    .config
                    .as_ref()
                    .is_some_and(|c| c.mode == proto::MigrationMode::SharedStorageMemory as i32)
                {
                    let (buffered, unresolved) = {
                        let cache = self.cache.lock().await;
                        (
                            cache.buffered_nfs_volumes(&vm_id),
                            cache
                                .migration_intent(&vm_id)
                                .map(|intent| intent.operation_id.clone()),
                        )
                    };
                    if let Some(existing) = unresolved {
                        tracing::warn!(
                            marker = "MIGRATION_INTENT_UNRESOLVED",
                            vm_id = %vm_id,
                            operation_id = %operation_id,
                            existing_operation_id = %existing,
                            "source agent: refusing a second source dispatch for a VM with an \
                             unresolved migration intent"
                        );
                        return Err(Status::failed_precondition(format!(
                            "MIGRATION_IN_PROGRESS: vm {vm_id} has an unresolved migration \
                             intent ({existing}); refusing another source dispatch"
                        )));
                    }
                    let buffered = match buffered {
                        Ok(buffered) => buffered,
                        Err(error) => {
                            // #869 fail-closed: the source cannot prove the
                            // disk open mode it applied, so it must not admit
                            // the shared-storage transfer. "Unknown" is
                            // refused, not treated as "all direct".
                            tracing::warn!(
                                marker = "MIGRATION_DISK_SPEC_UNRESOLVED",
                                vm_id = %vm_id,
                                operation_id = %operation_id,
                                error = %error,
                                "source agent: refusing shared-storage migration because the \
                                 applied disk spec could not be resolved"
                            );
                            return Err(Status::failed_precondition(format!(
                                "MIGRATION_DISK_SPEC_UNRESOLVED: the applied disk spec for vm \
                                 {vm_id} could not be resolved ({error}); refusing \
                                 shared-storage migration because O_DIRECT cannot be proven"
                            )));
                        }
                    };
                    if !buffered.is_empty() {
                        tracing::warn!(
                            marker = "MIGRATION_DISK_BUFFERED_IO",
                            vm_id = %vm_id,
                            operation_id = %operation_id,
                            volumes = %buffered.join(","),
                            "source agent: refusing shared-storage migration with a buffered disk"
                        );
                        return Err(Status::failed_precondition(format!(
                            "MIGRATION_DISK_BUFFERED_IO: volumes {buffered:?} are not opened \
                             with direct=true; shared-storage migration requires O_DIRECT on \
                             every migratable disk"
                        )));
                    }
                }

                // Build a progress reporter that enqueues migration progress to the
                // control plane via the cache's pending message queue.
                let cache_for_reporter = self.cache.clone();
                let progress_reporter = crate::migration::make_progress_reporter(move |progress| {
                    let msg =
                        crate::cache::PendingControlPlaneMessage::migration_progress(progress);
                    // Best-effort: if lock is held, skip rather than block.
                    if let Ok(mut cache) = cache_for_reporter.try_lock() {
                        cache.enqueue_pending_message(msg);
                    } else {
                        tracing::warn!("cache locked, skipping migration progress enqueue");
                    }
                });

                tracing::info!(
                    vm_id = %vm_id,
                    operation_id = %operation_id,
                    destination_url = %destination_url,
                    volume_count = disk_config.volumes.len(),
                    "source agent: ACKing migrate_vm, spawning disk+memory migration task"
                );

                // Track the spawned migration so it can be cancelled by
                // operator request and aborted on agent shutdown. Without
                // this, the JoinHandle was dropped on the floor and the agent
                // had no way to abort, reap, or surface terminal failure.
                let cancel_token = CancellationToken::new();
                let transfer = Arc::new(TransferWindow::default());
                let transfer_for_task = transfer.clone();
                let registry = self.migration_tasks.clone();
                let op_id_for_task = operation_id.clone();
                let op_id_for_log = operation_id.clone();
                let node_id_for_task = my_node_id.clone();
                let cancel_for_task = cancel_token.clone();
                let vm_id_for_reaper = vm_id.clone();
                // B1: the sink lets the migration future persist the durable
                // intent immediately before `send-migration`, not here: a
                // failure during disk pre-copy is provably pre-send.
                let intent_sink = Some(crate::migration::SourceIntentSink::new(
                    self.cache.clone(),
                    self.cache_path.clone(),
                    inner.destination_node_id.clone(),
                ));
                let leases_for_reaper = self.volume_leases.clone();
                let cache_for_failure = self.cache.clone();
                let node_id_for_failure = my_node_id.clone();
                let vm_id_for_failure = vm_id.clone();
                let op_id_for_failure = operation_id.clone();
                let handle = tokio::spawn(async move {
                    crate::migration::source_migration_with_disk_precopy(
                        vm_runtime,
                        vm_id,
                        op_id_for_task,
                        node_id_for_task,
                        destination_url,
                        disk_config,
                        Some(progress_reporter),
                        cancel_for_task,
                        transfer_for_task,
                        intent_sink,
                    )
                    .await
                });
                let abort_handle = handle.abort_handle();
                self.migration_tasks.insert_with_transfer_window(
                    operation_id.clone(),
                    abort_handle,
                    cancel_token,
                    transfer,
                    dispatch_started,
                );

                // Reaper: await the task, log terminal status, remove from registry.
                let reap_op = operation_id.clone();
                tokio::spawn(async move {
                    match handle.await {
                        Ok(Ok(())) => {
                            // E09: `Ok(())` is only returned after
                            // `send_migration` succeeded, so the CP is about
                            // to activate the destination at E+1. Mark this
                            // node's E hints as handed off exactly once so
                            // the renewal tick does not mistake the expected
                            // NFS_LEASE_STALE for authority loss.
                            if let Some(manager) = leases_for_reaper {
                                manager.mark_handed_off(&vm_id_for_reaper).await;
                            }
                            tracing::info!(
                                operation_id = %op_id_for_log,
                                "source migration task completed"
                            );
                        }
                        Ok(Err(e)) => {
                            enqueue_migration_failure(
                                &cache_for_failure,
                                &node_id_for_failure,
                                &vm_id_for_failure,
                                &op_id_for_failure,
                            );
                            tracing::error!(
                                operation_id = %op_id_for_log,
                                error = %e,
                                "source migration task failed"
                            );
                        }
                        Err(join_err) if join_err.is_cancelled() => tracing::warn!(
                            operation_id = %op_id_for_log,
                            "source migration task aborted"
                        ),
                        Err(join_err) => {
                            enqueue_migration_failure(
                                &cache_for_failure,
                                &node_id_for_failure,
                                &vm_id_for_failure,
                                &op_id_for_failure,
                            );
                            tracing::error!(
                                operation_id = %op_id_for_log,
                                error = %join_err,
                                "source migration task panicked"
                            );
                        }
                    }
                    registry.remove(&reap_op);
                });
            }
            crate::migration::MigrationRole::Destination => {
                // E09 B1: this node is now explicitly the destination for the
                // VM, so any source intent it recorded earlier is obsolete.
                // Keeping it would block every later automatic restart of the
                // received guest after it migrated back here.
                //
                // It is only obsolete if this node is no longer the source: an
                // intent whose migration task is still registered here means a
                // send for the same guest may be in flight, and receiving into
                // it would create the second writer this whole handoff exists
                // to prevent. Refuse instead of clearing.
                {
                    let stale = {
                        let cache = self.cache.lock().await;
                        cache
                            .migration_intent(&vm_id)
                            .map(|intent| intent.operation_id.clone())
                    };
                    if let Some(stale) = stale {
                        if self.migration_tasks.contains(&stale) {
                            tracing::warn!(
                                marker = "MIGRATION_IN_PROGRESS",
                                vm_id = %vm_id,
                                operation_id = %operation_id,
                                source_operation_id = %stale,
                                "destination agent: refusing to receive a VM whose source \
                                 migration task is still running on this node"
                            );
                            return Err(Status::failed_precondition(format!(
                                "MIGRATION_IN_PROGRESS: vm {vm_id} is still the source of \
                                 migration {stale} on this node; refusing to receive it"
                            )));
                        }
                        let mut cache = self.cache.lock().await;
                        if let Some(cleared) = cache.clear_migration_intent(&vm_id) {
                            tracing::info!(
                                vm_id = %vm_id,
                                operation_id = %operation_id,
                                stale_operation_id = %cleared.operation_id,
                                "destination agent: cleared a stale source migration intent"
                            );
                            if let Some(ref path) = self.cache_path {
                                if let Err(e) = cache.save(path).await {
                                    tracing::warn!(
                                        vm_id = %vm_id,
                                        error = %e,
                                        "failed to persist the cleared migration intent"
                                    );
                                }
                            }
                        }
                    }
                }
                // Destination agent: open receive-migration socket bound
                // exactly to `[migration] advertise_address` (E09 §5.7). The
                // memory stream is plaintext TCP; a wildcard bind or a guessed
                // management/interface address would expose it outside the
                // exclusive migration segment, so absence fails closed.
                let Some(bind_addr) = self.migration_advertise_addr else {
                    let error = ChvError::InvalidArgument {
                        field: "[migration] advertise_address".to_string(),
                        reason: "MIGRATION_NETWORK_UNISOLATED: shared-storage migration \
                                 requires [migration] advertise_address; this agent will not \
                                 bind 0.0.0.0 or guess an interface address for the migration \
                                 receiver"
                            .to_string(),
                    };
                    tracing::warn!(
                        marker = "MIGRATION_NETWORK_UNISOLATED",
                        vm_id = %vm_id,
                        operation_id = %operation_id,
                        error = %error,
                        "destination agent: refusing the migration receiver without an \
                         advertised migration address"
                    );
                    return Err(Status::failed_precondition(error.to_string()));
                };
                let (port, probe_listener) = crate::migration::allocate_migration_port(bind_addr)
                    .map_err(|e| {
                    Status::resource_exhausted(format!("failed to allocate migration port: {}", e))
                })?;
                // The probe only proves the port is free. Cloud Hypervisor
                // binds it in the spawned task, so release it here or the
                // receiver races the probe and fails with EADDRINUSE.
                drop(probe_listener);
                let receiver_url = crate::migration::build_receiver_url(bind_addr, port);
                receiver_url_for_ack = receiver_url.clone();

                tracing::info!(
                    vm_id = %vm_id,
                    operation_id = %operation_id,
                    receiver_url = %receiver_url,
                    "destination agent: ACKing migrate_vm, spawning receive-migration task"
                );

                // Destination side has no cooperative cancel-aware variant yet
                // (CH receive-migration is a single blocking call). The task
                // still marks the transfer window so a cancel during the VMM
                // transfer is not confirmed or force-dropped.
                let cancel_token = CancellationToken::new();
                let transfer = Arc::new(TransferWindow::default());
                let transfer_for_task = transfer.clone();
                let registry = self.migration_tasks.clone();
                let op_id_for_log = operation_id.clone();
                let cache_for_failure = self.cache.clone();
                let node_id_for_failure = my_node_id.clone();
                let vm_id_for_failure = vm_id.clone();
                let op_id_for_failure = operation_id.clone();
                let readiness_runtime = vm_runtime.clone();
                let handle = crate::migration::spawn_destination_migration(
                    vm_runtime,
                    vm_id,
                    operation_id.clone(),
                    receiver_url,
                    transfer_for_task,
                );
                let abort_handle = handle.abort_handle();
                self.migration_tasks.insert_with_transfer_window(
                    operation_id.clone(),
                    abort_handle,
                    cancel_token,
                    transfer,
                    dispatch_started,
                );

                // H1: do not ACK the control plane until Cloud Hypervisor
                // actually owns the receiver socket. The pre-ACK reservation
                // only proves the port was free; the source would otherwise
                // be allowed to dial a not-yet-listening endpoint.
                if let Err(e) = readiness_runtime
                    .receive_migration_ready(&receiver_url_for_ack, Duration::from_secs(5))
                    .await
                {
                    tracing::error!(
                        vm_id = %vm_id_for_failure,
                        operation_id = %operation_id,
                        receiver_url = %receiver_url_for_ack,
                        error = %e,
                        "destination agent: receiver never became ready"
                    );
                    return Err(Status::unavailable(format!(
                        "destination migration receiver did not bind: {e}"
                    )));
                }
                tracing::info!(
                    vm_id = %vm_id_for_failure,
                    operation_id = %operation_id,
                    receiver_url = %receiver_url_for_ack,
                    "destination agent: receiver is listening"
                );

                let reap_op = operation_id.clone();
                tokio::spawn(async move {
                    match handle.await {
                        // E09 §5.5: the receiver completing *is* the cutover.
                        // Tell the control plane, or a source probe that lost
                        // the exited VMM's API channel leaves a completed
                        // handoff indistinguishable from a failed send.
                        Ok(Ok(())) => {
                            enqueue_migration_completed(
                                &cache_for_failure,
                                &node_id_for_failure,
                                &vm_id_for_failure,
                                &op_id_for_failure,
                            );
                            tracing::info!(
                                operation_id = %op_id_for_log,
                                "destination migration task completed"
                            );
                        }
                        Ok(Err(e)) => {
                            enqueue_migration_failure(
                                &cache_for_failure,
                                &node_id_for_failure,
                                &vm_id_for_failure,
                                &op_id_for_failure,
                            );
                            tracing::error!(
                                operation_id = %op_id_for_log,
                                error = %e,
                                "destination migration task failed"
                            );
                        }
                        Err(join_err) if join_err.is_cancelled() => tracing::warn!(
                            operation_id = %op_id_for_log,
                            "destination migration task aborted"
                        ),
                        Err(join_err) => {
                            enqueue_migration_failure(
                                &cache_for_failure,
                                &node_id_for_failure,
                                &vm_id_for_failure,
                                &op_id_for_failure,
                            );
                            tracing::error!(
                                operation_id = %op_id_for_log,
                                error = %join_err,
                                "destination migration task panicked"
                            );
                        }
                    }
                    registry.remove(&reap_op);
                });
            }
        }

        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id,
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: format!("migration accepted as {:?}", role),
                receiver_url: receiver_url_for_ack,
            }),
        }))
    }

    async fn update_overlay(
        &self,
        req: Request<proto::UpdateOverlayRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "update_overlay")
            .await?;
        // M2.2b single-writer enforcement: fail closed in core-managed
        // mode so this legacy nwd overlay update side effect can never run behind the
        // Core authority (Core M1 does not model it).
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "update_overlay is unsupported in core-managed mode",
            ));
        }
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let operation_id = meta.operation_id.clone();

        let mut nwd = crate::daemon_clients::NwdClient::connect(&self.nwd_socket)
            .await
            .map_err(|e| Status::unavailable(format!("nwd unavailable: {}", e)))?;

        nwd.update_overlay(
            &inner.network_id,
            inner.vni,
            inner
                .vtep_endpoints
                .iter()
                .map(|ep| chv_nwd_api::chv_nwd_api::VtepEndpoint {
                    node_id: ep.node_id.clone(),
                    vtep_ip: ep.vtep_ip.clone(),
                    vtep_port: ep.vtep_port,
                })
                .collect(),
            inner
                .fdb_entries
                .iter()
                .map(|fdb| chv_nwd_api::chv_nwd_api::FdbEntry {
                    mac_address: fdb.mac_address.clone(),
                    vtep_ip: fdb.vtep_ip.clone(),
                })
                .collect(),
            inner.fabric.as_ref().map(fabric_plan_to_nwd),
            Some(&operation_id),
        )
        .await
        .map_err(|e| Status::internal(format!("update_overlay failed: {}", e)))?;

        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id,
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "overlay updated".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn resolve_inspect_required_operation(
        &self,
        req: Request<proto::ResolveInspectRequiredOperationRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        // Inverse gate to the legacy-effectors fail-closed rule: this is the
        // operator egress for core-journal recovery and only exists in
        // core-managed mode.
        let authority = self.core_authority.as_ref().ok_or_else(|| {
            Status::unimplemented(
                "resolve_inspect_required_operation is only available in core-managed mode",
            )
        })?;
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        // Informational field, but it is echoed on the single-line audit
        // record: hold it to the same injection boundary as the note. (The
        // identifier! constructor only rejects empty strings.) A
        // volume-subject operation has no VM identity, so emptiness is
        // validated only when the journal subject is a VM (below).
        if inner.vm_id.chars().any(|c| c.is_control()) {
            return Err(Status::invalid_argument(
                "vm_id must not contain control characters",
            ));
        }
        let operation_id = cellhv_core_types::OperationId::new(&inner.operation_id)
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
        let succeeded = match inner.disposition.as_str() {
            "succeeded" => true,
            "failed" => false,
            other => {
                return Err(Status::invalid_argument(format!(
                    "disposition must be \"succeeded\" or \"failed\", got {other:?}"
                )))
            }
        };
        let note = inner.note.trim();
        if note.is_empty() {
            return Err(Status::invalid_argument(
                "resolution note is required (operator inspection evidence)",
            ));
        }
        // The store bounds the whole recovery-evidence record at 16 KiB;
        // reject oversized notes as client input instead of surfacing the
        // store bound as an internal error.
        if note.len() > 8_000 {
            return Err(Status::invalid_argument(
                "resolution note must be at most 8000 bytes",
            ));
        }
        // Control characters are rejected outright: each one serializes as
        // an escape sequence (up to six bytes for a \u escape) in the
        // evidence record, so they are the only way a note could expand
        // past the 8000-byte bound into the store's 16 KiB record limit —
        // and they have no place in a single-line audit record (log
        // injection).
        if note.chars().any(|c| c.is_control()) {
            return Err(Status::invalid_argument(
                "resolution note must not contain control characters",
            ));
        }
        // The resolution's audit identity is taken from the caller's meta;
        // an empty identity would make the terminal audit record
        // unattributable. Mirrors the M2.1b submit-path rule.
        let requested_by = meta.requested_by.trim();
        if requested_by.is_empty() {
            return Err(Status::invalid_argument(
                "requested_by is required (resolution audit identity)",
            ));
        }
        // Same injection boundary as the note: the audit line carries this
        // identity and must stay single-line.
        if requested_by.chars().any(|c| c.is_control()) {
            return Err(Status::invalid_argument(
                "requested_by must not contain control characters",
            ));
        }
        // Bind the request to the journal entry's subject before mutating
        // anything: the resolver's `vm_id` is operator input, and an
        // operation belonging to another VM must not be terminally resolved
        // under a mismatched identity. `operation_id` is authoritative (see
        // `ResolveInspectRequiredOperationRequest`); for a volume-subject
        // operation there is no VM identity to compare, and refusing it
        // would strand an inspect-required volume operation (and its lock
        // set) with no resolution path.
        let entry = authority
            .operation(operation_id.clone())
            .await
            .map_err(map_authority_error)?;
        if let Some(subject_vm) = entry.operation.subject.vm_id() {
            // VM subjects require a matching, well-formed identity. The
            // proto marks `vm_id` informational but operation_id
            // authoritative; this compare is the anti-misattribution guard.
            let vm_id = cellhv_core_types::VmId::new(&inner.vm_id)
                .map_err(|e| Status::invalid_argument(e.to_string()))?;
            if subject_vm != &vm_id {
                return Err(Status::invalid_argument(format!(
                    "operation {} belongs to VM {}, not the requested VM {}",
                    operation_id, subject_vm, vm_id
                )));
            }
        }
        let resolved = authority
            .resolve_inspect_required(operation_id, succeeded, note.to_owned())
            .await
            .map_err(map_authority_error)?;
        // Audit trail: the resolution terminal-persists a stuck operation;
        // record who decided what, with the journal's own identifiers as the
        // authoritative reference. Journal identifiers are escape_debug'd,
        // not trusted: identifier admission historically accepts control
        // characters, and this record must stay single-line.
        // Volume subjects have no VM identity; log their (informational)
        // field as n/a rather than echoing an arbitrary operator value.
        let requested_vm_id = if inner.vm_id.is_empty() {
            "n/a"
        } else {
            inner.vm_id.as_str()
        };
        tracing::info!(
            operation_id = %resolved.entry.operation.id.as_str().escape_debug(),
            subject = %resolved.entry.operation.subject.as_str().escape_debug(),
            requested_vm_id,
            succeeded,
            note,
            requested_by,
            "operator resolved inspect-required operation"
        );
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                error_code: "".to_string(),
                human_summary: format!("{:?}", resolved.disposition),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn send_gratuitous_arp(
        &self,
        req: Request<proto::SendGratuitousArpRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "send_gratuitous_arp")
            .await?;
        // M2.2b single-writer enforcement: fail closed in core-managed
        // mode so this legacy nwd gratuitous ARP side effect can never run behind the
        // Core authority (Core M1 does not model it).
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "send_gratuitous_arp is unsupported in core-managed mode",
            ));
        }
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let operation_id = meta.operation_id.clone();

        let mut nwd = crate::daemon_clients::NwdClient::connect(&self.nwd_socket)
            .await
            .map_err(|e| Status::unavailable(format!("nwd unavailable: {}", e)))?;

        nwd.send_gratuitous_arp(
            &inner.network_id,
            &inner.vm_ip,
            &inner.bridge_name,
            Some(&operation_id),
        )
        .await
        .map_err(|e| Status::internal(format!("send_gratuitous_arp failed: {}", e)))?;

        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id,
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "gratuitous ARP sent".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    /// #947: read-only observation of a core-managed execution operation's
    /// journal state (`SnapshotVolume`/`CloneVolume`/`SnapshotVm`).
    ///
    /// The control plane calls this from its execution poll so a terminal
    /// journal row terminalises the CP operation even when the terminal ack
    /// was lost. This handler is strictly read-only: the journal id is
    /// re-derived with the same helpers the dispatch path uses, exactly one
    /// row is read, and no completion, resolution, requeue, or event append
    /// happens.
    ///
    /// The row is bound to the request (derived id, external operation id,
    /// kind, subject, and legacy generation) before any state is reported; a
    /// mismatch is `IDENTITY_MISMATCH` even for a terminal row. `NOT_FOUND`
    /// and `IDENTITY_MISMATCH` are successful responses, so the caller can
    /// distinguish "journal has no matching row" from "the read failed"; a
    /// read failure is gRPC `UNAVAILABLE`, never a terminal observation.
    ///
    /// Legacy-only authority mode answers the typed
    /// `OBSERVATION_UNSUPPORTED` (this agent implements the RPC but has no
    /// Core journal), which stays distinct from gRPC `UNIMPLEMENTED` (an
    /// agent that predates this RPC). This deliberately differs from
    /// `resolve_inspect_required_operation`, which is a core-only mutation
    /// and fails closed with `UNIMPLEMENTED`: for a read, "not observable
    /// here" is a first-class answer the control plane must keep polling on,
    /// not an RPC that does not exist.
    async fn get_operation_status(
        &self,
        req: Request<proto::GetOperationStatusRequest>,
    ) -> Result<Response<proto::GetOperationStatusResponse>, Status> {
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        self.ensure_request_targets_this_node(&meta.target_node_id, "get_operation_status")
            .await?;
        // `meta.operation_id` is the caller's control-plane operation id (the
        // journal's external identity), not the derived Core id. Validate it
        // through the same admission the dispatch path uses; the identifier
        // constructors only reject empty values.
        cellhv_core_types::OperationId::new(&meta.operation_id)
            .map_err(|e| Status::invalid_argument(format!("invalid operation_id: {e}")))?;
        let kind = proto::CoreOperationKind::try_from(inner.kind).map_err(|_| {
            Status::invalid_argument(format!("unknown core operation kind {}", inner.kind))
        })?;
        let (expected_kind, subject) = match kind {
            proto::CoreOperationKind::SnapshotVolume => {
                let volume_id = cellhv_core_types::VolumeId::new(&inner.subject_id)
                    .map_err(|e| Status::invalid_argument(e.to_string()))?;
                (
                    cellhv_core_types::OperationKind::SnapshotVolume,
                    cellhv_core_types::OperationSubject::Volume(volume_id),
                )
            }
            proto::CoreOperationKind::CloneVolume => {
                // The journal subject is the clone TARGET volume (the same
                // id the dispatch passes as `target_volume_id`); the source
                // is never the subject.
                let target_volume_id = cellhv_core_types::VolumeId::new(&inner.subject_id)
                    .map_err(|e| Status::invalid_argument(e.to_string()))?;
                (
                    cellhv_core_types::OperationKind::CloneVolume,
                    cellhv_core_types::OperationSubject::Volume(target_volume_id),
                )
            }
            proto::CoreOperationKind::DeleteVolume => {
                let volume_id = cellhv_core_types::VolumeId::new(&inner.subject_id)
                    .map_err(|e| Status::invalid_argument(e.to_string()))?;
                (
                    cellhv_core_types::OperationKind::DeleteVolume,
                    cellhv_core_types::OperationSubject::Volume(volume_id),
                )
            }
            proto::CoreOperationKind::DeleteVolumeSnapshot => {
                let volume_id = cellhv_core_types::VolumeId::new(&inner.subject_id)
                    .map_err(|e| Status::invalid_argument(e.to_string()))?;
                (
                    cellhv_core_types::OperationKind::DeleteVolumeSnapshot,
                    cellhv_core_types::OperationSubject::Volume(volume_id),
                )
            }
            proto::CoreOperationKind::SnapshotVm => {
                let vm_id = cellhv_core_types::VmId::new(&inner.subject_id)
                    .map_err(|e| Status::invalid_argument(e.to_string()))?;
                (
                    cellhv_core_types::OperationKind::SnapshotVm,
                    cellhv_core_types::OperationSubject::Vm(vm_id),
                )
            }
            proto::CoreOperationKind::UpdateVm => {
                let vm_id = cellhv_core_types::VmId::new(&inner.subject_id)
                    .map_err(|e| Status::invalid_argument(e.to_string()))?;
                (
                    cellhv_core_types::OperationKind::UpdateVm,
                    cellhv_core_types::OperationSubject::Vm(vm_id),
                )
            }
            proto::CoreOperationKind::Unspecified => {
                return Err(Status::invalid_argument(
                    "kind is required (SNAPSHOT_VOLUME, CLONE_VOLUME, DELETE_VOLUME, \
                 DELETE_VOLUME_SNAPSHOT, SNAPSHOT_VM, or UPDATE_VM)",
                ))
            }
        };
        if inner.generation == 0 {
            return Err(Status::invalid_argument(
                "generation must be greater than zero",
            ));
        }
        // Exactly one id-derivation implementation: the same helpers the
        // dispatch path uses. The caller never supplies the Core id.
        let derived = match &subject {
            cellhv_core_types::OperationSubject::Volume(volume_id) => {
                crate::legacy_core_adapter::legacy_volume_operation_id(
                    &meta.target_node_id,
                    volume_id,
                    &meta.operation_id,
                )
            }
            cellhv_core_types::OperationSubject::Vm(vm_id) => {
                crate::legacy_core_adapter::legacy_operation_id(
                    &meta.target_node_id,
                    vm_id,
                    &meta.operation_id,
                )
            }
        }
        .map_err(|e| Status::invalid_argument(e.to_string()))?;

        let (node_id, observed_generation) = {
            let cache = self.cache.lock().await;
            (cache.node_id.clone(), cache.observed_generation.clone())
        };
        let response = |state: proto::CoreOperationState,
                        error_code: String,
                        error_message: String,
                        recovery_assessment: String| {
            proto::GetOperationStatusResponse {
                result: Some(proto::ResultMeta {
                    operation_id: meta.operation_id.clone(),
                    status: "ok".to_string(),
                    node_observed_generation: observed_generation.clone(),
                    error_code: String::new(),
                    human_summary: "core operation status observed".to_string(),
                    receiver_url: String::new(),
                }),
                node_id: node_id.clone(),
                operation: Some(proto::CoreOperationObservation {
                    state: state as i32,
                    core_operation_id: derived.as_str().to_string(),
                    external_operation_id: meta.operation_id.clone(),
                    kind: kind as i32,
                    subject_id: inner.subject_id.clone(),
                    generation: inner.generation,
                    error_code,
                    error_message,
                    recovery_assessment,
                }),
            }
        };

        // Inverse of the legacy-effectors fail-closed rule: a Core journal
        // observation only exists where a Core journal exists.
        let Some(authority) = self.core_authority.as_ref() else {
            return Ok(Response::new(response(
                proto::CoreOperationState::ObservationUnsupported,
                String::new(),
                String::new(),
                String::new(),
            )));
        };

        let entry = match authority.operation(derived.clone()).await {
            Ok(entry) => entry,
            Err(cellhv_core_operations::AuthorityActorError::Service(err))
                if err.class() == cellhv_core_operations::ErrorClass::NotFound =>
            {
                return Ok(Response::new(response(
                    proto::CoreOperationState::NotFound,
                    String::new(),
                    String::new(),
                    String::new(),
                )));
            }
            Err(error) => {
                // A read failure says nothing about the operation. Never map
                // it to a terminal observation.
                return Err(Status::unavailable(format!(
                    "core journal read failed: {error}"
                )));
            }
        };

        // Bind the row to the request before reporting any state. A row with
        // a different external id, kind, subject, or generation must never
        // terminalise the caller's operation, even when that row is terminal.
        let identity_matches = entry.operation.id == derived
            && entry.operation.kind == expected_kind
            && entry.operation.subject == subject
            && entry.request_metadata.as_ref().is_some_and(|request| {
                request.external_operation_id == meta.operation_id
                    && request.legacy_generation == Some(inner.generation)
            });
        if !identity_matches {
            tracing::warn!(
                core_operation_id = %derived.as_str().escape_debug(),
                external_operation_id = %meta.operation_id.escape_debug(),
                requested_kind = ?expected_kind,
                requested_subject = %subject.as_str().escape_debug(),
                requested_generation = inner.generation,
                "core operation status read does not match the journal row identity"
            );
            return Ok(Response::new(response(
                proto::CoreOperationState::IdentityMismatch,
                String::new(),
                String::new(),
                String::new(),
            )));
        }

        let state =
            core_operation_state_for(entry.operation.status, entry.recovery_assessment.is_some());
        let (error_code, error_message, recovery_assessment) = match state {
            // A terminal failure is never reported as success: the same
            // extraction/fallback as the terminal ack path supplies the code
            // and reason, so a malformed body yields the deterministic
            // `CORE_OPERATION_FAILED` / "core operation is terminal" pair.
            proto::CoreOperationState::Failed | proto::CoreOperationState::Unsupported => {
                let (code, reason) = core_terminal_failure_details_from_entry(&entry);
                (code, reason, String::new())
            }
            // `running` plus the durable restart-interruption marker: the
            // executor is gone. Diagnostic only; the control plane never
            // terminalises on it.
            proto::CoreOperationState::InspectRequired => (
                String::new(),
                String::new(),
                entry
                    .recovery_assessment
                    .as_ref()
                    .map(|record| {
                        format!(
                            "revision={} classification={:?} disposition={:?}",
                            record.revision, record.classification, record.disposition
                        )
                    })
                    .unwrap_or_default(),
            ),
            _ => (String::new(), String::new(), String::new()),
        };
        tracing::debug!(
            core_operation_id = %derived.as_str().escape_debug(),
            external_operation_id = %meta.operation_id.escape_debug(),
            state = ?state,
            "observed core operation status"
        );
        Ok(Response::new(response(
            state,
            error_code,
            error_message,
            recovery_assessment,
        )))
    }
}

/// How long `CancelMigration` waits for the task to actually exit before it
/// reports failure. The control plane's per-call bound is 5 s, so stay below
/// it; the registry's own grace window is shorter, leaving time for the
/// task's completion reaper to remove the entry.
const MIGRATION_CANCEL_CONFIRM_TIMEOUT: Duration = Duration::from_secs(4);

/// `MigrateVm` is fire-and-forget: the agent ACKs immediately and runs the
/// migration on a detached task. When the control plane loses ownership
/// (restart, reaper, rollback, operator cancel) it has no other way to abort
/// that surviving task. This service is the bounded, idempotent cancel path.
#[tonic::async_trait]
impl proto::migration_control_service_server::MigrationControlService for AgentServer {
    async fn cancel_migration(
        &self,
        req: Request<proto::CancelMigrationRequest>,
    ) -> Result<Response<proto::CancelMigrationResponse>, Status> {
        // Mirror `migrate_vm`: legacy live migration cannot run behind the
        // Core authority, so a cancel for it is not addressable either.
        if self.core_authority.is_some() {
            return Err(Status::unimplemented(
                "cancel_migration is unsupported in core-managed mode",
            ));
        }

        self.ensure_request_targets_this_node(&req.get_ref().node_id, "cancel_migration")
            .await?;

        let inner = req.into_inner();
        if inner.operation_id.trim().is_empty() {
            return Err(Status::invalid_argument("operation_id is required"));
        }

        // A misrouted cancel must never abort another node's task. The
        // control-plane resolves the source agent socket per row, so an empty
        // or mismatched id is a routing bug, not a wildcard; the shared check
        // above refuses it before this handler touches the task registry.

        // `false` means the registry has no task for this operation — the
        // task already finished, or this agent restarted. Both are success
        // for the caller: there is nothing left to cancel.
        let cancelled = self.cancel_migration(&inner.operation_id);
        if cancelled
            && self
                .migration_tasks
                .transfer_in_progress(&inner.operation_id)
        {
            // The task is inside the Cloud Hypervisor send/receive call.
            // Dropping the future would not stop that VMM transfer, so a
            // `cancelled` reply would let the control plane resume the source
            // VM while the destination is still receiving memory. Keep the
            // durable cancel queued and report a retryable failure instead.
            warn!(
                operation_id = %inner.operation_id,
                migration_id = %inner.migration_id,
                "migration cancel signalled during an in-flight VMM transfer; not confirming"
            );
            return Err(Status::unavailable(
                "migration is inside a non-cancellable VMM transfer; retry after it completes",
            ));
        }
        if cancelled
            && !self
                .migration_tasks
                .wait_until_stopped(&inner.operation_id, MIGRATION_CANCEL_CONFIRM_TIMEOUT)
                .await
        {
            // Do not report a cancel the caller could act on (the control
            // plane unpauses the source VM only after a confirmed cancel)
            // while the detached task may still be alive. The durable retry
            // queue will call again.
            warn!(
                operation_id = %inner.operation_id,
                migration_id = %inner.migration_id,
                timeout_secs = MIGRATION_CANCEL_CONFIRM_TIMEOUT.as_secs(),
                "migration cancel signalled but the task did not stop in time"
            );
            return Err(Status::unavailable(format!(
                "migration task {} did not stop within {}s",
                inner.operation_id,
                MIGRATION_CANCEL_CONFIRM_TIMEOUT.as_secs()
            )));
        }
        let outcome = if cancelled {
            "cancelled"
        } else {
            "not_tracked"
        };
        if cancelled {
            info!(
                operation_id = %inner.operation_id,
                migration_id = %inner.migration_id,
                "cancel signalled for tracked migration task"
            );
        } else {
            info!(
                operation_id = %inner.operation_id,
                migration_id = %inner.migration_id,
                "cancel found no tracked migration task (already finished or agent restarted)"
            );
        }

        Ok(Response::new(proto::CancelMigrationResponse {
            cancelled,
            outcome: outcome.to_string(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter;
    use std::sync::Arc;

    fn test_server() -> AgentServer {
        test_server_with_runtime_dir(std::path::PathBuf::from("/var/lib/chv/agent"))
    }

    /// A server over a retained mock runtime so a test can inspect the
    /// `AddDiskParams` the handler built (#985). The temp dir keeps the
    /// runtime/stord paths inside the test's lifetime; no stord connection is
    /// made by `add_disk`.
    fn test_server_with_mock_runtime() -> (
        AgentServer,
        Arc<MockCloudHypervisorAdapter>,
        tempfile::TempDir,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let mock = Arc::new(MockCloudHypervisorAdapter::default());
        let server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(mock.clone()),
            dir.path().join("stord.sock"),
            dir.path().join("nwd.sock"),
            None,
            dir.path().to_path_buf(),
        );
        (server, mock, dir)
    }

    fn add_disk_request(image_type: Option<&str>) -> proto::AddDiskRequest {
        proto::AddDiskRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            disk_path: "/var/lib/chv/agent/vol-1.img".to_string(),
            read_only: false,
            disk_id: "vol-1".to_string(),
            image_type: image_type.map(str::to_string),
        }
    }

    /// #985: the declared `image_type` reaches `AddDiskParams`, so a
    /// hot-added qcow2 disk is not re-inferred from its `.img` extension.
    #[tokio::test]
    async fn add_disk_carries_a_declared_qcow2_image_type() {
        let (server, mock, _dir) = test_server_with_mock_runtime();
        let response = proto::lifecycle_service_server::LifecycleService::add_disk(
            &server,
            Request::new(add_disk_request(Some("qcow2"))),
        )
        .await
        .expect("add_disk must accept the declared type");
        assert_eq!(
            response
                .get_ref()
                .result
                .as_ref()
                .map(|r| r.status.as_str()),
            Some("ok")
        );
        let params = mock.added_disk_params.lock().unwrap();
        assert_eq!(
            params.last().and_then(|p| p.image_type.as_deref()),
            Some("qcow2"),
            "the declared type must survive into AddDiskParams: {params:?}"
        );
    }

    /// #985: an absent declaration keeps `None` so Cloud Hypervisor keeps
    /// autodetecting (old CP/old agent shape).
    #[tokio::test]
    async fn add_disk_absent_image_type_keeps_autodetect() {
        let (server, mock, _dir) = test_server_with_mock_runtime();
        proto::lifecycle_service_server::LifecycleService::add_disk(
            &server,
            Request::new(add_disk_request(None)),
        )
        .await
        .expect("add_disk must accept the old shape");
        let params = mock.added_disk_params.lock().unwrap();
        assert_eq!(params.last().and_then(|p| p.image_type.as_deref()), None);
    }

    /// #985: an unknown declaration is a typed invalid-argument refusal and
    /// never reaches the runtime.
    #[tokio::test]
    async fn add_disk_refuses_an_unknown_image_type() {
        let (server, mock, _dir) = test_server_with_mock_runtime();
        let error = proto::lifecycle_service_server::LifecycleService::add_disk(
            &server,
            Request::new(add_disk_request(Some("vmdk"))),
        )
        .await
        .expect_err("an unknown declared type must be refused");
        assert_eq!(error.code(), tonic::Code::InvalidArgument);
        assert!(error.message().contains("vmdk"), "{}", error.message());
        assert!(
            mock.added_disk_params.lock().unwrap().is_empty(),
            "a refused declaration must not hot-add a disk"
        );
    }

    /// Same cache/runtime as [`test_server`], but with a caller-owned runtime
    /// root so a test can plant artifacts/dirs for the #1005 preflight and
    /// delete evidence checks.
    fn test_server_with_runtime_dir(runtime_dir: std::path::PathBuf) -> AgentServer {
        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            std::path::PathBuf::from("/run/chv/stord/api.sock"),
            std::path::PathBuf::from("/run/chv/nwd/api.sock"),
            None,
            runtime_dir,
        )
    }

    /// `cancel_migration` returns false when the op_id is unknown — proves
    /// the public API doesn't accidentally swallow operator errors.
    #[tokio::test]
    async fn cancel_migration_returns_false_for_unknown_op_id() {
        let server = test_server();
        assert!(!server.cancel_migration("op-does-not-exist"));
        assert_eq!(server.migration_tasks.len(), 0);
    }

    /// `shutdown_migrations` is a no-op on an empty registry — proves the
    /// graceful-shutdown entry point is safe to call unconditionally.
    #[tokio::test]
    async fn shutdown_migrations_on_empty_registry_is_noop() {
        let server = test_server();
        server.shutdown_migrations();
        assert_eq!(server.migration_tasks.len(), 0);
    }

    /// #876 review: legacy telemetry reads the `VmRuntime` record while the
    /// drift check reads the cache. Under out-of-order completion (gen 9
    /// then 8) both must stay at 9, or the CP would accept an older
    /// generation from one of them.
    #[tokio::test]
    async fn applied_generation_does_not_regress_runtime_or_cache() {
        let server = test_server();
        server
            .vm_runtime
            .record_adopted("vm-a", "9".to_string(), 1, 1024, "Running")
            .await;

        server.record_applied_vm_generation("vm-a", "9").await;
        server.record_applied_vm_generation("vm-a", "8").await;

        assert_eq!(
            server
                .cache
                .lock()
                .await
                .get_generation("vm", "vm-a")
                .cloned(),
            Some("9".to_string()),
            "the cache must keep the newer generation"
        );
        assert_eq!(
            server
                .vm_runtime
                .get("vm-a")
                .await
                .unwrap()
                .observed_generation,
            "9",
            "the runtime record telemetry reads must agree with the cache"
        );
    }

    fn test_meta(desired_state_version: &str) -> proto::RequestMeta {
        proto::RequestMeta {
            operation_id: "op-1".to_string(),
            requested_by: "cp".to_string(),
            target_node_id: "node-1".to_string(),
            desired_state_version: desired_state_version.to_string(),
            request_unix_ms: 0,
        }
    }

    // ---------------------------------------------------------------------
    // #662: control-plane → agent authentication over the Unix socket.
    // ---------------------------------------------------------------------

    const TEST_AGENT_TOKEN: &str = "agent-token-0123456789abcdef0123456789";

    async fn spawn_agent_with_auth(auth: AgentAuth) -> (tempfile::TempDir, std::path::PathBuf) {
        let (dir, socket, _server) = spawn_agent_with_auth_and_server(auth).await;
        (dir, socket)
    }

    /// Same as [`spawn_agent_with_auth`], but also returns a handle to the
    /// served `AgentServer` so a test can seed the migration task registry.
    async fn spawn_agent_with_auth_and_server(
        auth: AgentAuth,
    ) -> (tempfile::TempDir, std::path::PathBuf, AgentServer) {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("agent.sock");
        let server = test_server().with_agent_auth(auth);
        let serving = server.clone();
        let server_socket = socket.clone();
        tokio::spawn(async move {
            let _ = serving.serve(&server_socket).await;
        });
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(socket.exists(), "agent socket was not bound");
        (dir, socket, server)
    }

    async fn connect_migration_control(
        socket: &std::path::Path,
    ) -> proto::migration_control_service_client::MigrationControlServiceClient<
        tonic::transport::Channel,
    > {
        let path = socket.to_path_buf();
        let channel = tonic::transport::Endpoint::try_from("http://[::]:50051")
            .expect("endpoint")
            .connect_with_connector(tower::service_fn(move |_| {
                let path = path.clone();
                async move {
                    tokio::net::UnixStream::connect(path)
                        .await
                        .map(hyper_util::rt::TokioIo::new)
                }
            }))
            .await
            .expect("connect to agent");
        proto::migration_control_service_client::MigrationControlServiceClient::new(channel)
    }

    fn cancel_request(op_id: &str, node_id: &str) -> proto::CancelMigrationRequest {
        proto::CancelMigrationRequest {
            meta: Some(test_meta("1")),
            node_id: node_id.to_string(),
            operation_id: op_id.to_string(),
            migration_id: format!("mig-{op_id}"),
        }
    }

    /// The served cancel RPC aborts a tracked task and reports `not_tracked`
    /// (still success) once the registry entry is gone.
    #[tokio::test]
    async fn migration_control_service_cancels_tracked_task_over_uds() {
        let (_dir, socket, server) = spawn_agent_with_auth_and_server(AgentAuth::new(
            TEST_AGENT_TOKEN,
            false,
            vec![nix::unistd::geteuid().as_raw()],
        ))
        .await;

        // Keep the test fast while still exercising the cooperative-grace
        // path; the production value is 2 s.
        server
            .migration_tasks
            .set_cancel_grace(Duration::from_millis(50));

        let cancel_token = CancellationToken::new();
        let task = tokio::spawn(std::future::pending::<()>());
        server.migration_tasks.insert(
            "op-live".to_string(),
            task.abort_handle(),
            cancel_token.clone(),
        );

        // Model the production completion reaper: the registry entry is
        // removed only after the future resolves. `CancelMigration` waits for
        // that, so `cancelled=true` means the task actually exited.
        let registry = server.migration_tasks.clone();
        let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let result = task.await;
            registry.remove("op-live");
            let _ = finished_tx.send(result);
        });

        let mut client = connect_migration_control(&socket).await;
        let response = client
            .cancel_migration(with_token(
                cancel_request("op-live", "node-1"),
                TEST_AGENT_TOKEN,
            ))
            .await
            .expect("cancel should be served")
            .into_inner();
        assert!(response.cancelled);
        assert_eq!(response.outcome, "cancelled");
        assert!(cancel_token.is_cancelled());
        assert!(finished_rx
            .await
            .expect("completion reaper")
            .expect_err("tracked task must be aborted")
            .is_cancelled());

        // A retry must be a benign `not_tracked`, not an error (the agent
        // restart case: the task is already gone).
        let response = client
            .cancel_migration(with_token(
                cancel_request("op-live", "node-1"),
                TEST_AGENT_TOKEN,
            ))
            .await
            .expect("unknown op is idempotent success")
            .into_inner();
        assert!(!response.cancelled);
        assert_eq!(response.outcome, "not_tracked");
    }

    /// A cancel that cannot stop the task must not be reported as confirmed:
    /// the control plane keeps the durable cancel queued and retries rather
    /// than auto-resuming a source VM under a live sender.
    #[tokio::test]
    async fn migration_control_returns_unavailable_when_task_keeps_running() {
        let server = test_server();
        // Prevent the delayed hard abort so the task is still tracked when
        // the confirmation deadline expires.
        server
            .migration_tasks
            .set_cancel_grace(Duration::from_secs(60));
        let task = tokio::spawn(std::future::pending::<()>());
        server.migration_tasks.insert(
            "op-wedged".to_string(),
            task.abort_handle(),
            CancellationToken::new(),
        );

        let err =
            proto::migration_control_service_server::MigrationControlService::cancel_migration(
                &server,
                Request::new(cancel_request("op-wedged", "node-1")),
            )
            .await
            .expect_err("an unresponsive task must not be reported as cancelled");
        assert_eq!(err.code(), tonic::Code::Unavailable);
        assert!(
            server.migration_tasks.contains("op-wedged"),
            "the task must still be tracked; the retry queue owns it"
        );

        task.abort();
        let _ = task.await;
        server.migration_tasks.remove("op-wedged");
    }

    /// A cancel during an in-flight Cloud Hypervisor transfer must not be
    /// confirmed: dropping the future does not stop the transfer, and the
    /// control plane would resume the source VM while the destination still
    /// receives memory. It must stay tracked and report `Unavailable`.
    #[tokio::test]
    async fn migration_control_refuses_cancel_during_vmm_transfer() {
        let server = test_server();
        server
            .migration_tasks
            .set_cancel_grace(Duration::from_secs(60));
        let transfer = Arc::new(TransferWindow::default());
        assert!(transfer.try_begin());
        let task = tokio::spawn(std::future::pending::<()>());
        server.migration_tasks.insert_with_transfer_window(
            "op-transfer".to_string(),
            task.abort_handle(),
            CancellationToken::new(),
            transfer.clone(),
            Instant::now(),
        );

        let err =
            proto::migration_control_service_server::MigrationControlService::cancel_migration(
                &server,
                Request::new(cancel_request("op-transfer", "node-1")),
            )
            .await
            .expect_err("a transfer must not be reported as cancelled");
        assert_eq!(err.code(), tonic::Code::Unavailable);
        assert!(
            server.migration_tasks.contains("op-transfer"),
            "the task must stay tracked while the VMM transfer runs"
        );

        task.abort();
        let _ = task.await;
        server.migration_tasks.remove("op-transfer");
    }

    /// A cancel naming another node, or missing the operation id, is refused
    /// before it can touch this agent's registry.
    #[tokio::test]
    async fn migration_control_rejects_misrouted_cancel() {
        let server = test_server();

        let err =
            proto::migration_control_service_server::MigrationControlService::cancel_migration(
                &server,
                Request::new(cancel_request("op-live", "node-2")),
            )
            .await
            .expect_err("cancel for another node must be rejected");
        assert_eq!(err.code(), tonic::Code::PermissionDenied);
        assert!(
            err.message().contains("does not match this agent"),
            "the refusal must use the stable node-binding wording: {}",
            err.message()
        );
        assert!(
            !err.message().contains("node-2") && !err.message().contains("node-1"),
            "the refusal must not echo node ids: {}",
            err.message()
        );

        let err =
            proto::migration_control_service_server::MigrationControlService::cancel_migration(
                &server,
                Request::new(cancel_request("   ", "node-1")),
            )
            .await
            .expect_err("empty operation id must be rejected");
        assert_eq!(err.code(), tonic::Code::InvalidArgument);
    }

    /// Core-managed mode has no legacy migration task to cancel, exactly like
    /// `migrate_vm`; fail closed before touching the registry.
    #[tokio::test]
    async fn migration_control_refuses_core_managed_mode() {
        let server = test_server()
            .with_core_authority(cellhv_core_operations::AuthorityHandle::disconnected());

        let err =
            proto::migration_control_service_server::MigrationControlService::cancel_migration(
                &server,
                Request::new(cancel_request("op-live", "node-1")),
            )
            .await
            .expect_err("core-managed cancel must be refused");
        assert_eq!(err.code(), tonic::Code::Unimplemented);
        assert!(err.message().contains("core-managed"));
    }

    /// The new service is registered behind the same auth interceptor as the
    /// existing services; a missing token must never reach the handler.
    #[tokio::test]
    async fn migration_control_rejects_missing_token_over_uds() {
        let (_dir, socket) = spawn_agent_with_auth(AgentAuth::new(
            TEST_AGENT_TOKEN,
            false,
            vec![nix::unistd::geteuid().as_raw()],
        ))
        .await;
        let mut client = connect_migration_control(&socket).await;
        let status = client
            .cancel_migration(cancel_request("op-live", "node-1"))
            .await
            .expect_err("missing token must be rejected");
        assert_eq!(status.code(), tonic::Code::Unauthenticated);
    }

    async fn connect_reconcile(
        socket: &std::path::Path,
    ) -> proto::reconcile_service_client::ReconcileServiceClient<tonic::transport::Channel> {
        let path = socket.to_path_buf();
        let channel = tonic::transport::Endpoint::try_from("http://[::]:50051")
            .expect("endpoint")
            .connect_with_connector(tower::service_fn(move |_| {
                let path = path.clone();
                async move {
                    tokio::net::UnixStream::connect(path)
                        .await
                        .map(hyper_util::rt::TokioIo::new)
                }
            }))
            .await
            .expect("connect to agent");
        proto::reconcile_service_client::ReconcileServiceClient::new(channel)
    }

    fn node_desired_state_request() -> proto::ApplyNodeDesiredStateRequest {
        proto::ApplyNodeDesiredStateRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            fragment: None,
        }
    }

    fn with_token<T>(req: T, token: &str) -> Request<T> {
        let mut request = Request::new(req);
        request.metadata_mut().insert(
            chv_common::NODE_AUTH_METADATA_KEY,
            tonic::metadata::MetadataValue::try_from(token).expect("metadata value"),
        );
        request
    }

    #[tokio::test]
    async fn agent_rejects_missing_token_over_uds() {
        let (_dir, socket) = spawn_agent_with_auth(AgentAuth::new(
            TEST_AGENT_TOKEN,
            false,
            vec![nix::unistd::geteuid().as_raw()],
        ))
        .await;
        let mut client = connect_reconcile(&socket).await;
        let status = client
            .apply_node_desired_state(node_desired_state_request())
            .await
            .expect_err("missing token must be rejected");
        assert_eq!(status.code(), tonic::Code::Unauthenticated);
        assert!(status.message().contains("missing"));
    }

    #[tokio::test]
    async fn agent_rejects_wrong_token_over_uds() {
        let (_dir, socket) = spawn_agent_with_auth(AgentAuth::new(
            TEST_AGENT_TOKEN,
            false,
            vec![nix::unistd::geteuid().as_raw()],
        ))
        .await;
        let mut client = connect_reconcile(&socket).await;
        let status = client
            .apply_node_desired_state(with_token(
                node_desired_state_request(),
                "wrong-token-0123456789abcdef0123456789",
            ))
            .await
            .expect_err("wrong token must be rejected");
        assert_eq!(status.code(), tonic::Code::Unauthenticated);
    }

    #[tokio::test]
    async fn agent_accepts_authorized_control_plane_token() {
        let (_dir, socket) = spawn_agent_with_auth(AgentAuth::new(
            TEST_AGENT_TOKEN,
            false,
            vec![nix::unistd::geteuid().as_raw()],
        ))
        .await;
        let mut client = connect_reconcile(&socket).await;
        let response = client
            .apply_node_desired_state(with_token(node_desired_state_request(), TEST_AGENT_TOKEN))
            .await
            .expect("authorized token must reach the handler");
        assert_eq!(
            response.into_inner().result.expect("result meta").status,
            "ok"
        );
    }

    fn test_node_credential(
        node_id: &str,
        credential_id: &str,
        secret: &str,
        epoch: u64,
    ) -> chv_common::NodeAgentCredential {
        chv_common::NodeAgentCredential {
            credential_id: credential_id.to_string(),
            secret: secret.to_string(),
            node_id: node_id.to_string(),
            audience: chv_common::node_agent_audience(node_id),
            epoch,
        }
    }

    fn with_node_credential<T>(req: T, credential: &chv_common::NodeAgentCredential) -> Request<T> {
        let mut request = Request::new(req);
        let metadata = request.metadata_mut();
        metadata.insert(
            chv_common::NODE_CREDENTIAL_ID_METADATA_KEY,
            credential
                .credential_id
                .parse()
                .expect("credential id metadata"),
        );
        metadata.insert(
            chv_common::NODE_CREDENTIAL_SECRET_METADATA_KEY,
            credential
                .secret
                .parse()
                .expect("credential secret metadata"),
        );
        metadata.insert(
            chv_common::NODE_CREDENTIAL_NODE_METADATA_KEY,
            credential
                .node_id
                .parse()
                .expect("credential node metadata"),
        );
        metadata.insert(
            chv_common::NODE_CREDENTIAL_AUDIENCE_METADATA_KEY,
            credential
                .audience
                .parse()
                .expect("credential audience metadata"),
        );
        metadata.insert(
            chv_common::NODE_CREDENTIAL_EPOCH_METADATA_KEY,
            credential
                .epoch
                .to_string()
                .parse()
                .expect("credential epoch metadata"),
        );
        request
    }

    #[test]
    fn per_node_credential_is_bound_to_its_node_and_audience() {
        let credential_b = test_node_credential("node-b", "chv-cred-b", "secret-b", 7);
        let mut auth = AgentAuth::with_node_credential(
            TEST_AGENT_TOKEN,
            credential_b.clone(),
            false,
            false,
            Vec::new(),
        );

        // Matching node B credential is accepted.
        tonic::service::Interceptor::call(&mut auth, with_node_credential((), &credential_b))
            .expect("node B credential must authenticate node B");

        // A credential issued to node A (even with a valid shape and secret)
        // is rejected by node B, as are tampered fields and a legacy token.
        let credential_a = test_node_credential("node-a", "chv-cred-a", "secret-a", 1);
        for (label, request) in [
            ("node A credential", with_node_credential((), &credential_a)),
            (
                "wrong secret",
                with_node_credential(
                    (),
                    &test_node_credential("node-b", "chv-cred-b", "wrong-secret", 7),
                ),
            ),
            (
                "wrong credential id",
                with_node_credential(
                    (),
                    &test_node_credential("node-b", "chv-cred-other", "secret-b", 7),
                ),
            ),
            (
                "wrong node",
                with_node_credential(
                    (),
                    &test_node_credential("node-c", "chv-cred-b", "secret-b", 7),
                ),
            ),
            (
                "stale epoch",
                with_node_credential(
                    (),
                    &test_node_credential("node-b", "chv-cred-b", "secret-b", 6),
                ),
            ),
        ] {
            let err = tonic::service::Interceptor::call(&mut auth, request).expect_err(label);
            assert_eq!(err.code(), tonic::Code::Unauthenticated, "{label}");
        }

        // The legacy shared token is never accepted as a downgrade once a
        // per-node credential is configured, even if allow_legacy_token is set.
        let mut compat = AgentAuth::with_node_credential(
            TEST_AGENT_TOKEN,
            credential_b.clone(),
            true,
            false,
            Vec::new(),
        );
        for label in ["legacy token", "missing credential"] {
            let request = if label == "legacy token" {
                with_token((), TEST_AGENT_TOKEN)
            } else {
                Request::new(())
            };
            let err = tonic::service::Interceptor::call(&mut compat, request).expect_err(label);
            assert_eq!(err.code(), tonic::Code::Unauthenticated, "{label}");
        }

        // A missing field in an otherwise matching credential is incomplete.
        let mut missing = with_node_credential((), &credential_b);
        missing
            .metadata_mut()
            .remove(chv_common::NODE_CREDENTIAL_AUDIENCE_METADATA_KEY);
        let err = tonic::service::Interceptor::call(&mut auth, missing)
            .expect_err("incomplete credential metadata");
        assert_eq!(err.code(), tonic::Code::Unauthenticated);
    }

    #[test]
    fn legacy_shared_token_is_single_host_compatibility_only() {
        let token_request = || with_token((), TEST_AGENT_TOKEN);
        let mut legacy = AgentAuth::new(TEST_AGENT_TOKEN, false, Vec::new());
        tonic::service::Interceptor::call(&mut legacy, token_request())
            .expect("single-host legacy shared token remains compatible");

        // Multi-host/no-legacy deployment with no per-node credential fails closed.
        let mut denied = AgentAuth::deny_all();
        let err = tonic::service::Interceptor::call(&mut denied, token_request())
            .expect_err("legacy token must fail closed when disabled");
        assert_eq!(err.code(), tonic::Code::Unauthenticated);

        // Clearing the per-node credential on a rotation/compat state also
        // fails closed rather than silently reopening the shared token, even
        // in single-host mode where legacy was originally allowed.
        let credential = test_node_credential("node-b", "chv-cred-b", "secret-b", 2);
        for allow_legacy in [false, true] {
            let mut auth = AgentAuth::with_node_credential(
                TEST_AGENT_TOKEN,
                credential.clone(),
                allow_legacy,
                false,
                Vec::new(),
            );
            let err = tonic::service::Interceptor::call(&mut auth, token_request())
                .expect_err("legacy token disabled while per-node credential is configured");
            assert_eq!(err.code(), tonic::Code::Unauthenticated);
            auth.set_node_credential(None).expect("clear credential");
            let err = tonic::service::Interceptor::call(&mut auth, token_request())
                .expect_err("cleared credential must fail closed without downgrading");
            assert_eq!(err.code(), tonic::Code::Unauthenticated);

            // fail_closed also retires the credential itself and never
            // reopens legacy afterwards.
            let mut auth = AgentAuth::with_node_credential(
                TEST_AGENT_TOKEN,
                credential.clone(),
                allow_legacy,
                false,
                Vec::new(),
            );
            auth.fail_closed().expect("fail closed");
            let err =
                tonic::service::Interceptor::call(&mut auth, with_node_credential((), &credential))
                    .expect_err("fail_closed must reject the previous per-node credential");
            assert_eq!(err.code(), tonic::Code::Unauthenticated);
            let err = tonic::service::Interceptor::call(&mut auth, token_request())
                .expect_err("fail_closed must reject the legacy token");
            assert_eq!(err.code(), tonic::Code::Unauthenticated);
        }
    }

    #[test]
    fn duplicate_per_node_credential_metadata_headers_are_rejected() {
        let credential = test_node_credential("node-b", "chv-cred-b", "secret-b", 7);
        let mut auth = AgentAuth::with_node_credential(
            TEST_AGENT_TOKEN,
            credential.clone(),
            false,
            false,
            Vec::new(),
        );

        // Duplicate identical header value.
        let mut duplicated = with_node_credential((), &credential);
        let value: tonic::metadata::MetadataValue<tonic::metadata::Ascii> =
            credential.secret.parse().unwrap();
        duplicated.metadata_mut().append(
            chv_common::NODE_CREDENTIAL_SECRET_METADATA_KEY,
            value.clone(),
        );
        let err = tonic::service::Interceptor::call(&mut auth, duplicated)
            .expect_err("duplicate credential header must be rejected");
        assert_eq!(err.code(), tonic::Code::Unauthenticated);

        // Conflicting duplicate header value for the credential id.
        let mut conflicting = with_node_credential((), &credential);
        let other_id: tonic::metadata::MetadataValue<tonic::metadata::Ascii> =
            "chv-cred-other".parse().unwrap();
        conflicting
            .metadata_mut()
            .append(chv_common::NODE_CREDENTIAL_ID_METADATA_KEY, other_id);
        let err = tonic::service::Interceptor::call(&mut auth, conflicting)
            .expect_err("conflicting duplicate credential header must be rejected");
        assert_eq!(err.code(), tonic::Code::Unauthenticated);

        // The unduplicated credential still works.
        tonic::service::Interceptor::call(&mut auth, with_node_credential((), &credential))
            .expect("valid single-valued credential must still authenticate");
    }

    #[test]
    fn legacy_token_metadata_duplicates_and_mixed_credential_headers_are_rejected() {
        let credential = test_node_credential("node-b", "chv-cred-b", "secret-b", 8);
        let token_value: tonic::metadata::MetadataValue<tonic::metadata::Ascii> =
            TEST_AGENT_TOKEN.parse().unwrap();

        // Duplicate identical NODE_AUTH_METADATA_KEY on a legacy-only request.
        let mut legacy = AgentAuth::new(TEST_AGENT_TOKEN, false, Vec::new());
        let mut duplicated = with_token((), TEST_AGENT_TOKEN);
        duplicated
            .metadata_mut()
            .append(chv_common::NODE_AUTH_METADATA_KEY, token_value.clone());
        let err = tonic::service::Interceptor::call(&mut legacy, duplicated)
            .expect_err("duplicate legacy token header must be rejected");
        assert_eq!(err.code(), tonic::Code::Unauthenticated);

        // Conflicting duplicate NODE_AUTH_METADATA_KEY on a legacy-only request.
        let mut conflicting = with_token((), TEST_AGENT_TOKEN);
        conflicting.metadata_mut().append(
            chv_common::NODE_AUTH_METADATA_KEY,
            "wrong-token-0123456789abcdef0123456789".parse().unwrap(),
        );
        let err = tonic::service::Interceptor::call(&mut legacy, conflicting)
            .expect_err("conflicting legacy token header must be rejected");
        assert_eq!(err.code(), tonic::Code::Unauthenticated);

        // Any credential header selects credential authentication; a valid
        // legacy token cannot rescue a credential-only legacy auth config.
        let mut credential_header_with_legacy = with_token((), TEST_AGENT_TOKEN);
        credential_header_with_legacy.metadata_mut().insert(
            chv_common::NODE_CREDENTIAL_SECRET_METADATA_KEY,
            "secret-b".parse().unwrap(),
        );
        let err = tonic::service::Interceptor::call(&mut legacy, credential_header_with_legacy)
            .expect_err("credential header alongside valid legacy token must fail closed");
        assert_eq!(err.code(), tonic::Code::Unauthenticated);
        tonic::service::Interceptor::call(&mut legacy, with_token((), TEST_AGENT_TOKEN))
            .expect("valid single-valued legacy request still authenticates");

        // With a per-node credential configured and legacy compatibility
        // enabled, invalid credential metadata is never rescued by the valid
        // legacy token.
        let mut compat = AgentAuth::with_node_credential(
            TEST_AGENT_TOKEN,
            credential.clone(),
            true,
            false,
            Vec::new(),
        );
        let attach_legacy_token = |request: &mut Request<()>, token: &str| {
            let value: tonic::metadata::MetadataValue<tonic::metadata::Ascii> =
                token.parse().expect("legacy token metadata value");
            request
                .metadata_mut()
                .insert(chv_common::NODE_AUTH_METADATA_KEY, value);
        };
        let invalid_credential = test_node_credential("node-b", "chv-cred-b", "wrong-secret", 8);
        let mut wrong_secret = with_node_credential((), &invalid_credential);
        attach_legacy_token(&mut wrong_secret, TEST_AGENT_TOKEN);
        let mut incomplete = Request::new(());
        incomplete.metadata_mut().insert(
            chv_common::NODE_CREDENTIAL_ID_METADATA_KEY,
            "chv-cred-b".parse().unwrap(),
        );
        attach_legacy_token(&mut incomplete, TEST_AGENT_TOKEN);
        for (label, request) in [
            (
                "wrong credential secret with valid legacy token",
                wrong_secret,
            ),
            ("incomplete credential with valid legacy token", incomplete),
        ] {
            let err = tonic::service::Interceptor::call(&mut compat, request).expect_err(label);
            assert_eq!(err.code(), tonic::Code::Unauthenticated, "{label}");
        }

        // A valid credential alongside the valid legacy token succeeds via
        // credential authentication; an invalid legacy token alongside the
        // valid credential is ignored because the credential path decides.
        let mut both_valid = with_node_credential((), &credential);
        attach_legacy_token(&mut both_valid, TEST_AGENT_TOKEN);
        tonic::service::Interceptor::call(&mut compat, both_valid)
            .expect("valid credential alongside legacy token must authenticate");
        let mut valid_credential_wrong_legacy = with_node_credential((), &credential);
        attach_legacy_token(
            &mut valid_credential_wrong_legacy,
            "wrong-token-0123456789abcdef0123456789",
        );
        tonic::service::Interceptor::call(&mut compat, valid_credential_wrong_legacy)
            .expect("valid credential must authenticate without consulting the legacy token");
    }

    #[test]
    fn rotating_the_per_node_credential_retires_the_previous_one() {
        let old = test_node_credential("node-b", "chv-cred-old", "secret-old", 1);
        let new = test_node_credential("node-b", "chv-cred-new", "secret-new", 2);
        let mut auth = AgentAuth::with_node_credential(
            TEST_AGENT_TOKEN,
            old.clone(),
            false,
            false,
            Vec::new(),
        );
        let shared = auth.clone();
        auth.set_node_credential(Some(new.clone()))
            .expect("rotate credential");

        let err = tonic::service::Interceptor::call(&mut auth, with_node_credential((), &old))
            .expect_err("previous credential must be retired after rotation");
        assert_eq!(err.code(), tonic::Code::Unauthenticated);
        // Every clone shares the state, so the running server switches too.
        let mut shared_clone = shared;
        tonic::service::Interceptor::call(&mut shared_clone, with_node_credential((), &new))
            .expect("new credential must be accepted by running server clones");
    }

    #[tokio::test]
    async fn agent_b_rejects_node_a_credential_and_accepts_its_own_over_uds() {
        let credential_a = test_node_credential("node-a", "chv-cred-a", "secret-a", 1);
        let credential_b = test_node_credential("node-b", "chv-cred-b", "secret-b", 2);
        let (_dir, socket) = spawn_agent_with_auth(AgentAuth::with_node_credential(
            TEST_AGENT_TOKEN,
            credential_b.clone(),
            false,
            false,
            vec![nix::unistd::geteuid().as_raw()],
        ))
        .await;
        let mut client = connect_reconcile(&socket).await;

        let status = client
            .apply_node_desired_state(with_node_credential(
                node_desired_state_request(),
                &credential_a,
            ))
            .await
            .expect_err("node A credential must be rejected by node B");
        assert_eq!(status.code(), tonic::Code::Unauthenticated);

        let response = client
            .apply_node_desired_state(with_node_credential(
                node_desired_state_request(),
                &credential_b,
            ))
            .await
            .expect("node B credential must authenticate node B");
        assert_eq!(
            response.into_inner().result.expect("result meta").status,
            "ok"
        );
    }

    #[test]
    fn agent_auth_deny_all_rejects_every_token() {
        let mut auth = AgentAuth::deny_all();
        let err = tonic::service::Interceptor::call(&mut auth, with_token((), TEST_AGENT_TOKEN))
            .expect_err("deny-all must reject");
        assert_eq!(err.code(), tonic::Code::Unauthenticated);
    }

    /// Minimal per-thread WARN counter: enough to prove the token-rejection
    /// warning is rate-limited without duplicating the full field-capture
    /// subscriber used by the console/supervisor tests.
    #[derive(Clone, Default)]
    struct WarnCounter(Arc<std::sync::atomic::AtomicUsize>);

    impl tracing::Subscriber for WarnCounter {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() == tracing::Level::WARN
        }

        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            if *event.metadata().level() == tracing::Level::WARN {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }

        fn enter(&self, _span: &tracing::span::Id) {}

        fn exit(&self, _span: &tracing::span::Id) {}
    }

    #[test]
    fn agent_token_rejections_warn_at_most_once_per_interval() {
        let counter = WarnCounter::default();
        let _guard = tracing::subscriber::set_default(counter.clone());
        let mut auth = AgentAuth::new(TEST_AGENT_TOKEN, false, Vec::new());

        for _ in 0..3 {
            let err = tonic::service::Interceptor::call(&mut auth, Request::new(()))
                .expect_err("missing token must be rejected");
            assert_eq!(err.code(), tonic::Code::Unauthenticated);
        }

        assert_eq!(
            counter.0.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "only the first rejection in the interval may warn"
        );
    }

    #[test]
    fn agent_peer_uid_gate_defaults_to_own_euid() {
        let auth = AgentAuth::new(TEST_AGENT_TOKEN, false, Vec::new());
        let own = nix::unistd::geteuid().as_raw();
        assert!(auth.peer_uid_allowed(own));
        assert!(!auth.peer_uid_allowed(own.wrapping_add(1)));
    }

    #[test]
    fn insecure_agent_auth_bypasses_token_and_peer_checks() {
        let mut auth = AgentAuth::new(TEST_AGENT_TOKEN, true, Vec::new());
        assert!(auth.peer_uid_allowed(12345));
        assert!(tonic::service::Interceptor::call(&mut auth, Request::new(()),).is_ok());
    }

    /// Issue #663 follow-up (N-2): the control plane's explicit tokenless
    /// marker is never honored by an agent whose own development gate is
    /// off — even before any volume or stord call is considered.
    #[tokio::test]
    async fn migrate_vm_refuses_cp_tokenless_marker_without_agent_gate() {
        let server = test_server();
        assert!(
            !server.allow_insecure_migration_dispatch,
            "the test server must model a production agent"
        );

        let req = proto::MigrateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            source_node_id: "node-1".to_string(),
            destination_node_id: "node-2".to_string(),
            config: Some(proto::MigrationConfig {
                allow_insecure_unauthenticated: true,
                ..Default::default()
            }),
        };
        let err = proto::lifecycle_service_server::LifecycleService::migrate_vm(
            &server,
            Request::new(req),
        )
        .await
        .expect_err("a production agent must refuse a tokenless CP dispatch");
        assert_eq!(err.code(), tonic::Code::FailedPrecondition);
        assert!(
            err.message().contains("allow_insecure_migration_dispatch"),
            "the refusal must name the agent gate: {}",
            err.message()
        );
    }

    /// The destination `migrate_vm` handler must register the spawned task
    /// with the exact `TransferWindow` the task uses. A fresh default window
    /// would let `CancelMigration` confirm and force-drop a live VMM receive.
    #[tokio::test]
    async fn migrate_vm_destination_shares_transfer_window_and_retains_sealed_task() {
        let mock = Arc::new(MockCloudHypervisorAdapter::default());
        *mock.migration_timeout.lock().unwrap() = true;
        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(mock),
            std::path::PathBuf::from("/run/chv/stord/api.sock"),
            std::path::PathBuf::from("/run/chv/nwd/api.sock"),
            None,
            std::path::PathBuf::from("/var/lib/chv/agent"),
        )
        .with_migration_advertise_addr(Some(std::net::Ipv4Addr::LOCALHOST));

        let req = proto::MigrateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            source_node_id: "node-2".to_string(),
            destination_node_id: "node-1".to_string(),
            config: None,
        };
        let ack = proto::lifecycle_service_server::LifecycleService::migrate_vm(
            &server,
            Request::new(req),
        )
        .await
        .expect("the destination must ACK the migration");

        let result = ack
            .into_inner()
            .result
            .expect("the destination ack must carry result metadata");
        assert!(
            result.receiver_url.starts_with("tcp://127.0.0.1:"),
            "the destination ack must carry its exact advertised bind address, got {:?}",
            result.receiver_url
        );
        assert!(
            !result.receiver_url.contains("0.0.0.0"),
            "the receiver must never advertise a wildcard"
        );

        assert!(
            server.migration_tasks.contains("op-1"),
            "the destination task must be registered before the ACK"
        );

        // The mock receive call returns a timeout, which seals the task's
        // window. The registry entry only observes that state if it shares
        // the same `TransferWindow`; wait for the task to reach it.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while !server.migration_tasks.transfer_in_progress("op-1") {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the registry must observe the task's sealed transfer window"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        // The completion reaper's remove must retain a sealed task, so a
        // later cancel keeps failing closed instead of reporting not_tracked.
        server.migration_tasks.remove("op-1");
        assert!(
            server.migration_tasks.contains("op-1"),
            "a sealed destination task must stay tracked after remove"
        );
        assert!(server.migration_tasks.transfer_in_progress("op-1"));
    }

    /// E09 §5.7/§5.4 check 9: without `[migration] advertise_address` the
    /// destination role must refuse before binding anything. Falling back to
    /// `0.0.0.0` (or a guessed interface address) would leak the plaintext
    /// memory stream outside the exclusive migration segment.
    #[tokio::test]
    async fn migrate_vm_destination_without_advertise_address_fails_closed() {
        let mock = Arc::new(MockCloudHypervisorAdapter::default());
        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(mock),
            std::path::PathBuf::from("/run/chv/stord/api.sock"),
            std::path::PathBuf::from("/run/chv/nwd/api.sock"),
            None,
            std::path::PathBuf::from("/var/lib/chv/agent"),
        );
        assert!(
            server.migration_advertise_addr.is_none(),
            "default construction must not invent a migration address"
        );

        let req = proto::MigrateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            source_node_id: "node-2".to_string(),
            destination_node_id: "node-1".to_string(),
            config: None,
        };
        let status = proto::lifecycle_service_server::LifecycleService::migrate_vm(
            &server,
            Request::new(req),
        )
        .await
        .expect_err("the destination must refuse without an advertised address");

        assert_eq!(status.code(), tonic::Code::FailedPrecondition);
        let message = status.message();
        assert!(
            message.contains("MIGRATION_NETWORK_UNISOLATED"),
            "the refusal must name the typed migration-network code: {message}"
        );
        assert!(
            message.contains("[migration] advertise_address"),
            "the refusal must name the missing key: {message}"
        );
        assert!(
            !server.migration_tasks.contains("op-1"),
            "a refused destination must not register a migration task"
        );
    }

    /// E09 B1: a destination dispatch must not receive into a guest this node is
    /// still sending. Clearing the source intent unconditionally would turn this
    /// node into the second writer the handoff exists to prevent.
    #[tokio::test]
    async fn migrate_vm_destination_refuses_a_guest_still_sending_here() {
        let server = test_server();
        server
            .cache
            .lock()
            .await
            .record_migration_intent("vm-1", "op-source", "node-2", 1_000);
        let task = tokio::spawn(std::future::pending::<()>());
        server.migration_tasks.insert(
            "op-source".to_string(),
            task.abort_handle(),
            CancellationToken::new(),
        );

        let req = proto::MigrateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            source_node_id: "node-2".to_string(),
            destination_node_id: "node-1".to_string(),
            config: None,
        };
        let status = proto::lifecycle_service_server::LifecycleService::migrate_vm(
            &server,
            Request::new(req),
        )
        .await
        .expect_err("a node still sending the guest must not receive it");
        assert_eq!(status.code(), tonic::Code::FailedPrecondition);
        assert!(
            status.message().contains("MIGRATION_IN_PROGRESS"),
            "{}",
            status.message()
        );
        assert!(
            server.cache.lock().await.migration_intent("vm-1").is_some(),
            "the source intent must survive the refusal"
        );

        task.abort();
        let _ = task.await;
    }

    /// The source `migrate_vm` handler must register the spawned disk+memory
    /// task with the exact `TransferWindow` the task uses. A fresh default
    /// window would let `CancelMigration` confirm and force-drop a source still
    /// sending after its memory phase sealed as outcome-unknown.
    #[tokio::test]
    async fn migrate_vm_source_shares_transfer_window_and_retains_sealed_task() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        {
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                            MockStord::default(),
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let mock = Arc::new(MockCloudHypervisorAdapter::default());
        *mock.migration_timeout.lock().unwrap() = true;
        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(mock),
            socket,
            std::path::PathBuf::from("/run/chv/nwd/api.sock"),
            None,
            dir.path().to_path_buf(),
        );

        let req = proto::MigrateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            source_node_id: "node-1".to_string(),
            destination_node_id: "node-2".to_string(),
            config: None,
        };
        proto::lifecycle_service_server::LifecycleService::migrate_vm(&server, Request::new(req))
            .await
            .expect("the source must ACK the migration");

        assert!(
            server.migration_tasks.contains("op-1"),
            "the source task must be registered before the ACK"
        );

        // No attached volumes: the disk phase skips stord triggers and goes
        // straight to the memory phase, where the mock timeout seals the
        // transfer window. The registry entry only observes that state if it
        // shares the same `TransferWindow`.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while !server.migration_tasks.transfer_in_progress("op-1") {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the registry must observe the task's sealed transfer window"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        server.migration_tasks.remove("op-1");
        assert!(
            server.migration_tasks.contains("op-1"),
            "a sealed source task must stay tracked after remove"
        );
        assert!(server.migration_tasks.transfer_in_progress("op-1"));
    }

    #[tokio::test]
    async fn apply_vm_desired_state_updates_generation_and_fragment() {
        let server = test_server();
        let req = proto::ApplyVmDesiredStateRequest {
            meta: Some(test_meta("5")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            fragment: Some(proto::DesiredStateFragment {
                id: "vm-1".to_string(),
                kind: "vm".to_string(),
                generation: "5".to_string(),
                spec_json: vec![],
                policy_json: vec![],
                updated_at: "".to_string(),
                updated_by: "".to_string(),
            }),
        };
        let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(req),
        )
        .await;
        assert!(resp.is_ok());
        let cache = server.cache.lock().await;
        assert_eq!(cache.get_generation("vm", "vm-1"), Some(&"5".to_string()));
        assert!(cache.get_fragment("vm", "vm-1").is_some());
    }

    /// #1005: a generation-1 legacy create whose declared boot capacity is
    /// smaller than the seed is refused in-band as a terminal
    /// `Failed/INVALID_ARGUMENT` ack. Nothing is journaled and the cache is
    /// not mutated, so the CP cannot advertise the VM as Running and no
    /// reconcile tick has a fragment to converge.
    #[tokio::test]
    async fn apply_vm_desired_state_refuses_an_undersized_disk_before_ack() {
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("oversized-seed.img");
        std::fs::write(&seed, vec![7u8; 8192]).unwrap();
        let spec_json = format!(
            r#"{{"name":"vm-1","cpus":2,"memory_bytes":1024,"kernel_path":"/dev/null","disk_seed_path":{},"disks":[{{"volume_id":"vol-boot","size_bytes":4096}}],"nics":[]}}"#,
            serde_json::to_string(&seed.to_string_lossy()).unwrap()
        );

        let server = test_server();
        let before_observed = server.cache.lock().await.observed_generation.clone();
        let req = proto::ApplyVmDesiredStateRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            fragment: Some(proto::DesiredStateFragment {
                id: "vm-1".to_string(),
                kind: "vm".to_string(),
                generation: "1".to_string(),
                spec_json: spec_json.into_bytes(),
                policy_json: vec![],
                updated_at: "".to_string(),
                updated_by: "".to_string(),
            }),
        };
        let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(req),
        )
        .await
        .expect("a deterministic refusal is an in-band ack, not a transport error");
        let meta = resp
            .into_inner()
            .result
            .expect("refusal carries result meta");
        assert_eq!(meta.status, chv_common::ACK_STATUS_FAILED);
        assert_eq!(meta.error_code, "INVALID_ARGUMENT");
        assert!(
            meta.human_summary.contains("4096") && meta.human_summary.contains("8192"),
            "the refusal must name the requested and seed sizes: {}",
            meta.human_summary
        );

        let cache = server.cache.lock().await;
        assert_eq!(
            cache.observed_generation, before_observed,
            "a refused create must not advance the cache"
        );
        assert!(
            cache.get_generation("vm", "vm-1").is_none(),
            "no desired generation may be journaled"
        );
        assert!(
            cache.get_fragment("vm", "vm-1").is_none(),
            "no guest fragment may be journaled, so no reconcile tick is armed"
        );
        assert_eq!(
            cache
                .local_vm_tombstones
                .get("vm-1")
                .map(|t| t.reason.as_str()),
            Some("create_refused"),
            "the refusal must leave local evidence so a later delete converges"
        );
    }

    /// #1005 companion: a seed that fits the declared capacity keeps the
    /// existing accept path — `ok` plus the journaled fragment.
    #[tokio::test]
    async fn apply_vm_desired_state_accepts_a_sufficient_disk() {
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("fitting-seed.img");
        std::fs::write(&seed, vec![7u8; 4096]).unwrap();
        let spec_json = format!(
            r#"{{"name":"vm-1","cpus":2,"memory_bytes":1024,"kernel_path":"/dev/null","disk_seed_path":{},"disks":[{{"volume_id":"vol-boot","size_bytes":8192}}],"nics":[]}}"#,
            serde_json::to_string(&seed.to_string_lossy()).unwrap()
        );

        let server = test_server();
        let req = proto::ApplyVmDesiredStateRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            fragment: Some(proto::DesiredStateFragment {
                id: "vm-1".to_string(),
                kind: "vm".to_string(),
                generation: "1".to_string(),
                spec_json: spec_json.into_bytes(),
                policy_json: vec![],
                updated_at: "".to_string(),
                updated_by: "".to_string(),
            }),
        };
        let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(req),
        )
        .await
        .expect("a sufficient seed is accepted");
        assert_eq!(resp.into_inner().result.expect("result meta").status, "ok");
        let cache = server.cache.lock().await;
        assert_eq!(cache.get_generation("vm", "vm-1"), Some(&"1".to_string()));
        assert!(cache.get_fragment("vm", "vm-1").is_some());
    }

    /// #1005 review: stord applies its seed guard only when the destination
    /// artifact is absent (`LocalFileBackend::open` seeds only `!path_exists`).
    /// An already-materialized volume — for example a data disk attached while
    /// a retrying create awaits dispatch — must not be compared against the VM
    /// seed, or a create the backend would complete is refused.
    #[tokio::test]
    async fn apply_vm_desired_state_skips_the_seed_guard_for_an_existing_artifact() {
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("seed.img");
        std::fs::write(&seed, vec![7u8; 8192]).unwrap();
        let spec_json = format!(
            r#"{{"name":"vm-1","cpus":2,"memory_bytes":1024,"kernel_path":"/dev/null","disk_seed_path":{},"disks":[{{"volume_id":"vol-boot","size_bytes":16384}},{{"volume_id":"vol-data","size_bytes":1024}}],"nics":[]}}"#,
            serde_json::to_string(&seed.to_string_lossy()).unwrap()
        );
        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            std::path::PathBuf::from("/run/chv/stord/api.sock"),
            std::path::PathBuf::from("/run/chv/nwd/api.sock"),
            None,
            dir.path().to_path_buf(),
        );
        let request = || proto::ApplyVmDesiredStateRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            fragment: Some(proto::DesiredStateFragment {
                id: "vm-1".to_string(),
                kind: "vm".to_string(),
                generation: "1".to_string(),
                spec_json: spec_json.clone().into_bytes(),
                policy_json: vec![],
                updated_at: "".to_string(),
                updated_by: "".to_string(),
            }),
        };

        // The data artifact is absent, so stord would seed it: 1 KiB < 8 KiB
        // seed is a real future materialisation failure and is refused.
        let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(request()),
        )
        .await
        .expect("a deterministic refusal is an in-band ack");
        let meta = resp.into_inner().result.expect("result meta");
        assert_eq!(meta.status, chv_common::ACK_STATUS_FAILED);
        assert_eq!(meta.error_code, "INVALID_ARGUMENT");
        assert!(meta.human_summary.contains("1024") && meta.human_summary.contains("8192"));
        assert!(
            server
                .cache
                .lock()
                .await
                .get_fragment("vm", "vm-1")
                .is_none(),
            "a refused create must not journal the fragment"
        );

        // The same data volume now has an artifact: stord leaves it untouched,
        // so the create must be accepted even though 1 KiB < seed.
        let vm_dir = dir.path().join("vms").join("vm-1");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_dir.join("vol-data.img"), b"existing-data").unwrap();
        let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(request()),
        )
        .await
        .expect("an existing artifact keeps the seed guard out of the way");
        assert_eq!(resp.into_inner().result.expect("result meta").status, "ok");
        let cache = server.cache.lock().await;
        assert_eq!(cache.get_generation("vm", "vm-1"), Some(&"1".to_string()));
        assert!(cache.get_fragment("vm", "vm-1").is_some());
    }

    /// #1005 review: when every destination already exists, stord never reads
    /// the seed, so an unreadable qcow2 seed must not abort a create the
    /// backend would complete.
    #[tokio::test]
    async fn seed_preflight_skips_an_unreadable_seed_when_nothing_is_materialised() {
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("broken.qcow2");
        // qcow2 magic with a body `qemu-img` cannot parse; if qemu-img is not
        // installed the probe fails the same way. Either way, no inspection
        // may happen because no destination needs seeding.
        std::fs::write(&seed, b"QFI\xfbnot-a-qcow2").unwrap();
        let spec_json = format!(
            r#"{{"name":"vm-1","cpus":2,"memory_bytes":1024,"kernel_path":"/dev/null","disk_seed_path":{},"disks":[{{"volume_id":"vol-boot","size_bytes":4096}}],"nics":[]}}"#,
            serde_json::to_string(&seed.to_string_lossy()).unwrap()
        );
        let vm_dir = dir.path().join("vms").join("vm-1");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(vm_dir.join("vol-boot.img"), b"already-materialized").unwrap();

        let server = test_server_with_runtime_dir(dir.path().to_path_buf());
        let req = proto::ApplyVmDesiredStateRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            fragment: Some(proto::DesiredStateFragment {
                id: "vm-1".to_string(),
                kind: "vm".to_string(),
                generation: "1".to_string(),
                spec_json: spec_json.into_bytes(),
                policy_json: vec![],
                updated_at: "".to_string(),
                updated_by: "".to_string(),
            }),
        };
        let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(req),
        )
        .await
        .expect("an existing artifact needs no seed inspection");
        assert_eq!(resp.into_inner().result.expect("result meta").status, "ok");
        assert!(
            server
                .cache
                .lock()
                .await
                .get_fragment("vm", "vm-1")
                .is_some(),
            "the create still journals normally"
        );
    }

    /// #1005 review: a create refused by the seed preflight journals no
    /// fragment, so the tombstone is the only local evidence — a delete must
    /// still converge, and a duplicate delete (lost ack) must converge again.
    #[tokio::test]
    async fn delete_vm_converges_after_a_refused_create_and_a_retry() {
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("oversized-seed.img");
        std::fs::write(&seed, vec![7u8; 8192]).unwrap();
        let spec_json = format!(
            r#"{{"name":"vm-1","cpus":2,"memory_bytes":1024,"kernel_path":"/dev/null","disk_seed_path":{},"disks":[{{"volume_id":"vol-boot","size_bytes":4096}}],"nics":[]}}"#,
            serde_json::to_string(&seed.to_string_lossy()).unwrap()
        );
        let server = test_server_with_runtime_dir(dir.path().to_path_buf());
        let apply = proto::ApplyVmDesiredStateRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            fragment: Some(proto::DesiredStateFragment {
                id: "vm-1".to_string(),
                kind: "vm".to_string(),
                generation: "1".to_string(),
                spec_json: spec_json.into_bytes(),
                policy_json: vec![],
                updated_at: "".to_string(),
                updated_by: "".to_string(),
            }),
        };
        let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(apply),
        )
        .await
        .expect("the undersized create is refused in-band");
        assert_eq!(
            resp.into_inner().result.expect("result meta").error_code,
            "INVALID_ARGUMENT"
        );
        assert!(
            !dir.path().join("vms").join("vm-1").exists(),
            "a refused create leaves no runtime dir"
        );

        let delete = || proto::DeleteVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            force: false,
        };
        let resp = proto::lifecycle_service_server::LifecycleService::delete_vm(
            &server,
            Request::new(delete()),
        )
        .await
        .expect("a refused create must still be deletable");
        assert_eq!(resp.into_inner().result.expect("result meta").status, "ok");
        {
            let cache = server.cache.lock().await;
            assert_eq!(
                cache
                    .local_vm_tombstones
                    .get("vm-1")
                    .map(|t| t.reason.as_str()),
                Some("deleted")
            );
        }
        let resp = proto::lifecycle_service_server::LifecycleService::delete_vm(
            &server,
            Request::new(delete()),
        )
        .await
        .expect("a duplicate delete must converge");
        assert_eq!(resp.into_inner().result.expect("result meta").status, "ok");
    }

    /// #1005 review: a delete that succeeds before the first reconcile has
    /// only the fragment as evidence; the success clears it, so the retry
    /// after a lost ack needs the tombstone.
    #[tokio::test]
    async fn delete_vm_retry_after_a_fragment_only_success_converges() {
        let dir = tempfile::tempdir().unwrap();
        let server = test_server_with_runtime_dir(dir.path().to_path_buf());
        {
            let mut cache = server.cache.lock().await;
            cache.observe_generation("vm", "vm-1", "1");
            cache.store_fragment(
                "vm",
                "vm-1",
                crate::cache::DesiredStateFragment {
                    id: "vm-1".to_string(),
                    kind: "vm".to_string(),
                    generation: "1".to_string(),
                    spec_json: vec![],
                    policy_json: vec![],
                    updated_at: String::new(),
                    updated_by: String::new(),
                },
            );
        }
        let delete = || proto::DeleteVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            force: false,
        };
        proto::lifecycle_service_server::LifecycleService::delete_vm(
            &server,
            Request::new(delete()),
        )
        .await
        .expect("the fragment is local evidence");
        {
            let cache = server.cache.lock().await;
            assert!(
                cache.get_fragment("vm", "vm-1").is_none(),
                "the success clears the fragment"
            );
            assert!(
                !dir.path().join("vms").join("vm-1").exists(),
                "no runtime dir was ever created"
            );
        }
        proto::lifecycle_service_server::LifecycleService::delete_vm(
            &server,
            Request::new(delete()),
        )
        .await
        .expect("the tombstone keeps the duplicate delete converging");
    }

    /// #1005 review: a preflight that lost the race to a newer accepted create
    /// must not resurrect a cleared tombstone on the old node.
    #[tokio::test]
    async fn refused_create_tombstone_is_gated_on_the_current_generation_and_absent_fragment() {
        let server = test_server();
        let meta = test_meta("1");
        // A newer generation already landed: this dispatch is stale.
        server
            .cache
            .lock()
            .await
            .observe_generation("vm", "vm-1", "2");
        let err = server
            .record_refused_tombstone_if_current(&meta, "vm-1")
            .await
            .expect_err("a stale dispatch must not write local evidence");
        assert_eq!(err.code(), tonic::Code::FailedPrecondition);
        assert!(
            !server.cache.lock().await.has_local_vm_tombstone("vm-1"),
            "the newer create's clear must stand"
        );

        // Same generation, but an accepted fragment already exists (a retry
        // whose seed changed under it): the fragment is evidence enough.
        let mut cache = server.cache.lock().await;
        cache.remove_vm_state("vm-1");
        cache.observe_generation("vm", "vm-1", "1");
        cache.store_fragment(
            "vm",
            "vm-1",
            crate::cache::DesiredStateFragment {
                id: "vm-1".to_string(),
                kind: "vm".to_string(),
                generation: "1".to_string(),
                spec_json: vec![],
                policy_json: vec![],
                updated_at: String::new(),
                updated_by: String::new(),
            },
        );
        drop(cache);
        server
            .record_refused_tombstone_if_current(&meta, "vm-1")
            .await
            .expect("a current dispatch is accepted");
        assert!(
            !server.cache.lock().await.has_local_vm_tombstone("vm-1"),
            "an accepted fragment needs no tombstone"
        );

        // No fragment, current generation: the refusal is the only evidence.
        let mut cache = server.cache.lock().await;
        cache.remove_vm_state("vm-1");
        cache.observe_generation("vm", "vm-1", "1");
        drop(cache);
        server
            .record_refused_tombstone_if_current(&meta, "vm-1")
            .await
            .expect("a current refusal records evidence");
        assert_eq!(
            server
                .cache
                .lock()
                .await
                .local_vm_tombstones
                .get("vm-1")
                .map(|t| t.reason.as_str()),
            Some("create_refused")
        );
    }

    /// #1005 review: a traversal-shaped id must be refused before it can make
    /// `vm_runtime_dir` resolve to an existing parent and look locally known.
    #[tokio::test]
    async fn delete_vm_refuses_a_traversal_vm_id() {
        let server = test_server();
        let req = proto::DeleteVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "..".to_string(),
            force: false,
        };
        let err = proto::lifecycle_service_server::LifecycleService::delete_vm(
            &server,
            Request::new(req),
        )
        .await
        .expect_err("an unsafe id is never an idempotent delete");
        assert_eq!(err.code(), tonic::Code::InvalidArgument);
    }

    /// #1005: deleting a VM the runtime never created is the idempotent end
    /// state, not a retryable rejection. Cleanup tolerates the absent
    /// artifacts and the cache row is still removed.
    #[tokio::test]
    async fn delete_vm_treats_absent_runtime_as_success() {
        let server = test_server();
        {
            let mut cache = server.cache.lock().await;
            cache.observe_generation("vm", "vm-1", "1");
            cache.store_fragment(
                "vm",
                "vm-1",
                crate::cache::DesiredStateFragment {
                    id: "vm-1".to_string(),
                    kind: "vm".to_string(),
                    generation: "1".to_string(),
                    spec_json: vec![],
                    policy_json: vec![],
                    updated_at: String::new(),
                    updated_by: String::new(),
                },
            );
        }
        assert!(
            server.vm_runtime.get("vm-1").await.is_none(),
            "the runtime has no entry for this VM"
        );

        let req = proto::DeleteVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            force: false,
        };
        let resp = proto::lifecycle_service_server::LifecycleService::delete_vm(
            &server,
            Request::new(req),
        )
        .await
        .expect("an absent runtime is an idempotent delete success");
        assert_eq!(resp.into_inner().result.expect("result meta").status, "ok");
        let cache = server.cache.lock().await;
        assert!(
            cache.get_generation("vm", "vm-1").is_none(),
            "the absent-runtime success must still clear the cache row"
        );
        assert!(cache.get_fragment("vm", "vm-1").is_none());
    }

    /// #1005 review: absorbing `NotFound` is only safe when this node has
    /// local evidence it accepted the VM. A delete misrouted to a node with
    /// neither a journaled fragment nor a runtime dir must surface, never ack
    /// `ok` while the guest runs elsewhere.
    #[tokio::test]
    async fn delete_vm_does_not_absorb_not_found_without_local_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            std::path::PathBuf::from("/run/chv/stord/api.sock"),
            std::path::PathBuf::from("/run/chv/nwd/api.sock"),
            None,
            dir.path().to_path_buf(),
        );
        assert!(
            !dir.path().join("vms").join("vm-1").exists(),
            "this node has no runtime dir for the VM"
        );

        let req = proto::DeleteVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            force: false,
        };
        let err = proto::lifecycle_service_server::LifecycleService::delete_vm(
            &server,
            Request::new(req),
        )
        .await
        .expect_err("a delete for an unknown VM must not silently succeed");
        assert_eq!(err.code(), tonic::Code::NotFound);
        assert!(
            err.message().contains("not found"),
            "the runtime NotFound must ride the status: {}",
            err.message()
        );
    }

    /// #1005 companion: every other runtime delete error keeps failing (only
    /// `NotFound { resource: "vm" }` converges).
    #[tokio::test]
    async fn delete_vm_keeps_a_non_not_found_runtime_error() {
        let adapter = MockCloudHypervisorAdapter::default();
        *adapter.fail_delete.lock().unwrap() = true;
        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        cache.observe_generation("vm", "vm-1", "1");
        let server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(Arc::new(adapter)),
            std::path::PathBuf::from("/run/chv/stord/api.sock"),
            std::path::PathBuf::from("/run/chv/nwd/api.sock"),
            None,
            std::path::PathBuf::from("/var/lib/chv/agent"),
        );

        let req = proto::DeleteVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            force: false,
        };
        let err = proto::lifecycle_service_server::LifecycleService::delete_vm(
            &server,
            Request::new(req),
        )
        .await
        .expect_err("a kill/delete refusal must stay a failure");
        assert_eq!(err.code(), tonic::Code::NotFound);
        assert!(
            err.message().contains("forced delete failure"),
            "the underlying runtime error rides the status: {}",
            err.message()
        );
        assert!(
            server
                .cache
                .lock()
                .await
                .get_generation("vm", "vm-1")
                .is_some(),
            "a failed delete must not clear the cache row"
        );
    }

    #[tokio::test]
    async fn reconcile_refuses_a_foreign_node_id_before_writing() {
        let server = test_server();
        let foreign = proto::ApplyNodeDesiredStateRequest {
            meta: Some(test_meta("2")),
            node_id: "node-2".to_string(),
            fragment: Some(proto::DesiredStateFragment {
                id: "node-2".to_string(),
                kind: "node".to_string(),
                generation: "2".to_string(),
                ..Default::default()
            }),
        };
        let before_generation = server.cache.lock().await.observed_generation.clone();
        let err = proto::reconcile_service_server::ReconcileService::apply_node_desired_state(
            &server,
            Request::new(foreign),
        )
        .await
        .expect_err("a request for another node must be rejected");
        assert_eq!(err.code(), tonic::Code::PermissionDenied);
        assert!(
            err.message().contains("does not match this agent"),
            "{}",
            err.message()
        );
        assert_eq!(
            server.cache.lock().await.observed_generation,
            before_generation,
            "a foreign request must not advance the cache"
        );

        // The agent's own node id still works: this is a binding check, not a
        // blanket refusal.
        let own = node_desired_state_request();
        let response = proto::reconcile_service_server::ReconcileService::apply_node_desired_state(
            &server,
            Request::new(own),
        )
        .await
        .expect("the enrolled node id is accepted");
        assert_eq!(
            response.into_inner().result.expect("result meta").status,
            "ok"
        );
    }

    #[tokio::test]
    async fn lifecycle_refuses_a_foreign_node_id_before_side_effects() {
        let server = test_server();
        let foreign = proto::StartVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-2".to_string(),
            vm_id: "vm-foreign".to_string(),
        };
        let err = proto::lifecycle_service_server::LifecycleService::start_vm(
            &server,
            Request::new(foreign),
        )
        .await
        .expect_err("a lifecycle request for another node must be rejected");
        assert_eq!(err.code(), tonic::Code::PermissionDenied);
        assert!(
            err.message().contains("does not match this agent"),
            "{}",
            err.message()
        );
        assert!(
            server.vm_runtime.get("vm-foreign").await.is_none(),
            "the refused request must not reach the VM runtime"
        );
    }

    #[tokio::test]
    async fn create_vm_lifecycle_flow() {
        let server = test_server();
        let vm_spec_json = r#"{"name":"vm-1","cpus":2,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
        let create_req = proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: "vm-1".to_string(),
                vm_spec_json: vm_spec_json.as_bytes().to_vec(),
            }),
        };
        let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
            &server,
            Request::new(create_req),
        )
        .await;
        assert!(resp.is_ok());

        let start_req = proto::StartVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
        };
        let resp = proto::lifecycle_service_server::LifecycleService::start_vm(
            &server,
            Request::new(start_req),
        )
        .await;
        assert!(resp.is_ok());
        assert_eq!(
            server.vm_runtime.get("vm-1").await.unwrap().runtime_status,
            "Running"
        );

        let stop_req = proto::StopVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            force: false,
        };
        let resp = proto::lifecycle_service_server::LifecycleService::stop_vm(
            &server,
            Request::new(stop_req),
        )
        .await;
        assert!(resp.is_ok());
        assert_eq!(
            server.vm_runtime.get("vm-1").await.unwrap().runtime_status,
            "Stopped"
        );
    }

    fn create_vm_request(vm_id: &str, desired_state: &str) -> proto::CreateVmRequest {
        let spec = serde_json::json!({
            "name": vm_id,
            "cpus": 2,
            "memory_bytes": 1024,
            "kernel_path": "/dev/null",
            "disks": [],
            "nics": [],
            "desired_state": desired_state,
        });
        proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: vm_id.to_string(),
                vm_spec_json: spec.to_string().into_bytes(),
            }),
        }
    }

    /// #1036: the legacy create path must boot a VM whose spec requests
    /// `Running`, so `runtime_status` is not left at `Created` behind an API
    /// that already reports Running.
    #[tokio::test]
    async fn create_vm_with_desired_running_boots_on_create() {
        let (server, mock, _dir) = test_server_with_mock_runtime();
        let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
            &server,
            Request::new(create_vm_request("vm-boot", "Running")),
        )
        .await
        .expect("create must succeed");
        assert_eq!(
            resp.get_ref().result.as_ref().map(|r| r.status.as_str()),
            Some("ok")
        );
        assert_eq!(
            server
                .vm_runtime
                .get("vm-boot")
                .await
                .expect("runtime record")
                .runtime_status,
            "Running",
            "a Running create must leave the runtime record Running"
        );
        assert_eq!(
            mock.start_calls.lock().unwrap().as_slice(),
            ["vm-boot"],
            "the create must issue exactly one boot"
        );
    }

    /// #1036: `Stopped` create is create-only and must not boot.
    #[tokio::test]
    async fn create_vm_with_desired_stopped_does_not_boot() {
        let (server, mock, _dir) = test_server_with_mock_runtime();
        proto::lifecycle_service_server::LifecycleService::create_vm(
            &server,
            Request::new(create_vm_request("vm-stopped", "Stopped")),
        )
        .await
        .expect("Stopped create must succeed");
        assert_eq!(
            server
                .vm_runtime
                .get("vm-stopped")
                .await
                .expect("runtime record")
                .runtime_status,
            "Created"
        );
        assert!(
            mock.start_calls.lock().unwrap().is_empty(),
            "a Stopped create must not issue a boot"
        );
    }

    struct BootFailureHarness {
        _dir: tempfile::TempDir,
        server: AgentServer,
        adapter: Arc<MockCloudHypervisorAdapter>,
        tracker: CleanupTracker,
        opens: StordOpenLog,
        authority: Arc<MockLeaseAuthority>,
    }

    /// Build the legacy create handler with real mock stord/nwd servers, an
    /// NFS boot disk, and a NIC, configured so the create-time boot fails.
    async fn boot_failure_harness(fail_delete: bool) -> BootFailureHarness {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = StordOpenLog::default();
        {
            let opens = opens.clone();
            let uds = tokio::net::UnixListener::bind(&stord_socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                            MockStord { opens },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }
        let tracker = CleanupTracker::default();
        {
            let tracker = tracker.clone();
            let uds = tokio::net::UnixListener::bind(&nwd_socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                            MockCleanupNwd {
                                tracker,
                                fail_attach: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                            },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let cache = Arc::new(tokio::sync::Mutex::new(cache));
        let authority = MockLeaseAuthority::granting(5);
        let manager = crate::volume_lease_client::VolumeLeaseManager::new(
            authority.clone(),
            Arc::new(crate::volume_lease_client::StordLeaseWitness::new(
                stord_socket.clone(),
            )),
            "node-1",
            cache.clone(),
            None,
        );
        let adapter = Arc::new(MockCloudHypervisorAdapter::default());
        *adapter.fail_start.lock().unwrap() = true;
        *adapter.fail_delete.lock().unwrap() = fail_delete;
        let server = AgentServer::new(
            cache,
            VmRuntime::new(adapter.clone()),
            stord_socket,
            nwd_socket,
            None,
            dir.path().to_path_buf(),
        )
        .with_volume_leases(manager);
        BootFailureHarness {
            _dir: dir,
            server,
            adapter,
            tracker,
            opens,
            authority,
        }
    }

    fn running_boot_failure_request() -> proto::CreateVmRequest {
        let spec_json = r#"{"name":"vm-boot-fail","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","desired_state":"Running","disks":[{"volume_id":"vol-boot","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}],"nics":[{"network_id":"net-1","mac_address":"00:00:00:00:00:01","ip_address":"10.0.0.2"}]}"#;
        proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: "vm-boot-fail".to_string(),
                vm_spec_json: spec_json.as_bytes().to_vec(),
            }),
        }
    }

    /// Minimal WARN collector so the fail-delete branch can prove the cleanup
    /// error is logged rather than swallowed. Captures every field as text.
    #[derive(Clone, Default)]
    struct BootWarningLog(Arc<std::sync::Mutex<Vec<String>>>);

    struct BootWarningVisitor(Vec<String>);

    impl tracing::field::Visit for BootWarningVisitor {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.push(format!("{}={value:?}", field.name()));
        }

        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.0.push(format!("{}={value}", field.name()));
        }

        fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
            self.0.push(format!("{}={value}", field.name()));
        }

        fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
            self.0.push(format!("{}={value}", field.name()));
        }
    }

    impl tracing::Subscriber for BootWarningLog {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() == tracing::Level::WARN
        }

        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let mut visitor = BootWarningVisitor(Vec::new());
            event.record(&mut visitor);
            self.0.lock().unwrap().push(visitor.0.join(" "));
        }

        fn enter(&self, _span: &tracing::span::Id) {}

        fn exit(&self, _span: &tracing::span::Id) {}
    }

    /// #1036/#1015 review: the legacy handler answers with a tonic `Status`,
    /// which cannot carry the Core typed `BOOT_DID_NOT_EXECUTE` code, so the
    /// control plane terminalises the create as a generic failure and releases
    /// the still-`Pending`, unobserved boot volume. The create path must
    /// therefore compensate on a boot failure: delete the VMM and unwind the
    /// prepared disk/NIC so no legacy VM or handle outlives the volume row the
    /// CP just detached. (The production create path is Core-managed and
    /// carries the typed code; this is the non-production legacy lane.)
    #[tokio::test]
    async fn create_vm_boot_failure_compensates_and_leaves_no_vm_or_handles() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = StordOpenLog::default();
        {
            let opens = opens.clone();
            let uds = tokio::net::UnixListener::bind(&stord_socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                            MockStord { opens },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }
        let tracker = CleanupTracker::default();
        {
            let tracker = tracker.clone();
            let uds = tokio::net::UnixListener::bind(&nwd_socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                            MockCleanupNwd {
                                tracker,
                                fail_attach: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                            },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let cache = Arc::new(tokio::sync::Mutex::new(cache));
        let authority = MockLeaseAuthority::granting(5);
        let manager = crate::volume_lease_client::VolumeLeaseManager::new(
            authority.clone(),
            Arc::new(crate::volume_lease_client::StordLeaseWitness::new(
                stord_socket.clone(),
            )),
            "node-1",
            cache.clone(),
            None,
        );
        let adapter = Arc::new(MockCloudHypervisorAdapter::default());
        *adapter.boot_did_not_execute.lock().unwrap() = true;
        let server = AgentServer::new(
            cache.clone(),
            VmRuntime::new(adapter.clone()),
            stord_socket,
            nwd_socket,
            None,
            dir.path().to_path_buf(),
        )
        .with_volume_leases(manager);

        let spec_json = r#"{"name":"vm-boot-fail","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","desired_state":"Running","disks":[{"volume_id":"vol-boot","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}],"nics":[{"network_id":"net-1","mac_address":"00:00:00:00:00:01","ip_address":"10.0.0.2"}]}"#;
        let error = proto::lifecycle_service_server::LifecycleService::create_vm(
            &server,
            Request::new(proto::CreateVmRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                vm: Some(proto::VmMutationSpec {
                    vm_id: "vm-boot-fail".to_string(),
                    vm_spec_json: spec_json.as_bytes().to_vec(),
                }),
            }),
        )
        .await
        .expect_err("a failed boot must fail the create");
        assert_eq!(error.code(), tonic::Code::Internal);
        assert!(
            error.message().contains("boot failed"),
            "the failure must name the boot step: {}",
            error.message()
        );
        assert!(
            error
                .message()
                .contains("BOOT_DID_NOT_EXECUTE: guest execution was not observed"),
            "the tonic status must carry the stable typed code and wording: {}",
            error.message()
        );
        assert_eq!(
            adapter.start_calls.lock().unwrap().as_slice(),
            ["vm-boot-fail"],
            "the create must have attempted the boot"
        );

        assert!(
            server.vm_runtime.list().await.is_empty(),
            "the failed boot must not leave a runtime VM record"
        );
        assert!(
            !adapter.vms.lock().unwrap().contains_key("vm-boot-fail"),
            "the compensating delete must remove the adapter VM"
        );
        assert_eq!(
            tracker.detached_nics.lock().unwrap().as_slice(),
            ["vm-boot-fail-net-1".to_string()],
            "the attached NIC must be detached"
        );
        assert_eq!(
            opens.detaches.lock().unwrap().as_slice(),
            [("vol-boot".to_string(), "vm-boot-fail".to_string())],
            "the attached disk must be detached"
        );
        assert_eq!(
            opens.closes.lock().unwrap().as_slice(),
            [("vol-boot".to_string(), "handle-1".to_string())],
            "its session must be closed"
        );
        assert_eq!(
            authority.releases.lock().unwrap().as_slice(),
            [("vol-boot".to_string(), 5, "vm_delete".to_string())],
            "the lease is released after the confirmed close"
        );
        let cache = cache.lock().await;
        assert!(cache.volume_handles.is_empty());
        assert!(cache.vm_attachment_state("vm-boot-fail").is_none());
    }

    /// #1036/#1015 review: when the compensating VMM delete fails, the VMM may
    /// still be alive. Detaching its storage or releasing its lease would be
    /// unsafe, so the create retains the prepared resources for explicit
    /// cleanup and logs BOTH the boot and cleanup errors. The original boot
    /// failure remains the RPC error (the cleanup error is never substituted or
    /// swallowed).
    #[tokio::test]
    async fn create_vm_boot_failure_retains_resources_when_compensating_delete_fails() {
        let h = boot_failure_harness(true).await;
        let warnings = BootWarningLog::default();
        let _guard = tracing::subscriber::set_default(warnings.clone());
        // Parallel tests install/remove thread-local subscribers; rebuild the
        // callsite interest cache so the first WARN at a shared callsite is not
        // left disabled by a racing rebuild.
        tracing::callsite::rebuild_interest_cache();

        let error = proto::lifecycle_service_server::LifecycleService::create_vm(
            &h.server,
            Request::new(running_boot_failure_request()),
        )
        .await
        .expect_err("a failed boot must fail the create");
        assert_eq!(error.code(), tonic::Code::Internal);
        assert!(
            error.message().contains("boot failed"),
            "the RPC error must be the original boot failure: {}",
            error.message()
        );
        assert_eq!(
            h.adapter.start_calls.lock().unwrap().as_slice(),
            ["vm-boot-fail"],
            "the create must have attempted the boot"
        );
        assert!(
            h.adapter.vms.lock().unwrap().contains_key("vm-boot-fail"),
            "a failed compensating delete must leave the VMM for explicit cleanup"
        );

        // Nothing may be detached/released while the VMM's liveness is
        // unproven.
        assert!(
            h.tracker.detached_nics.lock().unwrap().is_empty(),
            "no NIC may be detached from a possibly-live VMM"
        );
        assert!(
            h.opens.detaches.lock().unwrap().is_empty(),
            "no disk may be detached from a possibly-live VMM"
        );
        assert!(
            h.opens.closes.lock().unwrap().is_empty(),
            "no stord session may be closed while the VMM may own it"
        );
        assert!(
            h.authority.releases.lock().unwrap().is_empty(),
            "no lease may be released while the VMM may still write the volume"
        );
        let cache = h.server.cache.lock().await;
        assert!(
            !cache.volume_handles.is_empty(),
            "the retained attachment must still be recorded"
        );
        assert!(
            cache.vm_attachment_state("vm-boot-fail").is_some(),
            "the retained VM attachment must stay visible for cleanup"
        );
        drop(cache);

        let logs = warnings.0.lock().unwrap().clone();
        // The shared "vm created but boot failed" callsite can be left
        // disabled by another parallel test's interest-cache rebuild, so the
        // retention warning (unique to this path) is the reliable witness:
        // it carries both the boot error and the cleanup error.
        assert!(
            logs.iter()
                .any(|line| line.contains("could not delete the VMM")
                    && line.contains("boot_error=")
                    && line.contains("forced start failure (fail_start knob)")
                    && line.contains("forced delete failure (fail_delete knob)")),
            "the boot and cleanup errors must be logged distinctly, not swallowed: {logs:?}"
        );
    }

    #[tokio::test]
    async fn lifecycle_stale_generation_rejected() {
        let server = test_server();
        let mut cache = server.cache.lock().await;
        cache.observe_generation("vm", "vm-1", "10");
        drop(cache);

        let req = proto::StartVmRequest {
            meta: Some(test_meta("9")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
        };
        let resp =
            proto::lifecycle_service_server::LifecycleService::start_vm(&server, Request::new(req))
                .await;
        assert_eq!(resp.unwrap_err().code(), tonic::Code::FailedPrecondition);
    }

    #[tokio::test]
    async fn reboot_vm_success() {
        let server = test_server();
        let vm_spec_json = r#"{"name":"vm-1","cpus":2,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
        let create_req = proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: "vm-1".to_string(),
                vm_spec_json: vm_spec_json.as_bytes().to_vec(),
            }),
        };
        let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
            &server,
            Request::new(create_req),
        )
        .await;
        assert!(resp.is_ok());

        let reboot_req = proto::RebootVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            force: false,
        };
        let resp = proto::lifecycle_service_server::LifecycleService::reboot_vm(
            &server,
            Request::new(reboot_req),
        )
        .await;
        assert!(resp.is_ok());
        assert_eq!(
            server.vm_runtime.get("vm-1").await.unwrap().runtime_status,
            "Running"
        );
    }

    #[tokio::test]
    async fn acknowledge_generation_matches() {
        let server = test_server();
        let mut cache = server.cache.lock().await;
        cache.observe_generation("vm", "vm-1", "5");
        drop(cache);

        let req = proto::AcknowledgeDesiredStateVersionRequest {
            meta: Some(test_meta("5")),
            node_id: "node-1".to_string(),
            fragment_kind: "vm".to_string(),
            fragment_id: "vm-1".to_string(),
            observed_generation: "5".to_string(),
            apply_status: "ok".to_string(),
        };
        let resp =
            proto::reconcile_service_server::ReconcileService::acknowledge_desired_state_version(
                &server,
                Request::new(req),
            )
            .await;
        assert!(resp.is_ok());
    }

    #[tokio::test]
    async fn acknowledge_generation_mismatch() {
        let server = test_server();
        let mut cache = server.cache.lock().await;
        cache.observe_generation("vm", "vm-1", "5");
        drop(cache);

        let req = proto::AcknowledgeDesiredStateVersionRequest {
            meta: Some(test_meta("4")),
            node_id: "node-1".to_string(),
            fragment_kind: "vm".to_string(),
            fragment_id: "vm-1".to_string(),
            observed_generation: "4".to_string(),
            apply_status: "ok".to_string(),
        };
        let resp =
            proto::reconcile_service_server::ReconcileService::acknowledge_desired_state_version(
                &server,
                Request::new(req),
            )
            .await;
        assert_eq!(resp.unwrap_err().code(), tonic::Code::FailedPrecondition);
    }

    /// Shared log of the `open_volume` RPCs the mock stord received:
    /// `(volume_id, backend_class, locator)` per call, in call order — so
    /// tests can pin the backend class and locator the agent threads into
    /// its opens (#379 PR 1; the locator joins in PR 2 to pin that
    /// populating the class does NOT change the locator default).
    /// `open_options` records each call's options map at the same index
    /// (#513 PR 1: the create handler's sized open — `size_bytes` — is
    /// pinned there). #522 PR 1 adds the delete-carrier pins:
    /// `closes`/`destroys` record the `close_volume`/`destroy_volume`
    /// calls, and `events` records the interleaved order of opens,
    /// closes, and destroys so the close→destroy sequence of the
    /// `delete_volume` handler can be pinned. #540 adds `clones`: the
    /// `prepare_clone` calls as `(source_volume_id, clone_name)` — the
    /// clone target id the agent threads (the whole basis of the
    /// carrier-locator dest) — plus its `prepare_clone:{id}` event.
    #[derive(Clone, Default)]
    struct StordOpenLog {
        opens: Arc<std::sync::Mutex<Vec<(String, String, String)>>>,
        /// E07.3: the lease grant on each `open_volume` call, index-aligned
        /// with `opens`. `None` is the historical no-lease open every
        /// non-`nfs` class must keep sending.
        open_leases:
            Arc<std::sync::Mutex<Vec<Option<chv_stord_api::chv_stord_api::VolumeLeaseGrant>>>>,
        /// E07.3: the export-witness releases the agent issued, in call order.
        lease_releases:
            Arc<std::sync::Mutex<Vec<chv_stord_api::chv_stord_api::ReleaseVolumeLeaseRequest>>>,
        open_options: Arc<std::sync::Mutex<Vec<std::collections::HashMap<String, String>>>>,
        /// E09: the `standby` flag on each `open_volume` call, index-aligned
        /// with `opens`, so a test can pin that a prepared disk never asks
        /// stord for a write open (and an ordinary disk never asks for
        /// standby).
        open_standby: Arc<std::sync::Mutex<Vec<bool>>>,
        closes: Arc<std::sync::Mutex<Vec<(String, String)>>>,
        destroys: Arc<std::sync::Mutex<Vec<(String, String, String)>>>,
        /// E07.2c: the options map on each `destroy_volume` call,
        /// index-aligned with `destroys`, so the delete carrier's export
        /// identity (and the empty map every other class sends) can be
        /// pinned.
        destroy_options: Arc<std::sync::Mutex<Vec<std::collections::HashMap<String, String>>>>,
        clones: Arc<std::sync::Mutex<Vec<(String, String)>>>,
        /// #990: `stat_volume` calls as `(volume_id, backend_class, locator)`.
        stats: Arc<std::sync::Mutex<Vec<(String, String, String)>>>,
        /// #990: the facts the next `stat_volume` reports. Default absent.
        stat_response: Arc<std::sync::Mutex<(bool, bool, u64)>>,
        /// #990: when set, `stat_volume` answers a retryable transport error
        /// so the agent-level mapping can be pinned.
        stat_transport_error: Arc<std::sync::atomic::AtomicBool>,
        events: Arc<std::sync::Mutex<Vec<String>>>,
        /// When set, `attach_volume_to_vm` answers RPC-OK with an in-band
        /// error, the way stord reports a backend attach failure (#711).
        fail_attach: Arc<std::sync::atomic::AtomicBool>,
        /// Durable session rows `list_volume_sessions` reports. Empty by
        /// default; a test seeds an orphan to pin the volume-delete sweep.
        sessions: Arc<std::sync::Mutex<Vec<chv_stord_api::chv_stord_api::VolumeSession>>>,
        /// Unwind coverage: detaches the agent issued, as
        /// `(volume_id, vm_id)`.
        detaches: Arc<std::sync::Mutex<Vec<(String, String)>>>,
        /// When set, `open_volume` for this volume id answers RPC-OK with an
        /// in-band error, modelling a backend open failure after the CP grant
        /// committed.
        fail_open: Arc<std::sync::Mutex<Option<String>>>,
        /// When set, the next `close_volume` answers an in-band error with
        /// this code and leaves the session row in place. Consumed on use, so
        /// a retry sees stord's normal success.
        fail_next_close: Arc<std::sync::Mutex<Option<String>>>,
        /// #978: when set, the next `prepare_snapshot` answers RPC-OK with
        /// this in-band `(error_code, human_summary)` refusal instead of
        /// success. Consumed on use, so one test can play a refusal then the
        /// normal success.
        prepare_snapshot_refusal: Arc<std::sync::Mutex<Option<(String, String)>>>,
        /// #978: same shape for `prepare_clone`.
        prepare_clone_refusal: Arc<std::sync::Mutex<Option<(String, String)>>>,
        /// #980: same shape for `restore_snapshot`, so a test can pin that a
        /// refused rollback is not acked `ok`.
        restore_snapshot_refusal: Arc<std::sync::Mutex<Option<(String, String)>>>,
        /// #980: same shape for `delete_snapshot`.
        delete_snapshot_refusal: Arc<std::sync::Mutex<Option<(String, String)>>>,
        /// #959: invocation counters for the copy RPCs, so replay tests can
        /// prove a duplicate dispatch never reaches stord.
        prepare_snapshot_calls: Arc<std::sync::atomic::AtomicUsize>,
        prepare_clone_calls: Arc<std::sync::atomic::AtomicUsize>,
        restore_snapshot_calls: Arc<std::sync::atomic::AtomicUsize>,
        /// #959: test gate held by a copy RPC so a test can observe a genuinely
        /// live handler and then release it or drop the handler future.
        copy_gate: Arc<CopyGate>,
    }

    /// #959: coordinates the mock copy RPCs with the replay tests. Zero
    /// initial permits: `started` is incremented by a copy RPC and consumed by
    /// the test; `release` is incremented by the test to let the copy finish.
    struct CopyGate {
        block: std::sync::atomic::AtomicBool,
        started: tokio::sync::Semaphore,
        release: tokio::sync::Semaphore,
    }

    impl Default for CopyGate {
        fn default() -> Self {
            Self {
                block: std::sync::atomic::AtomicBool::new(false),
                started: tokio::sync::Semaphore::new(0),
                release: tokio::sync::Semaphore::new(0),
            }
        }
    }

    #[derive(Default)]
    struct MockStord {
        opens: StordOpenLog,
    }

    impl MockStord {
        /// #959: optionally hold the copy RPC open so a test can observe a
        /// live handler and then release it (or abort the handler future).
        async fn hold_copy_gate(&self) {
            if self
                .opens
                .copy_gate
                .block
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                self.opens.copy_gate.started.add_permits(1);
                let permit = self
                    .opens
                    .copy_gate
                    .release
                    .acquire()
                    .await
                    .expect("the copy-release semaphore is never closed");
                permit.forget();
            }
        }
    }

    #[tonic::async_trait]
    impl chv_stord_api::chv_stord_api::storage_service_server::StorageService for MockStord {
        async fn list_volume_sessions(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::ListVolumeSessionsRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::ListVolumeSessionsResponse>, Status>
        {
            Ok(Response::new(
                chv_stord_api::chv_stord_api::ListVolumeSessionsResponse {
                    sessions: self.opens.sessions.lock().unwrap().clone(),
                },
            ))
        }

        async fn open_volume(
            &self,
            req: Request<chv_stord_api::chv_stord_api::OpenVolumeRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::OpenVolumeResponse>, Status> {
            let inner = req.into_inner();
            // #379 PR 1: record the backend class the agent threaded into
            // this open so the class-plumbing tests can pin it; PR 2 adds
            // the locator for the same reason. #513 PR 1 adds the options
            // map (index-aligned with `opens`) so the create handler's
            // sized open can be pinned.
            if self
                .opens
                .fail_open
                .lock()
                .unwrap()
                .as_deref()
                .is_some_and(|volume_id| volume_id == inner.volume_id)
            {
                return Ok(Response::new(
                    chv_stord_api::chv_stord_api::OpenVolumeResponse {
                        result: Some(chv_stord_api::chv_stord_api::Result {
                            status: "error".to_string(),
                            error_code: "open_failed".to_string(),
                            human_summary: "simulated backend open failure".to_string(),
                        }),
                        volume_id: inner.volume_id,
                        attachment_handle: String::new(),
                        export_kind: String::new(),
                        export_path: String::new(),
                    },
                ));
            }
            self.opens
                .open_leases
                .lock()
                .unwrap()
                .push(inner.lease.clone());
            self.opens.open_options.lock().unwrap().push(
                inner
                    .backend
                    .as_ref()
                    .map(|b| b.options.clone())
                    .unwrap_or_default(),
            );
            self.opens.open_standby.lock().unwrap().push(inner.standby);
            self.opens.opens.lock().unwrap().push((
                inner.volume_id.clone(),
                inner
                    .backend
                    .as_ref()
                    .map(|b| b.backend_class.clone())
                    .unwrap_or_default(),
                inner
                    .backend
                    .as_ref()
                    .map(|b| b.locator.clone())
                    .unwrap_or_default(),
            ));
            self.opens
                .events
                .lock()
                .unwrap()
                .push(format!("open:{}", inner.volume_id));
            Ok(Response::new(
                chv_stord_api::chv_stord_api::OpenVolumeResponse {
                    result: Some(chv_stord_api::chv_stord_api::Result {
                        status: "ok".to_string(),
                        error_code: "".to_string(),
                        human_summary: "".to_string(),
                    }),
                    volume_id: inner.volume_id,
                    attachment_handle: "handle-1".to_string(),
                    export_kind: "".to_string(),
                    export_path: "".to_string(),
                },
            ))
        }

        async fn attach_volume_to_vm(
            &self,
            req: Request<chv_stord_api::chv_stord_api::AttachVolumeToVmRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::AttachVolumeToVmResponse>, Status>
        {
            let inner = req.into_inner();
            if self
                .opens
                .fail_attach
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Ok(Response::new(
                    chv_stord_api::chv_stord_api::AttachVolumeToVmResponse {
                        result: Some(chv_stord_api::chv_stord_api::Result {
                            status: "error".to_string(),
                            error_code: "attach_failed".to_string(),
                            human_summary: "simulated backend attach failure".to_string(),
                        }),
                        volume_id: inner.volume_id,
                        vm_id: inner.vm_id,
                        export_kind: "".to_string(),
                        export_path: "".to_string(),
                    },
                ));
            }
            Ok(Response::new(
                chv_stord_api::chv_stord_api::AttachVolumeToVmResponse {
                    result: Some(chv_stord_api::chv_stord_api::Result {
                        status: "ok".to_string(),
                        error_code: "".to_string(),
                        human_summary: "".to_string(),
                    }),
                    volume_id: inner.volume_id,
                    vm_id: inner.vm_id,
                    export_kind: "".to_string(),
                    export_path: "".to_string(),
                },
            ))
        }

        async fn close_volume(
            &self,
            req: Request<chv_stord_api::chv_stord_api::CloseVolumeRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            // #522 PR 1: record the close so the delete-carrier tests
            // can pin the close→destroy ordering and the handle the
            // agent threaded (the cached handle, not a fabricated one).
            let inner = req.into_inner();
            self.opens
                .closes
                .lock()
                .unwrap()
                .push((inner.volume_id.clone(), inner.attachment_handle.clone()));
            if let Some(code) = self.opens.fail_next_close.lock().unwrap().take() {
                return Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                    status: "error".to_string(),
                    error_code: code,
                    human_summary: "simulated close failure".to_string(),
                }));
            }
            self.opens.sessions.lock().unwrap().retain(|s| {
                !(s.volume_id == inner.volume_id && s.attachment_handle == inner.attachment_handle)
            });
            self.opens
                .events
                .lock()
                .unwrap()
                .push(format!("close:{}", inner.volume_id));
            Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }

        // E07.3: record the witness release so tests can pin that the agent
        // releases it only after the CP row and with the cached epoch.
        async fn release_volume_lease(
            &self,
            req: Request<chv_stord_api::chv_stord_api::ReleaseVolumeLeaseRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            self.opens
                .lease_releases
                .lock()
                .unwrap()
                .push(req.into_inner());
            Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }
        async fn destroy_volume(
            &self,
            req: Request<chv_stord_api::chv_stord_api::DestroyVolumeRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            // #522 PR 1: record the destroy so the delete-carrier tests
            // can pin the DP4 carrier locator and class the agent
            // threaded, and the close→destroy ordering.
            let inner = req.into_inner();
            let (class, locator) = inner
                .backend
                .as_ref()
                .map(|b| (b.backend_class.clone(), b.locator.clone()))
                .unwrap_or_default();
            self.opens.destroy_options.lock().unwrap().push(
                inner
                    .backend
                    .as_ref()
                    .map(|b| b.options.clone())
                    .unwrap_or_default(),
            );
            self.opens.destroys.lock().unwrap().push((
                inner.volume_id.clone(),
                class.clone(),
                locator.clone(),
            ));
            self.opens
                .events
                .lock()
                .unwrap()
                .push(format!("destroy:{}", inner.volume_id));
            Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }

        async fn stat_volume(
            &self,
            req: Request<chv_stord_api::chv_stord_api::StatVolumeRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::StatVolumeResponse>, Status> {
            let inner = req.into_inner();
            self.opens.stats.lock().unwrap().push((
                inner.volume_id.clone(),
                inner.backend_class.clone(),
                inner.locator.clone(),
            ));
            if self
                .opens
                .stat_transport_error
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err(Status::unavailable("simulated stord transport failure"));
            }
            let (exists, part_in_flight, size_bytes) = *self.opens.stat_response.lock().unwrap();
            Ok(Response::new(
                chv_stord_api::chv_stord_api::StatVolumeResponse {
                    result: Some(chv_stord_api::chv_stord_api::Result {
                        status: "ok".to_string(),
                        error_code: "".to_string(),
                        human_summary: "".to_string(),
                    }),
                    exists,
                    part_in_flight,
                    size_bytes,
                },
            ))
        }

        async fn get_volume_health(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::VolumeHealthRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::VolumeHealthResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn detach_volume_from_vm(
            &self,
            req: Request<chv_stord_api::chv_stord_api::DetachVolumeFromVmRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            // #533: ok (not unimplemented) so the attach→detach→delete
            // lifecycle test can drive the detach between the open and
            // the destroy — recorded in the event log to pin the
            // interleaving.
            let inner = req.into_inner();
            self.opens
                .detaches
                .lock()
                .unwrap()
                .push((inner.volume_id.clone(), inner.vm_id.clone()));
            self.opens
                .events
                .lock()
                .unwrap()
                .push(format!("detach:{}", inner.volume_id));
            Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }

        async fn resize_volume(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::ResizeVolumeRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn prepare_snapshot(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::PrepareSnapshotRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            self.opens
                .prepare_snapshot_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.hold_copy_gate().await;
            if let Some((error_code, human_summary)) =
                self.opens.prepare_snapshot_refusal.lock().unwrap().take()
            {
                return Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                    status: "error".to_string(),
                    error_code,
                    human_summary,
                }));
            }
            Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }

        async fn prepare_clone(
            &self,
            req: Request<chv_stord_api::chv_stord_api::PrepareCloneRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            self.opens
                .prepare_clone_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.hold_copy_gate().await;
            if let Some((error_code, human_summary)) =
                self.opens.prepare_clone_refusal.lock().unwrap().take()
            {
                return Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                    status: "error".to_string(),
                    error_code,
                    human_summary,
                }));
            }
            // #540: record the clone so the clone lifecycle test can pin
            // the (source, target) pair the agent threaded — the target
            // id IS the clone name stord materializes the carrier
            // locator `{clone_id}.img` for.
            let inner = req.into_inner();
            self.opens
                .clones
                .lock()
                .unwrap()
                .push((inner.volume_id.clone(), inner.clone_name.clone()));
            self.opens
                .events
                .lock()
                .unwrap()
                .push(format!("prepare_clone:{}", inner.clone_name));
            Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }

        async fn restore_snapshot(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::RestoreSnapshotRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            self.opens
                .restore_snapshot_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.hold_copy_gate().await;
            if let Some((error_code, human_summary)) =
                self.opens.restore_snapshot_refusal.lock().unwrap().take()
            {
                return Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                    status: "error".to_string(),
                    error_code,
                    human_summary,
                }));
            }
            Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }

        async fn delete_snapshot(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::DeleteSnapshotRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            if let Some((error_code, human_summary)) =
                self.opens.delete_snapshot_refusal.lock().unwrap().take()
            {
                return Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                    status: "error".to_string(),
                    error_code,
                    human_summary,
                }));
            }
            Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }

        async fn stat_snapshot(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::StatSnapshotRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::StatSnapshotResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn set_device_policy(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::SetDevicePolicyRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn trigger_disk_migration(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::TriggerDiskMigrationRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::TriggerDiskMigrationResponse>, Status>
        {
            Err(Status::unimplemented(""))
        }
        async fn get_disk_migration_status(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::GetDiskMigrationStatusRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::GetDiskMigrationStatusResponse>, Status>
        {
            Err(Status::unimplemented(""))
        }
        async fn resume_disk_migration(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::ResumeDiskMigrationRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::ResumeDiskMigrationResponse>, Status>
        {
            Err(Status::unimplemented(""))
        }
    }

    #[derive(Clone, Default)]
    struct CleanupTracker {
        detached_volumes: Arc<std::sync::Mutex<Vec<String>>>,
        closed_volumes: Arc<std::sync::Mutex<Vec<String>>>,
        detached_nics: Arc<std::sync::Mutex<Vec<String>>>,
    }

    struct MockCleanupStord {
        tracker: CleanupTracker,
    }

    #[tonic::async_trait]
    impl chv_stord_api::chv_stord_api::storage_service_server::StorageService for MockCleanupStord {
        async fn list_volume_sessions(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::ListVolumeSessionsRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::ListVolumeSessionsResponse>, Status>
        {
            Ok(Response::new(
                chv_stord_api::chv_stord_api::ListVolumeSessionsResponse { sessions: vec![] },
            ))
        }

        async fn open_volume(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::OpenVolumeRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::OpenVolumeResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn attach_volume_to_vm(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::AttachVolumeToVmRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::AttachVolumeToVmResponse>, Status>
        {
            Err(Status::unimplemented(""))
        }

        async fn close_volume(
            &self,
            req: Request<chv_stord_api::chv_stord_api::CloseVolumeRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            self.tracker
                .closed_volumes
                .lock()
                .unwrap()
                .push(req.into_inner().volume_id);
            Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }

        // No cleanup test installs a volume lease manager, so the agent's
        // explicit release path never reaches this mock. A call here would
        // mean the VM-delete cleanup started releasing authority it never
        // acquired.
        async fn release_volume_lease(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::ReleaseVolumeLeaseRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }
        // #522 PR 1: not driven by the cleanup tests (VM delete stops
        // at close, by design — the reclaim primitive is the
        // delete-volume carrier's, not the VM-delete path's).
        async fn destroy_volume(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::DestroyVolumeRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn stat_volume(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::StatVolumeRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::StatVolumeResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn get_volume_health(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::VolumeHealthRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::VolumeHealthResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn detach_volume_from_vm(
            &self,
            req: Request<chv_stord_api::chv_stord_api::DetachVolumeFromVmRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            self.tracker
                .detached_volumes
                .lock()
                .unwrap()
                .push(req.into_inner().volume_id);
            Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }

        async fn resize_volume(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::ResizeVolumeRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn prepare_snapshot(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::PrepareSnapshotRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn prepare_clone(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::PrepareCloneRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn restore_snapshot(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::RestoreSnapshotRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn delete_snapshot(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::DeleteSnapshotRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn stat_snapshot(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::StatSnapshotRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::StatSnapshotResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn set_device_policy(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::SetDevicePolicyRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn trigger_disk_migration(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::TriggerDiskMigrationRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::TriggerDiskMigrationResponse>, Status>
        {
            Err(Status::unimplemented(""))
        }
        async fn get_disk_migration_status(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::GetDiskMigrationStatusRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::GetDiskMigrationStatusResponse>, Status>
        {
            Err(Status::unimplemented(""))
        }
        async fn resume_disk_migration(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::ResumeDiskMigrationRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::ResumeDiskMigrationResponse>, Status>
        {
            Err(Status::unimplemented(""))
        }
    }

    struct MockCleanupNwd {
        tracker: CleanupTracker,
        /// When true, `attach_vm_nic` answers an in-band error; a create
        /// test uses this to drive the shared unwind after the disk phase.
        fail_attach: Arc<std::sync::atomic::AtomicBool>,
    }

    #[tonic::async_trait]
    impl chv_nwd_api::chv_nwd_api::network_service_server::NetworkService for MockCleanupNwd {
        async fn list_namespace_state(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::ListNamespaceStateRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::ListNamespaceStateResponse>, Status>
        {
            Ok(Response::new(
                chv_nwd_api::chv_nwd_api::ListNamespaceStateResponse { items: vec![] },
            ))
        }

        async fn ensure_network_topology(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::EnsureNetworkTopologyRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn delete_network_topology(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::DeleteNetworkTopologyRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn get_network_health(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::NetworkHealthRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::NetworkHealthResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn attach_vm_nic(
            &self,
            req: Request<chv_nwd_api::chv_nwd_api::AttachVmNicRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::AttachVmNicResponse>, Status> {
            if self.fail_attach.load(std::sync::atomic::Ordering::SeqCst) {
                return Ok(Response::new(
                    chv_nwd_api::chv_nwd_api::AttachVmNicResponse {
                        result: Some(chv_nwd_api::chv_nwd_api::Result {
                            status: "error".to_string(),
                            error_code: "attach_failed".to_string(),
                            human_summary: "simulated NIC attach failure".to_string(),
                        }),
                        namespace_handle: String::new(),
                        tap_handle: String::new(),
                    },
                ));
            }
            let network_id = req
                .into_inner()
                .nic
                .map(|nic| nic.network_id)
                .unwrap_or_default();
            Ok(Response::new(
                chv_nwd_api::chv_nwd_api::AttachVmNicResponse {
                    result: Some(chv_nwd_api::chv_nwd_api::Result {
                        status: "ok".to_string(),
                        error_code: "".to_string(),
                        human_summary: "".to_string(),
                    }),
                    namespace_handle: format!("ns-{network_id}"),
                    tap_handle: format!("tap-{network_id}"),
                },
            ))
        }

        async fn detach_vm_nic(
            &self,
            req: Request<chv_nwd_api::chv_nwd_api::DetachVmNicRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            let nic_id = req.into_inner().nic_id;
            self.tracker.detached_nics.lock().unwrap().push(nic_id);
            Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }

        async fn set_firewall_policy(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::SetFirewallPolicyRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn set_nat_policy(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::SetNatPolicyRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn ensure_dhcp_scope(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::EnsureDhcpScopeRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn ensure_dns_scope(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::EnsureDnsScopeRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn expose_service(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::ExposeServiceRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn withdraw_service_exposure(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::WithdrawServiceExposureRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn update_overlay(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::UpdateOverlayRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::UpdateOverlayResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn update_security_policy(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::SecurityPolicy>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::UpdateSecurityPolicyResponse>, Status>
        {
            Err(Status::unimplemented(""))
        }

        async fn update_rate_limit(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::RateLimitPolicy>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::UpdateRateLimitResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn get_overlay_status(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::GetOverlayStatusRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::OverlayStatus>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn get_fabric_identity(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::GetFabricIdentityRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::FabricIdentityResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn send_gratuitous_arp(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::SendGratuitousArpRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::SendGratuitousArpResponse>, Status> {
            Err(Status::unimplemented(""))
        }
    }

    #[tokio::test]
    async fn delete_vm_cleans_up_storage_and_network_resources() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("cleanup-stord.sock");
        let nwd_socket = dir.path().join("cleanup-nwd.sock");
        let tracker = CleanupTracker::default();

        {
            let tracker = tracker.clone();
            let uds = tokio::net::UnixListener::bind(&stord_socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                            MockCleanupStord { tracker },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        {
            let tracker = tracker.clone();
            let uds = tokio::net::UnixListener::bind(&nwd_socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                            MockCleanupNwd {
                                tracker,
                                fail_attach: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                            },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        // No startup race: the Unix listener is bound (listen() done)
        // before the server task is spawned, so connect() succeeds via
        // the kernel backlog even before the task accepts.

        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        cache.observe_generation("vm", "vm-1", "1");
        cache.observe_vm_attachment(
            "vm-1",
            &["vol-1".to_string()],
            &[VmNicAttachment {
                nic_id: "vm-1-net-1".to_string(),
                network_id: "net-1".to_string(),
                mac_address: String::new(),
            }],
        );
        cache
            .volume_handles
            .insert("vol-1".to_string(), "handle-1".to_string());

        let runtime = VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default()));
        let config = VmConfig {
            vm_id: "vm-1".to_string(),
            cpus: 1,
            memory_bytes: 1024,
            kernel_path: std::path::PathBuf::from("/dev/null"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: dir.path().join("vms/vm-1/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
        };
        runtime
            .create_vm("vm-1", "1", &config, Some("op-1"))
            .await
            .unwrap();

        let server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            runtime,
            stord_socket,
            nwd_socket,
            None,
            dir.path().to_path_buf(),
        );

        let req = proto::DeleteVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            force: false,
        };
        let resp = proto::lifecycle_service_server::LifecycleService::delete_vm(
            &server,
            Request::new(req),
        )
        .await;
        assert!(resp.is_ok());

        assert_eq!(
            tracker.detached_volumes.lock().unwrap().as_slice(),
            ["vol-1"]
        );
        assert_eq!(tracker.closed_volumes.lock().unwrap().as_slice(), ["vol-1"]);
        assert_eq!(
            tracker.detached_nics.lock().unwrap().as_slice(),
            ["vm-1-net-1"]
        );
        assert!(server.vm_runtime.get("vm-1").await.is_none());
        assert!(!server
            .cache
            .lock()
            .await
            .volume_handles
            .contains_key("vol-1"));
    }

    #[tokio::test]
    async fn delete_vm_removes_cached_desired_state() {
        let server = test_server();
        {
            let mut cache = server.cache.lock().await;
            cache.observe_generation("vm", "vm-1", "1");
            cache.store_fragment(
                "vm",
                "vm-1",
                crate::cache::DesiredStateFragment {
                    id: "vm-1".to_string(),
                    kind: "vm".to_string(),
                    generation: "1".to_string(),
                    spec_json: vec![],
                    policy_json: vec![],
                    updated_at: String::new(),
                    updated_by: String::new(),
                },
            );
        }

        let config = VmConfig {
            vm_id: "vm-1".to_string(),
            cpus: 1,
            memory_bytes: 1024,
            kernel_path: std::path::PathBuf::from("/dev/null"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: std::path::PathBuf::from("/var/lib/chv/agent/vms/vm-1/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
        };
        server
            .vm_runtime
            .create_vm("vm-1", "1", &config, Some("op-1"))
            .await
            .unwrap();

        let req = proto::DeleteVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            force: false,
        };
        let resp = proto::lifecycle_service_server::LifecycleService::delete_vm(
            &server,
            Request::new(req),
        )
        .await;
        assert!(resp.is_ok());

        let cache = server.cache.lock().await;
        assert!(cache.get_generation("vm", "vm-1").is_none());
        assert!(cache.get_fragment("vm", "vm-1").is_none());
        assert!(cache.vm_attachment_state("vm-1").is_none());
    }

    #[tokio::test]
    async fn apply_volume_desired_state_attaches_to_vm() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");

        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        MockStord::default(),
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });

        // No startup race: the Unix listener is bound (listen() done)
        // before the server task is spawned, so connect() succeeds via
        // the kernel backlog even before the task accepts.

        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            socket,
            std::path::PathBuf::from("/run/chv/nwd/api.sock"),
            None,
            dir.path().to_path_buf(),
        );

        let req = proto::ApplyVolumeDesiredStateRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume_id: "vol-1".to_string(),
            fragment: Some(proto::DesiredStateFragment {
                id: "vol-1".to_string(),
                kind: "volume".to_string(),
                generation: "1".to_string(),
                spec_json: r#"{"vm_id":"vm-1","backend_class":"local","locator":"vol-1.img"}"#
                    .as_bytes()
                    .to_vec(),
                policy_json: vec![],
                updated_at: "".to_string(),
                updated_by: "".to_string(),
            }),
        };
        let resp = proto::reconcile_service_server::ReconcileService::apply_volume_desired_state(
            &server,
            Request::new(req),
        )
        .await;
        assert!(resp.is_ok());
        let cache = server.cache.lock().await;
        assert_eq!(
            cache.volume_handles.get("vol-1"),
            Some(&"handle-1".to_string())
        );
    }

    #[tokio::test]
    async fn apply_volume_desired_state_threads_backend_class_to_stord_open() {
        // #379 PR 1 pin (A4/B5 — the parser/default seam): the attach
        // handler's `open_and_attach_volume` threads the spec_json's
        // `backend_class` into the stord open and defaults to "local"
        // when the key is absent. (The handler already parsed the field;
        // this pins that the parsed value actually reaches stord, which
        // no pre-#379 test observed.)
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        let opens = StordOpenLog::default();

        {
            let opens = opens.clone();
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                            MockStord { opens },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            socket,
            std::path::PathBuf::from("/run/chv/nwd/api.sock"),
            None,
            dir.path().to_path_buf(),
        );

        let req = proto::ApplyVolumeDesiredStateRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume_id: "vol-cls-a".to_string(),
            fragment: Some(proto::DesiredStateFragment {
                id: "vol-cls-a".to_string(),
                kind: "volume".to_string(),
                generation: "1".to_string(),
                spec_json: r#"{"vm_id":"vm-1","backend_class":"lvm","locator":"vol-cls-a.img"}"#
                    .as_bytes()
                    .to_vec(),
                policy_json: vec![],
                updated_at: "".to_string(),
                updated_by: "".to_string(),
            }),
        };
        let resp = proto::reconcile_service_server::ReconcileService::apply_volume_desired_state(
            &server,
            Request::new(req),
        )
        .await;
        assert!(resp.is_ok());

        let req = proto::ApplyVolumeDesiredStateRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume_id: "vol-cls-b".to_string(),
            fragment: Some(proto::DesiredStateFragment {
                id: "vol-cls-b".to_string(),
                kind: "volume".to_string(),
                generation: "1".to_string(),
                // No backend_class key: the B5 absent-field default.
                spec_json: r#"{"vm_id":"vm-1"}"#.as_bytes().to_vec(),
                policy_json: vec![],
                updated_at: "".to_string(),
                updated_by: "".to_string(),
            }),
        };
        let resp = proto::reconcile_service_server::ReconcileService::apply_volume_desired_state(
            &server,
            Request::new(req),
        )
        .await;
        assert!(resp.is_ok());

        assert_eq!(
            opens.opens.lock().unwrap().as_slice(),
            [
                (
                    "vol-cls-a".to_string(),
                    "lvm".to_string(),
                    "vol-cls-a.img".to_string(),
                ),
                (
                    "vol-cls-b".to_string(),
                    "local".to_string(),
                    "vol-cls-b".to_string(),
                ),
            ],
            "A4 must thread the spec_json backend_class, defaulting to local when absent"
        );
    }

    #[tokio::test]
    async fn attach_volume_rpc_parses_the_cp_spec_json_shape() {
        // #379 PR 2 contract pair (agent half; the CP half is pinned in
        // chv-controlplane-service — `volume_attach_spec_json` produces
        // exactly `{"backend_class":"lvm"}`, nothing else). This pins
        // that the AttachVolume RPC's consumer (A4's parser behind the
        // A8 dispatch) reads that shape to the same class — and that
        // populating ONLY the class does NOT change the locator
        // behavior: with no `locator` key the parser's default (the
        // bare volume id) applies, the same default the fragment path
        // has always exercised.
        //
        // #1004: the same test now covers a standalone nfs attach, which
        // requires a lease authority, so use the lease-backed harness. Every
        // non-nfs leg below still opens with no lease and no locator options
        // (pinned after the legs).
        let (server, opens, _dir) =
            create_volume_test_server_with_leases(MockLeaseAuthority::granting(3)).await;

        let attach = |volume_id: &str, spec_json: &[u8]| proto::AttachVolumeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume: Some(proto::VolumeMutationSpec {
                volume_id: volume_id.to_string(),
                vm_id: "vm-1".to_string(),
                volume_spec_json: spec_json.to_vec(),
            }),
        };

        // The CP producer's exact bytes for a class-carrying volume.
        let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
            &server,
            Request::new(attach("vol-att-cls", br#"{"backend_class":"lvm"}"#)),
        )
        .await;
        assert!(resp.is_ok(), "attach must succeed: {:?}", resp.err());

        // A spec_json with no class key: the B5 default.
        let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
            &server,
            Request::new(attach("vol-att-bare", br#"{}"#)),
        )
        .await;
        assert!(resp.is_ok(), "attach must succeed: {:?}", resp.err());

        assert_eq!(
            opens.opens.lock().unwrap().as_slice(),
            [
                (
                    "vol-att-cls".to_string(),
                    "lvm".to_string(),
                    // #379 DP5: no `locator` key in the CP payload → the
                    // parser's class-dependent default: an LVM-class open
                    // carries the dm-path locator convention (VG from the
                    // node's stord backend info; default chv-vg here) so
                    // the standard device_allowlist admits it.
                    "/dev/mapper/chv-vg-vol-att-cls".to_string(),
                ),
                (
                    "vol-att-bare".to_string(),
                    "local".to_string(),
                    "vol-att-bare".to_string(),
                ),
            ],
            "A4 must parse the CP-produced spec_json to the same class, shaping the LVM locator default"
        );

        // The CP producer's exact bytes for a NULL-class volume are `{}`
        // (pinned CP-side: `volume_attach_spec_json(None) == b"{}"`) — a
        // parseable empty object whose absent keys take the A4 defaults
        // (local class, bare-id locator), so the attach RPC path now
        // WORKS for class-less volumes. HISTORY (the PR 2 pin this leg
        // replaces): the pre-#379 dispatch sent EMPTY bytes, which fail
        // `serde_json::from_slice` with an EOF error the handler maps to
        // invalid_argument — every NULL-class attach errored. PR 2
        // preserved that byte-exactly and left the fix to PR 3's
        // DP5/locator pass (design §5 DP5, "the carried {}-vs-[]
        // question"); this PR changes the producer to `{}` — a disclosed
        // behavior change (see the CHANGELOG) — so the same RPC now
        // opens with the defaults instead of failing. A local-class open
        // happens for the NULL volume (the third StordOpenLog entry).
        let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
            &server,
            Request::new(attach("vol-att-null", b"{}")),
        )
        .await;
        assert!(
            resp.is_ok(),
            "the CP producer's NULL-class bytes must parse and take the defaults: {:?}",
            resp.err()
        );
        assert_eq!(
            opens.opens.lock().unwrap().as_slice(),
            [
                (
                    "vol-att-cls".to_string(),
                    "lvm".to_string(),
                    "/dev/mapper/chv-vg-vol-att-cls".to_string(),
                ),
                (
                    "vol-att-bare".to_string(),
                    "local".to_string(),
                    "vol-att-bare".to_string(),
                ),
                (
                    "vol-att-null".to_string(),
                    "local".to_string(),
                    "vol-att-null".to_string(),
                ),
            ],
            "the NULL-class empty-object payload must open with the local defaults, not error"
        );

        // #533 (the #513 design's DP2 locator guard): the CP producer's
        // exact bytes for a STANDALONE volume (`volume_kind = 'data'`,
        // NULL class) are `{"locator":"{volume_id}.img"}` — the create
        // carrier's relative locator. The A4 parser must thread it to
        // the stord open so the attach lands on the file the #513
        // create carrier minted, NOT a create-on-open second file at
        // the bare-id default (`vol-att-std`) — the stray the #522
        // delete's DP4 destroy deliberately never chases. Red/green:
        // reverting the producer (or the parser's explicit-locator arm)
        // fails this leg with the bare `vol-att-std` locator.
        let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
            &server,
            Request::new(attach("vol-att-std", br#"{"locator":"vol-att-std.img"}"#)),
        )
        .await;
        assert!(
            resp.is_ok(),
            "the CP producer's standalone bytes must parse and open at the carrier locator: {:?}",
            resp.err()
        );
        assert_eq!(
            opens.opens.lock().unwrap().as_slice(),
            [
                (
                    "vol-att-cls".to_string(),
                    "lvm".to_string(),
                    "/dev/mapper/chv-vg-vol-att-cls".to_string(),
                ),
                (
                    "vol-att-bare".to_string(),
                    "local".to_string(),
                    "vol-att-bare".to_string(),
                ),
                (
                    "vol-att-null".to_string(),
                    "local".to_string(),
                    "vol-att-null".to_string(),
                ),
                (
                    "vol-att-std".to_string(),
                    "local".to_string(),
                    "vol-att-std.img".to_string(),
                ),
            ],
            "a standalone volume's attach must open at the create carrier's `{{volume_id}}.img` locator, never the bare-id default"
        );

        // #1004 scope pin: every non-nfs attach above keeps the historical
        // option-less open. The client always stamps `volume_id`, so "empty"
        // means that key alone — no nfs export identity.
        assert!(
            opens
                .open_options
                .lock()
                .unwrap()
                .iter()
                .all(|options| { options.len() == 1 && options.contains_key("volume_id") }),
            "a non-nfs attach must never gain locator options: {:?}",
            opens.open_options.lock().unwrap()
        );

        // #984: a non-nfs attach that declares its format must forward the
        // declaration to stord, or a declared-qcow2 volume with no artifact
        // is still sparse-created raw there instead of being refused.
        let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
            &server,
            Request::new(attach("vol-att-qcow2", br#"{"image_type":"qcow2"}"#)),
        )
        .await;
        assert!(
            resp.is_ok(),
            "a declared non-nfs attach must open with its declaration: {:?}",
            resp.err()
        );
        {
            let declared_options = opens.open_options.lock().unwrap();
            assert_eq!(
                declared_options
                    .last()
                    .expect("one declared attach open")
                    .get("image_type")
                    .map(String::as_str),
                Some("qcow2"),
                "the generic declaration must reach stord, not be dropped before the open"
            );
        }

        // #1004: the CP attach carrier's exact bytes for a standalone nfs
        // volume. Before the fix the agent parsed the `nfs` block but opened
        // with empty options and the carrier's relative `{volume_id}.img`
        // locator, so stord refused the class-nfs open and the release
        // witness logged a relative path.
        let nfs_spec = br#"{"backend_class":"nfs","locator":"vol-att-nfs.img","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true},"direct":true}"#;
        let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
            &server,
            Request::new(attach("vol-att-nfs", nfs_spec)),
        )
        .await;
        assert!(
            resp.is_ok(),
            "a CP-produced nfs attach spec must open: {:?}",
            resp.err()
        );
        assert_eq!(
            opens.opens.lock().unwrap().last().cloned(),
            Some((
                "vol-att-nfs".to_string(),
                "nfs".to_string(),
                "/mnt/chv-shared/vol-att-nfs.img".to_string(),
            )),
            "an nfs attach must open at the absolute export locator, not the carrier's relative one"
        );
        let options = opens.open_options.lock().unwrap();
        let options = options.last().expect("one nfs attach open");
        assert_eq!(
            options.get("nfs_mount_path").map(String::as_str),
            Some("/mnt/chv-shared")
        );
        assert_eq!(
            options.get("nfs_fsid").map(String::as_str),
            Some("00000000000000ab")
        );
        assert_eq!(options.get("image_type").map(String::as_str), Some("raw"));
        assert_eq!(options.get("migratable").map(String::as_str), Some("true"));
    }

    /// #1004: spec-level nfs attach problems are deterministic refusals, so
    /// the RPC must ack them in-band (`Failed`/`INVALID_ARGUMENT`) for the CP
    /// to terminalise on the first dispatch — never return a tonic status
    /// that the generic dispatch arm retries as `AGENT_REJECTED` before
    /// ending `DISPATCH_FAILED`. The class-`nfs` missing-block case is the
    /// canonical one; the same path covers malformed/partial/relative blocks,
    /// an export block on a non-nfs class, and invalid lease/spec JSON.
    #[tokio::test]
    async fn attach_volume_acks_spec_refusals_as_terminal_failures() {
        let (server, opens, _dir) =
            create_volume_test_server_with_leases(MockLeaseAuthority::granting(3)).await;

        let attach = |volume_id: &str, spec_json: &[u8]| proto::AttachVolumeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume: Some(proto::VolumeMutationSpec {
                volume_id: volume_id.to_string(),
                vm_id: "vm-1".to_string(),
                volume_spec_json: spec_json.to_vec(),
            }),
        };

        for (label, volume_id, spec_json, expected) in [
            (
                "missing block",
                "vol-nfs-none",
                br#"{"backend_class":"nfs"}"# as &[u8],
                "requires the nfs export block",
            ),
            (
                "missing fields",
                "vol-nfs-partial",
                br#"{"backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared"}}"#,
                "invalid nfs export block",
            ),
            (
                "empty mount_path",
                "vol-nfs-empty",
                br#"{"backend_class":"nfs","nfs":{"mount_path":"","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#,
                "must not be empty",
            ),
            (
                "relative mount_path",
                "vol-nfs-rel",
                br#"{"backend_class":"nfs","nfs":{"mount_path":"mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#,
                "must be an absolute path",
            ),
            (
                "export block on a local class",
                "vol-nfs-cross",
                br#"{"backend_class":"local","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#,
                "must not carry the nfs export identity",
            ),
            (
                "invalid spec_json",
                "vol-nfs-json",
                b"not-json",
                "invalid volume spec_json",
            ),
            (
                "non-string lease_purpose",
                "vol-nfs-lease",
                br#"{"backend_class":"nfs","lease_purpose":7}"#,
                "lease_purpose must be a string",
            ),
            (
                "unknown lease_purpose",
                "vol-nfs-lease2",
                br#"{"backend_class":"nfs","lease_purpose":"standby"}"#,
                "unknown disk lease_purpose",
            ),
        ] {
            let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
                &server,
                Request::new(attach(volume_id, spec_json)),
            )
            .await
            .unwrap_or_else(|e| {
                panic!("{label} must be an in-band terminal ack, not a tonic error: {e}")
            });
            let meta = resp
                .into_inner()
                .result
                .unwrap_or_else(|| panic!("{label} ack must carry ResultMeta"));
            assert_eq!(meta.status, "failed", "{label} must be terminal");
            assert_eq!(
                meta.error_code, "INVALID_ARGUMENT",
                "{label} must carry the typed refusal code"
            );
            assert!(
                meta.human_summary.contains(expected),
                "{label} must name the cause ({expected:?}): {}",
                meta.human_summary
            );
        }
        assert!(
            opens.opens.lock().unwrap().is_empty(),
            "a refused attach must be refused before any stord open"
        );
        assert!(
            opens.lease_releases.lock().unwrap().is_empty(),
            "a refused attach must not acquire (or release) a lease"
        );
    }

    /// #1004: when stord refuses an nfs open after the CP grant committed,
    /// the unwind must release the lease with the same absolute locator it
    /// opened with — otherwise the export witness is left behind a refusal
    /// naming a relative path.
    #[tokio::test]
    async fn attach_volume_failed_nfs_open_releases_the_absolute_locator() {
        let authority = MockLeaseAuthority::granting(3);
        let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
        *opens.fail_open.lock().unwrap() = Some("vol-nfs-fail".to_string());

        let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
            &server,
            Request::new(proto::AttachVolumeRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                volume: Some(proto::VolumeMutationSpec {
                    volume_id: "vol-nfs-fail".to_string(),
                    vm_id: "vm-1".to_string(),
                    volume_spec_json: br#"{"backend_class":"nfs","locator":"vol-nfs-fail.img","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#.to_vec(),
                }),
            }),
        )
        .await;
        let error = resp.expect_err("the failed nfs open must surface");
        assert_eq!(
            error.code(),
            tonic::Code::Internal,
            "a stord open failure stays a transport status (retryable dispatch), not an in-band refusal: {error}"
        );

        assert_eq!(
            authority
                .releases
                .lock()
                .unwrap()
                .iter()
                .map(|(volume, _epoch, reason)| (volume.as_str(), reason.as_str()))
                .collect::<Vec<_>>(),
            [("vol-nfs-fail", REASON_VM_DELETE)],
            "the committed grant is released after the failed open"
        );
        let releases = opens.lease_releases.lock().unwrap();
        let release = releases.first().expect("one witness release");
        assert_eq!(
            release
                .backend
                .as_ref()
                .map(|backend| backend.locator.as_str()),
            Some("/mnt/chv-shared/vol-nfs-fail.img"),
            "the witness release must use the absolute locator, not the carrier's relative one"
        );
    }

    /// #711 review: `open_and_attach_volume` must not strand the session it
    /// just opened when the in-band attach fails. A stranded `open` row is
    /// deliberately spared by the detached-session sweep and makes
    /// `destroy_volume` refuse forever, so the handler closes it before
    /// returning the error.
    #[tokio::test]
    async fn attach_volume_closes_the_session_when_attach_fails_in_band() {
        let (server, opens, _dir) = create_volume_test_server().await;
        opens
            .fail_attach
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
            &server,
            Request::new(proto::AttachVolumeRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                volume: Some(proto::VolumeMutationSpec {
                    volume_id: "vol-att-fail".to_string(),
                    vm_id: "vm-1".to_string(),
                    volume_spec_json: br#"{}"#.to_vec(),
                }),
            }),
        )
        .await;
        assert!(resp.is_err(), "the in-band attach error must surface");

        assert_eq!(
            opens.closes.lock().unwrap().as_slice(),
            [("vol-att-fail".to_string(), "handle-1".to_string())],
            "the opened session must be closed after the failed attach"
        );
        assert!(
            !server
                .cache
                .lock()
                .await
                .volume_handles
                .contains_key("vol-att-fail"),
            "a failed attach must not cache the handle"
        );
    }

    /// Shared harness for the #513 create-volume handler tests: an
    /// `AgentServer` whose stord socket is the recording `MockStord`,
    /// with the cache in the TenantReady/Connected state the RPC paths
    /// expect. Returns `(server, opens, dir)` — the tempdir must outlive
    /// the test body (it owns the mock's UDS path).
    async fn create_volume_test_server() -> (AgentServer, StordOpenLog, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        let opens = StordOpenLog::default();

        {
            let opens = opens.clone();
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                            MockStord { opens },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            socket,
            std::path::PathBuf::from("/run/chv/nwd/api.sock"),
            None,
            dir.path().to_path_buf(),
        );
        (server, opens, dir)
    }

    /// #990: the probe forwards the target's class/locator to stord and
    /// writes no cache/generation observation.
    #[tokio::test]
    async fn probe_volume_artifact_forwards_class_and_locator_without_cache_write() {
        let (server, opens, _dir) = create_volume_test_server().await;
        *opens.stat_response.lock().unwrap() = (false, true, 1234);
        let before = server.cache.lock().await.observed_generation.clone();

        let resp = proto::lifecycle_service_server::LifecycleService::probe_volume_artifact(
            &server,
            Request::new(proto::ProbeVolumeArtifactRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                volume_id: "vol-probe".to_string(),
                locator: "vol-probe.img".to_string(),
                backend_class: "local".to_string(),
            }),
        )
        .await
        .expect("the probe must succeed")
        .into_inner();

        assert!(!resp.exists);
        assert!(resp.part_in_flight);
        assert_eq!(resp.size_bytes, 1234);
        assert_eq!(
            opens.stats.lock().unwrap().as_slice(),
            [(
                "vol-probe".to_string(),
                "local".to_string(),
                "vol-probe.img".to_string()
            )],
            "the class and locator must reach stord verbatim"
        );
        assert_eq!(
            server.cache.lock().await.observed_generation,
            before,
            "the read-only probe must not write an observation/generation"
        );
    }

    /// #990: a stord transport failure surfaces as a retryable status, never
    /// as a fabricated `exists=false`.
    #[tokio::test]
    async fn probe_volume_artifact_maps_transport_failure_to_unavailable() {
        let (server, opens, _dir) = create_volume_test_server().await;
        opens
            .stat_transport_error
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let err = proto::lifecycle_service_server::LifecycleService::probe_volume_artifact(
            &server,
            Request::new(proto::ProbeVolumeArtifactRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                volume_id: "vol-probe".to_string(),
                locator: "vol-probe.img".to_string(),
                backend_class: "local".to_string(),
            }),
        )
        .await
        .expect_err("a transport failure must not become an absent observation");

        assert_eq!(err.code(), tonic::Code::Unavailable);
        assert!(
            err.message().contains("simulated stord transport failure"),
            "the retryable status must preserve the transport cause: {}",
            err.message()
        );
    }

    fn snapshot_calls(opens: &StordOpenLog) -> usize {
        opens
            .prepare_snapshot_calls
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    fn clone_calls(opens: &StordOpenLog) -> usize {
        opens
            .prepare_clone_calls
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    fn restore_calls(opens: &StordOpenLog) -> usize {
        opens
            .restore_snapshot_calls
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Build a legacy-copy request, optionally carrying the post-#959 replay
    /// negotiation marker.
    fn copy_request<T>(payload: T, replay_marker: bool) -> Request<T> {
        let mut request = Request::new(payload);
        if replay_marker {
            request.metadata_mut().insert(
                chv_common::LEGACY_COPY_REPLAY_METADATA_KEY,
                "1".parse().expect("static ASCII"),
            );
        }
        request
    }

    /// Wait until the mock stord has entered a blocked copy RPC.
    async fn wait_for_stord_copy_start(opens: &StordOpenLog) {
        let permit =
            tokio::time::timeout(Duration::from_secs(5), opens.copy_gate.started.acquire())
                .await
                .expect("the copy handler must reach stord")
                .expect("the copy-start semaphore is never closed");
        permit.forget();
    }

    fn snapshot_request() -> proto::SnapshotVolumeRequest {
        proto::SnapshotVolumeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume_id: "vol-replay".to_string(),
            snapshot_name: "snap-replay".to_string(),
        }
    }

    /// #959: a re-dispatch while the legacy snapshot copy is live observes it
    /// (`in_progress`, no second stord call); a marker-carrying replay after
    /// completion returns the cached success; the same replay *without* the
    /// marker keeps the pre-#959 behaviour and copies again.
    #[tokio::test]
    async fn legacy_snapshot_replay_is_fenced_while_running_and_after_success() {
        let (server, opens, _dir) = create_volume_test_server().await;
        opens
            .copy_gate
            .block
            .store(true, std::sync::atomic::Ordering::SeqCst);

        // Old-style first dispatch: no negotiation marker, copy runs normally.
        let first = {
            let server = server.clone();
            tokio::spawn(async move {
                proto::lifecycle_service_server::LifecycleService::snapshot_volume(
                    &server,
                    copy_request(snapshot_request(), false),
                )
                .await
            })
        };
        wait_for_stord_copy_start(&opens).await;
        assert_eq!(snapshot_calls(&opens), 1);

        let replay = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
            &server,
            copy_request(snapshot_request(), true),
        )
        .await
        .expect("a live replay is an ack, not an RPC error")
        .into_inner()
        .result
        .expect("ack result");
        assert_eq!(
            replay.status,
            chv_common::ACK_STATUS_IN_PROGRESS,
            "a live duplicate must be observed, never copied"
        );
        assert_eq!(
            snapshot_calls(&opens),
            1,
            "the replay must not invoke stord again"
        );

        opens.copy_gate.release.add_permits(1);
        let first_ack = first
            .await
            .expect("the first handler joins")
            .expect("the first copy succeeds")
            .into_inner()
            .result
            .expect("ack result");
        assert_eq!(first_ack.status, chv_common::ACK_STATUS_OK);

        // Marker present after completion: the recorded ack is replayed.
        let cached = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
            &server,
            copy_request(snapshot_request(), true),
        )
        .await
        .expect("a completed replay is an ack")
        .into_inner()
        .result
        .expect("ack result");
        assert_eq!(cached, first_ack);
        assert_eq!(snapshot_calls(&opens), 1);

        // Marker absent after completion: pre-#959 behaviour, a fresh copy.
        opens
            .copy_gate
            .block
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let old_style = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
            &server,
            copy_request(snapshot_request(), false),
        )
        .await
        .expect("the old-style dispatch must still copy")
        .into_inner()
        .result
        .expect("ack result");
        assert_eq!(old_style.status, chv_common::ACK_STATUS_OK);
        assert_eq!(
            snapshot_calls(&opens),
            2,
            "without the marker a completed operation keeps the historical \
             re-copy behaviour"
        );
    }

    /// #959: a typed stord refusal is cached, so a marker-carrying replay
    /// returns the same refusal and never retries the copy.
    #[tokio::test]
    async fn legacy_snapshot_replay_of_a_typed_refusal_is_verbatim() {
        let (server, opens, _dir) = create_volume_test_server().await;
        *opens.prepare_snapshot_refusal.lock().unwrap() = Some((
            chv_errors::ErrorCode::SNAPSHOT_IN_USE.to_string(),
            "source is attached".to_string(),
        ));

        let first = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
            &server,
            copy_request(snapshot_request(), true),
        )
        .await
        .expect("the refusal is an ack")
        .into_inner()
        .result
        .expect("ack result");
        assert_eq!(first.status, chv_common::ACK_STATUS_FAILED);
        assert_eq!(first.error_code, chv_errors::ErrorCode::SNAPSHOT_IN_USE);

        let replay = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
            &server,
            copy_request(snapshot_request(), true),
        )
        .await
        .expect("the cached refusal is an ack")
        .into_inner()
        .result
        .expect("ack result");
        assert_eq!(replay, first);
        assert_eq!(
            snapshot_calls(&opens),
            1,
            "a terminal refusal must replay instead of retrying stord"
        );
    }

    /// #959: with the replay marker a live restore is observed as
    /// `in_progress` and a completed restore replays its cached ack.
    #[tokio::test]
    async fn legacy_restore_with_marker_is_fenced_while_running_and_after_success() {
        let (server, opens, _dir) = create_volume_test_server().await;
        opens
            .copy_gate
            .block
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let request = || proto::RestoreVolumeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume_id: "vol-restore-replay".to_string(),
            snapshot_name: "snap-restore-replay".to_string(),
        };
        // The first dispatch must also carry the marker: only a marker-carrying
        // dispatch engages the restore fence (old CPs keep pre-#959 behaviour).
        let first = {
            let server = server.clone();
            tokio::spawn(async move {
                proto::lifecycle_service_server::LifecycleService::restore_volume(
                    &server,
                    copy_request(request(), true),
                )
                .await
            })
        };
        wait_for_stord_copy_start(&opens).await;
        assert_eq!(restore_calls(&opens), 1);

        let replay = proto::lifecycle_service_server::LifecycleService::restore_volume(
            &server,
            copy_request(request(), true),
        )
        .await
        .expect("a live replay is an ack")
        .into_inner()
        .result
        .expect("ack result");
        assert_eq!(replay.status, chv_common::ACK_STATUS_IN_PROGRESS);
        assert_eq!(restore_calls(&opens), 1);

        opens.copy_gate.release.add_permits(1);
        let first_ack = first
            .await
            .expect("the first handler joins")
            .expect("the first restore succeeds")
            .into_inner()
            .result
            .expect("ack result");
        assert_eq!(first_ack.status, chv_common::ACK_STATUS_OK);

        let cached = proto::lifecycle_service_server::LifecycleService::restore_volume(
            &server,
            copy_request(request(), true),
        )
        .await
        .expect("a completed replay is an ack")
        .into_inner()
        .result
        .expect("ack result");
        assert_eq!(cached, first_ack);
        assert_eq!(restore_calls(&opens), 1);
    }

    /// #959 PR 2: without the marker a duplicate restore keeps the exact
    /// pre-#959 behaviour — it starts the copy again rather than returning
    /// `in_progress`, because an old CP would terminalise that ack while the
    /// original copy is still live.
    #[tokio::test]
    async fn legacy_restore_without_marker_keeps_pre_959_recopy() {
        let (server, opens, _dir) = create_volume_test_server().await;
        let request = || proto::RestoreVolumeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume_id: "vol-restore-old-cp".to_string(),
            snapshot_name: "snap-restore-old-cp".to_string(),
        };

        let first = proto::lifecycle_service_server::LifecycleService::restore_volume(
            &server,
            copy_request(request(), false),
        )
        .await
        .expect("the first old-style restore succeeds")
        .into_inner()
        .result
        .expect("ack result");
        assert_eq!(first.status, chv_common::ACK_STATUS_OK);
        assert_eq!(restore_calls(&opens), 1);

        let second = proto::lifecycle_service_server::LifecycleService::restore_volume(
            &server,
            copy_request(request(), false),
        )
        .await
        .expect("the duplicate old-style restore succeeds")
        .into_inner()
        .result
        .expect("ack result");
        assert_eq!(
            second.status,
            chv_common::ACK_STATUS_OK,
            "an old CP must never see a non-ok restore ack"
        );
        assert_eq!(
            restore_calls(&opens),
            2,
            "without the marker the duplicate still runs the copy, as before"
        );
        assert_eq!(
            server.legacy_copy_replay.live_len(),
            0,
            "the old-style restore must not touch the fence"
        );
        assert_eq!(server.legacy_copy_replay.completed_len(), 0);
    }

    /// #959 PR 2: without the marker a second restore arriving while the first
    /// copy is still live also starts its own copy. An old CP sees only `ok`
    /// acks and the fence is never engaged.
    #[tokio::test]
    async fn legacy_restore_without_marker_does_not_suppress_a_live_duplicate() {
        let (server, opens, _dir) = create_volume_test_server().await;
        opens
            .copy_gate
            .block
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let request = || proto::RestoreVolumeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume_id: "vol-restore-old-cp-live".to_string(),
            snapshot_name: "snap-restore-old-cp-live".to_string(),
        };

        let first = {
            let server = server.clone();
            tokio::spawn(async move {
                proto::lifecycle_service_server::LifecycleService::restore_volume(
                    &server,
                    copy_request(request(), false),
                )
                .await
            })
        };
        wait_for_stord_copy_start(&opens).await;
        assert_eq!(restore_calls(&opens), 1);

        // The duplicate arrives while the first stord call is still blocked.
        let second = {
            let server = server.clone();
            tokio::spawn(async move {
                proto::lifecycle_service_server::LifecycleService::restore_volume(
                    &server,
                    copy_request(request(), false),
                )
                .await
            })
        };
        wait_for_stord_copy_start(&opens).await;
        assert_eq!(
            restore_calls(&opens),
            2,
            "without the marker a live duplicate must start its own copy"
        );

        opens.copy_gate.release.add_permits(2);
        let first_ack = first
            .await
            .expect("the first handler joins")
            .expect("the first restore succeeds")
            .into_inner()
            .result
            .expect("ack result");
        let second_ack = second
            .await
            .expect("the duplicate handler joins")
            .expect("the duplicate restore succeeds")
            .into_inner()
            .result
            .expect("ack result");
        assert_eq!(first_ack.status, chv_common::ACK_STATUS_OK);
        assert_eq!(second_ack.status, chv_common::ACK_STATUS_OK);
        assert_ne!(
            second_ack.status,
            chv_common::ACK_STATUS_IN_PROGRESS,
            "an old CP must never see an in_progress restore ack"
        );
        assert_eq!(restore_calls(&opens), 2);
        assert_eq!(
            server.legacy_copy_replay.live_len(),
            0,
            "the old-style live duplicate must not touch the fence"
        );
        assert_eq!(server.legacy_copy_replay.completed_len(), 0);
    }
    /// `in_progress` and never starts a second copy (reversed pair shown here;
    /// the registry tests cover `A→B` vs `B→C`/`C→B`).
    #[tokio::test]
    async fn legacy_clone_conflict_on_a_shared_endpoint_is_in_progress() {
        let (server, opens, _dir) = create_volume_test_server().await;
        opens
            .copy_gate
            .block
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let request = |operation_id: &str, source: &str, target: &str| {
            let mut meta = test_meta("1");
            meta.operation_id = operation_id.to_string();
            proto::CloneVolumeRequest {
                meta: Some(meta),
                node_id: "node-1".to_string(),
                source_volume_id: source.to_string(),
                target_volume_id: target.to_string(),
            }
        };

        let first = {
            let server = server.clone();
            tokio::spawn(async move {
                proto::lifecycle_service_server::LifecycleService::clone_volume(
                    &server,
                    copy_request(request("op-clone-a", "vol-a", "vol-b"), false),
                )
                .await
            })
        };
        wait_for_stord_copy_start(&opens).await;
        assert_eq!(clone_calls(&opens), 1);

        // Reversed pair, different operation: same resource, no second copy.
        let conflict = proto::lifecycle_service_server::LifecycleService::clone_volume(
            &server,
            copy_request(request("op-clone-b", "vol-b", "vol-a"), true),
        )
        .await
        .expect("a resource conflict is an ack")
        .into_inner()
        .result
        .expect("ack result");
        assert_eq!(conflict.status, chv_common::ACK_STATUS_IN_PROGRESS);
        assert_eq!(clone_calls(&opens), 1);

        opens.copy_gate.release.add_permits(1);
        let first_ack = first
            .await
            .expect("the first handler joins")
            .expect("the first clone succeeds")
            .into_inner()
            .result
            .expect("ack result");
        assert_eq!(first_ack.status, chv_common::ACK_STATUS_OK);

        // Once the pair is released the other operation may copy.
        opens
            .copy_gate
            .block
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let second = proto::lifecycle_service_server::LifecycleService::clone_volume(
            &server,
            copy_request(request("op-clone-b", "vol-b", "vol-a"), true),
        )
        .await
        .expect("the released pair accepts the other operation")
        .into_inner()
        .result
        .expect("ack result");
        assert_eq!(second.status, chv_common::ACK_STATUS_OK);
        assert_eq!(clone_calls(&opens), 2);
    }

    /// #959: cancellation/timeout drops the handler future, which drops the
    /// guard, releases the operation and resource, and lets a later attempt
    /// start.
    #[tokio::test]
    async fn dropping_a_legacy_copy_handler_releases_the_fence() {
        let (server, opens, _dir) = create_volume_test_server().await;
        opens
            .copy_gate
            .block
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let handler = {
            let server = server.clone();
            tokio::spawn(async move {
                proto::lifecycle_service_server::LifecycleService::snapshot_volume(
                    &server,
                    copy_request(snapshot_request(), false),
                )
                .await
            })
        };
        wait_for_stord_copy_start(&opens).await;
        assert_eq!(server.legacy_copy_replay.live_len(), 1);

        handler.abort();
        let _ = handler.await;
        assert_eq!(
            server.legacy_copy_replay.live_len(),
            0,
            "dropping the handler future must release the live entry"
        );

        opens
            .copy_gate
            .block
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let retry = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
            &server,
            copy_request(snapshot_request(), false),
        )
        .await
        .expect("the released operation must be startable again")
        .into_inner()
        .result
        .expect("ack result");
        assert_eq!(retry.status, chv_common::ACK_STATUS_OK);
        assert_eq!(snapshot_calls(&opens), 2);
    }

    /// #959: Core-managed handlers journal and never touch the legacy fence.
    #[tokio::test]
    async fn core_managed_copies_bypass_the_legacy_replay_fence() {
        let (server, authority, _dir, join) = shim_server().await;
        let snapshot = proto::SnapshotVolumeRequest {
            meta: Some(lifecycle_meta("op-fence-core-snapshot", "3")),
            node_id: "node-1".to_string(),
            volume_id: "vol-fence-core".to_string(),
            snapshot_name: "snap-fence-core".to_string(),
        };
        let clone = proto::CloneVolumeRequest {
            meta: Some(lifecycle_meta("op-fence-core-clone", "4")),
            node_id: "node-1".to_string(),
            source_volume_id: "vol-fence-core-src".to_string(),
            target_volume_id: "vol-fence-core-dst".to_string(),
        };

        for _ in 0..2 {
            proto::lifecycle_service_server::LifecycleService::snapshot_volume(
                &server,
                Request::new(snapshot.clone()),
            )
            .await
            .expect("core-managed snapshot is accepted");
            proto::lifecycle_service_server::LifecycleService::clone_volume(
                &server,
                Request::new(clone.clone()),
            )
            .await
            .expect("core-managed clone is accepted");
        }

        assert_eq!(server.legacy_copy_replay.live_len(), 0);
        assert_eq!(server.legacy_copy_replay.completed_len(), 0);

        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    /// #978: the legacy snapshot/clone handlers must not ack `ok` when stord
    /// refused the copy in-band. The mock answers RPC-OK with a typed refusal
    /// (as stord does), so this pins the handler's refusal→`ResultMeta`
    /// mapping end to end: a non-ok status and the contract error code, not a
    /// hardcoded success.
    #[tokio::test]
    async fn legacy_snapshot_and_clone_acks_report_stord_refusal() {
        let (server, opens, _dir) = create_volume_test_server().await;

        *opens.prepare_snapshot_refusal.lock().unwrap() = Some((
            chv_errors::ErrorCode::SNAPSHOT_UNSUPPORTED_BACKEND.to_string(),
            "qcow2 source is not supported".to_string(),
        ));
        let snapshot = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
            &server,
            Request::new(proto::SnapshotVolumeRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                volume_id: "vol-snap-refused".to_string(),
                snapshot_name: "snap-refused".to_string(),
            }),
        )
        .await
        .expect("an in-band refusal is an ack, not a gRPC transport error")
        .into_inner()
        .result
        .expect("ack must carry result meta");
        assert_eq!(
            snapshot.status,
            chv_common::ACK_STATUS_FAILED,
            "a refused snapshot must never be acked ok"
        );
        assert_eq!(
            snapshot.error_code,
            chv_errors::ErrorCode::SNAPSHOT_UNSUPPORTED_BACKEND
        );
        assert!(
            snapshot.human_summary.contains("snapshot"),
            "the summary must name the failure: {}",
            snapshot.human_summary
        );

        *opens.prepare_clone_refusal.lock().unwrap() = Some((
            chv_errors::ErrorCode::CLONE_CAPACITY.to_string(),
            "destination is full".to_string(),
        ));
        let clone = proto::lifecycle_service_server::LifecycleService::clone_volume(
            &server,
            Request::new(proto::CloneVolumeRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                source_volume_id: "vol-clone-src".to_string(),
                target_volume_id: "vol-clone-refused".to_string(),
            }),
        )
        .await
        .expect("an in-band refusal is an ack, not a gRPC transport error")
        .into_inner()
        .result
        .expect("ack must carry result meta");
        assert_eq!(
            clone.status,
            chv_common::ACK_STATUS_FAILED,
            "a refused clone must never be acked ok"
        );
        assert_eq!(clone.error_code, chv_errors::ErrorCode::CLONE_CAPACITY);
        assert!(
            clone.human_summary.contains("clone"),
            "the summary must name the failure: {}",
            clone.human_summary
        );
    }

    /// #980: the legacy restore/delete handlers must not ack `ok` when stord
    /// refused in-band (same defect class #978 fixed for snapshot/clone). The
    /// mock answers RPC-OK with a typed refusal, so this pins the handler's
    /// refusal→`ResultMeta` mapping end to end.
    #[tokio::test]
    async fn legacy_restore_and_delete_acks_report_stord_refusal() {
        let (server, opens, _dir) = create_volume_test_server().await;

        *opens.restore_snapshot_refusal.lock().unwrap() = Some((
            chv_errors::ErrorCode::RESOURCE_EXHAUSTED.to_string(),
            "snapshot rollback ran out of space".to_string(),
        ));
        let restore = proto::lifecycle_service_server::LifecycleService::restore_volume(
            &server,
            Request::new(proto::RestoreVolumeRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                volume_id: "vol-restore-refused".to_string(),
                snapshot_name: "snap-restore-refused".to_string(),
            }),
        )
        .await
        .expect("an in-band refusal is an ack, not a gRPC transport error")
        .into_inner()
        .result
        .expect("ack must carry result meta");
        assert_eq!(
            restore.status,
            chv_common::ACK_STATUS_FAILED,
            "a refused restore must never be acked ok"
        );
        assert_eq!(
            restore.error_code,
            chv_errors::ErrorCode::RESOURCE_EXHAUSTED
        );
        assert!(
            restore.human_summary.contains("restore_snapshot"),
            "the summary must name the failure: {}",
            restore.human_summary
        );

        let delete_refusal = chv_errors::ChvError::NotFound {
            resource: "session".to_string(),
            id: "vol-delete-refused".to_string(),
        };
        *opens.delete_snapshot_refusal.lock().unwrap() = Some((
            chv_errors::ErrorCode::NOT_FOUND.to_string(),
            delete_refusal.to_string(),
        ));
        let delete = proto::lifecycle_service_server::LifecycleService::delete_volume_snapshot(
            &server,
            Request::new(proto::DeleteVolumeSnapshotRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                volume_id: "vol-delete-refused".to_string(),
                snapshot_name: "snap-delete-refused".to_string(),
                expected_generation: 1,
                backend_class: "local".to_string(),
                volume_spec_json: Vec::new(),
                owner_id: "u-operator".to_string(),
                volume_kind: "data".to_string(),
            }),
        )
        .await
        .expect("an in-band refusal is an ack, not a gRPC transport error")
        .into_inner()
        .result
        .expect("ack must carry result meta");
        assert_eq!(
            delete.status,
            chv_common::ACK_STATUS_FAILED,
            "a refused delete must never be acked ok"
        );
        assert_eq!(delete.error_code, chv_errors::ErrorCode::NOT_FOUND);
        assert_eq!(
            delete.human_summary,
            delete_refusal.to_string(),
            "the ack must carry exactly the missing-session identity, not the volume"
        );
    }

    /// #978: only a typed refusal becomes an in-band ack. A transport/RPC
    /// failure has no trustworthy typed refusal to report, so the handler
    /// keeps today's gRPC status for the control plane to retry.
    #[test]
    fn typed_refusal_meta_keeps_transport_failures_as_statuses() {
        let refusal = ChvError::SnapshotUnsupportedBackend {
            volume_id: "vol-a".to_string(),
            backend: "stord".to_string(),
            reason: "qcow2 source is not supported".to_string(),
        };
        let meta = typed_refusal_meta("op-1", "7".to_string(), &refusal)
            .expect("a typed refusal is an in-band ack");
        assert_eq!(meta.status, chv_common::ACK_STATUS_FAILED);
        assert_eq!(
            meta.error_code,
            chv_errors::ErrorCode::SNAPSHOT_UNSUPPORTED_BACKEND
        );
        assert_eq!(meta.operation_id, "op-1");
        assert_eq!(meta.node_observed_generation, "7");

        let transport = ChvError::BackendUnavailable {
            backend: "stord".to_string(),
            reason: "transport error".to_string(),
        };
        assert!(
            typed_refusal_meta("op-1", "7".to_string(), &transport).is_none(),
            "a transport failure must stay a gRPC status"
        );

        // #981: an unmapped stord code is mapped to a typed InvalidArgument
        // (fail closed toward terminal). This must become an in-band Failed
        // ack carrying the raw code, so the CP writes a terminal row instead
        // of re-dispatching forever.
        let unmapped = ChvError::InvalidArgument {
            field: "stord prepare_clone".to_string(),
            reason: "unmapped stord code NEW_CODE: backend said no".to_string(),
        };
        let meta = typed_refusal_meta("op-1", "7".to_string(), &unmapped)
            .expect("an unmapped-code refusal is an in-band ack");
        assert_eq!(meta.status, chv_common::ACK_STATUS_FAILED);
        assert_eq!(meta.error_code, chv_errors::ErrorCode::INVALID_ARGUMENT);
        assert!(
            meta.human_summary.contains("NEW_CODE"),
            "the in-band ack must carry the raw stord code: {}",
            meta.human_summary
        );
    }

    /// E07.3: test CP authority for the agent-level lease wiring. The real
    /// authority is the lazy mTLS client; these tests pin the agent's
    /// acquire-before-open / release-after-close behavior, so the mock only
    /// needs to return a committed lease or a contract refusal.
    #[derive(Default)]
    struct MockLeaseAuthority {
        next_epoch: std::sync::atomic::AtomicU64,
        acquire_error: std::sync::Mutex<Option<chv_errors::ChvError>>,
        release_error: std::sync::Mutex<Option<chv_errors::ChvError>>,
        releases: std::sync::Mutex<Vec<(String, u64, String)>>,
        acquires: std::sync::atomic::AtomicUsize,
        /// Row returned by `get` (consumed once), used by the explicit
        /// start/reboot authority verification.
        get_result: std::sync::Mutex<Option<Option<proto::VolumeLease>>>,
        /// Fail-closed CP error surfaced by `get`.
        get_error: std::sync::Mutex<Option<chv_errors::ChvError>>,
        /// E09: `(volume_id, purpose)` for every acquire, so a test can pin
        /// that a prepared disk acquired the `handoff_prepare` ticket rather
        /// than a write lease.
        requests: std::sync::Mutex<Vec<(String, i32)>>,
    }

    impl MockLeaseAuthority {
        fn granting(epoch: u64) -> Arc<Self> {
            let authority = Arc::new(Self::default());
            authority
                .next_epoch
                .store(epoch, std::sync::atomic::Ordering::SeqCst);
            authority
        }
    }

    #[async_trait::async_trait]
    impl crate::volume_lease_client::VolumeLeaseAuthority for MockLeaseAuthority {
        async fn acquire(
            &self,
            node_id: &str,
            volume_id: &str,
            operation_id: &str,
            purpose: proto::VolumeLeasePurpose,
        ) -> Result<proto::VolumeLease, chv_errors::ChvError> {
            self.acquires
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.requests
                .lock()
                .unwrap()
                .push((volume_id.to_string(), purpose as i32));
            if let Some(error) = self.acquire_error.lock().unwrap().take() {
                return Err(error);
            }
            if purpose == proto::VolumeLeasePurpose::HandoffPrepare {
                // E09: the CP hands a destination a non-writable ticket at
                // E+1 owned by the still-live source. The destination's open
                // must not present it as a write grant.
                let handoff_epoch = self.next_epoch.load(std::sync::atomic::Ordering::SeqCst);
                return Ok(proto::VolumeLease {
                    volume_id: volume_id.to_string(),
                    owner_node_id: "node-source".to_string(),
                    epoch: handoff_epoch.saturating_sub(1),
                    state: proto::VolumeLeaseState::HandoffPrepared as i32,
                    operation_id: operation_id.to_string(),
                    purpose: proto::VolumeLeasePurpose::HandoffPrepare as i32,
                    acquired_unix_ms: 1,
                    renewed_unix_ms: 1,
                    expires_unix_ms: 1_700_000_030_000,
                    handoff_destination_node_id: Some(node_id.to_string()),
                    handoff_epoch: Some(handoff_epoch),
                    violation_reason: None,
                });
            }
            Ok(proto::VolumeLease {
                volume_id: volume_id.to_string(),
                owner_node_id: node_id.to_string(),
                epoch: self.next_epoch.load(std::sync::atomic::Ordering::SeqCst),
                state: proto::VolumeLeaseState::Held as i32,
                operation_id: operation_id.to_string(),
                purpose: proto::VolumeLeasePurpose::Write as i32,
                acquired_unix_ms: 1,
                renewed_unix_ms: 1,
                expires_unix_ms: 1_700_000_030_000,
                handoff_destination_node_id: None,
                handoff_epoch: None,
                violation_reason: None,
            })
        }

        async fn renew(
            &self,
            node_id: &str,
            volume_id: &str,
            epoch: u64,
        ) -> Result<proto::VolumeLease, chv_errors::ChvError> {
            Ok(proto::VolumeLease {
                volume_id: volume_id.to_string(),
                owner_node_id: node_id.to_string(),
                epoch,
                state: proto::VolumeLeaseState::Held as i32,
                operation_id: "op".to_string(),
                purpose: proto::VolumeLeasePurpose::Write as i32,
                acquired_unix_ms: 1,
                renewed_unix_ms: 1,
                expires_unix_ms: 1_700_000_030_000,
                handoff_destination_node_id: None,
                handoff_epoch: None,
                violation_reason: None,
            })
        }

        async fn release(
            &self,
            _node_id: &str,
            volume_id: &str,
            epoch: u64,
            reason: &str,
        ) -> Result<(), chv_errors::ChvError> {
            self.releases
                .lock()
                .unwrap()
                .push((volume_id.to_string(), epoch, reason.to_string()));
            match self.release_error.lock().unwrap().take() {
                Some(error) => Err(error),
                None => Ok(()),
            }
        }

        async fn get(
            &self,
            _volume_id: &str,
        ) -> Result<Option<proto::VolumeLease>, chv_errors::ChvError> {
            if let Some(error) = self.get_error.lock().unwrap().take() {
                return Err(error);
            }
            Ok(self.get_result.lock().unwrap().take().flatten())
        }

        async fn report_volume_lease_violation(
            &self,
            _node_id: &str,
            _volume_id: &str,
            _epoch: u64,
            _kind: &str,
            _reason: &str,
        ) -> Result<bool, chv_errors::ChvError> {
            Ok(true)
        }
    }

    /// Like [`create_volume_test_server`], plus a class-`nfs` lease manager
    /// backed by the mock CP authority and the same recording stord. Returns
    /// the authority so a test can seed a refusal and inspect releases.
    async fn create_volume_test_server_with_leases(
        authority: Arc<MockLeaseAuthority>,
    ) -> (AgentServer, StordOpenLog, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        let opens = StordOpenLog::default();

        {
            let opens = opens.clone();
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                            MockStord { opens },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let cache = Arc::new(tokio::sync::Mutex::new(cache));
        let manager = crate::volume_lease_client::VolumeLeaseManager::new(
            authority,
            Arc::new(crate::volume_lease_client::StordLeaseWitness::new(
                socket.clone(),
            )),
            "node-1",
            cache.clone(),
            None,
        );
        let server = AgentServer::new(
            cache,
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            socket,
            std::path::PathBuf::from("/run/chv/nwd/api.sock"),
            None,
            dir.path().to_path_buf(),
        )
        .with_volume_leases(manager);
        (server, opens, dir)
    }

    fn create_volume_request(volume_id: &str, spec_json: &[u8]) -> proto::CreateVolumeRequest {
        proto::CreateVolumeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume: Some(proto::VolumeMutationSpec {
                volume_id: volume_id.to_string(),
                vm_id: String::new(),
                volume_spec_json: spec_json.to_vec(),
            }),
        }
    }

    #[tokio::test]
    async fn create_volume_opens_with_size_class_and_dp5_locator() {
        // #513 PR 1 pin (DP2/DP5 — the load-bearing open-with-size): the
        // create handler opens the volume WITH the requested capacity in
        // the options map (NOT the attach path's option-less open — a
        // sizeless open cannot provision: the local backend's
        // create-on-open only fires on a sized open, and an absent LVM
        // LV without a size is refused), threads the spec_json's
        // `backend_class` (absent → local, the #510 B5 seam), and shapes
        // the DP5 locator per class: LVM carries the
        // /dev/mapper/{vg}-{vid} dm-path token; local keeps the legacy
        // CreateVm branch's `{volume_id}.img` default. The CP producer's
        // exact bytes (pinned CP-side by `volume_create_spec_json`) are
        // fed verbatim — the agent half of the contract pair.
        let (server, opens, _dir) = create_volume_test_server().await;

        // The CP producer's exact bytes for a class-carrying volume.
        let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(create_volume_request(
                "vol-cr-lvm",
                br#"{"backend_class":"lvm","size_bytes":1073741824}"#,
            )),
        )
        .await;
        assert!(resp.is_ok(), "create must succeed: {:?}", resp.err());

        // The CP producer's exact bytes for a NULL-class volume: the
        // size-only payload (no backend_class key, no materialized
        // "local" — the agent's B5 default resolves it).
        let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(create_volume_request(
                "vol-cr-bare",
                br#"{"size_bytes":536870912}"#,
            )),
        )
        .await;
        assert!(resp.is_ok(), "create must succeed: {:?}", resp.err());

        assert_eq!(
            opens.opens.lock().unwrap().as_slice(),
            [
                (
                    "vol-cr-lvm".to_string(),
                    "lvm".to_string(),
                    "/dev/mapper/chv-vg-vol-cr-lvm".to_string(),
                ),
                (
                    "vol-cr-bare".to_string(),
                    "local".to_string(),
                    "vol-cr-bare.img".to_string(),
                ),
            ],
            "the create open threads the class and shapes the DP5 locator"
        );
        let options = opens.open_options.lock().unwrap().clone();
        assert_eq!(
            options.len(),
            2,
            "every create open carries an options map: {options:?}"
        );
        assert_eq!(
            options[0].get("size_bytes").map(String::as_str),
            Some("1073741824"),
            "the LVM-class create open carries the requested capacity"
        );
        assert_eq!(
            options[1].get("size_bytes").map(String::as_str),
            Some("536870912"),
            "the NULL-class create open carries the requested capacity — the option the attach path's open never sends"
        );

        // A standalone create closes its provisioning session and never
        // caches the handle it just closed (B4): storing it would make a
        // later close/destroy target a dead session.
        let cache = server.cache.lock().await;
        assert!(!cache.volume_handles.contains_key("vol-cr-lvm"));
        assert!(!cache.volume_handles.contains_key("vol-cr-bare"));
        drop(cache);
        assert_eq!(
            opens.closes.lock().unwrap().as_slice(),
            [
                ("vol-cr-lvm".to_string(), "handle-1".to_string()),
                ("vol-cr-bare".to_string(), "handle-1".to_string()),
            ],
            "every successful create closes the session it opened"
        );
    }

    /// E07 round-4: a failed provisioning-session close keeps the handle and
    /// `live_opens == 1`. Retrying the same create must repair that leftover
    /// session, not open a second one (stord would be idempotent and still
    /// have one session, so the retry's close would decrement 2→1 and release
    /// nothing — the agent would renew the lease forever while reporting
    /// success).
    #[tokio::test]
    async fn retried_create_repairs_the_leftover_provisioning_session_without_a_second_open() {
        let authority = MockLeaseAuthority::granting(3);
        let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
        let spec = br#"{"backend_class":"nfs","size_bytes":1073741824,"nfs":{"fsid":"00000000000000ab","image_type":"raw","migratable":true,"mount_path":"/mnt/chv-shared"}}"#;

        // Attempt 1: the open succeeds, the provisioning close fails. The
        // handler keeps the handle and the lease and returns an error.
        *opens.fail_next_close.lock().unwrap() = Some("CLOSE_FAILED".to_string());
        let err = proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(create_volume_request("vol-retry-nfs", spec)),
        )
        .await
        .expect_err("the first create fails when the provisioning close fails");
        assert!(
            err.message().contains("could not be closed"),
            "attempt 1 keeps the documented close failure: {err}"
        );
        let manager = server.volume_leases.as_ref().expect("lease manager");
        assert!(manager.has_live_open("vol-retry-nfs"));
        assert!(!manager.is_attached_to_any("vol-retry-nfs"));
        assert!(
            server
                .cache
                .lock()
                .await
                .volume_handles
                .contains_key("vol-retry-nfs"),
            "attempt 1 caches the handle it could not close"
        );
        assert_eq!(opens.opens.lock().unwrap().len(), 1);

        // Attempt 2 repairs the leftover: it closes the cached handle and
        // releases the lease without calling open_volume again.
        let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(create_volume_request("vol-retry-nfs", spec)),
        )
        .await;
        assert!(
            resp.is_ok(),
            "the retry must complete the create after repairing the session: {:?}",
            resp.err()
        );

        assert_eq!(
            opens.opens.lock().unwrap().len(),
            1,
            "the retry must never open a second provisioning session"
        );
        assert_eq!(
            opens.closes.lock().unwrap().as_slice(),
            [
                ("vol-retry-nfs".to_string(), "handle-1".to_string()),
                ("vol-retry-nfs".to_string(), "handle-1".to_string()),
            ],
            "attempt 1 failed its close; attempt 2 closes the same cached handle"
        );
        assert_eq!(
            authority.releases.lock().unwrap().as_slice(),
            [(
                "vol-retry-nfs".to_string(),
                3,
                REASON_CREATE_PROVISIONING_REPAIR.to_string()
            )],
            "the repaired close releases the lease exactly once, under the repair reason"
        );
        assert!(
            !manager.has_live_open("vol-retry-nfs"),
            "the stranded live open is gone after the retry"
        );
        assert!(
            !server
                .cache
                .lock()
                .await
                .volume_handles
                .contains_key("vol-retry-nfs"),
            "the repaired handle is evicted"
        );
    }

    /// E07 round-4: an in-band `NOT_FOUND` close is "already gone", matching
    /// the destroy path and reconcile's attachment repair. There is no session
    /// left to close, so the lease is still released and the create succeeds.
    #[tokio::test]
    async fn retried_create_treats_a_not_found_close_as_already_gone() {
        let authority = MockLeaseAuthority::granting(3);
        let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
        let spec = br#"{"backend_class":"nfs","size_bytes":1073741824,"nfs":{"fsid":"00000000000000ab","image_type":"raw","migratable":true,"mount_path":"/mnt/chv-shared"}}"#;

        *opens.fail_next_close.lock().unwrap() = Some("CLOSE_FAILED".to_string());
        proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(create_volume_request("vol-retry-gone", spec)),
        )
        .await
        .expect_err("attempt 1 fails");

        *opens.fail_next_close.lock().unwrap() = Some("NOT_FOUND".to_string());
        let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(create_volume_request("vol-retry-gone", spec)),
        )
        .await;
        assert!(
            resp.is_ok(),
            "a NOT_FOUND close means the session is already gone: {:?}",
            resp.err()
        );
        assert_eq!(opens.opens.lock().unwrap().len(), 1);
        assert_eq!(
            authority.releases.lock().unwrap().len(),
            1,
            "the lease is still released when the session is already gone"
        );
        assert!(!server
            .volume_leases
            .as_ref()
            .expect("lease manager")
            .has_live_open("vol-retry-gone"));
    }

    #[tokio::test]
    async fn create_volume_threads_the_nfs_export_identity_into_locator_options() {
        // E07.2b: the standalone create spec_json is a map, so the same
        // `nfs` object is parsed and validated through the same seam as a
        // DiskSpec, then merged beside `size_bytes`.
        let (server, opens, _dir) =
            create_volume_test_server_with_leases(MockLeaseAuthority::granting(3)).await;

        let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(create_volume_request(
                "vol-cr-nfs",
                br#"{"backend_class":"nfs","size_bytes":1073741824,"nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#,
            )),
        )
        .await;
        assert!(resp.is_ok(), "create must succeed: {:?}", resp.err());

        assert_eq!(
            opens.opens.lock().unwrap().as_slice(),
            [(
                "vol-cr-nfs".to_string(),
                "nfs".to_string(),
                "/mnt/chv-shared/vol-cr-nfs.img".to_string(),
            )]
        );
        let options = opens.open_options.lock().unwrap();
        let options = options.first().expect("one create open");
        assert_eq!(
            options.get("size_bytes").map(String::as_str),
            Some("1073741824")
        );
        assert_eq!(
            options.get("nfs_mount_path").map(String::as_str),
            Some("/mnt/chv-shared")
        );
        assert_eq!(
            options.get("nfs_fsid").map(String::as_str),
            Some("00000000000000ab")
        );
        assert_eq!(options.get("image_type").map(String::as_str), Some("raw"));
        assert_eq!(options.get("migratable").map(String::as_str), Some("true"));
    }

    #[tokio::test]
    async fn create_volume_nfs_with_an_unpersistable_hint_never_reaches_stord() {
        // A committed grant whose hint cannot survive a restart must be
        // rolled back and refused before the stord open, not handed on.
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        let opens = StordOpenLog::default();
        {
            let opens = opens.clone();
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                            MockStord { opens },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }
        let blocker = dir.path().join("blocked");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let cache_path = blocker.join("cache.json");

        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let cache = Arc::new(tokio::sync::Mutex::new(cache));
        let authority = MockLeaseAuthority::granting(3);
        let manager = crate::volume_lease_client::VolumeLeaseManager::new(
            authority.clone(),
            Arc::new(crate::volume_lease_client::StordLeaseWitness::new(
                socket.clone(),
            )),
            "node-1",
            cache.clone(),
            Some(cache_path),
        );
        let server = AgentServer::new(
            cache.clone(),
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            socket,
            std::path::PathBuf::from("/run/chv/nwd/api.sock"),
            None,
            dir.path().to_path_buf(),
        )
        .with_volume_leases(manager);

        let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(create_volume_request(
                "vol-cr-nfs",
                br#"{"backend_class":"nfs","size_bytes":1073741824,"nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#,
            )),
        )
        .await;
        let error = resp.expect_err("an unpersistable hint must refuse the create");
        assert!(
            error.message().contains("NFS_LEASE_HINT_UNPERSISTED:"),
            "{error}"
        );
        assert!(error.message().contains("vol-cr-nfs"), "{error}");
        assert!(
            opens.events.lock().unwrap().is_empty(),
            "no stord open may happen after the hint persistence failure"
        );
        assert_eq!(
            authority
                .releases
                .lock()
                .unwrap()
                .iter()
                .map(|(volume, epoch, reason)| (volume.as_str(), *epoch, reason.as_str()))
                .collect::<Vec<_>>(),
            [("vol-cr-nfs", 3, "lease_hint_persist_failed")],
            "the committed grant is rolled back"
        );
        assert!(cache.lock().await.volume_leases.is_empty());
    }

    #[tokio::test]
    async fn create_volume_refuses_nfs_identity_errors_before_opening() {
        let (server, opens, _dir) = create_volume_test_server().await;

        for spec_json in [
            // nfs without the export identity.
            br#"{"backend_class":"nfs","size_bytes":1073741824}"# as &[u8],
            // non-nfs class carrying the identity must not be silently ignored.
            br#"{"backend_class":"local","size_bytes":1073741824,"nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":false}}"#,
        ] {
            let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
                &server,
                Request::new(create_volume_request("vol-cr-bad", spec_json)),
            )
            .await;
            assert_eq!(
                resp.unwrap_err().code(),
                tonic::Code::InvalidArgument,
                "spec must be refused before any stord open"
            );
        }
        assert!(opens.opens.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn create_volume_requires_a_positive_size_bytes() {
        // #513 PR 1 pin (the DP2 contract's hard edge): a spec_json with
        // no size (or a non-positive one) is rejected with
        // invalid_argument BEFORE any stord open — a sizeless create
        // would mint a volume the attach path can never materialize
        // (journal-only is not viable, design §2.4). The attach RPC's
        // option-less open is exactly what this handler must not do.
        let (server, opens, _dir) = create_volume_test_server().await;

        for (label, spec_json) in [
            ("no size key", b"{}" as &[u8]),
            ("zero size", br#"{"size_bytes":0}"#),
        ] {
            let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
                &server,
                Request::new(create_volume_request("vol-cr-nosize", spec_json)),
            )
            .await;
            let err = resp
                .err()
                .unwrap_or_else(|| panic!("{label} must be rejected"));
            assert_eq!(
                err.code(),
                tonic::Code::InvalidArgument,
                "{label} must be an invalid_argument: {err}"
            );
        }
        assert!(
            opens.opens.lock().unwrap().is_empty(),
            "no stord open may happen for a sizeless create"
        );
    }

    #[tokio::test]
    async fn create_volume_rejects_unsafe_volume_ids() {
        // The volume id becomes a path component of the stord locator
        // (`{volume_id}.img`); a traversal id is rejected at the node
        // boundary (the prepare_vm_resources discipline) before any
        // open. E07.2b also rejects it at the nfs locator seam.
        let (server, opens, _dir) = create_volume_test_server().await;

        for (volume_id, spec_json) in [
            ("../../escape", br#"{"size_bytes":1024}"# as &[u8]),
            (
                "../escape-nfs",
                br#"{"backend_class":"nfs","size_bytes":1024,"nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#,
            ),
        ] {
            let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
                &server,
                Request::new(create_volume_request(volume_id, spec_json)),
            )
            .await;
            assert_eq!(
                resp.expect_err("traversal id must be rejected").code(),
                tonic::Code::InvalidArgument,
                "unsafe volume id {volume_id:?} must be refused"
            );
        }
        assert!(
            opens.opens.lock().unwrap().is_empty(),
            "no stord open may happen for an unsafe volume id"
        );
    }

    #[tokio::test]
    async fn create_volume_nfs_open_carries_the_exact_committed_grant() {
        // E07.3: the CP commit happens BEFORE stord is contacted, and the
        // grant stord receives is exactly the committed lease (epoch, holder,
        // operation, expiry) — not a locally invented one.
        let authority = MockLeaseAuthority::granting(7);
        let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;

        let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(create_volume_request(
                "vol-cr-grant",
                br#"{"backend_class":"nfs","size_bytes":1073741824,"nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#,
            )),
        )
        .await;
        assert!(resp.is_ok(), "create must succeed: {:?}", resp.err());
        assert_eq!(
            authority.acquires.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "a class nfs open must acquire exactly one grant"
        );
        assert_eq!(
            opens.open_leases.lock().unwrap().as_slice(),
            [Some(chv_stord_api::chv_stord_api::VolumeLeaseGrant {
                lease_epoch: 7,
                lease_holder_node_id: "node-1".to_string(),
                lease_operation_id: "op-1".to_string(),
                lease_expires_unix_ms: 1_700_000_030_000,
            })],
            "stord must receive the exact committed grant"
        );
        assert_eq!(
            authority.releases.lock().unwrap().as_slice(),
            [(
                "vol-cr-grant".to_string(),
                7,
                REASON_CREATE_PROVISIONING_COMPLETE.to_string()
            )],
            "a standalone create must release its provisioning lease after closing, \
             and must not label that release as a destroy (E07 review D4)"
        );
        assert!(
            !server
                .cache
                .lock()
                .await
                .volume_leases
                .contains_key("vol-cr-grant"),
            "a create must not leave a live lease hint behind"
        );
    }

    #[tokio::test]
    async fn standalone_nfs_create_attach_detach_returns_authority_to_the_cluster() {
        // B4 (contract §4 rule 10): a standalone create must not keep the
        // provisioning session open, and it must not retain the lease. A later
        // attach re-opens and re-acquires; a detach closes and releases again,
        // leaving no local claim that would keep another node out.
        let authority = MockLeaseAuthority::granting(7);
        let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
        let spec = br#"{"backend_class":"nfs","size_bytes":1073741824,"nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#;
        let volume_id = "vol-nfs-cycle";

        proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(create_volume_request(volume_id, spec)),
        )
        .await
        .expect("create");

        assert!(
            opens
                .closes
                .lock()
                .unwrap()
                .iter()
                .any(|(closed, _)| closed == volume_id),
            "the create must close its provisioning session"
        );
        {
            let cache = server.cache.lock().await;
            assert!(
                !cache.volume_handles.contains_key(volume_id),
                "the create must not cache the handle it just closed"
            );
            assert!(
                !cache.volume_leases.contains_key(volume_id),
                "the create must not leave a lease hint behind"
            );
        }
        let manager = server.volume_leases.as_ref().expect("lease manager");
        assert!(
            !manager.has_live_open(volume_id),
            "the create must not leave a live open accounted"
        );

        proto::lifecycle_service_server::LifecycleService::attach_volume(
            &server,
            Request::new(proto::AttachVolumeRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                volume: Some(proto::VolumeMutationSpec {
                    volume_id: volume_id.to_string(),
                    vm_id: "vm-1".to_string(),
                    volume_spec_json: spec.to_vec(),
                }),
            }),
        )
        .await
        .expect("attach");
        assert_eq!(
            authority.acquires.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "attach must acquire again because the create released"
        );
        assert!(manager.has_live_open(volume_id));

        proto::lifecycle_service_server::LifecycleService::detach_volume(
            &server,
            Request::new(proto::DetachVolumeRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                vm_id: "vm-1".to_string(),
                volume_id: volume_id.to_string(),
                force: false,
            }),
        )
        .await
        .expect("detach");

        assert_eq!(
            authority.releases.lock().unwrap().as_slice(),
            [
                (
                    volume_id.to_string(),
                    7,
                    REASON_CREATE_PROVISIONING_COMPLETE.to_string()
                ),
                (volume_id.to_string(), 7, REASON_VM_STOP.to_string()),
            ],
            "both the create and the detach must release the CP grant"
        );
        assert!(!manager.has_live_open(volume_id));
        {
            let cache = server.cache.lock().await;
            assert!(!cache.volume_handles.contains_key(volume_id));
            assert!(
                !cache.volume_leases.contains_key(volume_id),
                "a detached volume must leave no lease hint for a later re-acquire"
            );
        }
    }

    #[tokio::test]
    async fn create_volume_nfs_refusal_never_reaches_stord() {
        // A CP `NFS_LEASE_HELD` refusal is not a reason to open (or create)
        // the volume: no stord RPC may happen, and the contract code must
        // survive into the gRPC status.
        let authority = MockLeaseAuthority::granting(7);
        *authority.acquire_error.lock().unwrap() = Some(chv_errors::ChvError::LeaseRefused {
            code: "NFS_LEASE_HELD".to_string(),
            volume_id: "vol-cr-held".to_string(),
            message: "held by node-b at epoch 3".to_string(),
        });
        let (server, opens, _dir) = create_volume_test_server_with_leases(authority).await;

        let error = proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(create_volume_request(
                "vol-cr-held",
                br#"{"backend_class":"nfs","size_bytes":1073741824,"nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#,
            )),
        )
        .await
        .expect_err("a held lease must refuse the create");

        assert_eq!(error.code(), tonic::Code::AlreadyExists);
        assert!(error.message().contains("NFS_LEASE_HELD"), "{error}");
        assert!(
            opens.events.lock().unwrap().is_empty(),
            "no stord open may happen after a refused acquire"
        );
        assert!(server.cache.lock().await.volume_leases.is_empty());
    }

    #[tokio::test]
    async fn create_volume_nfs_with_an_unreachable_cp_never_reaches_stord() {
        // Fail closed: an unreachable CP is not permission to open an `nfs`
        // volume. The error is `unavailable` (retryable), never a success.
        let authority = MockLeaseAuthority::granting(7);
        *authority.acquire_error.lock().unwrap() =
            Some(chv_errors::ChvError::ControlPlaneUnavailable {
                reason: "connection refused".to_string(),
            });
        let (server, opens, _dir) = create_volume_test_server_with_leases(authority).await;

        let error = proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(create_volume_request(
                "vol-cr-offline",
                br#"{"backend_class":"nfs","size_bytes":1073741824,"nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#,
            )),
        )
        .await
        .expect_err("an unreachable CP must refuse the create");

        assert_eq!(error.code(), tonic::Code::Unavailable);
        assert!(
            opens.events.lock().unwrap().is_empty(),
            "no stord open may happen while the CP is unreachable"
        );
    }

    #[tokio::test]
    async fn create_volume_non_nfs_open_carries_no_lease() {
        // The historical bytes for every non-`nfs` class: `lease: None` and
        // no CP contact at all.
        let authority = MockLeaseAuthority::granting(7);
        let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;

        let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(create_volume_request(
                "vol-cr-local",
                br#"{"size_bytes":1073741824}"#,
            )),
        )
        .await;
        assert!(resp.is_ok(), "local create must succeed: {:?}", resp.err());
        assert_eq!(
            authority.acquires.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a non-nfs open must never contact the CP for a lease"
        );
        assert_eq!(
            opens.open_leases.lock().unwrap().as_slice(),
            [None],
            "a non-nfs open must stay byte-identical to the pre-E07 shape"
        );
    }

    #[tokio::test]
    async fn delete_vm_with_a_stale_lease_release_keeps_the_hint_and_succeeds() {
        // Authority loss must never block a stop/delete. A stale CP release
        // is a warn + keep-the-hint; the delete still succeeds so the node
        // can make progress (the next retry uses the same epoch).
        let authority = MockLeaseAuthority::granting(11);
        let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;

        let spec_json = r#"{"name":"vm-nfs-del","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-nfs-del","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}],"nics":[]}"#;
        let create = proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: "vm-nfs-del".to_string(),
                vm_spec_json: spec_json.as_bytes().to_vec(),
            }),
        };
        proto::lifecycle_service_server::LifecycleService::create_vm(&server, Request::new(create))
            .await
            .expect("nfs vm create");

        *authority.release_error.lock().unwrap() = Some(chv_errors::ChvError::LeaseRefused {
            code: "NFS_LEASE_STALE".to_string(),
            volume_id: "vol-nfs-del".to_string(),
            message: "epoch 11 is behind current 12".to_string(),
        });

        let delete = proto::DeleteVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm_id: "vm-nfs-del".to_string(),
            force: false,
        };
        let resp = proto::lifecycle_service_server::LifecycleService::delete_vm(
            &server,
            Request::new(delete),
        )
        .await;
        assert!(
            resp.is_ok(),
            "a stale lease release must not block the delete: {:?}",
            resp.err()
        );
        assert_eq!(
            authority.releases.lock().unwrap().as_slice(),
            [(
                "vol-nfs-del".to_string(),
                11,
                crate::volume_lease_client::REASON_VM_DELETE.to_string(),
            )],
            "cleanup releases the CP row with the cached epoch"
        );
        assert_eq!(
            server
                .cache
                .lock()
                .await
                .volume_leases
                .get("vol-nfs-del")
                .map(|hint| hint.epoch),
            Some(11),
            "a stale release must keep the hint for the next retry"
        );
        assert!(
            opens.lease_releases.lock().unwrap().is_empty(),
            "the witness is only released after the CP accepts the release"
        );
    }

    /// Seed the volume generation the delete handler requires to match the
    /// caller's `expected_generation` (contract §4 rule 10).
    async fn seed_volume_generation(server: &AgentServer, volume_id: &str, generation: &str) {
        server
            .cache
            .lock()
            .await
            .observe_generation("volume", volume_id, generation);
    }

    fn delete_volume_request(volume_id: &str, backend_class: &str) -> proto::DeleteVolumeRequest {
        delete_volume_request_with_spec(volume_id, backend_class, &[])
    }

    fn delete_volume_request_with_spec(
        volume_id: &str,
        backend_class: &str,
        volume_spec_json: &[u8],
    ) -> proto::DeleteVolumeRequest {
        proto::DeleteVolumeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            volume_id: volume_id.to_string(),
            backend_class: backend_class.to_string(),
            volume_spec_json: volume_spec_json.to_vec(),
            expected_generation: 1,
            owner_id: "u-operator".to_string(),
            volume_kind: "data".to_string(),
        }
    }

    #[tokio::test]
    async fn delete_volume_closes_destroys_and_evicts() {
        // #522 PR 1 pin (DP2/DP3/DP4): the delete handler's contract
        // sequence is close → destroy → evict. The cached handle is
        // closed FIRST (stord's destroy refuses while a session is
        // open — the agent is the cooperative caller); the destroy
        // carries the DP4 CARRIER locator byte-identical to the create
        // handler's shaping (the relative `{volume_id}.img` for local,
        // the `/dev/mapper/{vg}-{vid}` dm-path token for LVM — a
        // revert to the attach path's bare-id default must fail this
        // test, the #379 PR 1 red/green discipline); the cache entry
        // is evicted and the ack carries the observed generation.
        let (server, opens, _dir) = create_volume_test_server().await;

        // Seed cached handles exactly the create handler would have
        // (the A10 discipline), then delete both volumes.
        {
            let mut cache = server.cache.lock().await;
            cache
                .volume_handles
                .insert("vol-del-lvm".to_string(), "handle-lvm".to_string());
            cache
                .volume_handles
                .insert("vol-del-bare".to_string(), "handle-bare".to_string());
            cache.observe_generation("volume", "vol-del-lvm", "1");
            cache.observe_generation("volume", "vol-del-bare", "1");
        }
        for (vid, class) in [("vol-del-lvm", "lvm"), ("vol-del-bare", "")] {
            let resp = proto::lifecycle_service_server::LifecycleService::delete_volume(
                &server,
                Request::new(delete_volume_request(vid, class)),
            )
            .await;
            assert!(
                resp.is_ok(),
                "delete of {vid} must succeed: {:?}",
                resp.err()
            );
        }

        // The interleaved order: every close precedes its destroy.
        assert_eq!(
            opens.events.lock().unwrap().as_slice(),
            [
                "close:vol-del-lvm".to_string(),
                "destroy:vol-del-lvm".to_string(),
                "close:vol-del-bare".to_string(),
                "destroy:vol-del-bare".to_string(),
            ],
            "the handler must close the cached handle before destroying"
        );
        // The closes thread the CACHED handles (not fabricated ones).
        assert_eq!(
            opens.closes.lock().unwrap().as_slice(),
            [
                ("vol-del-lvm".to_string(), "handle-lvm".to_string()),
                ("vol-del-bare".to_string(), "handle-bare".to_string()),
            ]
        );
        // The destroys carry the DP4 carrier locators: the LVM-class
        // delete the dm-path token (default VG), the NULL-class delete
        // the relative `{volume_id}.img` — never the attach path's
        // bare `{volume_id}` (#533).
        assert_eq!(
            opens.destroys.lock().unwrap().as_slice(),
            [
                (
                    "vol-del-lvm".to_string(),
                    "lvm".to_string(),
                    "/dev/mapper/chv-vg-vol-del-lvm".to_string(),
                ),
                (
                    "vol-del-bare".to_string(),
                    "local".to_string(),
                    "vol-del-bare.img".to_string(),
                ),
            ],
            "the destroy locator must be byte-identical to the create carrier's"
        );
        // E07.2c: every non-nfs delete sends EMPTY options — the stord
        // request is byte-identical to the pre-E07 shape.
        {
            let destroy_options = opens.destroy_options.lock().unwrap();
            assert_eq!(destroy_options.len(), 2);
            assert!(
                destroy_options.iter().all(|options| options.is_empty()),
                "a non-nfs destroy must send empty options: {destroy_options:?}"
            );
        }
        // The cache entries are evicted (a stale handle must never
        // outlive the backing store it names).
        let cache = server.cache.lock().await;
        assert!(!cache.volume_handles.contains_key("vol-del-lvm"));
        assert!(!cache.volume_handles.contains_key("vol-del-bare"));
    }

    #[tokio::test]
    async fn delete_volume_requires_the_expected_generation_to_match() {
        // Contract §4 rule 10: the caller states the generation it observed;
        // the agent requires equality with the generation it last observed.
        // A mismatch (or no observation at all) refuses before any close or
        // destroy — this node has no proof the destroy targets the state the
        // caller saw.
        let (server, opens, _dir) = create_volume_test_server().await;

        seed_volume_generation(&server, "vol-gen-mismatch", "1").await;
        let mut stale = delete_volume_request("vol-gen-mismatch", "");
        stale.expected_generation = 2;
        let error = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(stale),
        )
        .await
        .expect_err("a stale expected_generation must refuse the destroy");
        assert_eq!(error.code(), tonic::Code::FailedPrecondition);
        assert!(
            error.message().contains("NFS_DESTROY_GENERATION_MISMATCH"),
            "the refusal must carry the typed code: {error}"
        );

        let error = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(delete_volume_request("vol-gen-unknown", "")),
        )
        .await
        .expect_err("an unobserved volume must fail closed");
        assert_eq!(error.code(), tonic::Code::FailedPrecondition);
        assert!(
            error.message().contains("no generation"),
            "the refusal must say the node has no observation: {error}"
        );

        // A misdirected meta target, wrong node, or zero expected_generation
        // must refuse before any close/destroy side effect.
        let mut misdirected = delete_volume_request("vol-gen-mismatch", "");
        misdirected.expected_generation = 1;
        misdirected.meta.as_mut().unwrap().target_node_id = "node-2".to_string();
        let error = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(misdirected),
        )
        .await
        .expect_err("a misdirected meta target must be refused");
        assert_eq!(error.code(), tonic::Code::InvalidArgument);

        let mut wrong_node = delete_volume_request("vol-gen-mismatch", "");
        wrong_node.expected_generation = 1;
        wrong_node.node_id = "node-2".to_string();
        let error = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(wrong_node),
        )
        .await
        .expect_err("a delete addressed to another node must be refused");
        assert_eq!(error.code(), tonic::Code::PermissionDenied);

        let mut zero_expected = delete_volume_request("vol-gen-mismatch", "");
        zero_expected.expected_generation = 0;
        let error = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(zero_expected),
        )
        .await
        .expect_err("zero expected_generation must fail closed");
        assert_eq!(error.code(), tonic::Code::FailedPrecondition);

        assert!(
            opens.events.lock().unwrap().is_empty(),
            "a refused generation check must not close or destroy anything"
        );
    }

    /// #1080 F1: ObserveVolumeGeneration validates node/meta targeting and
    /// unsafe/zero inputs, seeds only the node-bound authoritative map on a
    /// core-managed node (preserving the volume_generations/fragments
    /// invariant), is monotonic, and is invalidated by a node identity switch.
    #[tokio::test]
    async fn observe_volume_generation_gates_targeting_and_seeds_core_authority() {
        let (mut server, _opens, _dir) = create_volume_test_server().await;
        server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());

        let request = |node: &str, target: &str, volume: &str, generation: u64| {
            proto::ObserveVolumeGenerationRequest {
                meta: Some(proto::RequestMeta {
                    target_node_id: target.to_string(),
                    ..test_meta(&generation.to_string())
                }),
                node_id: node.to_string(),
                volume_id: volume.to_string(),
                generation,
            }
        };
        let call = |request| {
            let server = &server;
            async move {
                proto::reconcile_service_server::ReconcileService::observe_volume_generation(
                    server,
                    Request::new(request),
                )
                .await
            }
        };

        let error = call(request("node-2", "node-2", "vol-obs", 7))
            .await
            .expect_err("wrong node_id must be refused");
        assert_eq!(error.code(), tonic::Code::PermissionDenied);
        let error = call(request("node-1", "node-2", "vol-obs", 7))
            .await
            .expect_err("misdirected meta target must be refused");
        assert_eq!(error.code(), tonic::Code::InvalidArgument);
        let error = call(request("node-1", "node-1", "vol-obs", 0))
            .await
            .expect_err("zero generation must be refused");
        assert_eq!(error.code(), tonic::Code::InvalidArgument);
        let error = call(request("node-1", "node-1", "../vol", 7))
            .await
            .expect_err("unsafe volume id must be refused");
        assert_eq!(error.code(), tonic::Code::InvalidArgument);
        {
            let cache = server.cache.lock().await;
            assert_eq!(cache.observed_volume_generation("vol-obs"), None);
            assert_eq!(cache.get_generation("volume", "vol-obs"), None);
        }

        call(request("node-1", "node-1", "vol-obs", 7))
            .await
            .expect("valid backfill must succeed");
        call(request("node-1", "node-1", "vol-obs", 5))
            .await
            .expect("older backfill is a monotonic no-op");
        {
            let cache = server.cache.lock().await;
            assert_eq!(cache.observed_volume_generation("vol-obs"), Some("7"));
            assert_eq!(
                cache.get_generation("volume", "vol-obs"),
                None,
                "core-managed backfill must not create a fragment-less volume_generations entry"
            );
        }
        call(request("node-1", "node-1", "vol-obs", 9))
            .await
            .expect("newer observation advances");
        assert_eq!(
            server
                .cache
                .lock()
                .await
                .observed_volume_generation("vol-obs"),
            Some("9")
        );

        server.cache.lock().await.set_node_id("node-2");
        let cache = server.cache.lock().await;
        assert_eq!(
            cache.observed_volume_generation("vol-obs"),
            None,
            "node identity switch must clear the old node's observations"
        );
    }

    /// Legacy (non-core-managed) backfill seeds both maps so the direct-stord
    /// delete equality and the authoritative observation agree.
    #[tokio::test]
    async fn observe_volume_generation_legacy_seeds_both_maps_monotonically() {
        let (server, _opens, _dir) = create_volume_test_server().await;
        let request = |generation: u64| proto::ObserveVolumeGenerationRequest {
            meta: Some(test_meta(&generation.to_string())),
            node_id: "node-1".to_string(),
            volume_id: "vol-legacy-obs".to_string(),
            generation,
        };
        for generation in [7, 5, 7, 9] {
            proto::reconcile_service_server::ReconcileService::observe_volume_generation(
                &server,
                Request::new(request(generation)),
            )
            .await
            .expect("legacy backfill");
        }
        let cache = server.cache.lock().await;
        assert_eq!(
            cache
                .get_generation("volume", "vol-legacy-obs")
                .map(String::as_str),
            Some("9")
        );
        assert_eq!(
            cache.observed_volume_generation("vol-legacy-obs"),
            Some("9")
        );
    }

    /// Review R2-2: a volume created or attached before the agent recorded
    /// volume generations has no local observation. The delete equality check
    /// must still fail closed for it, but the control plane's backfill RPC
    /// establishes the journaled caller generation before the destroy, so the
    /// upgraded node can delete it. The RPC is side-effect-free, idempotent,
    /// and monotonic.
    #[tokio::test]
    async fn pre_upgrade_volume_is_backfilled_before_delete() {
        let (server, opens, _dir) = create_volume_test_server().await;
        // Pre-fix attach behaviour: a live handle exists, but nothing ever
        // recorded `volume_generations` for the volume.
        server
            .cache
            .lock()
            .await
            .volume_handles
            .insert("vol-upgrade".to_string(), "handle-upgrade".to_string());
        assert!(
            server
                .cache
                .lock()
                .await
                .get_generation("volume", "vol-upgrade")
                .is_none(),
            "the fixture must model a pre-upgrade volume with no observation"
        );

        let request = |generation: u64| {
            let mut request = delete_volume_request("vol-upgrade", "");
            // The CP dispatches the post-bump desired generation in the meta;
            // the caller's pre-bump value rides `expected_generation`.
            request.meta = Some(test_meta("8"));
            request.expected_generation = generation;
            request
        };
        let error = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(request(7)),
        )
        .await
        .expect_err("an unobserved volume must still fail closed before backfill");
        assert!(error.message().contains("no generation"), "{error}");
        assert!(
            opens.events.lock().unwrap().is_empty(),
            "the failed check must not close or destroy anything"
        );

        let seed = |generation: u64| proto::ObserveVolumeGenerationRequest {
            meta: Some(test_meta("7")),
            node_id: "node-1".to_string(),
            volume_id: "vol-upgrade".to_string(),
            generation,
        };
        proto::reconcile_service_server::ReconcileService::observe_volume_generation(
            &server,
            Request::new(seed(7)),
        )
        .await
        .expect("the control plane backfill must succeed");
        // Idempotent replay and a stale (older) seed are both no-ops.
        proto::reconcile_service_server::ReconcileService::observe_volume_generation(
            &server,
            Request::new(seed(7)),
        )
        .await
        .expect("idempotent backfill");
        proto::reconcile_service_server::ReconcileService::observe_volume_generation(
            &server,
            Request::new(seed(5)),
        )
        .await
        .expect("older backfill");
        assert_eq!(
            server
                .cache
                .lock()
                .await
                .get_generation("volume", "vol-upgrade")
                .map(String::as_str),
            Some("7"),
            "backfill is monotonic and idempotent"
        );

        proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(request(7)),
        )
        .await
        .expect("the backfilled volume must delete");
        assert_eq!(
            opens.destroys.lock().unwrap().as_slice(),
            [(
                "vol-upgrade".to_string(),
                "local".to_string(),
                "vol-upgrade.img".to_string(),
            )],
            "the delete must reach destroy after the backfill"
        );
    }

    /// E07.2c: an `nfs` delete carries the create-side export identity
    /// through the new `volume_spec_json` carrier, shapes the ABSOLUTE
    /// locator under the mount, and sends the full locator option map —
    /// the destroy can never fall back to a relative `{volume_id}.img`
    /// (which would resolve under stord's runtime dir).
    #[tokio::test]
    async fn delete_volume_threads_the_nfs_export_identity_into_destroy() {
        let (server, opens, _dir) = create_volume_test_server().await;
        seed_volume_generation(&server, "vol-del-nfs", "1").await;

        let resp = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(delete_volume_request_with_spec(
                "vol-del-nfs",
                "nfs",
                br#"{"nfs":{"fsid":"00000000000000ab","image_type":"raw","migratable":true,"mount_path":"/mnt/chv-shared"}}"#,
            )),
        )
        .await;
        assert!(resp.is_ok(), "nfs delete must succeed: {:?}", resp.err());

        assert_eq!(
            opens.destroys.lock().unwrap().as_slice(),
            [(
                "vol-del-nfs".to_string(),
                "nfs".to_string(),
                "/mnt/chv-shared/vol-del-nfs.img".to_string(),
            )],
            "the nfs destroy must name the absolute locator under the mount"
        );
        let destroy_options = opens.destroy_options.lock().unwrap();
        let options = destroy_options.first().expect("one destroy");
        assert_eq!(
            options.get("nfs_mount_path").map(String::as_str),
            Some("/mnt/chv-shared")
        );
        assert_eq!(
            options.get("nfs_fsid").map(String::as_str),
            Some("00000000000000ab")
        );
        assert_eq!(options.get("image_type").map(String::as_str), Some("raw"));
        assert_eq!(options.get("migratable").map(String::as_str), Some("true"));
    }

    /// E07 destroy gate (contract §4 rule 10): the agent is the last line of
    /// defense. If its own cached lease cannot be released, the backing store
    /// must not be unlinked — an unreleased claim means this node (or another)
    /// may still hold the export open. The refusal is retryable UNAVAILABLE and
    /// names the contract family plus the volume; no stord destroy is issued.
    #[tokio::test]
    async fn delete_volume_refuses_destroy_when_the_lease_release_is_unconfirmed() {
        let authority = MockLeaseAuthority::granting(1);
        *authority.release_error.lock().unwrap() = Some(chv_errors::ChvError::LeaseRefused {
            code: "NFS_LEASE_FENCED".to_string(),
            volume_id: "vol-del-lease".to_string(),
            message: "fenced by the test".to_string(),
        });
        let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
        seed_volume_generation(&server, "vol-del-lease", "1").await;
        {
            let mut cache = server.cache.lock().await;
            cache.volume_leases.insert(
                "vol-del-lease".to_string(),
                crate::cache::LeaseRecordHint {
                    node_id: "node-1".to_string(),
                    epoch: 1,
                    operation_id: "op-del-lease".to_string(),
                    expires_unix_ms: 1_700_000_030_000,
                    backend_class: "nfs".to_string(),
                    locator: "/mnt/chv-shared/vol-del-lease.img".to_string(),
                    options: Default::default(),
                    purpose: String::new(),
                    handed_off: false,
                },
            );
        }

        let err = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(delete_volume_request_with_spec(
                "vol-del-lease",
                "nfs",
                br#"{"nfs":{"fsid":"00000000000000ab","image_type":"raw","migratable":true,"mount_path":"/mnt/chv-shared"}}"#,
            )),
        )
        .await
        .expect_err("an unconfirmed lease release must refuse the destroy");

        assert_eq!(err.code(), tonic::Code::Unavailable);
        assert!(
            err.message().contains("NFS_LEASE"),
            "the refusal must name the contract family: {err}"
        );
        assert!(
            err.message().contains("vol-del-lease"),
            "the refusal must name the volume: {err}"
        );
        assert!(
            err.message().contains("NFS_LEASE_FENCED"),
            "the underlying contract code must survive: {err}"
        );
        assert!(
            opens.destroys.lock().unwrap().is_empty(),
            "destroy_volume must never run after an unconfirmed release"
        );
        assert_eq!(
            authority.releases.lock().unwrap().as_slice(),
            [(
                "vol-del-lease".to_string(),
                1,
                REASON_VOLUME_DELETE.to_string()
            )],
            "the handler must attempt the release before refusing"
        );
    }

    /// The positive half: a confirmed release (a cached hint exists and the CP
    /// accepts the release) lets the destroy run, and the hint is removed.
    #[tokio::test]
    async fn delete_volume_destroys_after_a_confirmed_lease_release() {
        let authority = MockLeaseAuthority::granting(1);
        let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
        seed_volume_generation(&server, "vol-del-lease-ok", "1").await;
        {
            let mut cache = server.cache.lock().await;
            cache.volume_leases.insert(
                "vol-del-lease-ok".to_string(),
                crate::cache::LeaseRecordHint {
                    node_id: "node-1".to_string(),
                    epoch: 1,
                    operation_id: "op-del-lease-ok".to_string(),
                    expires_unix_ms: 1_700_000_030_000,
                    backend_class: "nfs".to_string(),
                    locator: "/mnt/chv-shared/vol-del-lease-ok.img".to_string(),
                    options: Default::default(),
                    purpose: String::new(),
                    handed_off: false,
                },
            );
        }

        let resp = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(delete_volume_request_with_spec(
                "vol-del-lease-ok",
                "nfs",
                br#"{"nfs":{"fsid":"00000000000000ab","image_type":"raw","migratable":true,"mount_path":"/mnt/chv-shared"}}"#,
            )),
        )
        .await;
        assert!(
            resp.is_ok(),
            "a confirmed release must let the destroy run: {:?}",
            resp.err()
        );

        assert_eq!(
            authority.releases.lock().unwrap().as_slice(),
            [(
                "vol-del-lease-ok".to_string(),
                1,
                REASON_VOLUME_DELETE.to_string()
            )]
        );
        assert_eq!(
            opens.destroys.lock().unwrap().as_slice(),
            [(
                "vol-del-lease-ok".to_string(),
                "nfs".to_string(),
                "/mnt/chv-shared/vol-del-lease-ok.img".to_string()
            )]
        );
        assert!(
            !server
                .cache
                .lock()
                .await
                .volume_leases
                .contains_key("vol-del-lease-ok"),
            "a confirmed release must remove the cached hint"
        );
    }

    /// E07 destroy gate (contract §4 rule 10), review H1: `release()` is
    /// best-effort and returns `Ok` after decrementing one of several
    /// same-epoch live opens. The delete handler must not treat that as a
    /// confirmed release: a local writer still holding the epoch keeps the
    /// destroy refused.
    #[tokio::test]
    async fn delete_volume_refuses_destroy_while_a_same_epoch_local_live_open_remains() {
        let authority = MockLeaseAuthority::granting(1);
        let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
        seed_volume_generation(&server, "vol-del-live-open", "1").await;
        let manager = server.volume_leases.as_ref().expect("lease manager");
        for operation in ["op-open-1", "op-open-2"] {
            manager
                .grant_for_open(
                    "vol-del-live-open",
                    "nfs",
                    "/mnt/chv-shared/vol-del-live-open.img",
                    operation,
                    false,
                )
                .await
                .expect("grant")
                .expect("class nfs grant");
        }
        assert!(manager.has_live_open("vol-del-live-open"));
        assert_eq!(manager.cached_epoch("vol-del-live-open").await, Some(1));
        // The delete closes this cached stord session first; the second
        // same-epoch open still holds the lease.
        server.cache.lock().await.volume_handles.insert(
            "vol-del-live-open".to_string(),
            "handle-live-open".to_string(),
        );

        let err = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(delete_volume_request_with_spec(
                "vol-del-live-open",
                "nfs",
                br#"{"nfs":{"fsid":"00000000000000ab","image_type":"raw","migratable":true,"mount_path":"/mnt/chv-shared"}}"#,
            )),
        )
        .await
        .expect_err("a remaining local live open must refuse the destroy");

        assert_eq!(err.code(), tonic::Code::Unavailable);
        assert!(
            err.message().contains("NFS_LEASE_RELEASE_UNCONFIRMED"),
            "the refusal must carry the typed code: {err}"
        );
        assert!(
            err.message().contains("live open"),
            "the refusal must name the remaining live open: {err}"
        );
        assert!(
            opens.destroys.lock().unwrap().is_empty(),
            "destroy_volume must never run while a local live open remains"
        );
        assert!(
            authority.releases.lock().unwrap().is_empty(),
            "the handler must not tell the CP the lease is released while another open remains"
        );
        assert!(
            opens
                .closes
                .lock()
                .unwrap()
                .iter()
                .any(|(volume, handle)| volume == "vol-del-live-open"
                    && handle == "handle-live-open"),
            "the cached stord session is still closed before the release decision"
        );
        assert!(manager.has_live_open("vol-del-live-open"));
        assert_eq!(manager.cached_epoch("vol-del-live-open").await, Some(1));
    }

    /// The positive half of review H1: when the delete handler closes the
    /// last local live open, its release reaches the CP, the hint is removed,
    /// and the destroy runs exactly once.
    #[tokio::test]
    async fn delete_volume_destroys_after_the_last_local_live_open_closes() {
        let authority = MockLeaseAuthority::granting(1);
        let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
        seed_volume_generation(&server, "vol-del-live-last", "1").await;
        let manager = server.volume_leases.as_ref().expect("lease manager");
        manager
            .grant_for_open(
                "vol-del-live-last",
                "nfs",
                "/mnt/chv-shared/vol-del-live-last.img",
                "op-open-1",
                false,
            )
            .await
            .expect("grant")
            .expect("class nfs grant");
        assert!(manager.has_live_open("vol-del-live-last"));

        let resp = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(delete_volume_request_with_spec(
                "vol-del-live-last",
                "nfs",
                br#"{"nfs":{"fsid":"00000000000000ab","image_type":"raw","migratable":true,"mount_path":"/mnt/chv-shared"}}"#,
            )),
        )
        .await;
        assert!(
            resp.is_ok(),
            "the last live close must let the destroy run: {:?}",
            resp.err()
        );

        assert_eq!(
            authority.releases.lock().unwrap().as_slice(),
            [(
                "vol-del-live-last".to_string(),
                1,
                REASON_VOLUME_DELETE.to_string()
            )]
        );
        assert_eq!(
            opens.destroys.lock().unwrap().as_slice(),
            [(
                "vol-del-live-last".to_string(),
                "nfs".to_string(),
                "/mnt/chv-shared/vol-del-live-last.img".to_string()
            )]
        );
        assert!(!manager.has_live_open("vol-del-live-last"));
        assert_eq!(manager.cached_epoch("vol-del-live-last").await, None);
    }

    /// E07.2c: an `nfs` delete with NO export-identity block is refused
    /// before any stord call — the handler must never guess a relative
    /// locator for the class.
    #[tokio::test]
    async fn delete_volume_refuses_nfs_without_the_export_identity() {
        let (server, opens, _dir) = create_volume_test_server().await;
        seed_volume_generation(&server, "vol-del-nfs-noblock", "1").await;

        let err = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(delete_volume_request("vol-del-nfs-noblock", "nfs")),
        )
        .await
        .expect_err("nfs delete without the export identity must be refused");

        assert_eq!(err.code(), tonic::Code::InvalidArgument);
        assert!(
            err.message().contains("requires the export identity"),
            "the refusal must name the missing identity: {err}"
        );
        assert!(
            opens.destroys.lock().unwrap().is_empty(),
            "no stord destroy may happen without the export identity"
        );
        assert!(
            opens.events.lock().unwrap().is_empty(),
            "no stord RPC may happen at all for a refused nfs delete"
        );
    }

    /// E07.2c: a block with a non-`nfs` class is the existing
    /// `locator_options` refusal (the create-path rule), not a new error.
    #[tokio::test]
    async fn delete_volume_refuses_an_export_block_on_a_non_nfs_class() {
        let (server, opens, _dir) = create_volume_test_server().await;
        seed_volume_generation(&server, "vol-del-local-block", "1").await;

        let err = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(delete_volume_request_with_spec(
                "vol-del-local-block",
                "",
                br#"{"nfs":{"fsid":"00000000000000ab","image_type":"raw","migratable":false,"mount_path":"/mnt/chv-shared"}}"#,
            )),
        )
        .await
        .expect_err("a local delete carrying an nfs block must be refused");

        assert_eq!(err.code(), tonic::Code::InvalidArgument);
        assert!(
            err.message()
                .contains("must not carry the nfs export identity"),
            "the create-path refusal must be reused: {err}"
        );
        assert!(opens.destroys.lock().unwrap().is_empty());
    }

    /// #533 end-to-end (the #522 DP4 interaction): create → attach →
    /// detach → delete of ONE standalone volume, asserting every open
    /// and the destroy name the SAME carrier locator — the relative
    /// `{volume_id}.img`. The attach's spec_json is the CP producer's
    /// exact standalone bytes (`{"locator":"{volume_id}.img"}`), so the
    /// attach open lands on the file the create carrier minted; the
    /// #522 delete's destroy then reclaims exactly that file — no
    /// bare-id second file is ever minted at any step (the pre-#533
    /// attach opened at the bare `vol-e2e`, double-minting and leaving
    /// the stray the destroy deliberately never chases). Red/green:
    /// reverting the CP producer or the parser's explicit-locator arm
    /// fails the opens assertion with the bare-id locator.
    ///
    /// Scope note (review): this test drives the REAL agent handlers
    /// against the recording mock stord with a hard-coded CP-shaped
    /// attach spec — the CP producer that emits those bytes is not in
    /// this test's loop (its bytes are pinned separately at the
    /// producer/orchestrator/BFF tiers; the coverage composes). The
    /// assertion tier is the agent→stord RPC boundary, not the
    /// filesystem.
    #[tokio::test]
    async fn standalone_volume_attach_then_detach_then_delete_reclaims_one_file() {
        let (server, opens, _dir) = create_volume_test_server().await;

        // 1. The #513 create carrier mints the backing file at the
        //    relative `{volume_id}.img` (a sized open).
        let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(create_volume_request(
                "vol-e2e",
                br#"{"size_bytes":1073741824}"#,
            )),
        )
        .await;
        assert!(resp.is_ok(), "create must succeed: {:?}", resp.err());

        // 2. The attach (the CP dispatch's standalone spec bytes) must
        //    open the SAME file — the carrier locator, not the bare id.
        let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
            &server,
            Request::new(proto::AttachVolumeRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                volume: Some(proto::VolumeMutationSpec {
                    volume_id: "vol-e2e".to_string(),
                    vm_id: "vm-e2e".to_string(),
                    volume_spec_json: br#"{"locator":"vol-e2e.img"}"#.to_vec(),
                }),
            }),
        )
        .await;
        assert!(resp.is_ok(), "attach must succeed: {:?}", resp.err());

        // 3. Detach (no re-open — the cached handle is closed).
        let resp = proto::lifecycle_service_server::LifecycleService::detach_volume(
            &server,
            Request::new(proto::DetachVolumeRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                vm_id: "vm-e2e".to_string(),
                volume_id: "vol-e2e".to_string(),
                force: false,
            }),
        )
        .await;
        assert!(resp.is_ok(), "detach must succeed: {:?}", resp.err());

        // 4. The #522 delete destroys at the carrier locator.
        seed_volume_generation(&server, "vol-e2e", "1").await;
        let resp = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(delete_volume_request("vol-e2e", "")),
        )
        .await;
        assert!(resp.is_ok(), "delete must succeed: {:?}", resp.err());

        // Every open (the create's sized open AND the attach's
        // option-less open) names the carrier locator — the attach
        // never mints the bare-id second file.
        assert_eq!(
            opens.opens.lock().unwrap().as_slice(),
            [
                (
                    "vol-e2e".to_string(),
                    "local".to_string(),
                    "vol-e2e.img".to_string(),
                ),
                (
                    "vol-e2e".to_string(),
                    "local".to_string(),
                    "vol-e2e.img".to_string(),
                ),
            ],
            "the create and the attach must open the SAME carrier-locator file — never the bare-id default"
        );
        // The destroy targets that same carrier locator: exactly one
        // file named, one file reclaimed.
        assert_eq!(
            opens.destroys.lock().unwrap().as_slice(),
            [(
                "vol-e2e".to_string(),
                "local".to_string(),
                "vol-e2e.img".to_string(),
            )],
            "the delete must destroy the carrier locator the opens used — the reclaim is clean"
        );
        // The full interleaving: create-open, create-close (B4 — a
        // standalone create does not keep its provisioning session),
        // attach-open, detach, close, destroy.
        assert_eq!(
            opens.events.lock().unwrap().as_slice(),
            [
                "open:vol-e2e".to_string(),
                "close:vol-e2e".to_string(),
                "open:vol-e2e".to_string(),
                "detach:vol-e2e".to_string(),
                "close:vol-e2e".to_string(),
                "destroy:vol-e2e".to_string(),
            ],
            "the attached-then-detached lifecycle must interleave open→close→open→detach→close→destroy"
        );
    }

    /// #876 review: a confirmed detach must remove the attachment from the
    /// agent's cache before it acks. Otherwise the next telemetry tick keeps
    /// reporting the volume as `Attached` at the detach generation, which is
    /// exactly the "observed" generation the control plane stamped — a false
    /// convergence hiding a detach the agent never applied.
    #[tokio::test]
    async fn detach_drops_the_attachment_before_ack_and_telemetry_reports_available() {
        let (server, _opens, _dir) = create_volume_test_server().await;

        let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(create_volume_request(
                "vol-detach",
                br#"{"size_bytes":1073741824}"#,
            )),
        )
        .await;
        assert!(resp.is_ok(), "create must succeed: {:?}", resp.err());

        let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
            &server,
            Request::new(proto::AttachVolumeRequest {
                meta: Some(test_meta("2")),
                node_id: "node-1".to_string(),
                volume: Some(proto::VolumeMutationSpec {
                    volume_id: "vol-detach".to_string(),
                    vm_id: "vm-detach".to_string(),
                    volume_spec_json: br#"{"locator":"vol-detach.img"}"#.to_vec(),
                }),
            }),
        )
        .await;
        assert!(resp.is_ok(), "attach must succeed: {:?}", resp.err());

        {
            let cache = server.cache.lock().await;
            let states = crate::telemetry::volume_states_for_tick(
                &cache.volume_handles,
                &cache.volume_generations,
                &cache.vm_attachments,
            );
            let state = states.get("vol-detach").expect("attached volume report");
            assert_eq!(state.runtime_status, "Attached");
            assert_eq!(state.observed_generation, "2");
        }

        let resp = proto::lifecycle_service_server::LifecycleService::detach_volume(
            &server,
            Request::new(proto::DetachVolumeRequest {
                meta: Some(test_meta("3")),
                node_id: "node-1".to_string(),
                vm_id: "vm-detach".to_string(),
                volume_id: "vol-detach".to_string(),
                force: false,
            }),
        )
        .await;
        assert!(resp.is_ok(), "detach must succeed: {:?}", resp.err());

        let cache = server.cache.lock().await;
        assert!(
            cache.vm_attachment_state("vm-detach").is_none(),
            "the detach must remove the volume from the VM's attachment before acking"
        );
        assert!(
            !cache.volume_handles.contains_key("vol-detach"),
            "the detached volume's handle must be evicted"
        );
        let states = crate::telemetry::volume_states_for_tick(
            &cache.volume_handles,
            &cache.volume_generations,
            &cache.vm_attachments,
        );
        let state = states
            .get("vol-detach")
            .expect("a detached but undeleted volume stays reported");
        assert_eq!(state.runtime_status, "Available");
        assert_eq!(
            state.observed_generation, "3",
            "the report must carry the detach generation, not the stale attach one"
        );
    }

    /// #540 end-to-end (the #539 pattern extended over the clone): a
    /// standalone volume is cloned, the CLONE is attached, detached,
    /// and deleted — and every name in the chain is the clone's
    /// carrier locator `{clone_id}.img`. The agent's clone handler
    /// threads `target_volume_id` as the clone name, so stord's
    /// `prepare_clone` materializes the clone's real data at
    /// `{clone_id}.img` (pinned at the backend tier by
    /// `local_backend_prepare_clone_raw_file`); the attach (the CP
    /// dispatch's standalone spec bytes, the #539 producer shape)
    /// opens that SAME file instead of create-on-opening a fresh
    /// empty one; the #522 delete's destroy then reclaims exactly
    /// that file — the clone's real data, the #539-disclosed gap
    /// closed. Red/green: reverting the local backend's clone dest to
    /// the pre-#540 `{source}-{clone}.img` fails the backend-tier pin
    /// (the attach open and the destroy still name `{clone_id}.img`,
    /// so the composition is load-bearing); reverting the agent's
    /// target-id threading fails the `clones` assertion.
    ///
    /// Scope note (the #539 test's discipline): this test drives the
    /// REAL agent handlers against the recording mock stord with a
    /// hard-coded CP-shaped attach spec — the CP producer's bytes are
    /// pinned at the producer/orchestrator/BFF tiers, and the
    /// filesystem-level "byte-identical to the source" claim is
    /// pinned at the backend tier; the coverage composes. Embedded
    /// (NULL-kind) clone targets are deliberately not driven here:
    /// their attach still does not navigate the carrier locator (the
    /// A1/A4 pre-existing breakage #540 discloses as residue).
    #[tokio::test]
    async fn standalone_clone_attach_then_detach_then_delete_reclaims_the_clones_real_file() {
        let (server, opens, _dir) = create_volume_test_server().await;

        // 1. The #513 create carrier mints the SOURCE's backing file
        //    at the relative `{volume_id}.img` (a sized open).
        let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(create_volume_request(
                "vol-cl-src",
                br#"{"size_bytes":1073741824}"#,
            )),
        )
        .await;
        assert!(resp.is_ok(), "create must succeed: {:?}", resp.err());

        // 2. The clone: the agent threads the TARGET id as the clone
        //    name — the id stord materializes `{clone_id}.img` for.
        let resp = proto::lifecycle_service_server::LifecycleService::clone_volume(
            &server,
            Request::new(proto::CloneVolumeRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                source_volume_id: "vol-cl-src".to_string(),
                target_volume_id: "vol-cl-tgt".to_string(),
            }),
        )
        .await;
        assert!(resp.is_ok(), "clone must succeed: {:?}", resp.err());

        // 3. Attach the CLONE (the CP dispatch's standalone spec
        //    bytes): the open must land on the clone's carrier
        //    locator — the file prepare_clone materialized, never a
        //    fresh empty create-on-open at a foreign name.
        let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
            &server,
            Request::new(proto::AttachVolumeRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                volume: Some(proto::VolumeMutationSpec {
                    volume_id: "vol-cl-tgt".to_string(),
                    vm_id: "vm-cl".to_string(),
                    volume_spec_json: br#"{"locator":"vol-cl-tgt.img"}"#.to_vec(),
                }),
            }),
        )
        .await;
        assert!(resp.is_ok(), "attach must succeed: {:?}", resp.err());

        // 4. Detach (no re-open — the cached handle is closed).
        let resp = proto::lifecycle_service_server::LifecycleService::detach_volume(
            &server,
            Request::new(proto::DetachVolumeRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                vm_id: "vm-cl".to_string(),
                volume_id: "vol-cl-tgt".to_string(),
                force: false,
            }),
        )
        .await;
        assert!(resp.is_ok(), "detach must succeed: {:?}", resp.err());

        // 5. The #522 delete destroys the CLONE at its carrier
        //    locator — the clone's real data file.
        seed_volume_generation(&server, "vol-cl-tgt", "1").await;
        let resp = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(delete_volume_request("vol-cl-tgt", "")),
        )
        .await;
        assert!(resp.is_ok(), "delete must succeed: {:?}", resp.err());

        // The clone dispatch threaded the target id as the clone name
        // (the whole basis of the carrier-locator dest).
        assert_eq!(
            opens.clones.lock().unwrap().as_slice(),
            [("vol-cl-src".to_string(), "vol-cl-tgt".to_string())],
            "the clone must dispatch prepare_clone(source, target) — the target id is the name stord materializes"
        );
        // The clone target's attach open names its carrier locator —
        // the same file prepare_clone wrote, not a fresh empty file.
        assert_eq!(
            opens.opens.lock().unwrap().as_slice(),
            [
                (
                    "vol-cl-src".to_string(),
                    "local".to_string(),
                    "vol-cl-src.img".to_string(),
                ),
                (
                    "vol-cl-tgt".to_string(),
                    "local".to_string(),
                    "vol-cl-tgt.img".to_string(),
                ),
            ],
            "the clone's attach must open the CLONE's carrier-locator file"
        );
        // The destroy reclaims exactly that file: one destroy, the
        // clone's real data, never the source's.
        assert_eq!(
            opens.destroys.lock().unwrap().as_slice(),
            [(
                "vol-cl-tgt".to_string(),
                "local".to_string(),
                "vol-cl-tgt.img".to_string(),
            )],
            "the delete must destroy the clone's carrier locator — the clone's real data"
        );
        // The full interleaving: the source's create open is closed
        // before the clone materialization (B4), the clone target's
        // attach open follows, and the source is never destroyed by
        // the clone's lifecycle.
        assert_eq!(
            opens.events.lock().unwrap().as_slice(),
            [
                "open:vol-cl-src".to_string(),
                "close:vol-cl-src".to_string(),
                "prepare_clone:vol-cl-tgt".to_string(),
                "open:vol-cl-tgt".to_string(),
                "detach:vol-cl-tgt".to_string(),
                "close:vol-cl-tgt".to_string(),
                "destroy:vol-cl-tgt".to_string(),
            ],
            "the clone lifecycle must interleave open→close→prepare_clone→open→detach→close→destroy"
        );
    }

    #[tokio::test]
    async fn delete_volume_without_a_cached_handle_skips_the_close() {
        // A volume whose open's ack was lost (or whose create dispatch
        // never landed) has no cached handle: the close is skipped —
        // stord's own session table is the authority — and the destroy
        // still runs (idempotent by contract, so a redriven delete of
        // an already-gone volume re-acks).
        let (server, opens, _dir) = create_volume_test_server().await;
        seed_volume_generation(&server, "vol-uncached", "1").await;

        let resp = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(delete_volume_request("vol-uncached", "")),
        )
        .await;
        assert!(
            resp.is_ok(),
            "an uncached delete must succeed: {:?}",
            resp.err()
        );
        assert_eq!(
            opens.events.lock().unwrap().as_slice(),
            ["destroy:vol-uncached".to_string()],
            "no close may happen without a cached handle"
        );
    }

    #[tokio::test]
    async fn delete_volume_closes_an_orphaned_open_session_before_destroy() {
        // A crash between open and attach (or a pre-#711 detach) leaves
        // `runtime_status = "open"` with an empty vm_id and no cached
        // handle. stord refuses destroy while that row exists, so the
        // delete path must close it first (#711 review).
        let (server, opens, _dir) = create_volume_test_server().await;
        seed_volume_generation(&server, "vol-orphan", "1").await;
        opens
            .sessions
            .lock()
            .unwrap()
            .push(chv_stord_api::chv_stord_api::VolumeSession {
                volume_id: "vol-orphan".to_string(),
                vm_id: String::new(),
                attachment_handle: "handle-orphan".to_string(),
                export_kind: "local".to_string(),
                export_path: "/tmp/vol-orphan.img".to_string(),
                runtime_status: "open".to_string(),
            });

        let resp = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(delete_volume_request("vol-orphan", "")),
        )
        .await;
        assert!(
            resp.is_ok(),
            "an orphaned open session must not block the delete: {:?}",
            resp.err()
        );
        assert_eq!(
            opens.closes.lock().unwrap().as_slice(),
            [("vol-orphan".to_string(), "handle-orphan".to_string())],
            "the unattached session must be closed"
        );
        assert_eq!(
            opens.events.lock().unwrap().as_slice(),
            [
                "close:vol-orphan".to_string(),
                "destroy:vol-orphan".to_string()
            ],
            "close must precede destroy"
        );
        assert!(
            opens.sessions.lock().unwrap().is_empty(),
            "the orphaned session row must be gone"
        );
    }

    #[tokio::test]
    async fn delete_volume_does_not_close_a_session_attached_to_a_vm() {
        // The safety half of the sweep: a session that still names a VM is
        // never closed here; stord's destroy refusal must stand.
        let (server, opens, _dir) = create_volume_test_server().await;
        seed_volume_generation(&server, "vol-live", "1").await;
        opens
            .sessions
            .lock()
            .unwrap()
            .push(chv_stord_api::chv_stord_api::VolumeSession {
                volume_id: "vol-live".to_string(),
                vm_id: "vm-live".to_string(),
                attachment_handle: "handle-live".to_string(),
                export_kind: "local".to_string(),
                export_path: "/tmp/vol-live.img".to_string(),
                runtime_status: "attached".to_string(),
            });

        let resp = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(delete_volume_request("vol-live", "")),
        )
        .await;
        assert!(resp.is_ok(), "the mock destroy succeeds: {:?}", resp.err());
        assert!(
            opens.closes.lock().unwrap().is_empty(),
            "a session attached to a VM must not be closed by the delete sweep"
        );
        assert_eq!(
            opens.sessions.lock().unwrap().len(),
            1,
            "the attached session must survive"
        );
    }

    #[tokio::test]
    async fn delete_volume_rejects_unsafe_volume_ids() {
        // The volume id becomes a path component of the destroy
        // locator; a traversal id is a REMOVAL traversal — rejected at
        // the node boundary before any stord RPC. E07.2c pins the `nfs`
        // shape too: the absolute locator would embed the same id.
        let (server, opens, _dir) = create_volume_test_server().await;

        for (volume_id, class, spec) in [
            ("../../escape", "", &b""[..]),
            (
                "../../escape-nfs",
                "nfs",
                &br#"{"nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#[..],
            ),
        ] {
            let resp = proto::lifecycle_service_server::LifecycleService::delete_volume(
                &server,
                Request::new(delete_volume_request_with_spec(volume_id, class, spec)),
            )
            .await;
            assert_eq!(
                resp.expect_err("traversal id must be rejected").code(),
                tonic::Code::InvalidArgument,
                "unsafe volume id {volume_id:?} must be refused"
            );
        }
        assert!(
            opens.events.lock().unwrap().is_empty(),
            "no stord RPC may happen for an unsafe volume id"
        );
    }

    #[tokio::test]
    async fn create_volume_parses_the_cp_spec_json_shape() {
        // #513 PR 1 contract pair (agent half; the CP half is
        // `volume_create_spec_json` in chv-controlplane-service — it
        // produces exactly `{"backend_class":"lvm","size_bytes":N}` /
        // `{"size_bytes":N}`, nothing else). Feeding those exact bytes
        // pins that the handler's parser reads the same keys the
        // producer writes: class AND size, with the absent class key
        // taking the local default.
        let (server, opens, _dir) = create_volume_test_server().await;

        let resp = proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(create_volume_request(
                "vol-cr-contract",
                br#"{"backend_class":"lvm","size_bytes":2048}"#,
            )),
        )
        .await;
        assert!(
            resp.is_ok(),
            "the CP producer's bytes must parse: {:?}",
            resp.err()
        );
        assert_eq!(
            opens.opens.lock().unwrap().as_slice(),
            [(
                "vol-cr-contract".to_string(),
                "lvm".to_string(),
                "/dev/mapper/chv-vg-vol-cr-contract".to_string(),
            )],
            "the CP-produced spec_json must drive the class and the DP5 LVM locator"
        );
        assert_eq!(
            opens.open_options.lock().unwrap()[0]
                .get("size_bytes")
                .map(String::as_str),
            Some("2048"),
            "the CP-produced spec_json must drive the sized open"
        );
    }

    #[tokio::test]
    async fn create_vm_legacy_branch_threads_disk_backend_class_to_stord() {
        // #379 PR 1 pin (A10): the legacy create_vm RPC branch opens every
        // disk with the class from the disk spec instead of the "local"
        // literal — vol-cls-1's spec value must arrive at stord verbatim,
        // and vol-cls-2 (no field) must get the historical "local"
        // default. Red/green: reverting the A10 site to the literal fails
        // the vol-cls-1 assertion.
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        let opens = StordOpenLog::default();

        {
            let opens = opens.clone();
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                            MockStord { opens },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            socket,
            std::path::PathBuf::from("/run/chv/nwd/api.sock"),
            None,
            dir.path().to_path_buf(),
        );

        let spec_json = r#"{"name":"vm-cls","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-cls-1","backend_class":"lvm"},{"volume_id":"vol-cls-2"}],"nics":[]}"#;
        let req = proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: "vm-cls".to_string(),
                vm_spec_json: spec_json.as_bytes().to_vec(),
            }),
        };
        let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
            &server,
            Request::new(req),
        )
        .await;
        assert!(resp.is_ok(), "create_vm must succeed: {:?}", resp.err());

        assert_eq!(
            opens.opens.lock().unwrap().as_slice(),
            [
                (
                    "vol-cls-1".to_string(),
                    "lvm".to_string(),
                    // #379 DP5: an LVM-class disk opens against the
                    // dm-path locator convention (VG from the node's
                    // stord backend info — the default chv-vg when no
                    // operator config names one).
                    "/dev/mapper/chv-vg-vol-cls-1".to_string(),
                ),
                (
                    "vol-cls-2".to_string(),
                    "local".to_string(),
                    "vol-cls-2.img".to_string(),
                ),
            ],
            "A10 must thread the disk spec's backend_class, defaulting to local when absent"
        );
    }

    fn test_fence() -> crate::cache::LeaseFence {
        crate::cache::LeaseFence {
            volume_id: "vol-1".to_string(),
            epoch: 7,
            action: crate::cache::LeaseFenceAction::Paused,
            at_unix_ms: 1_700_000_000_000,
            authorized_operation_id: None,
        }
    }

    fn current_test_lease(volume_id: &str, owner_node_id: &str, epoch: u64) -> proto::VolumeLease {
        proto::VolumeLease {
            volume_id: volume_id.to_string(),
            owner_node_id: owner_node_id.to_string(),
            epoch,
            state: proto::VolumeLeaseState::Held as i32,
            operation_id: "op-open".to_string(),
            purpose: proto::VolumeLeasePurpose::Write as i32,
            acquired_unix_ms: 1,
            renewed_unix_ms: 1,
            expires_unix_ms: chv_common::now_unix_ms() + 30_000,
            handoff_destination_node_id: None,
            handoff_epoch: None,
            violation_reason: None,
        }
    }

    fn insert_start_hint(cache: &mut NodeCache, volume_id: &str, epoch: u64) {
        cache.volume_leases.insert(
            volume_id.to_string(),
            crate::cache::LeaseRecordHint {
                node_id: "node-1".to_string(),
                epoch,
                operation_id: "op-open".to_string(),
                expires_unix_ms: chv_common::now_unix_ms() + 30_000,
                backend_class: "nfs".to_string(),
                locator: format!("/mnt/chv-shared/{volume_id}.img"),
                options: Default::default(),
                purpose: String::new(),
                handed_off: false,
            },
        );
    }

    /// A legacy-mode server whose `vm-1` is fenced and attached to `vol-1`.
    /// `seed_cache` runs before the manager is constructed, so a test can add
    /// (or omit) the lease hint and the disk spec.
    async fn fenced_start_server(
        dir: &std::path::Path,
        authority: Arc<MockLeaseAuthority>,
        seed_cache: impl FnOnce(&mut NodeCache),
    ) -> (
        AgentServer,
        Arc<tokio::sync::Mutex<NodeCache>>,
        Arc<MockCloudHypervisorAdapter>,
        std::path::PathBuf,
    ) {
        let adapter = Arc::new(MockCloudHypervisorAdapter::default());
        let runtime = seeded_runtime(dir, adapter.clone()).await;
        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        cache.observe_vm_attachment("vm-1", &["vol-1".to_string()], &[]);
        cache.record_lease_fence("vm-1", test_fence());
        seed_cache(&mut cache);
        // Persist the seeded state first: the refusal tests reload this file to
        // prove a refused start does not persist a fence clear.
        let cache_path = dir.join("cache.json");
        cache.save(&cache_path).await.expect("seed cache");
        let cache = Arc::new(tokio::sync::Mutex::new(cache));
        let manager = crate::volume_lease_client::VolumeLeaseManager::new(
            authority,
            Arc::new(crate::volume_lease_client::StordLeaseWitness::new(
                dir.join("stord.sock"),
            )),
            "node-1",
            cache.clone(),
            Some(cache_path.clone()),
        );
        let server = AgentServer::new(
            cache.clone(),
            runtime,
            dir.join("stord.sock"),
            dir.join("nwd.sock"),
            Some(cache_path.clone()),
            dir.to_path_buf(),
        )
        .with_volume_leases(manager);
        (server, cache, adapter, cache_path)
    }

    async fn assert_start_refused_and_fence_survived(
        server: &AgentServer,
        cache: &Arc<tokio::sync::Mutex<NodeCache>>,
        cache_path: &std::path::Path,
        needle: &str,
    ) {
        let req = proto::StartVmRequest {
            meta: Some(test_meta("2")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
        };
        let error =
            proto::lifecycle_service_server::LifecycleService::start_vm(server, Request::new(req))
                .await
                .expect_err("the start must be refused before the runtime");
        assert_eq!(error.code(), tonic::Code::FailedPrecondition);
        assert!(
            error.message().contains("NFS_LEASE_FENCED"),
            "the refusal must carry the contract marker: {error}"
        );
        assert!(
            error.message().contains(needle),
            "the refusal must name {needle:?}: {error}"
        );
        let cache = cache.lock().await;
        assert_eq!(
            cache.lease_fence("vm-1").map(|fence| fence.action),
            Some(crate::cache::LeaseFenceAction::Paused),
            "a refused start keeps the fence"
        );
        assert!(
            cache
                .lease_fence("vm-1")
                .is_some_and(|fence| fence.authorized_operation_id.is_none()),
            "a refused start records no Core authorization"
        );
        drop(cache);
        let reloaded = NodeCache::load(cache_path).await.expect("reload cache");
        assert!(
            reloaded.lease_fence("vm-1").is_some(),
            "a refused start must not persist a fence clear"
        );
    }

    /// A `VmRuntime` that actually owns `vm-1` (so the lifecycle handlers can
    /// find it) in the `Stopped` state.
    async fn seeded_runtime(
        dir: &std::path::Path,
        adapter: Arc<MockCloudHypervisorAdapter>,
    ) -> VmRuntime {
        let runtime = VmRuntime::new(adapter);
        let config = VmConfig {
            vm_id: "vm-1".to_string(),
            cpus: 1,
            memory_bytes: 1024,
            kernel_path: std::path::PathBuf::from("/dev/null"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: dir.join("vms/vm-1/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
        };
        runtime.create_vm("vm-1", "1", &config, None).await.unwrap();
        runtime.stop_vm("vm-1", false, None).await.unwrap();
        runtime
    }

    /// A durable lease fence blocks automatic reconcile runs, so the only way
    /// out is an explicit, successful operator lifecycle action. A successful
    /// `StartVm` must clear it **and persist the clear**, otherwise a restart
    /// would re-fence a VM the operator already resumed.
    #[tokio::test]
    async fn successful_start_vm_clears_and_persists_the_lease_fence() {
        // Round-4: a fenced VM may only boot under the current epoch held by
        // this node, so the successful path needs a real (mock) authority
        // that returns the live held row matching the cached hint.
        let dir = tempfile::tempdir().unwrap();
        let authority = MockLeaseAuthority::granting(7);
        *authority.get_result.lock().unwrap() =
            Some(Some(current_test_lease("vol-1", "node-1", 7)));
        let (server, cache, _adapter, cache_path) =
            fenced_start_server(dir.path(), authority, |cache| {
                insert_start_hint(cache, "vol-1", 7)
            })
            .await;
        let cache_ref = cache.clone();

        let req = proto::StartVmRequest {
            meta: Some(test_meta("2")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
        };
        proto::lifecycle_service_server::LifecycleService::start_vm(&server, Request::new(req))
            .await
            .expect("explicit operator start succeeds");

        let cache = cache_ref.lock().await;
        assert!(
            cache.lease_fence("vm-1").is_none(),
            "a successful StartVm lifts the fence in memory"
        );
        drop(cache);
        let reloaded = NodeCache::load(&cache_path).await.expect("reload cache");
        assert!(
            reloaded.lease_fence("vm-1").is_none(),
            "the cleared fence must be persisted before the handler returns"
        );
    }

    #[tokio::test]
    async fn fenced_start_refuses_if_authority_is_owned_by_another_node() {
        let dir = tempfile::tempdir().unwrap();
        let authority = MockLeaseAuthority::granting(7);
        *authority.get_result.lock().unwrap() =
            Some(Some(current_test_lease("vol-1", "node-2", 7)));
        let (server, cache, adapter, cache_path) =
            fenced_start_server(dir.path(), authority, |cache| {
                insert_start_hint(cache, "vol-1", 7)
            })
            .await;

        assert_start_refused_and_fence_survived(&server, &cache, &cache_path, "another node").await;
        assert_eq!(
            adapter
                .vm_states
                .lock()
                .unwrap()
                .get("vm-1")
                .map(String::as_str),
            Some("Stopped"),
            "the runtime start must never be called"
        );
    }

    #[tokio::test]
    async fn fenced_start_refuses_a_newer_epoch() {
        let dir = tempfile::tempdir().unwrap();
        let authority = MockLeaseAuthority::granting(8);
        *authority.get_result.lock().unwrap() =
            Some(Some(current_test_lease("vol-1", "node-1", 8)));
        let (server, cache, adapter, cache_path) =
            fenced_start_server(dir.path(), authority, |cache| {
                insert_start_hint(cache, "vol-1", 7)
            })
            .await;

        assert_start_refused_and_fence_survived(&server, &cache, &cache_path, "epoch moved").await;
        assert_eq!(
            adapter
                .vm_states
                .lock()
                .unwrap()
                .get("vm-1")
                .map(String::as_str),
            Some("Stopped")
        );
    }

    #[tokio::test]
    async fn fenced_start_refuses_handoff_prepared() {
        let dir = tempfile::tempdir().unwrap();
        let authority = MockLeaseAuthority::granting(7);
        let mut row = current_test_lease("vol-1", "node-1", 7);
        row.state = proto::VolumeLeaseState::HandoffPrepared as i32;
        *authority.get_result.lock().unwrap() = Some(Some(row));
        let (server, cache, adapter, cache_path) =
            fenced_start_server(dir.path(), authority, |cache| {
                insert_start_hint(cache, "vol-1", 7)
            })
            .await;

        assert_start_refused_and_fence_survived(&server, &cache, &cache_path, "HANDOFF_PREPARED")
            .await;
        assert_eq!(
            adapter
                .vm_states
                .lock()
                .unwrap()
                .get("vm-1")
                .map(String::as_str),
            Some("Stopped")
        );
    }

    #[tokio::test]
    async fn fenced_start_refuses_an_expired_lease() {
        let dir = tempfile::tempdir().unwrap();
        let authority = MockLeaseAuthority::granting(7);
        let mut row = current_test_lease("vol-1", "node-1", 7);
        row.expires_unix_ms = chv_common::now_unix_ms() - 1;
        *authority.get_result.lock().unwrap() = Some(Some(row));
        let (server, cache, adapter, cache_path) =
            fenced_start_server(dir.path(), authority, |cache| {
                insert_start_hint(cache, "vol-1", 7)
            })
            .await;

        assert_start_refused_and_fence_survived(&server, &cache, &cache_path, "expired").await;
        assert_eq!(
            adapter
                .vm_states
                .lock()
                .unwrap()
                .get("vm-1")
                .map(String::as_str),
            Some("Stopped")
        );
    }

    #[tokio::test]
    async fn fenced_start_fails_closed_when_the_cp_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let authority = MockLeaseAuthority::granting(7);
        *authority.get_error.lock().unwrap() =
            Some(chv_errors::ChvError::ControlPlaneUnavailable {
                reason: "dial tcp: connection refused".to_string(),
            });
        let (server, cache, adapter, cache_path) =
            fenced_start_server(dir.path(), authority, |cache| {
                insert_start_hint(cache, "vol-1", 7)
            })
            .await;

        assert_start_refused_and_fence_survived(&server, &cache, &cache_path, "unavailable").await;
        assert_eq!(
            adapter
                .vm_states
                .lock()
                .unwrap()
                .get("vm-1")
                .map(String::as_str),
            Some("Stopped")
        );
    }

    #[tokio::test]
    async fn fenced_start_refuses_a_missing_hint() {
        let dir = tempfile::tempdir().unwrap();
        let authority = MockLeaseAuthority::granting(7);
        *authority.get_result.lock().unwrap() =
            Some(Some(current_test_lease("vol-1", "node-1", 7)));
        let (server, cache, adapter, cache_path) =
            fenced_start_server(dir.path(), authority, |cache| {
                // No lease hint; the desired-state disk spec proves class nfs.
                let spec_json = br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-1","backend_class":"nfs"}],"nics":[]}"#.to_vec();
                cache.store_fragment(
                    "vm",
                    "vm-1",
                    crate::cache::DesiredStateFragment {
                        id: "vm-1".to_string(),
                        kind: "vm".to_string(),
                        generation: "1".to_string(),
                        spec_json,
                        policy_json: vec![],
                        updated_at: String::new(),
                        updated_by: String::new(),
                    },
                );
            })
            .await;

        assert_start_refused_and_fence_survived(
            &server,
            &cache,
            &cache_path,
            "no cached lease hint",
        )
        .await;
        assert_eq!(
            adapter
                .vm_states
                .lock()
                .unwrap()
                .get("vm-1")
                .map(String::as_str),
            Some("Stopped")
        );
    }

    #[tokio::test]
    async fn fenced_reboot_refuses_without_current_authority() {
        let dir = tempfile::tempdir().unwrap();
        let authority = MockLeaseAuthority::granting(7);
        *authority.get_result.lock().unwrap() =
            Some(Some(current_test_lease("vol-1", "node-2", 7)));
        let (server, cache, _adapter, cache_path) =
            fenced_start_server(dir.path(), authority, |cache| {
                insert_start_hint(cache, "vol-1", 7)
            })
            .await;

        let req = proto::RebootVmRequest {
            meta: Some(test_meta("2")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            force: false,
        };
        let error = proto::lifecycle_service_server::LifecycleService::reboot_vm(
            &server,
            Request::new(req),
        )
        .await
        .expect_err("the reboot must be refused before the runtime");
        assert_eq!(error.code(), tonic::Code::FailedPrecondition);
        assert!(error.message().contains("NFS_LEASE_FENCED"), "{error}");
        assert!(
            cache.lock().await.lease_fence("vm-1").is_some(),
            "a refused reboot keeps the fence"
        );
        let reloaded = NodeCache::load(&cache_path).await.expect("reload cache");
        assert!(reloaded.lease_fence("vm-1").is_some());
    }

    fn resume_request() -> proto::ResumeVmRequest {
        proto::ResumeVmRequest {
            meta: Some(test_meta("2")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
        }
    }

    fn set_vm_paused(adapter: &MockCloudHypervisorAdapter) {
        adapter
            .vm_states
            .lock()
            .unwrap()
            .insert("vm-1".to_string(), "Paused".to_string());
    }

    async fn assert_resume_refused(
        server: &AgentServer,
        cache: &Arc<tokio::sync::Mutex<NodeCache>>,
        adapter: &Arc<MockCloudHypervisorAdapter>,
        cache_path: &std::path::Path,
        needle: &str,
    ) {
        set_vm_paused(adapter);
        let error = proto::lifecycle_service_server::LifecycleService::resume_vm(
            server,
            Request::new(resume_request()),
        )
        .await
        .expect_err("the resume must be refused before the runtime");
        assert_eq!(error.code(), tonic::Code::FailedPrecondition);
        assert!(
            error.message().contains("NFS_LEASE_FENCED"),
            "the refusal must carry the contract marker: {error}"
        );
        assert!(
            error.message().contains(needle),
            "the refusal must name {needle:?}: {error}"
        );
        assert_eq!(
            adapter
                .vm_states
                .lock()
                .unwrap()
                .get("vm-1")
                .map(String::as_str),
            Some("Paused"),
            "a refused resume must not call the runtime"
        );
        let cache = cache.lock().await;
        assert_eq!(
            cache.lease_fence("vm-1").map(|fence| fence.action),
            Some(crate::cache::LeaseFenceAction::Paused),
            "a refused resume keeps the fence"
        );
        assert!(
            cache
                .lease_fence("vm-1")
                .is_some_and(|fence| fence.authorized_operation_id.is_none()),
            "a resume never mints a Core start authorization"
        );
        drop(cache);
        let reloaded = NodeCache::load(cache_path).await.expect("reload cache");
        assert!(
            reloaded.lease_fence("vm-1").is_some(),
            "a refused resume must not persist a fence clear"
        );
    }

    #[tokio::test]
    async fn fenced_resume_refuses_authority_owned_by_another_node() {
        let dir = tempfile::tempdir().unwrap();
        let authority = MockLeaseAuthority::granting(7);
        *authority.get_result.lock().unwrap() =
            Some(Some(current_test_lease("vol-1", "node-2", 7)));
        let (server, cache, adapter, cache_path) =
            fenced_start_server(dir.path(), authority, |cache| {
                insert_start_hint(cache, "vol-1", 7)
            })
            .await;

        assert_resume_refused(&server, &cache, &adapter, &cache_path, "another node").await;
    }

    #[tokio::test]
    async fn fenced_resume_refuses_a_newer_epoch() {
        let dir = tempfile::tempdir().unwrap();
        let authority = MockLeaseAuthority::granting(8);
        *authority.get_result.lock().unwrap() =
            Some(Some(current_test_lease("vol-1", "node-1", 8)));
        let (server, cache, adapter, cache_path) =
            fenced_start_server(dir.path(), authority, |cache| {
                insert_start_hint(cache, "vol-1", 7)
            })
            .await;

        assert_resume_refused(&server, &cache, &adapter, &cache_path, "epoch moved").await;
    }

    #[tokio::test]
    async fn fenced_resume_refuses_an_expired_lease() {
        let dir = tempfile::tempdir().unwrap();
        let authority = MockLeaseAuthority::granting(7);
        let mut row = current_test_lease("vol-1", "node-1", 7);
        row.expires_unix_ms = chv_common::now_unix_ms() - 1;
        *authority.get_result.lock().unwrap() = Some(Some(row));
        let (server, cache, adapter, cache_path) =
            fenced_start_server(dir.path(), authority, |cache| {
                insert_start_hint(cache, "vol-1", 7)
            })
            .await;

        assert_resume_refused(&server, &cache, &adapter, &cache_path, "expired").await;
    }

    #[tokio::test]
    async fn fenced_resume_refuses_a_missing_hint() {
        let dir = tempfile::tempdir().unwrap();
        let authority = MockLeaseAuthority::granting(7);
        *authority.get_result.lock().unwrap() =
            Some(Some(current_test_lease("vol-1", "node-1", 7)));
        let (server, cache, adapter, cache_path) =
            fenced_start_server(dir.path(), authority, |cache| {
                // No lease hint; the desired-state disk spec proves class nfs.
                let spec_json = br#"{"name":"vm-1","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-1","backend_class":"nfs"}],"nics":[]}"#.to_vec();
                cache.store_fragment(
                    "vm",
                    "vm-1",
                    crate::cache::DesiredStateFragment {
                        id: "vm-1".to_string(),
                        kind: "vm".to_string(),
                        generation: "1".to_string(),
                        spec_json,
                        policy_json: vec![],
                        updated_at: String::new(),
                        updated_by: String::new(),
                    },
                );
            })
            .await;

        assert_resume_refused(
            &server,
            &cache,
            &adapter,
            &cache_path,
            "no cached lease hint",
        )
        .await;
    }

    #[tokio::test]
    async fn fenced_resume_fails_closed_when_the_cp_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let authority = MockLeaseAuthority::granting(7);
        *authority.get_error.lock().unwrap() =
            Some(chv_errors::ChvError::ControlPlaneUnavailable {
                reason: "dial tcp: connection refused".to_string(),
            });
        let (server, cache, adapter, cache_path) =
            fenced_start_server(dir.path(), authority, |cache| {
                insert_start_hint(cache, "vol-1", 7)
            })
            .await;

        assert_resume_refused(&server, &cache, &adapter, &cache_path, "unavailable").await;
    }

    /// A resume is epoch-gated but is not a fence-lifting operation: contract
    /// §4 rule 8 names only a successful explicit StartVm/RebootVm or a delete.
    #[tokio::test]
    async fn fenced_resume_admits_the_current_held_epoch_and_keeps_the_fence() {
        let dir = tempfile::tempdir().unwrap();
        let authority = MockLeaseAuthority::granting(7);
        *authority.get_result.lock().unwrap() =
            Some(Some(current_test_lease("vol-1", "node-1", 7)));
        let (server, cache, adapter, cache_path) =
            fenced_start_server(dir.path(), authority, |cache| {
                insert_start_hint(cache, "vol-1", 7)
            })
            .await;
        set_vm_paused(&adapter);

        proto::lifecycle_service_server::LifecycleService::resume_vm(
            &server,
            Request::new(resume_request()),
        )
        .await
        .expect("the current epoch held by this node admits the resume");

        assert_eq!(
            adapter
                .vm_states
                .lock()
                .unwrap()
                .get("vm-1")
                .map(String::as_str),
            Some("Running"),
            "the admitted resume reaches the runtime"
        );
        let cache = cache.lock().await;
        assert_eq!(
            cache.lease_fence("vm-1").map(|fence| fence.action),
            Some(crate::cache::LeaseFenceAction::Paused),
            "a successful resume does not lift the fence"
        );
        assert!(cache
            .lease_fence("vm-1")
            .is_some_and(|fence| fence.authorized_operation_id.is_none()));
        drop(cache);
        let reloaded = NodeCache::load(&cache_path).await.expect("reload cache");
        assert!(
            reloaded.lease_fence("vm-1").is_some(),
            "the retained fence stays durable"
        );
    }

    #[tokio::test]
    async fn unfenced_resume_skips_the_volume_lease_authority() {
        let dir = tempfile::tempdir().unwrap();
        let authority = MockLeaseAuthority::granting(7);
        // If the unfenced path touched the CP at all, this error would surface.
        *authority.get_error.lock().unwrap() =
            Some(chv_errors::ChvError::ControlPlaneUnavailable {
                reason: "must not be called".to_string(),
            });
        let (server, cache, adapter, _cache_path) =
            fenced_start_server(dir.path(), authority, |cache| {
                insert_start_hint(cache, "vol-1", 7)
            })
            .await;
        set_vm_paused(&adapter);
        {
            let mut cache = cache.lock().await;
            assert!(cache.clear_lease_fence("vm-1"), "seed an unfenced VM");
        }

        proto::lifecycle_service_server::LifecycleService::resume_vm(
            &server,
            Request::new(resume_request()),
        )
        .await
        .expect("an unfenced VM resumes exactly as before");

        assert_eq!(
            adapter
                .vm_states
                .lock()
                .unwrap()
                .get("vm-1")
                .map(String::as_str),
            Some("Running")
        );
    }

    /// A *failed* explicit start must not lift the fence: the VM may still be
    /// executing on a volume whose authority is gone.
    #[tokio::test]
    async fn failed_start_vm_keeps_the_lease_fence() {
        let dir = tempfile::tempdir().unwrap();
        let authority = MockLeaseAuthority::granting(7);
        *authority.get_result.lock().unwrap() =
            Some(Some(current_test_lease("vol-1", "node-1", 7)));
        let (server, cache, adapter, cache_path) =
            fenced_start_server(dir.path(), authority, |cache| {
                insert_start_hint(cache, "vol-1", 7)
            })
            .await;
        *adapter.fail_start.lock().unwrap() = true;

        let req = proto::StartVmRequest {
            meta: Some(test_meta("2")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
        };
        let result =
            proto::lifecycle_service_server::LifecycleService::start_vm(&server, Request::new(req))
                .await;
        assert!(result.is_err(), "the injected start failure propagates");

        assert_eq!(
            cache
                .lock()
                .await
                .lease_fence("vm-1")
                .map(|fence| fence.action),
            Some(crate::cache::LeaseFenceAction::Paused),
            "a failed start keeps the fence in memory"
        );
        let reloaded = NodeCache::load(&cache_path).await.expect("reload cache");
        assert!(
            reloaded.lease_fence("vm-1").is_some(),
            "a failed start must not persist a fence clear either"
        );
    }

    /// #1032: an explicit legacy StartVm whose boot liveness times out must
    /// report `Running` + `Unhealthy` + the exact typed code (the VMM is left
    /// running), and the gRPC status must carry `{code}: {display}`.
    #[tokio::test]
    async fn start_vm_boot_liveness_timeout_reports_running_unhealthy_and_typed_code() {
        let dir = tempfile::tempdir().unwrap();
        let adapter = Arc::new(MockCloudHypervisorAdapter::default());
        let runtime = seeded_runtime(dir.path(), adapter.clone()).await;
        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            runtime.clone(),
            dir.path().join("stord.sock"),
            dir.path().join("nwd.sock"),
            None,
            dir.path().to_path_buf(),
        );
        *adapter.boot_did_not_execute.lock().unwrap() = true;
        // The liveness timeout happens after the VMM accepted the boot: the
        // adapter reports the VM Running even though the guest never
        // executed. Failure bookkeeping derives status from that observation.
        adapter
            .vm_states
            .lock()
            .unwrap()
            .insert("vm-1".to_string(), "Running".to_string());

        let req = proto::StartVmRequest {
            meta: Some(test_meta("2")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
        };
        let error =
            proto::lifecycle_service_server::LifecycleService::start_vm(&server, Request::new(req))
                .await
                .expect_err("a boot-liveness timeout must fail the start");
        assert_eq!(error.code(), tonic::Code::Internal);
        assert!(
            error
                .message()
                .starts_with("BOOT_DID_NOT_EXECUTE: guest execution was not observed"),
            "the tonic status must carry the stable code prefix: {}",
            error.message()
        );

        let record = runtime.get("vm-1").await.expect("runtime record");
        assert_eq!(
            record.runtime_status, "Running",
            "the VMM is left running after a liveness timeout"
        );
        assert_eq!(record.health_status, "Unhealthy");
        assert_eq!(record.last_error.as_deref(), Some("BOOT_DID_NOT_EXECUTE"));
    }

    /// A delete ends the VM, so its fence is removed with the VM state.
    #[tokio::test]
    async fn delete_vm_removes_the_lease_fence() {
        let dir = tempfile::tempdir().unwrap();
        let adapter = Arc::new(MockCloudHypervisorAdapter::default());
        let runtime = seeded_runtime(dir.path(), adapter).await;
        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        cache.record_lease_fence("vm-1", test_fence());
        let cache = Arc::new(tokio::sync::Mutex::new(cache));
        let server = AgentServer::new(
            cache.clone(),
            runtime,
            dir.path().join("stord.sock"),
            dir.path().join("nwd.sock"),
            None,
            dir.path().to_path_buf(),
        );

        let req = proto::DeleteVmRequest {
            meta: Some(test_meta("2")),
            node_id: "node-1".to_string(),
            vm_id: "vm-1".to_string(),
            force: false,
        };
        proto::lifecycle_service_server::LifecycleService::delete_vm(&server, Request::new(req))
            .await
            .expect("delete succeeds");

        assert!(
            cache.lock().await.lease_fence("vm-1").is_none(),
            "a deleted VM has nothing left for its fence to protect"
        );
    }

    #[tokio::test]
    async fn create_vm_threads_the_nfs_export_identity_into_locator_options() {
        // E07.2b: a class-`nfs` disk carries its operator-validated export
        // identity into stord's locator options, and opens an absolute path
        // under that mount (E07.2a refuses a relative nfs locator).
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        let opens = StordOpenLog::default();

        {
            let opens = opens.clone();
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                            MockStord { opens },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let cache = Arc::new(tokio::sync::Mutex::new(cache));
        let manager = crate::volume_lease_client::VolumeLeaseManager::new(
            MockLeaseAuthority::granting(5),
            Arc::new(crate::volume_lease_client::StordLeaseWitness::new(
                socket.clone(),
            )),
            "node-1",
            cache.clone(),
            None,
        );
        let mock = Arc::new(MockCloudHypervisorAdapter::default());
        let server = AgentServer::new(
            cache,
            VmRuntime::new(mock.clone()),
            socket,
            std::path::PathBuf::from("/run/chv/nwd/api.sock"),
            None,
            dir.path().to_path_buf(),
        )
        .with_volume_leases(manager);

        let spec_json = r#"{"name":"vm-nfs","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-nfs","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}],"nics":[]}"#;
        let req = proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: "vm-nfs".to_string(),
                vm_spec_json: spec_json.as_bytes().to_vec(),
            }),
        };
        let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
            &server,
            Request::new(req),
        )
        .await;
        assert!(resp.is_ok(), "create_vm must succeed: {:?}", resp.err());

        assert_eq!(
            opens.opens.lock().unwrap().as_slice(),
            [(
                "vol-nfs".to_string(),
                "nfs".to_string(),
                "/mnt/chv-shared/vol-nfs.img".to_string(),
            )]
        );
        let options = opens.open_options.lock().unwrap();
        let options = options.first().expect("one open");
        assert_eq!(
            options.get("nfs_mount_path").map(String::as_str),
            Some("/mnt/chv-shared")
        );
        assert_eq!(
            options.get("nfs_fsid").map(String::as_str),
            Some("00000000000000ab")
        );
        assert_eq!(options.get("image_type").map(String::as_str), Some("raw"));
        assert_eq!(options.get("migratable").map(String::as_str), Some("true"));

        // #961: the declared type must reach Cloud Hypervisor, not be
        // re-inferred from the `.img` locator.
        let vms = mock.vms.lock().unwrap();
        let config = vms.get("vm-nfs").expect("created VM config");
        assert_eq!(
            config.disks[0].image_type.as_deref(),
            Some("raw"),
            "the declared raw type must ride into the VM disk config: {:?}",
            config.disks[0]
        );
    }

    /// Retained-mock variant of [`create_volume_test_server_with_leases`]
    /// for the #961 create tests, which must inspect the `VmConfig` Cloud
    /// Hypervisor received. `with_leases = false` leaves the server without
    /// a class-`nfs` lease authority (local disks only).
    async fn create_vm_test_server(
        with_leases: bool,
    ) -> (
        AgentServer,
        StordOpenLog,
        Arc<MockCloudHypervisorAdapter>,
        tempfile::TempDir,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        let opens = StordOpenLog::default();

        {
            let opens = opens.clone();
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                            MockStord { opens },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let cache = Arc::new(tokio::sync::Mutex::new(cache));
        let mock = Arc::new(MockCloudHypervisorAdapter::default());
        let server = AgentServer::new(
            cache.clone(),
            VmRuntime::new(mock.clone()),
            socket.clone(),
            std::path::PathBuf::from("/run/chv/nwd/api.sock"),
            None,
            dir.path().to_path_buf(),
        );
        let server = if with_leases {
            let manager = crate::volume_lease_client::VolumeLeaseManager::new(
                MockLeaseAuthority::granting(3),
                Arc::new(crate::volume_lease_client::StordLeaseWitness::new(socket)),
                "node-1",
                cache,
                None,
            );
            server.with_volume_leases(manager)
        } else {
            server
        };
        (server, opens, mock, dir)
    }

    /// #961: a legacy create of a declared qcow2 `nfs` volume must open
    /// stord as qcow2 AND hand Cloud Hypervisor `qcow2`; the `.img` locator
    /// must not re-infer `Raw` and corrupt the guest view.
    #[tokio::test]
    async fn create_vm_nfs_qcow2_carries_declared_image_type_into_vm_config() {
        let (server, opens, mock, _dir) = create_vm_test_server(true).await;

        let spec_json = r#"{"name":"vm-qcow2","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-qcow2","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"qcow2","migratable":false}}],"nics":[]}"#;
        let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
            &server,
            Request::new(proto::CreateVmRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                vm: Some(proto::VmMutationSpec {
                    vm_id: "vm-qcow2".to_string(),
                    vm_spec_json: spec_json.as_bytes().to_vec(),
                }),
            }),
        )
        .await;
        assert!(resp.is_ok(), "create_vm must succeed: {:?}", resp.err());

        let options = opens.open_options.lock().unwrap();
        let options = options.first().expect("one open");
        assert_eq!(
            options.get("image_type").map(String::as_str),
            Some("qcow2"),
            "stord must open the volume as its declared type: {options:?}"
        );

        let vms = mock.vms.lock().unwrap();
        let config = vms.get("vm-qcow2").expect("created VM config");
        assert_eq!(
            config.disks[0].image_type.as_deref(),
            Some("qcow2"),
            "the declared qcow2 type must reach Cloud Hypervisor, got {:?}",
            config.disks[0].image_type
        );
    }

    /// #961: a local disk has no declared type, so Cloud Hypervisor keeps
    /// the historical extension autodetect (`None`, not an inferred `raw`).
    #[tokio::test]
    async fn create_vm_without_declared_image_type_keeps_none_in_vm_config() {
        let (server, _opens, mock, _dir) = create_vm_test_server(false).await;

        let spec_json = r#"{"name":"vm-local","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-local"}],"nics":[]}"#;
        let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
            &server,
            Request::new(proto::CreateVmRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                vm: Some(proto::VmMutationSpec {
                    vm_id: "vm-local".to_string(),
                    vm_spec_json: spec_json.as_bytes().to_vec(),
                }),
            }),
        )
        .await;
        assert!(resp.is_ok(), "create_vm must succeed: {:?}", resp.err());

        let vms = mock.vms.lock().unwrap();
        let config = vms.get("vm-local").expect("created VM config");
        assert_eq!(
            config.disks[0].image_type, None,
            "an undeclared local disk must keep the historical autodetect"
        );
    }

    /// Finding 2 (legacy create): when a later disk's open fails, the disk
    /// already opened+attached is detached, closed and its lease released;
    /// the failed disk's committed grant is released too (no session exists
    /// for it).
    #[tokio::test]
    async fn create_vm_unwinds_the_first_disk_when_a_later_open_fails() {
        let authority = MockLeaseAuthority::granting(5);
        let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
        opens.fail_open.lock().unwrap().replace("vol-b".to_string());

        let spec_json = r#"{"name":"vm-unwind","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-a","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}},{"volume_id":"vol-b","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}],"nics":[]}"#;
        let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
            &server,
            Request::new(proto::CreateVmRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                vm: Some(proto::VmMutationSpec {
                    vm_id: "vm-unwind".to_string(),
                    vm_spec_json: spec_json.as_bytes().to_vec(),
                }),
            }),
        )
        .await;
        assert!(resp.is_err(), "the failed open must fail the create");

        assert_eq!(
            opens.detaches.lock().unwrap().as_slice(),
            [("vol-a".to_string(), "vm-unwind".to_string())],
            "the already-attached first disk must be detached"
        );
        assert_eq!(
            opens.closes.lock().unwrap().as_slice(),
            [("vol-a".to_string(), "handle-1".to_string())],
            "its session must be closed before the failure propagates"
        );
        let mut releases = authority.releases.lock().unwrap().clone();
        releases.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            releases,
            [
                ("vol-a".to_string(), 5, "vm_delete".to_string()),
                ("vol-b".to_string(), 5, "vm_delete".to_string()),
            ],
            "the closed disk's lease and the failed disk's grant are both released"
        );
        assert!(
            server.vm_runtime.list().await.is_empty(),
            "no VM may be recorded from half-prepared resources"
        );
    }

    /// Finding 2 (legacy create): a NIC attach failure unwinds the disks the
    /// path already opened instead of leaking their sessions.
    #[tokio::test]
    async fn create_vm_unwinds_opened_disks_when_a_nic_attach_fails() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = StordOpenLog::default();
        {
            let opens = opens.clone();
            let uds = tokio::net::UnixListener::bind(&stord_socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                            MockStord { opens },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }
        let tracker = CleanupTracker::default();
        {
            let tracker = tracker.clone();
            let uds = tokio::net::UnixListener::bind(&nwd_socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                            MockCleanupNwd {
                                tracker,
                                fail_attach: Arc::new(std::sync::atomic::AtomicBool::new(true)),
                            },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            stord_socket,
            nwd_socket,
            None,
            dir.path().to_path_buf(),
        );

        let spec_json = r#"{"name":"vm-nic","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-nic"}],"nics":[{"network_id":"net-1","mac_address":"00:00:00:00:00:01","ip_address":"10.0.0.2"}]}"#;
        let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
            &server,
            Request::new(proto::CreateVmRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                vm: Some(proto::VmMutationSpec {
                    vm_id: "vm-nic".to_string(),
                    vm_spec_json: spec_json.as_bytes().to_vec(),
                }),
            }),
        )
        .await;
        assert!(resp.is_err(), "the NIC failure must fail the create");

        assert_eq!(
            opens.detaches.lock().unwrap().as_slice(),
            [("vol-nic".to_string(), "vm-nic".to_string())],
            "the attached disk must be detached"
        );
        assert_eq!(
            opens.closes.lock().unwrap().as_slice(),
            [("vol-nic".to_string(), "handle-1".to_string())],
            "its session must be closed"
        );
        assert!(
            server.vm_runtime.list().await.is_empty(),
            "no VM may be recorded"
        );
    }

    /// Finding 2 (legacy create): a runtime create failure after a successful
    /// prepare detaches the NIC, closes the disk, releases its lease and
    /// drops the cached handle.
    #[tokio::test]
    async fn create_vm_unwinds_prepared_resources_when_the_runtime_create_fails() {
        let dir = tempfile::tempdir().unwrap();
        let stord_socket = dir.path().join("stord.sock");
        let nwd_socket = dir.path().join("nwd.sock");
        let opens = StordOpenLog::default();
        {
            let opens = opens.clone();
            let uds = tokio::net::UnixListener::bind(&stord_socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                            MockStord { opens },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }
        let tracker = CleanupTracker::default();
        {
            let tracker = tracker.clone();
            let uds = tokio::net::UnixListener::bind(&nwd_socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                            MockCleanupNwd {
                                tracker,
                                fail_attach: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                            },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let cache = Arc::new(tokio::sync::Mutex::new(cache));
        let authority = MockLeaseAuthority::granting(5);
        let manager = crate::volume_lease_client::VolumeLeaseManager::new(
            authority.clone(),
            Arc::new(crate::volume_lease_client::StordLeaseWitness::new(
                stord_socket.clone(),
            )),
            "node-1",
            cache.clone(),
            None,
        );
        let adapter = Arc::new(MockCloudHypervisorAdapter::default());
        adapter.fail_next_create_with(ChvError::BootArtifactMissingEsp {
            detail: "fixture: raw image proves no ESP".to_string(),
        });
        let server = AgentServer::new(
            cache.clone(),
            VmRuntime::new(adapter),
            stord_socket,
            nwd_socket,
            None,
            dir.path().to_path_buf(),
        )
        .with_volume_leases(manager);

        let spec_json = r#"{"name":"vm-rt","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-rt","backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}],"nics":[{"network_id":"net-1","mac_address":"00:00:00:00:00:01","ip_address":"10.0.0.2"}]}"#;
        let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
            &server,
            Request::new(proto::CreateVmRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                vm: Some(proto::VmMutationSpec {
                    vm_id: "vm-rt".to_string(),
                    vm_spec_json: spec_json.as_bytes().to_vec(),
                }),
            }),
        )
        .await;
        assert!(
            resp.is_err(),
            "the runtime create failure must fail the call"
        );
        let status = resp.expect_err("the refusal status");
        assert_eq!(status.code(), tonic::Code::FailedPrecondition);
        assert!(
            status.message().starts_with("BOOT_ARTIFACT_MISSING_ESP: "),
            "the legacy status text must lead with the stable code: {:?}",
            status.message()
        );

        assert_eq!(
            tracker.detached_nics.lock().unwrap().as_slice(),
            ["vm-rt-net-1".to_string()],
            "the attached NIC must be detached"
        );
        assert_eq!(
            opens.closes.lock().unwrap().as_slice(),
            [("vol-rt".to_string(), "handle-1".to_string())],
            "the disk session must be closed"
        );
        assert_eq!(
            authority.releases.lock().unwrap().as_slice(),
            [("vol-rt".to_string(), 5, "vm_delete".to_string())],
            "the lease is released after the confirmed close"
        );
        let cache = cache.lock().await;
        assert!(cache.volume_handles.is_empty());
        assert!(cache.vm_attachment_state("vm-rt").is_none());
    }

    #[tokio::test]
    async fn create_vm_refuses_a_read_only_nfs_disk_before_acquiring_or_opening() {
        // E07.3 defence in depth: v1 has no shared read-only `nfs` mode, so
        // a read-only nfs disk must be refused before the CP grant (taking
        // one would fence the real writer) and before any stord open.
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        let opens = StordOpenLog::default();

        {
            let opens = opens.clone();
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                            MockStord { opens },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let cache = Arc::new(tokio::sync::Mutex::new(cache));
        let authority = MockLeaseAuthority::granting(5);
        let manager = crate::volume_lease_client::VolumeLeaseManager::new(
            authority.clone(),
            Arc::new(crate::volume_lease_client::StordLeaseWitness::new(
                socket.clone(),
            )),
            "node-1",
            cache.clone(),
            None,
        );
        let server = AgentServer::new(
            cache,
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            socket,
            std::path::PathBuf::from("/run/chv/nwd/api.sock"),
            None,
            dir.path().to_path_buf(),
        )
        .with_volume_leases(manager);

        let spec_json = r#"{"name":"vm-nfs-ro","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-nfs-ro","read_only":true,"backend_class":"nfs","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}],"nics":[]}"#;
        let req = proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: "vm-nfs-ro".to_string(),
                vm_spec_json: spec_json.as_bytes().to_vec(),
            }),
        };
        let error = proto::lifecycle_service_server::LifecycleService::create_vm(
            &server,
            Request::new(req),
        )
        .await
        .expect_err("a read-only nfs disk must refuse the create");

        assert_eq!(error.code(), tonic::Code::InvalidArgument);
        assert!(
            error.message().contains("NFS_READ_ONLY_UNSUPPORTED:"),
            "{error}"
        );
        assert!(error.message().contains("vol-nfs-ro"), "{error}");
        assert_eq!(
            authority.acquires.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the CP must not be asked for a write grant"
        );
        assert!(
            opens.events.lock().unwrap().is_empty(),
            "no stord open may happen for a read-only nfs disk"
        );
    }

    #[tokio::test]
    async fn create_vm_refuses_an_nfs_disk_without_the_export_identity() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        let opens = StordOpenLog::default();

        {
            let opens = opens.clone();
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                            MockStord { opens },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            socket,
            std::path::PathBuf::from("/run/chv/nwd/api.sock"),
            None,
            dir.path().to_path_buf(),
        );

        let spec_json = r#"{"name":"vm-nfs","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-nfs","backend_class":"nfs"}],"nics":[]}"#;
        let req = proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: "vm-nfs".to_string(),
                vm_spec_json: spec_json.as_bytes().to_vec(),
            }),
        };
        let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
            &server,
            Request::new(req),
        )
        .await;
        assert_eq!(resp.unwrap_err().code(), tonic::Code::InvalidArgument);
        assert!(opens.opens.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn create_vm_refuses_an_unsafe_nfs_volume_id() {
        // E07.2b: a `..`/slash-bearing volume id must never be joined into
        // the export mount. VmSpec::validate rejects it before any open; the
        // nfs locator seam re-checks the same invariant.
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        let opens = StordOpenLog::default();

        {
            let opens = opens.clone();
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                            MockStord { opens },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            socket,
            std::path::PathBuf::from("/run/chv/nwd/api.sock"),
            None,
            dir.path().to_path_buf(),
        );

        for volume_id in ["../escape", "/abs", "a/b"] {
            let spec_json = format!(
                r#"{{"name":"vm-nfs","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{{"volume_id":"{volume_id}","backend_class":"nfs","nfs":{{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}}}],"nics":[]}}"#
            );
            let req = proto::CreateVmRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                vm: Some(proto::VmMutationSpec {
                    vm_id: "vm-nfs".to_string(),
                    vm_spec_json: spec_json.into_bytes(),
                }),
            };
            let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
                &server,
                Request::new(req),
            )
            .await;
            assert_eq!(
                resp.expect_err("unsafe volume id must be refused").code(),
                tonic::Code::InvalidArgument,
                "volume id {volume_id:?} must be refused"
            );
        }
        assert!(opens.opens.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn create_vm_legacy_branch_shapes_lvm_locator_from_stord_backend() {
        // #379 DP5 (A10 locator): the dm-path locator's VG comes from the
        // server's stord backend info — an operator-configured
        // lvm_volume_group shapes the locator, not the hardcoded default.
        // The locator is an allowlist token the LVM backend ignores, but
        // it must carry the node's real VG so the standard
        // device_allowlist posture stays meaningful (see the
        // lvm_locator pins in chv-hypervisor-api).
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        let opens = StordOpenLog::default();

        {
            let opens = opens.clone();
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                            MockStord { opens },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            socket,
            std::path::PathBuf::from("/run/chv/nwd/api.sock"),
            None,
            dir.path().to_path_buf(),
        )
        .with_stord_backend(crate::stord_backend::StordBackendInfo {
            backend_class: "lvm".to_string(),
            lvm_volume_group: Some("qual-vg".to_string()),
        });

        let spec_json = r#"{"name":"vm-cls-vg","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-vg-1","backend_class":"lvm"}],"nics":[]}"#;
        let req = proto::CreateVmRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            vm: Some(proto::VmMutationSpec {
                vm_id: "vm-cls-vg".to_string(),
                vm_spec_json: spec_json.as_bytes().to_vec(),
            }),
        };
        let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
            &server,
            Request::new(req),
        )
        .await;
        assert!(resp.is_ok(), "create_vm must succeed: {:?}", resp.err());

        assert_eq!(
            opens.opens.lock().unwrap().as_slice(),
            [(
                "vol-vg-1".to_string(),
                "lvm".to_string(),
                "/dev/mapper/qual-vg-vol-vg-1".to_string(),
            )],
            "the LVM locator must carry the configured volume group"
        );
    }

    #[tokio::test]
    async fn apply_volume_desired_state_rejects_stale() {
        let server = test_server();
        let mut cache = server.cache.lock().await;
        cache.observe_generation("volume", "vol-1", "10");
        drop(cache);

        let req = proto::ApplyVolumeDesiredStateRequest {
            meta: Some(test_meta("9")),
            node_id: "node-1".to_string(),
            volume_id: "vol-1".to_string(),
            fragment: Some(proto::DesiredStateFragment {
                id: "vol-1".to_string(),
                kind: "volume".to_string(),
                generation: "9".to_string(),
                spec_json: vec![],
                policy_json: vec![],
                updated_at: "".to_string(),
                updated_by: "".to_string(),
            }),
        };
        let resp = proto::reconcile_service_server::ReconcileService::apply_volume_desired_state(
            &server,
            Request::new(req),
        )
        .await;
        assert_eq!(resp.unwrap_err().code(), tonic::Code::FailedPrecondition);
    }

    /// One dispatched `set_firewall_policy` RPC: `(network_id, policy_json)`.
    type FirewallCall = (String, Vec<u8>);

    /// Records what the legacy network-apply path actually dispatched to
    /// nwd: every ensured topology plus every `set_firewall_policy` RPC.
    /// The ensure log lets firewall-skip tests prove the request reached
    /// nwd and passed the topology step, so an empty `firewall_calls` can
    /// never pass vacuously.
    #[derive(Clone, Default)]
    struct NetworkPolicyTracker {
        ensured_networks: Arc<std::sync::Mutex<Vec<String>>>,
        firewall_calls: Arc<std::sync::Mutex<Vec<FirewallCall>>>,
    }

    struct MockNetworkPolicyNwd {
        tracker: NetworkPolicyTracker,
        /// #355 PR 1 review fold: when set, `set_firewall_policy`
        /// answers the nwd semantic-failure shape — a gRPC `Ok`
        /// wrapping an `err_result` — so tests can pin that the
        /// carrier surfaces the refusal instead of acking a false
        /// success. PR 3: ONE-SHOT (taken on first fire) so a test
        /// can pin recovery behavior — a refused apply followed by a
        /// successful one.
        firewall_failure: Arc<std::sync::Mutex<Option<(String, String)>>>,
    }

    #[tonic::async_trait]
    impl chv_nwd_api::chv_nwd_api::network_service_server::NetworkService for MockNetworkPolicyNwd {
        async fn list_namespace_state(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::ListNamespaceStateRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::ListNamespaceStateResponse>, Status>
        {
            Ok(Response::new(
                chv_nwd_api::chv_nwd_api::ListNamespaceStateResponse { items: vec![] },
            ))
        }

        async fn ensure_network_topology(
            &self,
            req: Request<chv_nwd_api::chv_nwd_api::EnsureNetworkTopologyRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            let inner = req.into_inner();
            self.tracker
                .ensured_networks
                .lock()
                .unwrap()
                .push(inner.topology.map(|t| t.network_id).unwrap_or_default());
            Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }

        async fn delete_network_topology(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::DeleteNetworkTopologyRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn get_network_health(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::NetworkHealthRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::NetworkHealthResponse>, Status> {
            Ok(Response::new(
                chv_nwd_api::chv_nwd_api::NetworkHealthResponse {
                    result: Some(chv_nwd_api::chv_nwd_api::Result {
                        status: "ok".to_string(),
                        error_code: "".to_string(),
                        human_summary: "".to_string(),
                    }),
                    network_id: "".to_string(),
                    health_status: "healthy".to_string(),
                    last_error: "".to_string(),
                },
            ))
        }

        async fn attach_vm_nic(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::AttachVmNicRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::AttachVmNicResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn detach_vm_nic(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::DetachVmNicRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn set_firewall_policy(
            &self,
            req: Request<chv_nwd_api::chv_nwd_api::SetFirewallPolicyRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            let inner = req.into_inner();
            let policy_json = inner.policy.map(|p| p.policy_json).unwrap_or_default();
            self.tracker
                .firewall_calls
                .lock()
                .unwrap()
                .push((inner.network_id, policy_json));
            if let Some((error_code, human_summary)) = self.firewall_failure.lock().unwrap().take()
            {
                return Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
                    status: "error".to_string(),
                    error_code,
                    human_summary,
                }));
            }
            Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
                status: "ok".to_string(),
                error_code: "".to_string(),
                human_summary: "".to_string(),
            }))
        }

        async fn set_nat_policy(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::SetNatPolicyRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn ensure_dhcp_scope(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::EnsureDhcpScopeRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn ensure_dns_scope(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::EnsureDnsScopeRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn expose_service(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::ExposeServiceRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn withdraw_service_exposure(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::WithdrawServiceExposureRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn update_overlay(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::UpdateOverlayRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::UpdateOverlayResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn update_security_policy(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::SecurityPolicy>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::UpdateSecurityPolicyResponse>, Status>
        {
            Err(Status::unimplemented(""))
        }

        async fn update_rate_limit(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::RateLimitPolicy>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::UpdateRateLimitResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn get_overlay_status(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::GetOverlayStatusRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::OverlayStatus>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn get_fabric_identity(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::GetFabricIdentityRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::FabricIdentityResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn send_gratuitous_arp(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::SendGratuitousArpRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::SendGratuitousArpResponse>, Status> {
            Err(Status::unimplemented(""))
        }
    }

    /// Drives `apply_network_desired_state` (the legacy-mode RPC; it fails
    /// closed in core-managed mode) against a recording mock nwd and returns
    /// what was dispatched, keyed by the spec's `firewall_rules` JSON.
    async fn apply_network_with_rules(firewall_rules: &str) -> (NetworkPolicyTracker, bool) {
        let dir = tempfile::tempdir().unwrap();
        let nwd_socket = dir.path().join("nwd.sock");
        let tracker = NetworkPolicyTracker::default();

        {
            let tracker = tracker.clone();
            let uds = tokio::net::UnixListener::bind(&nwd_socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                            MockNetworkPolicyNwd {
                                tracker,
                                firewall_failure: Arc::new(std::sync::Mutex::new(None)),
                            },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        // No startup race: the Unix listener is bound (listen() done)
        // before the server task is spawned, so connect() succeeds via
        // the kernel backlog even before the task accepts.

        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            std::path::PathBuf::from("/run/chv/stord/api.sock"),
            nwd_socket,
            None,
            dir.path().to_path_buf(),
        );

        let req = proto::ApplyNetworkDesiredStateRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            network_id: "net-1".to_string(),
            fragment: Some(proto::DesiredStateFragment {
                id: "net-1".to_string(),
                kind: "network".to_string(),
                generation: "1".to_string(),
                spec_json: format!(r#"{{"cidr":"10.0.0.0/24","firewall_rules":{firewall_rules}}}"#)
                    .into_bytes(),
                policy_json: vec![],
                updated_at: "".to_string(),
                updated_by: "".to_string(),
            }),
        };
        let resp = proto::reconcile_service_server::ReconcileService::apply_network_desired_state(
            &server,
            Request::new(req),
        )
        .await;
        (tracker, resp.is_ok())
    }

    #[tokio::test]
    async fn apply_network_desired_state_does_not_dispatch_empty_firewall_ruleset() {
        // #360 pin: a semantically empty firewall_rules in the legacy
        // apply_network_desired_state path must NOT reach nwd's
        // set_firewall_policy — nwd's engine engages default-deny even for
        // an empty ruleset, which would cut the network's guests off
        // entirely (including DHCP). The topology ensure is asserted
        // alongside so the skip can never pass vacuously (e.g. because the
        // RPC aborted before reaching nwd).
        let (tracker, acked) = apply_network_with_rules("[]").await;
        assert!(acked);
        // The RPC reached nwd and ensured net-1's topology...
        assert_eq!(
            tracker.ensured_networks.lock().unwrap().as_slice(),
            ["net-1"]
        );
        // ...but no firewall policy was dispatched for it.
        assert!(
            tracker.firewall_calls.lock().unwrap().is_empty(),
            "an empty ruleset must never be dispatched to nwd's set_firewall_policy"
        );
    }

    #[tokio::test]
    async fn apply_network_desired_state_still_dispatches_non_empty_firewall_ruleset() {
        // The #360 guard must not over-fire: a real ruleset keeps flowing
        // to nwd byte-identically (same network, same serialized policy).
        let rules = r#"[{"direction":"ingress","action":"accept","protocol":"icmp"}]"#;
        let (tracker, acked) = apply_network_with_rules(rules).await;
        assert!(acked);
        assert_eq!(
            tracker.ensured_networks.lock().unwrap().as_slice(),
            ["net-1"]
        );
        let firewall_calls = tracker.firewall_calls.lock().unwrap();
        assert_eq!(
            firewall_calls.len(),
            1,
            "a non-empty ruleset must still be dispatched exactly once"
        );
        assert_eq!(firewall_calls[0].0, "net-1");
        assert_eq!(
            firewall_calls[0].1,
            serde_json::to_vec(&serde_json::json!([{
                "direction": "ingress",
                "action": "accept",
                "protocol": "icmp"
            }]))
            .unwrap()
        );
    }

    /// Drives the #355 carrier (`apply_network_policy`) against a
    /// recording mock nwd and returns the tracker plus the raw tonic
    /// result, so tests can pin both the applied bytes and the
    /// boundary failures. `core_managed` constructs the server with a
    /// (disconnected) core authority — the M2.2b carve-out pin: unlike
    /// every sibling nwd-side-effect RPC, the policy carrier must NOT
    /// refuse in core-managed mode.
    async fn apply_network_policy_with_rules(
        firewall_rules: &[u8],
        core_managed: bool,
        nwd_rejects_with: Option<(String, String)>,
    ) -> (
        NetworkPolicyTracker,
        Result<Response<proto::AckResponse>, Status>,
    ) {
        let (_dir, tracker, server) = policy_carrier_harness(core_managed, nwd_rejects_with).await;
        let result = drive_apply_network_policy(&server, firewall_rules, "7").await;
        (tracker, result)
    }

    /// Builds the #355 PR 3 carrier harness: a recording mock nwd on a
    /// temp socket plus an AgentServer wired to it. The DP7 fence tests
    /// reuse the SAME server across multiple requests — the fence is
    /// server state. The returned `TempDir` owns the socket; bind it
    /// (`_dir`) for the test's duration.
    async fn policy_carrier_harness(
        core_managed: bool,
        nwd_rejects_with: Option<(String, String)>,
    ) -> (tempfile::TempDir, NetworkPolicyTracker, AgentServer) {
        let dir = tempfile::tempdir().unwrap();
        let nwd_socket = dir.path().join("nwd.sock");
        let tracker = NetworkPolicyTracker::default();

        {
            let tracker = tracker.clone();
            let uds = tokio::net::UnixListener::bind(&nwd_socket).unwrap();
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                            MockNetworkPolicyNwd {
                                tracker,
                                firewall_failure: Arc::new(std::sync::Mutex::new(nwd_rejects_with)),
                            },
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let mut server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            std::path::PathBuf::from("/run/chv/stord/api.sock"),
            nwd_socket,
            None,
            dir.path().to_path_buf(),
        );
        if core_managed {
            server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
        }
        (dir, tracker, server)
    }

    /// One `apply_network_policy` request against `server`, with a
    /// controllable DP7 generation (`desired_state_version`).
    async fn drive_apply_network_policy(
        server: &AgentServer,
        firewall_rules: &[u8],
        generation: &str,
    ) -> Result<Response<proto::AckResponse>, Status> {
        let req = proto::ApplyNetworkPolicyRequest {
            meta: Some(test_meta(generation)),
            node_id: "node-1".to_string(),
            network_id: "net-1".to_string(),
            policy_json: firewall_rules.to_vec(),
        };
        proto::lifecycle_service_server::LifecycleService::apply_network_policy(
            server,
            Request::new(req),
        )
        .await
    }

    #[tokio::test]
    async fn apply_network_policy_applies_non_empty_ruleset() {
        // #355 PR 1 pin: the carrier threads the stored ruleset to
        // nwd's set_firewall_policy byte-identically, on the network
        // the request names.
        let rules = br#"[{"direction":"ingress","action":"accept","protocol":"icmp"}]"#;
        let (tracker, result) = apply_network_policy_with_rules(rules, false, None).await;
        let resp = result.expect("a valid ruleset must ack");
        let result_meta = resp.into_inner().result.expect("ack carries result meta");
        assert_eq!(result_meta.status, "ok");
        assert_eq!(result_meta.human_summary, "network policy applied");
        let firewall_calls = tracker.firewall_calls.lock().unwrap();
        assert_eq!(firewall_calls.len(), 1);
        assert_eq!(firewall_calls[0].0, "net-1");
        assert_eq!(firewall_calls[0].1, rules.to_vec());
    }

    #[tokio::test]
    async fn apply_network_policy_applies_the_dp4_baseline_for_empty_rulesets() {
        // DP4 (ruled 2026-10-08, #355 PR 3): `[]` is no longer a skip —
        // it means "no user rules" and the shared BASELINE (DHCP
        // UDP 67/68, DNS UDP/TCP 53) applies on top of default-deny,
        // replacing the #360 never-apply cutoff. The applied bytes are
        // the shared module's baseline verbatim, so every producer
        // (orchestrator arm, direct RPC caller) feeds nwd the same
        // policy.
        let (tracker, result) = apply_network_policy_with_rules(b"[]", false, None).await;
        let resp = result.expect("an empty ruleset must still ack ok (baseline, not a failure)");
        let result_meta = resp.into_inner().result.expect("ack carries result meta");
        assert_eq!(result_meta.status, "ok");
        assert_eq!(result_meta.human_summary, "network policy applied");
        let baseline = chv_common::firewall::baseline_policy_json();
        let firewall_calls = tracker.firewall_calls.lock().unwrap();
        assert_eq!(
            firewall_calls.len(),
            1,
            "an empty ruleset dispatches the baseline to nwd"
        );
        assert_eq!(firewall_calls[0].0, "net-1");
        assert_eq!(
            firewall_calls[0].1,
            baseline.into_bytes(),
            "the applied bytes are the shared DP4 baseline verbatim"
        );
    }

    #[tokio::test]
    async fn apply_network_policy_noops_stale_generations() {
        // DP7 (#355 PR 3): a dispatch whose generation is BELOW the
        // last applied generation for the network is an idempotent
        // no-op — an out-of-order fan-out result or an older
        // operation's retry must never regress a newer policy. The
        // generation is compared NUMERICALLY (never string-wise).
        let (_dir, tracker, server) = policy_carrier_harness(false, None).await;
        let rules = br#"[{"direction":"inbound","action":"accept","protocol":"icmp"}]"#;

        // Generation 10 applies (fresh fence).
        let resp = drive_apply_network_policy(&server, rules, "10")
            .await
            .expect("generation 10 must apply");
        assert_eq!(
            resp.into_inner().result.unwrap().human_summary,
            "network policy applied"
        );

        // Generation 9 — numerically lower, LEXICOGRAPHICALLY higher
        // ("9" > "10" as a string) — must no-op without touching nwd.
        let resp = drive_apply_network_policy(&server, rules, "9")
            .await
            .expect("a stale dispatch acks ok (idempotent no-op, not a failure)");
        let meta = resp.into_inner().result.unwrap();
        assert_eq!(meta.status, "ok");
        assert!(
            meta.human_summary.contains("stale"),
            "the ack names the fence: {}",
            meta.human_summary
        );

        // Generation 10 again (equal) re-applies idempotently (nwd's
        // apply is idempotent; the fence only blocks REGRESSION).
        let resp = drive_apply_network_policy(&server, rules, "10")
            .await
            .expect("an equal generation re-applies");
        assert_eq!(
            resp.into_inner().result.unwrap().human_summary,
            "network policy applied"
        );

        // Generation 11 applies (advance).
        let resp = drive_apply_network_policy(&server, rules, "11")
            .await
            .expect("a newer generation applies");
        assert_eq!(
            resp.into_inner().result.unwrap().human_summary,
            "network policy applied"
        );

        let firewall_calls = tracker.firewall_calls.lock().unwrap();
        assert_eq!(
            firewall_calls.len(),
            3,
            "exactly the non-stale dispatches reached nwd (10, 10, 11): {firewall_calls:?}"
        );
    }

    #[tokio::test]
    async fn apply_network_policy_concurrent_dispatches_cannot_regress_the_fence() {
        // The round-1 fold's raison d'être, pinned: two concurrent
        // dispatches to the SAME network both read the old fence mark
        // (the guard lock is dropped across the awaited nwd apply), so
        // a plain insert would let whichever apply finishes LAST —
        // possibly the older generation — rewrite the high-water mark.
        // The advance is monotonic (strictly-bigger only): whichever
        // order the applies complete in, the fence ends at the max.
        let (_dir, tracker, server) = policy_carrier_harness(false, None).await;
        let rules = br#"[{"direction":"inbound","action":"accept","protocol":"icmp"}]"#;

        let (newer, older) = tokio::join!(
            drive_apply_network_policy(&server, rules, "8"),
            drive_apply_network_policy(&server, rules, "7"),
        );
        newer.expect("the newer generation applies");
        older.expect("the concurrent older dispatch acks (applies or no-ops, never fails)");

        // Whichever landed, a subsequent stale dispatch must no-op:
        // the fence must read 8, never 7.
        let resp = drive_apply_network_policy(&server, rules, "7")
            .await
            .expect("the stale re-dispatch acks ok");
        let meta = resp.into_inner().result.unwrap();
        assert_eq!(meta.status, "ok");
        assert!(
            meta.human_summary.contains("stale"),
            "generation 7 must be fenced out (the high-water mark is 8, not 7): {}",
            meta.human_summary
        );
        assert!(
            tracker.firewall_calls.lock().unwrap().len() <= 3,
            "sanity: at most the two concurrent applies plus the fenced no-op's zero"
        );
    }

    #[tokio::test]
    async fn apply_network_policy_failed_apply_does_not_advance_the_fence() {
        // DP7's failure half: the fence advances ONLY on a successful
        // nwd apply. A refused generation 10 must not block a
        // subsequent generation 9 (which still matches the last
        // applied state) — the refusal surfaces, the fence stays.
        let (_dir, tracker, server) = policy_carrier_harness(
            false,
            Some((
                "policy_engine_failure".to_string(),
                "engine refused".to_string(),
            )),
        )
        .await;
        let rules = br#"[{"direction":"inbound","action":"accept","protocol":"icmp"}]"#;

        let err = drive_apply_network_policy(&server, rules, "10")
            .await
            .expect_err("the nwd refusal must surface (never a false ack)");
        assert_eq!(err.code(), tonic::Code::Internal);

        // Generation 9 still applies: the failed 10 never became the
        // fence.
        let resp = drive_apply_network_policy(&server, rules, "9")
            .await
            .expect("generation 9 applies after 10's refusal");
        assert_eq!(
            resp.into_inner().result.unwrap().human_summary,
            "network policy applied"
        );
        // Both calls reached nwd (the mock records the refused one
        // too); the pin is the FENCE behavior, not the call count.
        assert_eq!(
            tracker.firewall_calls.lock().unwrap().len(),
            2,
            "the refused generation-10 apply and the successful generation-9 apply"
        );
    }

    #[tokio::test]
    async fn apply_network_policy_rejects_non_numeric_generation() {
        // DP7 fail-closed: `desired_state_version` must parse as a
        // numeric generation — the carrier sends the NDS generation.
        // A non-numeric version is a buggy peer and gets an
        // invalid_argument BEFORE any nwd call (never a string
        // comparison, never a silent apply).
        let (_dir, tracker, server) = policy_carrier_harness(false, None).await;
        let err = drive_apply_network_policy(&server, b"[]", "policy-abc")
            .await
            .expect_err("a non-numeric generation must fail closed");
        assert_eq!(err.code(), tonic::Code::InvalidArgument);
        assert!(
            tracker.firewall_calls.lock().unwrap().is_empty(),
            "a rejected generation must never reach nwd"
        );
    }

    #[tokio::test]
    async fn apply_network_policy_rejects_unsafe_network_ids() {
        // The network id becomes the nft table name: a non-safe id must
        // fail closed at the node boundary before any nwd call.
        let dir = tempfile::tempdir().unwrap();
        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        let server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            std::path::PathBuf::from("/run/chv/stord/api.sock"),
            std::path::PathBuf::from("/nonexistent/nwd.sock"),
            None,
            dir.path().to_path_buf(),
        );
        let req = proto::ApplyNetworkPolicyRequest {
            meta: Some(test_meta("7")),
            node_id: "node-1".to_string(),
            network_id: "../../escape".to_string(),
            policy_json: b"[]".to_vec(),
        };
        let err = proto::lifecycle_service_server::LifecycleService::apply_network_policy(
            &server,
            Request::new(req),
        )
        .await
        .expect_err("an unsafe network id must be rejected");
        assert_eq!(err.code(), tonic::Code::InvalidArgument);
    }

    #[tokio::test]
    async fn apply_network_policy_rejects_malformed_policy_json() {
        // Fail closed BEFORE nwd (the M4.4 N7 class): malformed bytes
        // get an invalid_argument, never a silent drop or a pass-through.
        let (tracker, result) =
            apply_network_policy_with_rules(b"not json at all", false, None).await;
        let err = result.expect_err("malformed policy_json must fail closed");
        assert_eq!(err.code(), tonic::Code::InvalidArgument);
        assert!(
            tracker.firewall_calls.lock().unwrap().is_empty(),
            "malformed policy bytes must never reach nwd"
        );
    }

    #[tokio::test]
    async fn apply_network_policy_accepted_in_core_managed_mode() {
        // THE #355 M2.2b carve-out pin: with a core authority attached,
        // the policy carrier still applies — unlike every sibling
        // nwd-side-effect RPC (apply_network_desired_state,
        // create/delete_volume), which refuse with `unimplemented`.
        // Policy application already runs behind Core at VM attach; if
        // this test ever fails with `unsupported in core-managed mode`,
        // the deployed-mode dispatch leg is dead.
        let rules = br#"[{"direction":"ingress","action":"accept","protocol":"icmp"}]"#;
        let (tracker, result) = apply_network_policy_with_rules(rules, true, None).await;
        let resp = result.expect(
            "apply_network_policy must NOT refuse in core-managed mode (the #355 M2.2b carve-out)",
        );
        let result_meta = resp.into_inner().result.expect("ack carries result meta");
        assert_eq!(result_meta.status, "ok");
        let firewall_calls = tracker.firewall_calls.lock().unwrap();
        assert_eq!(firewall_calls.len(), 1);
        assert_eq!(firewall_calls[0].1, rules.to_vec());
    }

    #[tokio::test]
    async fn apply_network_policy_surfaces_nwd_rejection() {
        // #355 PR 1 review fold (the MUST-FIX): nwd reports semantic
        // refusals as a gRPC Ok wrapping an err_result — the
        // unreachable-topology `NotFound` shape here, exactly what a
        // stale target-set resolution (a VM placed but never
        // materialized, a topology torn down at last-detach) produces.
        // The carrier must FAIL the operation with the refusal
        // surfaced, never ack a false success — the #355 lie in task
        // form. The tracker proves the call reached nwd, so this
        // cannot pass vacuously.
        let rules = br#"[{"direction":"ingress","action":"accept","protocol":"icmp"}]"#;
        let (tracker, result) = apply_network_policy_with_rules(
            rules,
            false,
            Some((
                "NotFound".to_string(),
                "no topology for network net-1".to_string(),
            )),
        )
        .await;
        let err = result.expect_err("an nwd err_result must fail the carrier, not ack ok");
        assert_eq!(err.code(), tonic::Code::Internal);
        assert!(
            err.message().contains("NotFound"),
            "the nwd error code must ride the failure: {}",
            err.message()
        );
        assert!(
            err.message().contains("no topology for network net-1"),
            "the nwd human summary must ride the failure: {}",
            err.message()
        );
        // The apply reached nwd (the refusal is nwd's, not a
        // pre-flight abort)...
        let firewall_calls = tracker.firewall_calls.lock().unwrap();
        assert_eq!(firewall_calls.len(), 1);
        assert_eq!(firewall_calls[0].1, rules.to_vec());
    }

    #[tokio::test]
    async fn pause_and_resume_node_scheduling() {
        let server = test_server();
        let pause_req = proto::PauseNodeSchedulingRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
        };
        let resp = proto::lifecycle_service_server::LifecycleService::pause_node_scheduling(
            &server,
            Request::new(pause_req),
        )
        .await;
        assert!(resp.is_ok());
        assert_eq!(server.cache.lock().await.node_state, "Degraded");

        let resume_req = proto::ResumeNodeSchedulingRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
        };
        let resp = proto::lifecycle_service_server::LifecycleService::resume_node_scheduling(
            &server,
            Request::new(resume_req),
        )
        .await;
        assert!(resp.is_ok());
        assert_eq!(server.cache.lock().await.node_state, "TenantReady");
    }

    #[tokio::test]
    async fn drain_node_transitions_state() {
        let server = test_server();
        let req = proto::DrainNodeRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            allow_workload_stop: false,
        };
        let resp = proto::lifecycle_service_server::LifecycleService::drain_node(
            &server,
            Request::new(req),
        )
        .await;
        assert!(resp.is_ok());
        assert_eq!(server.cache.lock().await.node_state, "Draining");
    }

    #[tokio::test]
    async fn enter_and_exit_maintenance() {
        let server = test_server();
        let enter_req = proto::EnterMaintenanceRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            reason: "".to_string(),
            force: false,
        };
        let resp = proto::lifecycle_service_server::LifecycleService::enter_maintenance(
            &server,
            Request::new(enter_req),
        )
        .await;
        assert!(resp.is_ok());
        assert_eq!(server.cache.lock().await.node_state, "Maintenance");

        let exit_req = proto::ExitMaintenanceRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
        };
        let resp = proto::lifecycle_service_server::LifecycleService::exit_maintenance(
            &server,
            Request::new(exit_req),
        )
        .await;
        assert!(resp.is_ok());
        assert_eq!(server.cache.lock().await.node_state, "Bootstrapping");
    }

    /// Core-managed single-writer enforcement: every legacy VM/storage/network
    /// effector and desired-state write fails closed with `Unimplemented` when a
    /// Core authority is attached. The gate runs before the request body is
    /// inspected, so a degenerate request is sufficient to prove it.
    #[tokio::test]
    async fn core_managed_legacy_effectors_fail_closed() {
        let mut server = test_server();
        server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());

        // ReconcileService desired-state / network-lifecycle surface.
        // (apply_vm_desired_state is no longer a blanket refusal: since the
        // M2.5 dispatch shim it Core-routes generation-1 creates — its
        // fail-closed behavior is pinned by the dedicated shim tests.)
        let node = proto::reconcile_service_server::ReconcileService::apply_node_desired_state(
            &server,
            Request::new(proto::ApplyNodeDesiredStateRequest {
                node_id: "node-1".into(),
                ..Default::default()
            }),
        )
        .await;
        let net = proto::lifecycle_service_server::LifecycleService::start_network(
            &server,
            Request::new(proto::StartNetworkRequest {
                node_id: "node-1".into(),
                ..Default::default()
            }),
        )
        .await;
        for (name, result) in [("apply_node_desired_state", node), ("start_network", net)] {
            assert_eq!(
                result.unwrap_err().code(),
                tonic::Code::Unimplemented,
                "{name} must fail closed in core-managed mode"
            );
        }

        // Storage-plane effectors.
        let resize = proto::lifecycle_service_server::LifecycleService::resize_volume(
            &server,
            Request::new(proto::ResizeVolumeRequest {
                node_id: "node-1".into(),
                ..Default::default()
            }),
        )
        .await;
        // #513 DP7: the standalone volume-create carrier joins the
        // storage-plane fail-closed set (provisioning is a legacy-path
        // stord side effect behind Core's back).
        let create_vol = proto::lifecycle_service_server::LifecycleService::create_volume(
            &server,
            Request::new(proto::CreateVolumeRequest {
                node_id: "node-1".into(),
                ..Default::default()
            }),
        )
        .await;
        // E04 moved snapshot_volume (and clone_volume) onto the Core
        // journal path, and #1080 moved standalone data-volume delete onto
        // the Core journal too; they are no longer part of this fail-closed
        // legacy-effector set. Standalone create remains refused in
        // core-managed mode; dedicated tests pin the Core-accepted paths.
        for (name, result) in [("resize_volume", resize), ("create_volume", create_vol)] {
            assert_eq!(
                result.unwrap_err().code(),
                tonic::Code::Unimplemented,
                "{name} must fail closed in core-managed mode"
            );
        }

        // VM/hypervisor effectors.
        let pause = proto::lifecycle_service_server::LifecycleService::pause_vm(
            &server,
            Request::new(proto::PauseVmRequest {
                node_id: "node-1".into(),
                ..Default::default()
            }),
        )
        .await;
        let add_disk = proto::lifecycle_service_server::LifecycleService::add_disk(
            &server,
            Request::new(proto::AddDiskRequest {
                node_id: "node-1".into(),
                ..Default::default()
            }),
        )
        .await;
        let migrate = proto::lifecycle_service_server::LifecycleService::migrate_vm(
            &server,
            Request::new(proto::MigrateVmRequest {
                node_id: "node-1".into(),
                ..Default::default()
            }),
        )
        .await;
        let coredump = proto::lifecycle_service_server::LifecycleService::coredump_vm(
            &server,
            Request::new(proto::CoredumpVmRequest {
                node_id: "node-1".into(),
                ..Default::default()
            }),
        )
        .await;
        for (name, result) in [
            ("pause_vm", pause),
            ("add_disk", add_disk),
            ("migrate_vm", migrate),
            ("coredump_vm", coredump),
        ] {
            assert_eq!(
                result.unwrap_err().code(),
                tonic::Code::Unimplemented,
                "{name} must fail closed in core-managed mode"
            );
        }

        // NWD data-plane effectors.
        let overlay = proto::lifecycle_service_server::LifecycleService::update_overlay(
            &server,
            Request::new(proto::UpdateOverlayRequest {
                node_id: "node-1".into(),
                ..Default::default()
            }),
        )
        .await;
        let arp = proto::lifecycle_service_server::LifecycleService::send_gratuitous_arp(
            &server,
            Request::new(proto::SendGratuitousArpRequest {
                node_id: "node-1".into(),
                ..Default::default()
            }),
        )
        .await;
        for (name, result) in [("update_overlay", overlay), ("send_gratuitous_arp", arp)] {
            assert_eq!(
                result.unwrap_err().code(),
                tonic::Code::Unimplemented,
                "{name} must fail closed in core-managed mode"
            );
        }
    }

    /// The CP→nwd fabric plan mapping is the update_overlay relay's core:
    /// every field of a two-peer sample plan must survive the translation
    /// from `chv.controlplane.node.v1` to `chv.node.nwd.v1` (ADR-021 plan
    /// carriage).
    #[test]
    fn fabric_plan_mapping_preserves_all_fields() {
        let plan = proto::FabricPlan {
            fabric_domain_id: "fabric-domain-1".to_string(),
            local_host_id: "node-1".to_string(),
            local_fabric_ip: "100.100.0.1".to_string(),
            tenant_mtu: 1380,
            fabric_mtu: 1440,
            binding_generation: 3,
            plan_generation: 7,
            peers: vec![
                proto::FabricPeer {
                    node_id: "node-2".to_string(),
                    public_key: "wg-pub-node-2".to_string(),
                    underlay_endpoint: "10.0.0.2:65001".to_string(),
                    fabric_ip: "100.100.0.2".to_string(),
                },
                proto::FabricPeer {
                    node_id: "node-3".to_string(),
                    public_key: "wg-pub-node-3".to_string(),
                    underlay_endpoint: "10.0.0.3:65001".to_string(),
                    fabric_ip: "100.100.0.3".to_string(),
                },
            ],
        };
        let mapped = fabric_plan_to_nwd(&plan);
        assert_eq!(mapped.fabric_domain_id, "fabric-domain-1");
        assert_eq!(mapped.local_host_id, "node-1");
        assert_eq!(mapped.local_fabric_ip, "100.100.0.1");
        assert_eq!(mapped.tenant_mtu, 1380);
        assert_eq!(mapped.fabric_mtu, 1440);
        assert_eq!(mapped.binding_generation, 3);
        assert_eq!(mapped.plan_generation, 7);
        assert_eq!(mapped.peers.len(), 2);
        assert_eq!(mapped.peers[0].node_id, "node-2");
        assert_eq!(mapped.peers[0].public_key, "wg-pub-node-2");
        assert_eq!(mapped.peers[0].underlay_endpoint, "10.0.0.2:65001");
        assert_eq!(mapped.peers[0].fabric_ip, "100.100.0.2");
        assert_eq!(mapped.peers[1].node_id, "node-3");
        assert_eq!(mapped.peers[1].public_key, "wg-pub-node-3");
        assert_eq!(mapped.peers[1].underlay_endpoint, "10.0.0.3:65001");
        assert_eq!(mapped.peers[1].fabric_ip, "100.100.0.3");
    }

    /// Positive-path update_overlay relay (legacy mode): the CP fabric plan
    /// must reach nwd field-by-field, including the full peer set, and the
    /// agent must acknowledge the operation.
    #[tokio::test]
    async fn update_overlay_relays_fabric_plan_to_nwd() {
        use crate::daemon_clients::fabric_test_support::{FabricNwdCalls, MockFabricNwd};

        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("nwd.sock");

        let calls = std::sync::Arc::new(FabricNwdCalls::default());
        {
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            let service = MockFabricNwd {
                calls: calls.clone(),
                public_key: String::new(),
                underlay_mtu: 0,
                identity_error: false,
            };
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                            service,
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            std::path::PathBuf::from("/run/chv/stord/api.sock"),
            socket,
            None,
            dir.path().to_path_buf(),
        );

        let req = proto::UpdateOverlayRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            network_id: "net-1".to_string(),
            vni: 42,
            vtep_endpoints: vec![],
            fdb_entries: vec![],
            fabric: Some(proto::FabricPlan {
                fabric_domain_id: "fabric-domain-1".to_string(),
                local_host_id: "node-1".to_string(),
                local_fabric_ip: "100.100.0.1".to_string(),
                tenant_mtu: 1380,
                fabric_mtu: 1440,
                binding_generation: 3,
                plan_generation: 7,
                peers: vec![
                    proto::FabricPeer {
                        node_id: "node-2".to_string(),
                        public_key: "wg-pub-node-2".to_string(),
                        underlay_endpoint: "10.0.0.2:65001".to_string(),
                        fabric_ip: "100.100.0.2".to_string(),
                    },
                    proto::FabricPeer {
                        node_id: "node-3".to_string(),
                        public_key: "wg-pub-node-3".to_string(),
                        underlay_endpoint: "10.0.0.3:65001".to_string(),
                        fabric_ip: "100.100.0.3".to_string(),
                    },
                ],
            }),
        };
        let resp = proto::lifecycle_service_server::LifecycleService::update_overlay(
            &server,
            Request::new(req),
        )
        .await;
        assert!(resp.is_ok());

        let recorded = calls.overlay_fabrics.lock().unwrap();
        assert_eq!(recorded.len(), 1, "nwd must receive exactly one plan");
        let plan = &recorded[0];
        assert_eq!(plan.fabric_domain_id, "fabric-domain-1");
        assert_eq!(plan.local_host_id, "node-1");
        assert_eq!(plan.local_fabric_ip, "100.100.0.1");
        assert_eq!(plan.tenant_mtu, 1380);
        assert_eq!(plan.fabric_mtu, 1440);
        assert_eq!(plan.binding_generation, 3);
        assert_eq!(plan.plan_generation, 7);
        assert_eq!(plan.peers.len(), 2);
        assert_eq!(plan.peers[0].node_id, "node-2");
        assert_eq!(plan.peers[0].public_key, "wg-pub-node-2");
        assert_eq!(plan.peers[0].underlay_endpoint, "10.0.0.2:65001");
        assert_eq!(plan.peers[0].fabric_ip, "100.100.0.2");
        assert_eq!(plan.peers[1].node_id, "node-3");
        assert_eq!(plan.peers[1].public_key, "wg-pub-node-3");
        assert_eq!(plan.peers[1].underlay_endpoint, "10.0.0.3:65001");
        assert_eq!(plan.peers[1].fabric_ip, "100.100.0.3");
    }

    /// An overlay update without a fabric plan relays `fabric: None` —
    /// legacy VXLAN-only updates keep taking the non-fabric nwd path.
    #[tokio::test]
    async fn update_overlay_without_fabric_relays_none() {
        use crate::daemon_clients::fabric_test_support::{FabricNwdCalls, MockFabricNwd};

        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("nwd.sock");

        let calls = std::sync::Arc::new(FabricNwdCalls::default());
        {
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            let service = MockFabricNwd {
                calls: calls.clone(),
                public_key: String::new(),
                underlay_mtu: 0,
                identity_error: false,
            };
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                            service,
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let mut cache = NodeCache::new("node-1");
        cache.node_state = crate::state_machine::NodeState::TenantReady
            .as_str()
            .to_string();
        cache.connectivity_state = crate::connectivity::ConnectivityState::Connected;
        let server = AgentServer::new(
            Arc::new(tokio::sync::Mutex::new(cache)),
            VmRuntime::new(Arc::new(MockCloudHypervisorAdapter::default())),
            std::path::PathBuf::from("/run/chv/stord/api.sock"),
            socket,
            None,
            dir.path().to_path_buf(),
        );

        let req = proto::UpdateOverlayRequest {
            meta: Some(test_meta("1")),
            node_id: "node-1".to_string(),
            network_id: "net-1".to_string(),
            vni: 42,
            vtep_endpoints: vec![proto::VtepEndpoint {
                node_id: "node-2".to_string(),
                vtep_ip: "10.0.0.2".to_string(),
                vtep_port: 4789,
            }],
            fdb_entries: vec![],
            fabric: None,
        };
        let resp = proto::lifecycle_service_server::LifecycleService::update_overlay(
            &server,
            Request::new(req),
        )
        .await;
        assert!(resp.is_ok());

        let recorded = calls.overlay_fabrics.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0], chv_nwd_api::chv_nwd_api::FabricPlan::default());
    }

    /// The five Core-routed lifecycle handlers must NOT be gated: with an
    /// authority attached they enter the Core-routing branch and fail with a
    /// transport/operation error (here, the disconnected handle), never
    /// `Unimplemented`. This guards against an over-broad gate breaking the
    /// control plane's core-managed lifecycle path.
    #[tokio::test]
    async fn core_managed_routed_lifecycle_is_not_unimplemented() {
        let mut server = test_server();
        server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
        let create = proto::lifecycle_service_server::LifecycleService::create_vm(
            &server,
            Request::new(proto::CreateVmRequest::default()),
        )
        .await;
        let start = proto::lifecycle_service_server::LifecycleService::start_vm(
            &server,
            Request::new(proto::StartVmRequest::default()),
        )
        .await;
        let desired = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(proto::ApplyVmDesiredStateRequest::default()),
        )
        .await;
        for (name, result) in [
            ("create_vm", create),
            ("start_vm", start),
            ("apply_vm_desired_state", desired),
        ] {
            let err = result.unwrap_err();
            assert_ne!(
                err.code(),
                tonic::Code::Unimplemented,
                "{name} must stay core-routed (not gated) in core-managed mode"
            );
        }
    }

    /// The inspect-required resolution egress is the inverse gate: it only
    /// exists in core-managed mode and must fail closed (`Unimplemented`) for
    /// legacy-only agents.
    #[tokio::test]
    async fn legacy_mode_resolve_inspect_required_fails_closed() {
        let server = test_server();
        let resp =
            proto::lifecycle_service_server::LifecycleService::resolve_inspect_required_operation(
                &server,
                Request::new(proto::ResolveInspectRequiredOperationRequest::default()),
            )
            .await;
        assert_eq!(
            resp.unwrap_err().code(),
            tonic::Code::Unimplemented,
            "resolve_inspect_required_operation must fail closed in legacy-only mode"
        );
    }

    /// The resolution egress parses its payload strictly before touching the
    /// authority: unknown dispositions, empty notes, and empty identifiers
    /// are `InvalidArgument`, never a guessed resolution. A well-formed
    /// request reaches the authority instead of being rejected locally.
    #[tokio::test]
    async fn resolve_inspect_required_validates_payload_strictly() {
        let mut server = test_server();
        server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
        let request = |vm_id: &str, operation_id: &str, disposition: &str, note: &str| {
            proto::ResolveInspectRequiredOperationRequest {
                meta: Some(test_meta("9")),
                vm_id: vm_id.to_string(),
                operation_id: operation_id.to_string(),
                disposition: disposition.to_string(),
                note: note.to_string(),
            }
        };
        for (label, req) in [
            (
                "unknown disposition",
                request("vm-1", "op-1", "maybe", "operator inspected"),
            ),
            ("empty note", request("vm-1", "op-1", "succeeded", "   ")),
            (
                "oversized note",
                request("vm-1", "op-1", "succeeded", &"a".repeat(8_001)),
            ),
            (
                "control characters in note",
                request(
                    "vm-1",
                    "op-1",
                    "succeeded",
                    "operator inspected\nsecond line",
                ),
            ),
            (
                "control characters in vm_id",
                request("vm-1\nforged", "op-1", "succeeded", "operator inspected"),
            ),
            (
                "empty operation_id",
                request("vm-1", "", "failed", "operator inspected"),
            ),
        ] {
            let resp =
                proto::lifecycle_service_server::LifecycleService::resolve_inspect_required_operation(
                    &server,
                    Request::new(req),
                )
                .await;
            assert_eq!(
                resp.unwrap_err().code(),
                tonic::Code::InvalidArgument,
                "{label} must be rejected before the authority is touched"
            );
        }
        let resp =
            proto::lifecycle_service_server::LifecycleService::resolve_inspect_required_operation(
                &server,
                Request::new(request("vm-1", "op-1", "failed", "operator inspected")),
            )
            .await;
        let err = resp.unwrap_err();
        assert_ne!(
            err.code(),
            tonic::Code::InvalidArgument,
            "well-formed resolve requests must reach the authority"
        );
        assert_ne!(
            err.code(),
            tonic::Code::Unimplemented,
            "resolve must stay core-routed in core-managed mode"
        );
        // `vm_id` is informational and volume-subject operations have no VM
        // identity, so emptiness is not a local parse error; the subject
        // check is what binds a VM operation to its id.
        let resp =
            proto::lifecycle_service_server::LifecycleService::resolve_inspect_required_operation(
                &server,
                Request::new(request("", "op-1", "failed", "operator inspected")),
            )
            .await;
        let err = resp.unwrap_err();
        assert_ne!(
            err.code(),
            tonic::Code::InvalidArgument,
            "an empty informational vm_id must not be rejected locally"
        );
    }

    /// A volume-subject operation has no VM identity, but the operator must
    /// still be able to resolve it: `operation_id` is authoritative and the
    /// proto marks `vm_id` informational. Refusing volume subjects would
    /// strand the operation (and the source/target volume locks) forever.
    #[tokio::test]
    async fn resolve_inspect_required_accepts_volume_subject() {
        let (server, authority, _dir, join) = shim_server().await;
        let operation_id = cellhv_core_types::OperationId::new("op-volume-resolve").unwrap();
        authority
            .submit(cellhv_core_operations::SubmitMutation {
                operation_id: operation_id.clone(),
                idempotency_scope: "resolve-tests".to_owned(),
                idempotency_key: cellhv_core_types::IdempotencyKey::new("volume-resolve").unwrap(),
                expected_vm_version: None,
                metadata: cellhv_core_types::OperationRequestMetadata {
                    requested_by: "test-requester".to_owned(),
                    external_operation_id: "external-resolve".to_owned(),
                    request_unix_ms: 1,
                    legacy_generation: None,
                },
                command: cellhv_core_operations::MutationCommand::CloneVolume {
                    source_volume_id: cellhv_core_types::VolumeId::new("vol-source").unwrap(),
                    target_volume_id: cellhv_core_types::VolumeId::new("vol-target").unwrap(),
                    snapshot_name: "snap-resolve".to_owned(),
                    source_generation: cellhv_core_types::ResourceVersion::ONE,
                },
            })
            .await
            .unwrap();
        let token = cellhv_core_operations::AttemptToken::new("attempt-volume-resolve").unwrap();
        let execution = authority.execution_handle();
        assert!(matches!(
            execution
                .claim_attempt(operation_id.clone(), token)
                .await
                .unwrap(),
            cellhv_core_operations::ClaimResult::Acquired(_)
        ));
        execution
            .mark_operation_abandoned(operation_id.clone(), "ambiguous".to_owned())
            .await
            .unwrap();

        let resp =
            proto::lifecycle_service_server::LifecycleService::resolve_inspect_required_operation(
                &server,
                Request::new(proto::ResolveInspectRequiredOperationRequest {
                    meta: Some(test_meta("9")),
                    // No VM identity: the subject is the clone's volumes.
                    vm_id: String::new(),
                    operation_id: operation_id.as_str().to_string(),
                    disposition: "failed".to_string(),
                    note: "operator verified the clone never started".to_string(),
                }),
            )
            .await
            .expect("a volume-subject operation must be resolvable by operation id");
        assert_eq!(resp.into_inner().result.unwrap().status, "ok");
        assert_eq!(
            authority
                .operation(operation_id)
                .await
                .unwrap()
                .operation
                .status,
            cellhv_core_types::OperationStatus::Failed
        );

        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    /// A VM-subject operation still requires the matching identity: an empty
    /// or mismatched `vm_id` is `InvalidArgument`, even though emptiness is
    /// accepted for volume subjects. `operation_id` is authoritative, but a
    /// wrong VM id is an anti-misattribution guard, not a wildcard.
    #[tokio::test]
    async fn resolve_inspect_required_rejects_wrong_vm_id_for_vm_subject() {
        let (server, authority, _dir, join) = shim_server().await;
        let vm_id = cellhv_core_types::VmId::new("vm-resolve-subject").unwrap();
        let operation_id = cellhv_core_types::OperationId::new("op-vm-resolve").unwrap();
        authority
            .submit(cellhv_core_operations::SubmitMutation {
                operation_id: operation_id.clone(),
                idempotency_scope: "resolve-tests".to_owned(),
                idempotency_key: cellhv_core_types::IdempotencyKey::new("vm-resolve").unwrap(),
                expected_vm_version: Some(cellhv_core_types::ResourceVersion::ONE),
                metadata: cellhv_core_types::OperationRequestMetadata {
                    requested_by: "test-requester".to_owned(),
                    external_operation_id: "external-resolve".to_owned(),
                    request_unix_ms: 1,
                    legacy_generation: None,
                },
                command: cellhv_core_operations::MutationCommand::CreateVm {
                    definition: cellhv_core_types::VmDefinition {
                        id: vm_id.clone(),
                        name: "vm-resolve-subject".to_owned(),
                        boot: cellhv_core_types::BootSpec::new("/kernel").unwrap(),
                        compute: cellhv_core_types::ComputeSpec::new(2, 1024).unwrap(),
                        storage: vec![],
                        networks: vec![],
                        requested_power_state: cellhv_core_types::RequestedPowerState::Stopped,
                        observed_power_state: cellhv_core_types::ObservedPowerState::Unknown,
                        resource_version: cellhv_core_types::ResourceVersion::ONE,
                        cloud_init_userdata: None,
                        hypervisor_tuning: None,
                        vsock: None,
                    },
                },
            })
            .await
            .unwrap();
        let token = cellhv_core_operations::AttemptToken::new("attempt-vm-resolve").unwrap();
        let execution = authority.execution_handle();
        assert!(matches!(
            execution
                .claim_attempt(operation_id.clone(), token)
                .await
                .unwrap(),
            cellhv_core_operations::ClaimResult::Acquired(_)
        ));
        execution
            .mark_operation_abandoned(operation_id.clone(), "ambiguous".to_owned())
            .await
            .unwrap();

        for (label, wrong_vm_id) in [("empty", ""), ("mismatched", "vm-other")] {
            let resp =
                proto::lifecycle_service_server::LifecycleService::resolve_inspect_required_operation(
                    &server,
                    Request::new(proto::ResolveInspectRequiredOperationRequest {
                        meta: Some(test_meta("9")),
                        vm_id: wrong_vm_id.to_string(),
                        operation_id: operation_id.as_str().to_string(),
                        disposition: "failed".to_string(),
                        note: "operator verified the VM never started".to_string(),
                    }),
                )
                .await;
            assert_eq!(
                resp.unwrap_err().code(),
                tonic::Code::InvalidArgument,
                "{label} vm_id must be rejected for a VM-subject operation"
            );
        }

        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    /// The audit identity is payload too: a resolution without a
    /// `requested_by` identity — blank, or carrying control characters that
    /// could inject into the single-line audit record — must be rejected
    /// before the authority is touched.
    #[tokio::test]
    async fn resolve_inspect_required_requires_audit_identity() {
        let mut server = test_server();
        server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
        let base = || proto::ResolveInspectRequiredOperationRequest {
            meta: Some(test_meta("9")),
            vm_id: "vm-1".to_string(),
            operation_id: "op-1".to_string(),
            disposition: "succeeded".to_string(),
            note: "operator inspected".to_string(),
        };
        for (label, requested_by) in [
            ("blank requested_by", "   "),
            ("control characters", "cp\ninjected"),
        ] {
            let mut req = base();
            req.meta.as_mut().unwrap().requested_by = requested_by.to_string();
            let resp = proto::lifecycle_service_server::LifecycleService::resolve_inspect_required_operation(
                &server,
                Request::new(req),
            )
            .await;
            assert_eq!(
                resp.unwrap_err().code(),
                tonic::Code::InvalidArgument,
                "{label} must be rejected before the authority is touched"
            );
        }
    }

    /// End-to-end with a real authority over a real journal: the
    /// core-routed lifecycle handlers must surface a VM unknown to the core
    /// journal as `not_found` — the expected-version probe must never guess
    /// version 1 for a phantom VM.
    #[tokio::test]
    async fn core_routed_lifecycle_maps_unknown_vm_to_not_found() {
        let dir = tempfile::tempdir().unwrap();
        // The store requires the fresh Core parent to be an euid-owned 0700
        // directory; tempdir's mode depends on the host umask, so pin it
        // explicitly (same pattern as the cellhv-core-store test suite).
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let host = cellhv_core_types::HostIdentity {
            id: cellhv_core_types::HostId::new("agent-server-test-host").unwrap(),
            resource_version: cellhv_core_types::ResourceVersion::ONE,
        };
        let service = cellhv_core_operations::OperationService::create_new(
            &dir.path().join("core.db"),
            &host,
        )
        .unwrap();
        let (authority, join) = cellhv_core_operations::AuthorityActor::spawn(service, 16).unwrap();
        let mut server = test_server();
        server.core_authority = Some(authority.clone());
        let resp = proto::lifecycle_service_server::LifecycleService::start_vm(
            &server,
            Request::new(proto::StartVmRequest {
                meta: Some(test_meta("9")),
                node_id: "node-1".to_string(),
                vm_id: "vm-unknown".to_string(),
            }),
        )
        .await;
        assert_eq!(
            resp.unwrap_err().code(),
            tonic::Code::NotFound,
            "unknown VM must surface as not_found, never a guessed version-1 CAS"
        );
        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    /// E04: in core-managed mode the three snapshot/clone RPCs journal Core
    /// commands (volume-subject for volume snapshot/clone, VM-subject for a
    /// VM snapshot) instead of running a legacy side channel. No stord or
    /// hypervisor call happens in the handler — the executor owns it.
    #[tokio::test]
    async fn core_routed_snapshot_and_clone_journal_core_commands() {
        let (server, authority, _dir, join) = shim_server().await;

        let snapshot = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
            &server,
            Request::new(proto::SnapshotVolumeRequest {
                meta: Some(lifecycle_meta("op-e04-snapshot", "3")),
                node_id: "node-1".to_string(),
                volume_id: "vol-e04".to_string(),
                snapshot_name: "snap-1".to_string(),
            }),
        )
        .await
        .expect("core-managed volume snapshot must be accepted");
        assert_eq!(
            snapshot.into_inner().result.unwrap().status,
            chv_common::ACK_STATUS_IN_PROGRESS,
            "a journaled-but-unexecuted snapshot is in progress, never ok"
        );

        let clone = proto::lifecycle_service_server::LifecycleService::clone_volume(
            &server,
            Request::new(proto::CloneVolumeRequest {
                meta: Some(lifecycle_meta("op-e04-clone", "4")),
                node_id: "node-1".to_string(),
                source_volume_id: "vol-e04-src".to_string(),
                target_volume_id: "vol-e04-dst".to_string(),
            }),
        )
        .await
        .expect("core-managed clone must be accepted");
        assert_eq!(
            clone.into_inner().result.unwrap().status,
            chv_common::ACK_STATUS_IN_PROGRESS,
            "a journaled-but-unexecuted clone is in progress, never ok"
        );

        let vm_id = cellhv_core_types::VmId::new("vm-e04-snapshot").unwrap();
        authority
            .submit(cellhv_core_operations::SubmitMutation {
                operation_id: cellhv_core_types::OperationId::new("op-e04-create").unwrap(),
                idempotency_scope: "e04-handler-tests".to_owned(),
                idempotency_key: cellhv_core_types::IdempotencyKey::new("e04-create").unwrap(),
                expected_vm_version: Some(cellhv_core_types::ResourceVersion::ONE),
                metadata: cellhv_core_types::OperationRequestMetadata {
                    requested_by: "test-requester".to_owned(),
                    external_operation_id: "e04-create".to_owned(),
                    request_unix_ms: 1,
                    legacy_generation: None,
                },
                command: cellhv_core_operations::MutationCommand::CreateVm {
                    definition: cellhv_core_types::VmDefinition {
                        id: vm_id.clone(),
                        name: "vm-e04-snapshot".to_owned(),
                        boot: cellhv_core_types::BootSpec::new("/kernel").unwrap(),
                        compute: cellhv_core_types::ComputeSpec::new(2, 1024).unwrap(),
                        storage: vec![],
                        networks: vec![],
                        requested_power_state: cellhv_core_types::RequestedPowerState::Stopped,
                        observed_power_state: cellhv_core_types::ObservedPowerState::Unknown,
                        resource_version: cellhv_core_types::ResourceVersion::ONE,
                        cloud_init_userdata: None,
                        hypervisor_tuning: None,
                        vsock: None,
                    },
                },
            })
            .await
            .expect("VM create must journal");

        let vm_snapshot = proto::lifecycle_service_server::LifecycleService::snapshot_vm(
            &server,
            Request::new(proto::SnapshotVmRequest {
                meta: Some(lifecycle_meta("op-e04-vm-snapshot", "1")),
                node_id: "node-1".to_string(),
                vm_id: vm_id.as_str().to_string(),
                destination: "/var/lib/chv/snapshots/vm-e04-snapshot".to_string(),
            }),
        )
        .await
        .expect("core-managed VM snapshot must be accepted");
        assert_eq!(
            vm_snapshot.into_inner().result.unwrap().status,
            chv_common::ACK_STATUS_IN_PROGRESS,
            "a journaled-but-unexecuted VM snapshot is in progress, never ok"
        );

        let operations = authority.operations().await.unwrap();
        // The journal identity is derived from (node, subject, caller
        // operation id); the caller's own id rides as external metadata.
        let snapshot_id = crate::legacy_core_adapter::legacy_volume_operation_id(
            "node-1",
            &cellhv_core_types::VolumeId::new("vol-e04").unwrap(),
            "op-e04-snapshot",
        )
        .unwrap();
        let snapshot_entry = operations
            .iter()
            .find(|entry| entry.operation.id == snapshot_id)
            .expect("volume snapshot operation must be journaled");
        assert_eq!(
            snapshot_entry.operation.kind,
            cellhv_core_types::OperationKind::SnapshotVolume
        );
        assert_eq!(
            snapshot_entry.operation.subject,
            cellhv_core_types::OperationSubject::Volume(
                cellhv_core_types::VolumeId::new("vol-e04").unwrap()
            )
        );
        assert_eq!(
            snapshot_entry
                .request_metadata
                .as_ref()
                .expect("request metadata")
                .external_operation_id,
            "op-e04-snapshot"
        );
        let clone_id = crate::legacy_core_adapter::legacy_volume_operation_id(
            "node-1",
            &cellhv_core_types::VolumeId::new("vol-e04-dst").unwrap(),
            "op-e04-clone",
        )
        .unwrap();
        let clone_entry = operations
            .iter()
            .find(|entry| entry.operation.id == clone_id)
            .expect("clone operation must be journaled");
        assert_eq!(
            clone_entry.operation.kind,
            cellhv_core_types::OperationKind::CloneVolume
        );
        assert_eq!(
            clone_entry.operation.subject,
            cellhv_core_types::OperationSubject::Volume(
                cellhv_core_types::VolumeId::new("vol-e04-dst").unwrap()
            ),
            "a clone journals against its target volume"
        );
        let vm_snapshot_id =
            crate::legacy_core_adapter::legacy_operation_id("node-1", &vm_id, "op-e04-vm-snapshot")
                .unwrap();
        let vm_entry = operations
            .iter()
            .find(|entry| entry.operation.id == vm_snapshot_id)
            .expect("VM snapshot operation must be journaled");
        assert_eq!(
            vm_entry.operation.kind,
            cellhv_core_types::OperationKind::SnapshotVm
        );
        assert_eq!(
            vm_entry.operation.subject,
            cellhv_core_types::OperationSubject::Vm(vm_id.clone())
        );

        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    /// #1080: on a core-managed node a standalone data-volume delete is
    /// journaled as a volume-subject `DeleteVolume` Core operation carrying
    /// durable owner/kind/class provenance. The first ack is in progress, the
    /// read-only status RPC binds the same identity, and a replay after the
    /// executor terminalizes the row Succeeded is the only ack that reports ok.
    #[tokio::test]
    async fn core_routed_delete_volume_journals_with_provenance_and_replays_terminal_success() {
        let (server, authority, _dir, join) = shim_server().await;
        let request = || proto::DeleteVolumeRequest {
            meta: Some(lifecycle_meta("op-1080-delete", "8")),
            node_id: "node-1".to_string(),
            volume_id: "vol-1080-delete".to_string(),
            backend_class: "local".to_string(),
            volume_spec_json: Vec::new(),
            expected_generation: 7,
            owner_id: "u-operator".to_string(),
            volume_kind: "data".to_string(),
        };

        let first = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(request()),
        )
        .await
        .expect("core-managed volume delete must be accepted for journaling");
        assert_eq!(
            first.into_inner().result.unwrap().status,
            chv_common::ACK_STATUS_IN_PROGRESS,
            "submit alone is not success"
        );

        let operations = authority.operations().await.unwrap();
        let entry = operations
            .iter()
            .find(|entry| entry.operation.kind == cellhv_core_types::OperationKind::DeleteVolume)
            .expect("delete_volume must be journaled");
        assert_eq!(
            entry.operation.subject,
            cellhv_core_types::OperationSubject::Volume(
                cellhv_core_types::VolumeId::new("vol-1080-delete").unwrap()
            )
        );
        assert_eq!(
            entry
                .request_metadata
                .as_ref()
                .expect("request metadata")
                .external_operation_id,
            "op-1080-delete"
        );
        // F1: caller expected_generation (7) and dispatch target
        // meta.desired_state_version (8) are carried separately.
        let envelope = cellhv_core_operations::CanonicalRequest::try_from_value(&entry.request)
            .expect("canonical request parse")
            .expect("canonical envelope");
        assert_eq!(
            envelope.command,
            cellhv_core_operations::MutationCommand::DeleteVolume {
                volume_id: cellhv_core_types::VolumeId::new("vol-1080-delete").unwrap(),
                source_generation: cellhv_core_types::ResourceVersion::new(8).unwrap(),
                expected_generation: cellhv_core_types::ResourceVersion::new(7).unwrap(),
                backend_class: "local".to_string(),
                nfs_mount_path: None,
                nfs_fsid: None,
                image_type: None,
                migratable: None,
                owner_id: "u-operator".to_string(),
                volume_kind: "data".to_string(),
            }
        );
        let operation_id = entry.operation.id.clone();

        let status = observe_core_status(
            &server,
            core_status_request(
                "op-1080-delete",
                proto::CoreOperationKind::DeleteVolume,
                "vol-1080-delete",
                8,
            ),
        )
        .await
        .expect("delete status is readable");
        let observation = observed_operation(status);
        assert_eq!(
            observation.state,
            proto::CoreOperationState::Accepted as i32
        );
        assert_eq!(
            observation.kind,
            proto::CoreOperationKind::DeleteVolume as i32
        );
        assert_eq!(observation.subject_id, "vol-1080-delete");

        let execution = authority.execution_handle();
        let token = cellhv_core_operations::AttemptToken::new("delete-success-attempt").unwrap();
        execution
            .claim_attempt(operation_id.clone(), token.clone())
            .await
            .expect("claim the accepted delete");
        execution
            .finish(
                operation_id,
                token,
                cellhv_core_operations::TerminalOutcome::Succeeded(None),
            )
            .await
            .expect("terminalize the delete as succeeded");

        let replay = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(request()),
        )
        .await
        .expect("replay must return an ack, not an RPC error");
        let ack = replay.into_inner().result.expect("ack result");
        assert_eq!(ack.status, chv_common::ACK_STATUS_OK);
        assert_eq!(ack.error_code, "");

        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    /// #1080: core-managed delete refuses unsafe provenance, unbounded class
    /// identity, and misrouted requests before any journal row is written.
    #[tokio::test]
    async fn core_routed_delete_volume_refuses_unsafe_provenance_and_wrong_node() {
        let (server, authority, _dir, join) = shim_server().await;
        let base = || proto::DeleteVolumeRequest {
            meta: Some(lifecycle_meta("op-1080-refuse", "4")),
            node_id: "node-1".to_string(),
            volume_id: "vol-1080-refuse".to_string(),
            backend_class: "local".to_string(),
            volume_spec_json: Vec::new(),
            expected_generation: 4,
            owner_id: "u-operator".to_string(),
            volume_kind: "data".to_string(),
        };

        let mut missing_owner = base();
        missing_owner.owner_id.clear();
        let mut unsafe_owner = base();
        unsafe_owner.owner_id = "../u-operator".to_string();
        let mut non_data = base();
        non_data.volume_kind = "root".to_string();
        let mut malformed_nfs = base();
        malformed_nfs.backend_class = "nfs".to_string();
        let mut wrong_node = base();
        wrong_node.node_id = "node-2".to_string();
        let mut zero_expected = base();
        zero_expected.expected_generation = 0;
        let mut misdirected_meta = base();
        misdirected_meta.meta.as_mut().unwrap().target_node_id = "node-2".to_string();

        for (label, request) in [
            ("missing owner", missing_owner),
            ("unsafe owner", unsafe_owner),
            ("non-data kind", non_data),
            ("malformed nfs identity", malformed_nfs),
            ("zero expected generation", zero_expected),
            ("misdirected meta target", misdirected_meta),
        ] {
            let status = proto::lifecycle_service_server::LifecycleService::delete_volume(
                &server,
                Request::new(request),
            )
            .await
            .expect_err(label);
            assert_eq!(
                status.code(),
                tonic::Code::InvalidArgument,
                "{label} must be refused before journaling"
            );
        }
        let status = proto::lifecycle_service_server::LifecycleService::delete_volume(
            &server,
            Request::new(wrong_node),
        )
        .await
        .expect_err("wrong node must be refused");
        assert_eq!(status.code(), tonic::Code::PermissionDenied);
        assert!(
            authority.operations().await.unwrap().is_empty(),
            "refused delete requests must not journal a Core operation"
        );

        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    /// M6a/#938: an idempotent replay of a snapshot operation whose Core
    /// journal entry is terminally FAILED must not be acked `"ok"`. The first
    /// submission only journals the command (`"in_progress"`), and a replay
    /// while the executor holds it is still `"in_progress"`; after the
    /// executor terminalizes the Core operation, re-dispatching the same
    /// operation id returns the existing journal row, and the handler must
    /// surface that failure (with its journaled code) so the CP does not
    /// record a false success.
    #[tokio::test]
    async fn core_routed_snapshot_replay_of_terminal_failure_is_not_acked_ok() {
        let (server, authority, _dir, join) = shim_server().await;
        let request = || proto::SnapshotVolumeRequest {
            meta: Some(lifecycle_meta("op-e04-replay", "3")),
            node_id: "node-1".to_string(),
            volume_id: "vol-e04-replay".to_string(),
            snapshot_name: "snap-replay".to_string(),
        };

        let first = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
            &server,
            Request::new(request()),
        )
        .await
        .expect("first core-managed snapshot must be accepted");
        assert_eq!(
            first.into_inner().result.unwrap().status,
            chv_common::ACK_STATUS_IN_PROGRESS,
            "submit alone is not success"
        );

        let entry = authority
            .operations()
            .await
            .unwrap()
            .into_iter()
            .find(|entry| entry.operation.kind == cellhv_core_types::OperationKind::SnapshotVolume)
            .expect("snapshot operation must be journaled");
        let operation_id = entry.operation.id.clone();
        let execution = authority.execution_handle();
        let token = cellhv_core_operations::AttemptToken::new("terminal-replay-attempt").unwrap();
        execution
            .claim_attempt(operation_id.clone(), token.clone())
            .await
            .expect("claim the accepted snapshot");

        // Running is still not success: the executor has not finished.
        let running = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
            &server,
            Request::new(request()),
        )
        .await
        .expect("a replay while running must return an ack");
        assert_eq!(
            running.into_inner().result.unwrap().status,
            chv_common::ACK_STATUS_IN_PROGRESS,
            "a Running journal row is in progress"
        );

        execution
            .finish(
                operation_id,
                token,
                cellhv_core_operations::TerminalOutcome::Failed(serde_json::json!({
                    "code": "SNAPSHOT_IN_USE",
                    "reason": "source attached to vm-live",
                })),
            )
            .await
            .expect("terminalize the snapshot as failed");

        let replay = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
            &server,
            Request::new(request()),
        )
        .await
        .expect("replay must return an ack, not an RPC error");
        let ack = replay.into_inner().result.expect("ack result");
        assert_eq!(
            ack.status,
            chv_common::ACK_STATUS_FAILED,
            "a terminal Core failure is not an ok ack"
        );
        assert_eq!(ack.error_code, "SNAPSHOT_IN_USE");
        assert!(
            ack.human_summary.contains("terminally"),
            "the ack must name the journaled terminal state: {}",
            ack.human_summary
        );

        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    /// #938: a snapshot replayed after the executor terminalized it
    /// `Succeeded` is the only journal state that acks `"ok"`.
    #[tokio::test]
    async fn core_routed_snapshot_replay_of_terminal_success_is_acked_ok() {
        let (server, authority, _dir, join) = shim_server().await;
        let request = || proto::SnapshotVolumeRequest {
            meta: Some(lifecycle_meta("op-e04-success", "3")),
            node_id: "node-1".to_string(),
            volume_id: "vol-e04-success".to_string(),
            snapshot_name: "snap-success".to_string(),
        };

        let first = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
            &server,
            Request::new(request()),
        )
        .await
        .expect("first core-managed snapshot must be accepted");
        assert_eq!(
            first.into_inner().result.unwrap().status,
            chv_common::ACK_STATUS_IN_PROGRESS,
            "submit alone is not success"
        );

        let entry = authority
            .operations()
            .await
            .unwrap()
            .into_iter()
            .find(|entry| entry.operation.kind == cellhv_core_types::OperationKind::SnapshotVolume)
            .expect("snapshot operation must be journaled");
        let operation_id = entry.operation.id.clone();
        let execution = authority.execution_handle();
        let token = cellhv_core_operations::AttemptToken::new("terminal-success-attempt").unwrap();
        execution
            .claim_attempt(operation_id.clone(), token.clone())
            .await
            .expect("claim the accepted snapshot");
        execution
            .finish(
                operation_id,
                token,
                cellhv_core_operations::TerminalOutcome::Succeeded(None),
            )
            .await
            .expect("terminalize the snapshot as succeeded");

        let replay = proto::lifecycle_service_server::LifecycleService::snapshot_volume(
            &server,
            Request::new(request()),
        )
        .await
        .expect("replay must return an ack, not an RPC error");
        let ack = replay.into_inner().result.expect("ack result");
        assert_eq!(
            ack.status,
            chv_common::ACK_STATUS_OK,
            "only a Succeeded journal row may ack ok"
        );
        assert_eq!(ack.error_code, "");

        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    /// Shared fixture for the desired-state shim tests: a real authority over
    /// a real Core journal (execution is not driven — submit-time behavior is
    /// what the shim owns). The returned guards keep the journal directory
    /// and actor alive for the test's duration; dropping them shuts the
    /// actor down gracefully.
    async fn shim_server() -> (
        AgentServer,
        cellhv_core_operations::AuthorityHandle,
        tempfile::TempDir,
        cellhv_core_operations::AuthorityActorJoin,
    ) {
        let dir = tempfile::tempdir().unwrap();
        // The store requires the fresh Core parent to be an euid-owned 0700
        // directory; tempdir's mode depends on the host umask, so pin it
        // explicitly (same pattern as the cellhv-core-store test suite).
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let host = cellhv_core_types::HostIdentity {
            id: cellhv_core_types::HostId::new("agent-server-test-host").unwrap(),
            resource_version: cellhv_core_types::ResourceVersion::ONE,
        };
        let service = cellhv_core_operations::OperationService::create_new(
            &dir.path().join("core.db"),
            &host,
        )
        .unwrap();
        let (authority, join) = cellhv_core_operations::AuthorityActor::spawn(service, 16).unwrap();
        let mut server = test_server();
        server.core_authority = Some(authority.clone());
        (server, authority, dir, join)
    }

    // ---------------------------------------------------------------------
    // #947: read-only Core journal status observation
    // ---------------------------------------------------------------------

    fn core_status_request(
        operation_id: &str,
        kind: proto::CoreOperationKind,
        subject_id: &str,
        generation: u64,
    ) -> proto::GetOperationStatusRequest {
        proto::GetOperationStatusRequest {
            meta: Some(lifecycle_meta(operation_id, &generation.to_string())),
            kind: kind as i32,
            subject_id: subject_id.to_string(),
            generation,
        }
    }

    async fn observe_core_status(
        server: &AgentServer,
        request: proto::GetOperationStatusRequest,
    ) -> Result<proto::GetOperationStatusResponse, Status> {
        proto::lifecycle_service_server::LifecycleService::get_operation_status(
            server,
            Request::new(request),
        )
        .await
        .map(tonic::Response::into_inner)
    }

    fn status_volume(volume_id: &str) -> cellhv_core_types::VolumeId {
        cellhv_core_types::VolumeId::new(volume_id).unwrap()
    }

    /// Submit a journal row whose derived Core id, external operation id,
    /// subject, and legacy generation are exactly the identity the status
    /// read must bind to.
    async fn submit_status_row(
        authority: &cellhv_core_operations::AuthorityHandle,
        node_id: &str,
        kind: proto::CoreOperationKind,
        subject_id: &str,
        external_operation_id: &str,
        generation: u64,
    ) -> cellhv_core_types::OperationId {
        let (operation_id, command) = match kind {
            proto::CoreOperationKind::SnapshotVolume => {
                let volume_id = status_volume(subject_id);
                (
                    crate::legacy_core_adapter::legacy_volume_operation_id(
                        node_id,
                        &volume_id,
                        external_operation_id,
                    )
                    .unwrap(),
                    cellhv_core_operations::MutationCommand::SnapshotVolume {
                        volume_id,
                        snapshot_name: "snap-status".to_owned(),
                        source_generation: cellhv_core_types::ResourceVersion::ONE,
                    },
                )
            }
            proto::CoreOperationKind::CloneVolume => {
                let target_volume_id = status_volume(subject_id);
                (
                    crate::legacy_core_adapter::legacy_volume_operation_id(
                        node_id,
                        &target_volume_id,
                        external_operation_id,
                    )
                    .unwrap(),
                    cellhv_core_operations::MutationCommand::CloneVolume {
                        source_volume_id: status_volume("vol-status-clone-source"),
                        target_volume_id,
                        snapshot_name: "clone-status".to_owned(),
                        source_generation: cellhv_core_types::ResourceVersion::ONE,
                    },
                )
            }
            proto::CoreOperationKind::DeleteVolume => {
                let volume_id = status_volume(subject_id);
                (
                    crate::legacy_core_adapter::legacy_volume_operation_id(
                        node_id,
                        &volume_id,
                        external_operation_id,
                    )
                    .unwrap(),
                    cellhv_core_operations::MutationCommand::DeleteVolume {
                        volume_id,
                        source_generation: cellhv_core_types::ResourceVersion::ONE,
                        expected_generation: cellhv_core_types::ResourceVersion::ONE,
                        backend_class: "local".to_owned(),
                        nfs_mount_path: None,
                        nfs_fsid: None,
                        image_type: None,
                        migratable: None,
                        owner_id: "u-operator".to_owned(),
                        volume_kind: "data".to_owned(),
                    },
                )
            }
            proto::CoreOperationKind::DeleteVolumeSnapshot => {
                let volume_id = status_volume(subject_id);
                (
                    crate::legacy_core_adapter::legacy_volume_operation_id(
                        node_id,
                        &volume_id,
                        external_operation_id,
                    )
                    .unwrap(),
                    cellhv_core_operations::MutationCommand::DeleteVolumeSnapshot {
                        volume_id,
                        snapshot_name: "snap-status".to_owned(),
                        source_generation: cellhv_core_types::ResourceVersion::ONE,
                        expected_generation: cellhv_core_types::ResourceVersion::ONE,
                        backend_class: "local".to_owned(),
                        volume_spec_json: Vec::new(),
                        owner_id: "u-status".to_owned(),
                        volume_kind: "data".to_owned(),
                    },
                )
            }
            proto::CoreOperationKind::SnapshotVm => {
                let vm_id = cellhv_core_types::VmId::new(subject_id).unwrap();
                (
                    crate::legacy_core_adapter::legacy_operation_id(
                        node_id,
                        &vm_id,
                        external_operation_id,
                    )
                    .unwrap(),
                    cellhv_core_operations::MutationCommand::SnapshotVm {
                        vm_id,
                        snapshot_name: "vm-snap-status".to_owned(),
                    },
                )
            }
            proto::CoreOperationKind::UpdateVm => {
                let vm_id = cellhv_core_types::VmId::new(subject_id).unwrap();
                (
                    crate::legacy_core_adapter::legacy_operation_id(
                        node_id,
                        &vm_id,
                        external_operation_id,
                    )
                    .unwrap(),
                    cellhv_core_operations::MutationCommand::UpdateVm {
                        definition: cellhv_core_types::VmDefinition {
                            id: vm_id,
                            name: "vm-update-status".to_owned(),
                            boot: cellhv_core_types::BootSpec::new("/kernel").unwrap(),
                            compute: cellhv_core_types::ComputeSpec::new(2, 1024).unwrap(),
                            storage: vec![],
                            networks: vec![],
                            requested_power_state: cellhv_core_types::RequestedPowerState::Running,
                            observed_power_state: cellhv_core_types::ObservedPowerState::Unknown,
                            resource_version: cellhv_core_types::ResourceVersion::new(2).unwrap(),
                            cloud_init_userdata: None,
                            hypervisor_tuning: None,
                            vsock: None,
                        },
                    },
                )
            }
            proto::CoreOperationKind::Unspecified => {
                panic!("the test helper needs a concrete core operation kind")
            }
        };
        submit_status_row_raw(
            authority,
            operation_id.clone(),
            command,
            external_operation_id,
            Some(generation),
            external_operation_id,
        )
        .await;
        operation_id
    }

    /// Submit a journal row with independently chosen identity inputs, so a
    /// test can make one identity component disagree with the rest (the
    /// anti-misattribution probes).
    async fn submit_status_row_raw(
        authority: &cellhv_core_operations::AuthorityHandle,
        operation_id: cellhv_core_types::OperationId,
        command: cellhv_core_operations::MutationCommand,
        external_operation_id: &str,
        legacy_generation: Option<u64>,
        scope: &str,
    ) {
        authority
            .submit(cellhv_core_operations::SubmitMutation {
                operation_id,
                idempotency_scope: format!("status-tests/{scope}"),
                idempotency_key: cellhv_core_types::IdempotencyKey::new(format!(
                    "status-tests-{scope}"
                ))
                .unwrap(),
                expected_vm_version: None,
                metadata: cellhv_core_types::OperationRequestMetadata {
                    requested_by: "test-requester".to_owned(),
                    external_operation_id: external_operation_id.to_owned(),
                    request_unix_ms: 1,
                    legacy_generation,
                },
                command,
            })
            .await
            .unwrap();
    }

    async fn claim_status_row(
        authority: &cellhv_core_operations::AuthorityHandle,
        operation_id: &cellhv_core_types::OperationId,
        token: &str,
    ) -> cellhv_core_operations::AttemptToken {
        let token = cellhv_core_operations::AttemptToken::new(token).unwrap();
        assert!(matches!(
            authority
                .execution_handle()
                .claim_attempt(operation_id.clone(), token.clone())
                .await
                .unwrap(),
            cellhv_core_operations::ClaimResult::Acquired(_)
        ));
        token
    }

    async fn finish_status_row(
        authority: &cellhv_core_operations::AuthorityHandle,
        operation_id: &cellhv_core_types::OperationId,
        token: cellhv_core_operations::AttemptToken,
        outcome: cellhv_core_operations::TerminalOutcome,
    ) {
        authority
            .execution_handle()
            .finish(operation_id.clone(), token, outcome)
            .await
            .unwrap();
    }

    fn observed_operation(
        response: proto::GetOperationStatusResponse,
    ) -> proto::CoreOperationObservation {
        response
            .operation
            .expect("status response carries an observation")
    }

    /// #947: the read-only status RPC reports every reachable Core journal
    /// state, with the journal identity echoed for the control plane to
    /// re-bind. Terminal failure details use the same extraction/fallback as
    /// the terminal ack path, so a malformed body still yields the
    /// deterministic `CORE_OPERATION_FAILED` / "core operation is terminal".
    ///
    /// `Running` plus the durable restart-interruption marker is
    /// `INSPECT_REQUIRED` (never terminal), while `Running` without it is in
    /// flight. The handler must not mutate the journal: the full journal and
    /// event stream are compared before and after every read below.
    #[tokio::test]
    async fn core_operation_status_maps_every_journal_state() {
        let (server, authority, _dir, join) = shim_server().await;
        let node = "node-1";

        submit_status_row(
            &authority,
            node,
            proto::CoreOperationKind::SnapshotVolume,
            "vol-status-accepted",
            "op-status-accepted",
            3,
        )
        .await;

        let running = submit_status_row(
            &authority,
            node,
            proto::CoreOperationKind::SnapshotVolume,
            "vol-status-running",
            "op-status-running",
            3,
        )
        .await;
        claim_status_row(&authority, &running, "attempt-status-running").await;

        let interrupted = submit_status_row(
            &authority,
            node,
            proto::CoreOperationKind::SnapshotVolume,
            "vol-status-interrupted",
            "op-status-interrupted",
            3,
        )
        .await;
        claim_status_row(&authority, &interrupted, "attempt-status-interrupted").await;
        authority
            .execution_handle()
            .mark_operation_abandoned(interrupted.clone(), "ambiguous".to_owned())
            .await
            .unwrap();

        let succeeded = submit_status_row(
            &authority,
            node,
            proto::CoreOperationKind::SnapshotVolume,
            "vol-status-succeeded",
            "op-status-succeeded",
            3,
        )
        .await;
        let token = claim_status_row(&authority, &succeeded, "attempt-status-succeeded").await;
        finish_status_row(
            &authority,
            &succeeded,
            token,
            cellhv_core_operations::TerminalOutcome::Succeeded(None),
        )
        .await;

        let failed = submit_status_row(
            &authority,
            node,
            proto::CoreOperationKind::SnapshotVolume,
            "vol-status-failed",
            "op-status-failed",
            3,
        )
        .await;
        let token = claim_status_row(&authority, &failed, "attempt-status-failed").await;
        finish_status_row(
            &authority,
            &failed,
            token,
            cellhv_core_operations::TerminalOutcome::Failed(serde_json::json!({
                "code": "SNAPSHOT_IN_USE",
                "reason": "source volume is attached to vm-live",
            })),
        )
        .await;

        let unsupported = submit_status_row(
            &authority,
            node,
            proto::CoreOperationKind::SnapshotVolume,
            "vol-status-unsupported",
            "op-status-unsupported",
            3,
        )
        .await;
        let token = claim_status_row(&authority, &unsupported, "attempt-status-unsupported").await;
        finish_status_row(
            &authority,
            &unsupported,
            token,
            cellhv_core_operations::TerminalOutcome::Unsupported(serde_json::json!({
                "code": "SNAPSHOT_UNSUPPORTED",
                "reason": "backend cannot snapshot this volume",
            })),
        )
        .await;

        let malformed = submit_status_row(
            &authority,
            node,
            proto::CoreOperationKind::SnapshotVolume,
            "vol-status-malformed",
            "op-status-malformed",
            3,
        )
        .await;
        let token = claim_status_row(&authority, &malformed, "attempt-status-malformed").await;
        finish_status_row(
            &authority,
            &malformed,
            token,
            cellhv_core_operations::TerminalOutcome::Failed(serde_json::json!({})),
        )
        .await;

        // Read-only proof: capture the journal and its event stream only
        // after every state has been produced, then compare after all reads.
        let journal_before = authority.operations().await.unwrap();
        let events_before = authority.events_after(0, 1_000).await.unwrap();

        let accepted_obs = observed_operation(
            observe_core_status(
                &server,
                core_status_request(
                    "op-status-accepted",
                    proto::CoreOperationKind::SnapshotVolume,
                    "vol-status-accepted",
                    3,
                ),
            )
            .await
            .unwrap(),
        );
        assert_eq!(
            accepted_obs.state,
            proto::CoreOperationState::Accepted as i32,
            "an unclaimed journal row is accepted"
        );

        let running_obs = observed_operation(
            observe_core_status(
                &server,
                core_status_request(
                    "op-status-running",
                    proto::CoreOperationKind::SnapshotVolume,
                    "vol-status-running",
                    3,
                ),
            )
            .await
            .unwrap(),
        );
        assert_eq!(
            running_obs.state,
            proto::CoreOperationState::Running as i32,
            "a claimed row without the interruption marker is running"
        );
        assert!(
            running_obs.recovery_assessment.is_empty(),
            "a live executor has no recovery assessment"
        );

        let interrupted_response = observe_core_status(
            &server,
            core_status_request(
                "op-status-interrupted",
                proto::CoreOperationKind::SnapshotVolume,
                "vol-status-interrupted",
                3,
            ),
        )
        .await
        .unwrap();
        assert_eq!(interrupted_response.node_id, node);
        let interrupted_obs = observed_operation(interrupted_response);
        assert_eq!(
            interrupted_obs.state,
            proto::CoreOperationState::InspectRequired as i32,
            "running plus the durable marker is inspect-required, never terminal"
        );
        assert!(
            !interrupted_obs.recovery_assessment.is_empty(),
            "the diagnostic recovery assessment is surfaced"
        );

        let succeeded_obs = observed_operation(
            observe_core_status(
                &server,
                core_status_request(
                    "op-status-succeeded",
                    proto::CoreOperationKind::SnapshotVolume,
                    "vol-status-succeeded",
                    3,
                ),
            )
            .await
            .unwrap(),
        );
        assert_eq!(
            succeeded_obs.state,
            proto::CoreOperationState::Succeeded as i32
        );

        let failed_obs = observed_operation(
            observe_core_status(
                &server,
                core_status_request(
                    "op-status-failed",
                    proto::CoreOperationKind::SnapshotVolume,
                    "vol-status-failed",
                    3,
                ),
            )
            .await
            .unwrap(),
        );
        assert_eq!(failed_obs.state, proto::CoreOperationState::Failed as i32);
        assert_eq!(failed_obs.error_code, "SNAPSHOT_IN_USE");
        assert_eq!(
            failed_obs.error_message,
            "source volume is attached to vm-live"
        );

        let unsupported_obs = observed_operation(
            observe_core_status(
                &server,
                core_status_request(
                    "op-status-unsupported",
                    proto::CoreOperationKind::SnapshotVolume,
                    "vol-status-unsupported",
                    3,
                ),
            )
            .await
            .unwrap(),
        );
        assert_eq!(
            unsupported_obs.state,
            proto::CoreOperationState::Unsupported as i32,
            "a terminal Core refusal is distinct from an observation refusal"
        );
        assert_eq!(unsupported_obs.error_code, "SNAPSHOT_UNSUPPORTED");

        let malformed_obs = observed_operation(
            observe_core_status(
                &server,
                core_status_request(
                    "op-status-malformed",
                    proto::CoreOperationKind::SnapshotVolume,
                    "vol-status-malformed",
                    3,
                ),
            )
            .await
            .unwrap(),
        );
        assert_eq!(
            malformed_obs.state,
            proto::CoreOperationState::Failed as i32
        );
        assert_eq!(
            malformed_obs.error_code, "CORE_OPERATION_FAILED",
            "a malformed error body yields the deterministic ack-path fallback"
        );
        assert_eq!(malformed_obs.error_message, "core operation is terminal");

        // Echoed identity: the caller can re-bind the answer without ever
        // supplying the Core operation id itself.
        assert_eq!(accepted_obs.external_operation_id, "op-status-accepted");
        assert!(!accepted_obs.core_operation_id.is_empty());
        assert_eq!(
            accepted_obs.kind,
            proto::CoreOperationKind::SnapshotVolume as i32
        );
        assert_eq!(accepted_obs.subject_id, "vol-status-accepted");
        assert_eq!(accepted_obs.generation, 3);

        assert_eq!(
            authority.operations().await.unwrap(),
            journal_before,
            "GetOperationStatus must not mutate the journal"
        );
        assert_eq!(
            authority.events_after(0, 1_000).await.unwrap(),
            events_before,
            "GetOperationStatus must not append journal events"
        );

        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    /// #947: `UNSPECIFIED` is a defensive wire value, not a stored state. The
    /// mapping is total over the Core status enum, so no journal row can
    /// produce it, and only the three terminal Core outcomes are terminal.
    #[test]
    fn core_operation_state_mapping_is_total_and_never_unspecified() {
        use cellhv_core_types::OperationStatus;
        use proto::CoreOperationState;

        assert_eq!(
            core_operation_state_for(OperationStatus::Accepted, false),
            CoreOperationState::Accepted
        );
        assert_eq!(
            core_operation_state_for(OperationStatus::Running, false),
            CoreOperationState::Running
        );
        assert_eq!(
            core_operation_state_for(OperationStatus::Running, true),
            CoreOperationState::InspectRequired
        );
        assert_eq!(
            core_operation_state_for(OperationStatus::Succeeded, false),
            CoreOperationState::Succeeded
        );
        assert_eq!(
            core_operation_state_for(OperationStatus::Failed, false),
            CoreOperationState::Failed
        );
        assert_eq!(
            core_operation_state_for(OperationStatus::Unsupported, false),
            CoreOperationState::Unsupported
        );
        for status in [
            OperationStatus::Accepted,
            OperationStatus::Running,
            OperationStatus::Succeeded,
            OperationStatus::Failed,
            OperationStatus::Unsupported,
        ] {
            for interrupted in [false, true] {
                assert_ne!(
                    core_operation_state_for(status, interrupted),
                    CoreOperationState::Unspecified,
                    "a stored {status:?} row must never be reported as unspecified"
                );
            }
        }
    }

    /// #947: the Core operation id is derived exactly as the dispatch derives
    /// it, and a clone's journal subject is the TARGET volume. Reading a
    /// clone against its source is therefore `NOT_FOUND`, never the target's
    /// state.
    #[tokio::test]
    async fn core_operation_status_clone_derives_against_the_target_volume() {
        let (server, authority, _dir, join) = shim_server().await;
        let accepted = proto::lifecycle_service_server::LifecycleService::clone_volume(
            &server,
            Request::new(proto::CloneVolumeRequest {
                meta: Some(lifecycle_meta("op-status-clone", "4")),
                node_id: "node-1".to_string(),
                source_volume_id: "vol-status-clone-source".to_string(),
                target_volume_id: "vol-status-clone-target".to_string(),
            }),
        )
        .await
        .expect("a core-managed clone is accepted for journaling");
        assert_eq!(
            accepted.into_inner().result.unwrap().status,
            chv_common::ACK_STATUS_IN_PROGRESS
        );

        let target_obs = observed_operation(
            observe_core_status(
                &server,
                core_status_request(
                    "op-status-clone",
                    proto::CoreOperationKind::CloneVolume,
                    "vol-status-clone-target",
                    4,
                ),
            )
            .await
            .unwrap(),
        );
        assert_eq!(
            target_obs.state,
            proto::CoreOperationState::Accepted as i32,
            "the dispatch journals the clone against its target"
        );

        let source_obs = observed_operation(
            observe_core_status(
                &server,
                core_status_request(
                    "op-status-clone",
                    proto::CoreOperationKind::CloneVolume,
                    "vol-status-clone-source",
                    4,
                ),
            )
            .await
            .unwrap(),
        );
        assert_eq!(
            source_obs.state,
            proto::CoreOperationState::NotFound as i32,
            "the clone source is never the journal subject"
        );

        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    /// #947: a row whose identity disagrees with the request — external
    /// operation id, kind, subject, or generation — is `IDENTITY_MISMATCH`,
    /// even when the row is terminal, so a stale or mis-journaled row can
    /// never terminalise a different operation.
    #[tokio::test]
    async fn core_operation_status_binds_the_journal_identity() {
        let (server, authority, _dir, join) = shim_server().await;
        let node = "node-1";

        // External operation id disagrees with the row's metadata.
        let external_id = crate::legacy_core_adapter::legacy_volume_operation_id(
            node,
            &status_volume("vol-status-ext"),
            "op-status-ext",
        )
        .unwrap();
        submit_status_row_raw(
            &authority,
            external_id,
            cellhv_core_operations::MutationCommand::SnapshotVolume {
                volume_id: status_volume("vol-status-ext"),
                snapshot_name: "snap-status-ext".to_owned(),
                source_generation: cellhv_core_types::ResourceVersion::ONE,
            },
            "external-different",
            Some(3),
            "external",
        )
        .await;

        // Kind disagrees: a SnapshotVolume row probed as a CloneVolume keeps
        // the same volume-derived journal id.
        let fixture_command =
            |volume_id: &str| cellhv_core_operations::MutationCommand::SnapshotVolume {
                volume_id: status_volume(volume_id),
                snapshot_name: "snap-status-kind".to_owned(),
                source_generation: cellhv_core_types::ResourceVersion::ONE,
            };
        let kind_id = crate::legacy_core_adapter::legacy_volume_operation_id(
            node,
            &status_volume("vol-status-kind"),
            "op-status-kind",
        )
        .unwrap();
        submit_status_row_raw(
            &authority,
            kind_id,
            fixture_command("vol-status-kind"),
            "op-status-kind",
            Some(3),
            "kind",
        )
        .await;

        // Subject disagrees: the id is derived from volume A, the journaled
        // subject is volume B.
        let subject_id = crate::legacy_core_adapter::legacy_volume_operation_id(
            node,
            &status_volume("vol-status-subject-a"),
            "op-status-subject",
        )
        .unwrap();
        submit_status_row_raw(
            &authority,
            subject_id,
            fixture_command("vol-status-subject-b"),
            "op-status-subject",
            Some(3),
            "subject",
        )
        .await;

        // Generation disagrees, and the row is TERMINAL: a terminal row at
        // another generation must not terminalise this request.
        let generation_row = submit_status_row(
            &authority,
            node,
            proto::CoreOperationKind::SnapshotVolume,
            "vol-status-generation",
            "op-status-generation",
            2,
        )
        .await;
        let token =
            claim_status_row(&authority, &generation_row, "attempt-status-generation").await;
        finish_status_row(
            &authority,
            &generation_row,
            token,
            cellhv_core_operations::TerminalOutcome::Succeeded(None),
        )
        .await;

        for (label, request) in [
            (
                "external operation id",
                core_status_request(
                    "op-status-ext",
                    proto::CoreOperationKind::SnapshotVolume,
                    "vol-status-ext",
                    3,
                ),
            ),
            (
                "kind",
                core_status_request(
                    "op-status-kind",
                    proto::CoreOperationKind::CloneVolume,
                    "vol-status-kind",
                    3,
                ),
            ),
            (
                "subject",
                core_status_request(
                    "op-status-subject",
                    proto::CoreOperationKind::SnapshotVolume,
                    "vol-status-subject-a",
                    3,
                ),
            ),
            (
                "generation",
                core_status_request(
                    "op-status-generation",
                    proto::CoreOperationKind::SnapshotVolume,
                    "vol-status-generation",
                    3,
                ),
            ),
        ] {
            let observation =
                observed_operation(observe_core_status(&server, request).await.unwrap());
            assert_eq!(
                observation.state,
                proto::CoreOperationState::IdentityMismatch as i32,
                "{label} disagreement must be an identity mismatch, not a state"
            );
        }

        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    /// #947: payload and targeting are validated before the authority is
    /// touched. An unknown/unspecified kind, an empty subject, or a zero
    /// generation is `INVALID_ARGUMENT`; a request addressed to another node
    /// keeps the existing misrouting refusal (`PERMISSION_DENIED`).
    #[tokio::test]
    async fn core_operation_status_validates_payload_and_node_target() {
        let mut server = test_server();
        server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
        let base = || {
            core_status_request(
                "op-status-validate",
                proto::CoreOperationKind::SnapshotVolume,
                "vol-status-validate",
                3,
            )
        };

        for (label, request) in [
            (
                "unknown kind",
                proto::GetOperationStatusRequest { kind: 99, ..base() },
            ),
            (
                "unspecified kind",
                proto::GetOperationStatusRequest {
                    kind: proto::CoreOperationKind::Unspecified as i32,
                    ..base()
                },
            ),
            (
                "empty subject",
                proto::GetOperationStatusRequest {
                    subject_id: String::new(),
                    ..base()
                },
            ),
            (
                "zero generation",
                proto::GetOperationStatusRequest {
                    generation: 0,
                    ..base()
                },
            ),
            (
                "missing meta",
                proto::GetOperationStatusRequest {
                    meta: None,
                    ..base()
                },
            ),
        ] {
            let status = observe_core_status(&server, request)
                .await
                .expect_err(label);
            assert_eq!(status.code(), tonic::Code::InvalidArgument, "{label}");
        }

        let mut misrouted = base();
        misrouted.meta.as_mut().unwrap().target_node_id = "node-2".to_string();
        let status = observe_core_status(&server, misrouted)
            .await
            .expect_err("a misrouted status read must be refused");
        assert_eq!(
            status.code(),
            tonic::Code::PermissionDenied,
            "the node identity guard keeps its existing refusal"
        );
    }

    /// #947: a journal read failure says nothing about the operation — it is
    /// gRPC `UNAVAILABLE`, never a terminal observation, so the control plane
    /// keeps polling.
    #[tokio::test]
    async fn core_operation_status_read_failure_is_unavailable_not_terminal() {
        let mut server = test_server();
        server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
        let status = observe_core_status(
            &server,
            core_status_request(
                "op-status-disconnected",
                proto::CoreOperationKind::SnapshotVolume,
                "vol-status-disconnected",
                3,
            ),
        )
        .await
        .expect_err("a disconnected authority is a read failure");
        assert_eq!(status.code(), tonic::Code::Unavailable);
    }

    /// #947: a legacy-only agent implements the RPC but has no Core journal.
    /// It answers the typed `OBSERVATION_UNSUPPORTED` (a successful response),
    /// which stays distinct from gRPC `UNIMPLEMENTED` (an agent that predates
    /// the RPC). This deliberately differs from the core-only resolve
    /// mutation's fail-closed `UNIMPLEMENTED`; both are non-terminal to the
    /// control plane.
    #[tokio::test]
    async fn core_operation_status_legacy_mode_reports_observation_unsupported() {
        let server = test_server();
        let response = observe_core_status(
            &server,
            core_status_request(
                "op-status-legacy",
                proto::CoreOperationKind::SnapshotVolume,
                "vol-status-legacy",
                3,
            ),
        )
        .await
        .expect("the RPC exists; only the journal is unavailable");
        let observation = observed_operation(response);
        assert_eq!(
            observation.state,
            proto::CoreOperationState::ObservationUnsupported as i32
        );
        assert!(observation.error_code.is_empty());
        assert!(observation.recovery_assessment.is_empty());
    }

    fn desired_state_request(
        meta: proto::RequestMeta,
        vm_id: &str,
        fragment_id: &str,
        spec_json: &str,
    ) -> proto::ApplyVmDesiredStateRequest {
        // The control plane's node client sets the fragment generation from
        // the same accept-time task generation as the request meta; the
        // fixture mirrors that invariant (the divergence test below breaks
        // it deliberately).
        let generation = meta.desired_state_version.clone();
        proto::ApplyVmDesiredStateRequest {
            meta: Some(meta),
            node_id: "node-1".to_string(),
            vm_id: vm_id.to_string(),
            fragment: Some(proto::DesiredStateFragment {
                id: fragment_id.to_string(),
                kind: "vm".to_string(),
                generation,
                spec_json: spec_json.as_bytes().to_vec(),
                policy_json: vec![],
                updated_at: "2026-09-28T00:00:00Z".to_string(),
                updated_by: "cp".to_string(),
            }),
        }
    }

    /// Like [`test_meta`] but with a real timestamp: submissions (unlike
    /// version probes) validate request metadata, which requires
    /// `request_unix_ms > 0`.
    fn submit_meta(desired_state_version: &str) -> proto::RequestMeta {
        proto::RequestMeta {
            request_unix_ms: 1_759_000_000_000,
            ..test_meta(desired_state_version)
        }
    }

    /// [`submit_meta`] with a distinct control-plane operation id, so one
    /// test can journal several independent lifecycle tasks.
    fn lifecycle_meta(operation_id: &str, desired_state_version: &str) -> proto::RequestMeta {
        proto::RequestMeta {
            operation_id: operation_id.to_string(),
            ..submit_meta(desired_state_version)
        }
    }

    /// #1079: a core-managed stop ack must report the executor's actual outcome.
    /// `authority.submit` only journals the stop, so the first ack is
    /// `in_progress` even though the request was accepted; replaying the same
    /// operation id after the journal reaches a terminal state returns the
    /// terminal success or typed failure without re-executing the mutation.
    #[tokio::test]
    async fn core_managed_stop_ack_waits_for_terminal_outcome() {
        let (server, authority, _dir, _join) = shim_server().await;
        let vm_id = "vm-stop-ack";
        let spec = format!(
            r#"{{"name":"{vm_id}","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}}"#
        );
        proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(submit_meta("1"), vm_id, vm_id, &spec)),
        )
        .await
        .expect("generation-1 create must be accepted");

        let stop_request = |operation_id: &str, generation: &str| proto::StopVmRequest {
            meta: Some(lifecycle_meta(operation_id, generation)),
            node_id: "node-1".to_string(),
            vm_id: vm_id.to_string(),
            force: false,
        };

        // Accepted/running: the control plane must keep polling.
        let accepted = proto::lifecycle_service_server::LifecycleService::stop_vm(
            &server,
            Request::new(stop_request("op-stop-ok", "9")),
        )
        .await
        .expect("stop accepted")
        .into_inner()
        .result
        .expect("ack result");
        assert_eq!(
            accepted.status,
            chv_common::ACK_STATUS_IN_PROGRESS,
            "a merely journaled stop is not a successful stop"
        );

        // Terminal success: the same id replays the journaled outcome.
        let vm = cellhv_core_types::VmId::new(vm_id).unwrap();
        let core_id =
            crate::legacy_core_adapter::legacy_operation_id("node-1", &vm, "op-stop-ok").unwrap();
        let token = claim_status_row(&authority, &core_id, "attempt-stop-ok").await;
        finish_status_row(
            &authority,
            &core_id,
            token,
            cellhv_core_operations::TerminalOutcome::Succeeded(None),
        )
        .await;
        let succeeded = proto::lifecycle_service_server::LifecycleService::stop_vm(
            &server,
            Request::new(stop_request("op-stop-ok", "9")),
        )
        .await
        .expect("terminal replay")
        .into_inner()
        .result
        .expect("ack result");
        assert_eq!(succeeded.status, chv_common::ACK_STATUS_OK);

        // Terminal failure: the typed journal code reaches the ack unchanged.
        let failed = proto::lifecycle_service_server::LifecycleService::stop_vm(
            &server,
            Request::new(stop_request("op-stop-fail", "10")),
        )
        .await
        .expect("second stop accepted")
        .into_inner()
        .result
        .expect("ack result");
        assert_eq!(failed.status, chv_common::ACK_STATUS_IN_PROGRESS);
        let failed_id =
            crate::legacy_core_adapter::legacy_operation_id("node-1", &vm, "op-stop-fail").unwrap();
        let token = claim_status_row(&authority, &failed_id, "attempt-stop-fail").await;
        finish_status_row(
            &authority,
            &failed_id,
            token,
            cellhv_core_operations::TerminalOutcome::Failed(serde_json::json!({
                "code": "VMM_STOP_FAILED",
                "reason": "VMM survived the verified kill",
            })),
        )
        .await;
        let failed = proto::lifecycle_service_server::LifecycleService::stop_vm(
            &server,
            Request::new(stop_request("op-stop-fail", "10")),
        )
        .await
        .expect("terminal failure replay")
        .into_inner()
        .result
        .expect("ack result");
        assert_eq!(failed.status, chv_common::ACK_STATUS_FAILED);
        assert_eq!(failed.error_code, "VMM_STOP_FAILED");
        assert!(
            failed.human_summary.contains("VMM survived"),
            "the journaled failure reason must survive: {}",
            failed.human_summary
        );
    }

    /// #801 acceptance: the older RPC is held at the agent past the newer
    /// mutation's acceptance. Its arrival-time version probe therefore sees
    /// the post-newer version and the version CAS alone would let it apply
    /// last; the journaled-generation fence must refuse it so the newer
    /// desired state survives.
    ///
    /// "Held" is modeled by simply issuing the older handler call after the
    /// newer mutation is accepted: the probe runs inside that call, exactly
    /// as it does for an RPC that was delayed in flight.
    #[tokio::test]
    async fn late_older_lifecycle_rpc_cannot_regress_a_newer_accepted_mutation() {
        let (server, authority, _dir, _join) = shim_server().await;
        let vm_id = "vm-race";
        let spec = format!(
            r#"{{"name":"{vm_id}","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}}"#
        );

        // Generation 1 create through the desired-state shim.
        proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(submit_meta("1"), vm_id, vm_id, &spec)),
        )
        .await
        .expect("generation-1 create must be accepted");

        // The newer accepted mutation: stop at generation 9.
        let newer = proto::lifecycle_service_server::LifecycleService::stop_vm(
            &server,
            Request::new(proto::StopVmRequest {
                meta: Some(lifecycle_meta("op-stop", "9")),
                node_id: "node-1".to_string(),
                vm_id: vm_id.to_string(),
                ..Default::default()
            }),
        )
        .await;
        assert!(newer.is_ok(), "newer stop must be accepted: {newer:?}");

        // The older StartVm (generation 7) was in flight when the stop was
        // accepted; it is released only now, so its probe reads version 2.
        let late = proto::lifecycle_service_server::LifecycleService::start_vm(
            &server,
            Request::new(proto::StartVmRequest {
                meta: Some(lifecycle_meta("op-start", "7")),
                node_id: "node-1".to_string(),
                vm_id: vm_id.to_string(),
            }),
        )
        .await;
        let late = late.unwrap_err();
        assert_eq!(
            late.code(),
            tonic::Code::FailedPrecondition,
            "the superseded start must be refused, not applied last"
        );
        assert!(
            late.message().contains("stale generation"),
            "the refusal must come from the generation fence, not a version CAS: {late:?}"
        );
        // #801: the refusal is machine-readable, so the control plane can
        // terminalise the operation instead of re-deriving the condition
        // from its own journal (or matching this message text). The marker
        // must be present on the fence refusal only — the retryable
        // preconditions stay unmarked.
        assert_eq!(
            late.metadata()
                .get(chv_errors::REFUSAL_REASON_METADATA_KEY)
                .expect("the fence refusal must carry the refusal marker")
                .to_str()
                .unwrap(),
            chv_errors::STALE_GENERATION_REFUSAL
        );

        // The newer intent survives: nothing regressed it back to Running.
        let live = authority
            .vm(cellhv_core_types::VmId::new(vm_id).unwrap())
            .await
            .expect("VM must still be journaled");
        assert_eq!(
            live.requested_power_state,
            cellhv_core_types::RequestedPowerState::Stopped,
            "desired state must remain the newer stop"
        );
    }

    /// Claim and terminally fail the VM's latest journaled create through
    /// the execution capability — the #368 fixture shape (a transient
    /// effector failure with a public-safe code).
    async fn terminally_fail_latest_create(
        authority: &cellhv_core_operations::AuthorityHandle,
        vm_id: &str,
    ) {
        let latest = authority
            .latest_create_state(cellhv_core_types::VmId::new(vm_id).unwrap())
            .await
            .unwrap()
            .expect("fixture requires a journaled create");
        let execution = authority.execution_handle();
        let token = cellhv_core_operations::AttemptToken::new("attempt-shim-fail").unwrap();
        let operation_id = latest.operation_id.clone();
        assert!(matches!(
            execution
                .claim_attempt(operation_id.clone(), token.clone())
                .await
                .unwrap(),
            cellhv_core_operations::ClaimResult::Acquired(_)
        ));
        execution
            .finish(
                operation_id,
                token,
                cellhv_core_operations::TerminalOutcome::Failed(
                    serde_json::json!({"code": "RUNTIME_UNAVAILABLE"}),
                ),
            )
            .await
            .unwrap();
    }

    /// B1: a core-managed attach must not report `"ok"` merely because the
    /// mutation was accepted. Here the executor terminally fails the
    /// hot-plug (`RUNTIME_UNAVAILABLE`); the ack must surface that failure
    /// and its journaled code instead of a success the guest never got.
    #[tokio::test]
    async fn core_managed_attach_reports_the_executors_terminal_failure() {
        struct FailingAttachRuntime {
            calls: Arc<std::sync::atomic::AtomicUsize>,
        }

        #[async_trait::async_trait]
        impl cellhv_core_executor::CoreVmRuntime for FailingAttachRuntime {
            async fn execute(
                &self,
                operation: cellhv_core_operations::OperationJournalEntry,
            ) -> std::result::Result<Option<serde_json::Value>, cellhv_core_executor::RuntimeFailure>
            {
                self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                assert_eq!(
                    operation.operation.kind,
                    cellhv_core_types::OperationKind::AttachVolume
                );
                Err(cellhv_core_executor::RuntimeFailure::AttachDiskBufferedIo)
            }
        }

        let (server, authority, _dir, _join) = shim_server().await;
        let spec = r#"{"name":"vm-attach","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
        proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(
                submit_meta("1"),
                "vm-attach",
                "vm-attach",
                spec,
            )),
        )
        .await
        .expect("generation-1 create must be accepted");

        // Converge the create so the attach is admitted against a live VM.
        let execution = authority.execution_handle();
        let latest = authority
            .latest_create_state(cellhv_core_types::VmId::new("vm-attach").unwrap())
            .await
            .unwrap()
            .unwrap();
        let token = cellhv_core_operations::AttemptToken::new("attempt-create-ok").unwrap();
        let create_id = latest.operation_id.clone();
        assert!(matches!(
            execution
                .claim_attempt(create_id.clone(), token.clone())
                .await
                .unwrap(),
            cellhv_core_operations::ClaimResult::Acquired(_)
        ));
        execution
            .finish(
                create_id,
                token,
                cellhv_core_operations::TerminalOutcome::Succeeded(Some(
                    serde_json::json!({"runtime": "created"}),
                )),
            )
            .await
            .unwrap();

        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let executor = cellhv_core_executor::JournalExecutor::start(
            authority.execution_handle(),
            Arc::new(FailingAttachRuntime {
                calls: calls.clone(),
            }),
            1,
            4,
        )
        .unwrap();

        let attach = tokio::spawn({
            let server = server.clone();
            async move {
                proto::lifecycle_service_server::LifecycleService::attach_volume(
                    &server,
                    Request::new(proto::AttachVolumeRequest {
                        meta: Some(lifecycle_meta("op-attach-fail", "2")),
                        node_id: "node-1".to_string(),
                        volume: Some(proto::VolumeMutationSpec {
                            volume_id: "vol-fail".to_string(),
                            vm_id: "vm-attach".to_string(),
                            volume_spec_json: br#"{"backend_class":"local"}"#.to_vec(),
                        }),
                    }),
                )
                .await
            }
        });

        // The handler submits and then waits; drive the executor once the
        // AttachVolume operation is journaled.
        let attach_id = loop {
            let ready = authority
                .operations()
                .await
                .unwrap()
                .into_iter()
                .find(|entry| {
                    entry.operation.kind == cellhv_core_types::OperationKind::AttachVolume
                });
            if let Some(entry) = ready {
                break entry.operation.id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        let scanned = executor.scan_ready().await.unwrap();
        assert_eq!(
            scanned.scheduled,
            vec![attach_id.clone()],
            "the executor must pick up the journaled attach"
        );

        let resp = attach
            .await
            .expect("the RPC must return an ack, not a transport error")
            .expect("a terminal executor failure is an ack, not an RPC error");
        let result = resp.into_inner().result.expect("ack result meta");
        assert_eq!(result.operation_id, "op-attach-fail");
        assert_ne!(
            result.status.to_ascii_lowercase(),
            "ok",
            "an accepted-then-failed attach must never ack as ok"
        );
        assert_eq!(
            result.status, "failed",
            "the terminal journal state decides the ack status"
        );
        assert_eq!(
            result.error_code, "ATTACH_DISK_BUFFERED_IO",
            "the typed journaled attach-disk cause must survive into the ack"
        );
        assert!(
            result.human_summary.contains("ATTACH_DISK_BUFFERED_IO"),
            "the summary names the cause: {:?}",
            result.human_summary
        );
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the failure came from the executor, not a submit-time refusal"
        );

        let journaled = authority
            .operation(attach_id)
            .await
            .expect("the attach row stays journaled");
        assert_eq!(
            journaled.operation.status,
            cellhv_core_types::OperationStatus::Failed
        );
        executor.shutdown().await.unwrap();
    }

    /// #951: when the bounded wait expires while the Core journal row is
    /// still `Accepted`/`Running`, the agent must report the distinct
    /// `CORE_OPERATION_PENDING` class (marked `FAILED_PRECONDITION`), never a
    /// plain `unavailable` that the CP flattens into `Internal` and later
    /// mislabels `AGENT_REJECTED`. The Core operation here is deliberately
    /// never driven to terminal by an executor.
    #[tokio::test(start_paused = true)]
    async fn core_managed_topology_pending_at_deadline_is_not_a_rejection() {
        let (server, authority, _dir, _join) = shim_server().await;
        let spec = r#"{"name":"vm-pending","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
        proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(
                submit_meta("1"),
                "vm-pending",
                "vm-pending",
                spec,
            )),
        )
        .await
        .expect("generation-1 create must be accepted");

        let latest = authority
            .latest_create_state(cellhv_core_types::VmId::new("vm-pending").unwrap())
            .await
            .unwrap()
            .expect("the create row must be journaled");
        let operation_id = latest.operation_id;
        let journaled = authority
            .operation(operation_id.clone())
            .await
            .expect("the create row must be readable");
        assert_eq!(
            journaled.operation.status,
            cellhv_core_types::OperationStatus::Accepted,
            "the fixture must leave the operation non-terminal"
        );

        let status = await_core_topology_outcome(&authority, &operation_id)
            .await
            .err()
            .expect("a non-terminal operation must not ack success or failure");

        assert_eq!(status.code(), tonic::Code::FailedPrecondition);
        assert_eq!(
            status
                .metadata()
                .get(chv_errors::REFUSAL_REASON_METADATA_KEY)
                .expect("the pending class must carry the refusal marker")
                .to_str()
                .unwrap(),
            chv_errors::CORE_OPERATION_PENDING_MARKER
        );
        assert_eq!(
            status
                .metadata()
                .get(chv_errors::CORE_OPERATION_ID_METADATA_KEY)
                .expect("the pending class must carry the operation id")
                .to_str()
                .unwrap(),
            operation_id.as_str()
        );
        assert!(
            status.message().contains(operation_id.as_str()),
            "the message must name the pending Core operation: {}",
            status.message()
        );

        let journaled = authority
            .operation(operation_id)
            .await
            .expect("the pending row stays journaled");
        assert!(
            matches!(
                journaled.operation.status,
                cellhv_core_types::OperationStatus::Accepted
                    | cellhv_core_types::OperationStatus::Running
            ),
            "the deadline must not change the journal state: {:?}",
            journaled.operation.status
        );
    }

    /// B1 replay: after a first attach accept bumps the VM version, a
    /// redispatch of the same legacy operation id must replay the journaled
    /// request instead of re-reading the (now higher) live version, which
    /// would change the idempotency fingerprint and conflict.
    #[tokio::test]
    async fn core_managed_attach_redispatch_replays_instead_of_conflicting() {
        struct SucceedingAttachRuntime {
            calls: Arc<std::sync::atomic::AtomicUsize>,
        }

        #[async_trait::async_trait]
        impl cellhv_core_executor::CoreVmRuntime for SucceedingAttachRuntime {
            async fn execute(
                &self,
                operation: cellhv_core_operations::OperationJournalEntry,
            ) -> std::result::Result<Option<serde_json::Value>, cellhv_core_executor::RuntimeFailure>
            {
                assert_eq!(
                    operation.operation.kind,
                    cellhv_core_types::OperationKind::AttachVolume
                );
                self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(None)
            }
        }

        let (server, authority, _dir, _join) = shim_server().await;
        let spec = r#"{"name":"vm-replay","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
        proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(
                submit_meta("1"),
                "vm-replay",
                "vm-replay",
                spec,
            )),
        )
        .await
        .expect("generation-1 create must be accepted");

        // Converge the create so the attach is admitted against a live VM.
        let execution = authority.execution_handle();
        let latest = authority
            .latest_create_state(cellhv_core_types::VmId::new("vm-replay").unwrap())
            .await
            .unwrap()
            .unwrap();
        let token = cellhv_core_operations::AttemptToken::new("attempt-create-replay").unwrap();
        let create_id = latest.operation_id.clone();
        assert!(matches!(
            execution
                .claim_attempt(create_id.clone(), token.clone())
                .await
                .unwrap(),
            cellhv_core_operations::ClaimResult::Acquired(_)
        ));
        execution
            .finish(
                create_id,
                token,
                cellhv_core_operations::TerminalOutcome::Succeeded(Some(
                    serde_json::json!({"runtime": "created"}),
                )),
            )
            .await
            .unwrap();

        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let executor = cellhv_core_executor::JournalExecutor::start(
            authority.execution_handle(),
            Arc::new(SucceedingAttachRuntime {
                calls: calls.clone(),
            }),
            1,
            4,
        )
        .unwrap();

        let make_request = || proto::AttachVolumeRequest {
            meta: Some(lifecycle_meta("op-attach-replay", "2")),
            node_id: "node-1".to_string(),
            volume: Some(proto::VolumeMutationSpec {
                volume_id: "vol-replay".to_string(),
                vm_id: "vm-replay".to_string(),
                volume_spec_json: br#"{"backend_class":"local"}"#.to_vec(),
            }),
        };

        // First dispatch: accepted, executed, acked ok.
        let first = tokio::spawn({
            let server = server.clone();
            let request = make_request();
            async move {
                proto::lifecycle_service_server::LifecycleService::attach_volume(
                    &server,
                    Request::new(request),
                )
                .await
            }
        });
        let attach_id = loop {
            let ready = authority
                .operations()
                .await
                .unwrap()
                .into_iter()
                .find(|entry| {
                    entry.operation.kind == cellhv_core_types::OperationKind::AttachVolume
                });
            if let Some(entry) = ready {
                break entry.operation.id;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        executor.scan_ready().await.unwrap();
        let first = first
            .await
            .expect("the RPC must return an ack")
            .expect("the first attach must succeed");
        assert_eq!(first.into_inner().result.expect("ack result").status, "ok");

        let bumped = authority
            .vm(cellhv_core_types::VmId::new("vm-replay").unwrap())
            .await
            .unwrap();
        assert_eq!(
            bumped.resource_version.get(),
            2,
            "the first accept advances the VM version"
        );

        // Redispatch the SAME legacy operation id/generation. The live version
        // is now 2; the handler must replay the journaled request rather than
        // build a fingerprint with the bumped version (which conflicts).
        let second = proto::lifecycle_service_server::LifecycleService::attach_volume(
            &server,
            Request::new(make_request()),
        )
        .await
        .expect("a redispatch of the same operation must replay, not conflict")
        .into_inner()
        .result
        .expect("ack result");
        assert_eq!(second.status, "ok", "the replayed terminal success acks ok");
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the replay must not re-execute the attach"
        );
        let journaled = authority
            .operation(attach_id)
            .await
            .expect("the attach row stays journaled");
        assert_eq!(
            journaled.operation.status,
            cellhv_core_types::OperationStatus::Succeeded
        );
        executor.shutdown().await.unwrap();
    }

    /// The M2.5 dispatch shim: a generation-1 desired-state dispatch (the
    /// control plane's create) routes through the Core authority. The VM
    /// lands in the Core journal at version 1, the NodeCache VM axis is
    /// NOT written directly (it stays a projection of Core execution), and
    /// a verbatim retry of the same operation replays idempotently instead
    /// of double-creating.
    #[tokio::test]
    async fn core_managed_desired_state_create_routes_through_core() {
        let (server, authority, _dir, _join) = shim_server().await;
        let spec = r#"{"name":"vm-new","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
        let make_request = || desired_state_request(submit_meta("1"), "vm-new", "vm-new", spec);

        let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(make_request()),
        )
        .await
        .expect("generation-1 create dispatch must be accepted");
        let result = resp.into_inner().result.unwrap();
        assert_eq!(result.status, "ok");
        assert!(result.human_summary.contains("Accepted"));

        // The authority journal holds the VM at version 1.
        let vm = authority
            .vm(cellhv_core_types::VmId::new("vm-new").unwrap())
            .await
            .expect("VM must exist in the Core journal");
        assert_eq!(vm.resource_version.get(), 1);

        // The NodeCache was not written: the VM axis is projection-only in
        // core-managed mode.
        assert!(
            server
                .cache
                .lock()
                .await
                .get_fragment("vm", "vm-new")
                .is_none(),
            "the shim must never write the cache directly"
        );

        // A verbatim retry (same operation id and generation — the control
        // plane retries the same row) replays instead of double-creating.
        let replay = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(make_request()),
        )
        .await
        .expect("create retry must replay, not fail");
        let replay_result = replay.into_inner().result.unwrap();
        assert_eq!(replay_result.status, "ok");
        assert!(
            replay_result.human_summary.contains("Replay"),
            "retry must surface the replay disposition, got {:?}",
            replay_result.human_summary
        );
        let vm_after = authority
            .vm(cellhv_core_types::VmId::new("vm-new").unwrap())
            .await
            .unwrap();
        assert_eq!(vm_after.resource_version.get(), 1);
    }

    /// #368 C1: a generation-1 re-drive task (a NEW control-plane operation
    /// id for a VM whose journaled create terminally failed) routes through
    /// the Core requeue primitive — a NEW CreateVm operation is journaled
    /// for the residue-idempotent effector, the failed original stays
    /// terminal, and a verbatim retry of the re-drive task converges on the
    /// one requeued operation.
    #[tokio::test]
    async fn core_managed_create_redrive_routes_through_the_requeue_primitive() {
        let (server, authority, _dir, _join) = shim_server().await;
        let spec = r#"{"name":"vm-new","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;

        // The original create task, then its terminal effector failure.
        let create_meta = proto::RequestMeta {
            operation_id: "cp-create-1".to_owned(),
            ..submit_meta("1")
        };
        proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(create_meta, "vm-new", "vm-new", spec)),
        )
        .await
        .expect("original create dispatch must be accepted");
        terminally_fail_latest_create(&authority, "vm-new").await;
        let failed = authority
            .latest_create_state(cellhv_core_types::VmId::new("vm-new").unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            failed.status,
            cellhv_core_types::OperationStatus::Failed,
            "fixture: the create must be terminally failed before the re-drive"
        );

        // The re-drive task: same generation, FRESH operation id (what the
        // orchestrator's re-drive pass issues).
        let redrive_meta = proto::RequestMeta {
            operation_id: "cp-redrive-1".to_owned(),
            ..submit_meta("1")
        };
        let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(
                redrive_meta.clone(),
                "vm-new",
                "vm-new",
                spec,
            )),
        )
        .await
        .expect("re-drive dispatch must be accepted");
        let result = resp.into_inner().result.unwrap();
        assert_eq!(result.status, "ok");
        assert!(result.human_summary.contains("Accepted"));

        // The journal now holds TWO create operations for the VM: the
        // failed original (untouched, still terminal) and the requeued
        // re-drive (accepted, claimable). The live row was never rewritten.
        let operations = authority.operations().await.unwrap();
        let creates = operations
            .iter()
            .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::CreateVm)
            .count();
        assert_eq!(creates, 2);
        let latest = authority
            .latest_create_state(cellhv_core_types::VmId::new("vm-new").unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(latest.status, cellhv_core_types::OperationStatus::Accepted);
        assert_eq!(
            authority
                .vm(cellhv_core_types::VmId::new("vm-new").unwrap())
                .await
                .unwrap()
                .resource_version
                .get(),
            1,
            "the requeue must never rewrite the vms row"
        );

        // A verbatim retry of the re-drive task (the control plane retries
        // the same operation row) converges on the one requeued operation.
        let replay = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(
                redrive_meta,
                "vm-new",
                "vm-new",
                spec,
            )),
        )
        .await
        .expect("re-drive retry must replay, not fail");
        let replay_result = replay.into_inner().result.unwrap();
        assert_eq!(replay_result.status, "ok");
        assert!(replay_result.human_summary.contains("Replay"));
        let operations = authority.operations().await.unwrap();
        let creates = operations
            .iter()
            .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::CreateVm)
            .count();
        assert_eq!(creates, 2, "the retry must not insert a third create");
    }

    /// #368 C1 fence cooperation: while the latest create is incomplete
    /// (in flight or inspect-required), a re-drive dispatch is refused with
    /// FailedPrecondition — never a concurrent second create.
    #[tokio::test]
    async fn core_managed_create_redrive_refuses_an_incomplete_create() {
        let (server, authority, _dir, _join) = shim_server().await;
        let spec = r#"{"name":"vm-new","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
        let create_meta = proto::RequestMeta {
            operation_id: "cp-create-1".to_owned(),
            ..submit_meta("1")
        };
        proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(create_meta, "vm-new", "vm-new", spec)),
        )
        .await
        .unwrap();
        // Leave the create claimed (running) — the in-flight shape.
        let execution = authority.execution_handle();
        let latest = authority
            .latest_create_state(cellhv_core_types::VmId::new("vm-new").unwrap())
            .await
            .unwrap()
            .unwrap();
        let token = cellhv_core_operations::AttemptToken::new("attempt-shim-1").unwrap();
        assert!(matches!(
            execution
                .claim_attempt(latest.operation_id, token)
                .await
                .unwrap(),
            cellhv_core_operations::ClaimResult::Acquired(_)
        ));

        let redrive_meta = proto::RequestMeta {
            operation_id: "cp-redrive-1".to_owned(),
            ..submit_meta("1")
        };
        let error = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(
                redrive_meta,
                "vm-new",
                "vm-new",
                spec,
            )),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code(), tonic::Code::FailedPrecondition);
        // No second create was journaled.
        let operations = authority.operations().await.unwrap();
        assert_eq!(operations.len(), 1);
    }

    /// #368 review round 2 — joins the two separately-pinned halves of the
    /// crash-recovery loop on the agent side: a re-drive claimed by the
    /// executor and interrupted by a process crash surfaces as
    /// InspectRequired after the restart classification; the operator
    /// resolves it as Failed through the REAL resolve RPC, and P1's
    /// `apply_core_create_states` then reports the VM as
    /// `runtime_status="Failed"` with the resolution code — the exact
    /// telemetry state the control plane's `redrive_failed_creates` pass
    /// keys on. The CP half of the join is pinned in
    /// chv-controlplane-service
    /// (`redrive_rearms_after_operator_resolves_inspect_required`), which
    /// consumes this exact report shape through the real telemetry
    /// ingestion.
    #[tokio::test]
    async fn resolve_inspect_required_as_failed_reports_failed_state_for_redrive() {
        let (server, authority, dir, join) = shim_server().await;
        let spec = r#"{"name":"vm-new","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;

        // The #368 shape: the original create terminally fails, then the
        // re-drive dispatch requeues a fresh journaled create.
        let create_meta = proto::RequestMeta {
            operation_id: "cp-create-1".to_owned(),
            ..submit_meta("1")
        };
        proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(create_meta, "vm-new", "vm-new", spec)),
        )
        .await
        .expect("original create dispatch must be accepted");
        terminally_fail_latest_create(&authority, "vm-new").await;

        let redrive_meta = proto::RequestMeta {
            operation_id: "cp-redrive-1".to_owned(),
            ..submit_meta("1")
        };
        proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(
                redrive_meta,
                "vm-new",
                "vm-new",
                spec,
            )),
        )
        .await
        .expect("re-drive dispatch must be accepted");

        // The agent claims the requeued create, then the process dies
        // mid-run (the crash-during-re-drive window).
        let latest = authority
            .latest_create_state(cellhv_core_types::VmId::new("vm-new").unwrap())
            .await
            .unwrap()
            .expect("requeued create");
        let execution = authority.execution_handle();
        let token = cellhv_core_operations::AttemptToken::new("attempt-crash").unwrap();
        assert!(matches!(
            execution
                .claim_attempt(latest.operation_id.clone(), token)
                .await
                .unwrap(),
            cellhv_core_operations::ClaimResult::Acquired(_)
        ));
        // Crash + restart: shut the actor down, reopen the journal, and
        // run the restart classification (the existing M2.4 machinery).
        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
        let service =
            cellhv_core_operations::OperationService::open_existing(&dir.path().join("core.db"))
                .unwrap();
        let (authority, join) = cellhv_core_operations::AuthorityActor::spawn(service, 16).unwrap();
        let classified = authority
            .execution_handle()
            .classify_restart_interrupted()
            .await
            .unwrap();
        assert_eq!(
            classified.len(),
            1,
            "the interrupted re-drive must be classified for operator resolution"
        );

        // While the re-drive is inspect-required, P1 must NOT report the
        // VM Failed: a rebuild-seeded fragment (reported as its desired
        // state) is flipped to Pending by the latest-create merge — the
        // signal that holds the CP's re-drive selection closed.
        let pre_resolve = crate::reconcile::apply_core_create_states(
            vec![crate::vm_runtime::VmRecord {
                vm_id: "vm-new".to_owned(),
                observed_generation: "1".to_owned(),
                runtime_status: "Running".to_owned(),
                health_status: "Unknown".to_owned(),
                last_error: None,
                consecutive_failures: 0,
                cpus: 1,
                memory_bytes: 1024,
            }],
            authority.latest_create_states().await.unwrap(),
        );
        assert_eq!(pre_resolve.len(), 1, "one record reported: {pre_resolve:?}");
        assert_eq!(
            pre_resolve[0].runtime_status, "Pending",
            "an inspect-required create must report Pending, never Failed nor the desired phantom"
        );

        // The operator resolves the inspect-required re-drive as Failed
        // through the real RPC surface (the agent-shim resolve seam).
        let latest = authority
            .latest_create_state(cellhv_core_types::VmId::new("vm-new").unwrap())
            .await
            .unwrap()
            .expect("requeued create");
        let mut resolved_server = test_server();
        resolved_server.core_authority = Some(authority.clone());
        let resp =
            proto::lifecycle_service_server::LifecycleService::resolve_inspect_required_operation(
                &resolved_server,
                Request::new(proto::ResolveInspectRequiredOperationRequest {
                    meta: Some(submit_meta("1")),
                    vm_id: "vm-new".to_string(),
                    operation_id: latest.operation_id.as_str().to_string(),
                    disposition: "failed".to_string(),
                    note: "operator verified the backend did not recover".to_string(),
                }),
            )
            .await
            .expect("resolve must succeed against the real authority");
        assert_eq!(resp.into_inner().result.unwrap().status, "ok");

        // P1: the merged report now carries the Failed state with the
        // resolution code — the exact VmStateReport payload
        // (runtime_status="Failed", last_error="OPERATOR_RESOLUTION",
        // observed_generation="0") the CP-side counterpart test consumes.
        let merged = crate::reconcile::apply_core_create_states(
            Vec::new(),
            authority.latest_create_states().await.unwrap(),
        );
        assert_eq!(
            merged.len(),
            1,
            "the failed create must be reported: {merged:?}"
        );
        assert_eq!(merged[0].vm_id, "vm-new");
        assert_eq!(merged[0].runtime_status, "Failed");
        assert_eq!(
            merged[0].last_error.as_deref(),
            Some("OPERATOR_RESOLUTION"),
            "the public-safe resolution code must ride the report"
        );
        assert_eq!(merged[0].observed_generation, "0");

        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    /// #368 C1: a duplicate create dispatch after the create converged is
    /// an idempotent success — no new operation, no requeue.
    #[tokio::test]
    async fn core_managed_create_dispatch_after_success_acks_idempotently() {
        let (server, authority, _dir, _join) = shim_server().await;
        let spec = r#"{"name":"vm-new","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
        let create_meta = proto::RequestMeta {
            operation_id: "cp-create-1".to_owned(),
            ..submit_meta("1")
        };
        proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(create_meta, "vm-new", "vm-new", spec)),
        )
        .await
        .unwrap();
        // The create succeeds.
        let execution = authority.execution_handle();
        let latest = authority
            .latest_create_state(cellhv_core_types::VmId::new("vm-new").unwrap())
            .await
            .unwrap()
            .unwrap();
        let token = cellhv_core_operations::AttemptToken::new("attempt-shim-1").unwrap();
        let succeeded_id = latest.operation_id.clone();
        execution
            .claim_attempt(succeeded_id.clone(), token.clone())
            .await
            .unwrap();
        execution
            .finish(
                succeeded_id,
                token,
                cellhv_core_operations::TerminalOutcome::Succeeded(Some(
                    serde_json::json!({"runtime": "created"}),
                )),
            )
            .await
            .unwrap();

        // A NEW generation-1 task for the converged VM acks ok without
        // journaling anything.
        let duplicate_meta = proto::RequestMeta {
            operation_id: "cp-other-1".to_owned(),
            ..submit_meta("1")
        };
        let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(
                duplicate_meta,
                "vm-new",
                "vm-new",
                spec,
            )),
        )
        .await
        .expect("duplicate dispatch after convergence must ack ok");
        let result = resp.into_inner().result.unwrap();
        assert_eq!(result.status, "ok");
        assert_eq!(authority.operations().await.unwrap().len(), 1);
    }

    /// Converge a just-accepted create row so an update is admitted against
    /// a live, settled VM (the real control-plane ordering).
    async fn converge_latest_create(
        authority: &cellhv_core_operations::AuthorityHandle,
        vm_id: &str,
        token: &str,
    ) {
        let latest = authority
            .latest_create_state(cellhv_core_types::VmId::new(vm_id).unwrap())
            .await
            .unwrap()
            .expect("create row must be journaled");
        let token = cellhv_core_operations::AttemptToken::new(token).unwrap();
        let operation_id = latest.operation_id.clone();
        assert!(matches!(
            authority
                .execution_handle()
                .claim_attempt(operation_id.clone(), token.clone())
                .await
                .unwrap(),
            cellhv_core_operations::ClaimResult::Acquired(_)
        ));
        authority
            .execution_handle()
            .finish(
                operation_id,
                token,
                cellhv_core_operations::TerminalOutcome::Succeeded(Some(
                    serde_json::json!({"runtime": "created"}),
                )),
            )
            .await
            .unwrap();
    }

    /// A generation-2 desired-state dispatch (resize carries the next
    /// generation) routes through the Core compute-only `UpdateVm` contract:
    /// the journaled target is accepted, the ack waits for the executor's
    /// terminal state, the retry replays identically, and the status surface
    /// observes the same identity.
    #[tokio::test]
    async fn core_managed_desired_state_update_routes_through_core() {
        let (server, authority, _dir, _join) = shim_server().await;
        let vm_id = "vm-update";
        let create_spec = format!(
            r#"{{"name":"{vm_id}","cpus":2,"memory_bytes":2048,"kernel_path":"/dev/null","disks":[],"nics":[]}}"#
        );
        let create_meta = lifecycle_meta("cp-create-update", "1");
        proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(
                create_meta,
                vm_id,
                vm_id,
                &create_spec,
            )),
        )
        .await
        .expect("generation-1 create must be accepted");
        converge_latest_create(&authority, vm_id, "attempt-create-update").await;

        let update_spec = format!(
            r#"{{"name":"{vm_id}","cpus":4,"memory_bytes":4096,"kernel_path":"/dev/null","disks":[],"nics":[]}}"#
        );
        let update_meta = lifecycle_meta("cp-update-1", "2");
        let make_request =
            || desired_state_request(update_meta.clone(), vm_id, vm_id, &update_spec);
        let resp = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(make_request()),
        )
        .await
        .expect("generation-2 update must be accepted");
        let result = resp.into_inner().result.unwrap();
        assert_eq!(
            result.status,
            chv_common::ACK_STATUS_IN_PROGRESS,
            "an accepted update is not success until the executor reaches terminal"
        );

        let vm = authority
            .vm(cellhv_core_types::VmId::new(vm_id).unwrap())
            .await
            .unwrap();
        assert_eq!((vm.compute.vcpus, vm.compute.memory_bytes), (4, 4096));
        assert_eq!(vm.resource_version.get(), 2);
        assert_eq!(
            vm.requested_power_state,
            cellhv_core_types::RequestedPowerState::Running
        );

        let derived = crate::legacy_core_adapter::legacy_operation_id(
            "node-1",
            &cellhv_core_types::VmId::new(vm_id).unwrap(),
            "cp-update-1",
        )
        .unwrap();
        let entry = authority.operation(derived.clone()).await.unwrap();
        assert_eq!(
            entry.operation.kind,
            cellhv_core_types::OperationKind::UpdateVm
        );
        assert_eq!(
            entry.request_metadata.as_ref().unwrap().legacy_generation,
            Some(2)
        );

        // The status surface observes the same journaled identity.
        let observed = observed_operation(
            observe_core_status(
                &server,
                core_status_request("cp-update-1", proto::CoreOperationKind::UpdateVm, vm_id, 2),
            )
            .await
            .unwrap(),
        );
        assert_eq!(observed.state, proto::CoreOperationState::Accepted as i32);

        // A verbatim retry replays the journal without a second operation.
        let replay = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(make_request()),
        )
        .await
        .expect("verbatim retry must replay");
        assert_eq!(
            replay.into_inner().result.unwrap().status,
            chv_common::ACK_STATUS_IN_PROGRESS
        );
        assert_eq!(
            authority
                .operations()
                .await
                .unwrap()
                .iter()
                .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::UpdateVm)
                .count(),
            1
        );

        // A changed payload under the same operation id is refused rather
        // than silently treated as a replay of the journaled target.
        let changed_spec = format!(
            r#"{{"name":"{vm_id}","cpus":8,"memory_bytes":4096,"kernel_path":"/dev/null","disks":[],"nics":[]}}"#
        );
        let changed = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(
                update_meta.clone(),
                vm_id,
                vm_id,
                &changed_spec,
            )),
        )
        .await
        .unwrap_err();
        assert_eq!(changed.code(), tonic::Code::InvalidArgument);
        assert_eq!(
            authority
                .vm(cellhv_core_types::VmId::new(vm_id).unwrap())
                .await
                .unwrap()
                .compute
                .vcpus,
            4,
            "a refused retry must not mutate the target"
        );

        // Converge the update; the retry now reports the terminal success and
        // the status surface reports Succeeded.
        let claim_token = cellhv_core_operations::AttemptToken::new("attempt-update-1").unwrap();
        assert!(matches!(
            authority
                .execution_handle()
                .claim_attempt(derived.clone(), claim_token.clone())
                .await
                .unwrap(),
            cellhv_core_operations::ClaimResult::Acquired(_)
        ));
        authority
            .execution_handle()
            .finish(
                derived.clone(),
                claim_token,
                cellhv_core_operations::TerminalOutcome::Succeeded(None),
            )
            .await
            .unwrap();
        let done = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(make_request()),
        )
        .await
        .expect("terminal retry must replay");
        let done = done.into_inner().result.unwrap();
        assert_eq!(done.status, chv_common::ACK_STATUS_OK);
        let observed = observed_operation(
            observe_core_status(
                &server,
                core_status_request("cp-update-1", proto::CoreOperationKind::UpdateVm, vm_id, 2),
            )
            .await
            .unwrap(),
        );
        assert_eq!(observed.state, proto::CoreOperationState::Succeeded as i32);

        // A terminal Unsupported outcome (e.g. running live resize refused
        // before any VMM side effect) replays as failed with its typed code.
        let unsupported_spec = format!(
            r#"{{"name":"{vm_id}","cpus":4,"memory_bytes":8192,"kernel_path":"/dev/null","disks":[],"nics":[]}}"#
        );
        let unsupported_meta = lifecycle_meta("cp-update-2", "3");
        let accepted = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(
                unsupported_meta.clone(),
                vm_id,
                vm_id,
                &unsupported_spec,
            )),
        )
        .await
        .expect("update must be accepted");
        assert_eq!(
            accepted.into_inner().result.unwrap().status,
            chv_common::ACK_STATUS_IN_PROGRESS
        );
        let unsupported_id = crate::legacy_core_adapter::legacy_operation_id(
            "node-1",
            &cellhv_core_types::VmId::new(vm_id).unwrap(),
            "cp-update-2",
        )
        .unwrap();
        let token = cellhv_core_operations::AttemptToken::new("attempt-update-2").unwrap();
        assert!(matches!(
            authority
                .execution_handle()
                .claim_attempt(unsupported_id.clone(), token.clone())
                .await
                .unwrap(),
            cellhv_core_operations::ClaimResult::Acquired(_)
        ));
        authority
            .execution_handle()
            .finish(
                unsupported_id,
                token,
                cellhv_core_operations::TerminalOutcome::Unsupported(serde_json::json!({
                    "code": "RESIZE_UNSUPPORTED",
                    "reason": "running live resize is unsupported",
                })),
            )
            .await
            .unwrap();
        let failed = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(
                unsupported_meta,
                vm_id,
                vm_id,
                &unsupported_spec,
            )),
        )
        .await
        .expect("terminal failure must replay as a failed ack");
        let failed = failed.into_inner().result.unwrap();
        assert_eq!(failed.status, chv_common::ACK_STATUS_FAILED);
        assert_eq!(failed.error_code, "RESIZE_UNSUPPORTED");
    }

    /// Immutable legacy spec fields disagreeing with the current Core
    /// definition are rejected at the shim BEFORE Core journals or persists
    /// anything; only compute may change.
    #[tokio::test]
    async fn core_managed_desired_state_update_rejects_immutable_fields_before_core_reservation() {
        let (server, authority, _dir, _join) = shim_server().await;
        let vm_id = "vm-update-immutable";
        let create_spec = format!(
            r#"{{"name":"{vm_id}","cpus":2,"memory_bytes":2048,"kernel_path":"/dev/null","disks":[],"nics":[]}}"#
        );
        proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(
                lifecycle_meta("cp-create-immutable", "1"),
                vm_id,
                vm_id,
                &create_spec,
            )),
        )
        .await
        .expect("generation-1 create must be accepted");
        converge_latest_create(&authority, vm_id, "attempt-create-immutable").await;

        let cases: Vec<(&str, String)> = vec![
            (
                "name",
                r#"{"name":"other","cpus":4,"memory_bytes":4096,"kernel_path":"/dev/null","disks":[],"nics":[]}"#
                    .to_string(),
            ),
            (
                "boot",
                format!(
                    r#"{{"name":"{vm_id}","cpus":4,"memory_bytes":4096,"kernel_path":"/other-kernel","disks":[],"nics":[]}}"#
                ),
            ),
            (
                "requested_power_state",
                format!(
                    r#"{{"name":"{vm_id}","cpus":4,"memory_bytes":4096,"kernel_path":"/dev/null","desired_state":"Stopped","disks":[],"nics":[]}}"#
                ),
            ),
            (
                "cloud_init_userdata",
                format!(
                    r##"{{"name":"{vm_id}","cpus":4,"memory_bytes":4096,"kernel_path":"/dev/null","cloud_init_userdata":"#cloud-config","disks":[],"nics":[]}}"##
                ),
            ),
            (
                "storage",
                format!(
                    r#"{{"name":"{vm_id}","cpus":4,"memory_bytes":4096,"kernel_path":"/dev/null","disks":[{{"volume_id":"vol-immutable"}}],"nics":[]}}"#
                ),
            ),
        ];
        for (index, (label, spec)) in cases.into_iter().enumerate() {
            let meta = lifecycle_meta(&format!("cp-update-immutable-{index}"), "2");
            let error = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
                &server,
                Request::new(desired_state_request(meta, vm_id, vm_id, &spec)),
            )
            .await
            .expect_err(label);
            assert_eq!(
                error.code(),
                tonic::Code::InvalidArgument,
                "{label} must be rejected before Core reservation"
            );
        }

        let vm = authority
            .vm(cellhv_core_types::VmId::new(vm_id).unwrap())
            .await
            .unwrap();
        assert_eq!(vm.resource_version.get(), 1, "no update may be journaled");
        assert_eq!((vm.compute.vcpus, vm.compute.memory_bytes), (2, 2048));
        assert_eq!(
            authority
                .operations()
                .await
                .unwrap()
                .iter()
                .filter(|entry| entry.operation.kind == cellhv_core_types::OperationKind::UpdateVm)
                .count(),
            0
        );
    }

    /// A delayed update carrying an older control-plane generation is
    /// rejected by the Core generation fence before its definition can
    /// overwrite a newer accepted target.
    #[tokio::test]
    async fn core_managed_desired_state_update_stale_generation_is_fenced() {
        let (server, authority, _dir, _join) = shim_server().await;
        let vm_id = "vm-update-stale";
        let spec = |cpus: u32| {
            format!(
                r#"{{"name":"{vm_id}","cpus":{cpus},"memory_bytes":2048,"kernel_path":"/dev/null","disks":[],"nics":[]}}"#
            )
        };
        proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(
                lifecycle_meta("cp-create-stale", "1"),
                vm_id,
                vm_id,
                &spec(2),
            )),
        )
        .await
        .expect("generation-1 create must be accepted");
        converge_latest_create(&authority, vm_id, "attempt-create-stale").await;

        let newer = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(
                lifecycle_meta("cp-update-newer", "3"),
                vm_id,
                vm_id,
                &spec(6),
            )),
        )
        .await
        .expect("newer update must be accepted");
        assert_eq!(
            newer.into_inner().result.unwrap().status,
            chv_common::ACK_STATUS_IN_PROGRESS
        );

        let stale = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(
                lifecycle_meta("cp-update-older", "2"),
                vm_id,
                vm_id,
                &spec(3),
            )),
        )
        .await
        .expect_err("older new operation must be fenced");
        assert_eq!(stale.code(), tonic::Code::FailedPrecondition);

        let vm = authority
            .vm(cellhv_core_types::VmId::new(vm_id).unwrap())
            .await
            .unwrap();
        assert_eq!((vm.compute.vcpus, vm.compute.memory_bytes), (6, 2048));
        assert_eq!(vm.resource_version.get(), 2);
    }

    /// Direct `resize_vm` in core-managed mode routes through the same
    /// compute-only `UpdateVm` contract and waits for the executor's terminal
    /// journal outcome rather than acking success at accept time.
    #[tokio::test]
    async fn core_managed_direct_resize_routes_through_core_update() {
        let (server, authority, _dir, _join) = shim_server().await;
        let vm_id = "vm-direct-resize";
        let create_spec = format!(
            r#"{{"name":"{vm_id}","cpus":2,"memory_bytes":2048,"kernel_path":"/dev/null","disks":[],"nics":[]}}"#
        );
        proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(
                lifecycle_meta("cp-create-resize", "1"),
                vm_id,
                vm_id,
                &create_spec,
            )),
        )
        .await
        .expect("generation-1 create must be accepted");
        converge_latest_create(&authority, vm_id, "attempt-create-resize").await;

        let request = || proto::ResizeVmRequest {
            meta: Some(lifecycle_meta("cp-direct-resize", "2")),
            node_id: "node-1".to_string(),
            vm_id: vm_id.to_string(),
            desired_vcpus: Some(4),
            desired_memory_bytes: None,
        };
        let resp = proto::lifecycle_service_server::LifecycleService::resize_vm(
            &server,
            Request::new(request()),
        )
        .await
        .expect("direct resize must be accepted");
        assert_eq!(
            resp.into_inner().result.unwrap().status,
            chv_common::ACK_STATUS_IN_PROGRESS
        );

        let vm = authority
            .vm(cellhv_core_types::VmId::new(vm_id).unwrap())
            .await
            .unwrap();
        assert_eq!(
            (vm.compute.vcpus, vm.compute.memory_bytes),
            (4, 2048),
            "absent resize fields keep the current compute value"
        );
        let derived = crate::legacy_core_adapter::legacy_operation_id(
            "node-1",
            &cellhv_core_types::VmId::new(vm_id).unwrap(),
            "cp-direct-resize",
        )
        .unwrap();
        let entry = authority.operation(derived.clone()).await.unwrap();
        assert_eq!(
            entry.operation.kind,
            cellhv_core_types::OperationKind::UpdateVm
        );

        let replay = proto::lifecycle_service_server::LifecycleService::resize_vm(
            &server,
            Request::new(request()),
        )
        .await
        .expect("retry must replay");
        assert_eq!(
            replay.into_inner().result.unwrap().status,
            chv_common::ACK_STATUS_IN_PROGRESS
        );

        let token = cellhv_core_operations::AttemptToken::new("attempt-direct-resize").unwrap();
        assert!(matches!(
            authority
                .execution_handle()
                .claim_attempt(derived.clone(), token.clone())
                .await
                .unwrap(),
            cellhv_core_operations::ClaimResult::Acquired(_)
        ));
        authority
            .execution_handle()
            .finish(
                derived,
                token,
                cellhv_core_operations::TerminalOutcome::Succeeded(None),
            )
            .await
            .unwrap();
        let done = proto::lifecycle_service_server::LifecycleService::resize_vm(
            &server,
            Request::new(request()),
        )
        .await
        .expect("terminal retry must replay");
        assert_eq!(
            done.into_inner().result.unwrap().status,
            chv_common::ACK_STATUS_OK
        );
    }

    /// Legacy (non-core-authority) `resize_vm` must not flatten a post-send
    /// `OutcomeUnknown` into an opaque internal status: its error code stays
    /// legible and it remains a non-terminal dispatch failure for retry.
    #[tokio::test]
    async fn legacy_resize_preserves_outcome_unknown_status() {
        let (server, mock, _dir) = test_server_with_mock_runtime();
        mock.fail_next_resize_with(ChvError::OutcomeUnknown {
            operation: "vm.resize for vm vm-legacy-resize".to_string(),
            reason: "reply lost after send".to_string(),
        });
        let error = proto::lifecycle_service_server::LifecycleService::resize_vm(
            &server,
            Request::new(proto::ResizeVmRequest {
                meta: Some(test_meta("2")),
                node_id: "node-1".to_string(),
                vm_id: "vm-legacy-resize".to_string(),
                desired_vcpus: Some(4),
                desired_memory_bytes: None,
            }),
        )
        .await
        .expect_err("OutcomeUnknown must stay a gRPC error for retry");
        assert_eq!(error.code(), tonic::Code::Internal);
        assert!(
            error
                .message()
                .contains("OUTCOME_UNKNOWN: outcome unknown for"),
            "typed outcome-unknown code must survive the legacy handler: {:?}",
            error.message()
        );
    }

    /// The routing decision must never guess: every non-canonical
    /// generation — non-numeric, empty, zero, leading zeros, signed
    /// forms, surrounding whitespace, or out of i64 range — is rejected
    /// as InvalidArgument BEFORE the stale gate and the authority. The
    /// cache is seeded so the VM is already in the projection: the code
    /// must not depend on projection state (a malformed generation is
    /// InvalidArgument whether or not a projection entry exists, never
    /// a stale-gate FailedPrecondition).
    #[tokio::test]
    async fn core_managed_desired_state_rejects_unparseable_generation() {
        let mut server = test_server();
        server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
        // Seed the projection so the stale-gate branch is live for this VM:
        // the malformed-generation rejection must fire before it.
        {
            let mut cache = server.cache.lock().await;
            cache.observe_generation("vm", "vm-x", "1");
        }
        let spec = r#"{"name":"vm-x","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
        for malformed in [
            "not-a-number",
            "",
            "0",
            "00",
            "01",
            "+1",
            "-1",
            " 1",
            "1 ",
            // i64::MAX + 1 and u64::MAX: generations are control-plane
            // i64 sequence values; anything larger is out of range, not
            // an update task.
            "9223372036854775808",
            "18446744073709551615",
        ] {
            let error = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
                &server,
                Request::new(desired_state_request(
                    test_meta(malformed),
                    "vm-x",
                    "vm-x",
                    spec,
                )),
            )
            .await
            .unwrap_err();
            assert_eq!(
                error.code(),
                tonic::Code::InvalidArgument,
                "generation {malformed:?} must be rejected as invalid argument"
            );
        }
    }

    /// The fragment's generation must agree with the task's: a divergence
    /// is malformed dispatch data (the control plane sets both from the
    /// same accept-time value), rejected before any authority access.
    #[tokio::test]
    async fn core_managed_desired_state_rejects_fragment_generation_divergence() {
        let mut server = test_server();
        server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
        let spec = r#"{"name":"vm-x","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
        let mut request = desired_state_request(test_meta("1"), "vm-x", "vm-x", spec);
        request.fragment.as_mut().unwrap().generation = "5".to_string();
        let error = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(request),
        )
        .await
        .unwrap_err();
        assert_eq!(
            error.code(),
            tonic::Code::InvalidArgument,
            "a fragment/meta generation divergence must never be arbitrated or guessed"
        );
    }

    /// A fragment whose identity disagrees with the request's VM id is
    /// malformed dispatch data, rejected before any authority access.
    #[tokio::test]
    async fn core_managed_desired_state_rejects_fragment_identity_mismatch() {
        let mut server = test_server();
        server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
        let spec = r#"{"name":"vm-x","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
        let error = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(
                test_meta("1"),
                "vm-x",
                "some-other-vm",
                spec,
            )),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code(), tonic::Code::InvalidArgument);
    }

    /// The same stale-generation gate as the legacy branch: a dispatch
    /// older than the last projected outcome is rejected before Core sees
    /// it (the disconnected handle would surface as Unavailable if the
    /// submission were attempted).
    #[tokio::test]
    async fn core_managed_desired_state_rejects_stale_generation() {
        let mut server = test_server();
        server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
        {
            let mut cache = server.cache.lock().await;
            cache.observe_generation("vm", "vm-old", "5");
        }
        let spec = r#"{"name":"vm-old","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[],"nics":[]}"#;
        let error = proto::reconcile_service_server::ReconcileService::apply_vm_desired_state(
            &server,
            Request::new(desired_state_request(
                test_meta("3"),
                "vm-old",
                "vm-old",
                spec,
            )),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code(), tonic::Code::FailedPrecondition);
    }

    /// Node-operator state transitions (drain/maintenance/scheduling) are not
    /// lifecycle effectors: they must keep working in core-managed mode so
    /// operators can still drain or maintain a node.
    #[tokio::test]
    async fn core_managed_operator_node_state_remains_available() {
        let mut server = test_server();
        server.core_authority = Some(cellhv_core_operations::AuthorityHandle::disconnected());
        let resp = proto::lifecycle_service_server::LifecycleService::drain_node(
            &server,
            Request::new(proto::DrainNodeRequest {
                meta: Some(test_meta("5")),
                node_id: "node-1".to_string(),
                ..Default::default()
            }),
        )
        .await;
        assert!(resp.is_ok());
        assert_eq!(server.cache.lock().await.node_state, "Draining");
    }

    // -----------------------------------------------------------------
    // ADR-029 §1–§3: agent TCP mTLS listener (E01.2b).
    // -----------------------------------------------------------------

    struct TcpTestCa {
        params: rcgen::CertificateParams,
        key: rcgen::KeyPair,
        cert_pem: Vec<u8>,
        cert_der: Vec<u8>,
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
            Self {
                params,
                key,
                cert_pem: cert.pem().into_bytes(),
                cert_der: cert.der().to_vec(),
            }
        }

        fn issue(&self, common_name: &str, server: bool) -> (Vec<u8>, Vec<u8>) {
            use rcgen::string::Ia5String;

            let key = rcgen::KeyPair::generate().expect("leaf keypair");
            let mut params = rcgen::CertificateParams::default();
            params.distinguished_name = rcgen::DistinguishedName::new();
            params
                .distinguished_name
                .push(rcgen::DnType::CommonName, common_name);
            params.is_ca = rcgen::IsCa::NoCa;
            params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
            params.extended_key_usages = vec![if server {
                rcgen::ExtendedKeyUsagePurpose::ServerAuth
            } else {
                rcgen::ExtendedKeyUsagePurpose::ClientAuth
            }];
            if server {
                params.subject_alt_names.push(rcgen::SanType::DnsName(
                    Ia5String::try_from("localhost").expect("DNS SAN"),
                ));
                params.subject_alt_names.push(rcgen::SanType::IpAddress(
                    std::net::Ipv4Addr::LOCALHOST.into(),
                ));
            }
            let issuer = rcgen::Issuer::from_params(&self.params, &self.key);
            let cert = params.signed_by(&key, &issuer).expect("leaf certificate");
            (cert.pem().into_bytes(), key.serialize_pem().into_bytes())
        }
    }

    struct TcpTestPki {
        server_ca: TcpTestCa,
        client_ca: TcpTestCa,
        server_cert: Vec<u8>,
        server_key: Vec<u8>,
    }

    impl TcpTestPki {
        fn new() -> Self {
            // ring is the workspace-wide rustls provider. Process-level
            // installation is required before any TLS handshake in tests.
            static INSTALL: std::sync::Once = std::sync::Once::new();
            INSTALL.call_once(|| {
                #[allow(deprecated)]
                let _ = rustls::crypto::ring::default_provider().install_default();
            });
            let server_ca = TcpTestCa::new("agent-server-ca");
            let client_ca = TcpTestCa::new("control-plane-client-ca");
            let (server_cert, server_key) = server_ca.issue("node-1", true);
            Self {
                server_ca,
                client_ca,
                server_cert,
                server_key,
            }
        }

        fn listener_config(&self, allowed_client_identity: &str) -> TcpListenerConfig {
            TcpListenerConfig::from_pem(
                self.server_cert.clone(),
                self.server_key.clone(),
                self.client_ca.cert_pem.clone(),
                allowed_client_identity,
            )
            .expect("valid TCP listener config")
        }

        fn client_tls(
            &self,
            client_cert: Vec<u8>,
            client_key: Vec<u8>,
        ) -> tonic::transport::ClientTlsConfig {
            tonic::transport::ClientTlsConfig::new()
                .ca_certificate(Certificate::from_pem(self.server_ca.cert_pem.clone()))
                .identity(Identity::from_pem(client_cert, client_key))
                .domain_name("localhost")
        }
    }

    async fn spawn_tcp_agent(
        pki: &TcpTestPki,
        auth: AgentAuth,
        allowed_client_identity: &str,
    ) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral TCP port");
        let addr = listener.local_addr().expect("listener addr");
        let tls = pki.listener_config(allowed_client_identity);
        let server = test_server().with_agent_auth(auth);
        let handle = tokio::spawn(async move {
            let _ = server.serve_tcp_listener(listener, tls).await;
        });
        (addr, handle)
    }

    async fn connect_tcp_reconcile(
        addr: SocketAddr,
        tls: tonic::transport::ClientTlsConfig,
    ) -> proto::reconcile_service_client::ReconcileServiceClient<tonic::transport::Channel> {
        let channel =
            tonic::transport::Endpoint::try_from(format!("https://localhost:{}", addr.port()))
                .expect("endpoint")
                .tls_config(tls)
                .expect("client TLS config")
                .connect()
                .await
                .expect("mTLS connect");
        proto::reconcile_service_client::ReconcileServiceClient::new(channel)
    }

    fn tcp_test_auth() -> AgentAuth {
        AgentAuth::new(TEST_AGENT_TOKEN, false, Vec::new())
    }

    /// Complete a real mTLS handshake and return the DER of the certificate
    /// the listener presented. Used by the reload test: a tonic client hides
    /// the peer chain, and the assertion is specifically about which leaf
    /// serial is on the wire.
    async fn presented_server_certificate(
        addr: SocketAddr,
        pki: &TcpTestPki,
    ) -> Result<Vec<u8>, String> {
        use rustls::pki_types::pem::PemObject;

        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(rustls::pki_types::CertificateDer::from(
                pki.server_ca.cert_der.clone(),
            ))
            .map_err(|e| format!("cannot add the test server CA: {e}"))?;

        let (client_cert, client_key) = pki.client_ca.issue("chv-controlplane-client", false);
        let cert_chain = vec![
            rustls::pki_types::CertificateDer::from_pem_slice(&client_cert)
                .map_err(|e| format!("cannot parse the test client certificate: {e}"))?,
        ];
        let key = rustls::pki_types::PrivateKeyDer::from_pem_slice(&client_key)
            .map_err(|e| format!("cannot parse the test client key: {e}"))?;

        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("cannot build the test TLS versions: {e}"))?
            .with_root_certificates(roots)
            .with_client_auth_cert(cert_chain, key)
            .map_err(|e| format!("cannot build the test client identity: {e}"))?;

        let tcp = tokio::net::TcpStream::connect(addr)
            .await
            .map_err(|e| format!("cannot connect to the agent listener: {e}"))?;
        let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
        let server_name = rustls::pki_types::ServerName::try_from("localhost")
            .map_err(|e| format!("invalid test server name: {e}"))?
            .to_owned();
        let stream = connector
            .connect(server_name, tcp)
            .await
            .map_err(|e| format!("the mTLS handshake failed: {e}"))?;
        let (_, session) = stream.get_ref();
        session
            .peer_certificates()
            .and_then(|certs| certs.first())
            .map(|cert| cert.as_ref().to_vec())
            .ok_or_else(|| "the listener presented no certificate".to_string())
    }

    fn leaf_serial(der: &[u8]) -> String {
        x509_parser::parse_x509_certificate(der)
            .expect("parse the presented leaf certificate")
            .1
            .tbs_certificate
            .raw_serial_as_string()
    }

    fn leaf_serial_from_pem(pem: &[u8]) -> String {
        use rustls::pki_types::pem::PemObject;
        let der = rustls::pki_types::CertificateDer::from_pem_slice(pem)
            .expect("parse the test leaf certificate PEM");
        leaf_serial(der.as_ref())
    }

    /// tonic's `Endpoint::connect` can be lazy, so a refused mTLS handshake
    /// may only surface on the first RPC. Treat either outcome as a refusal;
    /// a successful RPC is the only failure.
    async fn assert_tcp_handshake_refused(
        addr: SocketAddr,
        tls: tonic::transport::ClientTlsConfig,
    ) {
        let endpoint =
            tonic::transport::Endpoint::try_from(format!("https://localhost:{}", addr.port()))
                .expect("endpoint")
                .tls_config(tls)
                .expect("client TLS config");
        let refused = match endpoint.connect().await {
            Err(_) => true,
            Ok(channel) => {
                let mut client =
                    proto::reconcile_service_client::ReconcileServiceClient::new(channel);
                tokio::time::timeout(
                    Duration::from_secs(5),
                    client.apply_node_desired_state(with_token(
                        node_desired_state_request(),
                        TEST_AGENT_TOKEN,
                    )),
                )
                .await
                .map(|result| result.is_err())
                .unwrap_or(true)
            }
        };
        assert!(
            refused,
            "the mTLS handshake must be refused before any RPC can succeed"
        );
    }

    #[tokio::test]
    async fn tcp_listener_accepts_the_control_plane_identity_over_mtls() {
        let pki = TcpTestPki::new();
        let (client_cert, client_key) = pki.client_ca.issue("chv-controlplane-client", false);
        let (addr, handle) =
            spawn_tcp_agent(&pki, tcp_test_auth(), "chv-controlplane-client").await;

        let mut client = connect_tcp_reconcile(addr, pki.client_tls(client_cert, client_key)).await;
        let ack = client
            .apply_node_desired_state(with_token(node_desired_state_request(), TEST_AGENT_TOKEN))
            .await
            .expect("authorized control-plane client must reach the handler");
        assert_eq!(ack.into_inner().result.expect("result").status, "ok");
        handle.abort();
    }

    #[tokio::test]
    async fn tcp_listener_reload_presents_the_rotated_serial_without_restart() {
        let pki = TcpTestPki::new();
        // Same CA, same CN: exactly the shape a node-server rotation issues.
        let (leaf_a, key_a) = pki.server_ca.issue("node-1", true);
        let (leaf_b, key_b) = pki.server_ca.issue("node-1", true);
        let expected_a = leaf_serial_from_pem(&leaf_a);
        let expected_b = leaf_serial_from_pem(&leaf_b);
        assert_ne!(expected_a, expected_b, "test identities must differ");

        let dir = tempfile::tempdir().expect("tempdir");
        let cert_path = dir.path().join("agent-server.crt");
        let key_path = dir.path().join("agent-server.key");
        let client_ca_path = dir.path().join("cp-client-ca.crt");
        std::fs::write(&cert_path, &leaf_a).expect("write initial certificate");
        std::fs::write(&key_path, &key_a).expect("write initial key");
        std::fs::write(&client_ca_path, &pki.client_ca.cert_pem).expect("write client CA");

        let initial = TcpListenerConfig::from_files(
            &cert_path,
            &key_path,
            &client_ca_path,
            "chv-controlplane-client",
        )
        .await
        .expect("initial listener material");

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        listener
            .set_nonblocking(true)
            .expect("non-blocking listener");
        let addr = listener.local_addr().expect("listener addr");
        let (reload_tx, reload_rx) = tokio::sync::watch::channel(initial.clone());
        let handle = tokio::spawn(async move {
            test_server()
                .with_agent_auth(tcp_test_auth())
                .serve_tcp_with_reload(listener, initial, reload_rx)
                .await
        });

        let presented = presented_server_certificate(addr, &pki)
            .await
            .expect("first handshake");
        assert_eq!(leaf_serial(&presented), expected_a);

        // A malformed replacement is rejected before it can be signalled.
        // The listener must keep serving A: a bad rotation file is an
        // operator error, never an agent crash.
        std::fs::write(&cert_path, b"not a certificate").expect("write malformed certificate");
        let malformed = TcpListenerConfig::from_files(
            &cert_path,
            &key_path,
            &client_ca_path,
            "chv-controlplane-client",
        )
        .await;
        assert!(
            malformed.is_err(),
            "an unparseable rotated certificate must fail before reload"
        );
        let presented = presented_server_certificate(addr, &pki)
            .await
            .expect("handshake after the rejected reload");
        assert_eq!(
            leaf_serial(&presented),
            expected_a,
            "a rejected reload must not change the served identity"
        );

        // A validated replacement on the same socket is signalled and must
        // be presented on the next handshake, with no process restart.
        std::fs::write(&cert_path, &leaf_b).expect("write rotated certificate");
        std::fs::write(&key_path, &key_b).expect("write rotated key");
        let rotated = TcpListenerConfig::from_files(
            &cert_path,
            &key_path,
            &client_ca_path,
            "chv-controlplane-client",
        )
        .await
        .expect("rotated listener material");
        reload_tx
            .send(rotated)
            .expect("listener reload receiver alive");

        let mut observed = String::new();
        for _ in 0..100 {
            // The previous serve iteration is torn down mid-handshake, so a
            // failed attempt is retried until the reload has taken effect.
            if let Ok(cert) = presented_server_certificate(addr, &pki).await {
                observed = leaf_serial(&cert);
                if observed == expected_b {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            observed, expected_b,
            "the live listener must present the rotated node-server serial without a restart"
        );
        handle.abort();
    }

    #[tokio::test]
    async fn tcp_listener_refuses_a_client_without_a_certificate() {
        let pki = TcpTestPki::new();
        let (addr, handle) =
            spawn_tcp_agent(&pki, tcp_test_auth(), "chv-controlplane-client").await;

        // Same server CA, but no client identity: rustls must reject the
        // handshake because `client_ca_root` makes client auth mandatory.
        let no_identity = tonic::transport::ClientTlsConfig::new()
            .ca_certificate(Certificate::from_pem(pki.server_ca.cert_pem.clone()))
            .domain_name("localhost");
        assert_tcp_handshake_refused(addr, no_identity).await;
        handle.abort();
    }

    #[tokio::test]
    async fn tcp_listener_refuses_a_certificate_from_another_ca() {
        let pki = TcpTestPki::new();
        let other_ca = TcpTestCa::new("untrusted-ca");
        let (client_cert, client_key) = other_ca.issue("chv-controlplane-client", false);
        let (addr, handle) =
            spawn_tcp_agent(&pki, tcp_test_auth(), "chv-controlplane-client").await;

        let tls = pki.client_tls(client_cert, client_key);
        assert_tcp_handshake_refused(addr, tls).await;
        handle.abort();
    }

    #[tokio::test]
    async fn tcp_listener_refuses_a_non_control_plane_cn() {
        let pki = TcpTestPki::new();
        let (client_cert, client_key) = pki.client_ca.issue("chv-node", false);
        let (addr, handle) =
            spawn_tcp_agent(&pki, tcp_test_auth(), "chv-controlplane-client").await;

        let mut client = connect_tcp_reconcile(addr, pki.client_tls(client_cert, client_key)).await;
        let status = client
            .apply_node_desired_state(with_token(node_desired_state_request(), TEST_AGENT_TOKEN))
            .await
            .expect_err("a node CN must not be accepted as the control plane");
        assert_eq!(status.code(), tonic::Code::Unauthenticated);
        handle.abort();
    }

    #[tokio::test]
    async fn tcp_listener_still_requires_the_agent_bearer_token() {
        let pki = TcpTestPki::new();
        let (client_cert, client_key) = pki.client_ca.issue("chv-controlplane-client", false);
        let (addr, handle) =
            spawn_tcp_agent(&pki, tcp_test_auth(), "chv-controlplane-client").await;
        let mut client = connect_tcp_reconcile(addr, pki.client_tls(client_cert, client_key)).await;

        let missing = client
            .apply_node_desired_state(node_desired_state_request())
            .await
            .expect_err("missing bearer token must be rejected on TCP too");
        assert_eq!(missing.code(), tonic::Code::Unauthenticated);

        let wrong = client
            .apply_node_desired_state(with_token(
                node_desired_state_request(),
                "wrong-agent-token-0123456789abcdef",
            ))
            .await
            .expect_err("wrong bearer token must be rejected on TCP too");
        assert_eq!(wrong.code(), tonic::Code::Unauthenticated);
        handle.abort();
    }

    #[tokio::test]
    async fn unix_and_tcp_listeners_serve_concurrently() {
        let pki = TcpTestPki::new();
        let (client_cert, client_key) = pki.client_ca.issue("chv-controlplane-client", false);
        let auth = AgentAuth::new(
            TEST_AGENT_TOKEN,
            false,
            vec![nix::unistd::geteuid().as_raw()],
        );
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral TCP port");
        let addr = listener.local_addr().expect("listener addr");
        let tls = pki.listener_config("chv-controlplane-client");

        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("agent.sock");
        let server = test_server().with_agent_auth(auth);
        let tcp_server = server.clone();
        let tcp_handle = tokio::spawn(async move {
            let _ = tcp_server.serve_tcp_listener(listener, tls).await;
        });
        let unix_server = server.clone();
        let unix_socket = socket.clone();
        let unix_handle = tokio::spawn(async move {
            let _ = unix_server.serve_unix(&unix_socket).await;
        });
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(socket.exists(), "Unix socket was not bound");

        let mut unix_client = connect_reconcile(&socket).await;
        let mut tcp_client =
            connect_tcp_reconcile(addr, pki.client_tls(client_cert, client_key)).await;
        let (unix_ack, tcp_ack) = tokio::join!(
            unix_client.apply_node_desired_state(with_token(
                node_desired_state_request(),
                TEST_AGENT_TOKEN,
            )),
            tcp_client.apply_node_desired_state(with_token(
                node_desired_state_request(),
                TEST_AGENT_TOKEN,
            )),
        );
        assert!(unix_ack.is_ok(), "Unix listener must keep serving");
        assert!(tcp_ack.is_ok(), "TCP listener must serve concurrently");
        tcp_handle.abort();
        unix_handle.abort();
    }

    #[tokio::test]
    async fn tcp_listener_refuses_plaintext_clients() {
        let pki = TcpTestPki::new();
        let (addr, handle) =
            spawn_tcp_agent(&pki, tcp_test_auth(), "chv-controlplane-client").await;

        let endpoint =
            tonic::transport::Endpoint::try_from(format!("http://127.0.0.1:{}", addr.port()))
                .expect("plaintext endpoint");
        let refused = match endpoint.connect().await {
            Err(_) => true,
            Ok(channel) => {
                let mut client =
                    proto::reconcile_service_client::ReconcileServiceClient::new(channel);
                tokio::time::timeout(
                    Duration::from_secs(5),
                    client.apply_node_desired_state(with_token(
                        node_desired_state_request(),
                        TEST_AGENT_TOKEN,
                    )),
                )
                .await
                .map(|result| result.is_err())
                .unwrap_or(true)
            }
        };
        assert!(
            refused,
            "a plaintext client must never complete an RPC against the mTLS port"
        );
        handle.abort();
    }

    #[tokio::test]
    async fn tcp_listener_refuses_empty_or_unparseable_tls_material() {
        let pki = TcpTestPki::new();
        assert!(
            TcpListenerConfig::from_pem(
                pki.server_cert.clone(),
                pki.server_key.clone(),
                Vec::new(),
                "chv-controlplane-client",
            )
            .is_err(),
            "an empty client CA must be refused"
        );
        assert!(
            TcpListenerConfig::from_pem(
                Vec::new(),
                pki.server_key.clone(),
                pki.client_ca.cert_pem.clone(),
                "chv-controlplane-client",
            )
            .is_err(),
            "an empty certificate must be refused"
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let bad_cert = TcpListenerConfig::from_pem(
            b"not a certificate".to_vec(),
            pki.server_key.clone(),
            pki.client_ca.cert_pem.clone(),
            "chv-controlplane-client",
        )
        .expect("non-empty config");
        assert!(
            test_server()
                .serve_tcp_listener(listener, bad_cert)
                .await
                .is_err(),
            "an unparseable server certificate must refuse to serve"
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let bad_key = TcpListenerConfig::from_pem(
            pki.server_cert.clone(),
            b"not a key".to_vec(),
            pki.client_ca.cert_pem.clone(),
            "chv-controlplane-client",
        )
        .expect("non-empty config");
        assert!(
            test_server()
                .serve_tcp_listener(listener, bad_key)
                .await
                .is_err(),
            "an unparseable server key must refuse to serve"
        );
    }

    #[tokio::test]
    async fn unix_only_serve_refuses_when_multi_host_requires_tcp() {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("agent.sock");
        let err = test_server()
            .with_require_tcp(true)
            .serve(&socket)
            .await
            .expect_err("multi-host without a TCP listener must refuse to start");
        assert!(matches!(err, ChvError::TopologyMismatch { .. }));
        assert!(
            !socket.exists(),
            "the refused Unix listener must not bind a socket"
        );
    }

    #[tokio::test]
    async fn tcp_listener_refuses_an_already_bound_port() {
        let pki = TcpTestPki::new();
        let occupied = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = occupied.local_addr().expect("listener addr");
        let err = test_server()
            .serve_tcp(addr, pki.listener_config("chv-controlplane-client"))
            .await
            .expect_err("binding an in-use port must fail, never fall back to Unix-only");
        assert!(
            matches!(err, ChvError::Io { .. }),
            "unexpected error: {err}"
        );
    }

    /// E09 (contract §4 rule 3, spec §5.6 item 1): a migration destination's
    /// attach acquires only the prepared ticket and opens stord standby with
    /// no `VolumeLeaseGrant` — presenting E+1 as write authority would fence
    /// the still-live source.
    #[tokio::test]
    async fn attach_with_handoff_prepare_opens_standby_without_a_grant() {
        let authority = MockLeaseAuthority::granting(8);
        let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
        let spec_json = br#"{"backend_class":"nfs","lease_purpose":"handoff_prepare","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}"#;

        let resp = proto::lifecycle_service_server::LifecycleService::attach_volume(
            &server,
            Request::new(proto::AttachVolumeRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                volume: Some(proto::VolumeMutationSpec {
                    volume_id: "vol-standby".to_string(),
                    vm_id: "vm-standby".to_string(),
                    volume_spec_json: spec_json.to_vec(),
                }),
            }),
        )
        .await;
        assert!(
            resp.is_ok(),
            "standby attach must succeed: {:?}",
            resp.err()
        );

        assert_eq!(
            opens.open_standby.lock().unwrap().as_slice(),
            [true],
            "stord must be told this open is standby"
        );
        assert_eq!(
            opens.open_leases.lock().unwrap().as_slice(),
            [None],
            "a standby open must not carry a write grant"
        );
        assert_eq!(
            authority.requests.lock().unwrap().as_slice(),
            [(
                "vol-standby".to_string(),
                proto::VolumeLeasePurpose::HandoffPrepare as i32,
            )],
            "the destination must acquire the handoff_prepare ticket, not a write lease"
        );
        let hint = server
            .cache
            .lock()
            .await
            .volume_leases
            .get("vol-standby")
            .cloned()
            .expect("the ticket is cached for a later release/promotion");
        assert!(hint.is_prepared());
        assert_eq!(hint.epoch, 8, "the hint names the ticket epoch E+1");
        let manager = server.volume_leases.as_ref().expect("lease manager");
        assert_eq!(
            manager.current_open_epoch("vol-standby"),
            None,
            "a prepared hint must never become write authority"
        );
        assert_eq!(manager.prepared_open_count("vol-standby"), 1);
    }

    /// E09: the create path takes the same prepared route for a disk whose
    /// spec carries `lease_purpose = "handoff_prepare"`.
    #[tokio::test]
    async fn create_with_a_handoff_prepare_disk_opens_standby() {
        let authority = MockLeaseAuthority::granting(8);
        let (server, opens, _dir) = create_volume_test_server_with_leases(authority.clone()).await;
        let spec_json = r#"{"name":"vm-standby","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null","disks":[{"volume_id":"vol-standby","backend_class":"nfs","lease_purpose":"handoff_prepare","nfs":{"mount_path":"/mnt/chv-shared","fsid":"00000000000000ab","image_type":"raw","migratable":true}}],"nics":[]}"#;

        let resp = proto::lifecycle_service_server::LifecycleService::create_vm(
            &server,
            Request::new(proto::CreateVmRequest {
                meta: Some(test_meta("1")),
                node_id: "node-1".to_string(),
                vm: Some(proto::VmMutationSpec {
                    vm_id: "vm-standby".to_string(),
                    vm_spec_json: spec_json.as_bytes().to_vec(),
                }),
            }),
        )
        .await;
        assert!(
            resp.is_ok(),
            "standby create must succeed: {:?}",
            resp.err()
        );

        assert_eq!(opens.open_standby.lock().unwrap().as_slice(), [true]);
        assert_eq!(opens.open_leases.lock().unwrap().as_slice(), [None]);
        assert_eq!(
            authority.requests.lock().unwrap().as_slice(),
            [(
                "vol-standby".to_string(),
                proto::VolumeLeasePurpose::HandoffPrepare as i32,
            )]
        );
        let hint = server
            .cache
            .lock()
            .await
            .volume_leases
            .get("vol-standby")
            .cloned()
            .expect("the prepared hint is recorded");
        assert!(hint.is_prepared());
        let manager = server.volume_leases.as_ref().expect("lease manager");
        assert_eq!(
            manager.current_open_epoch("vol-standby"),
            None,
            "record_grant must not pretend a write grant exists for a prepared disk"
        );
    }

    /// E09 (contract §4 rule 8): a VM attached to a volume whose only cached
    /// authority is a prepared ticket is a standby destination. An explicit
    /// start must be refused with the stable fence marker before any runtime
    /// or CP call.
    #[tokio::test]
    async fn start_is_refused_while_a_prepared_hint_exists() {
        let dir = tempfile::tempdir().unwrap();
        let authority = MockLeaseAuthority::granting(8);
        // If the prepared short-circuit failed to run, `get` would consume
        // this row and the refusal would name the CP's answer instead.
        *authority.get_result.lock().unwrap() =
            Some(Some(current_test_lease("vol-1", "node-1", 8)));
        let (server, cache, adapter, cache_path) =
            fenced_start_server(dir.path(), authority.clone(), |cache| {
                insert_start_hint(cache, "vol-1", 8);
                cache
                    .volume_leases
                    .get_mut("vol-1")
                    .expect("seed hint")
                    .purpose = crate::cache::LEASE_HINT_PURPOSE_HANDOFF_PREPARE.to_string();
            })
            .await;

        assert_start_refused_and_fence_survived(
            &server,
            &cache,
            &cache_path,
            "prepared handoff ticket",
        )
        .await;
        assert_eq!(
            adapter
                .vm_states
                .lock()
                .unwrap()
                .get("vm-1")
                .map(String::as_str),
            Some("Stopped"),
            "the runtime start must never be called"
        );
        assert!(
            authority.get_result.lock().unwrap().is_some(),
            "the prepared refusal must not fall through to a CP check"
        );
    }

    /// E09 (spec §5.5/§5.6): shared-storage mode moves memory only. The
    /// destination already holds standby opens, so the source dispatch must
    /// carry no disk volumes, authorizations, destination stord endpoint, or
    /// pause-first. Local pre-copy keeps every field exactly as before.
    #[test]
    fn shared_storage_mode_source_dispatches_zero_disk_volumes() {
        let volumes = vec![crate::migration::MigrationVolume {
            volume_id: "vol-1".to_string(),
            attachment_handle: "handle-1".to_string(),
        }];
        let authorizations = vec![proto::MigrationVolumeAuthorization {
            volume_id: "vol-1".to_string(),
            token: "token-1".to_string(),
        }];
        let shared = proto::MigrationConfig {
            mode: proto::MigrationMode::SharedStorageMemory as i32,
            pause_first: true,
            volume_authorizations: authorizations.clone(),
            ..Default::default()
        };
        let built = build_source_disk_config(
            Some(&shared),
            volumes.clone(),
            "10.0.0.2",
            std::path::PathBuf::from("/run/chv/stord/api.sock"),
            true,
        );
        assert!(
            built.volumes.is_empty(),
            "shared-storage mode must not dispatch a disk migration"
        );
        assert!(built.volume_authorizations.is_empty());
        assert!(built.dest_stord_endpoint.is_empty());
        assert!(!built.pause_first);
        assert!(built.allow_insecure_unauthenticated);
        assert_eq!(
            built.stord_socket,
            std::path::PathBuf::from("/run/chv/stord/api.sock")
        );

        let local = proto::MigrationConfig {
            mode: proto::MigrationMode::LocalPrecopy as i32,
            pause_first: true,
            volume_authorizations: authorizations,
            ..Default::default()
        };
        let built = build_source_disk_config(
            Some(&local),
            volumes,
            "10.0.0.2",
            std::path::PathBuf::from("/run/chv/stord/api.sock"),
            false,
        );
        assert_eq!(built.volumes.len(), 1);
        assert_eq!(built.volume_authorizations.len(), 1);
        assert_eq!(built.dest_stord_endpoint, "https://10.0.0.2:50052");
        assert!(built.pause_first);
    }
}
