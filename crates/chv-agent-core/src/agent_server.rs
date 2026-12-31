use crate::cache::{NodeCache, VmNicAttachment};

use crate::config::AgentAuthorityMode;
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
use chv_errors::{
    ChvError, REFUSAL_CODE_METADATA_KEY, REFUSAL_REASON_METADATA_KEY, STALE_GENERATION_REFUSAL,
};
use chv_hypervisor_api::{NetworkL2Spec, VmConfig};
use control_plane_node_api::control_plane_node_api as proto;
use futures_util::StreamExt as _;
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, UnixListener};
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream, UnixListenerStream};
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
        ChvError::Precondition { code, reason } => {
            let mut status = Status::failed_precondition(format!("{code}: {reason}"));
            if let Ok(value) = tonic::metadata::MetadataValue::try_from(code.as_str()) {
                status
                    .metadata_mut()
                    .insert(chv_errors::REFUSAL_CODE_METADATA_KEY, value);
            }
            status
        }
        ChvError::Unimplemented { reason } => {
            let mut status = Status::unimplemented(reason.clone());
            let code = refusal_error_code(error);
            if code != chv_errors::ErrorCode::UNIMPLEMENTED {
                if let Ok(value) = tonic::metadata::MetadataValue::try_from(code) {
                    status
                        .metadata_mut()
                        .insert(chv_errors::REFUSAL_CODE_METADATA_KEY, value);
                }
            }
            status
        }
        _ => Status::internal(message),
    }
}

/// ADR-055 slice 2: a legacy direct path cannot consult Core reservation
/// state, so it must refuse hugepage policy instead of bypassing accounting.
/// The typed refusal keeps the compatibility matrix's `FEATURE_UNAVAILABLE`
/// code and the contract's `UNIMPLEMENTED` gRPC class.
const LEGACY_HUGE_PAGE_FEATURE_UNAVAILABLE_PREFIX: &str = "FEATURE_UNAVAILABLE:";

fn legacy_hugepage_feature_unavailable(operation: &str) -> ChvError {
    ChvError::Unimplemented {
        reason: format!(
            "{LEGACY_HUGE_PAGE_FEATURE_UNAVAILABLE_PREFIX} {operation} cannot admit hugepage \
             policy on the legacy direct path without Core reservation accounting \
             ({}); refusing before persistence or VMM effects",
            chv_common::hypervisor::HUGE_PAGE_ACCOUNTING_CAPABILITY
        ),
    }
}

/// Stable contract code for a typed refusal. `ChvError::Unimplemented` is the
/// contract carrier for `FEATURE_UNAVAILABLE`; keep that code instead of
/// flattening it to the generic `UNIMPLEMENTED` class in result metadata.
fn unimplemented_refusal_code(reason: &str) -> &'static str {
    if reason.starts_with(LEGACY_HUGE_PAGE_FEATURE_UNAVAILABLE_PREFIX) {
        "FEATURE_UNAVAILABLE"
    } else {
        chv_errors::ErrorCode::UNIMPLEMENTED
    }
}

fn refusal_error_code(error: &ChvError) -> &'static str {
    match error {
        ChvError::Unimplemented { reason } => unimplemented_refusal_code(reason),
        _ => error.error_code(),
    }
}

fn vm_spec_requests_hugepages(spec: &crate::spec::VmSpec) -> bool {
    spec.hypervisor_overrides.as_ref().is_some_and(|overrides| {
        overrides.memory_hugepages == Some(true) || overrides.memory_hugepage_size_bytes.is_some()
    })
}

/// E03: decode the access-mode L2 identity from a cached network fragment.
/// Returns `None` when the fragment carries the historical tenant topology.
/// A present `mtu` is parsed strictly: non-integers, negatives, values above
/// `u32::MAX` and out-of-range MTUs all fail closed instead of truncating or
/// silently defaulting. Missing/0/1500 use the historical default semantics.
fn network_l2_from_fragment(spec: &serde_json::Value) -> Result<Option<NetworkL2Spec>, ChvError> {
    let mtu = match spec.get("mtu") {
        None => None,
        Some(value) => {
            let raw = value.as_u64().ok_or_else(|| ChvError::InvalidArgument {
                field: "network.mtu".to_string(),
                reason: format!("network MTU must be a non-negative integer, got {value}"),
            })?;
            let mtu = u32::try_from(raw).map_err(|_| ChvError::InvalidArgument {
                field: "network.mtu".to_string(),
                reason: format!("network MTU {raw} exceeds u32::MAX"),
            })?;
            chv_hypervisor_api::normalize_net_mtu(Some(mtu)).map_err(|error| {
                ChvError::InvalidArgument {
                    field: "network.mtu".to_string(),
                    reason: error.to_string(),
                }
            })?
        }
    };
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
        mtu,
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
    Ok((l2 != NetworkL2Spec::default()).then_some(l2))
}

/// Resolve the effective network MTU for a legacy hot-add when the cached
/// network fragment supplies context. Missing/unparseable fragments keep the
/// historical default (omitted 1500); a valid fragment with an out-of-range
/// MTU fails closed before any CH request is sent.
fn legacy_add_net_mtu_from_cache(
    cache: &NodeCache,
    network_id: &str,
) -> Result<Option<u32>, ChvError> {
    if network_id.is_empty() {
        return Ok(None);
    }
    let Some(fragment) = cache.get_fragment("network", network_id) else {
        return Ok(None);
    };
    let Ok(spec) = serde_json::from_slice::<serde_json::Value>(&fragment.spec_json) else {
        return Ok(None);
    };
    let l2 = network_l2_from_fragment(&spec).map_err(|error| ChvError::InvalidArgument {
        field: "network.mtu".to_string(),
        reason: format!("network {network_id}: {error}"),
    })?;
    let effective_mtu = l2
        .map(|l2| l2.effective_mtu())
        .unwrap_or(chv_hypervisor_api::DEFAULT_NET_MTU);
    chv_hypervisor_api::normalize_net_mtu(Some(effective_mtu)).map_err(|error| {
        ChvError::InvalidArgument {
            field: "network.mtu".to_string(),
            reason: format!("network {network_id}: {error}"),
        }
    })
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

/// Test-only destination receiver binder seam type (see the field below).
#[cfg(test)]
type MigrationReceiverTestBinder =
    Arc<dyn Fn(Ipv4Addr) -> Result<(u16, std::net::TcpListener), String> + Send + Sync>;

#[derive(Clone)]
pub struct AgentServer {
    pub cache: Arc<tokio::sync::Mutex<NodeCache>>,
    pub vm_runtime: VmRuntime,
    /// #1249: per-VM serialization shared by legacy NMI proof+adapter and the
    /// legacy VM power-state-transition handlers. Always acquired before the
    /// global cache lock, and never held across an adapter await while the
    /// cache lock is held (`NodeCache` mutex ordering: per-VM lock -> cache).
    vm_lifecycle_locks: crate::lifecycle_locks::VmLifecycleLocks,
    pub stord_socket: std::path::PathBuf,
    pub nwd_socket: std::path::PathBuf,
    pub cache_path: Option<std::path::PathBuf>,
    pub runtime_dir: std::path::PathBuf,
    /// Shared console/boot-log security core (#1348). `None` leaves the
    /// `ConsoleService` RPCs typed-unavailable; the production agent installs
    /// it only when `console_rpc_available()` is true and advertises the
    /// capability token only in that case.
    console_server: Option<crate::console_server::ConsoleServer>,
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
    /// Configured authority mode. Migration routing uses this to keep the
    /// explicit legacy path separate from Core-managed routing and to fail
    /// closed on an authority/mode mismatch instead of silently downgrading.
    pub authority_mode: AgentAuthorityMode,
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
    /// ADR-056 agent-side materializer for confined per-migration TLS
    /// snapshots (both legacy and Core-managed lanes).
    migration_tls_materializer:
        Option<Arc<dyn chv_agent_runtime_ch::migration_tls::MigrationTlsMaterializer>>,
    /// Test-only seam for the Core destination receiver allocator. Production
    /// always binds through [`crate::migration::prepare_destination_receiver`];
    /// handler tests need a deterministic non-loopback advertised address that
    /// is still bindable on CI hosts without routable test interfaces.
    #[cfg(test)]
    migration_receiver_test_binder: Option<MigrationReceiverTestBinder>,
    /// Test-only override for the bounded destination receiver-ready ACK wait.
    #[cfg(test)]
    core_migration_ready_ack_timeout: Duration,
    /// Test-only override for the bounded Core cancel stop confirmation wait.
    #[cfg(test)]
    core_migration_cancel_confirm_timeout: Duration,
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

/// E08 D-E08-10: derive stord's copy request from the control plane's
/// export-identity carrier. The CP never sends a volume/temp/final locator;
/// the agent composes them from the export it already advertises.
fn build_volume_copy_request(
    req: &proto::MigrateVolumeRequest,
    operation_id: &str,
) -> Result<chv_stord_api::chv_stord_api::CopyVolumeRequest, Status> {
    let source_class = if req.source_class.is_empty() {
        "local"
    } else {
        req.source_class.as_str()
    };
    if !matches!(source_class, "local" | "local-file" | "localdisk") {
        return Err(Status::invalid_argument(format!(
            "source class '{source_class}' is not a local class"
        )));
    }
    let target_class = if req.target_class.is_empty() {
        "nfs"
    } else {
        req.target_class.as_str()
    };
    if target_class != "nfs" {
        return Err(Status::invalid_argument(format!(
            "target class '{target_class}' is not nfs"
        )));
    }
    if req.nfs_mount_path.is_empty() || req.nfs_fsid.is_empty() {
        return Err(Status::invalid_argument(
            "class nfs copy requires the export identity (nfs_mount_path, nfs_fsid)",
        ));
    }
    if req.lease.as_ref().map(|l| l.lease_epoch).unwrap_or(0) == 0 {
        return Err(Status::invalid_argument(
            "class nfs copy requires the committed volume lease grant",
        ));
    }
    let nfs = crate::spec::NfsVolumeSpec {
        mount_path: req.nfs_mount_path.clone(),
        fsid: req.nfs_fsid.clone(),
        image_type: "raw".to_string(),
        migratable: true,
    };
    let dest_options = nfs.locator_options().map_err(Status::invalid_argument)?;
    // The temp name is derived from the operation, never from the control
    // plane's idea of a path: `{volume_id}.migr-{op8}.img`.
    let op8 = &chv_common::sha256_hex(operation_id)[..8];
    let temp_volume_id = format!("{}.migr-{op8}", req.volume_id);
    let temp_path = nfs
        .volume_locator(&temp_volume_id)
        .map_err(Status::invalid_argument)?;
    let lease = req
        .lease
        .as_ref()
        .map(|lease| chv_stord_api::chv_stord_api::VolumeLeaseGrant {
            lease_epoch: lease.lease_epoch,
            lease_holder_node_id: lease.lease_holder_node_id.clone(),
            lease_operation_id: lease.lease_operation_id.clone(),
            lease_expires_unix_ms: lease.lease_expires_unix_ms,
        });
    Ok(chv_stord_api::chv_stord_api::CopyVolumeRequest {
        meta: Some(chv_stord_api::chv_stord_api::Meta {
            operation_id: operation_id.to_string(),
            request_unix_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64,
        }),
        volume_id: req.volume_id.clone(),
        copy_id: operation_id.to_string(),
        source: Some(chv_stord_api::chv_stord_api::BackendLocator {
            backend_class: source_class.to_string(),
            locator: format!("{}.img", req.volume_id),
            options: std::collections::HashMap::new(),
        }),
        dest: Some(chv_stord_api::chv_stord_api::BackendLocator {
            backend_class: "nfs".to_string(),
            locator: temp_path.to_string_lossy().into_owned(),
            options: dest_options,
        }),
        dest_lease: lease,
        options: Some(chv_stord_api::chv_stord_api::CopyOptions {
            digest_algo: req.digest_algo.clone(),
            fsync: true,
            chunk_bytes: req.chunk_bytes,
        }),
    })
}

/// E08: stable phase name for the control plane's journal.
fn volume_copy_phase_name(phase: chv_stord_api::chv_stord_api::VolumeCopyPhase) -> &'static str {
    use chv_stord_api::chv_stord_api::VolumeCopyPhase as P;
    match phase {
        P::Unspecified => "Unknown",
        P::Precheck => "Pending",
        P::Copying => "Copying",
        P::Verifying => "Verifying",
        P::Committing => "Committing",
        P::Completed => "Completed",
        P::Failed => "Failed",
        P::RolledBack => "RolledBack",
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
            vm_lifecycle_locks: crate::lifecycle_locks::VmLifecycleLocks::new(),
            stord_socket,
            nwd_socket,
            cache_path,
            runtime_dir,
            console_server: None,
            stord_backend: crate::stord_backend::StordBackendInfo::default(),
            migration_tasks: Arc::new(MigrationTaskRegistry::new()),
            network_policy_fence: Arc::new(tokio::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            legacy_copy_replay: Arc::new(crate::legacy_copy_replay::LegacyCopyReplay::new()),
            core_authority: None,
            authority_mode: AgentAuthorityMode::default(),
            auth: AgentAuth::deny_all(),
            allow_insecure_migration_dispatch: false,
            volume_leases: None,
            migration_advertise_addr: None,
            migration_tls_materializer: None,
            #[cfg(test)]
            migration_receiver_test_binder: None,
            #[cfg(test)]
            core_migration_ready_ack_timeout: CORE_MIGRATION_READY_ACK_TIMEOUT,
            #[cfg(test)]
            core_migration_cancel_confirm_timeout: MIGRATION_CANCEL_CONFIRM_TIMEOUT,
            require_tcp: false,
        }
    }

    /// Install the agent's class-`nfs` lease coordinator (E07.3).
    pub fn with_volume_leases(mut self, volume_leases: VolumeLeaseManager) -> Self {
        self.volume_leases = Some(volume_leases);
        self
    }

    /// #1249: share the per-VM lifecycle lock registry with the legacy
    /// reconciler (and other legacy transition paths) so NMI proof+adapter
    /// and reconcile transitions serialize on the same VM lock.
    pub fn with_vm_lifecycle_locks(
        mut self,
        vm_lifecycle_locks: crate::lifecycle_locks::VmLifecycleLocks,
    ) -> Self {
        self.vm_lifecycle_locks = vm_lifecycle_locks;
        self
    }

    /// Cloneable handle to the shared per-VM lifecycle lock registry.
    pub fn vm_lifecycle_locks(&self) -> crate::lifecycle_locks::VmLifecycleLocks {
        self.vm_lifecycle_locks.clone()
    }

    /// Install the shared console/boot-log service core (#1348). The same
    /// instance (shared replay set, rate limiter, session counters, and PTY
    /// access) backs both the legacy loopback WebSocket listener and the
    /// gRPC `ConsoleService` RPCs on the existing mTLS/UDS listener.
    pub fn with_console_server(
        mut self,
        console_server: crate::console_server::ConsoleServer,
    ) -> Self {
        self.console_server = Some(console_server);
        self
    }

    pub(crate) fn console_server(&self) -> Option<&crate::console_server::ConsoleServer> {
        self.console_server.as_ref()
    }

    /// Install the parsed `[migration] advertise_address` (E09 §5.7). The
    /// destination role binds exactly this address; leaving it unset refuses
    /// every shared-storage migration destination on this node.
    pub fn with_migration_advertise_addr(mut self, advertise_addr: Option<Ipv4Addr>) -> Self {
        self.migration_advertise_addr = advertise_addr;
        self
    }

    /// Install the ADR-056 migration TLS materializer used by migration
    /// admission and receive/send materialization.
    pub fn with_migration_tls_materializer(
        mut self,
        materializer: Arc<dyn chv_agent_runtime_ch::migration_tls::MigrationTlsMaterializer>,
    ) -> Self {
        self.migration_tls_materializer = Some(materializer);
        self
    }

    /// Validate the ADR-056 `MigrationConfig` TLS fields and materialize the
    /// role snapshot. Returns `None` only for a `unix:` destination URL.
    async fn materialize_migration_tls_for_legacy(
        &self,
        vm_id: &str,
        migration_id: &str,
        role: &str,
        receiver_url: &str,
        config: Option<&proto::MigrationConfig>,
    ) -> Result<Option<String>, ChvError> {
        let (stream_security, ca_sha256) = match config {
            Some(config) => (
                config.stream_security,
                config.migration_tls_ca_sha256.as_str(),
            ),
            None => (0, ""),
        };
        let expected = crate::migration_tls_material::validate_migration_tls_config(
            receiver_url,
            stream_security,
            ca_sha256,
        )
        .map_err(crate::migration_tls_material::MigrationTlsMaterialError::into_chv_error)?;
        let Some(expected) = expected else {
            return Ok(None);
        };
        let materializer =
            self.migration_tls_materializer
                .as_ref()
                .ok_or_else(|| ChvError::Precondition {
                    code: chv_common::migration_tls::MIGRATION_TLS_UNSUPPORTED.to_string(),
                    reason: "this agent has no migration TLS identity materializer configured"
                        .to_string(),
                })?;
        let dir = materializer
            .materialize(vm_id, migration_id, role, &expected)
            .await?;
        let text = dir.to_str().ok_or_else(|| ChvError::InvalidArgument {
            field: "migration_tls_dir".to_string(),
            reason: "materialized migration TLS path is not valid UTF-8".to_string(),
        })?;
        Ok(Some(text.to_string()))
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
    ) -> Result<Option<crate::cache::LeaseFence>, Status> {
        // E09 (contract §4 rule 8) + #1395: a VM whose associated `nfs`
        // volume still has a prepared handoff ticket is a standby
        // destination, and a VM whose hint was marked handed off is a
        // migrated source. Neither grants write authority, so an explicit
        // boot/reboot/resume must be refused before the fence short-circuit —
        // independent of whether a stale or forgotten attachment projection
        // still names the volume. VMs with only live write hints (or no nfs
        // hints) are unchanged.
        let (prepared_volume, handed_off_volume) = {
            let cache = self.cache.lock().await;
            (
                cache.vm_has_prepared_hint(vm_id),
                cache.vm_has_handed_off_hint(vm_id),
            )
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
        if let Some(volume_id) = handed_off_volume {
            tracing::warn!(
                marker = "NFS_LEASE_FENCED",
                vm_id,
                volume_id = %volume_id,
                fence_action,
                "refusing an explicit start/reboot/resume: the VM was handed off to another node"
            );
            return Err(Status::failed_precondition(format!(
                "NFS_LEASE_FENCED: vm {vm_id} was handed off to another node after migration \
                 completion on volume {volume_id}; it must not be started, rebooted, or resumed \
                 on this source node"
            )));
        }
        let fence = {
            let cache = self.cache.lock().await;
            cache.lease_fence(vm_id).cloned()
        };
        let Some(fence) = fence else {
            return Ok(None);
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
            })?;
        Ok(Some(fence))
    }

    /// Persist an operation-scoped fence authorization only while the fence is
    /// still the exact snapshot whose current-epoch authority was verified.
    ///
    /// Holding the cache lock across the comparison and the authorization
    /// closes the race in which enforcement rewrites (or first creates) the
    /// fence between the CP authority check and the authorization write: the
    /// handler refuses instead of authorizing a fence it never verified.
    async fn authorize_verified_lease_fence(
        &self,
        vm_id: &str,
        verified_fence: Option<&crate::cache::LeaseFence>,
        operation_id: &str,
        action: &str,
        resume: bool,
    ) -> Result<(), Status> {
        let mut cache = self.cache.lock().await;
        if cache.lease_fence(vm_id) != verified_fence {
            tracing::warn!(
                marker = "NFS_LEASE_FENCED",
                vm_id,
                operation_id,
                fence_action = action,
                "lease fence changed while the explicit action's authority was being verified; refusing before Core submission"
            );
            return Err(Status::failed_precondition(format!(
                "NFS_LEASE_FENCED: vm {vm_id}'s lease fence changed while the {action} authority was being verified; retry the explicit {action}"
            )));
        }
        let updated = if resume {
            cache.authorize_lease_fence_resume(vm_id, operation_id)
        } else {
            cache.authorize_lease_fence_start(vm_id, operation_id)
        };
        if updated {
            self.persist_cache(&cache).await;
        }
        Ok(())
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

    /// Select the lifecycle authority mode. Mirrors [`AgentConfig::authority_mode`]
    /// so handlers can distinguish explicit legacy compatibility from
    /// Core-managed routing.
    pub fn with_authority_mode(mut self, authority_mode: AgentAuthorityMode) -> Self {
        self.authority_mode = authority_mode;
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

    /// Propagate the applied fabric tenant MTU into cached network/VM
    /// fragments so subsequent reconcile ticks, hot-adds, and restores project
    /// the same effective MTU that nwd enforced on the datapath and DHCP.
    async fn propagate_overlay_mtu_to_fragments(
        &self,
        network_id: &str,
        normalized_mtu: Option<u32>,
    ) {
        let mut cache = self.cache.lock().await;
        let mut changed = false;
        if let Some(fragment) = cache.network_fragments.get_mut(network_id) {
            match serde_json::from_slice::<serde_json::Value>(&fragment.spec_json) {
                Ok(mut spec) => {
                    if let Some(object) = spec.as_object_mut() {
                        let before = object.get("mtu").cloned();
                        match normalized_mtu {
                            Some(mtu) => {
                                object.insert("mtu".to_string(), serde_json::Value::from(mtu));
                            }
                            None => {
                                object.remove("mtu");
                            }
                        }
                        if object.get("mtu").cloned() != before {
                            if let Ok(bytes) = serde_json::to_vec(&spec) {
                                fragment.spec_json = bytes;
                                changed = true;
                            }
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        network_id = %network_id,
                        error = %error,
                        "cannot propagate overlay MTU into malformed network fragment"
                    );
                }
            }
        }
        for fragment in cache.vm_fragments.values_mut() {
            let Ok(mut spec) = serde_json::from_slice::<serde_json::Value>(&fragment.spec_json)
            else {
                continue;
            };
            let Some(nics) = spec.get_mut("nics").and_then(|value| value.as_array_mut()) else {
                continue;
            };
            let mut spec_changed = false;
            for nic in nics {
                if nic.get("network_id").and_then(|value| value.as_str()) != Some(network_id) {
                    continue;
                }
                let Some(object) = nic.as_object_mut() else {
                    continue;
                };
                let before = object.get("mtu").cloned();
                match normalized_mtu {
                    Some(mtu) => {
                        object.insert("mtu".to_string(), serde_json::Value::from(mtu));
                    }
                    None => {
                        object.remove("mtu");
                    }
                }
                if object.get("mtu").cloned() != before {
                    spec_changed = true;
                }
            }
            if spec_changed {
                if let Ok(bytes) = serde_json::to_vec(&spec) {
                    fragment.spec_json = bytes;
                    changed = true;
                }
            }
        }
        if changed {
            self.persist_cache(&cache).await;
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

    /// #1249: acquire the per-VM lifecycle serialization lock. Legacy NMI
    /// state proof + adapter injection and the legacy power-state transition
    /// handlers share this lock so an NMI can never race a pause/stop/etc. out
    /// of the cache's `Running` evidence. Lock order: per-VM lock, then cache.
    async fn lock_vm_lifecycle(&self, vm_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        self.vm_lifecycle_locks.lock(vm_id).await
    }

    /// #1249: record successful legacy transition observed power evidence
    /// under the cache lock. Never overwrites the cached desired state.
    async fn record_legacy_observed_power_state(&self, vm_id: &str, observed_state: &str) {
        let mut cache = self.cache.lock().await;
        cache.update_vm_observed_power_state(vm_id, observed_state);
        self.persist_cache(&cache).await;
    }

    /// #1249: after a legacy adapter transition whose resulting power state is
    /// taken from the hypervisor itself (snapshot/restore), refresh the cached
    /// observed evidence from `vm.info`. The caller holds the per-VM lifecycle
    /// lock. A failed/unavailable probe records `unknown` (fail closed) so a
    /// prior Running observation can never authorize NMI.
    async fn refresh_legacy_observed_power_from_adapter(&self, vm_id: &str) {
        let observed = match self.vm_runtime.vm_info(vm_id).await {
            Ok(info) => crate::vm_runtime::VmRuntime::runtime_status_from_ch_state(&info.state),
            Err(error) => {
                warn!(
                    vm_id = %vm_id,
                    error = %error,
                    "failed to observe legacy VM state after snapshot/restore; clearing observed \
                     power evidence (fail closed)"
                );
                "unknown"
            }
        };
        self.record_legacy_observed_power_state(vm_id, observed)
            .await;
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
            .add_service(proto::image_service_server::ImageServiceServer::new(
                server.clone(),
            ))
            .add_service(proto::console_service_server::ConsoleServiceServer::new(
                server.clone(),
            ))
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

    /// Resolve which migration lane this handler must use. Core-managed and
    /// Core-native nodes commit to the Core lane and fail closed when the
    /// authority is absent; legacy nodes use the legacy lane only when no Core
    /// authority is attached, and refuse a contradictory authority/mode pair.
    fn migration_route_authority(
        &self,
        handler: &'static str,
    ) -> Result<Option<cellhv_core_operations::AuthorityHandle>, Status> {
        match self.authority_mode {
            AgentAuthorityMode::Legacy => match &self.core_authority {
                Some(_) => Err(migration_authority_mismatch(handler)),
                None => Ok(None),
            },
            AgentAuthorityMode::CoreManaged | AgentAuthorityMode::CoreNative => {
                match &self.core_authority {
                    Some(authority) => Ok(Some(authority.clone())),
                    None => Err(migration_feature_unavailable(handler)),
                }
            }
        }
    }

    /// Allocate and validate the Core destination receiver reservation.
    /// Production binds exactly the configured advertisement address; tests
    /// may install a deterministic binder seam while keeping the advertised
    /// address non-loopback and validated.
    fn prepare_core_destination_receiver(
        &self,
    ) -> Result<crate::migration::PreparedMigrationReceiver, ChvError> {
        #[cfg(test)]
        if let Some(ref binder) = self.migration_receiver_test_binder {
            return crate::migration::prepare_destination_receiver_with_test_binder(
                self.migration_advertise_addr,
                |addr| binder(addr),
            );
        }
        crate::migration::prepare_destination_receiver(self.migration_advertise_addr)
    }

    /// Bounded wait for the destination receiver-ready acknowledgement.
    fn core_migration_ready_ack_timeout(&self) -> Duration {
        #[cfg(test)]
        {
            self.core_migration_ready_ack_timeout
        }
        #[cfg(not(test))]
        {
            CORE_MIGRATION_READY_ACK_TIMEOUT
        }
    }

    /// Bounded wait for a Core-managed cancel to confirm the task stopped.
    fn core_migration_cancel_confirm_timeout(&self) -> Duration {
        #[cfg(test)]
        {
            self.core_migration_cancel_confirm_timeout
        }
        #[cfg(not(test))]
        {
            MIGRATION_CANCEL_CONFIRM_TIMEOUT
        }
    }

    /// Core-managed `MigrateVm` handler. All request-shape validation runs
    /// before any Core authority read/submit; the destination computes or
    /// reuses its durable receiver URL, then the request is journaled as a
    /// deterministic role operation and acknowledged truthfully.
    async fn migrate_vm_core(
        &self,
        authority: &cellhv_core_operations::AuthorityHandle,
        inner: &proto::MigrateVmRequest,
    ) -> Result<Response<proto::AckResponse>, Status> {
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;

        // Destination receiver URL resolution is deferred until after the
        // durable replay lookup, so validate the complete request shape
        // against a canonical placeholder endpoint first. The final adapter
        // call below revalidates with the durable or freshly bound URL.
        const PREVALIDATION_DESTINATION_RECEIVER_URL: &str = "tcp://192.0.2.1:49152";
        let destination_role = inner.role == proto::MigrationRole::Destination as i32;
        let prevalidation_url = destination_role.then_some(PREVALIDATION_DESTINATION_RECEIVER_URL);
        crate::legacy_core_adapter::adapt_core_migrate_vm_request(inner, prevalidation_url)
            .map_err(Status::from)?;

        let mut receiver_url_for_ack = String::new();
        let mut destination_migration_id = None;
        let intent = if destination_role {
            let migration_id = cellhv_core_types::MigrationId::new(inner.migration_id.clone())
                .map_err(Status::from)?;
            let existing = authority
                .migration_record(
                    migration_id.clone(),
                    cellhv_core_types::MigrationRole::Destination,
                )
                .await
                .map_err(map_authority_error)?;
            let receiver_url = if let Some(record) = existing {
                // Idempotent replay: reuse the durable receiver endpoint and
                // never allocate or bind a second listener.
                record.receiver_url
            } else {
                let prepared = self
                    .prepare_core_destination_receiver()
                    .map_err(Status::from)?;
                let (receiver_url, listener) = prepared.into_parts();
                // Release the probe reservation before Core submission: the
                // Core executor spawns Cloud Hypervisor, which binds the real
                // receiver socket asynchronously.
                drop(listener);
                receiver_url
            };
            receiver_url_for_ack = receiver_url.clone();
            destination_migration_id = Some(migration_id);
            crate::legacy_core_adapter::adapt_core_migrate_vm_request(inner, Some(&receiver_url))
                .map_err(Status::from)?
        } else {
            crate::legacy_core_adapter::adapt_core_migrate_vm_request(inner, None)
                .map_err(Status::from)?
        };

        let accepted = authority
            .submit(intent.submission)
            .await
            .map_err(map_authority_error)?;
        let (status, error_code, human_summary, receiver_url) =
            if let Some(migration_id) = destination_migration_id {
                core_destination_migration_ack(
                    authority,
                    &migration_id,
                    &accepted.operation.id,
                    &receiver_url_for_ack,
                    self.core_migration_ready_ack_timeout(),
                )
                .await?
            } else {
                let (status, error_code, human_summary) =
                    core_accept_ack_result_wait_for_terminal(authority, &accepted).await;
                let receiver_url = if status == chv_common::ACK_STATUS_FAILED {
                    String::new()
                } else {
                    receiver_url_for_ack
                };
                (status, error_code, human_summary, receiver_url)
            };
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status,
                node_observed_generation: observed_generation,
                error_code,
                human_summary,
                receiver_url,
            }),
        }))
    }

    /// Core-managed `CancelMigration` handler: journal the deterministic
    /// dispatch-scoped cancellation control, then report the truthful
    /// task-tracking outcome. It never touches the legacy detached-task
    /// registry and performs no hypervisor effect itself.
    async fn cancel_migration_core(
        &self,
        authority: &cellhv_core_operations::AuthorityHandle,
        inner: &proto::CancelMigrationRequest,
    ) -> Result<Response<proto::CancelMigrationResponse>, Status> {
        let intent = crate::legacy_core_adapter::adapt_core_cancel_migration_request(inner)
            .map_err(Status::from)?;
        let migration_id = cellhv_core_types::MigrationId::new(inner.migration_id.clone())
            .map_err(Status::from)?;
        let target_role = crate::legacy_core_adapter::proto_migration_role_for_core(
            inner.target_role,
            "target_role",
        )
        .map_err(Status::from)?;
        let accepted = match authority
            .submit_cancel_migration(intent.submission)
            .await
            .map_err(map_authority_error)?
        {
            cellhv_core_operations::CancelMigrationAcceptance::NotTracked => {
                // Absent destination with no durable target record: truthful
                // no-side-effect outcome, no journal row/marker/idempotency.
                return Ok(Response::new(proto::CancelMigrationResponse {
                    cancelled: false,
                    outcome: "not_tracked".to_string(),
                }));
            }
            cellhv_core_operations::CancelMigrationAcceptance::Accepted(accepted) => accepted,
        };
        if matches!(
            accepted.operation.status,
            cellhv_core_types::OperationStatus::Failed
                | cellhv_core_types::OperationStatus::Unsupported
        ) {
            let (error_code, human_summary) =
                core_terminal_failure_details(authority, &accepted).await;
            return Err(core_ack_failure_status(&error_code, &human_summary));
        }
        let (cancelled, outcome) = core_cancel_migration_confirm(
            authority,
            &migration_id,
            target_role,
            self.core_migration_cancel_confirm_timeout(),
        )
        .await?;
        Ok(Response::new(proto::CancelMigrationResponse {
            cancelled,
            outcome: outcome.to_string(),
        }))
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
                // Generations >= 2 are definition updates (compute resize
                // and/or operator metadata). They route through the same durable UpdateVm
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
                .map_err(legacy_adapter_refusal)?;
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
                .map_err(legacy_adapter_refusal)?;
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
            .map_err(legacy_adapter_refusal)?;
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
        // #1249: serialize desired-state acceptance/evidence updates with
        // legacy NMI proof+adapter and the reconciler's per-VM transitions.
        let _lifecycle_guard = self.lock_vm_lifecycle(&inner.vm_id).await;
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
        // ADR-055 slice 2: the legacy direct path has no Core reservation
        // authority (and legacy mode advertises no `hugepage-accounting`
        // token), so refuse hugepage create/update requests before any
        // fragment/tombstone persistence or VMM side effect. A stale
        // generation keeps its FAILED_PRECONDITION class above.
        if let Some(ref frag) = inner.fragment {
            let requests_hugepages =
                crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap_or(""))
                    .ok()
                    .is_some_and(|spec| vm_spec_requests_hugepages(&spec));
            if requests_hugepages {
                let error = legacy_hugepage_feature_unavailable("apply_vm_desired_state");
                return match typed_refusal_meta(&meta.operation_id, observed_generation, &error) {
                    Some(meta) => Ok(Response::new(proto::AckResponse { result: Some(meta) })),
                    None => Err(Status::unimplemented(error.to_string())),
                };
            }
        }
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
            let desired_state =
                crate::spec::VmSpec::from_json(std::str::from_utf8(&frag.spec_json).unwrap_or(""))
                    .ok()
                    .map(|spec| spec.desired_state)
                    .unwrap_or_else(|| "unknown".to_string());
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
            // #1249: seed desired evidence from the accepted fragment while
            // preserving any existing observed evidence until a transition
            // actually observes a new state. A malformed spec records
            // `unknown`, which fails closed at the NMI gate.
            cache.update_vm_desired_state(&inner.vm_id, &desired_state);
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
        // generation for the volume. Both modes record it in the dedicated
        // node-bound observation map, because the compatibility projection
        // requires `volume_generations` and `volume_fragments` to have
        // identical id sets and a fragment-less generation entry would
        // corrupt it. Legacy mode additionally advances a paired volume
        // fragment/generation when one already exists (never creating one),
        // and the direct-stord delete equality check reads only the observed
        // generation through `observed_delete_generation`. A paired
        // desired-only generation must never block or satisfy that backfill.
        let previous = cache
            .observed_volume_generation(&inner.volume_id)
            .and_then(|value| value.parse::<u64>().ok());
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

        let (spec_for_nwd, observed_generation) = {
            let mut cache = self.cache.lock().await;
            ControlPlaneClient::stale_generation_check(meta, &cache, "network", &inner.network_id)
                .map_err(|e| Status::failed_precondition(e.to_string()))?;
            let mut spec_out = None;
            if let Some(ref frag) = inner.fragment {
                let spec = match serde_json::from_slice::<serde_json::Value>(&frag.spec_json) {
                    Ok(v) => v,
                    Err(e) => {
                        warn!(
                            network_id = %inner.network_id,
                            error = %e,
                            fragment = %String::from_utf8_lossy(&frag.spec_json),
                            "failed to parse network spec_json, falling back to defaults (bridge=br0, cidr=10.0.0.0/24)"
                        );
                        serde_json::Value::default()
                    }
                };
                // Validate the fragment MTU before recording/applying the
                // fragment or touching nwd, so malformed values fail closed
                // with no provider side effect.
                let l2 = network_l2_from_fragment(&spec)
                    .map_err(|error| Status::invalid_argument(error.to_string()))?;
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
                spec_out = Some((spec, l2));
            }
            (spec_out, cache.observed_generation.clone())
            // lock dropped here
        };

        if let Some((spec, l2)) = spec_for_nwd {
            let bridge = spec
                .get("bridge_name")
                .and_then(|v| v.as_str())
                .unwrap_or("br0");
            let cidr = spec
                .get("cidr")
                .and_then(|v| v.as_str())
                .unwrap_or("10.0.0.0/24");
            let gateway = spec.get("gateway").and_then(|v| v.as_str()).unwrap_or("");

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
                    // Forward only an explicit fragment MTU; when the fragment
                    // leaves it unspecified send 0 so nwd resolves the
                    // topology/fabric effective MTU as the single source of
                    // truth for DHCP option 26.
                    let scope_mtu = l2
                        .as_ref()
                        .and_then(|l2| l2.mtu)
                        .filter(|mtu| *mtu > 0)
                        .unwrap_or(0);
                    if let Err(e) = nwd
                        .ensure_dhcp_scope(
                            &inner.network_id,
                            cidr,
                            range_start,
                            range_end,
                            dns_servers,
                            scope_mtu,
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

/// Parse and validate the additive proto tuning fields (#1247).
///
/// Absent fields default to CHV-owned v53 values; an explicit zero,
/// out-of-range scalar, or unknown enum value fails closed.
fn migration_send_options_from_proto(
    config: Option<&proto::MigrationConfig>,
) -> Result<chv_common::migration_tuning::MigrationSendOptions, String> {
    crate::legacy_core_adapter::migration_send_options_from_proto(config).map_err(|error| {
        match error {
            chv_errors::ChvError::InvalidArgument { field, reason } => {
                format!("invalid migration tuning ({field}): {reason}")
            }
            other => other.to_string(),
        }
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
fn migration_tls_refusal_status(error: ChvError) -> Status {
    match error {
        ChvError::Precondition { code, reason } => {
            Status::failed_precondition(format!("{code}: {reason}"))
        }
        other => Status::failed_precondition(other.to_string()),
    }
}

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
    migration_options: chv_common::migration_tuning::MigrationSendOptions,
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
        migration_options,
        migration_tls_dir: None,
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
/// `snapshot_vm`, `start_vm`, explicit `stop_vm` (#1079), `pause_vm`, and
/// `resume_vm`.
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

/// Bounded wait before a destination `MigrateVm` ACK. The destination must
/// not advertise `receiver_url` until the durable `receiver_ready_at` marker
/// exists (design §3.5/§5.1): that marker is what authorizes source dispatch.
/// A terminal pre-ready refusal/rollback returns a failed ACK with its
/// journaled code/reason; a still-unconfirmed receiver returns `UNAVAILABLE`
/// so the caller replays the same idempotent operation instead of dialing an
/// unready endpoint.
const CORE_MIGRATION_READY_ACK_TIMEOUT: Duration = Duration::from_secs(5);
const CORE_MIGRATION_STATUS_POLL_INTERVAL: Duration = Duration::from_millis(25);

fn destination_migration_failure_details(
    entry: &cellhv_core_operations::OperationJournalEntry,
    record: Option<&cellhv_core_operations::MigrationRecord>,
) -> (String, String) {
    if let Some(record) = record {
        let code = record
            .refusal_code
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let reason = record
            .refusal_reason
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        if let (Some(code), Some(reason)) = (code, reason) {
            return (code.to_string(), reason.to_string());
        }
    }
    if matches!(
        entry.operation.status,
        cellhv_core_types::OperationStatus::Failed
            | cellhv_core_types::OperationStatus::Unsupported
    ) {
        return core_terminal_failure_details_from_entry(entry);
    }
    let reason = record
        .and_then(|record| record.refusal_reason.as_deref())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("destination migration rolled back before receiver readiness")
        .to_string();
    ("MIGRATION_PRECONDITION_FAILED".to_string(), reason)
}

async fn core_destination_migration_ack(
    authority: &cellhv_core_operations::AuthorityHandle,
    migration_id: &cellhv_core_types::MigrationId,
    operation_id: &cellhv_core_types::OperationId,
    receiver_url: &str,
    timeout: Duration,
) -> Result<(String, String, String, String), Status> {
    use cellhv_core_types::{MigrationPhase, MigrationRole, OperationStatus};

    let deadline = Instant::now() + timeout;
    // Every loop iteration re-reads the authoritative journal/record so a
    // replay or a racing executor transition is observed before any success or
    // failure is reported.
    loop {
        let entry = authority
            .operation(operation_id.clone())
            .await
            .map_err(map_authority_error)?;
        let record = authority
            .migration_record(migration_id.clone(), MigrationRole::Destination)
            .await
            .map_err(map_authority_error)?;
        let receiver_ready = record
            .as_ref()
            .is_some_and(|record| record.receiver_ready_at.is_some());
        let record_phase = record.as_ref().map(|record| record.local_phase);

        // Quarantined or terminal pre-send record phases fail closed regardless
        // of any readiness marker: the receiver URL authorizes source dispatch,
        // so it must never be advertised for a record requiring inspection or
        // already refused/rolled back.
        if let Some(
            phase @ (MigrationPhase::NeedsAttention
            | MigrationPhase::Refused
            | MigrationPhase::RolledBack),
        ) = record_phase
        {
            let (code, reason) = destination_migration_failure_details(&entry, record.as_ref());
            return Ok((
                chv_common::ACK_STATUS_FAILED.to_string(),
                code,
                format!(
                    "destination migration {} is {:?}; refusing to advertise a receiver endpoint: {}",
                    migration_id.as_str(),
                    phase,
                    reason
                ),
                String::new(),
            ));
        }

        match entry.operation.status {
            OperationStatus::Failed | OperationStatus::Unsupported => {
                let (code, reason) = destination_migration_failure_details(&entry, record.as_ref());
                return Ok((
                    chv_common::ACK_STATUS_FAILED.to_string(),
                    code,
                    format!(
                        "core operation {} is terminally {:?}: {}",
                        entry.operation.id, entry.operation.status, reason
                    ),
                    String::new(),
                ));
            }
            OperationStatus::Succeeded => {
                if receiver_ready {
                    return Ok((
                        chv_common::ACK_STATUS_OK.to_string(),
                        String::new(),
                        format!("core operation {} succeeded", entry.operation.id),
                        receiver_url.to_string(),
                    ));
                }
                return Err(Status::unavailable(format!(
                    "destination migration {} succeeded without durable receiver readiness; \
                     refusing to advertise an unproven receiver endpoint",
                    migration_id.as_str()
                )));
            }
            OperationStatus::Accepted | OperationStatus::Running => {
                if receiver_ready {
                    return Ok((
                        chv_common::ACK_STATUS_IN_PROGRESS.to_string(),
                        String::new(),
                        format!(
                            "core operation {} receiver is durably ready at the advertised endpoint",
                            entry.operation.id
                        ),
                        receiver_url.to_string(),
                    ));
                }
            }
        }

        if Instant::now() >= deadline {
            return Err(Status::unavailable(format!(
                "destination migration {} receiver did not become durably ready within {}s; \
                 the operation remains journaled and retryable",
                migration_id.as_str(),
                timeout.as_secs()
            )));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        tokio::time::sleep(CORE_MIGRATION_STATUS_POLL_INTERVAL.min(remaining)).await;
    }
}

/// Mirror the durable pre-send boundary classification used by the store and
/// runtime. Once any post-send/post-receiver-ready durable marker exists, a
/// cancel response must never confirm the task stopped.
fn core_migration_pre_send_boundary_reached(
    record: &cellhv_core_operations::MigrationRecord,
) -> bool {
    use cellhv_core_types::{MigrationPhase, MigrationRole};
    let progressed_phase = matches!(
        record.local_phase,
        MigrationPhase::Transferring
            | MigrationPhase::CutoverObserved
            | MigrationPhase::Activated
            | MigrationPhase::Completed
    );
    match record.role {
        MigrationRole::Source => {
            record.send_invoked_at.is_some()
                || record.cutover_observed_at.is_some()
                || record.activation_observed_at.is_some()
                || record.activated_at.is_some()
                || progressed_phase
        }
        MigrationRole::Destination => {
            record.receiver_ready_at.is_some()
                || record.receive_started_at.is_some()
                || record.receive_completed_at.is_some()
                || record.cutover_observed_at.is_some()
                || record.activation_observed_at.is_some()
                || record.activated_at.is_some()
                || progressed_phase
        }
    }
}

fn core_cancel_in_flight_status(
    migration_id: &cellhv_core_types::MigrationId,
    target_role: cellhv_core_types::MigrationRole,
) -> Status {
    Status::unavailable(format!(
        "migration {} ({}) is at or past the pre-send/transfer boundary; the durable \
         cancellation request is queued but not confirmed",
        migration_id.as_str(),
        target_role.as_str()
    ))
}

/// Report truthful Core-managed cancellation outcomes from durable state only:
/// `not_tracked` when no active target operation exists; `UNAVAILABLE` when an
/// active migration has reached the send/receiver-ready boundary (the request
/// stays queued, never falsely confirmed); and `cancelled` only after a
/// tracked pre-send task is proven stopped within the bounded wait.
/// Classify a target operation observed in a terminal state while deciding
/// whether a cancel request can be confirmed. The durable migration record is
/// re-read *after* observing the terminal operation status so a send or
/// receiver-ready boundary crossing that raced an earlier record read (the
/// boundary marker is persisted before the operation finishes) can never be
/// mistaken for a proven pre-send stop.
async fn core_cancel_classify_terminal_target(
    authority: &cellhv_core_operations::AuthorityHandle,
    migration_id: &cellhv_core_types::MigrationId,
    target_role: cellhv_core_types::MigrationRole,
    status: cellhv_core_types::OperationStatus,
    tracked_in_flight: bool,
) -> Result<(bool, &'static str), Status> {
    use cellhv_core_types::OperationStatus;

    // A successful migration completed normally; it was not cancelled and has
    // no tracked task left to stop even though its record retains its
    // post-send markers for recovery/observation.
    if status == OperationStatus::Succeeded {
        return Ok((false, "not_tracked"));
    }
    let record = authority
        .migration_record(migration_id.clone(), target_role)
        .await
        .map_err(map_authority_error)?;
    if record
        .as_ref()
        .is_some_and(core_migration_pre_send_boundary_reached)
    {
        return Err(core_cancel_in_flight_status(migration_id, target_role));
    }
    if tracked_in_flight {
        Ok((true, "cancelled"))
    } else {
        Ok((false, "not_tracked"))
    }
}

async fn core_cancel_migration_confirm(
    authority: &cellhv_core_operations::AuthorityHandle,
    migration_id: &cellhv_core_types::MigrationId,
    target_role: cellhv_core_types::MigrationRole,
    timeout: Duration,
) -> Result<(bool, &'static str), Status> {
    use cellhv_core_types::OperationStatus;

    let target_operation_id = cellhv_core_types::migration_operation_id(migration_id, target_role)
        .map_err(Status::from)?;
    let target_entry = match authority.operation(target_operation_id.clone()).await {
        Ok(entry) => entry,
        Err(cellhv_core_operations::AuthorityActorError::Service(error))
            if error.class() == cellhv_core_operations::ErrorClass::NotFound =>
        {
            return Ok((false, "not_tracked"));
        }
        Err(error) => return Err(map_authority_error(error)),
    };
    if matches!(
        target_entry.operation.status,
        OperationStatus::Failed | OperationStatus::Unsupported | OperationStatus::Succeeded
    ) {
        return core_cancel_classify_terminal_target(
            authority,
            migration_id,
            target_role,
            target_entry.operation.status,
            false,
        )
        .await;
    }

    let deadline = Instant::now() + timeout;
    loop {
        let record = authority
            .migration_record(migration_id.clone(), target_role)
            .await
            .map_err(map_authority_error)?;
        if record
            .as_ref()
            .is_some_and(core_migration_pre_send_boundary_reached)
        {
            return Err(core_cancel_in_flight_status(migration_id, target_role));
        }
        if record
            .as_ref()
            .is_some_and(|record| !record.active || record.terminal_at.is_some())
        {
            return Ok((true, "cancelled"));
        }
        let entry = authority
            .operation(target_operation_id.clone())
            .await
            .map_err(map_authority_error)?;
        if matches!(
            entry.operation.status,
            OperationStatus::Failed | OperationStatus::Unsupported | OperationStatus::Succeeded
        ) {
            return core_cancel_classify_terminal_target(
                authority,
                migration_id,
                target_role,
                entry.operation.status,
                true,
            )
            .await;
        }
        if Instant::now() >= deadline {
            return Err(Status::unavailable(format!(
                "migration task {} did not stop within {}s; the durable cancellation \
                 request remains queued",
                target_operation_id.as_str(),
                timeout.as_secs()
            )));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        tokio::time::sleep(CORE_MIGRATION_STATUS_POLL_INTERVAL.min(remaining)).await;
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
        ..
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

fn migration_role_proto(role: cellhv_core_types::MigrationRole) -> proto::MigrationRole {
    match role {
        cellhv_core_types::MigrationRole::Source => proto::MigrationRole::Source,
        cellhv_core_types::MigrationRole::Destination => proto::MigrationRole::Destination,
    }
}

fn migration_observation_from_inspection(
    migration_id: &cellhv_core_types::MigrationId,
    role: cellhv_core_types::MigrationRole,
    inspection: &cellhv_core_operations::MigrationInspection,
) -> proto::MigrationObservation {
    let record = &inspection.status.record;
    proto::MigrationObservation {
        state: proto::MigrationObservationState::Available as i32,
        migration_id: migration_id.as_str().to_string(),
        role: migration_role_proto(role) as i32,
        core_operation_id: record.operation_id.as_str().to_string(),
        vm_id: record.vm_id.as_str().to_string(),
        peer_node_id: record.peer_node_id.as_str().to_string(),
        placement_generation: record.placement_generation.get(),
        handoff_epoch: record.handoff_epoch.get(),
        local_phase: record.local_phase.as_str().to_string(),
        active: record.active,
        terminal: record.terminal_at.is_some(),
        intent_recorded_at: record.intent_recorded_at.clone().unwrap_or_default(),
        intent_cleared_at: record.intent_cleared_at.clone().unwrap_or_default(),
        intent_clear_reason: record.intent_clear_reason.clone().unwrap_or_default(),
        send_invoked_at: record.send_invoked_at.clone().unwrap_or_default(),
        receiver_ready_at: record.receiver_ready_at.clone().unwrap_or_default(),
        receive_started_at: record.receive_started_at.clone().unwrap_or_default(),
        receive_completed_at: record.receive_completed_at.clone().unwrap_or_default(),
        cutover_observed_at: record.cutover_observed_at.clone().unwrap_or_default(),
        activation_observed_at: record.activation_observed_at.clone().unwrap_or_default(),
        activated_at: record.activated_at.clone().unwrap_or_default(),
        refusal_code: record.refusal_code.clone().unwrap_or_default(),
        refusal_reason: record.refusal_reason.clone().unwrap_or_default(),
        resolution_note: record.resolution_note.clone().unwrap_or_default(),
        resolution_completed: record.resolution_completed.unwrap_or(false),
        resolution_recorded_at: record.resolution_recorded_at.clone().unwrap_or_default(),
        terminal_at: record.terminal_at.clone().unwrap_or_default(),
        unresolved_source_intent: record.has_unresolved_source_intent(),
        cancellations: inspection
            .cancellations
            .iter()
            .map(|cancel| proto::MigrationCancellationObservation {
                operation_id: cancel.operation_id.as_str().to_string(),
                migration_id: cancel.migration_id.as_str().to_string(),
                target_role: migration_role_proto(cancel.target_role) as i32,
                target_operation_id: cancel.target_operation_id.as_str().to_string(),
                vm_id: cancel.vm_id.as_str().to_string(),
                placement_generation: cancel.placement_generation.get(),
                handoff_epoch: cancel.handoff_epoch.get(),
                requested_at: cancel.requested_at.clone(),
                consumed_at: cancel.consumed_at.clone().unwrap_or_default(),
                outcome: cancel
                    .outcome
                    .map(|outcome| outcome.as_str().to_string())
                    .unwrap_or_default(),
            })
            .collect(),
        start_fence: inspection.start_fence.as_ref().map(|fence| {
            proto::MigrationStartFenceObservation {
                migration_id: fence.migration_id.as_str().to_string(),
                role: migration_role_proto(fence.role) as i32,
                operation_id: fence.operation_id.as_str().to_string(),
                phase: fence.phase.as_str().to_string(),
                restart_class: format!("{:?}", fence.restart_class).to_ascii_lowercase(),
                reason: fence.reason.to_string(),
            }
        }),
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

/// #1249: map a legacy NMI adapter failure to a truthful, non-retryable
/// typed status. An ambiguous `OutcomeUnknown`/`Timeout` may already have
/// reached the guest, so it maps to `INJECT_NMI_VM_OUTCOME_UNKNOWN`; a missing
/// VM keeps `INJECT_NMI_VM_NOT_FOUND`; typed preconditions keep their
/// contract code; `Unimplemented`/stale-generation refusals keep their
/// special status cues. Every other deterministic adapter failure is a
/// non-retryable `failed_precondition` carrying its own stable error code
/// (never a generic `Internal` and never silent success).
fn legacy_inject_nmi_error_status(error: &ChvError) -> Status {
    let precondition = |code: &str, reason: String| {
        Status::from(ChvError::Precondition {
            code: code.to_string(),
            reason,
        })
    };
    match error {
        ChvError::Precondition { code, reason } => precondition(code, reason.clone()),
        ChvError::OutcomeUnknown { .. } | ChvError::Timeout { .. } => precondition(
            chv_errors::ErrorCode::INJECT_NMI_VM_OUTCOME_UNKNOWN,
            error.to_string(),
        ),
        ChvError::NotFound { .. } => precondition("INJECT_NMI_VM_NOT_FOUND", error.to_string()),
        ChvError::Unimplemented { reason } => Status::from(ChvError::Unimplemented {
            reason: reason.clone(),
        }),
        ChvError::StaleGenerationRefused { reason } => {
            Status::from(ChvError::StaleGenerationRefused {
                reason: reason.clone(),
            })
        }
        ChvError::CoreOperationPending {
            operation_id,
            waited_secs,
        } => Status::from(ChvError::CoreOperationPending {
            operation_id: operation_id.clone(),
            waited_secs: *waited_secs,
        }),
        other => precondition(other.error_code(), other.to_string()),
    }
}

/// Compatibility-matrix `FEATURE_UNAVAILABLE`: the required migration
/// capability/authority is absent on this agent. Terminal for the operation,
/// never a silent fallback to the legacy lane.
/// Map a legacy adapter/mutation failure to gRPC status. Historically these
/// paths flattened every adapter error into `InvalidArgument`; keep that for
/// invalid input, but preserve a typed `Unimplemented` refusal (for example
/// ADR-055 named profiles that require slices 2-4) so callers can distinguish
/// unsupported capability from malformed input.
fn legacy_adapter_refusal(error: ChvError) -> Status {
    match error {
        ChvError::Unimplemented { reason } => {
            let code = unimplemented_refusal_code(&reason);
            let mut status = Status::unimplemented(reason);
            if code != chv_errors::ErrorCode::UNIMPLEMENTED {
                if let Ok(value) = tonic::metadata::MetadataValue::try_from(code) {
                    status
                        .metadata_mut()
                        .insert(REFUSAL_CODE_METADATA_KEY, value);
                }
            }
            status
        }
        other => Status::invalid_argument(other.to_string()),
    }
}

fn migration_feature_unavailable(handler: &str) -> Status {
    let mut status = Status::unimplemented(format!(
        "FEATURE_UNAVAILABLE: {handler} requires Core migration authority \
         (live-migration.shared-storage); this agent has no Core authority attached"
    ));
    if let Ok(value) = tonic::metadata::MetadataValue::try_from("FEATURE_UNAVAILABLE") {
        status
            .metadata_mut()
            .insert(REFUSAL_CODE_METADATA_KEY, value);
    }
    status
}

/// Authority/mode mismatch: legacy migration routing must never run behind an
/// attached Core authority and must never silently switch lanes.
fn migration_authority_mismatch(handler: &str) -> Status {
    let mut status = Status::failed_precondition(format!(
        "MIGRATION_PRECONDITION_FAILED: {handler} is configured for legacy \
         migration routing but a Core authority is attached; refusing to \
         downgrade or change migration lanes"
    ));
    if let Ok(value) = tonic::metadata::MetadataValue::try_from("MIGRATION_PRECONDITION_FAILED") {
        status
            .metadata_mut()
            .insert(REFUSAL_CODE_METADATA_KEY, value);
    }
    status
}

/// Convert a terminal failed acknowledgement from a journaled cancel control
/// back into a typed refusal instead of reporting cancellation success.
fn core_ack_failure_status(error_code: &str, summary: &str) -> Status {
    let code = if error_code.is_empty() {
        "CORE_OPERATION_FAILED"
    } else {
        error_code
    };
    let mut status = Status::failed_precondition(format!("{code}: {summary}"));
    if let Ok(value) = tonic::metadata::MetadataValue::try_from(code) {
        status
            .metadata_mut()
            .insert(REFUSAL_CODE_METADATA_KEY, value);
    }
    status
}

/// #1249 review: NMI admission treats a missing VM as a marked, terminal
/// refusal (`INJECT_NMI_VM_NOT_FOUND`) even though the generic Core authority
/// mapping reports `NOT_FOUND` for a missing resource. The control plane
/// relies on the refusal marker to terminalise instead of treating it as an
/// ambiguous/retryable dispatch failure.
fn map_inject_nmi_missing_vm_status(status: Status) -> Status {
    if status.code() != tonic::Code::NotFound {
        return status;
    }
    let code = "INJECT_NMI_VM_NOT_FOUND";
    let mut refusal = Status::failed_precondition(format!("{code}: {}", status.message()));
    if let Ok(value) = tonic::metadata::MetadataValue::try_from(code) {
        refusal
            .metadata_mut()
            .insert(REFUSAL_CODE_METADATA_KEY, value);
    }
    refusal
}

fn map_inject_nmi_authority_error(e: cellhv_core_operations::AuthorityActorError) -> Status {
    map_inject_nmi_missing_vm_status(map_authority_error(e))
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
            if let cellhv_core_operations::OperationServiceError::Refused { code, reason } = &err {
                let mut status = Status::failed_precondition(format!("{code}: {reason}"));
                if let Ok(value) = tonic::metadata::MetadataValue::try_from(code.as_str()) {
                    status
                        .metadata_mut()
                        .insert(REFUSAL_CODE_METADATA_KEY, value);
                }
                return status;
            }
            match err.class() {
                cellhv_core_operations::ErrorClass::Invalid => {
                    Status::invalid_argument(err.to_string())
                }
                cellhv_core_operations::ErrorClass::Unsupported => {
                    Status::unimplemented(err.to_string())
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
/// status and is not part of that vocabulary. `BackendUnavailable`,
/// `OutcomeUnknown`, and `Internal` return `None` and keep a gRPC status:
/// they are transport/RPC failures or post-side-effect ambiguity where
/// retrying on the dispatch curve is right and there is no trustworthy typed
/// refusal to report. Since #981 the only retryable stord in-band codes
/// (`BACKEND_UNAVAILABLE`/`IO_ERROR`) map to `BackendUnavailable`. The
/// post-side-effect ambiguous class `OUTCOME_UNKNOWN` maps to
/// `ChvError::OutcomeUnknown` (current stord emits it for an online resize
/// Core path that consumes it as `RuntimeFailure::Ambiguous`/
/// InspectRequired); if shared wrappers such as snapshot/clone receive it
/// through `map_prepare_result`, returning `None` keeps ambiguity
/// non-terminal instead of recording a terminal caller refusal. Every other
/// unknown in-band code maps to a terminal `InvalidArgument` here, not a
/// retry-transport error.
fn typed_refusal_meta(
    operation_id: &str,
    observed_generation: String,
    error: &ChvError,
) -> Option<proto::ResultMeta> {
    if matches!(
        error,
        ChvError::BackendUnavailable { .. }
            | ChvError::OutcomeUnknown { .. }
            | ChvError::Internal { .. }
    ) {
        return None;
    }
    let (_, _, human_summary) = error.to_result_fields();
    Some(proto::ResultMeta {
        operation_id: operation_id.to_string(),
        status: chv_common::ACK_STATUS_FAILED.to_string(),
        node_observed_generation: observed_generation,
        error_code: refusal_error_code(error).to_string(),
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
                let reason = entry
                    .error
                    .as_ref()
                    .and_then(|error| error.get("reason"))
                    .and_then(|reason| reason.as_str())
                    .filter(|reason| !reason.trim().is_empty());
                let human_summary = match reason {
                    Some(reason) => format!(
                        "core operation {operation_id} terminally {status_word} ({code}): {reason}"
                    ),
                    None => {
                        format!("core operation {operation_id} terminally {status_word} ({code})")
                    }
                };
                return Ok(CoreTopologyOutcome {
                    status: status_word.to_string(),
                    error_code: code,
                    human_summary,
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
    let entry = match authority.operation(derived.clone()).await {
        Ok(entry) => entry,
        Err(cellhv_core_operations::AuthorityActorError::Service(err))
            if err.class() == cellhv_core_operations::ErrorClass::NotFound =>
        {
            return authority_vm_version_or_status(authority, vm_id.clone()).await;
        }
        Err(error) => return Err(map_authority_error(error)),
    };
    match legacy_expected_version_from_journal_entry(&entry, &derived, vm_id, operation_id)? {
        Some(version) => Ok(version),
        None => authority_vm_version_or_status(authority, vm_id.clone()).await,
    }
}

/// Bind a journal row read for `legacy_expected_core_version` to the legacy
/// task before trusting its recorded `expected_vm_version`. The derived id,
/// VM subject, canonical command VM, and external operation id must all agree;
/// a mismatched or malformed row fails closed instead of influencing the
/// expected-version CAS.
fn legacy_expected_version_from_journal_entry(
    entry: &cellhv_core_operations::OperationJournalEntry,
    derived: &cellhv_core_types::OperationId,
    vm_id: &cellhv_core_types::VmId,
    external_operation_id: &str,
) -> Result<Option<cellhv_core_types::ResourceVersion>, Status> {
    if entry.operation.id != *derived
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
    if metadata.external_operation_id != external_operation_id {
        return Err(Status::failed_precondition(
            "operation id is already journaled with a different legacy identity",
        ));
    }
    let envelope = cellhv_core_operations::CanonicalRequest::try_from_value(&entry.request)
        .map_err(|error| Status::internal(format!("journaled request is malformed: {error}")))?
        .ok_or_else(|| Status::internal("journaled request is not a canonical envelope"))?;
    if envelope.command.vm_id() != Some(vm_id) {
        return Err(Status::failed_precondition(
            "operation id is already journaled for a different Core VM",
        ));
    }
    Ok(envelope
        .expected_vm_version
        .as_u64()
        .and_then(|value| cellhv_core_types::ResourceVersion::new(value).ok()))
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
            .map_err(legacy_adapter_refusal)?;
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
        // #1249: serialize the legacy direct create + boot evidence updates
        // with legacy NMI proof+adapter and other per-VM transitions.
        let _lifecycle_guard = self.lock_vm_lifecycle(&vm.vm_id).await;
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
        vm_spec.validate().map_err(Status::from)?;
        // ADR-055 slice 2: legacy direct create cannot consult Core
        // reservation accounting; refuse hugepage policy before resolving
        // boot artifacts, opening volumes/NICs, or creating a VMM.
        if vm_spec_requests_hugepages(&vm_spec) {
            return Err(legacy_create_failure_status(
                &legacy_hugepage_feature_unavailable("create_vm"),
            ));
        }
        let cpu_placement = cellhv_core_types::resolve_cpu_placement(
            vm_spec.cpus,
            vm_spec.profile,
            vm_spec.topology.flatten(),
            vm_spec.core_scheduling.flatten(),
        )?;
        // #1252a: derive the tap's multi_queue requirement from vm_spec.cpus
        // before any stord/nwd side effect; fail closed on an invalid count.
        let nic_multi_queue =
            chv_agent_runtime_ch::process::multi_queue_required_for_boot_vcpus(vm_spec.cpus)
                .map_err(|reason| {
                    Status::invalid_argument(format!("invalid cpus for network tap: {reason}"))
                })?;
        // #1252b: normalize/validate every NIC's effective MTU before any
        // stord/nwd side effect; invalid MTUs fail closed with no resources
        // opened. Default/1500 canonicalizes to None (omitted).
        let nic_mtus = vm_spec
            .nics
            .iter()
            .map(|nic| {
                chv_hypervisor_api::normalize_net_mtu(nic.mtu).map_err(|error| {
                    Status::invalid_argument(format!(
                        "invalid network.mtu for network '{}': {error}",
                        nic.network_id
                    ))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        // #1253: resolve/verify v1 boot identity from the node-local managed
        // artifact store before any volume/NIC side effect. Failures are typed
        // and never fall back to the other boot mode.
        let resolved_boot = vm_spec
            .resolve_boot_config(&self.runtime_dir)
            .map_err(|error| legacy_create_failure_status(&error))?;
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
        // #1251: derive every data-disk serial from the durable volume id
        // before any stord side effect, so an unsafe id fails closed without
        // leaving partially attached resources behind.
        let disk_serials: Vec<String> = vm_spec
            .disks
            .iter()
            .map(|disk| {
                chv_hypervisor_api::virtio_blk_serial_for_volume_id(&disk.volume_id)
                    .map_err(|error| Status::invalid_argument(error.to_string()))
            })
            .collect::<Result<_, _>>()?;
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
            for ((disk, plan), serial) in vm_spec.disks.iter().zip(open_plans).zip(disk_serials) {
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
                    serial: Some(serial),
                    // E07.2d: the spec decides the open mode. #961: the
                    // declared nfs type must reach Cloud Hypervisor too —
                    // stord already opened the volume as that type.
                    image_type: disk
                        .declared_image_type()
                        .map_err(|e| Status::invalid_argument(e.to_string()))?
                        .map(str::to_string),
                    direct: disk.direct_io(),
                    qos: disk.qos,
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
            for (nic_index, nic) in vm_spec.nics.iter().enumerate() {
                let nic_mtu = nic_mtus[nic_index];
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
                    mtu: nic_mtu,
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
                let attachment_id = nic.attachment_id.clone().unwrap_or_else(|| {
                    cellhv_nodecache_migration::legacy_network_attachment_id(
                        &vm.vm_id,
                        &nic.network_id,
                    )
                });
                let nic_id =
                    chv_agent_runtime_ch::process::network_port_id(&attachment_id, &nic.network_id);
                let nic_result = nwd
                    .attach_vm_nic(
                        &nic_id,
                        &vm.vm_id,
                        &nic.network_id,
                        &nic.mac_address,
                        &nic.ip_address,
                        "",
                        nic_multi_queue,
                        Some(op_id),
                    )
                    .await;
                let tap_handle = match nic_result {
                    Ok(attached) => attached.tap_handle,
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
                    id: Some(nic_id.clone()),
                    network_id: nic.network_id.clone(),
                    mac_address: nic.mac_address.clone(),
                    ip_address: nic.ip_address.clone(),
                    tap_name: tap_handle,
                    cidr: nic.cidr.clone(),
                    gateway: nic.gateway.clone(),
                    mtu: nic_mtu,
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
                .map(|nic| {
                    let attachment_id = nic.attachment_id.clone().unwrap_or_else(|| {
                        cellhv_nodecache_migration::legacy_network_attachment_id(
                            &vm.vm_id,
                            &nic.network_id,
                        )
                    });
                    VmNicAttachment {
                        nic_id: chv_agent_runtime_ch::process::network_port_id(
                            &attachment_id,
                            &nic.network_id,
                        ),
                        network_id: nic.network_id.clone(),
                        mac_address: nic.mac_address.clone(),
                    }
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
        let compute = cellhv_core_types::ComputeSpec::new_with_reservation(
            vm_spec.cpus,
            vm_spec.memory_bytes,
            cpu_placement.topology,
            cpu_placement.core_scheduling,
            vm_spec.max_vcpus,
            vm_spec.max_memory_bytes,
            vm_spec.memory_hotplug_method,
        )?;
        let config = VmConfig {
            max_vcpus: compute.max_vcpus,
            max_memory_bytes: compute.max_memory_bytes,
            memory_hotplug_method: compute.memory_hotplug_method,
            balloon: vm_spec.balloon,
            vm_id: vm.vm_id.clone(),
            cpus: compute.vcpus,
            memory_bytes: compute.memory_bytes,
            topology: compute.topology,
            core_scheduling: compute.core_scheduling,
            kernel_path: resolved_boot.kernel_path,
            firmware_path: resolved_boot.firmware_path,
            disks,
            nics,
            api_socket_path: vm_dir.join("vm.sock"),
            cloud_init_userdata: vm_spec.cloud_init_userdata.clone(),
            hypervisor_overrides: vm_spec.hypervisor_overrides.clone(),
            vsock,
            platform_identity: vm_spec.platform.clone(),
            boot_mode: resolved_boot.boot_mode,
            initramfs_path: resolved_boot.initramfs_path,
            cmdline: resolved_boot.cmdline,
            boot_identity: resolved_boot.boot_identity,
        };
        if let Err(e) = self
            .vm_runtime
            .create_vm(&vm.vm_id, &meta.desired_state_version, &config, Some(op_id))
            .await
        {
            // A failed create must never leave stale Running evidence for an
            // older fragment with this VM id.
            self.record_legacy_observed_power_state(&vm.vm_id, "failed")
                .await;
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
        // #1249: record the created VM's desired-state fragment and power
        // evidence before any boot attempt. The per-VM lock is held through
        // boot, so NMI cannot observe Created as Running mid-transition.
        {
            let mut cache = self.cache.lock().await;
            cache.store_fragment(
                "vm",
                &vm.vm_id,
                crate::cache::DesiredStateFragment {
                    id: vm.vm_id.clone(),
                    kind: "vm".to_string(),
                    generation: meta.desired_state_version.clone(),
                    spec_json: vm.vm_spec_json.clone(),
                    policy_json: Vec::new(),
                    updated_at: String::new(),
                    updated_by: meta.requested_by.clone(),
                },
            );
            cache.update_vm_power_state(&vm.vm_id, &vm_spec.desired_state, "created");
            self.persist_cache(&cache).await;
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
                // The boot failed: never leave stale Running evidence for the
                // NMI gate, whether or not compensation can remove the VMM.
                self.record_legacy_observed_power_state(&vm.vm_id, "failed")
                    .await;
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
                        // The compensated VM no longer exists; drop the
                        // fragment/evidence so reconcile does not treat the
                        // failed create as desired state.
                        {
                            let mut cache = self.cache.lock().await;
                            cache.remove_fragment("vm", &vm.vm_id);
                            cache.vm_power_states.remove(&vm.vm_id);
                            self.persist_cache(&cache).await;
                        }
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
            self.record_legacy_observed_power_state(&vm.vm_id, "running")
                .await;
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
        // Row 1: on a core-managed node the standalone volume create is
        // journaled and executed by Core under the volume's single-writer
        // lock, qualified for backend class local only. The legacy direct-stord
        // path below remains unchanged for non-core-managed nodes.
        if let Some(ref authority) = self.core_authority {
            let vol = inner
                .volume
                .as_ref()
                .ok_or_else(|| Status::invalid_argument("missing volume"))?;
            if !vol.vm_id.is_empty() {
                return Err(Status::invalid_argument(
                    "standalone volume create must not carry a vm_id",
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
                crate::legacy_core_adapter::LegacyVolumeMutation::Create {
                    volume_id: vol.volume_id.clone(),
                    volume_spec_json: vol.volume_spec_json.clone(),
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
        // #1258: validate optional disk QoS carried by the create carrier.
        // The standalone create only provisions storage here; QoS takes effect
        // when a VM disk is created/attached from the durable volume row, but
        // malformed carrier values are still refused at the node boundary.
        let qos = match spec.get("qos") {
            None => None,
            Some(value) if value.is_null() => None,
            Some(value) => {
                let qos: chv_hypervisor_api::DiskQos = serde_json::from_value(value.clone())
                    .map_err(|e| {
                        Status::invalid_argument(format!("invalid volume spec_json qos: {e}"))
                    })?;
                chv_hypervisor_api::DiskQos::validated_option(Some(qos)).map_err(|reason| {
                    Status::invalid_argument(format!("invalid volume spec_json qos: {reason}"))
                })?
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
            attachment_id: None,
            qos,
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
                    create_reclaim_operation_id: inner.create_reclaim_operation_id.clone(),
                    create_reclaim_vm_id: inner.create_reclaim_vm_id.clone(),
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
        // #974: the legacy direct-stord path grants no boot-reclaim
        // authority and never falls back from a Core-managed refusal. A
        // request carrying the additive create-reclaim identity is a typed
        // refusal here rather than a relative-locator delete of a boot volume.
        if inner.create_reclaim_operation_id.is_some() || inner.create_reclaim_vm_id.is_some() {
            return Err(Status::failed_precondition(
                "CREATE_RECLAIM_CORE_AUTHORITY_REQUIRED: create-reclaim boot-volume delete \
                 requires explicit core-managed node authority; the legacy direct-stord path \
                 is not authorized and will not guess an embedded locator",
            ));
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
                .observed_delete_generation(&inner.volume_id)
                .unwrap_or_default()
                .to_string()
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
            attachment_id: None,
            qos: None,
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
        let verified_fence = self
            .require_current_start_authority(&inner.vm_id, "start")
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
            // start succeeds) and scope the authorization to the derived Core
            // operation id the executor will see.
            let core_operation_id = intent.submission.operation_id.as_str().to_string();
            self.authorize_verified_lease_fence(
                &inner.vm_id,
                verified_fence.as_ref(),
                &core_operation_id,
                "start",
                false,
            )
            .await?;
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

        let _lifecycle_guard = self.lock_vm_lifecycle(&inner.vm_id).await;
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
        if let Err(error) = self
            .vm_runtime
            .start_vm(&inner.vm_id, Some(&meta.operation_id))
            .await
        {
            // The start failed; record non-running evidence so a stale Running
            // observation cannot authorize NMI after the failed transition.
            self.record_legacy_observed_power_state(&inner.vm_id, "failed")
                .await;
            return Err(match error {
                // Preserve the existing `not_found` class for an unknown VM;
                // every other start failure is an internal effect failure.
                ChvError::NotFound { .. } => {
                    Status::not_found(format!("{}: {}", error.error_code(), error))
                }
                _ => legacy_effector_error_status(&error),
            });
        }
        self.record_applied_vm_generation(&inner.vm_id, &meta.desired_state_version)
            .await;
        self.record_legacy_observed_power_state(&inner.vm_id, "running")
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
        let _lifecycle_guard = self.lock_vm_lifecycle(&inner.vm_id).await;
        let mut cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        cache.update_vm_desired_state(&inner.vm_id, "Stopped");
        self.persist_cache(&cache).await;
        drop(cache);
        if let Err(error) = self
            .vm_runtime
            .stop_vm(&inner.vm_id, inner.force, Some(&meta.operation_id))
            .await
        {
            self.record_legacy_observed_power_state(&inner.vm_id, "failed")
                .await;
            return Err(match error {
                // Unknown VM keeps the legacy not-found class. A real
                // teardown failure (VMM still alive, unreadable liveness
                // evidence) is an internal effect failure, not a missing
                // resource: misreporting it as NotFound hides the live VMM
                // and drives the CP into retry-to-DISPATCH_FAILED.
                ChvError::NotFound { .. } => {
                    Status::not_found(format!("{}: {}", error.error_code(), error))
                }
                _ => legacy_effector_error_status(&error),
            });
        }
        self.record_applied_vm_generation(&inner.vm_id, &meta.desired_state_version)
            .await;
        self.record_legacy_observed_power_state(&inner.vm_id, "stopped")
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
        let verified_fence = self
            .require_current_start_authority(&inner.vm_id, "reboot")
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
            let core_operation_id = intent.submission.operation_id.as_str().to_string();
            self.authorize_verified_lease_fence(
                &inner.vm_id,
                verified_fence.as_ref(),
                &core_operation_id,
                "reboot",
                false,
            )
            .await?;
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

        let _lifecycle_guard = self.lock_vm_lifecycle(&inner.vm_id).await;
        {
            let cache = self.cache.lock().await;
            ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
                .map_err(|e| Status::failed_precondition(e.to_string()))?;
        }
        // The runtime reboot awaits the bounded boot-liveness gate; never hold
        // the global cache lock across it (an unrelated request would queue).
        if let Err(error) = self
            .vm_runtime
            .reboot_vm(&inner.vm_id, Some(&meta.operation_id))
            .await
        {
            self.record_legacy_observed_power_state(&inner.vm_id, "failed")
                .await;
            return Err(match error {
                // Preserve the existing `not_found` class for an unknown VM;
                // every other reboot failure (including a boot-liveness
                // timeout) is an internal effect failure with its code.
                ChvError::NotFound { .. } => {
                    Status::not_found(format!("{}: {}", error.error_code(), error))
                }
                _ => legacy_effector_error_status(&error),
            });
        }
        self.vm_runtime
            .observe_generation(&inner.vm_id, &meta.desired_state_version)
            .await;
        let mut cache = self.cache.lock().await;
        cache.observe_vm_generation(&inner.vm_id, &meta.desired_state_version);
        cache.update_vm_observed_power_state(&inner.vm_id, "running");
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
        let _lifecycle_guard = self.lock_vm_lifecycle(&inner.vm_id).await;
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
        if let Err(e) = cleanup_vm_resources(
            &self.cache,
            &self.stord_socket,
            &self.nwd_socket,
            &self.runtime_dir,
            self.volume_leases.as_ref(),
            &inner.vm_id,
            Some(&meta.operation_id),
        )
        .await
        {
            self.record_legacy_observed_power_state(&inner.vm_id, "failed")
                .await;
            return Err(Status::internal(format!("vm cleanup failed: {}", e)));
        }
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
            Err(e) => {
                self.record_legacy_observed_power_state(&inner.vm_id, "failed")
                    .await;
                return Err(Status::not_found(e.to_string()));
            }
        }
        {
            let mut cache = self.cache.lock().await;
            // A delete ends the VM, so its lease fence, migration intent,
            // and pre-existing-volume markers have nothing left to protect.
            // `remove_vm_state` clears them for every actual delete path (this
            // handler, legacy reconcile's delete pass, and the Core `DeleteVm`
            // projection); no automatic start/recovery path calls it. A
            // successful source migration transfers the VM instead of deleting
            // it and calls `forget_vm_projection`, preserving those markers.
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
            let desired_balloon_bytes = inner.desired_balloon_bytes;
            let expected_generation = inner.expected_generation;
            if let Some(expected) = expected_generation {
                if expected == 0 {
                    return Err(Status::invalid_argument(
                        "expected_generation must be greater than zero",
                    ));
                }
                if i64::try_from(expected).is_err() {
                    return Err(Status::invalid_argument(format!(
                        "expected_generation {} must fit a signed 64-bit integer",
                        expected
                    )));
                }
            }
            let compute_resize_requested = desired_balloon_bytes.is_none()
                && (desired_vcpus.is_some() || desired_memory_bytes.is_some());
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
                    if let Some(expected) = expected_generation {
                        if expected != previous.get() {
                            return Err(ChvError::InvalidArgument {
                                field: "expected_generation".to_owned(),
                                reason: format!(
                                    "expected_generation {expected} does not match the journaled Core resource version predecessor {}",
                                    previous.get()
                                ),
                            });
                        }
                    } else if compute_resize_requested
                        && matches!(
                            journaled.observed_power_state,
                            cellhv_core_types::ObservedPowerState::Running
                                | cellhv_core_types::ObservedPowerState::Paused
                        )
                    {
                        return Err(ChvError::InvalidArgument {
                            field: "expected_generation".to_owned(),
                            reason: format!(
                                "{}: live compute resize requires positive expected_generation",
                                cellhv_core_types::LIVE_COMPUTE_UPDATE_CAS_REQUIRED
                            ),
                        });
                    }
                    let intent = crate::legacy_core_adapter::adapt_legacy_vm_resize(
                        &replay_meta,
                        &replay_meta.target_node_id,
                        replay_vm_id.as_str(),
                        desired_vcpus,
                        desired_memory_bytes,
                        desired_balloon_bytes,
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
            let live_compute_resize = compute_resize_requested
                && matches!(
                    current.observed_power_state,
                    cellhv_core_types::ObservedPowerState::Running
                        | cellhv_core_types::ObservedPowerState::Paused
                );
            match expected_generation {
                None if live_compute_resize => {
                    return Err(Status::failed_precondition(format!(
                        "{}: live compute resize requires positive expected_generation",
                        cellhv_core_types::LIVE_COMPUTE_UPDATE_CAS_REQUIRED
                    )));
                }
                None => {}
                Some(expected) if expected != current.resource_version.get() => {
                    let mut status = Status::failed_precondition(format!(
                        "stale expected_generation {} for vm {}: current Core resource version is {}",
                        expected,
                        vm_id.as_str(),
                        current.resource_version.get()
                    ));
                    status.metadata_mut().insert(
                        REFUSAL_REASON_METADATA_KEY,
                        tonic::metadata::MetadataValue::from_static(STALE_GENERATION_REFUSAL),
                    );
                    return Err(status);
                }
                Some(_) => {}
            }
            let expected_core_version = current.resource_version;
            let intent = crate::legacy_core_adapter::adapt_legacy_vm_resize(
                &legacy_meta,
                &meta.target_node_id,
                vm_id.as_str(),
                inner.desired_vcpus,
                inner.desired_memory_bytes,
                inner.desired_balloon_bytes,
                &current,
                expected_core_version,
            )
            .map_err(legacy_adapter_refusal)?;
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
        // #1249: serialize the legacy resize with NMI proof+adapter and the
        // other per-VM lifecycle transitions; resize does not change power
        // state, so the existing desired/observed evidence is preserved.
        let _lifecycle_guard = self.lock_vm_lifecycle(&inner.vm_id).await;
        let legacy_resize = if let Some(target) = inner.desired_balloon_bytes {
            if inner.desired_vcpus.is_some() || inner.desired_memory_bytes.is_some() {
                Err(ChvError::InvalidArgument {
                    field: "balloon".to_string(),
                    reason: "balloon target resize cannot be combined with vCPU/memory resize"
                        .to_string(),
                })
            } else {
                self.vm_runtime
                    .update_vm_balloon_target(&inner.vm_id, target, Some(&meta.operation_id))
                    .await
            }
        } else {
            self.vm_runtime
                .resize_vm(
                    &inner.vm_id,
                    inner.desired_vcpus,
                    inner.desired_memory_bytes,
                    Some(&meta.operation_id),
                )
                .await
        };
        if let Err(error) = legacy_resize {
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
        if !inner.online && !inner.attachment_id.is_empty() {
            return Ok(Response::new(proto::AckResponse {
                result: typed_refusal_meta(
                    &meta.operation_id,
                    self.cache.lock().await.observed_generation.clone(),
                    &ChvError::InvalidArgument {
                        field: "attachment_id".to_owned(),
                        reason: "must be empty unless online attach intent is set".to_owned(),
                    },
                ),
            }));
        }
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
                    attachment_id: inner.attachment_id.clone(),
                    online: inner.online,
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
        if inner.online {
            // ADR-053 O2b fail-closed: the legacy non-Core inline path cannot
            // prove strict Running/durable observe semantics, so it must never
            // silently attach online intent through the stopped/next-boot path.
            let observed_generation = self.cache.lock().await.observed_generation.clone();
            return Ok(Response::new(proto::AckResponse {
                result: typed_refusal_meta(
                    &meta.operation_id,
                    observed_generation,
                    &ChvError::InvalidArgument {
                        field: "online".to_owned(),
                        reason: "online attach requires durable Core authority and is unavailable on the legacy path".to_owned(),
                    },
                ),
            }));
        }
        // #1249: serialize the legacy VM attachment mutation with the other
        // per-VM lifecycle operations and NMI proof+adapter.
        let _lifecycle_guard = self.lock_vm_lifecycle(&vol.vm_id).await;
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

        // #1249: serialize the legacy VM detachment mutation with the other
        // per-VM lifecycle operations and NMI proof+adapter.
        let _lifecycle_guard = self.lock_vm_lifecycle(&inner.vm_id).await;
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
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        // Row 16: on a core-managed node the detached standalone data-volume
        // resize is journaled and executed by Core under the volume's
        // single-writer lock. The runtime owns provenance/class/format,
        // growth-only, generation/attachment gates, and cache projection. The
        // legacy direct-stord (+ hypervisor disk resize) path below remains
        // unchanged for non-core-managed nodes (including all attached cases).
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
                crate::legacy_core_adapter::LegacyVolumeMutation::Resize {
                    volume_id: inner.volume_id.clone(),
                    expected_generation: inner.expected_generation,
                    backend_class: inner.backend_class.clone(),
                    volume_spec_json: inner.volume_spec_json.clone(),
                    owner_id: inner.owner_id.clone(),
                    volume_kind: inner.volume_kind.clone(),
                    current_size_bytes: inner.current_size_bytes,
                    new_size_bytes: inner.new_size_bytes,
                    attached_vm_id: inner.attached_vm_id.clone(),
                    online: inner.online,
                    attachment_id: inner.attachment_id.clone(),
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
        // ADR-053 O2a: explicit online intent is Core-managed authority only.
        // A legacy/absent/NULL authority must fail closed here before touching
        // the session-first stord resize or legacy `resize_disk` fallback.
        if inner.online || !inner.attachment_id.is_empty() {
            return Err(Status::failed_precondition(
                "online volume resize requires Core-managed authority; refusing to fall back to \
                 the legacy session-first resize path",
            ));
        }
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
                    "vm.resize-disk failed; volume resized on disk but VM may need restart"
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
        let marker_present = legacy_copy_replay_requested(&req);
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        // Row 3: on a core-managed node a qualified detached standalone local
        // raw data-volume restore is journaled and executed by Core under the
        // volume's single-writer lock. The runtime owns provenance, generation,
        // attachment/lease gates and the verified stord restore. The legacy
        // direct-stord (+ copy replay fence) path below remains unchanged for
        // non-core-managed nodes and all non-qualified cases.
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
                crate::legacy_core_adapter::LegacyVolumeMutation::Restore {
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
                crate::legacy_core_adapter::LegacyVmMutation::Pause {
                    vm_id: inner.vm_id.clone(),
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
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let _lifecycle_guard = self.lock_vm_lifecycle(&inner.vm_id).await;
        let cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        drop(cache);
        if let Err(error) = self
            .vm_runtime
            .pause_vm(&inner.vm_id, Some(&meta.operation_id))
            .await
        {
            self.record_legacy_observed_power_state(&inner.vm_id, "failed")
                .await;
            return Err(Status::internal(error.to_string()));
        }
        self.record_applied_vm_generation(&inner.vm_id, &meta.desired_state_version)
            .await;
        self.record_legacy_observed_power_state(&inner.vm_id, "paused")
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
        let verified_fence = self
            .require_current_start_authority(&inner.vm_id, "resume")
            .await?;
        if let Some(fence) = verified_fence.as_ref() {
            tracing::info!(
                marker = "NFS_LEASE_FENCED",
                vm_id = %inner.vm_id,
                volume_id = %fence.volume_id,
                epoch = fence.epoch,
                operation_id = %meta.operation_id,
                "explicit resume admitted under the current nfs write epoch; the lease fence is retained"
            );
        }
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
                crate::legacy_core_adapter::LegacyVmMutation::Resume {
                    vm_id: inner.vm_id.clone(),
                },
                expected_version,
            )
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
            // A resume never lifts the fence, but the executor still needs a
            // durable, operation-scoped, non-clearing authorization checked
            // against the fence immediately before adapter.resume_vm. Persist
            // it under the derived Core operation id before submission so an
            // enforcement rewrite or process restart cannot bypass the
            // current-epoch authority check performed above.
            let core_operation_id = intent.submission.operation_id.as_str().to_string();
            self.authorize_verified_lease_fence(
                &inner.vm_id,
                verified_fence.as_ref(),
                &core_operation_id,
                "resume",
                true,
            )
            .await?;
            let accepted = match authority.submit(intent.submission).await {
                Ok(accepted) => accepted,
                Err(error) => {
                    // The spent authorization must not admit a later resume;
                    // the fence itself stays.
                    let mut cache = self.cache.lock().await;
                    if cache
                        .clear_lease_fence_resume_authorization(&inner.vm_id, &core_operation_id)
                    {
                        self.persist_cache(&cache).await;
                    }
                    return Err(map_authority_error(error));
                }
            };
            if matches!(
                accepted.operation.status,
                cellhv_core_types::OperationStatus::Succeeded
                    | cellhv_core_types::OperationStatus::Failed
                    | cellhv_core_types::OperationStatus::Unsupported
            ) {
                // A terminal replay will not run the executor; withdraw the
                // authorization we just minted while retaining the fence.
                let mut cache = self.cache.lock().await;
                if cache.clear_lease_fence_resume_authorization(&inner.vm_id, &core_operation_id) {
                    self.persist_cache(&cache).await;
                }
            }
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
        let _lifecycle_guard = self.lock_vm_lifecycle(&inner.vm_id).await;
        let cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        drop(cache);
        if let Err(error) = self
            .vm_runtime
            .resume_vm(&inner.vm_id, Some(&meta.operation_id))
            .await
        {
            self.record_legacy_observed_power_state(&inner.vm_id, "failed")
                .await;
            return Err(Status::internal(error.to_string()));
        }
        self.record_applied_vm_generation(&inner.vm_id, &meta.desired_state_version)
            .await;
        self.record_legacy_observed_power_state(&inner.vm_id, "running")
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

    /// Journal-only diagnostic NMI injection.
    ///
    /// Core-managed nodes route through the Core journal (`InjectNmiVm`,
    /// additive Core migration 0019), which re-checks strict durable
    /// desired+observed Running before the adapter call. Legacy nodes prove
    /// the same state from NodeCache evidence before touching the adapter; a
    /// missing, unobserved, or non-Running VM is refused with a typed
    /// `failed_precondition` and zero hypervisor calls. NMI never mutates
    /// desired/runtime power state or advances the observed generation.
    async fn inject_nmi_vm(
        &self,
        req: Request<proto::InjectNmiVmRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "inject_nmi_vm")
            .await?;
        if !chv_common::is_safe_id(&req.get_ref().vm_id) {
            return Err(Status::invalid_argument("invalid vm_id"));
        }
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
            .await
            .map_err(map_inject_nmi_missing_vm_status)?;
            let intent = crate::legacy_core_adapter::adapt_legacy_vm_mutation(
                &legacy_meta,
                &meta.target_node_id,
                crate::legacy_core_adapter::LegacyVmMutation::InjectNmi {
                    vm_id: inner.vm_id.clone(),
                },
                expected_version,
            )
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
            let accepted = authority
                .submit(intent.submission)
                .await
                .map_err(map_inject_nmi_authority_error)?;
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
        // #1249 review: serialize the state proof and adapter call with the
        // legacy power-state transition handlers so a concurrent pause/stop
        // cannot invalidate the proof after it is taken and before the NMI
        // reaches the guest. Lock order: per-VM lock, then cache.
        let _lifecycle_guard = self.lock_vm_lifecycle(&inner.vm_id).await;
        {
            let cache = self.cache.lock().await;
            ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
                .map_err(|e| Status::failed_precondition(e.to_string()))?;
            if cache.get_fragment("vm", &inner.vm_id).is_none() {
                return Err(Status::from(ChvError::Precondition {
                    code: "INJECT_NMI_VM_NOT_FOUND".to_string(),
                    reason: format!("vm {} is not present on this node", inner.vm_id),
                }));
            }
            let Some(evidence) = cache.vm_power_state_evidence(&inner.vm_id) else {
                return Err(Status::from(ChvError::Precondition {
                    code: "INJECT_NMI_VM_STATE_UNOBSERVED".to_string(),
                    reason: format!(
                        "vm {} has no desired/observed power-state evidence",
                        inner.vm_id
                    ),
                }));
            };
            let desired = evidence.desired_power_state.trim().to_ascii_lowercase();
            let observed = evidence.observed_power_state.trim().to_ascii_lowercase();
            if desired.is_empty()
                || observed.is_empty()
                || desired == "unknown"
                || observed == "unknown"
            {
                return Err(Status::from(ChvError::Precondition {
                    code: "INJECT_NMI_VM_STATE_UNOBSERVED".to_string(),
                    reason: format!(
                        "vm {} power state is unobserved (desired={desired:?}, observed={observed:?})",
                        inner.vm_id
                    ),
                }));
            }
            if desired != "running" || observed != "running" {
                return Err(Status::from(ChvError::Precondition {
                    code: "INJECT_NMI_VM_NOT_RUNNING".to_string(),
                    reason: format!(
                        "vm {} must have desired and observed power state running (desired={desired:?}, observed={observed:?})",
                        inner.vm_id
                    ),
                }));
            }
        }
        self.vm_runtime
            .inject_nmi_if_running(&inner.vm_id, Some(&meta.operation_id))
            .await
            .map_err(|e| legacy_inject_nmi_error_status(&e))?;
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: "".to_string(),
                human_summary: "vm NMI injected".to_string(),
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
        // #1249: serialize the ACPI power-button side effect with legacy NMI
        // proof+adapter and lifecycle transitions. The guest controls whether
        // and when it transitions, so no immediate power evidence is invented.
        let _lifecycle_guard = self.lock_vm_lifecycle(&inner.vm_id).await;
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
        // #1249: serialize the legacy live device mutation with the per-VM
        // lifecycle lock shared by NMI and power transitions.
        let _lifecycle_guard = self.lock_vm_lifecycle(&inner.vm_id).await;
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
        // #1251: the legacy AddDisk contract has no separate volume-id
        // field; its `disk_id` is the durable CHV volume/device id (the same
        // identity legacy create emits as the disk `id`). Refuse empty or
        // unsafe ids rather than deriving an ambiguous/truncated serial.
        if inner.disk_id.is_empty() {
            return Err(Status::invalid_argument(
                "add_disk requires a non-empty disk_id carrying the durable CHV volume id for the virtio-blk serial",
            ));
        }
        let serial = chv_hypervisor_api::virtio_blk_serial_for_volume_id(&inner.disk_id)
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        let params = chv_hypervisor_api::AddDiskParams {
            path: std::path::PathBuf::from(&inner.disk_path),
            read_only: inner.read_only,
            id: Some(inner.disk_id.clone()),
            serial: Some(serial),
            image_type,
            direct: false,
            qos: None,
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
        let _lifecycle_guard = self.lock_vm_lifecycle(&inner.vm_id).await;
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
        let _lifecycle_guard = self.lock_vm_lifecycle(&inner.vm_id).await;
        let cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        let mtu = legacy_add_net_mtu_from_cache(&cache, &inner.net_id)
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
        drop(cache);
        let params = chv_hypervisor_api::AddNetParams {
            tap_name: inner.tap_name.clone(),
            mac_address: inner.mac_address.clone(),
            id: if inner.net_id.is_empty() {
                None
            } else {
                Some(inner.net_id.clone())
            },
            mtu,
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

    async fn attach_network(
        &self,
        req: Request<proto::AttachNetworkRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "attach_network")
            .await?;
        let inner = req.into_inner();
        let Some(ref authority) = self.core_authority else {
            if inner.online {
                let meta = inner
                    .meta
                    .as_ref()
                    .ok_or_else(|| Status::invalid_argument("missing meta"))?;
                let observed_generation = self.cache.lock().await.observed_generation.clone();
                return Ok(Response::new(proto::AckResponse {
                    result: typed_refusal_meta(
                        &meta.operation_id,
                        observed_generation,
                        &ChvError::InvalidArgument {
                            field: "online".to_owned(),
                            reason: "online network attach requires durable Core authority and is unavailable on the legacy path".to_owned(),
                        },
                    ),
                }));
            }
            return Err(Status::unimplemented(
                "attach_network requires core-managed mode",
            ));
        };
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let proto_attachment = inner
            .attachment
            .clone()
            .ok_or_else(|| Status::invalid_argument("missing attachment"))?;
        let attachment =
            crate::legacy_core_adapter::network_attachment_from_proto(proto_attachment)
                .map_err(|e| Status::invalid_argument(e.to_string()))?;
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
            crate::legacy_core_adapter::LegacyVmMutation::AttachNetwork {
                vm_id: inner.vm_id.clone(),
                attachment,
                online: inner.online,
            },
            expected_version,
        )
        .map_err(|e| Status::invalid_argument(e.to_string()))?;
        let core_operation_id = intent.submission.operation_id.clone();
        authority
            .submit(intent.submission)
            .await
            .map_err(map_authority_error)?;
        let outcome = await_core_topology_outcome(authority, &core_operation_id).await?;
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: outcome.status,
                node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                error_code: outcome.error_code,
                human_summary: outcome.human_summary,
                receiver_url: String::new(),
            }),
        }))
    }

    async fn detach_network(
        &self,
        req: Request<proto::DetachNetworkRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "detach_network")
            .await?;
        let inner = req.into_inner();
        let Some(ref authority) = self.core_authority else {
            return Err(Status::unimplemented(
                "detach_network requires core-managed mode",
            ));
        };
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
            crate::legacy_core_adapter::LegacyVmMutation::DetachNetwork {
                vm_id: inner.vm_id.clone(),
                attachment_id: inner.attachment_id.clone(),
            },
            expected_version,
        )
        .map_err(|e| Status::invalid_argument(e.to_string()))?;
        let core_operation_id = intent.submission.operation_id.clone();
        authority
            .submit(intent.submission)
            .await
            .map_err(map_authority_error)?;
        let outcome = await_core_topology_outcome(authority, &core_operation_id).await?;
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: outcome.status,
                node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                error_code: outcome.error_code,
                human_summary: outcome.human_summary,
                receiver_url: String::new(),
            }),
        }))
    }

    async fn replace_network_attachment(
        &self,
        req: Request<proto::ReplaceNetworkAttachmentRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "replace_network_attachment")
            .await?;
        let inner = req.into_inner();
        let Some(ref authority) = self.core_authority else {
            return Err(Status::unimplemented(
                "replace_network_attachment requires core-managed mode",
            ));
        };
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let proto_attachment = inner
            .attachment
            .clone()
            .ok_or_else(|| Status::invalid_argument("missing attachment"))?;
        let attachment =
            crate::legacy_core_adapter::network_attachment_from_proto(proto_attachment)
                .map_err(|e| Status::invalid_argument(e.to_string()))?;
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
            crate::legacy_core_adapter::LegacyVmMutation::ReplaceNetworkAttachment {
                vm_id: inner.vm_id.clone(),
                attachment_id: inner.attachment_id.clone(),
                attachment,
            },
            expected_version,
        )
        .map_err(|e| Status::invalid_argument(e.to_string()))?;
        let core_operation_id = intent.submission.operation_id.clone();
        authority
            .submit(intent.submission)
            .await
            .map_err(map_authority_error)?;
        let outcome = await_core_topology_outcome(authority, &core_operation_id).await?;
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: outcome.status,
                node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                error_code: outcome.error_code,
                human_summary: outcome.human_summary,
                receiver_url: String::new(),
            }),
        }))
    }

    async fn attach_iso_media(
        &self,
        req: Request<proto::AttachIsoMediaRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "attach_iso_media")
            .await?;
        let inner = req.into_inner();
        let Some(ref authority) = self.core_authority else {
            return Err(Status::unimplemented(
                "attach_iso_media requires core-managed mode",
            ));
        };
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let proto_attachment = inner
            .attachment
            .clone()
            .ok_or_else(|| Status::invalid_argument("missing attachment"))?;
        let attachment = cellhv_core_types::IsoMediaAttachmentRef {
            attachment_id: proto_attachment.attachment_id,
            source_path: proto_attachment.source_path,
        };
        attachment
            .validate()
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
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
            crate::legacy_core_adapter::LegacyVmMutation::AttachIsoMedia {
                vm_id: inner.vm_id.clone(),
                attachment,
            },
            expected_version,
        )
        .map_err(|e| Status::invalid_argument(e.to_string()))?;
        let core_operation_id = intent.submission.operation_id.clone();
        authority
            .submit(intent.submission)
            .await
            .map_err(map_authority_error)?;
        let outcome = await_core_topology_outcome(authority, &core_operation_id).await?;
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: outcome.status,
                node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                error_code: outcome.error_code,
                human_summary: outcome.human_summary,
                receiver_url: String::new(),
            }),
        }))
    }

    async fn detach_iso_media(
        &self,
        req: Request<proto::DetachIsoMediaRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "detach_iso_media")
            .await?;
        let inner = req.into_inner();
        let Some(ref authority) = self.core_authority else {
            return Err(Status::unimplemented(
                "detach_iso_media requires core-managed mode",
            ));
        };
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
            crate::legacy_core_adapter::LegacyVmMutation::DetachIsoMedia {
                vm_id: inner.vm_id.clone(),
                attachment_id: inner.attachment_id.clone(),
            },
            expected_version,
        )
        .map_err(|e| Status::invalid_argument(e.to_string()))?;
        let core_operation_id = intent.submission.operation_id.clone();
        authority
            .submit(intent.submission)
            .await
            .map_err(map_authority_error)?;
        let outcome = await_core_topology_outcome(authority, &core_operation_id).await?;
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: outcome.status,
                node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                error_code: outcome.error_code,
                human_summary: outcome.human_summary,
                receiver_url: String::new(),
            }),
        }))
    }

    async fn update_boot_order(
        &self,
        req: Request<proto::UpdateBootOrderRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "update_boot_order")
            .await?;
        let inner = req.into_inner();
        let Some(ref authority) = self.core_authority else {
            return Err(Status::unimplemented(
                "update_boot_order requires core-managed mode",
            ));
        };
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
            crate::legacy_core_adapter::LegacyVmMutation::UpdateBootOrder {
                vm_id: inner.vm_id.clone(),
                ordered_attachment_ids: inner.ordered_attachment_ids.clone(),
            },
            expected_version,
        )
        .map_err(|e| Status::invalid_argument(e.to_string()))?;
        let core_operation_id = intent.submission.operation_id.clone();
        authority
            .submit(intent.submission)
            .await
            .map_err(map_authority_error)?;
        let outcome = await_core_topology_outcome(authority, &core_operation_id).await?;
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id.clone(),
                status: outcome.status,
                node_observed_generation: self.cache.lock().await.observed_generation.clone(),
                error_code: outcome.error_code,
                human_summary: outcome.human_summary,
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
        let _lifecycle_guard = self.lock_vm_lifecycle(&inner.vm_id).await;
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
        // #1249: a snapshot pauses/resumes the guest internally; hold the
        // per-VM lifecycle lock so an NMI cannot interleave with the paused
        // window or a concurrent lifecycle transition.
        let _lifecycle_guard = self.lock_vm_lifecycle(&inner.vm_id).await;
        let cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        drop(cache);
        if let Err(error) = self
            .vm_runtime
            .snapshot_vm(&inner.vm_id, &inner.destination, Some(&meta.operation_id))
            .await
        {
            self.record_legacy_observed_power_state(&inner.vm_id, "failed")
                .await;
            return Err(Status::internal(error.to_string()));
        }
        self.refresh_legacy_observed_power_from_adapter(&inner.vm_id)
            .await;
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
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        let restore_options = crate::legacy_core_adapter::restore_options_from_proto(
            inner.prefault,
            inner.memory_restore_mode,
        )
        .map_err(|error| Status::invalid_argument(error.to_string()))?;
        // Row 4: on a core-managed node a qualified VM snapshot restore is
        // journaled and executed by Core under the VM's single-writer lock.
        // The runtime owns snapshot confinement, configuration cross-checks,
        // durable restore markers and the fresh-VMM restore. The legacy
        // direct-hypervisor path below remains byte-for-byte unchanged for
        // non-core-managed nodes (including ignoring the additive
        // `expected_generation` field).
        if let Some(ref authority) = self.core_authority {
            if meta.target_node_id != inner.node_id {
                return Err(Status::invalid_argument(
                    "meta.target_node_id must match request node_id",
                ));
            }
            if inner.expected_generation == 0 {
                return Err(Status::invalid_argument(
                    "expected_generation must be greater than zero",
                ));
            }
            if i64::try_from(inner.expected_generation).is_err() {
                return Err(Status::invalid_argument(format!(
                    "expected_generation {} must fit a signed 64-bit integer",
                    inner.expected_generation
                )));
            }
            if !chv_common::is_safe_id(&inner.vm_id) {
                return Err(Status::invalid_argument(format!(
                    "vm_id '{}' is not a safe vm id",
                    inner.vm_id
                )));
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
            // `inner.expected_generation` is the caller-observed control-plane
            // VM desired generation (timestamp-shaped in practice), distinct
            // from the Core VM CAS counter resolved above as `expected_version`
            // (the journaled one on replay, the live VM version on first
            // arrival). Pass both through unchanged: E stays bound into the
            // journaled command/fingerprint while the resolved Core version is
            // the submission's `expected_vm_version` CAS target. Do not require
            // E == Core V.
            let intent = crate::legacy_core_adapter::adapt_legacy_vm_mutation(
                &legacy_meta,
                &inner.node_id,
                crate::legacy_core_adapter::LegacyVmMutation::RestoreSnapshot {
                    vm_id: inner.vm_id.clone(),
                    snapshot_path: inner.source.clone(),
                    expected_generation: inner.expected_generation,
                    restore_options,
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
        // #1249: serialize snapshot restore with NMI proof+adapter and other
        // per-VM lifecycle transitions.
        let _lifecycle_guard = self.lock_vm_lifecycle(&inner.vm_id).await;
        let cache = self.cache.lock().await;
        ControlPlaneClient::stale_generation_check(meta, &cache, "vm", &inner.vm_id)
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        drop(cache);
        if let Err(error) = self
            .vm_runtime
            .restore_snapshot_with_options(
                &inner.vm_id,
                &inner.source,
                &restore_options,
                Some(&meta.operation_id),
            )
            .await
        {
            self.record_legacy_observed_power_state(&inner.vm_id, "failed")
                .await;
            return Err(Status::internal(error.to_string()));
        }
        self.refresh_legacy_observed_power_from_adapter(&inner.vm_id)
            .await;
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
        let _lifecycle_guard = self.lock_vm_lifecycle(&inner.vm_id).await;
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
        let l2 = network_l2_from_fragment(&spec)
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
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
        let l2 = network_l2_from_fragment(&spec)
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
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
        let inner = req.into_inner();
        // Request-shape validation precedes the mode/authority gate so a
        // degenerate payload is always typed InvalidArgument rather than a
        // capability refusal (and never silently reaches the legacy lane).
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        // Issue #1247: validate explicit migration tuning (or default it for
        // legacy requests) before any migration work, including before the
        // Core route adapts the request.
        let migration_options = migration_send_options_from_proto(inner.config.as_ref())
            .map_err(Status::invalid_argument)?;
        if let Some(authority) = self.migration_route_authority("migrate_vm")? {
            return self.migrate_vm_core(&authority, &inner).await;
        }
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
                // Issue #1247: refuse an unsupported tuning/destination
                // combination before any disk pre-copy or send-migration work.
                migration_options
                    .validate_for_destination_url(&destination_url)
                    .map_err(|error| {
                        Status::invalid_argument(format!("invalid migration tuning: {error}"))
                    })?;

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

                let mut disk_config = build_source_disk_config(
                    inner.config.as_ref(),
                    attached_volumes,
                    &dest_host,
                    self.stord_socket.clone(),
                    allow_insecure_unauthenticated,
                    migration_options,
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

                let migration_id = if inner.migration_id.is_empty() {
                    operation_id.as_str()
                } else {
                    inner.migration_id.as_str()
                };
                let migration_tls_dir = self
                    .materialize_migration_tls_for_legacy(
                        &vm_id,
                        migration_id,
                        chv_common::migration_tls::MIGRATION_TLS_SOURCE_ROLE,
                        &destination_url,
                        inner.config.as_ref(),
                    )
                    .await
                    .map_err(migration_tls_refusal_status)?;
                disk_config.migration_tls_dir = migration_tls_dir.clone();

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
                let migration_id_for_task = migration_id.to_string();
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
                let migration_power = Some(crate::migration::MigrationPowerHooks::new(
                    self.cache.clone(),
                    self.cache_path.clone(),
                    self.vm_lifecycle_locks.clone(),
                ));
                let leases_for_reaper = self.volume_leases.clone();
                let cache_for_failure = self.cache.clone();
                let node_id_for_failure = my_node_id.clone();
                let vm_id_for_failure = vm_id.clone();
                let op_id_for_failure = operation_id.clone();
                let tls_cleanup_materializer = self.migration_tls_materializer.clone();
                let tls_cleanup_dir = migration_tls_dir.clone();
                let handle = tokio::spawn(async move {
                    let transfer_for_cleanup = transfer_for_task.clone();
                    let result = crate::migration::source_migration_with_disk_precopy(
                        vm_runtime,
                        vm_id,
                        op_id_for_task,
                        migration_id_for_task,
                        node_id_for_task,
                        destination_url,
                        disk_config,
                        Some(progress_reporter),
                        cancel_for_task,
                        transfer_for_task,
                        intent_sink,
                        migration_power,
                    )
                    .await;
                    // ADR-056 §3: remove the source snapshot only after a
                    // definite terminal return (success, pre-send refusal, or
                    // typed source-resumed/timeout-cancel). A sealed unknown
                    // transfer may still be referenced by CH; retain it.
                    if !transfer_for_cleanup.is_unknown() {
                        if let (Some(dir), Some(materializer)) = (
                            tls_cleanup_dir.as_deref(),
                            tls_cleanup_materializer.as_ref(),
                        ) {
                            materializer
                                .cleanup(
                                    std::path::Path::new(dir),
                                    chv_common::migration_tls::MIGRATION_TLS_SOURCE_ROLE,
                                )
                                .await;
                        }
                    }
                    result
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
                // exactly to `[migration] advertise_address` (E09 §5.7).
                // ADR-056 requires native mTLS for the memory stream, but D-CL7
                // isolation still applies; a wildcard bind or a guessed
                // management/interface address would expose the endpoint
                // outside the exclusive migration segment, so absence fails
                // closed.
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
                let migration_id = if inner.migration_id.is_empty() {
                    operation_id.as_str()
                } else {
                    inner.migration_id.as_str()
                };
                let migration_tls_dir = self
                    .materialize_migration_tls_for_legacy(
                        &vm_id,
                        migration_id,
                        chv_common::migration_tls::MIGRATION_TLS_DESTINATION_ROLE,
                        &receiver_url,
                        inner.config.as_ref(),
                    )
                    .await
                    .map_err(migration_tls_refusal_status)?;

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
                let migration_power = Some(crate::migration::MigrationPowerHooks::new(
                    self.cache.clone(),
                    self.cache_path.clone(),
                    self.vm_lifecycle_locks.clone(),
                ));
                let handle = crate::migration::spawn_destination_migration_with_tls(
                    vm_runtime,
                    vm_id,
                    operation_id.clone(),
                    migration_id.to_string(),
                    receiver_url,
                    migration_tls_dir,
                    self.migration_tls_materializer.clone(),
                    transfer_for_task,
                    migration_power,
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

    /// E08: relay the offline local→nfs copy to stord. The agent is a
    /// carrier (D-E08-1): it resolves the export identity it already
    /// advertises, derives the temp locator from the operation, and never
    /// accepts a volume path from the control plane (D-E08-10).
    async fn migrate_volume(
        &self,
        req: Request<proto::MigrateVolumeRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "migrate_volume")
            .await?;
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        if !chv_common::is_safe_id(&inner.volume_id) {
            return Err(Status::invalid_argument(format!(
                "'{}' is not a safe volume id (must be a single path component)",
                inner.volume_id
            )));
        }
        let operation_id = if inner.operation_id.is_empty() {
            meta.operation_id.clone()
        } else {
            inner.operation_id.clone()
        };
        if !chv_common::is_safe_id(&operation_id) {
            return Err(Status::invalid_argument(format!(
                "'{operation_id}' is not a safe operation id"
            )));
        }
        let request = build_volume_copy_request(&inner, &operation_id)?;
        let mut stord = crate::daemon_clients::StordClient::connect(&self.stord_socket)
            .await
            .map_err(|e| Status::unavailable(format!("stord unavailable: {}", e)))?;
        stord.copy_volume(request).await.map_err(Status::from)?;
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id,
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: String::new(),
                human_summary: "volume copy accepted".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn get_volume_migration_status(
        &self,
        req: Request<proto::GetVolumeMigrationStatusRequest>,
    ) -> Result<Response<proto::VolumeMigrationStatusResponse>, Status> {
        self.ensure_request_targets_this_node(
            &req.get_ref().node_id,
            "get_volume_migration_status",
        )
        .await?;
        let inner = req.into_inner();
        let operation_id = if inner.operation_id.is_empty() {
            inner
                .meta
                .as_ref()
                .map(|meta| meta.operation_id.clone())
                .unwrap_or_default()
        } else {
            inner.operation_id.clone()
        };
        if operation_id.is_empty() {
            return Err(Status::invalid_argument("missing operation_id"));
        }
        let mut stord = crate::daemon_clients::StordClient::connect(&self.stord_socket)
            .await
            .map_err(|e| Status::unavailable(format!("stord unavailable: {}", e)))?;
        let status = stord
            .get_volume_copy_status(&operation_id)
            .await
            .map_err(Status::from)?;
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        let Some(status) = status else {
            return Ok(Response::new(proto::VolumeMigrationStatusResponse {
                meta: Some(proto::ResultMeta {
                    operation_id,
                    status: "error".to_string(),
                    node_observed_generation: observed_generation,
                    error_code: "VOLUME_MIGRATION_NOT_FOUND".to_string(),
                    human_summary: "no copy is known for this operation (stord restarted?)"
                        .to_string(),
                    receiver_url: String::new(),
                }),
                volume_id: inner.volume_id,
                phase: String::new(),
                bytes_copied: 0,
                total_bytes: 0,
                source_digest: String::new(),
                dest_digest: String::new(),
                temp_locator: String::new(),
                error_code: "VOLUME_MIGRATION_NOT_FOUND".to_string(),
                error_message: "no copy is known for this operation (stord restarted?)".to_string(),
            }));
        };
        let phase = chv_stord_api::chv_stord_api::VolumeCopyPhase::try_from(status.phase)
            .map(volume_copy_phase_name)
            .unwrap_or("Unknown")
            .to_string();
        Ok(Response::new(proto::VolumeMigrationStatusResponse {
            meta: Some(proto::ResultMeta {
                operation_id,
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: status.error_code.clone(),
                human_summary: status.error_message.clone(),
                receiver_url: String::new(),
            }),
            volume_id: inner.volume_id,
            phase,
            bytes_copied: status.bytes_copied,
            total_bytes: status.total_bytes,
            source_digest: status.source_digest,
            dest_digest: status.dest_digest,
            temp_locator: status.temp_locator,
            error_code: status.error_code,
            error_message: status.error_message,
        }))
    }

    async fn cancel_volume_migration(
        &self,
        req: Request<proto::CancelVolumeMigrationRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "cancel_volume_migration")
            .await?;
        let inner = req.into_inner();
        let operation_id = if inner.operation_id.is_empty() {
            inner
                .meta
                .as_ref()
                .map(|meta| meta.operation_id.clone())
                .unwrap_or_default()
        } else {
            inner.operation_id.clone()
        };
        if operation_id.is_empty() {
            return Err(Status::invalid_argument("missing operation_id"));
        }
        let mut stord = crate::daemon_clients::StordClient::connect(&self.stord_socket)
            .await
            .map_err(|e| Status::unavailable(format!("stord unavailable: {}", e)))?;
        stord
            .cancel_volume_copy(&operation_id, Some(&operation_id))
            .await
            .map_err(Status::from)?;
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id,
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: String::new(),
                human_summary: "volume copy cancellation requested".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn commit_volume_migration(
        &self,
        req: Request<proto::CommitVolumeMigrationRequest>,
    ) -> Result<Response<proto::CommitVolumeMigrationResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "commit_volume_migration")
            .await?;
        let inner = req.into_inner();
        let operation_id = if inner.operation_id.is_empty() {
            inner
                .meta
                .as_ref()
                .map(|meta| meta.operation_id.clone())
                .unwrap_or_default()
        } else {
            inner.operation_id.clone()
        };
        if operation_id.is_empty() {
            return Err(Status::invalid_argument("missing operation_id"));
        }
        if !chv_common::is_safe_id(&inner.volume_id) {
            return Err(Status::invalid_argument(format!(
                "'{}' is not a safe volume id",
                inner.volume_id
            )));
        }
        if inner.nfs_mount_path.is_empty() || inner.nfs_fsid.is_empty() {
            return Err(Status::invalid_argument(
                "class nfs commit requires the export identity (nfs_mount_path, nfs_fsid)",
            ));
        }
        let nfs = crate::spec::NfsVolumeSpec {
            mount_path: inner.nfs_mount_path.clone(),
            fsid: inner.nfs_fsid.clone(),
            image_type: "raw".to_string(),
            migratable: true,
        };
        let options = nfs.locator_options().map_err(Status::invalid_argument)?;
        let final_path = nfs
            .volume_locator(&inner.volume_id)
            .map_err(Status::invalid_argument)?;
        let mut stord = crate::daemon_clients::StordClient::connect(&self.stord_socket)
            .await
            .map_err(|e| Status::unavailable(format!("stord unavailable: {}", e)))?;
        let response = stord
            .commit_volume_copy(
                &operation_id,
                chv_stord_api::chv_stord_api::BackendLocator {
                    backend_class: "nfs".to_string(),
                    locator: final_path.to_string_lossy().into_owned(),
                    options,
                },
                &inner.volume_id,
                &inner.temp_locator,
                &inner.expected_digest,
                Some(&operation_id),
            )
            .await
            .map_err(Status::from)?;
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::CommitVolumeMigrationResponse {
            meta: Some(proto::ResultMeta {
                operation_id,
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: String::new(),
                human_summary: "volume copy committed".to_string(),
                receiver_url: String::new(),
            }),
            volume_id: inner.volume_id,
            final_locator: response.absolute_path,
        }))
    }

    async fn close_volume_migration(
        &self,
        req: Request<proto::CloseVolumeMigrationRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "close_volume_migration")
            .await?;
        let inner = req.into_inner();
        let operation_id = if inner.operation_id.is_empty() {
            inner
                .meta
                .as_ref()
                .map(|meta| meta.operation_id.clone())
                .unwrap_or_default()
        } else {
            inner.operation_id.clone()
        };
        if operation_id.is_empty() {
            return Err(Status::invalid_argument("missing operation_id"));
        }
        let mut stord = crate::daemon_clients::StordClient::connect(&self.stord_socket)
            .await
            .map_err(|e| Status::unavailable(format!("stord unavailable: {}", e)))?;
        stord
            .close_volume_copy_session(&inner.volume_id, Some(&operation_id))
            .await
            .map_err(Status::from)?;
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id,
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: String::new(),
                human_summary: "volume copy session closed".to_string(),
                receiver_url: String::new(),
            }),
        }))
    }

    async fn destroy_volume_migration(
        &self,
        req: Request<proto::DestroyVolumeMigrationRequest>,
    ) -> Result<Response<proto::AckResponse>, Status> {
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "destroy_volume_migration")
            .await?;
        let inner = req.into_inner();
        let operation_id = if inner.operation_id.is_empty() {
            inner
                .meta
                .as_ref()
                .map(|meta| meta.operation_id.clone())
                .unwrap_or_default()
        } else {
            inner.operation_id.clone()
        };
        if operation_id.is_empty() {
            return Err(Status::invalid_argument("missing operation_id"));
        }
        if !chv_common::is_safe_id(&inner.volume_id) {
            return Err(Status::invalid_argument(format!(
                "'{}' is not a safe volume id",
                inner.volume_id
            )));
        }
        if inner.nfs_mount_path.is_empty() || inner.nfs_fsid.is_empty() {
            return Err(Status::invalid_argument(
                "class nfs destroy requires the export identity (nfs_mount_path, nfs_fsid)",
            ));
        }
        if inner.temp_locator.is_empty() {
            return Err(Status::invalid_argument(
                "class nfs destroy requires the reported temp locator",
            ));
        }
        let nfs = crate::spec::NfsVolumeSpec {
            mount_path: inner.nfs_mount_path.clone(),
            fsid: inner.nfs_fsid.clone(),
            image_type: "raw".to_string(),
            migratable: true,
        };
        let options = nfs.locator_options().map_err(Status::invalid_argument)?;
        let mut stord = crate::daemon_clients::StordClient::connect(&self.stord_socket)
            .await
            .map_err(|e| Status::unavailable(format!("stord unavailable: {}", e)))?;
        stord
            .destroy_volume_copy(
                &inner.volume_id,
                &operation_id,
                chv_stord_api::chv_stord_api::BackendLocator {
                    backend_class: "nfs".to_string(),
                    locator: inner.temp_locator,
                    options,
                },
                Some(&operation_id),
            )
            .await
            .map_err(Status::from)?;
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        Ok(Response::new(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id,
                status: "ok".to_string(),
                node_observed_generation: observed_generation,
                error_code: String::new(),
                human_summary: "volume copy temp destroyed".to_string(),
                receiver_url: String::new(),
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
        // Fabric tenant MTU is authoritative on the VXLAN datapath; validate
        // it before relaying so a malformed plan cannot reach nwd or leave
        // the cached fragments out of sync. Plan tenant_mtu == 0 means the
        // daemon default, so the value nwd resolves is propagated after the
        // apply instead of leaving cached fragments stale.
        let requested_normalized_mtu = match inner.fabric.as_ref().map(|plan| plan.tenant_mtu) {
            Some(mtu) if mtu > 0 => Some(
                chv_hypervisor_api::normalize_net_mtu(Some(mtu))
                    .map_err(|error| Status::invalid_argument(error.to_string()))?,
            ),
            _ => None,
        };

        let mut nwd = crate::daemon_clients::NwdClient::connect(&self.nwd_socket)
            .await
            .map_err(|e| Status::unavailable(format!("nwd unavailable: {}", e)))?;

        let applied_tenant_mtu = nwd
            .update_overlay(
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

        if inner.fabric.is_some() {
            if applied_tenant_mtu == 0 {
                return Err(Status::internal(
                    "update_overlay succeeded without reporting an effective tenant MTU",
                ));
            }
            let normalized_applied_mtu = chv_hypervisor_api::normalize_net_mtu(Some(
                applied_tenant_mtu,
            ))
            .map_err(|error| {
                Status::internal(format!(
                    "nwd reported invalid effective tenant MTU {applied_tenant_mtu}: {error}"
                ))
            })?;
            if let Some(requested_mtu) = requested_normalized_mtu {
                if requested_mtu != normalized_applied_mtu {
                    return Err(Status::internal(format!(
                        "nwd applied tenant MTU {applied_tenant_mtu}, which does not match the requested plan"
                    )));
                }
            }
            self.propagate_overlay_mtu_to_fragments(&inner.network_id, normalized_applied_mtu)
                .await;
        }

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

    /// P7-5: read-only Core VM state observation for the control plane's
    /// synchronous migration preflight. Bound to this agent's enrolled node
    /// identity; mutates no journal/VM/runtime/lease state and returns no
    /// definition JSON or secrets.
    async fn observe_vm_core_state(
        &self,
        req: Request<proto::ObserveVmCoreStateRequest>,
    ) -> Result<Response<proto::ObserveVmCoreStateResponse>, Status> {
        let inner = req.into_inner();
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        cellhv_core_types::OperationId::new(&meta.operation_id)
            .map_err(|e| Status::invalid_argument(format!("invalid operation_id: {e}")))?;
        let agent_node_id = self.cache.lock().await.node_id.clone();
        let response = |status: proto::ObserveVmCoreStateStatus,
                        resource_version: u64,
                        requested_power_state: String,
                        observed_power_state: String| {
            proto::ObserveVmCoreStateResponse {
                meta: Some(proto::ResultMeta {
                    operation_id: meta.operation_id.clone(),
                    status: "ok".to_string(),
                    node_observed_generation: String::new(),
                    error_code: String::new(),
                    human_summary: "core vm state observed".to_string(),
                    receiver_url: String::new(),
                }),
                node_id: agent_node_id.clone(),
                vm_id: inner.vm_id.clone(),
                status: status as i32,
                resource_version,
                requested_power_state,
                observed_power_state,
                observed_at_ms: chv_common::now_unix_ms().max(1),
                staging_migration_id: String::new(),
                staging_operation_id: String::new(),
                staging_role: proto::MigrationRole::Unspecified as i32,
                source_migration_id: String::new(),
                source_operation_id: String::new(),
                source_role: proto::MigrationRole::Unspecified as i32,
            }
        };
        // Authenticated-node binding is checked before payload parsing: a
        // misaddressed observation is an identity mismatch, never a side effect
        // or a request-shaped error that could obscure routing confusion.
        if inner.node_id != agent_node_id || meta.target_node_id != agent_node_id {
            return Ok(Response::new(response(
                proto::ObserveVmCoreStateStatus::IdentityMismatch,
                0,
                String::new(),
                String::new(),
            )));
        }
        let vm_id = cellhv_core_types::VmId::new(&inner.vm_id)
            .map_err(|e| Status::invalid_argument(format!("invalid vm_id: {e}")))?;
        let requested_staging_scope = match (
            cellhv_core_types::MigrationId::new(&inner.staging_migration_id),
            cellhv_core_types::OperationId::new(&inner.staging_operation_id),
            proto::MigrationRole::try_from(inner.staging_role).ok(),
        ) {
            (Ok(migration_id), Ok(operation_id), Some(proto::MigrationRole::Destination)) => {
                Some((migration_id, operation_id))
            }
            _ => None,
        };
        // Read-only capability routing: a node with no Core authority (legacy
        // bootstrap or not-yet-attached Core authority) answers the typed
        // OBSERVATION_UNSUPPORTED success, never gRPC UNAVAILABLE. A
        // contradictory legacy-mode-with-authority pairing still fails closed,
        // exactly like the migration control lane.
        let authority = match self.authority_mode {
            AgentAuthorityMode::Legacy => {
                if self.core_authority.is_some() {
                    return Err(migration_authority_mismatch("observe_vm_core_state"));
                }
                return Ok(Response::new(response(
                    proto::ObserveVmCoreStateStatus::ObservationUnsupported,
                    0,
                    String::new(),
                    String::new(),
                )));
            }
            AgentAuthorityMode::CoreManaged | AgentAuthorityMode::CoreNative => {
                match self.core_authority.as_ref() {
                    Some(authority) => authority.clone(),
                    None => {
                        return Ok(Response::new(response(
                            proto::ObserveVmCoreStateStatus::ObservationUnsupported,
                            0,
                            String::new(),
                            String::new(),
                        )));
                    }
                }
            }
        };
        let observed = match requested_staging_scope.as_ref() {
            Some((migration_id, operation_id)) => authority
                .observe_vm_core_state_for_migration(
                    vm_id.clone(),
                    migration_id.clone(),
                    operation_id.clone(),
                    cellhv_core_types::MigrationRole::Destination,
                )
                .await
                .map_err(|error| {
                    Status::unavailable(format!("core vm observation read failed: {error}"))
                })?,
            None => authority
                .observe_vm_core_state(vm_id.clone())
                .await
                .map_err(|error| {
                    Status::unavailable(format!("core vm observation read failed: {error}"))
                })?,
        };
        if observed.vm_id != vm_id {
            return Ok(Response::new(response(
                proto::ObserveVmCoreStateStatus::IdentityMismatch,
                0,
                String::new(),
                String::new(),
            )));
        }
        let exact_requested_provenance =
            requested_staging_scope
                .as_ref()
                .and_then(|(migration_id, operation_id)| {
                    observed.staging_provenance.as_ref().filter(|provenance| {
                        provenance.role == cellhv_core_types::MigrationRole::Destination
                            && provenance.migration_id == *migration_id
                            && provenance.operation_id == *operation_id
                    })
                });
        let reclaimable_provenance =
            requested_staging_scope
                .as_ref()
                .and_then(|(requested_migration_id, _)| {
                    observed.staging_provenance.as_ref().filter(|provenance| {
                        provenance.role == cellhv_core_types::MigrationRole::Destination
                            && provenance.migration_id != *requested_migration_id
                    })
                });
        let completed_source_provenance = observed
            .source_provenance
            .as_ref()
            .filter(|provenance| provenance.role == cellhv_core_types::MigrationRole::Source);
        let status = match observed.status {
            cellhv_core_operations::VmCoreStateStatus::Found => {
                proto::ObserveVmCoreStateStatus::Found
            }
            cellhv_core_operations::VmCoreStateStatus::Absent => {
                proto::ObserveVmCoreStateStatus::Absent
            }
            cellhv_core_operations::VmCoreStateStatus::CleanStagingTombstone => {
                if exact_requested_provenance.is_some() {
                    proto::ObserveVmCoreStateStatus::CleanStagingTombstone
                } else {
                    // Missing or mismatched provenance never certifies a
                    // clean staging tombstone; expose it as an ordinary
                    // existing row so callers fail closed without changing
                    // normal FOUND/ABSENT behavior.
                    proto::ObserveVmCoreStateStatus::Found
                }
            }
            cellhv_core_operations::VmCoreStateStatus::ReclaimableCleanStagingTombstone => {
                if reclaimable_provenance.is_some() {
                    proto::ObserveVmCoreStateStatus::ReclaimableCleanStagingTombstone
                } else {
                    proto::ObserveVmCoreStateStatus::Found
                }
            }
            cellhv_core_operations::VmCoreStateStatus::CompletedSource => {
                if completed_source_provenance.is_some() {
                    proto::ObserveVmCoreStateStatus::CompletedSource
                } else {
                    proto::ObserveVmCoreStateStatus::Found
                }
            }
        };
        let resource_version = observed.resource_version.map(|v| v.get()).unwrap_or(0);
        match status {
            proto::ObserveVmCoreStateStatus::Found
            | proto::ObserveVmCoreStateStatus::CleanStagingTombstone
            | proto::ObserveVmCoreStateStatus::ReclaimableCleanStagingTombstone
            | proto::ObserveVmCoreStateStatus::CompletedSource
                if resource_version == 0 =>
            {
                return Err(Status::unavailable(
                    "core vm observation returned an existing VM without a positive resource version",
                ));
            }
            proto::ObserveVmCoreStateStatus::Absent if resource_version != 0 => {
                return Err(Status::unavailable(
                    "core vm observation returned an absent VM with a resource version",
                ));
            }
            _ => {}
        }
        let requested_power_state = match observed.requested_power_state {
            Some(cellhv_core_types::RequestedPowerState::Running) => "running",
            Some(cellhv_core_types::RequestedPowerState::Stopped) => "stopped",
            Some(cellhv_core_types::RequestedPowerState::Paused) => "paused",
            None => "",
        }
        .to_string();
        let observed_power_state = match observed.observed_power_state {
            Some(cellhv_core_types::ObservedPowerState::Unknown) => "unknown",
            Some(cellhv_core_types::ObservedPowerState::Created) => "created",
            Some(cellhv_core_types::ObservedPowerState::Running) => "running",
            Some(cellhv_core_types::ObservedPowerState::Stopped) => "stopped",
            Some(cellhv_core_types::ObservedPowerState::Paused) => "paused",
            Some(cellhv_core_types::ObservedPowerState::Failed) => "failed",
            None => "",
        }
        .to_string();
        let mut response = response(
            status,
            resource_version,
            requested_power_state,
            observed_power_state,
        );
        match status {
            proto::ObserveVmCoreStateStatus::CleanStagingTombstone => {
                if let Some(provenance) = exact_requested_provenance {
                    response.staging_migration_id = provenance.migration_id.as_str().to_owned();
                    response.staging_operation_id = provenance.operation_id.as_str().to_owned();
                    response.staging_role = proto::MigrationRole::Destination as i32;
                }
            }
            proto::ObserveVmCoreStateStatus::ReclaimableCleanStagingTombstone => {
                if let Some(provenance) = reclaimable_provenance {
                    response.staging_migration_id = provenance.migration_id.as_str().to_owned();
                    response.staging_operation_id = provenance.operation_id.as_str().to_owned();
                    response.staging_role = proto::MigrationRole::Destination as i32;
                }
            }
            proto::ObserveVmCoreStateStatus::CompletedSource => {
                if let Some(provenance) = completed_source_provenance {
                    response.source_migration_id = provenance.migration_id.as_str().to_owned();
                    response.source_operation_id = provenance.operation_id.as_str().to_owned();
                    response.source_role = proto::MigrationRole::Source as i32;
                }
            }
            _ => {}
        }
        Ok(Response::new(response))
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
        let mut migration_derived: Option<cellhv_core_types::OperationId> = None;
        let mut migration_observation_request: Option<(
            cellhv_core_types::MigrationId,
            cellhv_core_types::MigrationRole,
        )> = None;
        let migration_role_for_status =
            |raw: i32,
             expected: Option<cellhv_core_types::MigrationRole>,
             field: &str|
             -> Result<cellhv_core_types::MigrationRole, Status> {
                let role = match proto::MigrationRole::try_from(raw) {
                    Ok(proto::MigrationRole::Source) => cellhv_core_types::MigrationRole::Source,
                    Ok(proto::MigrationRole::Destination) => {
                        cellhv_core_types::MigrationRole::Destination
                    }
                    Ok(proto::MigrationRole::Unspecified) => {
                        return Err(Status::invalid_argument(format!(
                            "{field} is required for migration status observation"
                        )));
                    }
                    Err(_) => {
                        return Err(Status::invalid_argument(format!(
                            "unknown migration role {raw}"
                        )));
                    }
                };
                if let Some(expected_role) = expected {
                    if role != expected_role {
                        return Err(Status::invalid_argument(format!(
                            "{field} must be {} for this operation kind",
                            expected_role.as_str()
                        )));
                    }
                }
                Ok(role)
            };
        let parse_status_migration_id = || -> Result<cellhv_core_types::MigrationId, Status> {
            if !chv_common::is_safe_id(&inner.migration_id) {
                return Err(Status::invalid_argument(
                    "migration_id must be a safe ASCII identifier",
                ));
            }
            cellhv_core_types::MigrationId::new(inner.migration_id.clone()).map_err(Status::from)
        };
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
            proto::CoreOperationKind::CreateVolume => {
                let volume_id = cellhv_core_types::VolumeId::new(&inner.subject_id)
                    .map_err(|e| Status::invalid_argument(e.to_string()))?;
                (
                    cellhv_core_types::OperationKind::CreateVolume,
                    cellhv_core_types::OperationSubject::Volume(volume_id),
                )
            }
            proto::CoreOperationKind::ResizeVolume => {
                let volume_id = cellhv_core_types::VolumeId::new(&inner.subject_id)
                    .map_err(|e| Status::invalid_argument(e.to_string()))?;
                (
                    cellhv_core_types::OperationKind::ResizeVolume,
                    cellhv_core_types::OperationSubject::Volume(volume_id),
                )
            }
            proto::CoreOperationKind::RestoreVolume => {
                let volume_id = cellhv_core_types::VolumeId::new(&inner.subject_id)
                    .map_err(|e| Status::invalid_argument(e.to_string()))?;
                (
                    cellhv_core_types::OperationKind::RestoreVolume,
                    cellhv_core_types::OperationSubject::Volume(volume_id),
                )
            }
            proto::CoreOperationKind::RestoreSnapshot => {
                let vm_id = cellhv_core_types::VmId::new(&inner.subject_id)
                    .map_err(|e| Status::invalid_argument(e.to_string()))?;
                (
                    cellhv_core_types::OperationKind::RestoreSnapshot,
                    cellhv_core_types::OperationSubject::Vm(vm_id),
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
            proto::CoreOperationKind::InjectNmiVm => {
                let vm_id = cellhv_core_types::VmId::new(&inner.subject_id)
                    .map_err(|e| Status::invalid_argument(e.to_string()))?;
                (
                    cellhv_core_types::OperationKind::InjectNmiVm,
                    cellhv_core_types::OperationSubject::Vm(vm_id),
                )
            }
            proto::CoreOperationKind::StartVm => {
                let vm_id = cellhv_core_types::VmId::new(&inner.subject_id)
                    .map_err(|e| Status::invalid_argument(e.to_string()))?;
                (
                    cellhv_core_types::OperationKind::StartVm,
                    cellhv_core_types::OperationSubject::Vm(vm_id),
                )
            }
            proto::CoreOperationKind::AttachIsoMedia => {
                let vm_id = cellhv_core_types::VmId::new(&inner.subject_id)
                    .map_err(|e| Status::invalid_argument(e.to_string()))?;
                (
                    cellhv_core_types::OperationKind::AttachIsoMedia,
                    cellhv_core_types::OperationSubject::Vm(vm_id),
                )
            }
            proto::CoreOperationKind::DetachIsoMedia => {
                let vm_id = cellhv_core_types::VmId::new(&inner.subject_id)
                    .map_err(|e| Status::invalid_argument(e.to_string()))?;
                (
                    cellhv_core_types::OperationKind::DetachIsoMedia,
                    cellhv_core_types::OperationSubject::Vm(vm_id),
                )
            }
            proto::CoreOperationKind::UpdateBootOrder => {
                let vm_id = cellhv_core_types::VmId::new(&inner.subject_id)
                    .map_err(|e| Status::invalid_argument(e.to_string()))?;
                (
                    cellhv_core_types::OperationKind::UpdateBootOrder,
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
            // Migration role operation ids are bound deterministically to
            // `(migration_id, role)` rather than to the legacy VM-subject
            // identity this request carries. The caller must name the
            // migration explicitly; absent fields never derive a legacy id.
            proto::CoreOperationKind::MigrateVmSource => {
                let migration_id = parse_status_migration_id()?;
                let role = migration_role_for_status(
                    inner.role,
                    Some(cellhv_core_types::MigrationRole::Source),
                    "role",
                )?;
                let vm_id = cellhv_core_types::VmId::new(&inner.subject_id)
                    .map_err(|e| Status::invalid_argument(e.to_string()))?;
                migration_derived = Some(cellhv_core_types::migration_operation_id(
                    &migration_id,
                    role,
                )?);
                migration_observation_request = Some((migration_id.clone(), role));
                (
                    cellhv_core_types::OperationKind::MigrateVm,
                    cellhv_core_types::OperationSubject::Vm(vm_id),
                )
            }
            proto::CoreOperationKind::MigrateVmDestination => {
                let migration_id = parse_status_migration_id()?;
                let role = migration_role_for_status(
                    inner.role,
                    Some(cellhv_core_types::MigrationRole::Destination),
                    "role",
                )?;
                let vm_id = cellhv_core_types::VmId::new(&inner.subject_id)
                    .map_err(|e| Status::invalid_argument(e.to_string()))?;
                migration_derived = Some(cellhv_core_types::migration_operation_id(
                    &migration_id,
                    role,
                )?);
                migration_observation_request = Some((migration_id.clone(), role));
                (
                    cellhv_core_types::OperationKind::MigrateVm,
                    cellhv_core_types::OperationSubject::Vm(vm_id),
                )
            }
            proto::CoreOperationKind::CancelMigration => {
                let migration_id = parse_status_migration_id()?;
                let target_role = migration_role_for_status(inner.role, None, "role")?;
                let vm_id = cellhv_core_types::VmId::new(&inner.subject_id)
                    .map_err(|e| Status::invalid_argument(e.to_string()))?;
                migration_derived = Some(cellhv_core_types::migration_cancel_operation_id(
                    &migration_id,
                    target_role,
                )?);
                migration_observation_request = Some((migration_id.clone(), target_role));
                (
                    cellhv_core_types::OperationKind::CancelMigration,
                    cellhv_core_types::OperationSubject::Vm(vm_id),
                )
            }
            proto::CoreOperationKind::Unspecified => {
                return Err(Status::invalid_argument(
                    "kind is required (SNAPSHOT_VOLUME, CLONE_VOLUME, CREATE_VOLUME, \
                 DELETE_VOLUME, DELETE_VOLUME_SNAPSHOT, RESIZE_VOLUME, RESTORE_VOLUME, \
                 RESTORE_SNAPSHOT, SNAPSHOT_VM, INJECT_NMI_VM, START_VM, UPDATE_VM, \
                 MIGRATE_VM_SOURCE, MIGRATE_VM_DESTINATION, or CANCEL_MIGRATION)",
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
        let derived = match migration_derived {
            Some(derived) => derived,
            None => match &subject {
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
            .map_err(|e| Status::invalid_argument(e.to_string()))?,
        };

        let (node_id, observed_generation) = {
            let cache = self.cache.lock().await;
            (cache.node_id.clone(), cache.observed_generation.clone())
        };
        let response = |state: proto::CoreOperationState,
                        error_code: String,
                        error_message: String,
                        recovery_assessment: String,
                        migration: Option<proto::MigrationObservation>| {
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
                migration,
            }
        };
        let migration_unavailable = |state: proto::MigrationObservationState| {
            migration_observation_request
                .as_ref()
                .map(|(migration_id, role)| proto::MigrationObservation {
                    state: state as i32,
                    migration_id: migration_id.as_str().to_string(),
                    role: migration_role_proto(*role) as i32,
                    ..Default::default()
                })
        };

        // Inverse of the legacy-effectors fail-closed rule: a Core journal
        // observation only exists where a Core journal exists.
        let Some(authority) = self.core_authority.as_ref() else {
            return Ok(Response::new(response(
                proto::CoreOperationState::ObservationUnsupported,
                String::new(),
                String::new(),
                String::new(),
                migration_unavailable(proto::MigrationObservationState::LegacyUnsupported),
            )));
        };

        // P7-5: durable migration observation is strictly read-only and
        // identity-bound to (kind, subject_id, generation, migration_id, role).
        // It is computed from the same durable record and inspection view the
        // runtime uses, never from transport status.
        let migration_observation: Option<proto::MigrationObservation> =
            match migration_observation_request.as_ref() {
                None => None,
                Some((migration_id, role)) => {
                    match authority
                        .inspect_migration(migration_id.clone(), *role)
                        .await
                    {
                        Err(error) => {
                            return Err(Status::unavailable(format!(
                                "core migration observation read failed: {error}"
                            )));
                        }
                        Ok(None) => {
                            migration_unavailable(proto::MigrationObservationState::NotFound)
                        }
                        Ok(Some(inspection)) => {
                            let record = &inspection.status.record;
                            let subject_matches = inner.subject_id == record.vm_id.as_str();
                            let role_identity_matches = match kind {
                                proto::CoreOperationKind::CancelMigration => {
                                    record.role == *role
                                        && record.migration_id == *migration_id
                                        && cellhv_core_types::migration_operation_id(
                                            migration_id,
                                            *role,
                                        )
                                        .is_ok_and(|expected| record.operation_id == expected)
                                }
                                _ => {
                                    record.role == *role
                                        && record.migration_id == *migration_id
                                        && record.operation_id == derived
                                }
                            };
                            if !subject_matches || !role_identity_matches {
                                migration_unavailable(
                                    proto::MigrationObservationState::IdentityMismatch,
                                )
                            } else {
                                Some(migration_observation_from_inspection(
                                    migration_id,
                                    *role,
                                    &inspection,
                                ))
                            }
                        }
                    }
                }
            };

        // A mismatch inside the durable migration view is fail-closed: strip
        // every marker field so markers from one record can never be reported
        // under another request identity.
        let migration_identity_mismatch = migration_observation.as_ref().is_some_and(|migration| {
            migration.state == proto::MigrationObservationState::IdentityMismatch as i32
        });
        let migration_observation = if migration_identity_mismatch {
            migration_unavailable(proto::MigrationObservationState::IdentityMismatch)
        } else {
            migration_observation
        };

        let entry = match authority.operation(derived.clone()).await {
            Ok(entry) => entry,
            Err(cellhv_core_operations::AuthorityActorError::Service(err))
                if err.class() == cellhv_core_operations::ErrorClass::NotFound =>
            {
                // Without the journal row the generation/external-id binding
                // cannot be verified; fail closed instead of reporting durable
                // markers as available under an unbound identity.
                let migration = if migration_identity_mismatch {
                    migration_unavailable(proto::MigrationObservationState::IdentityMismatch)
                } else {
                    match migration_observation {
                        Some(migration)
                            if migration.state
                                == proto::MigrationObservationState::Available as i32 =>
                        {
                            migration_unavailable(
                                proto::MigrationObservationState::IdentityMismatch,
                            )
                        }
                        other => other,
                    }
                };
                return Ok(Response::new(response(
                    proto::CoreOperationState::NotFound,
                    String::new(),
                    String::new(),
                    String::new(),
                    migration,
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
                migration_unavailable(proto::MigrationObservationState::IdentityMismatch),
            )));
        }
        if migration_identity_mismatch {
            return Ok(Response::new(response(
                proto::CoreOperationState::IdentityMismatch,
                String::new(),
                String::new(),
                String::new(),
                migration_unavailable(proto::MigrationObservationState::IdentityMismatch),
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
            migration_observation,
        )))
    }
}

/// #1208: bounded idle wait for the next streamed image upload message at the
/// agent relay. stord independently enforces the same idle/protocol bounds.
const IMAGE_UPLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const IMAGE_UPLOAD_MAX_CHUNK_BYTES: usize = 8 * 1024 * 1024;
const IMAGE_UPLOAD_MAX_BYTES: u64 = 100 * 1024 * 1024 * 1024;

fn image_error_code_for_meta(error: &ChvError) -> String {
    match error {
        ChvError::Precondition { code, .. } if !code.is_empty() => code.clone(),
        ChvError::Unimplemented { .. } => "FEATURE_UNAVAILABLE".to_string(),
        other => other.error_code().to_string(),
    }
}

/// #1208: image upload/delete handlers are direct relays (not Core journals),
/// so every deterministic refusal is returned in-band with its contract code
/// preserved, while transport/internal failures remain gRPC statuses.
fn image_result_meta(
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
    Some(proto::ResultMeta {
        operation_id: operation_id.to_string(),
        status: chv_common::ACK_STATUS_FAILED.to_string(),
        node_observed_generation: observed_generation,
        error_code: image_error_code_for_meta(error),
        human_summary: error.to_string(),
        receiver_url: String::new(),
    })
}

fn image_ok_meta(
    operation_id: &str,
    observed_generation: String,
    summary: &str,
) -> proto::ResultMeta {
    proto::ResultMeta {
        operation_id: operation_id.to_string(),
        status: chv_common::ACK_STATUS_OK.to_string(),
        node_observed_generation: observed_generation,
        error_code: String::new(),
        human_summary: summary.to_string(),
        receiver_url: String::new(),
    }
}

fn image_error_status(error: &ChvError, method: &str) -> Status {
    match error {
        ChvError::BackendUnavailable { .. } | ChvError::Internal { .. } => {
            Status::unavailable(format!("{method} failed: {error}"))
        }
        other => Status::failed_precondition(format!("{method} failed: {other}")),
    }
}

#[tonic::async_trait]
impl proto::image_service_server::ImageService for AgentServer {
    async fn import_image(
        &self,
        request: Request<tonic::Streaming<proto::ImageUploadRequest>>,
    ) -> Result<Response<proto::ImageUploadResponse>, Status> {
        let mut upstream = request.into_inner();
        let first = tokio::time::timeout(IMAGE_UPLOAD_IDLE_TIMEOUT, upstream.message())
            .await
            .map_err(|_| Status::deadline_exceeded("image upload idle timeout waiting for start"))?
            .map_err(|status| {
                Status::invalid_argument(format!("image upload stream error: {status}"))
            })?
            .ok_or_else(|| Status::invalid_argument("image upload stream ended before start"))?;
        let start = match first.payload {
            Some(proto::image_upload_request::Payload::Start(start)) => start,
            _ => {
                return Err(Status::invalid_argument(
                    "first image upload message must be start",
                ))
            }
        };
        let meta = start
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing image upload meta"))?;
        if start.node_id.is_empty() || meta.target_node_id != start.node_id {
            return Err(Status::invalid_argument(
                "image upload node_id and meta.target_node_id must match",
            ));
        }
        self.ensure_request_targets_this_node(&start.node_id, "import_image")
            .await?;
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        let fail_early = |error: ChvError| -> Result<Response<proto::ImageUploadResponse>, Status> {
            match image_result_meta(&meta.operation_id, observed_generation.clone(), &error) {
                Some(result) => Ok(Response::new(proto::ImageUploadResponse {
                    result: Some(result),
                    image_id: start.image_id.clone(),
                    format: start.format.clone(),
                    size_bytes: 0,
                    sha256: String::new(),
                    absolute_path: String::new(),
                    replayed: false,
                })),
                None => Err(image_error_status(&error, "import_image")),
            }
        };
        if self.stord_backend.backend_class != "local" {
            return fail_early(ChvError::Precondition {
                code: "IMAGE_LOCAL_BACKEND_REQUIRED".to_string(),
                reason: format!(
                    "streamed image upload requires the local stord backend; node backend is '{}'",
                    self.stord_backend.backend_class
                ),
            });
        }
        if start.format != "qcow2" {
            return fail_early(ChvError::InvalidArgument {
                field: "format".to_string(),
                reason: "only format 'qcow2' is supported for streamed image upload".to_string(),
            });
        }
        if start.expected_size_bytes == 0 || start.expected_size_bytes > IMAGE_UPLOAD_MAX_BYTES {
            return fail_early(ChvError::InvalidArgument {
                field: "expected_size_bytes".to_string(),
                reason: format!(
                    "expected_size_bytes must be between 1 and {IMAGE_UPLOAD_MAX_BYTES} bytes"
                ),
            });
        }
        if start.image_id.is_empty()
            || !chv_common::is_safe_id(&start.image_id)
            || start.image_id.contains('/')
            || start.image_id.contains('\\')
            || start.image_id.contains("..")
        {
            return fail_early(ChvError::InvalidArgument {
                field: "image_id".to_string(),
                reason: "image_id must be a single safe path component".to_string(),
            });
        }
        let mut stord = match crate::daemon_clients::StordClient::connect(&self.stord_socket).await
        {
            Ok(client) => client,
            Err(error) => {
                return fail_early(ChvError::BackendUnavailable {
                    backend: "stord".to_string(),
                    reason: format!("stord unavailable: {error}"),
                })
            }
        };
        let (tx, rx) =
            tokio::sync::mpsc::channel::<chv_stord_api::chv_stord_api::ImportImageRequest>(4);
        let relay_error: Arc<std::sync::Mutex<Option<ChvError>>> =
            Arc::new(std::sync::Mutex::new(None));
        let relay_error_task = relay_error.clone();
        let operation_id = meta.operation_id.clone();
        let request_unix_ms = meta.request_unix_ms;
        let start_for_stord = chv_stord_api::chv_stord_api::ImportImageStart {
            meta: Some(chv_stord_api::chv_stord_api::Meta {
                operation_id: operation_id.clone(),
                request_unix_ms,
            }),
            image_id: start.image_id.clone(),
            format: start.format.clone(),
            expected_size_bytes: start.expected_size_bytes,
            expected_sha256: start.expected_sha256.clone(),
        };
        let relay = tokio::spawn(async move {
            use chv_stord_api::chv_stord_api as stord_proto;
            if tx
                .send(stord_proto::ImportImageRequest {
                    payload: Some(stord_proto::import_image_request::Payload::Start(
                        start_for_stord,
                    )),
                })
                .await
                .is_err()
            {
                return;
            }
            let mut saw_finish = false;
            let sentinel_finish = || stord_proto::ImportImageRequest {
                payload: Some(stord_proto::import_image_request::Payload::Finish(
                    stord_proto::ImportImageFinish {
                        total_size_bytes: 0,
                    },
                )),
            };
            loop {
                let next =
                    tokio::time::timeout(IMAGE_UPLOAD_IDLE_TIMEOUT, upstream.message()).await;
                let message = match next {
                    Ok(Ok(Some(message))) => message,
                    Ok(Ok(None)) => {
                        // Clean end-of-stream after Finish, or client
                        // cancellation/disconnect before Finish (closing the
                        // stord stream makes stord clean its hidden temp).
                        return;
                    }
                    Ok(Err(status)) => {
                        *relay_error_task.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(ChvError::Precondition {
                                code: "UPLOAD_CANCELLED".to_string(),
                                reason: format!("image upload stream error: {status}"),
                            });
                        if saw_finish {
                            // Force stord to reject rather than publish a
                            // stream that ended abnormally after Finish.
                            let _ = tx.send(sentinel_finish()).await;
                        }
                        return;
                    }
                    Err(_) => {
                        *relay_error_task.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(ChvError::Precondition {
                                code: "UPLOAD_CANCELLED".to_string(),
                                reason: "image upload idle timeout".to_string(),
                            });
                        if saw_finish {
                            let _ = tx.send(sentinel_finish()).await;
                        }
                        return;
                    }
                };
                let after_finish = saw_finish;
                let converted = match message.payload {
                    Some(proto::image_upload_request::Payload::Start(start)) => {
                        if !after_finish {
                            *relay_error_task.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(ChvError::InvalidArgument {
                                    field: "image_upload".to_string(),
                                    reason: "duplicate start message".to_string(),
                                });
                            return;
                        }
                        *relay_error_task.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(ChvError::InvalidArgument {
                                field: "image_upload".to_string(),
                                reason: "trailing start message after finish".to_string(),
                            });
                        Some(stord_proto::import_image_request::Payload::Start(
                            stord_proto::ImportImageStart {
                                meta: start.meta.as_ref().map(|meta| stord_proto::Meta {
                                    operation_id: meta.operation_id.clone(),
                                    request_unix_ms: meta.request_unix_ms,
                                }),
                                image_id: start.image_id,
                                format: start.format,
                                expected_size_bytes: start.expected_size_bytes,
                                expected_sha256: start.expected_sha256,
                            },
                        ))
                    }
                    Some(proto::image_upload_request::Payload::Chunk(chunk)) => {
                        if after_finish {
                            *relay_error_task.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(ChvError::InvalidArgument {
                                    field: "image_upload".to_string(),
                                    reason: "trailing chunk message after finish".to_string(),
                                });
                            if chunk.len() > IMAGE_UPLOAD_MAX_CHUNK_BYTES {
                                if tx.send(sentinel_finish()).await.is_err() {
                                    return;
                                }
                                continue;
                            }
                            Some(stord_proto::import_image_request::Payload::Chunk(chunk))
                        } else if chunk.len() > IMAGE_UPLOAD_MAX_CHUNK_BYTES {
                            *relay_error_task.lock().unwrap_or_else(|e| e.into_inner()) = Some(
                                ChvError::InvalidArgument {
                                    field: "chunk".to_string(),
                                    reason: format!(
                                        "chunk exceeds bounded max of {IMAGE_UPLOAD_MAX_CHUNK_BYTES} bytes"
                                    ),
                                },
                            );
                            return;
                        } else if chunk.is_empty() {
                            continue;
                        } else {
                            Some(stord_proto::import_image_request::Payload::Chunk(chunk))
                        }
                    }
                    Some(proto::image_upload_request::Payload::Finish(finish)) => {
                        if after_finish {
                            *relay_error_task.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(ChvError::InvalidArgument {
                                    field: "image_upload".to_string(),
                                    reason: "duplicate finish message".to_string(),
                                });
                        } else {
                            saw_finish = true;
                        }
                        Some(stord_proto::import_image_request::Payload::Finish(
                            stord_proto::ImportImageFinish {
                                total_size_bytes: finish.total_size_bytes,
                            },
                        ))
                    }
                    None => {
                        *relay_error_task.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(ChvError::InvalidArgument {
                                field: "image_upload".to_string(),
                                reason: if after_finish {
                                    "trailing message without payload after finish".to_string()
                                } else {
                                    "image upload message has no payload".to_string()
                                },
                            });
                        if after_finish {
                            let _ = tx.send(sentinel_finish()).await;
                        }
                        return;
                    }
                };
                let payload = match converted {
                    Some(payload) => payload,
                    None => continue,
                };
                if tx
                    .send(stord_proto::ImportImageRequest {
                        payload: Some(payload),
                    })
                    .await
                    .is_err()
                {
                    return;
                }
                // Keep draining to end-of-stream after Finish so trailing
                // messages are forwarded/rejected rather than silently ignored.
            }
        });
        let result = stord
            .import_image(ReceiverStream::new(rx), &operation_id)
            .await;
        relay.abort();
        let relay_err = relay_error.lock().unwrap_or_else(|e| e.into_inner()).take();
        match result {
            Ok(imported) => {
                if let Some(specific) = relay_err {
                    // Defensive: a permissive/mock stord could accept the
                    // stream after Finish; never report success when the
                    // relay observed trailing/abnormal stream evidence.
                    return fail_early(specific);
                }
                Ok(Response::new(proto::ImageUploadResponse {
                    result: Some(image_ok_meta(
                        &operation_id,
                        observed_generation,
                        "image uploaded",
                    )),
                    image_id: imported.image_id,
                    format: imported.format,
                    size_bytes: imported.size_bytes,
                    sha256: imported.sha256,
                    absolute_path: imported.absolute_path,
                    replayed: imported.replayed,
                }))
            }
            Err(error) => {
                let error = match relay_err {
                    Some(specific)
                        if matches!(
                            &error,
                            ChvError::Precondition { code, .. } if code == "UPLOAD_CANCELLED"
                        ) || matches!(&error, ChvError::InvalidArgument { .. }) =>
                    {
                        specific
                    }
                    _ => error,
                };
                fail_early(error)
            }
        }
    }

    async fn delete_image(
        &self,
        request: Request<proto::ImageDeleteRequest>,
    ) -> Result<Response<proto::ImageDeleteResponse>, Status> {
        let inner = request.into_inner();
        self.ensure_request_targets_this_node(&inner.node_id, "delete_image")
            .await?;
        let meta = inner
            .meta
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("missing meta"))?;
        if inner.node_id.is_empty() || meta.target_node_id != inner.node_id {
            return Err(Status::invalid_argument(
                "meta.target_node_id must match request node_id",
            ));
        }
        let observed_generation = self.cache.lock().await.observed_generation.clone();
        let fail = |error: ChvError| -> Result<Response<proto::ImageDeleteResponse>, Status> {
            match image_result_meta(&meta.operation_id, observed_generation.clone(), &error) {
                Some(result) => Ok(Response::new(proto::ImageDeleteResponse {
                    result: Some(result),
                    image_id: inner.image_id.clone(),
                    existed: false,
                    deleted: false,
                    replayed: false,
                    absolute_path: String::new(),
                })),
                None => Err(image_error_status(&error, "delete_image")),
            }
        };
        if self.stord_backend.backend_class != "local" {
            return fail(ChvError::Precondition {
                code: "IMAGE_LOCAL_BACKEND_REQUIRED".to_string(),
                reason: format!(
                    "image artifact delete requires the local stord backend; node backend is '{}'",
                    self.stord_backend.backend_class
                ),
            });
        }
        let mut stord = match crate::daemon_clients::StordClient::connect(&self.stord_socket).await
        {
            Ok(client) => client,
            Err(error) => {
                return fail(ChvError::BackendUnavailable {
                    backend: "stord".to_string(),
                    reason: format!("stord unavailable: {error}"),
                })
            }
        };
        let req = chv_stord_api::chv_stord_api::DeleteImageRequest {
            meta: Some(chv_stord_api::chv_stord_api::Meta {
                operation_id: meta.operation_id.clone(),
                request_unix_ms: meta.request_unix_ms,
            }),
            image_id: inner.image_id.clone(),
        };
        match stord.delete_image(req, &meta.operation_id).await {
            Ok(deleted) => Ok(Response::new(proto::ImageDeleteResponse {
                result: Some(image_ok_meta(
                    &meta.operation_id,
                    observed_generation,
                    "image deleted",
                )),
                image_id: deleted.image_id,
                existed: deleted.existed,
                deleted: deleted.deleted,
                replayed: deleted.replayed,
                absolute_path: deleted.absolute_path,
            })),
            Err(error) => fail(error),
        }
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
        self.ensure_request_targets_this_node(&req.get_ref().node_id, "cancel_migration")
            .await?;

        let inner = req.into_inner();
        if !matches!(self.authority_mode, AgentAuthorityMode::Legacy) {
            // Core-managed/Core-native routing: a structurally degenerate request
            // must reach request validation (InvalidArgument) before the
            // capability/authority gate; a qualified request commits to the
            // Core lane and never touches the legacy task registry.
            if inner.meta.is_none() {
                return Err(Status::invalid_argument("missing meta"));
            }
            let Some(authority) = self.migration_route_authority("cancel_migration")? else {
                return Err(migration_feature_unavailable("cancel_migration"));
            };
            return self.cancel_migration_core(&authority, &inner).await;
        }
        if self.core_authority.is_some() {
            return Err(migration_authority_mismatch("cancel_migration"));
        }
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
#[path = "agent_server_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "agent_server_e08_tests.rs"]
mod e08_volume_copy_tests;
