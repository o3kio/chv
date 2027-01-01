use chv_errors::{ChvError, ErrorCode};
use chv_nwd_api::chv_nwd_api::{
    network_service_client::NetworkServiceClient, AttachVmNicRequest, DeleteNetworkTopologyRequest,
    DetachVmNicRequest, DhcpScope, DnsScope, EnsureDhcpScopeRequest, EnsureDnsScopeRequest,
    EnsureNetworkTopologyRequest, ExposeServiceRequest, ListNamespaceStateRequest,
    NetworkHealthRequest, SendGratuitousArpRequest, SetFirewallPolicyRequest, SetNatPolicyRequest,
    UpdateOverlayRequest, WithdrawServiceExposureRequest,
};
use chv_stord_api::chv_stord_api::{
    storage_service_client::StorageServiceClient, AttachVolumeToVmRequest, BackendLocator,
    CancelVolumeCopyRequest, CloseVolumeRequest, CommitVolumeCopyRequest, CommitVolumeCopyResponse,
    CopyVolumeRequest, CopyVolumeResponse, CreateVolumeRequest, DeleteImageRequest,
    DeleteImageResponse, DeleteSnapshotRequest, DestroyVolumeCopyRequest, DestroyVolumeRequest,
    DetachVolumeFromVmRequest, DevicePolicy, GetDiskMigrationStatusRequest,
    GetVolumeCopyStatusRequest, ImportImageRequest, ImportImageResponse, ListVolumeSessionsRequest,
    OpenVolumeRequest, PrepareCloneRequest, PrepareSnapshotRequest, ReleaseVolumeLeaseRequest,
    ResizeVolumeRequest, RestoreSnapshotRequest, ResumeDiskMigrationRequest,
    SetDevicePolicyRequest, StatSnapshotRequest, StatVolumeRequest, TriggerDiskMigrationRequest,
    VolumeCopyStatus, VolumeHealthRequest, VolumeLeaseGrant,
};
use std::path::Path;
use std::time::Duration;
use tokio::net::UnixStream;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;
use tracing::Instrument;

/// Per-request deadline for stord administrative RPCs. Copy-class RPCs use a
/// channel without this deadline (#955).
const STORD_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const STORD_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// #990: read-only artifact facts returned by stord's `StatVolume`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ArtifactStat {
    pub exists: bool,
    pub part_in_flight: bool,
    pub size_bytes: u64,
}

/// stord returns RPC-OK with an in-band non-OK `Result` on backend failures.
/// Callers must check it instead of treating transport success as an operation
/// success (#711 review).
fn check_stord_result(
    result: Option<&chv_stord_api::chv_stord_api::Result>,
    operation: &str,
) -> Result<(), ChvError> {
    if let Some(res) = result {
        if !res.status.eq_ignore_ascii_case("ok")
            && !res.status.eq_ignore_ascii_case("0")
            && !res.status.is_empty()
        {
            return Err(ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: format!(
                    "stord {operation} failed (code {}): {}",
                    res.error_code, res.human_summary
                ),
            });
        }
    }
    Ok(())
}

/// Map an in-band stord `Result` for a snapshot/clone prepare or a volume
/// snapshot restore/delete call to the matching typed error. The executor
/// journals only a public-safe code, but the runtime's
/// `Unsupported`/`Conflict` mapping depends on the typed variant, so
/// preserving the contract code here keeps an unsupported backend a
/// fail-closed refusal (never a silent success).
///
/// # Retryable allowlist (#981, the #969 `RETRYABLE_CREATE_FAILURE_CODES`
/// shape)
///
/// stord reports failures RPC-OK with an in-band `error_code`. The retryable
/// set is exactly `BACKEND_UNAVAILABLE` and `IO_ERROR`: both map to
/// [`ChvError::BackendUnavailable`], which [`crate::agent_server`]'s
/// `typed_refusal_meta` deliberately leaves as a gRPC status so the control
/// plane treats the execution state as unknown and observes/retries it.
/// `IO_ERROR` is emitted by the LVM/Ceph snapshot, clone, and delete paths
/// (spawn/read/write failures, including transient `EAGAIN`/`ENOMEM`), so
/// treating it as a caller error would terminalise a healthy retry.
///
/// `OUTCOME_UNKNOWN` is the explicit post-side-effect ambiguous class: stord
/// delivered the request and may already have applied storage/device effects
/// (for example an online resize whose carrier grew before its commit-claim
/// write failed). It maps to [`ChvError::OutcomeUnknown`] so the Core runtime
/// keeps the operation/claim for inspection instead of terminalising it as a
/// deterministic `INVALID_ARGUMENT`. Because the human summary can originate
/// from a backend failure, it is sanitized and bounded before inclusion.
///
/// Every other unrecognised code fails closed toward a terminal outcome: it
/// maps to [`ChvError::InvalidArgument`], which the handler acks in-band
/// `Failed/INVALID_ARGUMENT`. Those codes are deterministic caller errors
/// (bad artifact name, unsupported backend, in-use source, capacity bound)
/// where a verbatim retry can never succeed. Before #981 the `_` arm also
/// returned `BackendUnavailable`, so a deterministic stord refusal with a
/// code this agent did not know became a gRPC `internal`, and the CP
/// re-dispatched the snapshot/clone without consuming its retry budget —
/// `RetryPending` forever. A new code is therefore treated as deterministic
/// until this allowlist (and the mapping above) is deliberately extended; a
/// genuinely transient new code must be added here, not guessed at runtime.
fn map_prepare_result(
    result: &chv_stord_api::chv_stord_api::Result,
    operation: &str,
    volume_id: &str,
) -> Result<(), ChvError> {
    if result.status.eq_ignore_ascii_case("ok")
        || result.status.eq_ignore_ascii_case("0")
        || result.status.is_empty()
    {
        return Ok(());
    }
    let backend = "stord".to_string();
    let reason = format!(
        "stord {operation} failed (code {}): {}",
        result.error_code, result.human_summary
    );
    match result.error_code.as_str() {
        ErrorCode::SNAPSHOT_UNSUPPORTED_BACKEND => Err(ChvError::SnapshotUnsupportedBackend {
            volume_id: volume_id.to_string(),
            backend,
            reason,
        }),
        ErrorCode::SNAPSHOT_IN_USE => Err(ChvError::SnapshotInUse {
            volume_id: volume_id.to_string(),
            reason,
        }),
        // #1080: a volume delete refused because a live attachment, pending
        // session, or lease still owns the backing store keeps the
        // destructive-action refusal class distinct from copy refusal.
        ErrorCode::VOLUME_IN_USE => Err(ChvError::VolumeInUse {
            volume_id: volume_id.to_string(),
            reason,
        }),
        ErrorCode::CLONE_CAPACITY => Err(ChvError::CloneCapacity {
            volume_id: volume_id.to_string(),
            reason,
        }),
        // #939: a copy-time ENOSPC/EDQUOT is resource exhaustion, not a
        // backend outage. Preserve the class so the Core runtime journals
        // `RESOURCE_EXHAUSTED` instead of flattening it to
        // `RUNTIME_UNAVAILABLE`.
        ErrorCode::RESOURCE_EXHAUSTED => Err(ChvError::ResourceExhausted { reason }),
        ErrorCode::ALREADY_EXISTS => Err(ChvError::AlreadyExists {
            resource: format!("stord {operation}"),
            id: volume_id.to_string(),
        }),
        ErrorCode::FAILED_PRECONDITION => Err(ChvError::Precondition {
            code: format!("stord_{operation}"),
            reason,
        }),
        ErrorCode::UNIMPLEMENTED => Err(ChvError::Unimplemented { reason }),
        // stord ships its own `ChvError::NotFound` Display text, which names
        // the real missing resource (a stord session, a local snapshot
        // artifact). Preserve that identity instead of stamping every miss
        // as a missing volume (#980 review).
        ErrorCode::NOT_FOUND => Err(stord_not_found_error(&result.human_summary, volume_id)),
        // Snapshot stat uses a conflict observation for an ambiguous
        // resolution (multiple matching sessions or a non-regular artifact).
        // Preserve the class so the Core runtime refuses before deleting.
        ErrorCode::CONFLICT => Err(stord_conflict_error(&result.human_summary, volume_id)),
        // ADR-053 O2a: post-side-effect ambiguous outcome (for example an
        // online resize whose storage carrier grew before commit-claim
        // recording failed). Never classify as a terminal caller error; the
        // runtime must retain the claim for inspection.
        ErrorCode::OUTCOME_UNKNOWN => Err(ChvError::OutcomeUnknown {
            operation: format!("stord {operation}"),
            reason: format!(
                "stord {operation} for volume {volume_id} returned OUTCOME_UNKNOWN; side effects may have been applied: {}",
                bounded_stord_diagnostic(&result.human_summary)
            ),
        }),
        // stord validates the artifact name (single safe path component)
        // before any backend effect; surface that as a caller error rather
        // than a transport/backend outage.
        ErrorCode::INVALID_ARGUMENT => Err(ChvError::InvalidArgument {
            field: format!("stord {operation}"),
            reason,
        }),
        // The retryable in-band classes (#981; see the allowlist policy in
        // this function's doc comment). `IO_ERROR` is the LVM/Ceph
        // spawn/read/write failure class, which may be transient.
        // Transport failures are shaped as this variant elsewhere, so the
        // retry class is unchanged.
        ErrorCode::BACKEND_UNAVAILABLE | ErrorCode::IO => {
            Err(ChvError::BackendUnavailable { backend, reason })
        }
        // Fail closed toward terminal: an unmapped code is deterministic
        // until this allowlist is deliberately extended. `typed_refusal_meta`
        // turns this variant into an in-band `Failed` ack, and the raw code
        // rides the reason so the operator sees what stord actually
        // reported.
        unmapped => Err(ChvError::InvalidArgument {
            field: format!("stord {operation}"),
            reason: format!("unmapped stord code {unmapped}: {}", result.human_summary),
        }),
    }
}

/// Sanitize and bound a stord in-band human summary for an operator-visible
/// ambiguous-outcome diagnostic. Control characters cannot corrupt logs/status
/// metadata and a hostile/large summary cannot grow the error without bound.
fn bounded_stord_diagnostic(summary: &str) -> String {
    const MAX_CHARS: usize = 512;
    let mut rendered = String::new();
    let mut truncated = false;
    for (index, ch) in summary.trim().chars().enumerate() {
        if index >= MAX_CHARS {
            truncated = true;
            break;
        }
        rendered.push(if ch.is_control() { ' ' } else { ch });
    }
    if rendered.trim().is_empty() {
        return "<empty>".to_string();
    }
    if truncated {
        rendered.push_str("...<truncated>");
    }
    rendered
}

/// Rebuild stord's in-band `NOT_FOUND` as a typed [`ChvError::NotFound`].
///
/// stord renders its own `ChvError::NotFound` through thiserror's `Display` as
/// `not found: {resource} {id}` and ships that text as `human_summary` (a
/// missing session, a missing local snapshot artifact). Relaying it keeps the
/// real missing identity instead of stamping every miss as a missing volume
/// (#980 review). `ChvError::NotFound` has no reason field, and widening it
/// would touch every constructor, so the summary's identity is recovered here.
fn stord_not_found_error(human_summary: &str, volume_id: &str) -> ChvError {
    let detail = human_summary.strip_prefix("not found: ");
    if let Some((resource, id)) = detail.and_then(|detail| detail.split_once(' ')) {
        if !resource.is_empty() && !id.trim().is_empty() {
            return ChvError::NotFound {
                resource: resource.to_string(),
                id: id.to_string(),
            };
        }
    }
    // Not the summary shape stord emits today: name the source rather than
    // fabricate a missing volume.
    ChvError::NotFound {
        resource: "stord".to_string(),
        id: if human_summary.is_empty() {
            volume_id.to_string()
        } else {
            human_summary.to_string()
        },
    }
}

/// Rebuild stord's in-band `CONFLICT` as a typed [`ChvError::Conflict`].
///
/// The snapshot-stat path uses this for an ambiguous resolution (multiple
/// matching sessions) or an unsafe artifact type. The display shape mirrors
/// `ChvError::Conflict` (`conflict: {resource} {id}`); an unrecognized shape
/// names stord rather than inventing a conflicting object identity.
fn stord_conflict_error(human_summary: &str, volume_id: &str) -> ChvError {
    let detail = human_summary.strip_prefix("conflict: ");
    if let Some((resource, id)) = detail.and_then(|detail| detail.split_once(' ')) {
        if !resource.is_empty() && !id.trim().is_empty() {
            return ChvError::Conflict {
                resource: resource.to_string(),
                id: id.to_string(),
            };
        }
    }
    ChvError::Conflict {
        resource: "stord".to_string(),
        id: if human_summary.is_empty() {
            volume_id.to_string()
        } else {
            human_summary.to_string()
        },
    }
}

/// Like [`check_stord_result`], but a contract refusal is preserved as a
/// coded `ChvError::Precondition` instead of being flattened to
/// `BACKEND_UNAVAILABLE`. stord puts the contract code in `error_code` for
/// these (see its `to_proto_result`).
fn check_stord_coded(
    result: Option<&chv_stord_api::chv_stord_api::Result>,
    operation: &str,
) -> Result<(), ChvError> {
    let Some(res) = result else {
        return Ok(());
    };
    if res.status.eq_ignore_ascii_case("ok")
        || res.status.eq_ignore_ascii_case("0")
        || res.status.is_empty()
    {
        return Ok(());
    }
    if res.error_code.starts_with("VOLUME_MIGRATION_") || res.error_code == "NFS_CAPACITY_EXHAUSTED"
    {
        return Err(ChvError::Precondition {
            code: res.error_code.clone(),
            reason: res.human_summary.clone(),
        });
    }
    Err(ChvError::BackendUnavailable {
        backend: "stord".to_string(),
        reason: format!(
            "stord {operation} failed (code {}): {}",
            res.error_code, res.human_summary
        ),
    })
}

fn with_operation_id<T>(req: T, operation_id: Option<&str>) -> tonic::Request<T> {
    let mut grpc_req = tonic::Request::new(req);
    if let Some(op_id) = operation_id {
        if let Ok(val) = tonic::metadata::MetadataValue::try_from(op_id) {
            grpc_req
                .metadata_mut()
                .insert(chv_common::OPERATION_ID_METADATA_KEY, val);
        }
    }
    grpc_req
}

/// Build a stord endpoint with an optional fixed per-request deadline.
/// [`connect_stord_channel`] attaches the local Unix-socket connector.
///
/// `request_timeout` applies to every RPC on the resulting channel. `None`
/// leaves the channel without one: copy RPCs whose server-side duration scales
/// with volume size must not be cancelled by a deadline sized for
/// administrative calls (#955).
fn stord_endpoint(request_timeout: Option<Duration>) -> Endpoint {
    let endpoint =
        Endpoint::from_static("http://[::]:50051").connect_timeout(STORD_CONNECT_TIMEOUT);
    match request_timeout {
        Some(timeout) => endpoint.timeout(timeout),
        None => endpoint,
    }
}

async fn connect_stord_channel(
    socket_path: &Path,
    request_timeout: Option<Duration>,
) -> Result<Channel, ChvError> {
    let path = socket_path.to_path_buf();
    stord_endpoint(request_timeout)
        .connect_with_connector(service_fn(move |_: Uri| {
            let p = path.clone();
            async move {
                let stream = UnixStream::connect(p).await?;
                Ok::<_, std::io::Error>(hyper_util::rt::tokio::TokioIo::new(stream))
            }
        }))
        .await
        .map_err(|e| ChvError::BackendUnavailable {
            backend: "stord".to_string(),
            reason: e.to_string(),
        })
}

/// stord RPC classes for the per-request-deadline routing decision (#955).
///
/// Copy-class RPCs move volume bytes, so their server-side duration scales
/// with volume size and they must not carry a fixed deadline. Administrative
/// RPCs are bounded and stay on the short-deadline client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StordMethod {
    ListVolumeSessions,
    OpenVolume,
    CreateVolume,
    ReleaseVolumeLease,
    AttachVolumeToVm,
    DetachVolumeFromVm,
    CloseVolume,
    DestroyVolume,
    ResizeVolume,
    GetVolumeHealth,
    PrepareSnapshot,
    PrepareClone,
    RestoreSnapshot,
    /// Artifact removal only: every v1 backend deletes the snapshot in place
    /// rather than copying bytes back, so it keeps the short deadline. Move
    /// this to the copy class if a backend ever restores a backup first.
    DeleteSnapshot,
    /// Returns after the pre-copy handshake (bounded by stord's admission
    /// path), not after bytes move, so it keeps the short deadline.
    TriggerDiskMigration,
    GetDiskMigrationStatus,
    /// Signals an existing migration and returns; it does not copy bytes.
    ResumeDiskMigration,
    SetDevicePolicy,
    /// #990: read-only carrier stat; no copy.
    StatVolume,
    /// Read-only snapshot existence proof; no copy.
    StatSnapshot,
    /// #1208: client-streaming image upload moves image bytes without a fixed
    /// unary deadline (bounded by idle timeout and exact expected size).
    ImportImage,
    /// #1208: local image artifact delete; short administrative bound.
    DeleteImage,
}

impl StordMethod {
    /// Exhaustive on purpose: adding an RPC must classify it here before the
    /// crate compiles. Only seed-on-open, snapshot, clone and restore copy
    /// volume bytes synchronously (#955).
    fn uses_copy_client(self) -> bool {
        match self {
            Self::OpenVolume
            | Self::PrepareSnapshot
            | Self::PrepareClone
            | Self::RestoreSnapshot
            | Self::ImportImage => true,
            Self::ListVolumeSessions
            | Self::CreateVolume
            | Self::ReleaseVolumeLease
            | Self::AttachVolumeToVm
            | Self::DetachVolumeFromVm
            | Self::CloseVolume
            | Self::DestroyVolume
            | Self::ResizeVolume
            | Self::GetVolumeHealth
            | Self::DeleteSnapshot
            | Self::TriggerDiskMigration
            | Self::GetDiskMigrationStatus
            | Self::ResumeDiskMigration
            | Self::SetDevicePolicy => false,
            // #990: read-only stat; short administrative bound.
            Self::StatVolume => false,
            // Read-only snapshot existence proof; short administrative bound.
            Self::StatSnapshot => false,
            // #1208 image artifact delete is a single local unlink + claim.
            Self::DeleteImage => false,
        }
    }
}

/// #1208: map an in-band stord image result to a typed error preserving the
/// contract code. Image upload/delete use coded preconditions (bad magic,
/// size/checksum mismatch, budget/headroom refusal, pending/replay conflict)
/// that must survive the agent -> CP -> BFF hop.
fn map_image_result(
    result: Option<&chv_stord_api::chv_stord_api::Result>,
    operation: &str,
) -> Result<(), ChvError> {
    let result = result.ok_or_else(|| ChvError::BackendUnavailable {
        backend: "stord".to_string(),
        reason: format!("stord {operation} returned no result"),
    })?;
    if result.status.eq_ignore_ascii_case("ok")
        || result.status.eq_ignore_ascii_case("0")
        || result.status.is_empty()
    {
        return Ok(());
    }
    let raw_code = result.error_code.trim();
    let reason = format!(
        "stord {operation} failed (code {}): {}",
        if raw_code.is_empty() {
            "FAILED_PRECONDITION"
        } else {
            raw_code
        },
        result.human_summary
    );
    match raw_code {
        ErrorCode::OUTCOME_UNKNOWN => Err(ChvError::OutcomeUnknown {
            operation: format!("stord {operation}"),
            reason,
        }),
        ErrorCode::UNIMPLEMENTED => Err(ChvError::Unimplemented { reason }),
        ErrorCode::NOT_FOUND => Err(ChvError::NotFound {
            resource: format!("stord {operation}"),
            id: result.human_summary.clone(),
        }),
        ErrorCode::INVALID_ARGUMENT => Err(ChvError::InvalidArgument {
            field: format!("stord {operation}"),
            reason,
        }),
        ErrorCode::ALREADY_EXISTS => Err(ChvError::AlreadyExists {
            resource: format!("stord {operation}"),
            id: result.human_summary.clone(),
        }),
        ErrorCode::CONFLICT => Err(ChvError::Conflict {
            resource: format!("stord {operation}"),
            id: result.human_summary.clone(),
        }),
        ErrorCode::RESOURCE_EXHAUSTED => Err(ChvError::ResourceExhausted { reason }),
        code => Err(ChvError::Precondition {
            code: if code.is_empty() {
                "FAILED_PRECONDITION".to_string()
            } else {
                code.to_string()
            },
            reason,
        }),
    }
}

fn map_stord_stream_status(status: tonic::Status, operation: &str) -> ChvError {
    if let Some(code) = status
        .metadata()
        .get(chv_errors::REFUSAL_CODE_METADATA_KEY)
        .and_then(|value| value.to_str().ok())
    {
        if !code.is_empty() {
            return ChvError::Precondition {
                code: code.to_string(),
                reason: format!("stord {operation} failed: {status}"),
            };
        }
    }
    match status.code() {
        tonic::Code::Unimplemented => ChvError::Unimplemented {
            reason: format!("stord {operation} failed: {status}"),
        },
        tonic::Code::InvalidArgument => ChvError::InvalidArgument {
            field: format!("stord {operation}"),
            reason: format!("stord {operation} failed: {status}"),
        },
        tonic::Code::FailedPrecondition => ChvError::Precondition {
            code: "FAILED_PRECONDITION".to_string(),
            reason: format!("stord {operation} failed: {status}"),
        },
        _ => ChvError::BackendUnavailable {
            backend: "stord".to_string(),
            reason: format!("stord {operation} failed: {status}"),
        },
    }
}

pub struct StordClient {
    /// Administrative RPCs: short per-request deadline
    /// ([`STORD_REQUEST_TIMEOUT`]).
    inner: StorageServiceClient<Channel>,
    /// Byte-copying RPCs on the core-managed executor path (#955):
    /// seed-on-open, snapshot, clone and restore. No fixed per-request
    /// deadline: a copy whose duration scales with volume size must not
    /// fail terminally at 30 s. A wedged daemon is a liveness concern
    /// tracked by #947, not a reason to cancel a healthy large copy.
    ///
    /// This deliberately does not touch the CP transport. A legacy-authority
    /// agent copies synchronously inside the CP dispatch and remains bounded
    /// by the CP's legacy-copy deadline; moving that dispatch out of the
    /// global tick is tracked by #959. Short RPCs stay on `inner`.
    copy_inner: StorageServiceClient<Channel>,
    socket_path: std::path::PathBuf,
    /// Test-only routing observer: records the actual client branch selected
    /// by [`Self::client_for`] so the class of every public method can be
    /// asserted at its real call site.
    #[cfg(test)]
    observed_routes: std::sync::Mutex<Vec<(StordMethod, bool)>>,
}

/// Build the canonical `OpenVolumeRequest` shared by ordinary opens,
/// standby opens, online attaches, and witness promotion.
#[allow(clippy::too_many_arguments)]
fn build_open_volume_request(
    volume_id: &str,
    backend_class: &str,
    locator: &str,
    mut options: std::collections::HashMap<String, String>,
    lease: Option<VolumeLeaseGrant>,
    standby: bool,
    operation_id: Option<&str>,
    attachment_id: Option<&str>,
) -> OpenVolumeRequest {
    options
        .entry("volume_id".to_string())
        .or_insert_with(|| volume_id.to_string());
    OpenVolumeRequest {
        meta: Some(chv_stord_api::chv_stord_api::Meta {
            operation_id: operation_id.unwrap_or("").to_string(),
            request_unix_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64,
        }),
        volume_id: volume_id.to_string(),
        backend: Some(chv_stord_api::chv_stord_api::BackendLocator {
            backend_class: backend_class.to_string(),
            locator: locator.to_string(),
            options,
        }),
        policy: None,
        // E07.3: a class-`nfs` open must carry the committed CP grant;
        // non-`nfs` callers pass `None` and keep the historical bytes.
        lease,
        // E09: a migration destination's standby create presents NO grant
        // and sets this flag so stord never compares/writes the witness
        // epoch (a `E+1` epoch here would fence the live source).
        standby,
        // ADR-053 O2b: empty preserves the historical backend-derived
        // attachment handle byte-for-byte.
        attachment_id: attachment_id.unwrap_or_default().to_string(),
    }
}

/// Recover a stable `NFS_*` witness contract code from stord's in-band
/// human summary. stord renders the code as the first token of its resource or
/// reason text, while the generic error display may prepend a class phrase, so
/// match the stable token at a word boundary rather than assuming a prefix.
fn stord_nfs_lease_contract_code(human_summary: &str) -> Option<&'static str> {
    const CODES: &[&str] = &[
        "NFS_LEASE_FENCED",
        "NFS_LEASE_STALE",
        "NFS_EXPORT_IDENTITY_MISMATCH",
        "NFS_LEASE_INVALID",
        "NFS_LEASE_UNAVAILABLE",
    ];
    CODES.iter().copied().find(|code| {
        let bytes = human_summary.as_bytes();
        let needle = code.as_bytes();
        let mut start = 0usize;
        while let Some(offset) = human_summary[start..].find(code) {
            let index = start + offset;
            let before_ok = index == 0
                || !(bytes[index - 1].is_ascii_alphanumeric() || bytes[index - 1] == b'_');
            let end = index + needle.len();
            let after_ok =
                end == bytes.len() || !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_');
            if before_ok && after_ok {
                return true;
            }
            start = end;
        }
        false
    })
}

impl StordClient {
    pub async fn connect(socket_path: &Path) -> Result<Self, ChvError> {
        let inner = StorageServiceClient::new(
            connect_stord_channel(socket_path, Some(STORD_REQUEST_TIMEOUT)).await?,
        );
        let copy_inner = StorageServiceClient::new(connect_stord_channel(socket_path, None).await?);
        Ok(Self {
            inner,
            copy_inner,
            socket_path: socket_path.to_path_buf(),
            #[cfg(test)]
            observed_routes: std::sync::Mutex::new(Vec::new()),
        })
    }

    /// Select the gRPC client for `method`. This is the single routing point
    /// used by every RPC below so the #955 deadline policy cannot drift from
    /// the call sites.
    fn client_for(&mut self, method: StordMethod) -> &mut StorageServiceClient<Channel> {
        let use_copy_client = method.uses_copy_client();
        #[cfg(test)]
        self.observed_routes
            .lock()
            .unwrap()
            .push((method, use_copy_client));
        if use_copy_client {
            &mut self.copy_inner
        } else {
            &mut self.inner
        }
    }

    #[cfg(test)]
    fn observed_routes(&self) -> Vec<(StordMethod, bool)> {
        self.observed_routes.lock().unwrap().clone()
    }

    /// #1208: stream a qcow2 image to stord's local backend. The caller
    /// supplies the already-validated start message and chunk/finish stream;
    /// no whole-upload deadline is imposed (stord enforces exact size and idle
    /// timeout). In-band result codes are preserved as typed errors.
    pub async fn import_image<S>(
        &mut self,
        stream: S,
        operation_id: &str,
    ) -> Result<ImportImageResponse, ChvError>
    where
        S: tonic::IntoStreamingRequest<Message = ImportImageRequest> + Send + 'static,
    {
        let span = tracing::info_span!("import_image", operation_id);
        let response = self
            .client_for(StordMethod::ImportImage)
            .import_image(stream)
            .instrument(span)
            .await
            .map_err(|status| map_stord_stream_status(status, "import_image"))?
            .into_inner();
        map_image_result(response.result.as_ref(), "import_image")?;
        Ok(response)
    }

    /// #1208: idempotently delete a node-local image artifact.
    pub async fn delete_image(
        &mut self,
        req: DeleteImageRequest,
        operation_id: &str,
    ) -> Result<DeleteImageResponse, ChvError> {
        let span = tracing::info_span!("delete_image", operation_id);
        let response = self
            .client_for(StordMethod::DeleteImage)
            .delete_image(req)
            .instrument(span)
            .await
            .map_err(|status| map_stord_stream_status(status, "delete_image"))?
            .into_inner();
        map_image_result(response.result.as_ref(), "delete_image")?;
        Ok(response)
    }

    /// The Unix socket this client connected to. Used by the cancellation-safe
    /// prepared-volume guard to reconnect for cleanup after a dropped future.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub async fn health_probe(&mut self) -> Result<bool, ChvError> {
        let span = tracing::info_span!("stord_health_probe");
        let _ = self
            .client_for(StordMethod::ListVolumeSessions)
            .list_volume_sessions(ListVolumeSessionsRequest {})
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?;
        Ok(true)
    }

    /// Row 1: operation-scoped standalone volume provision. Sends the
    /// provision-only RPC and maps in-band refusals through the shared typed
    /// policy; no session handle is expected or retained.
    pub async fn create_volume(
        &mut self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: std::collections::HashMap<String, String>,
        size_bytes: u64,
        operation_id: Option<&str>,
    ) -> Result<chv_hypervisor_api::resources::ProvisionedVolume, ChvError> {
        let req = CreateVolumeRequest {
            meta: Some(chv_stord_api::chv_stord_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            volume_id: volume_id.to_string(),
            backend: Some(chv_stord_api::chv_stord_api::BackendLocator {
                backend_class: backend_class.to_string(),
                locator: locator.to_string(),
                options,
            }),
            size_bytes,
        };
        let span = tracing::info_span!("create_volume", operation_id = operation_id.unwrap_or(""));
        let resp = self
            .client_for(StordMethod::CreateVolume)
            .create_volume(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        if let Some(result) = resp.result.as_ref() {
            map_prepare_result(result, "create_volume", volume_id)?;
        }
        if resp.volume_id != volume_id {
            return Err(ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: format!(
                    "stord create_volume returned volume id '{}' for requested '{}'",
                    resp.volume_id, volume_id
                ),
            });
        }
        if resp.size_bytes != size_bytes {
            return Err(ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: format!(
                    "stord create_volume returned size {} for requested {}",
                    resp.size_bytes, size_bytes
                ),
            });
        }
        if resp.export_kind.is_empty() || resp.export_path.is_empty() {
            return Err(ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: "stord create_volume returned an empty export identity".to_string(),
            });
        }
        Ok(chv_hypervisor_api::resources::ProvisionedVolume {
            volume_id: resp.volume_id,
            export_kind: resp.export_kind,
            export_path: resp.export_path,
            size_bytes: resp.size_bytes,
        })
    }

    pub async fn open_volume(
        &mut self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        lease: Option<VolumeLeaseGrant>,
        standby: bool,
        operation_id: Option<&str>,
    ) -> Result<(String, String, String), ChvError> {
        self.open_volume_with_options(
            volume_id,
            backend_class,
            locator,
            std::collections::HashMap::new(),
            lease,
            standby,
            operation_id,
        )
        .await
    }

    // The standby flag (E09) makes the option-carrying form exceed the
    // argument lint. The open site already threads class/locator/options/
    // lease/standby as a coherent unit; a struct would only move the same
    // fields and obscure the one call shape stord validates.
    #[allow(clippy::too_many_arguments)]
    pub async fn open_volume_with_options(
        &mut self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: std::collections::HashMap<String, String>,
        lease: Option<VolumeLeaseGrant>,
        standby: bool,
        operation_id: Option<&str>,
    ) -> Result<(String, String, String), ChvError> {
        self.open_volume_with_options_and_attachment(
            volume_id,
            backend_class,
            locator,
            options,
            lease,
            standby,
            operation_id,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn open_volume_with_options_and_attachment(
        &mut self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: std::collections::HashMap<String, String>,
        lease: Option<VolumeLeaseGrant>,
        standby: bool,
        operation_id: Option<&str>,
        attachment_id: Option<&str>,
    ) -> Result<(String, String, String), ChvError> {
        let req = build_open_volume_request(
            volume_id,
            backend_class,
            locator,
            options,
            lease,
            standby,
            operation_id,
            attachment_id,
        );
        let span = tracing::info_span!("open_volume", operation_id = operation_id.unwrap_or(""));
        let resp = self
            .client_for(StordMethod::OpenVolume)
            .open_volume(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        if let Some(ref res) = resp.result {
            if !res.status.eq_ignore_ascii_case("ok")
                && !res.status.eq_ignore_ascii_case("0")
                && !res.status.is_empty()
            {
                // The in-band error code is the only machine-readable signal
                // stord returns. Preserve a deterministic request refusal
                // (e.g. #953's undersized seed) as InvalidArgument instead of
                // flattening it into a retryable backend outage. Every other
                // code keeps the historical BackendUnavailable shape.
                if res
                    .error_code
                    .eq_ignore_ascii_case(ErrorCode::INVALID_ARGUMENT)
                {
                    return Err(ChvError::InvalidArgument {
                        field: "open_volume".to_string(),
                        reason: res.human_summary.clone(),
                    });
                }
                return Err(ChvError::BackendUnavailable {
                    backend: "stord".to_string(),
                    reason: format!(
                        "stord open_volume failed (code {}): {}",
                        res.error_code, res.human_summary
                    ),
                });
            }
        }
        Ok((resp.volume_id, resp.attachment_handle, resp.export_path))
    }

    /// Promote/reconcile the export-side lease witness with a control-plane
    /// committed write grant (`live-migration-cluster-spec` §5.6 item 6).
    ///
    /// This replays stord's lease-confirmed `OpenVolume` with the exact
    /// committed `(holder, epoch, operation)` grant. stord's witness acquire
    /// is idempotent at the same epoch and overwrites a strictly older held
    /// witness with the committed grant; it never invents authority from the
    /// request alone. Recognized witness contract refusals are preserved as
    /// typed [`ChvError::LeaseRefused`] codes instead of being flattened into
    /// an ambiguous backend outage.
    #[allow(clippy::too_many_arguments)]
    pub async fn promote_volume_lease_witness(
        &mut self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: std::collections::HashMap<String, String>,
        grant: VolumeLeaseGrant,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.promote_volume_lease_witness_with_attachment(
            volume_id,
            backend_class,
            locator,
            options,
            grant,
            operation_id,
            None,
        )
        .await
    }

    /// [`Self::promote_volume_lease_witness`] preserving the destination
    /// definition's explicit durable attachment identity so stord replays the
    /// exact explicit-id session instead of creating a duplicate legacy one.
    #[allow(clippy::too_many_arguments)]
    pub async fn promote_volume_lease_witness_with_attachment(
        &mut self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: std::collections::HashMap<String, String>,
        grant: VolumeLeaseGrant,
        operation_id: Option<&str>,
        attachment_id: Option<&str>,
    ) -> Result<(), ChvError> {
        if grant.lease_epoch == 0
            || grant.lease_holder_node_id.trim().is_empty()
            || grant.lease_operation_id.trim().is_empty()
        {
            return Err(ChvError::LeaseRefused {
                code: "NFS_LEASE_INVALID".to_string(),
                volume_id: volume_id.to_string(),
                message:
                    "witness promotion requires a positive epoch, holder node id, and operation id"
                        .to_string(),
            });
        }
        let req = build_open_volume_request(
            volume_id,
            backend_class,
            locator,
            options,
            Some(grant),
            false,
            operation_id,
            attachment_id,
        );
        let span = tracing::info_span!(
            "promote_volume_lease_witness",
            operation_id = operation_id.unwrap_or("")
        );
        let resp = self
            .client_for(StordMethod::OpenVolume)
            .open_volume(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        if let Some(ref res) = resp.result {
            if !res.status.eq_ignore_ascii_case("ok")
                && !res.status.eq_ignore_ascii_case("0")
                && !res.status.is_empty()
            {
                if let Some(code) = stord_nfs_lease_contract_code(&res.human_summary) {
                    return Err(ChvError::LeaseRefused {
                        code: code.to_string(),
                        volume_id: volume_id.to_string(),
                        message: res.human_summary.clone(),
                    });
                }
                if res
                    .error_code
                    .eq_ignore_ascii_case(ErrorCode::INVALID_ARGUMENT)
                {
                    return Err(ChvError::InvalidArgument {
                        field: "open_volume".to_string(),
                        reason: res.human_summary.clone(),
                    });
                }
                return Err(ChvError::BackendUnavailable {
                    backend: "stord".to_string(),
                    reason: format!(
                        "stord witness promotion failed (code {}): {}",
                        res.error_code, res.human_summary
                    ),
                });
            }
        }
        Ok(())
    }

    /// Release the export-side lease witness for `volume_id` at `epoch`.
    /// Idempotent; stord treats a missing witness record as success.
    ///
    /// `options` carries the locator contract the release needs to locate the
    /// witness (`nfs_mount_path` + `nfs_fsid` for class `nfs`). Sending an
    /// empty map made every `nfs` release fail with
    /// `invalid argument: nfs_mount_path`, leaving a stale `held` witness on
    /// the export (E07 review D1).
    #[allow(clippy::too_many_arguments)]
    pub async fn release_volume_lease(
        &mut self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: std::collections::HashMap<String, String>,
        holder_node_id: &str,
        epoch: u64,
        reason: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let req = ReleaseVolumeLeaseRequest {
            meta: Some(chv_stord_api::chv_stord_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            volume_id: volume_id.to_string(),
            backend: Some(chv_stord_api::chv_stord_api::BackendLocator {
                backend_class: backend_class.to_string(),
                locator: locator.to_string(),
                options,
            }),
            holder_node_id: holder_node_id.to_string(),
            epoch,
            reason: reason.to_string(),
        };
        let span = tracing::info_span!(
            "release_volume_lease",
            operation_id = operation_id.unwrap_or("")
        );
        let resp = self
            .client_for(StordMethod::ReleaseVolumeLease)
            .release_volume_lease(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        if !resp.status.eq_ignore_ascii_case("ok")
            && !resp.status.eq_ignore_ascii_case("0")
            && !resp.status.is_empty()
        {
            return Err(ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: format!(
                    "stord release_volume_lease failed (code {}): {}",
                    resp.error_code, resp.human_summary
                ),
            });
        }
        Ok(())
    }

    pub async fn attach_volume_to_vm(
        &mut self,
        volume_id: &str,
        vm_id: &str,
        attachment_handle: &str,
        operation_id: Option<&str>,
    ) -> Result<(String, String), ChvError> {
        let req = AttachVolumeToVmRequest {
            meta: Some(chv_stord_api::chv_stord_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            volume_id: volume_id.to_string(),
            vm_id: vm_id.to_string(),
            attachment_handle: attachment_handle.to_string(),
        };
        let span = tracing::info_span!(
            "attach_volume_to_vm",
            operation_id = operation_id.unwrap_or("")
        );
        let resp = self
            .client_for(StordMethod::AttachVolumeToVm)
            .attach_volume_to_vm(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        // stord answers RPC-OK with an in-band non-OK `Result` when the
        // session is gone (e.g. swept) or the backend attach fails. Returning
        // the empty export fields as success would silently build a VM with
        // an empty disk path (#711 review).
        check_stord_result(resp.result.as_ref(), "attach_volume_to_vm")?;
        Ok((resp.export_kind, resp.export_path))
    }

    pub async fn detach_volume_from_vm(
        &mut self,
        volume_id: &str,
        vm_id: &str,
        force: bool,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let req = DetachVolumeFromVmRequest {
            meta: Some(chv_stord_api::chv_stord_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            volume_id: volume_id.to_string(),
            vm_id: vm_id.to_string(),
            force,
        };
        let span = tracing::info_span!(
            "detach_volume_from_vm",
            operation_id = operation_id.unwrap_or("")
        );
        let resp = self
            .client_for(StordMethod::DetachVolumeFromVm)
            .detach_volume_from_vm(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        check_stord_result(Some(&resp), "detach_volume_from_vm")
    }

    pub async fn close_volume(
        &mut self,
        volume_id: &str,
        attachment_handle: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let req = CloseVolumeRequest {
            meta: Some(chv_stord_api::chv_stord_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            volume_id: volume_id.to_string(),
            attachment_handle: attachment_handle.to_string(),
        };
        let span = tracing::info_span!("close_volume", operation_id = operation_id.unwrap_or(""));
        let resp = self
            .client_for(StordMethod::CloseVolume)
            .close_volume(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        check_stord_result(Some(&resp), "close_volume")
    }

    /// E08: start/observe/cancel/commit/destroy an offline volume copy.
    ///
    /// The agent is only a carrier: stord owns the datapath and the export
    /// (ADR-004). Coded refusals (`VOLUME_MIGRATION_*`,
    /// `NFS_CAPACITY_EXHAUSTED`) are preserved as `ChvError::Precondition` so
    /// the control plane branches on a code, not a message.
    pub async fn copy_volume(
        &mut self,
        req: CopyVolumeRequest,
    ) -> Result<CopyVolumeResponse, ChvError> {
        let operation_id = req
            .meta
            .as_ref()
            .map(|meta| meta.operation_id.clone())
            .unwrap_or_default();
        let span = tracing::info_span!("copy_volume", operation_id = %operation_id);
        let resp = self
            .inner
            .copy_volume(with_operation_id(req, Some(&operation_id)))
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        check_stord_coded(resp.result.as_ref(), "copy_volume")?;
        Ok(resp)
    }

    pub async fn get_volume_copy_status(
        &mut self,
        copy_id: &str,
    ) -> Result<Option<VolumeCopyStatus>, ChvError> {
        let span = tracing::info_span!("get_volume_copy_status", copy_id);
        let resp = self
            .inner
            .get_volume_copy_status(GetVolumeCopyStatusRequest {
                copy_id: copy_id.to_string(),
            })
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        if let Some(result) = resp.result.as_ref() {
            if result.error_code == "NOT_FOUND" {
                return Ok(None);
            }
            check_stord_coded(Some(result), "get_volume_copy_status")?;
        }
        Ok(resp.status)
    }

    pub async fn cancel_volume_copy(
        &mut self,
        copy_id: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let span = tracing::info_span!("cancel_volume_copy", copy_id);
        let resp = self
            .inner
            .cancel_volume_copy(with_operation_id(
                CancelVolumeCopyRequest {
                    copy_id: copy_id.to_string(),
                },
                operation_id,
            ))
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        check_stord_coded(Some(&resp), "cancel_volume_copy")
    }

    pub async fn commit_volume_copy(
        &mut self,
        copy_id: &str,
        final_dest: BackendLocator,
        volume_id: &str,
        temp_locator: &str,
        expected_digest: &str,
        operation_id: Option<&str>,
    ) -> Result<CommitVolumeCopyResponse, ChvError> {
        let span = tracing::info_span!("commit_volume_copy", copy_id);
        let resp = self
            .inner
            .commit_volume_copy(with_operation_id(
                CommitVolumeCopyRequest {
                    copy_id: copy_id.to_string(),
                    final_dest: Some(final_dest),
                    volume_id: volume_id.to_string(),
                    temp_locator: temp_locator.to_string(),
                    expected_digest: expected_digest.to_string(),
                },
                operation_id,
            ))
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        check_stord_coded(resp.result.as_ref(), "commit_volume_copy")?;
        Ok(resp)
    }

    pub async fn destroy_volume_copy(
        &mut self,
        volume_id: &str,
        copy_id: &str,
        temp: BackendLocator,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let span = tracing::info_span!("destroy_volume_copy", copy_id);
        let resp = self
            .inner
            .destroy_volume_copy(with_operation_id(
                DestroyVolumeCopyRequest {
                    meta: Some(chv_stord_api::chv_stord_api::Meta {
                        operation_id: operation_id.unwrap_or("").to_string(),
                        request_unix_ms: std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_millis() as i64,
                    }),
                    volume_id: volume_id.to_string(),
                    copy_id: copy_id.to_string(),
                    temp: Some(temp),
                },
                operation_id,
            ))
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        check_stord_coded(Some(&resp), "destroy_volume_copy")
    }

    /// E08: close the copy session after the control plane has switched the
    /// locator (D-E08-6). The session is the fence that keeps a racing attach
    /// out between the rename and the switch, so this is the last step. The
    /// source handle is discovered from stord's session table rather than
    /// remembered in the agent; stord remains the authority.
    pub async fn close_volume_copy_session(
        &mut self,
        volume_id: &str,
        operation_id: Option<&str>,
    ) -> Result<usize, ChvError> {
        let span = tracing::info_span!("close_volume_copy_session", volume_id);
        let handles: Vec<String> = self
            .inner
            .list_volume_sessions(tonic::Request::new(ListVolumeSessionsRequest {}))
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: format!("list_volume_sessions for {volume_id}: {e}"),
            })?
            .into_inner()
            .sessions
            .into_iter()
            .filter(|session| {
                session.volume_id == volume_id
                    && session.export_kind == "volume-copy"
                    && session.vm_id.is_empty()
                    && !session.attachment_handle.is_empty()
            })
            .map(|session| session.attachment_handle)
            .collect();
        let count = handles.len();
        for handle in handles {
            self.close_volume(volume_id, &handle, operation_id).await?;
        }
        Ok(count)
    }

    /// Close every session for `volume_id` that a detach marked `detached`
    /// (#711 review).
    ///
    /// This is the crash-window recovery path: if the agent died (or a close
    /// RPC failed) after detach cleared `vm_id` but before close removed the
    /// session, no live `(volume, vm)` match remains in the session table.
    /// stord marks such rows `detached`, which is deliberately distinct from the
    /// `open` state of a volume that was opened but whose attach has not
    /// landed yet. Filtering on `detached` keeps the crash-window recovery
    /// from touching a live attach-pending open. The list-then-close gap is
    /// closed at stord's boundary: `close_volume` refuses a row whose `vm_id`
    /// is non-empty, so a session re-attached between the list and the close
    /// survives the sweep and surfaces as a failed close (#711 review).
    /// Attached and `open` sessions are never selected.
    ///
    /// Returns the number of sessions closed. A failed close surfaces so the
    /// caller's existing retry/first-error policy applies.
    pub async fn close_detached_volume_sessions(
        &mut self,
        volume_id: &str,
        operation_id: Option<&str>,
    ) -> Result<usize, ChvError> {
        let span = tracing::info_span!("close_detached_volume_sessions", volume_id);
        let mut handles: Vec<String> = self
            .client_for(StordMethod::ListVolumeSessions)
            .list_volume_sessions(tonic::Request::new(ListVolumeSessionsRequest {}))
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: format!("list_volume_sessions for {volume_id}: {e}"),
            })?
            .into_inner()
            .sessions
            .into_iter()
            .filter(|session| {
                session.volume_id == volume_id
                    && session.vm_id.is_empty()
                    && session.runtime_status.eq_ignore_ascii_case("detached")
                    && !session.attachment_handle.is_empty()
            })
            .map(|session| session.attachment_handle)
            .collect();
        handles.sort_unstable();
        handles.dedup();
        let count = handles.len();
        for handle in handles {
            self.close_volume(volume_id, &handle, operation_id).await?;
        }
        Ok(count)
    }

    /// Close every session for `volume_id` that has no VM attached
    /// (#711 review).
    ///
    /// [`destroy_volume`] refuses while *any* session row exists for the
    /// volume. A crash between open and attach, or a detach performed by a
    /// pre-#711 stord, leaves exactly this shape: `vm_id` empty (with
    /// `runtime_status` `open` or `detached`) and the handle still present.
    /// The VM-delete drain leaves `open` rows alone because it cannot tell
    /// them from a live attach-pending open, so the volume-delete path must
    /// reclaim them here or the volume could never be destroyed. Rows with a
    /// non-empty `vm_id` are never touched, and stord's own close guard
    /// refuses a row that a concurrent re-attach revived.
    ///
    /// Returns the number of sessions closed. A failed close surfaces so the
    /// caller fails the delete rather than destroying under a live session.
    pub async fn close_unattached_volume_sessions(
        &mut self,
        volume_id: &str,
        operation_id: Option<&str>,
    ) -> Result<usize, ChvError> {
        let span = tracing::info_span!("close_unattached_volume_sessions", volume_id);
        let mut handles: Vec<String> = self
            .client_for(StordMethod::ListVolumeSessions)
            .list_volume_sessions(tonic::Request::new(ListVolumeSessionsRequest {}))
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: format!("list_volume_sessions for {volume_id}: {e}"),
            })?
            .into_inner()
            .sessions
            .into_iter()
            .filter(|session| {
                session.volume_id == volume_id
                    && session.vm_id.is_empty()
                    && !session.attachment_handle.is_empty()
            })
            .map(|session| session.attachment_handle)
            .collect();
        handles.sort_unstable();
        handles.dedup();
        let count = handles.len();
        for handle in handles {
            self.close_volume(volume_id, &handle, operation_id).await?;
        }
        Ok(count)
    }

    /// #522 PR 1 (DP3): dispatch the stord destroy primitive. The
    /// locator is the CREATE carrier's (DP4 — `{volume_id}.img` /
    /// `/dev/mapper/{vg}-{vid}`), and stord refuses while a session is
    /// open, so the cooperative caller closes first (the agent's
    /// `delete_volume` node-RPC handler does exactly that). Idempotent
    /// by stord's contract: an already-gone backing store is a
    /// success, never an error.
    ///
    /// E07.2c: `options` carries the export identity for an `nfs`
    /// destroy. Every other class passes an empty map, keeping its
    /// request byte-identical to the pre-E07 shape.
    pub async fn destroy_volume(
        &mut self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: std::collections::HashMap<String, String>,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let req = DestroyVolumeRequest {
            meta: Some(chv_stord_api::chv_stord_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            volume_id: volume_id.to_string(),
            backend: Some(chv_stord_api::chv_stord_api::BackendLocator {
                backend_class: backend_class.to_string(),
                locator: locator.to_string(),
                options,
            }),
        };
        let span = tracing::info_span!("destroy_volume", operation_id = operation_id.unwrap_or(""));
        let resp = self
            .client_for(StordMethod::DestroyVolume)
            .destroy_volume(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        // The stord rpc returns the bare `Result` message (not a wrapper): a
        // non-ok status is the destroy's refusal (session open, held NFS
        // witness, unimplemented class, allowlist). Preserve the contract's
        // typed class through the shared mapping so a deterministic refusal
        // is never flattened into a retryable backend outage (#1080).
        map_prepare_result(&resp, "destroy_volume", volume_id)
    }

    /// #990: read-only stat of a volume's carrier artifact. The stord RPC
    /// opens no session and takes no lease; this client only forwards the
    /// class/locator. An in-band refusal is mapped through the same typed
    /// policy as the legacy copy RPCs (unsupported is a capability refusal,
    /// `BACKEND_UNAVAILABLE`/`IO` stay retryable), and a transport failure is
    /// a typed `BackendUnavailable` — never a fabricated `exists=false`.
    pub async fn stat_volume(
        &mut self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        operation_id: Option<&str>,
    ) -> Result<crate::daemon_clients::ArtifactStat, ChvError> {
        let req = StatVolumeRequest {
            volume_id: volume_id.to_string(),
            locator: locator.to_string(),
            backend_class: backend_class.to_string(),
        };
        let span = tracing::info_span!("stat_volume", operation_id = operation_id.unwrap_or(""));
        let resp = self
            .client_for(StordMethod::StatVolume)
            .stat_volume(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        let Some(result) = resp.result.as_ref() else {
            return Err(ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: "stat_volume returned no result meta".to_string(),
            });
        };
        map_prepare_result(result, "stat_volume", volume_id)?;
        Ok(crate::daemon_clients::ArtifactStat {
            exists: resp.exists,
            part_in_flight: resp.part_in_flight,
            size_bytes: resp.size_bytes,
        })
    }

    /// Row 16: operation-scoped, session-free resize of a detached local
    /// raw volume. All fields are forwarded explicitly to stord; the in-band
    /// result is checked so a backend refusal is never mistaken for success.
    pub async fn resize_volume_scoped(
        &mut self,
        request: &chv_hypervisor_api::resources::VolumeResizeRequest,
    ) -> Result<(), ChvError> {
        let req = ResizeVolumeRequest {
            meta: Some(chv_stord_api::chv_stord_api::Meta {
                operation_id: request.operation_id.clone(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            volume_id: request.volume_id.clone(),
            new_size_bytes: request.new_size_bytes,
            backend: Some(chv_stord_api::chv_stord_api::BackendLocator {
                backend_class: request.backend_class.clone(),
                locator: request.locator.clone(),
                options: request.options.clone(),
            }),
            expected_old_size_bytes: request.expected_old_size_bytes,
            expected_generation: request.expected_generation,
            owner_id: request.owner_id.clone(),
            volume_kind: request.volume_kind.clone(),
            image_type: request.image_type.clone().unwrap_or_default(),
            attached_vm_id: request.attached_vm_id.clone().unwrap_or_default(),
            attachment_id: request.attachment_id.clone().unwrap_or_default(),
            online: request.online,
        };
        let span = tracing::info_span!(
            "resize_volume_scoped",
            operation_id = %request.operation_id
        );
        let resp = self
            .client_for(StordMethod::ResizeVolume)
            .resize_volume(with_operation_id(req, Some(&request.operation_id)))
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        map_prepare_result(&resp, "resize_volume", &request.volume_id)?;
        Ok(())
    }

    pub async fn resize_volume(
        &mut self,
        volume_id: &str,
        new_size_bytes: u64,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let req = ResizeVolumeRequest {
            meta: Some(chv_stord_api::chv_stord_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            volume_id: volume_id.to_string(),
            new_size_bytes,
            backend: None,
            expected_old_size_bytes: 0,
            expected_generation: 0,
            owner_id: String::new(),
            volume_kind: String::new(),
            image_type: String::new(),
            attached_vm_id: String::new(),
            attachment_id: String::new(),
            online: false,
        };
        let span = tracing::info_span!("resize_volume", operation_id = operation_id.unwrap_or(""));
        self.client_for(StordMethod::ResizeVolume)
            .resize_volume(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?;
        Ok(())
    }

    pub async fn get_volume_health(
        &mut self,
        volume_id: &str,
    ) -> Result<chv_stord_api::chv_stord_api::VolumeHealthResponse, ChvError> {
        let req = VolumeHealthRequest {
            volume_id: volume_id.to_string(),
        };
        let span = tracing::info_span!("get_volume_health");
        let resp = self
            .client_for(StordMethod::GetVolumeHealth)
            .get_volume_health(req)
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        Ok(resp)
    }

    /// Prepare a snapshot (legacy authority path). The in-band stord result
    /// is inspected exactly like [`Self::prepare_snapshot_checked`]: a
    /// refusal is a typed error, never a silent success (#978). The legacy
    /// handler must not ack `ok` for a copy stord refused, or the control
    /// plane records the operation as `Succeeded` while no artifact exists.
    pub async fn prepare_snapshot(
        &mut self,
        volume_id: &str,
        snapshot_name: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.prepare_snapshot_checked(volume_id, snapshot_name, operation_id)
            .await
    }

    /// Prepare a snapshot for the Core executor: a non-OK in-band stord
    /// result becomes the typed refusal instead of a silent success (E04).
    pub async fn prepare_snapshot_checked(
        &mut self,
        volume_id: &str,
        snapshot_name: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let result = self
            .prepare_snapshot_response(volume_id, snapshot_name, operation_id)
            .await?;
        map_prepare_result(&result, "prepare_snapshot", volume_id)
    }

    async fn prepare_snapshot_response(
        &mut self,
        volume_id: &str,
        snapshot_name: &str,
        operation_id: Option<&str>,
    ) -> Result<chv_stord_api::chv_stord_api::Result, ChvError> {
        let req = PrepareSnapshotRequest {
            meta: Some(chv_stord_api::chv_stord_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            volume_id: volume_id.to_string(),
            snapshot_name: snapshot_name.to_string(),
        };
        let span = tracing::info_span!(
            "prepare_snapshot",
            operation_id = operation_id.unwrap_or("")
        );
        self.client_for(StordMethod::PrepareSnapshot)
            .prepare_snapshot(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map(tonic::Response::into_inner)
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })
    }

    /// Prepare a clone (legacy authority path). See
    /// [`Self::prepare_snapshot`]: the in-band result is inspected, so a
    /// stord refusal surfaces as a typed error instead of a false success.
    pub async fn prepare_clone(
        &mut self,
        volume_id: &str,
        clone_name: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.prepare_clone_checked(volume_id, clone_name, operation_id)
            .await
    }

    /// Prepare a clone for the Core executor: a non-OK in-band stord result
    /// becomes the typed refusal instead of a silent success (E04).
    pub async fn prepare_clone_checked(
        &mut self,
        volume_id: &str,
        clone_name: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let result = self
            .prepare_clone_response(volume_id, clone_name, operation_id)
            .await?;
        map_prepare_result(&result, "prepare_clone", volume_id)
    }

    async fn prepare_clone_response(
        &mut self,
        volume_id: &str,
        clone_name: &str,
        operation_id: Option<&str>,
    ) -> Result<chv_stord_api::chv_stord_api::Result, ChvError> {
        let req = PrepareCloneRequest {
            meta: Some(chv_stord_api::chv_stord_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            volume_id: volume_id.to_string(),
            clone_name: clone_name.to_string(),
        };
        let span = tracing::info_span!("prepare_clone", operation_id = operation_id.unwrap_or(""));
        self.client_for(StordMethod::PrepareClone)
            .prepare_clone(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map(tonic::Response::into_inner)
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })
    }

    /// Restore a volume snapshot (legacy authority path). The in-band stord
    /// result is inspected like [`Self::prepare_snapshot`]: a refusal is a
    /// typed error, never a silent success (#980). The legacy handler must
    /// not ack `ok` for a restore stord refused, or the control plane records
    /// the operation as `Succeeded` while the volume was never rolled back.
    pub async fn restore_snapshot(
        &mut self,
        volume_id: &str,
        snapshot_name: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let req = RestoreSnapshotRequest {
            meta: Some(chv_stord_api::chv_stord_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            volume_id: volume_id.to_string(),
            snapshot_name: snapshot_name.to_string(),
            // Legacy wire behavior is unchanged: idempotent, session-based.
            require_detached: false,
            require_exists: false,
            expected_generation: 0,
        };
        let span = tracing::info_span!(
            "restore_snapshot",
            operation_id = operation_id.unwrap_or("")
        );
        let result = self
            .client_for(StordMethod::RestoreSnapshot)
            .restore_snapshot(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map(tonic::Response::into_inner)
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?;
        map_prepare_result(&result, "restore_snapshot", volume_id)
    }

    /// Core-managed restore with an atomic detached fence and operation-scoped
    /// idempotency. The legacy [`Self::restore_snapshot`] remains the non-Core
    /// path with its zero/false fence defaults.
    pub async fn restore_snapshot_core(
        &mut self,
        volume_id: &str,
        snapshot_name: &str,
        operation_id: &str,
        expected_generation: u64,
    ) -> Result<(), ChvError> {
        if operation_id.is_empty() {
            return Err(ChvError::InvalidArgument {
                field: "operation_id".to_string(),
                reason: "Core snapshot restore requires an operation id".to_string(),
            });
        }
        if expected_generation == 0 {
            return Err(ChvError::InvalidArgument {
                field: "expected_generation".to_string(),
                reason: "Core snapshot restore requires a positive expected_generation".to_string(),
            });
        }
        let req = RestoreSnapshotRequest {
            meta: Some(chv_stord_api::chv_stord_api::Meta {
                operation_id: operation_id.to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            volume_id: volume_id.to_string(),
            snapshot_name: snapshot_name.to_string(),
            require_detached: true,
            require_exists: true,
            expected_generation,
        };
        let span = tracing::info_span!("restore_snapshot_core", operation_id);
        let result = self
            .client_for(StordMethod::RestoreSnapshot)
            .restore_snapshot(with_operation_id(req, Some(operation_id)))
            .instrument(span)
            .await
            .map(tonic::Response::into_inner)
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?;
        map_prepare_result(&result, "restore_snapshot", volume_id)
    }

    /// Delete a volume snapshot (legacy authority path). The in-band stord
    /// result is inspected like [`Self::restore_snapshot`] (#980): a refusal
    /// must not be acked `ok`, or the control plane hides a snapshot that
    /// still exists. `NOT_FOUND` is a failure too, not idempotent success:
    /// at the stord level it means the session is missing (no backend delete
    /// path returns `NOT_FOUND`), so keeping the retry marker on any non-`ok`
    /// result is correct.
    pub async fn delete_snapshot(
        &mut self,
        volume_id: &str,
        snapshot_name: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let req = DeleteSnapshotRequest {
            meta: Some(chv_stord_api::chv_stord_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            volume_id: volume_id.to_string(),
            snapshot_name: snapshot_name.to_string(),
            // Legacy wire behavior is unchanged: idempotent, session-based.
            require_detached: false,
            require_exists: false,
            expected_generation: 0,
        };
        let span =
            tracing::info_span!("delete_snapshot", operation_id = operation_id.unwrap_or(""));
        let result = self
            .client_for(StordMethod::DeleteSnapshot)
            .delete_snapshot(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map(tonic::Response::into_inner)
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?;
        map_prepare_result(&result, "delete_snapshot", volume_id)
    }

    /// Core-managed destructive delete with an atomic detached fence and
    /// operation-scoped idempotency. The legacy [`Self::delete_snapshot`]
    /// remains the non-Core path.
    pub async fn delete_snapshot_core(
        &mut self,
        volume_id: &str,
        snapshot_name: &str,
        operation_id: &str,
        expected_generation: u64,
    ) -> Result<(), ChvError> {
        if operation_id.is_empty() {
            return Err(ChvError::InvalidArgument {
                field: "operation_id".to_string(),
                reason: "Core snapshot deletion requires an operation id".to_string(),
            });
        }
        if expected_generation == 0 {
            return Err(ChvError::InvalidArgument {
                field: "expected_generation".to_string(),
                reason: "Core snapshot deletion requires a positive expected_generation"
                    .to_string(),
            });
        }
        let req = DeleteSnapshotRequest {
            meta: Some(chv_stord_api::chv_stord_api::Meta {
                operation_id: operation_id.to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            volume_id: volume_id.to_string(),
            snapshot_name: snapshot_name.to_string(),
            require_detached: true,
            require_exists: true,
            expected_generation,
        };
        let span = tracing::info_span!("delete_snapshot_core", operation_id);
        let result = self
            .client_for(StordMethod::DeleteSnapshot)
            .delete_snapshot(with_operation_id(req, Some(operation_id)))
            .instrument(span)
            .await
            .map(tonic::Response::into_inner)
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?;
        map_prepare_result(&result, "delete_snapshot", volume_id)
    }

    /// Read-only snapshot existence proof used by Core-managed deletion.
    ///
    /// `require_detached` is the Core safety contract: stord refuses to
    /// resolve through any open session instead of letting a caller delete
    /// through an attached volume's handle. A missing artifact is a
    /// successful observation (`Ok(false)`); an ambiguous or unsupported
    /// resolution stays a typed error and is never flattened to absence.
    pub async fn stat_snapshot(
        &mut self,
        volume_id: &str,
        snapshot_name: &str,
        require_detached: bool,
        operation_id: Option<&str>,
    ) -> Result<bool, ChvError> {
        let req = StatSnapshotRequest {
            meta: Some(chv_stord_api::chv_stord_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            volume_id: volume_id.to_string(),
            snapshot_name: snapshot_name.to_string(),
            require_detached,
        };
        let span = tracing::info_span!("stat_snapshot", operation_id = operation_id.unwrap_or(""));
        let response = self
            .client_for(StordMethod::StatSnapshot)
            .stat_snapshot(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map(tonic::Response::into_inner)
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?;
        let Some(result) = response.result.as_ref() else {
            return Err(ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: "stat_snapshot returned no result meta".to_string(),
            });
        };
        map_prepare_result(result, "stat_snapshot", volume_id)?;
        Ok(response.exists)
    }

    /// Trigger disk pre-copy migration for a volume to a remote stord peer.
    ///
    /// Returns the migration_id assigned by the local stord.
    pub async fn trigger_disk_migration(
        &mut self,
        volume_id: &str,
        attachment_handle: &str,
        dest_endpoint: &str,
        migration_authorization: &str,
        pause_first: bool,
        operation_id: Option<&str>,
    ) -> Result<String, ChvError> {
        let req = TriggerDiskMigrationRequest {
            meta: Some(chv_stord_api::chv_stord_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            volume_id: volume_id.to_string(),
            attachment_handle: attachment_handle.to_string(),
            dest_endpoint: dest_endpoint.to_string(),
            pause_first,
            migration_authorization: migration_authorization.to_string(),
        };
        let span = tracing::info_span!(
            "trigger_disk_migration",
            volume_id = %volume_id,
            dest_endpoint = %dest_endpoint,
            operation_id = operation_id.unwrap_or("")
        );
        let resp = self
            .client_for(StordMethod::TriggerDiskMigration)
            .trigger_disk_migration(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| match e.code() {
                // Destination admission is a transient, retryable capacity
                // signal. Keep it distinct from a transport/backend failure
                // so the migration loop can back off and retry the trigger
                // without consuming the (still unused) authorization token.
                tonic::Code::ResourceExhausted => ChvError::ResourceExhausted {
                    reason: e.message().to_string(),
                },
                _ => ChvError::BackendUnavailable {
                    backend: "stord".to_string(),
                    reason: e.to_string(),
                },
            })?
            .into_inner();
        if let Some(ref result) = resp.result {
            if !result.status.eq_ignore_ascii_case("ok") {
                return Err(ChvError::BackendUnavailable {
                    backend: "stord".to_string(),
                    reason: format!(
                        "trigger_disk_migration failed: {} ({})",
                        result.human_summary, result.error_code
                    ),
                });
            }
        }
        // Issue #582 (T=0 skew guard): an older stord predating the
        // `pause_first` request field drops it (proto3 unknown fields)
        // and silently runs the DEFAULT mode — the stop-the-world
        // mode the operator opted into is ignored, and the migration
        // proceeds live against a running VM. The response echoes the
        // mode the stord will actually run; a missing echo on a
        // pause-first request means version skew. Fail closed rather
        // than run a different mode than the one that was requested.
        if pause_first && !resp.pause_first {
            return Err(ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: "pause_first migration requested but stord did not \
                         echo the mode back — stord version skew (stord \
                         predates the pause-first contract); refusing to \
                         migrate without VM-pause coordination"
                    .to_string(),
            });
        }
        Ok(resp.migration_id)
    }

    /// Query the status of an active disk migration from the local stord.
    pub async fn get_disk_migration_status(
        &mut self,
        migration_id: &str,
    ) -> Result<chv_stord_api::chv_stord_api::GetDiskMigrationStatusResponse, ChvError> {
        let req = GetDiskMigrationStatusRequest {
            migration_id: migration_id.to_string(),
        };
        let span = tracing::info_span!("get_disk_migration_status", migration_id = %migration_id);
        let resp = self
            .client_for(StordMethod::GetDiskMigrationStatus)
            .get_disk_migration_status(req)
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        Ok(resp)
    }

    /// Resume a disk migration after the VM has been paused (or unpaused).
    pub async fn resume_disk_migration(
        &mut self,
        migration_id: &str,
        vm_paused: bool,
    ) -> Result<(), ChvError> {
        let req = ResumeDiskMigrationRequest {
            migration_id: migration_id.to_string(),
            vm_paused,
        };
        let span = tracing::info_span!(
            "resume_disk_migration",
            migration_id = %migration_id,
            vm_paused = vm_paused
        );
        let resp = self
            .client_for(StordMethod::ResumeDiskMigration)
            .resume_disk_migration(req)
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        if let Some(ref result) = resp.result {
            if !result.status.eq_ignore_ascii_case("ok") {
                return Err(ChvError::BackendUnavailable {
                    backend: "stord".to_string(),
                    reason: format!(
                        "resume_disk_migration failed: {} ({})",
                        result.human_summary, result.error_code
                    ),
                });
            }
        }
        Ok(())
    }

    pub async fn set_device_policy(
        &mut self,
        volume_id: &str,
        policy: DevicePolicy,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let req = SetDevicePolicyRequest {
            meta: Some(chv_stord_api::chv_stord_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            volume_id: volume_id.to_string(),
            policy: Some(policy),
        };
        let span = tracing::info_span!(
            "set_device_policy",
            operation_id = operation_id.unwrap_or("")
        );
        self.client_for(StordMethod::SetDevicePolicy)
            .set_device_policy(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::BackendUnavailable {
                backend: "stord".to_string(),
                reason: e.to_string(),
            })?;
        Ok(())
    }
}

pub struct NwdClient {
    inner: NetworkServiceClient<Channel>,
    socket_path: std::path::PathBuf,
}

impl NwdClient {
    pub async fn connect(socket_path: &Path) -> Result<Self, ChvError> {
        let path = socket_path.to_path_buf();
        let channel = Endpoint::try_from("http://[::]:50051")
            .map_err(|e| ChvError::InvalidArgument {
                field: "nwd_socket".to_string(),
                reason: e.to_string(),
            })?
            .timeout(std::time::Duration::from_secs(30))
            .connect_timeout(std::time::Duration::from_secs(5))
            .connect_with_connector(service_fn(move |_: Uri| {
                let p = path.clone();
                async move {
                    let stream = UnixStream::connect(p).await?;
                    Ok::<_, std::io::Error>(hyper_util::rt::tokio::TokioIo::new(stream))
                }
            }))
            .await
            .map_err(|e| ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: e.to_string(),
            })?;
        Ok(Self {
            inner: NetworkServiceClient::new(channel),
            socket_path: socket_path.to_path_buf(),
        })
    }

    /// The Unix socket this client connected to. Used by the cancellation-safe
    /// prepared-volume guard to reconnect for cleanup after a dropped future.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub async fn health_probe(&mut self) -> Result<bool, ChvError> {
        let span = tracing::info_span!("nwd_health_probe");
        let _ = self
            .inner
            .list_namespace_state(ListNamespaceStateRequest {})
            .instrument(span)
            .await
            .map_err(|e| ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: e.to_string(),
            })?;
        Ok(true)
    }

    pub async fn ensure_network_topology(
        &mut self,
        network_id: &str,
        bridge_name: &str,
        subnet_cidr: &str,
        gateway_ip: &str,
        l2: Option<&chv_hypervisor_api::resources::NetworkL2Spec>,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let req = EnsureNetworkTopologyRequest {
            meta: Some(chv_nwd_api::chv_nwd_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            topology: Some(chv_nwd_api::chv_nwd_api::TopologySpec {
                network_id: network_id.to_string(),
                tenant_id: "".to_string(),
                bridge_name: bridge_name.to_string(),
                namespace_name: format!("ns-{}", network_id),
                subnet_cidr: subnet_cidr.to_string(),
                gateway_ip: gateway_ip.to_string(),
                options: std::collections::HashMap::new(),
                vni: 0,
                vtep_endpoints: vec![],
                overlay_type: 0,
                fabric: None,
                vlan_id: l2.and_then(|l2| l2.vlan_id),
                uplink_iface: l2
                    .and_then(|l2| l2.uplink_iface.clone())
                    .unwrap_or_default(),
                l2_segment_id: l2
                    .and_then(|l2| l2.l2_segment_id.clone())
                    .unwrap_or_default(),
                mtu: l2.and_then(|l2| l2.mtu).unwrap_or(0),
                dhcp_mode: l2.and_then(|l2| l2.dhcp_mode.clone()).unwrap_or_default(),
                migratable: l2.is_some_and(|l2| l2.migratable),
                role: l2.and_then(|l2| l2.role.clone()).unwrap_or_default(),
                // Ownership is nwd-local and never asserted by the agent.
                vlan_device_owned: false,
            }),
        };
        let span = tracing::info_span!(
            "ensure_network_topology",
            operation_id = operation_id.unwrap_or("")
        );
        let resp = self
            .inner
            .ensure_network_topology(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        if !resp.status.eq_ignore_ascii_case("ok") {
            return Err(ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: format!(
                    "ensure_network_topology failed: {} ({})",
                    resp.human_summary, resp.error_code
                ),
            });
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn attach_vm_nic(
        &mut self,
        nic_id: &str,
        vm_id: &str,
        network_id: &str,
        mac_address: &str,
        ip_address: &str,
        replace_mac_address: &str,
        multi_queue: bool,
        operation_id: Option<&str>,
    ) -> Result<chv_hypervisor_api::resources::VmNicAttachResult, ChvError> {
        let req = AttachVmNicRequest {
            meta: Some(chv_nwd_api::chv_nwd_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            nic: Some(chv_nwd_api::chv_nwd_api::NicSpec {
                nic_id: nic_id.to_string(),
                vm_id: vm_id.to_string(),
                network_id: network_id.to_string(),
                mac_address: mac_address.to_string(),
                tap_name: "".to_string(),
                ip_address: ip_address.to_string(),
            }),
            replace_mac_address: replace_mac_address.to_string(),
            multi_queue,
        };
        let span = tracing::info_span!("attach_vm_nic", operation_id = operation_id.unwrap_or(""));
        let resp = self
            .inner
            .attach_vm_nic(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        if let Some(ref result) = resp.result {
            if !result.status.eq_ignore_ascii_case("ok") {
                return Err(ChvError::NetworkUnavailable {
                    resource: "nwd".to_string(),
                    reason: format!(
                        "attach_vm_nic failed: {} ({})",
                        result.human_summary, result.error_code
                    ),
                });
            }
        }
        if resp.tap_handle.is_empty() {
            return Err(ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: "attach_vm_nic returned empty tap_handle".to_string(),
            });
        }
        Ok(chv_hypervisor_api::resources::VmNicAttachResult {
            namespace_handle: resp.namespace_handle,
            tap_handle: resp.tap_handle,
            tap_created: resp.tap_created,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn expose_service(
        &mut self,
        network_id: &str,
        exposure_id: &str,
        protocol: &str,
        external_port: u32,
        target_ip: &str,
        target_port: u32,
        mode: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let req = ExposeServiceRequest {
            meta: Some(chv_nwd_api::chv_nwd_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            exposure: Some(chv_nwd_api::chv_nwd_api::ExposureSpec {
                network_id: network_id.to_string(),
                exposure_id: exposure_id.to_string(),
                protocol: protocol.to_string(),
                external_port,
                target_ip: target_ip.to_string(),
                target_port,
                mode: mode.to_string(),
            }),
        };
        let span = tracing::info_span!("expose_service", operation_id = operation_id.unwrap_or(""));
        self.inner
            .expose_service(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: e.to_string(),
            })?;
        Ok(())
    }

    pub async fn withdraw_service_exposure(
        &mut self,
        exposure_id: &str,
        network_id: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let req = WithdrawServiceExposureRequest {
            meta: Some(chv_nwd_api::chv_nwd_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            exposure_id: exposure_id.to_string(),
            network_id: network_id.to_string(),
        };
        let span = tracing::info_span!(
            "withdraw_service_exposure",
            operation_id = operation_id.unwrap_or("")
        );
        self.inner
            .withdraw_service_exposure(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: e.to_string(),
            })?;
        Ok(())
    }

    pub async fn list_namespace_state(
        &mut self,
    ) -> Result<chv_nwd_api::chv_nwd_api::ListNamespaceStateResponse, ChvError> {
        let span = tracing::info_span!("list_namespace_state");
        let resp = self
            .inner
            .list_namespace_state(ListNamespaceStateRequest {})
            .instrument(span)
            .await
            .map_err(|e| ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        Ok(resp)
    }

    pub async fn delete_network_topology(
        &mut self,
        network_id: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let req = DeleteNetworkTopologyRequest {
            meta: Some(chv_nwd_api::chv_nwd_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            network_id: network_id.to_string(),
        };
        let span = tracing::info_span!(
            "delete_network_topology",
            operation_id = operation_id.unwrap_or("")
        );
        self.inner
            .delete_network_topology(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: e.to_string(),
            })?;
        Ok(())
    }

    pub async fn set_firewall_policy(
        &mut self,
        network_id: &str,
        policy_version: &str,
        policy_json: Vec<u8>,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        // Deliberately UNCHECKED (byte-identical to its pre-#355
        // behavior): nwd's semantic err_result is dropped here. The
        // attach path depends on this shape; the #355 carrier uses the
        // checked variant below.
        self.set_firewall_policy_response(network_id, policy_version, policy_json, operation_id)
            .await?;
        Ok(())
    }

    /// #355 (PR 1): the checked variant of [`set_firewall_policy`] —
    /// nwd reports SEMANTIC failures (unknown topology `NotFound`,
    /// engine/command failure, vocabulary rejection) as a gRPC `Ok`
    /// wrapping an `err_result`, so a caller that only maps the
    /// transport error acks a false success when the apply was
    /// refused. This variant inspects the inner result status, the
    /// `ensure_network_topology` discipline. The #355 policy carrier
    /// uses it; the attach path keeps the unchecked variant
    /// byte-identically (its swallow is a pre-existing, separately
    /// tracked gap — changing it is not this PR's zero-behavior-change
    /// contract).
    pub async fn set_firewall_policy_checked(
        &mut self,
        network_id: &str,
        policy_version: &str,
        policy_json: Vec<u8>,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let resp = self
            .set_firewall_policy_response(network_id, policy_version, policy_json, operation_id)
            .await?
            .into_inner();
        if !resp.status.eq_ignore_ascii_case("ok") {
            return Err(ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: format!(
                    "set_firewall_policy failed: {} ({})",
                    resp.human_summary, resp.error_code
                ),
            });
        }
        Ok(())
    }

    /// The raw-response core both firewall-policy variants share.
    async fn set_firewall_policy_response(
        &mut self,
        network_id: &str,
        policy_version: &str,
        policy_json: Vec<u8>,
        operation_id: Option<&str>,
    ) -> Result<tonic::Response<chv_nwd_api::chv_nwd_api::Result>, ChvError> {
        let req = SetFirewallPolicyRequest {
            meta: Some(chv_nwd_api::chv_nwd_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            network_id: network_id.to_string(),
            policy: Some(chv_nwd_api::chv_nwd_api::FirewallPolicy {
                policy_version: policy_version.to_string(),
                policy_json,
            }),
        };
        let span = tracing::info_span!(
            "set_firewall_policy",
            operation_id = operation_id.unwrap_or("")
        );
        self.inner
            .set_firewall_policy(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: e.to_string(),
            })
    }

    pub async fn set_nat_policy(
        &mut self,
        network_id: &str,
        policy_version: &str,
        policy_json: Vec<u8>,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let req = SetNatPolicyRequest {
            meta: Some(chv_nwd_api::chv_nwd_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            network_id: network_id.to_string(),
            policy: Some(chv_nwd_api::chv_nwd_api::NatPolicy {
                policy_version: policy_version.to_string(),
                policy_json,
            }),
        };
        let span = tracing::info_span!("set_nat_policy", operation_id = operation_id.unwrap_or(""));
        self.inner
            .set_nat_policy(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: e.to_string(),
            })?;
        Ok(())
    }

    pub async fn detach_vm_nic(
        &mut self,
        nic_id: &str,
        vm_id: &str,
        network_id: &str,
        vm_mac: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.detach_vm_nic_with_tap_policy(nic_id, vm_id, network_id, vm_mac, false, operation_id)
            .await
    }

    /// Roll back a just-attached port while preserving a reused tap. See
    /// `DetachVmNicRequest.preserve_tap`.
    #[allow(clippy::too_many_arguments)]
    pub async fn detach_vm_nic_preserving_tap(
        &mut self,
        nic_id: &str,
        vm_id: &str,
        network_id: &str,
        vm_mac: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.detach_vm_nic_with_tap_policy(nic_id, vm_id, network_id, vm_mac, true, operation_id)
            .await
    }

    async fn detach_vm_nic_with_tap_policy(
        &mut self,
        nic_id: &str,
        vm_id: &str,
        network_id: &str,
        vm_mac: &str,
        preserve_tap: bool,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let req = DetachVmNicRequest {
            meta: Some(chv_nwd_api::chv_nwd_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            nic_id: nic_id.to_string(),
            vm_id: vm_id.to_string(),
            network_id: network_id.to_string(),
            vm_mac: vm_mac.to_string(),
            preserve_tap,
        };
        let span = tracing::info_span!("detach_vm_nic", operation_id = operation_id.unwrap_or(""));
        let result = self
            .inner
            .detach_vm_nic(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        if !result.status.eq_ignore_ascii_case("ok") && !result.status.is_empty() {
            return Err(ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: format!(
                    "detach_vm_nic failed: {} ({})",
                    result.human_summary, result.error_code
                ),
            });
        }
        Ok(())
    }

    pub async fn get_network_health(
        &mut self,
        network_id: &str,
    ) -> Result<chv_nwd_api::chv_nwd_api::NetworkHealthResponse, ChvError> {
        let req = NetworkHealthRequest {
            network_id: network_id.to_string(),
        };
        let span = tracing::info_span!("get_network_health");
        let resp = self
            .inner
            .get_network_health(req)
            .instrument(span)
            .await
            .map_err(|e| ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        Ok(resp)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn ensure_dhcp_scope(
        &mut self,
        network_id: &str,
        cidr: &str,
        range_start: &str,
        range_end: &str,
        dns_servers: Vec<String>,
        mtu: u32,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        // Option 26 is single-sourced in nwd from the network's effective
        // MTU: forward 0 as unspecified so nwd resolves the topology/fabric
        // MTU instead of this client hardcoding a historical default.
        let req = EnsureDhcpScopeRequest {
            meta: Some(chv_nwd_api::chv_nwd_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            scope: Some(DhcpScope {
                network_id: network_id.to_string(),
                cidr: cidr.to_string(),
                range_start: range_start.to_string(),
                range_end: range_end.to_string(),
                dns_servers,
                mtu,
            }),
        };
        let span = tracing::info_span!(
            "ensure_dhcp_scope",
            operation_id = operation_id.unwrap_or("")
        );
        let resp = self
            .inner
            .ensure_dhcp_scope(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        if !resp.status.eq_ignore_ascii_case("ok") {
            return Err(ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: format!(
                    "ensure_dhcp_scope failed: {} ({})",
                    resp.human_summary, resp.error_code
                ),
            });
        }
        Ok(())
    }

    pub async fn ensure_dns_scope(
        &mut self,
        network_id: &str,
        forwarders: Vec<String>,
        static_records: std::collections::HashMap<String, String>,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let req = EnsureDnsScopeRequest {
            meta: Some(chv_nwd_api::chv_nwd_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            scope: Some(DnsScope {
                network_id: network_id.to_string(),
                forwarders,
                static_records,
            }),
        };
        let span = tracing::info_span!(
            "ensure_dns_scope",
            operation_id = operation_id.unwrap_or("")
        );
        let resp = self
            .inner
            .ensure_dns_scope(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        if !resp.status.eq_ignore_ascii_case("ok") {
            return Err(ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: format!(
                    "ensure_dns_scope failed: {} ({})",
                    resp.human_summary, resp.error_code
                ),
            });
        }
        Ok(())
    }

    pub async fn get_fabric_identity(&mut self) -> Result<(String, u32), ChvError> {
        let req = chv_nwd_api::chv_nwd_api::GetFabricIdentityRequest {};
        let span = tracing::info_span!("get_fabric_identity");
        let resp = self
            .inner
            .get_fabric_identity(req)
            .instrument(span)
            .await
            .map_err(|e| ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        if let Some(ref result) = resp.result {
            if !result.status.eq_ignore_ascii_case("ok") && !result.status.is_empty() {
                return Err(ChvError::NetworkUnavailable {
                    resource: "nwd".to_string(),
                    reason: format!(
                        "get_fabric_identity failed: {} ({})",
                        result.human_summary, result.error_code
                    ),
                });
            }
        }
        Ok((resp.public_key, resp.underlay_mtu))
    }

    pub async fn update_overlay(
        &mut self,
        network_id: &str,
        vni: u32,
        vtep_endpoints: Vec<chv_nwd_api::chv_nwd_api::VtepEndpoint>,
        fdb_entries: Vec<chv_nwd_api::chv_nwd_api::FdbEntry>,
        fabric: Option<chv_nwd_api::chv_nwd_api::FabricPlan>,
        operation_id: Option<&str>,
    ) -> Result<u32, ChvError> {
        let req = UpdateOverlayRequest {
            network_id: network_id.to_string(),
            vni,
            vtep_endpoints,
            fdb_entries,
            fabric,
        };
        let span = tracing::info_span!("update_overlay", operation_id = operation_id.unwrap_or(""));
        let resp = self
            .inner
            .update_overlay(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        if let Some(ref result) = resp.result {
            if !result.status.eq_ignore_ascii_case("ok") {
                return Err(ChvError::NetworkUnavailable {
                    resource: "nwd".to_string(),
                    reason: format!(
                        "update_overlay failed: {} ({})",
                        result.human_summary, result.error_code
                    ),
                });
            }
        }
        Ok(resp.effective_tenant_mtu)
    }

    pub async fn send_gratuitous_arp(
        &mut self,
        network_id: &str,
        vm_ip: &str,
        bridge_name: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let req = SendGratuitousArpRequest {
            meta: Some(chv_nwd_api::chv_nwd_api::Meta {
                operation_id: operation_id.unwrap_or("").to_string(),
                request_unix_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
            }),
            network_id: network_id.to_string(),
            vm_ip: vm_ip.to_string(),
            bridge_name: bridge_name.to_string(),
        };
        let span = tracing::info_span!(
            "send_gratuitous_arp",
            operation_id = operation_id.unwrap_or("")
        );
        let resp = self
            .inner
            .send_gratuitous_arp(with_operation_id(req, operation_id))
            .instrument(span)
            .await
            .map_err(|e| ChvError::NetworkUnavailable {
                resource: "nwd".to_string(),
                reason: e.to_string(),
            })?
            .into_inner();
        if let Some(ref result) = resp.result {
            if !result.status.eq_ignore_ascii_case("ok") {
                return Err(ChvError::NetworkUnavailable {
                    resource: "nwd".to_string(),
                    reason: format!(
                        "send_gratuitous_arp failed: {} ({})",
                        result.human_summary, result.error_code
                    ),
                });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod fabric_test_support {
    //! Shared fabric-aware NWD mock for agent tests: serves
    //! `GetFabricIdentity` with a fixed identity and records the fabric
    //! plan of every `UpdateOverlay` call. All other RPCs (and the
    //! identity RPC when `identity_error` is set) fail like an unhealthy
    //! nwd, exercising the callers' best-effort paths.

    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;
    use std::sync::{Arc, Mutex};
    use tonic::{Request, Response, Status};

    #[derive(Default)]
    pub(crate) struct FabricNwdCalls {
        pub overlay_fabrics: Mutex<Vec<chv_nwd_api::chv_nwd_api::FabricPlan>>,
        /// Test hook to simulate a missing/invalid/mismatched
        /// `UpdateOverlayResponse.effective_tenant_mtu`.
        pub effective_tenant_mtu_override: Mutex<Option<u32>>,
    }

    pub(crate) struct MockFabricNwd {
        pub calls: Arc<FabricNwdCalls>,
        pub public_key: String,
        pub underlay_mtu: u32,
        /// When true, `GetFabricIdentity` answers with an in-band error
        /// result instead of an identity.
        pub identity_error: bool,
    }

    fn ok_result() -> chv_nwd_api::chv_nwd_api::Result {
        chv_nwd_api::chv_nwd_api::Result {
            status: "ok".to_string(),
            error_code: String::new(),
            human_summary: String::new(),
        }
    }

    #[tonic::async_trait]
    impl NetworkService for MockFabricNwd {
        async fn get_fabric_identity(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::GetFabricIdentityRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::FabricIdentityResponse>, Status> {
            if self.identity_error {
                return Ok(Response::new(
                    chv_nwd_api::chv_nwd_api::FabricIdentityResponse {
                        result: Some(chv_nwd_api::chv_nwd_api::Result {
                            status: "error".to_string(),
                            error_code: "FABRIC_DISABLED".to_string(),
                            human_summary: "fabric disabled".to_string(),
                        }),
                        public_key: String::new(),
                        underlay_mtu: 0,
                    },
                ));
            }
            Ok(Response::new(
                chv_nwd_api::chv_nwd_api::FabricIdentityResponse {
                    result: Some(ok_result()),
                    public_key: self.public_key.clone(),
                    underlay_mtu: self.underlay_mtu,
                },
            ))
        }

        async fn update_overlay(
            &self,
            req: Request<chv_nwd_api::chv_nwd_api::UpdateOverlayRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::UpdateOverlayResponse>, Status> {
            let inner = req.into_inner();
            let derived_effective_mtu = inner
                .fabric
                .as_ref()
                .map(|plan| {
                    if plan.tenant_mtu == 0 {
                        1380
                    } else {
                        plan.tenant_mtu
                    }
                })
                .unwrap_or(0);
            let effective_tenant_mtu = self
                .calls
                .effective_tenant_mtu_override
                .lock()
                .unwrap()
                .unwrap_or(derived_effective_mtu);
            self.calls
                .overlay_fabrics
                .lock()
                .unwrap()
                .push(inner.fabric.unwrap_or_default());
            Ok(Response::new(
                chv_nwd_api::chv_nwd_api::UpdateOverlayResponse {
                    result: Some(ok_result()),
                    effective_tenant_mtu,
                },
            ))
        }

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

        async fn send_gratuitous_arp(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::SendGratuitousArpRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::SendGratuitousArpResponse>, Status> {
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;
    use chv_stord_api::chv_stord_api::storage_service_server::StorageService;
    use tonic::{Request, Response, Status};

    #[test]
    fn map_prepare_result_preserves_snapshot_contract_codes() {
        // E04: the Core executor's `Unsupported` / `Conflict` / capacity
        // mapping depends on the typed variant, so the in-band stord contract
        // code must survive the client seam. A non-OK code we do not know is
        // still a failure (never a silent success).
        let result = |status: &str, code: &str| chv_stord_api::chv_stord_api::Result {
            status: status.to_string(),
            error_code: code.to_string(),
            human_summary: "backend said no".to_string(),
        };
        for ok in ["ok", "OK", "0", ""] {
            assert!(
                map_prepare_result(&result(ok, ""), "prepare_snapshot", "vol-a").is_ok(),
                "status {ok:?} must be a success"
            );
        }
        // #981: every code stord can emit today maps explicitly. Keep this
        // table exhaustive so a new stord code cannot silently inherit the
        // fail-closed `unmapped` arm without a deliberate decision here.
        // `RESOURCE_EXHAUSTED` (#939) keeps the capacity class; a copy-time
        // ENOSPC must never flatten into a backend outage.
        // `BACKEND_UNAVAILABLE` and `IO_ERROR` are the two retryable
        // allowlist entries, so they must stay a transport-class
        // `BackendUnavailable` (no in-band `Failed` ack). Every other code
        // here must remain a terminal `InvalidArgument` unless explicitly
        // reclassified.
        for (code, expected) in [
            (
                ErrorCode::SNAPSHOT_UNSUPPORTED_BACKEND,
                "SnapshotUnsupportedBackend",
            ),
            (ErrorCode::SNAPSHOT_IN_USE, "SnapshotInUse"),
            (ErrorCode::VOLUME_IN_USE, "VolumeInUse"),
            (ErrorCode::CLONE_CAPACITY, "CloneCapacity"),
            (ErrorCode::RESOURCE_EXHAUSTED, "ResourceExhausted"),
            (ErrorCode::INVALID_ARGUMENT, "InvalidArgument"),
            (ErrorCode::NOT_FOUND, "NotFound"),
            (ErrorCode::OUTCOME_UNKNOWN, "OutcomeUnknown"),
            (ErrorCode::BACKEND_UNAVAILABLE, "BackendUnavailable"),
            (ErrorCode::IO, "BackendUnavailable"),
        ] {
            let mapped = map_prepare_result(&result("error", code), "prepare_snapshot", "vol-a")
                .expect_err("a non-OK stord result is never a success");
            let variant = match &mapped {
                ChvError::SnapshotUnsupportedBackend { .. } => "SnapshotUnsupportedBackend",
                ChvError::SnapshotInUse { .. } => "SnapshotInUse",
                ChvError::VolumeInUse { .. } => "VolumeInUse",
                ChvError::CloneCapacity { .. } => "CloneCapacity",
                ChvError::ResourceExhausted { .. } => "ResourceExhausted",
                ChvError::InvalidArgument { .. } => "InvalidArgument",
                ChvError::NotFound { .. } => "NotFound",
                ChvError::OutcomeUnknown { .. } => "OutcomeUnknown",
                ChvError::BackendUnavailable { .. } => "BackendUnavailable",
                other => panic!("stord code {code} mapped to an unexpected variant: {other:?}"),
            };
            assert_eq!(
                variant, expected,
                "stord code {code} must map to {expected}: {mapped:?}"
            );
        }
        // #981: `IO_ERROR` is the second retryable allowlist entry (the
        // LVM/Ceph spawn/read/write class). Pin the public error code the
        // transport path observes: `BACKEND_UNAVAILABLE`, with the raw stord
        // code still in the reason, so `typed_refusal_meta` leaves it as a
        // gRPC status instead of an in-band FAILED ack.
        let io = map_prepare_result(&result("error", ErrorCode::IO), "prepare_snapshot", "vol-a")
            .expect_err("a non-OK stord result is never a success");
        assert!(
            matches!(io, ChvError::BackendUnavailable { .. }),
            "IO_ERROR must keep the transport/retry class: {io:?}"
        );
        assert_eq!(
            io.error_code(),
            ErrorCode::BACKEND_UNAVAILABLE,
            "IO_ERROR must not terminalise as INVALID_ARGUMENT"
        );
        assert!(
            io.to_string().contains(ErrorCode::IO),
            "the raw stord code must ride the reason: {io}"
        );
        // #980 review: stord's in-band `NOT_FOUND` carries its own Display
        // text, which names the real missing resource. Relaying it must not
        // degrade to "not found: volume <id>" for a missing session or a
        // missing snapshot artifact. The summary is built through the
        // producer's own Display so a `chv-errors` change fails this suite.
        for (resource, id) in [
            ("session", "vol-a"),
            ("snapshot", "/run/chv/vol-a-snap-1.img"),
        ] {
            let not_found = chv_stord_api::chv_stord_api::Result {
                status: "error".to_string(),
                error_code: ErrorCode::NOT_FOUND.to_string(),
                human_summary: ChvError::NotFound {
                    resource: resource.to_string(),
                    id: id.to_string(),
                }
                .to_string(),
            };
            match map_prepare_result(&not_found, "delete_snapshot", "vol-a") {
                Err(ChvError::NotFound {
                    resource: got_resource,
                    id: got_id,
                }) => {
                    assert_eq!(got_resource, resource);
                    assert_eq!(got_id, id);
                }
                other => panic!("expected NotFound, got {other:?}"),
            }
        }
        // #981: an unmapped code fails closed toward a terminal in-band
        // `Failed` instead of the transport-retry path. The raw code and the
        // stord summary must survive in the reason so an operator can see
        // what the backend actually reported.
        match map_prepare_result(&result("error", "NEW_CODE"), "prepare_clone", "vol-a") {
            Err(ChvError::InvalidArgument { field, reason }) => {
                assert_eq!(field, "stord prepare_clone");
                assert!(
                    reason.contains("NEW_CODE"),
                    "the raw stord code must ride the reason: {reason:?}"
                );
                assert!(
                    reason.contains("backend said no"),
                    "the stord summary must ride the reason: {reason:?}"
                );
            }
            other => {
                panic!("an unmapped stord code must be a deterministic InvalidArgument: {other:?}")
            }
        }
        // The same code through the public error class: the CP journals this
        // code, so it must be INVALID_ARGUMENT (not BACKEND_UNAVAILABLE).
        assert_eq!(
            map_prepare_result(&result("error", "NEW_CODE"), "prepare_clone", "vol-a")
                .expect_err("unmapped code is a failure")
                .error_code(),
            ErrorCode::INVALID_ARGUMENT
        );
    }

    #[test]
    fn map_prepare_result_outcome_unknown_is_ambiguous_and_bounded() {
        let summary = format!(
            "outcome unknown for resize volume operation op-online:{} storage carrier resize was applied\n\u{0007}but recording the committed mutation claim failed: {}",
            "\u{0000}",
            "detail ".repeat(400)
        );
        let result = chv_stord_api::chv_stord_api::Result {
            status: "error".to_string(),
            error_code: ErrorCode::OUTCOME_UNKNOWN.to_string(),
            human_summary: summary,
        };
        let mapped = map_prepare_result(&result, "resize_volume", "vol-online-1")
            .expect_err("OUTCOME_UNKNOWN is never a success");
        assert_ne!(
            mapped.error_code(),
            ErrorCode::INVALID_ARGUMENT,
            "post-side-effect ambiguous outcome must not terminalize as INVALID_ARGUMENT"
        );
        assert_eq!(mapped.error_code(), ErrorCode::OUTCOME_UNKNOWN);
        match &mapped {
            ChvError::OutcomeUnknown { operation, reason } => {
                assert_eq!(operation, "stord resize_volume");
                assert!(
                    reason.contains("vol-online-1"),
                    "reason must name the affected volume: {reason:?}"
                );
                assert!(
                    reason.contains("OUTCOME_UNKNOWN"),
                    "reason must preserve the truthful stord code: {reason:?}"
                );
                assert!(
                    reason.contains("...<truncated>"),
                    "oversized summary must be bounded: {} chars",
                    reason.chars().count()
                );
                assert!(
                    !reason.chars().any(char::is_control),
                    "control characters must be sanitized: {reason:?}"
                );
                assert!(
                    reason.chars().count() < 700,
                    "bounded diagnostic must not grow without bound: {} chars",
                    reason.chars().count()
                );
            }
            ChvError::InvalidArgument { .. } => {
                panic!("OUTCOME_UNKNOWN must not map to InvalidArgument: {mapped:?}")
            }
            other => panic!("expected OutcomeUnknown, got {other:?}"),
        }
    }

    /// #980 review: `stord_not_found_error` only trusts the summary shape
    /// stord actually emits (`ChvError::NotFound`'s Display). Anything else
    /// names `stord` as the source rather than inventing a missing volume.
    #[test]
    fn stord_not_found_error_preserves_identity_and_never_fabricates_volume() {
        // The parser is pinned to the producer's own Display, not a copied
        // literal: a `chv-errors` format change fails here.
        let session = ChvError::NotFound {
            resource: "session".to_string(),
            id: "vol-a".to_string(),
        };
        let snapshot = ChvError::NotFound {
            resource: "snapshot".to_string(),
            id: "/run/chv/vol-1-snap.img".to_string(),
        };
        for (error, resource, id) in [
            (&session, "session", "vol-a"),
            (&snapshot, "snapshot", "/run/chv/vol-1-snap.img"),
        ] {
            match stord_not_found_error(&error.to_string(), "vol-fallback") {
                ChvError::NotFound {
                    resource: got_resource,
                    id: got_id,
                } => {
                    assert_eq!(got_resource, resource);
                    assert_eq!(got_id, id);
                }
                other => panic!("expected NotFound, got {other:?}"),
            }
        }

        // Fallbacks: the summary is not the shape stord emits, so the error
        // must not claim a missing volume.
        for (summary, expected_id) in [
            ("", "vol-fallback"),
            ("session not found", "session not found"),
            // No id part after the resource.
            ("not found: session", "not found: session"),
            // Empty id part.
            ("not found: session ", "not found: session "),
        ] {
            match stord_not_found_error(summary, "vol-fallback") {
                ChvError::NotFound { resource, id } => {
                    assert_eq!(
                        resource, "stord",
                        "fallback must not fabricate a volume identity: {summary:?}"
                    );
                    assert_eq!(id, expected_id);
                }
                other => panic!("expected NotFound, got {other:?}"),
            }
        }

        // An id with spaces keeps everything after the first separator.
        match stord_not_found_error("not found: session vol a", "vol-fallback") {
            ChvError::NotFound { resource, id } => {
                assert_eq!(resource, "session");
                assert_eq!(id, "vol a");
            }
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    /// #978: the legacy authority's `prepare_snapshot`/`prepare_clone`
    /// wrappers must inspect stord's in-band result. Before this, a refused
    /// copy returned `Ok(())`, so the legacy handler acked `ok` and the
    /// control plane recorded the operation as `Succeeded` while no artifact
    /// existed.
    #[tokio::test]
    async fn legacy_prepare_wrappers_surface_in_band_refusals() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        let mock = MockStord {
            prepare_snapshot_refusal: Some((
                ErrorCode::SNAPSHOT_UNSUPPORTED_BACKEND.to_string(),
                "qcow2 source is not supported".to_string(),
            )),
            prepare_clone_refusal: Some((
                ErrorCode::CLONE_CAPACITY.to_string(),
                "destination is full".to_string(),
            )),
            ..Default::default()
        };
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        mock,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });

        let mut client = StordClient::connect(&socket).await.unwrap();

        let snapshot = client
            .prepare_snapshot("vol-1", "snap-1", Some("op-snapshot"))
            .await;
        assert!(
            matches!(snapshot, Err(ChvError::SnapshotUnsupportedBackend { .. })),
            "a stord snapshot refusal must not be a success: {snapshot:?}"
        );
        assert_eq!(
            snapshot.as_ref().unwrap_err().error_code(),
            ErrorCode::SNAPSHOT_UNSUPPORTED_BACKEND
        );

        let clone = client
            .prepare_clone("vol-1", "clone-1", Some("op-clone"))
            .await;
        assert!(
            matches!(clone, Err(ChvError::CloneCapacity { .. })),
            "a stord clone refusal must not be a success: {clone:?}"
        );
        assert_eq!(
            clone.as_ref().unwrap_err().error_code(),
            ErrorCode::CLONE_CAPACITY
        );
    }

    /// #980: the legacy authority's `restore_snapshot`/`delete_snapshot`
    /// wrappers must inspect stord's in-band result too. Before this, a
    /// refused restore/delete returned `Ok(())`, so the legacy handler acked
    /// `ok`, the control plane recorded the operation as `Succeeded`, and
    /// reconcile cleared the snapshot retry marker for work stord never did.
    #[tokio::test]
    async fn legacy_restore_and_delete_wrappers_surface_in_band_refusals() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        let delete_refusal = ChvError::NotFound {
            resource: "session".to_string(),
            id: "vol-1".to_string(),
        };
        let mock = MockStord {
            restore_snapshot_refusal: Some((
                ErrorCode::RESOURCE_EXHAUSTED.to_string(),
                "snapshot rollback ran out of space".to_string(),
            )),
            delete_snapshot_refusal: Some((
                ErrorCode::NOT_FOUND.to_string(),
                delete_refusal.to_string(),
            )),
            ..Default::default()
        };
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        mock,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });

        let mut client = StordClient::connect(&socket).await.unwrap();

        let restore = client
            .restore_snapshot("vol-1", "snap-1", Some("op-restore"))
            .await;
        assert!(
            matches!(restore, Err(ChvError::ResourceExhausted { .. })),
            "a stord restore refusal must not be a success: {restore:?}"
        );
        assert_eq!(
            restore.as_ref().unwrap_err().error_code(),
            ErrorCode::RESOURCE_EXHAUSTED
        );

        // #980: NOT_FOUND from `delete_snapshot` is a real refusal (stord
        // answers it when the volume has no session), not idempotent success.
        // Its identity must survive: a missing stord session is not a missing
        // volume.
        let delete = client
            .delete_snapshot("vol-1", "snap-1", Some("op-delete"))
            .await;
        match &delete {
            Err(ChvError::NotFound { resource, id }) => {
                assert_eq!(resource, "session");
                assert_eq!(id, "vol-1");
            }
            other => panic!("a stord delete refusal must not be a success: {other:?}"),
        }
        assert_eq!(
            delete.as_ref().unwrap_err().error_code(),
            ErrorCode::NOT_FOUND
        );
    }

    /// In-band `(error_code, human_summary)` the mock answers `open_volume`
    /// with. Shared so one test can play more than one stord code.
    type SharedOpenError = std::sync::Arc<std::sync::Mutex<Option<(String, String)>>>;

    #[derive(Default)]
    struct MockStord {
        /// Sessions returned by `list_volume_sessions`; empty by default.
        /// Used to pin the #711 `(volume_id, vm_id)` handle resolution.
        sessions: Vec<chv_stord_api::chv_stord_api::VolumeSession>,
        /// When set, `trigger_disk_migration` captures the request and
        /// answers OK instead of `unimplemented` — the wire-contract pin
        /// for the agent→stord thread (issue #394 Option C).
        capture_trigger: Option<
            std::sync::Arc<
                std::sync::Mutex<Option<chv_stord_api::chv_stord_api::TriggerDiskMigrationRequest>>,
            >,
        >,
        /// When true, the mock plays a pre-#582 (version-skewed) stord:
        /// it answers OK but never echoes `pause_first` back (proto3
        /// default false) — the shape the T=0 skew guard must catch.
        skew_no_echo: bool,
        /// Reject this many initial trigger calls with
        /// `RESOURCE_EXHAUSTED` before behaving normally. Models a
        /// destination at its admission ceiling whose slot is later
        /// released, so the agent's bounded retry can be exercised.
        resource_exhausted_first: std::sync::atomic::AtomicU32,
        /// E09: capture the `OpenVolumeRequest` so a test can pin that the
        /// client's `standby` argument reaches the wire field. `None` keeps
        /// the historical `unimplemented` stub for every other test.
        capture_open: Option<
            std::sync::Arc<
                std::sync::Mutex<Option<chv_stord_api::chv_stord_api::OpenVolumeRequest>>,
            >,
        >,
        /// When set, `open_volume` answers RPC-OK with this in-band
        /// `(error_code, human_summary)` error result. `None` keeps the
        /// historical success/unimplemented behaviour. Shared so one test can
        /// exercise more than one stord code against the same server.
        open_error: Option<SharedOpenError>,
        /// #978 regression: when set, `prepare_snapshot` answers RPC-OK with
        /// this in-band `(error_code, human_summary)` refusal instead of
        /// success, modelling stord refusing the copy (e.g. an unsupported
        /// source backend).
        prepare_snapshot_refusal: Option<(String, String)>,
        /// #978 regression: same shape for `prepare_clone`.
        prepare_clone_refusal: Option<(String, String)>,
        /// #980 regression: same shape for `restore_snapshot`, modelling
        /// stord refusing the rollback (e.g. a data-path failure).
        restore_snapshot_refusal: Option<(String, String)>,
        /// #980 regression: same shape for `delete_snapshot`.
        delete_snapshot_refusal: Option<(String, String)>,
        /// #955 regression: when set, `prepare_snapshot` sleeps this long
        /// before answering OK, modelling a copy whose duration scales with
        /// volume size.
        prepare_snapshot_delay: Option<Duration>,
        /// #955 regression: same shape for an administrative RPC, proving the
        /// short client still enforces its 30 s deadline.
        list_sessions_delay: Option<Duration>,
    }

    #[tonic::async_trait]
    impl StorageService for MockStord {
        // E08: the offline copy RPCs are not exercised by these mocks; the
        // agent carrier has its own suite.
        async fn copy_volume(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::CopyVolumeRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::CopyVolumeResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn get_volume_copy_status(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::GetVolumeCopyStatusRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::GetVolumeCopyStatusResponse>, Status>
        {
            Err(Status::unimplemented(""))
        }

        async fn cancel_volume_copy(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::CancelVolumeCopyRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn commit_volume_copy(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::CommitVolumeCopyRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::CommitVolumeCopyResponse>, Status>
        {
            Err(Status::unimplemented(""))
        }

        async fn destroy_volume_copy(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::DestroyVolumeCopyRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn import_image(
            &self,
            _req: Request<tonic::Streaming<chv_stord_api::chv_stord_api::ImportImageRequest>>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::ImportImageResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn delete_image(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::DeleteImageRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::DeleteImageResponse>, Status> {
            Err(Status::unimplemented(""))
        }

        async fn list_volume_sessions(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::ListVolumeSessionsRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::ListVolumeSessionsResponse>, Status>
        {
            if let Some(delay) = self.list_sessions_delay {
                tokio::time::sleep(delay).await;
            }
            Ok(Response::new(
                chv_stord_api::chv_stord_api::ListVolumeSessionsResponse {
                    sessions: self.sessions.clone(),
                },
            ))
        }
        // Stub remaining methods
        async fn open_volume(
            &self,
            req: Request<chv_stord_api::chv_stord_api::OpenVolumeRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::OpenVolumeResponse>, Status> {
            let inner = req.into_inner();
            if let Some(open_error) = &self.open_error {
                if let Some((error_code, human_summary)) = open_error.lock().unwrap().clone() {
                    return Ok(Response::new(
                        chv_stord_api::chv_stord_api::OpenVolumeResponse {
                            result: Some(chv_stord_api::chv_stord_api::Result {
                                status: "error".to_string(),
                                error_code,
                                human_summary,
                            }),
                            volume_id: inner.volume_id,
                            attachment_handle: String::new(),
                            export_kind: String::new(),
                            export_path: String::new(),
                        },
                    ));
                }
            }
            let Some(capture) = &self.capture_open else {
                return Err(Status::unimplemented(""));
            };
            *capture.lock().unwrap() = Some(inner.clone());
            Ok(Response::new(
                chv_stord_api::chv_stord_api::OpenVolumeResponse {
                    result: Some(chv_stord_api::chv_stord_api::Result {
                        status: "OK".to_string(),
                        error_code: "OK".to_string(),
                        human_summary: String::new(),
                    }),
                    volume_id: inner.volume_id,
                    attachment_handle: "handle-1".to_string(),
                    export_kind: String::new(),
                    export_path: String::new(),
                },
            ))
        }
        async fn create_volume(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::CreateVolumeRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::CreateVolumeResponse>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn close_volume(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::CloseVolumeRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "OK".to_string(),
                error_code: "OK".to_string(),
                human_summary: String::new(),
            }))
        }
        // E07.3: the agent does not call ReleaseVolumeLease yet; its
        // witness release wiring is a later task.
        async fn release_volume_lease(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::ReleaseVolumeLeaseRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Err(Status::unimplemented(""))
        }
        // #522 PR 1: the daemon-client suite's mock does not drive the
        // destroy primitive (its coverage is the connect/open paths).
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
        async fn attach_volume_to_vm(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::AttachVolumeToVmRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::AttachVolumeToVmResponse>, Status>
        {
            Err(Status::unimplemented(""))
        }
        async fn detach_volume_from_vm(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::DetachVolumeFromVmRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "OK".to_string(),
                error_code: "OK".to_string(),
                human_summary: String::new(),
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
            if let Some((error_code, human_summary)) = self.prepare_snapshot_refusal.clone() {
                return Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                    status: "error".to_string(),
                    error_code,
                    human_summary,
                }));
            }
            if let Some(delay) = self.prepare_snapshot_delay {
                tokio::time::sleep(delay).await;
            } else {
                return Err(Status::unimplemented(""));
            }
            Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                status: "OK".to_string(),
                error_code: "OK".to_string(),
                human_summary: String::new(),
            }))
        }
        async fn prepare_clone(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::PrepareCloneRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            if let Some((error_code, human_summary)) = self.prepare_clone_refusal.clone() {
                return Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                    status: "error".to_string(),
                    error_code,
                    human_summary,
                }));
            }
            Err(Status::unimplemented(""))
        }
        async fn restore_snapshot(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::RestoreSnapshotRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            if let Some((error_code, human_summary)) = self.restore_snapshot_refusal.clone() {
                return Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                    status: "error".to_string(),
                    error_code,
                    human_summary,
                }));
            }
            Err(Status::unimplemented(""))
        }
        async fn delete_snapshot(
            &self,
            _req: Request<chv_stord_api::chv_stord_api::DeleteSnapshotRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::Result>, Status> {
            if let Some((error_code, human_summary)) = self.delete_snapshot_refusal.clone() {
                return Ok(Response::new(chv_stord_api::chv_stord_api::Result {
                    status: "error".to_string(),
                    error_code,
                    human_summary,
                }));
            }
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
            req: Request<chv_stord_api::chv_stord_api::TriggerDiskMigrationRequest>,
        ) -> Result<Response<chv_stord_api::chv_stord_api::TriggerDiskMigrationResponse>, Status>
        {
            if self
                .resource_exhausted_first
                .load(std::sync::atomic::Ordering::SeqCst)
                > 0
            {
                self.resource_exhausted_first
                    .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                return Err(Status::resource_exhausted(
                    "migration admission rejected: concurrency limit reached (mock)",
                ));
            }
            if let Some(capture) = &self.capture_trigger {
                let inner = req.into_inner();
                // Mirror the real stord's echo (#582): the response
                // carries the mode that will actually run — unless the
                // mock plays a skewed stord that predates the field.
                let echo = if self.skew_no_echo {
                    false
                } else {
                    inner.pause_first
                };
                *capture.lock().unwrap() = Some(inner);
                return Ok(Response::new(
                    chv_stord_api::chv_stord_api::TriggerDiskMigrationResponse {
                        result: Some(chv_stord_api::chv_stord_api::Result {
                            status: "OK".to_string(),
                            error_code: "OK".to_string(),
                            human_summary: String::new(),
                        }),
                        migration_id: "dm-mock-1".to_string(),
                        pause_first: echo,
                    },
                ));
            }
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

    #[derive(Default, Clone)]
    struct MockNwd {
        /// #792: every `detach_vm_nic` request, so the wire test can pin that
        /// the guest MAC and network id are threaded (not left empty).
        detach_calls:
            std::sync::Arc<std::sync::Mutex<Vec<chv_nwd_api::chv_nwd_api::DetachVmNicRequest>>>,
        /// Captured EnsureDhcpScope requests so tests can pin that the agent
        /// propagates the effective network MTU instead of hard-coded 0.
        dhcp_calls:
            std::sync::Arc<std::sync::Mutex<Vec<chv_nwd_api::chv_nwd_api::EnsureDhcpScopeRequest>>>,
        /// When true, DHCP/DNS scope calls answer a refused `proto::Result`
        /// instead of gRPC-unimplemented. Pins that the agent client inspects
        /// `status` instead of treating any RPC response as success.
        refuse_scope: bool,
        /// When true, `detach_vm_nic` answers an in-band typed refusal (the
        /// shape nwd returns when preserved-tap rollback evidence is missing)
        /// so callers must surface the failure instead of treating RPC OK as
        /// success.
        refuse_detach: bool,
    }
    #[tonic::async_trait]
    impl NetworkService for MockNwd {
        async fn list_namespace_state(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::ListNamespaceStateRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::ListNamespaceStateResponse>, Status>
        {
            Ok(Response::new(
                chv_nwd_api::chv_nwd_api::ListNamespaceStateResponse { items: vec![] },
            ))
        }
        // Stub remaining methods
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
            _req: Request<chv_nwd_api::chv_nwd_api::AttachVmNicRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::AttachVmNicResponse>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn detach_vm_nic(
            &self,
            req: Request<chv_nwd_api::chv_nwd_api::DetachVmNicRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            self.detach_calls.lock().unwrap().push(req.into_inner());
            if self.refuse_detach {
                return Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
                    status: "error".to_string(),
                    error_code: "FAILED_PRECONDITION".to_string(),
                    human_summary:
                        "NETWORK_ATTACHMENT_ROLLBACK_UNAVAILABLE: no retained transactional attach outcome"
                            .to_string(),
                }));
            }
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
            req: Request<chv_nwd_api::chv_nwd_api::EnsureDhcpScopeRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            self.dhcp_calls.lock().unwrap().push(req.into_inner());
            if self.refuse_scope {
                return Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
                    status: "error".to_string(),
                    error_code: "FAILED_PRECONDITION".to_string(),
                    human_summary: "DHCP_SCOPE_NOT_CHV: network net-1 uses dhcp_mode external"
                        .to_string(),
                }));
            }
            Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
                status: "ok".to_string(),
                error_code: String::new(),
                human_summary: String::new(),
            }))
        }
        async fn ensure_dns_scope(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::EnsureDnsScopeRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::Result>, Status> {
            if self.refuse_scope {
                return Ok(Response::new(chv_nwd_api::chv_nwd_api::Result {
                    status: "error".to_string(),
                    error_code: "FAILED_PRECONDITION".to_string(),
                    human_summary: "DHCP_SCOPE_NOT_CHV: network net-1 uses dhcp_mode external"
                        .to_string(),
                }));
            }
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

        async fn send_gratuitous_arp(
            &self,
            _req: Request<chv_nwd_api::chv_nwd_api::SendGratuitousArpRequest>,
        ) -> Result<Response<chv_nwd_api::chv_nwd_api::SendGratuitousArpResponse>, Status> {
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
    }

    /// #955: the endpoint helper must build both a short-deadline and a
    /// no-deadline endpoint without panicking. (The deadline itself is not
    /// introspectable on an `Endpoint`; the routing test below pins which
    /// class gets which client.)
    #[test]
    fn stord_endpoint_accepts_both_deadline_classes() {
        let _admin = stord_endpoint(Some(STORD_REQUEST_TIMEOUT));
        let _copy = stord_endpoint(None);
    }

    /// #955 MINOR 1: exercise every public `StordClient` RPC and assert the
    /// branch `client_for` actually took. The expected copy set is seed-on-
    /// open, snapshot, clone and restore — the methods that copy bytes
    /// synchronously. Disk-migration trigger/resume only do a handshake/signal
    /// and stay administrative. The observer makes this a call-site assertion
    /// rather than a second copy of `uses_copy_client`.
    #[tokio::test]
    async fn every_public_stord_method_routes_through_its_classified_client() {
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
        let mut client = StordClient::connect(&socket).await.unwrap();

        // Every call is expected to fail with the mock's `unimplemented`;
        // the routing observer records the selected client before the RPC.
        let _ = client.health_probe().await;
        let _ = client
            .open_volume("vol-1", "local", "/tmp/vol.img", None, false, Some("op"))
            .await;
        let _ = client
            .release_volume_lease(
                "vol-1",
                "local",
                "/tmp/vol.img",
                Default::default(),
                "node-1",
                1,
                "test",
                Some("op"),
            )
            .await;
        let _ = client
            .attach_volume_to_vm("vol-1", "vm-1", "handle-1", Some("op"))
            .await;
        let _ = client
            .detach_volume_from_vm("vol-1", "vm-1", false, Some("op"))
            .await;
        let _ = client.close_volume("vol-1", "handle-1", Some("op")).await;
        let _ = client
            .close_detached_volume_sessions("vol-1", Some("op"))
            .await;
        let _ = client
            .close_unattached_volume_sessions("vol-1", Some("op"))
            .await;
        let _ = client
            .destroy_volume(
                "vol-1",
                "local",
                "/tmp/vol.img",
                Default::default(),
                Some("op"),
            )
            .await;
        let _ = client.resize_volume("vol-1", 2048, Some("op")).await;
        let _ = client.get_volume_health("vol-1").await;
        let _ = client.prepare_snapshot("vol-1", "snap-1", Some("op")).await;
        let _ = client.prepare_clone("vol-1", "clone-1", Some("op")).await;
        let _ = client.restore_snapshot("vol-1", "snap-1", Some("op")).await;
        let _ = client.delete_snapshot("vol-1", "snap-1", Some("op")).await;
        let _ = client
            .trigger_disk_migration("vol-1", "handle-1", "peer", "auth", false, Some("op"))
            .await;
        let _ = client.get_disk_migration_status("dm-1").await;
        let _ = client.resume_disk_migration("dm-1", false).await;
        let _ = client
            .set_device_policy("vol-1", DevicePolicy::default(), Some("op"))
            .await;

        let observed = client.observed_routes();
        for (method, used_copy_client) in &observed {
            let expected_copy_client = matches!(
                method,
                StordMethod::OpenVolume
                    | StordMethod::PrepareSnapshot
                    | StordMethod::PrepareClone
                    | StordMethod::RestoreSnapshot
            );
            assert_eq!(
                *used_copy_client, expected_copy_client,
                "{method:?} routed to the wrong deadline class"
            );
        }

        for method in [
            StordMethod::ListVolumeSessions,
            StordMethod::OpenVolume,
            StordMethod::ReleaseVolumeLease,
            StordMethod::AttachVolumeToVm,
            StordMethod::DetachVolumeFromVm,
            StordMethod::CloseVolume,
            StordMethod::DestroyVolume,
            StordMethod::ResizeVolume,
            StordMethod::GetVolumeHealth,
            StordMethod::PrepareSnapshot,
            StordMethod::PrepareClone,
            StordMethod::RestoreSnapshot,
            StordMethod::DeleteSnapshot,
            StordMethod::TriggerDiskMigration,
            StordMethod::GetDiskMigrationStatus,
            StordMethod::ResumeDiskMigration,
            StordMethod::SetDevicePolicy,
        ] {
            assert!(
                observed
                    .iter()
                    .any(|(observed_method, _)| *observed_method == method),
                "{method:?} was not exercised by the public call-site test"
            );
        }
    }

    /// #955 regression shape: a copy that takes longer than the 30 s
    /// administrative deadline must complete, while an administrative RPC
    /// against the same server must still time out. Time is paused so the
    /// 31 s server sleeps advance instantly instead of costing a real minute.
    #[tokio::test]
    async fn copy_rpc_survives_past_the_admin_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        let mock = MockStord {
            prepare_snapshot_delay: Some(Duration::from_secs(31)),
            list_sessions_delay: Some(Duration::from_secs(31)),
            ..Default::default()
        };
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        mock,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });

        let mut client = StordClient::connect(&socket).await.unwrap();
        tokio::time::pause();

        let copy = client
            .prepare_snapshot("vol-1", "snap-1", Some("op-1"))
            .await;
        assert!(
            copy.is_ok(),
            "copy RPC must not be cancelled by the administrative deadline: {copy:?}"
        );

        let admin = client.health_probe().await;
        assert!(
            matches!(admin, Err(ChvError::BackendUnavailable { .. })),
            "administrative RPC must still time out after 30 s: {admin:?}"
        );
    }

    #[tokio::test]
    async fn stord_health_probe_mock() {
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
        let mut client = StordClient::connect(&socket).await.unwrap();
        assert!(client.health_probe().await.unwrap());
    }

    /// #711 review: a session left open by a crash between detach and close
    /// has `vm_id` cleared and is marked `detached`. The delete drain must
    /// close exactly those rows for the volume, never a row still attached to
    /// a VM and never a live `open` row whose attach has not landed yet.
    #[tokio::test]
    async fn stord_close_detached_volume_sessions_skips_live_rows() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        let session = |volume_id: &str, vm_id: &str, handle: &str, status: &str| {
            chv_stord_api::chv_stord_api::VolumeSession {
                volume_id: volume_id.to_string(),
                vm_id: vm_id.to_string(),
                attachment_handle: handle.to_string(),
                export_kind: "local".to_string(),
                export_path: String::new(),
                runtime_status: status.to_string(),
            }
        };
        let mock = MockStord {
            sessions: vec![
                session("vol-0", "", "handle-orphan-1", "detached"),
                session("vol-0", "", "handle-orphan-2", "detached"),
                session("vol-0", "", "handle-open", "open"),
                session("vol-0", "vm-live", "handle-attached", "attached"),
                session("vol-1", "", "handle-other-volume", "detached"),
            ],
            ..Default::default()
        };
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        mock,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });

        let mut client = StordClient::connect(&socket).await.unwrap();
        assert_eq!(
            client
                .close_detached_volume_sessions("vol-0", Some("op-1"))
                .await
                .unwrap(),
            2,
            "both detached vol-0 rows must be closed"
        );
    }

    /// stord reports backend failures as RPC-OK with an in-band non-OK
    /// `Result`; the client must surface that instead of treating transport
    /// success as an operation success (#711 review).
    #[test]
    fn stord_in_band_error_is_surfaced() {
        let failed = chv_stord_api::chv_stord_api::Result {
            status: "FAILED".to_string(),
            error_code: "E_BUSY".to_string(),
            human_summary: "device busy".to_string(),
        };
        let err = check_stord_result(Some(&failed), "close_volume")
            .expect_err("non-OK in-band result must fail");
        assert!(
            matches!(err, ChvError::BackendUnavailable { .. }),
            "expected BackendUnavailable, got {err:?}"
        );

        let ok = chv_stord_api::chv_stord_api::Result {
            status: "OK".to_string(),
            error_code: "OK".to_string(),
            human_summary: String::new(),
        };
        assert!(check_stord_result(Some(&ok), "close_volume").is_ok());
        assert!(check_stord_result(None, "close_volume").is_ok());
    }

    #[tokio::test]
    async fn nwd_health_probe_mock() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("nwd.sock");

        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                        MockNwd::default(),
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });

        // No startup race: the Unix listener is bound (listen() done)
        // before the server task is spawned, so connect() succeeds via
        // the kernel backlog even before the task accepts.
        let mut client = NwdClient::connect(&socket).await.unwrap();
        assert!(client.health_probe().await.unwrap());
    }

    #[tokio::test]
    async fn stord_resize_volume_propagates_backend_error() {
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
        let mut client = StordClient::connect(&socket).await.unwrap();
        let result = client.resize_volume("vol-1", 1024, Some("op-1")).await;
        assert!(matches!(result, Err(ChvError::BackendUnavailable { .. })));
    }

    /// Issue #394 Option C wire pin: `StordClient::trigger_disk_migration`
    /// must place `pause_first` (and the identifying fields) on the
    /// `TriggerDiskMigrationRequest` — the agent→stord hop of the
    /// stop-the-world opt-in. The e2e tiers pin the CLI→BFF→CP and
    /// handler→sender hops; this is the one between them.
    #[tokio::test]
    async fn stord_trigger_disk_migration_carries_pause_first() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");

        let captured: std::sync::Arc<
            std::sync::Mutex<Option<chv_stord_api::chv_stord_api::TriggerDiskMigrationRequest>>,
        > = std::sync::Arc::new(std::sync::Mutex::new(None));
        let mock = MockStord {
            sessions: Vec::new(),
            capture_trigger: Some(captured.clone()),
            skew_no_echo: false,
            resource_exhausted_first: std::sync::atomic::AtomicU32::new(0),
            capture_open: None,
            open_error: None,
            prepare_snapshot_refusal: None,
            prepare_clone_refusal: None,
            restore_snapshot_refusal: None,
            delete_snapshot_refusal: None,
            prepare_snapshot_delay: None,
            list_sessions_delay: None,
        };

        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        mock,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });

        let mut client = StordClient::connect(&socket).await.unwrap();
        let migration_id = client
            .trigger_disk_migration(
                "vol-pf",
                "handle-pf",
                "https://10.0.0.5:50052",
                "token-pf",
                true,
                Some("op-pf"),
            )
            .await
            .expect("trigger must succeed against the capturing mock");
        assert_eq!(migration_id, "dm-mock-1");

        let req = captured.lock().unwrap().take().expect("request captured");
        assert_eq!(req.volume_id, "vol-pf");
        assert_eq!(req.attachment_handle, "handle-pf");
        assert_eq!(req.dest_endpoint, "https://10.0.0.5:50052");
        assert!(
            req.pause_first,
            "the stop-the-world opt-in must ride the trigger request"
        );
        assert_eq!(
            req.migration_authorization, "token-pf",
            "the control-plane migration authorization must ride the trigger request"
        );
        assert_eq!(
            req.meta.expect("meta present").operation_id,
            "op-pf",
            "the operation id must thread for tracing"
        );
    }

    /// Issue #582 (T=0 skew guard): a stord that predates the
    /// `pause_first` field drops the unknown request field (proto3)
    /// and would silently run the migration in DEFAULT mode — the
    /// operator's stop-the-world opt-in ignored. The guard: the
    /// response must echo the mode; a missing echo on a pause-first
    /// request fails closed at trigger time. The mock plays the
    /// skewed stord (OK result, no echo).
    ///
    /// Also pins the guard's one-directionality: a default-mode
    /// request (pause_first=false) against the SAME skewed stord must
    /// still succeed — the guard must not false-positive on the mode
    /// nobody asked to coordinate.
    #[tokio::test]
    async fn stord_trigger_disk_migration_fails_closed_on_missing_pause_first_echo() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");

        let captured: std::sync::Arc<
            std::sync::Mutex<Option<chv_stord_api::chv_stord_api::TriggerDiskMigrationRequest>>,
        > = std::sync::Arc::new(std::sync::Mutex::new(None));
        let mock = MockStord {
            sessions: Vec::new(),
            capture_trigger: Some(captured.clone()),
            skew_no_echo: true,
            resource_exhausted_first: std::sync::atomic::AtomicU32::new(0),
            capture_open: None,
            open_error: None,
            prepare_snapshot_refusal: None,
            prepare_clone_refusal: None,
            restore_snapshot_refusal: None,
            delete_snapshot_refusal: None,
            prepare_snapshot_delay: None,
            list_sessions_delay: None,
        };

        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        mock,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });

        let mut client = StordClient::connect(&socket).await.unwrap();

        // The discriminating call: pause-first requested, no echo back.
        let err = client
            .trigger_disk_migration(
                "vol-pf",
                "handle-pf",
                "https://10.0.0.5:50052",
                "token-pf",
                true,
                Some("op-pf"),
            )
            .await
            .expect_err("a missing pause_first echo must fail closed");
        match err {
            ChvError::BackendUnavailable { reason, .. } => {
                assert!(
                    reason.contains("version skew"),
                    "the error must name the skew: {reason}"
                );
                assert!(
                    reason.contains("pause_first") || reason.contains("pause-first"),
                    "the error must name the mode: {reason}"
                );
            }
            other => panic!("expected BackendUnavailable, got: {other:?}"),
        }

        // The request DID carry the flag — proving the guard fired on
        // the response echo, not on a dropped request field.
        let req = captured.lock().unwrap().take().expect("request captured");
        assert!(
            req.pause_first,
            "the guard must discriminate on the echo, not the request"
        );

        // One-directionality: default mode needs no echo and must
        // succeed against the same skewed stord.
        client
            .trigger_disk_migration(
                "vol-def",
                "handle-def",
                "https://10.0.0.5:50052",
                "token-def",
                false,
                Some("op-def"),
            )
            .await
            .expect("default-mode trigger must not require the echo");
    }

    /// Spawn a mock stord UDS server that rejects the first
    /// `resource_exhausted_first` triggers with `RESOURCE_EXHAUSTED` and
    /// then behaves normally. Returns the connected client plus the
    /// request-capture slot used by the mock.
    async fn retry_mock_stord(
        resource_exhausted_first: u32,
    ) -> (
        tempfile::TempDir,
        StordClient,
        std::sync::Arc<
            std::sync::Mutex<Option<chv_stord_api::chv_stord_api::TriggerDiskMigrationRequest>>,
        >,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");

        let captured: std::sync::Arc<
            std::sync::Mutex<Option<chv_stord_api::chv_stord_api::TriggerDiskMigrationRequest>>,
        > = std::sync::Arc::new(std::sync::Mutex::new(None));
        let mock = MockStord {
            sessions: Vec::new(),
            capture_trigger: Some(captured.clone()),
            skew_no_echo: false,
            resource_exhausted_first: std::sync::atomic::AtomicU32::new(resource_exhausted_first),
            capture_open: None,
            open_error: None,
            prepare_snapshot_refusal: None,
            prepare_clone_refusal: None,
            restore_snapshot_refusal: None,
            delete_snapshot_refusal: None,
            prepare_snapshot_delay: None,
            list_sessions_delay: None,
        };

        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        mock,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });

        (dir, StordClient::connect(&socket).await.unwrap(), captured)
    }

    fn retry_test_volume() -> crate::migration::MigrationVolume {
        crate::migration::MigrationVolume {
            volume_id: "vol-retry".to_string(),
            attachment_handle: "handle-retry".to_string(),
        }
    }

    /// Issue #663 follow-up: a transient destination admission rejection
    /// (`RESOURCE_EXHAUSTED`) must be retried with the SAME authorization
    /// token — rejection happens before nonce consumption, so the token is
    /// still valid once a slot frees.
    #[tokio::test]
    async fn stord_trigger_retries_resource_exhausted_then_succeeds() {
        let (_dir, mut client, captured) = retry_mock_stord(2).await;
        let cancel = tokio_util::sync::CancellationToken::new();

        let id = crate::migration::trigger_disk_migration_with_admission_retry(
            &mut client,
            &retry_test_volume(),
            "https://10.0.0.5:50052",
            "token-retry",
            false,
            "op-retry",
            &cancel,
        )
        .await
        .expect("the third trigger (two rejections then capacity) must succeed");
        assert_eq!(id, "dm-mock-1");

        let req = captured.lock().unwrap().take().expect("request captured");
        assert_eq!(
            req.migration_authorization, "token-retry",
            "the retry must reuse the same unconsumed authorization token"
        );
    }

    /// The retry is bounded: a destination that stays at its admission
    /// ceiling must fail after exactly the configured attempt count with
    /// actionable text, rather than retrying forever.
    #[tokio::test]
    async fn stord_trigger_fails_after_bounded_resource_exhausted_retries() {
        let (_dir, mut client, _captured) = retry_mock_stord(u32::MAX).await;
        let cancel = tokio_util::sync::CancellationToken::new();

        let err = crate::migration::trigger_disk_migration_with_admission_retry(
            &mut client,
            &retry_test_volume(),
            "https://10.0.0.5:50052",
            "token-retry",
            false,
            "op-retry",
            &cancel,
        )
        .await
        .expect_err("a permanently full destination must fail");
        assert!(
            err.contains("after 4 attempt(s)"),
            "the error must report the bounded attempt count: {err}"
        );
        assert!(
            err.contains("no authorization token was consumed"),
            "the error must state the token remained usable: {err}"
        );
        assert!(
            err.contains("max_inflight_receiving"),
            "the error must name the destination admission ceiling: {err}"
        );
    }

    #[tokio::test]
    async fn nwd_detach_vm_nic_rpc_ok() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("nwd.sock");

        // #792: capture the request so the test pins that the agent threads
        // the guest MAC and network id (nwd uses the MAC to drop exactly that
        // DHCP reservation). An empty MAC would silently no-op the release.
        let nwd = MockNwd::default();
        let captured = nwd.detach_calls.clone();
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                        nwd,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });

        // No startup race: the Unix listener is bound (listen() done)
        // before the server task is spawned, so connect() succeeds via
        // the kernel backlog even before the task accepts.
        let mut client = NwdClient::connect(&socket).await.unwrap();
        let result = client
            .detach_vm_nic("nic-1", "vm-1", "net-1", "02:00:00:00:00:09", Some("op-1"))
            .await;
        assert!(result.is_ok());

        let calls = captured.lock().unwrap();
        assert_eq!(calls.len(), 1, "exactly one detach request");
        assert_eq!(calls[0].nic_id, "nic-1");
        assert_eq!(calls[0].vm_id, "vm-1");
        assert_eq!(calls[0].network_id, "net-1");
        assert_eq!(
            calls[0].vm_mac, "02:00:00:00:00:09",
            "the guest MAC must be threaded so nwd can release the DHCP reservation"
        );
    }

    #[tokio::test]
    async fn nwd_detach_vm_nic_preserving_tap_in_band_refusal_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("nwd.sock");

        let nwd = MockNwd {
            refuse_detach: true,
            ..Default::default()
        };
        let captured = nwd.detach_calls.clone();
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                        nwd,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });

        let mut client = NwdClient::connect(&socket).await.unwrap();
        let error = client
            .detach_vm_nic_preserving_tap(
                "nic-1",
                "vm-1",
                "net-1",
                "02:00:00:00:00:09",
                Some("op-preserve-refusal"),
            )
            .await
            .expect_err("nwd in-band refusal must not be treated as OK");
        match error {
            ChvError::NetworkUnavailable { resource, reason } => {
                assert_eq!(resource, "nwd");
                assert!(
                    reason.contains("detach_vm_nic failed"),
                    "refusal must retain nwd failure context: {reason}"
                );
                assert!(
                    reason.contains("NETWORK_ATTACHMENT_ROLLBACK_UNAVAILABLE"),
                    "refusal must retain the typed rollback-evidence code: {reason}"
                );
                assert!(
                    reason.contains("FAILED_PRECONDITION"),
                    "refusal must retain the nwd error code: {reason}"
                );
            }
            other => panic!("expected NetworkUnavailable, got {other:?}"),
        }
        let calls = captured.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert!(
            calls[0].preserve_tap,
            "preserving-tap rollback must set DetachVmNicRequest.preserve_tap"
        );
    }

    #[tokio::test]
    async fn nwd_dhcp_and_dns_scope_refusals_are_surfaced() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("nwd.sock");

        let nwd = MockNwd {
            refuse_scope: true,
            ..Default::default()
        };
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                        nwd,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });

        let mut client = NwdClient::connect(&socket).await.unwrap();
        let err = client
            .ensure_dhcp_scope(
                "net-1",
                "10.0.0.0/24",
                "10.0.0.10",
                "10.0.0.20",
                vec![],
                1500,
                Some("op-1"),
            )
            .await
            .expect_err("a non-OK nwd DHCP scope result must be an error, not silent success");
        assert!(
            err.to_string().contains("ensure_dhcp_scope failed"),
            "{err}"
        );
        assert!(err.to_string().contains("DHCP_SCOPE_NOT_CHV"), "{err}");

        let err = client
            .ensure_dns_scope("net-1", vec![], Default::default(), Some("op-2"))
            .await
            .expect_err("a non-OK nwd DNS scope result must be an error, not silent success");
        assert!(err.to_string().contains("ensure_dns_scope failed"), "{err}");
        assert!(err.to_string().contains("DHCP_SCOPE_NOT_CHV"), "{err}");
    }

    #[tokio::test]
    async fn nwd_ensure_dhcp_scope_sends_effective_mtu_and_forwards_zero() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("nwd.sock");

        let nwd = MockNwd::default();
        let captured = nwd.dhcp_calls.clone();
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                        nwd,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });

        let mut client = NwdClient::connect(&socket).await.unwrap();
        client
            .ensure_dhcp_scope(
                "net-1",
                "10.0.0.0/24",
                "10.0.0.10",
                "10.0.0.20",
                vec![],
                1400,
                Some("op-mtu"),
            )
            .await
            .unwrap();
        client
            .ensure_dhcp_scope(
                "net-1",
                "10.0.0.0/24",
                "10.0.0.10",
                "10.0.0.20",
                vec![],
                0,
                Some("op-default"),
            )
            .await
            .unwrap();
        let captured = captured.lock().unwrap();
        assert_eq!(captured.len(), 2);
        assert_eq!(captured[0].scope.as_ref().unwrap().mtu, 1400);
        assert_eq!(
            captured[1].scope.as_ref().unwrap().mtu,
            0,
            "zero must reach nwd unspecified so nwd resolves the effective MTU"
        );
    }

    #[tokio::test]
    async fn nwd_get_fabric_identity_maps_fields() {
        use super::fabric_test_support::{FabricNwdCalls, MockFabricNwd};

        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("nwd.sock");

        let calls = std::sync::Arc::new(FabricNwdCalls::default());
        {
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            let service = MockFabricNwd {
                calls: calls.clone(),
                public_key: "wg-pub-key-1".to_string(),
                underlay_mtu: 1500,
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

        let mut client = NwdClient::connect(&socket).await.unwrap();
        let (public_key, underlay_mtu) = client.get_fabric_identity().await.unwrap();
        assert_eq!(public_key, "wg-pub-key-1");
        assert_eq!(underlay_mtu, 1500);
    }

    #[tokio::test]
    async fn nwd_get_fabric_identity_rpc_error_maps_to_network_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("nwd.sock");

        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                        MockNwd::default(),
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });

        let mut client = NwdClient::connect(&socket).await.unwrap();
        let result = client.get_fabric_identity().await;
        assert!(matches!(result, Err(ChvError::NetworkUnavailable { .. })));
    }

    #[tokio::test]
    async fn nwd_get_fabric_identity_in_band_error_maps_to_network_unavailable() {
        use super::fabric_test_support::{FabricNwdCalls, MockFabricNwd};

        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("nwd.sock");

        let calls = std::sync::Arc::new(FabricNwdCalls::default());
        {
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            let service = MockFabricNwd {
                calls,
                public_key: String::new(),
                underlay_mtu: 0,
                identity_error: true,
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

        let mut client = NwdClient::connect(&socket).await.unwrap();
        let result = client.get_fabric_identity().await;
        assert!(matches!(result, Err(ChvError::NetworkUnavailable { .. })));
    }

    #[tokio::test]
    async fn nwd_update_overlay_relays_fabric_plan() {
        use super::fabric_test_support::{FabricNwdCalls, MockFabricNwd};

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

        let plan = chv_nwd_api::chv_nwd_api::FabricPlan {
            fabric_domain_id: "fabric-1".to_string(),
            local_host_id: "node-1".to_string(),
            local_fabric_ip: "100.100.0.1".to_string(),
            tenant_mtu: 1380,
            fabric_mtu: 1440,
            binding_generation: 3,
            plan_generation: 7,
            peers: vec![chv_nwd_api::chv_nwd_api::FabricPeer {
                node_id: "node-2".to_string(),
                public_key: "wg-pub-node-2".to_string(),
                underlay_endpoint: "10.0.0.2:65001".to_string(),
                fabric_ip: "100.100.0.2".to_string(),
            }],
        };

        let mut client = NwdClient::connect(&socket).await.unwrap();
        let effective_mtu = client
            .update_overlay("net-1", 42, vec![], vec![], Some(plan), Some("op-1"))
            .await
            .unwrap();
        assert_eq!(effective_mtu, 1380);

        let recorded = calls.overlay_fabrics.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].fabric_domain_id, "fabric-1");
        assert_eq!(recorded[0].peers.len(), 1);
        assert_eq!(recorded[0].peers[0].public_key, "wg-pub-node-2");
    }

    /// E09: the `standby` argument is the agent's only way to tell stord that
    /// a migration destination's open carries no epoch. It must reach
    /// `OpenVolumeRequest.standby` verbatim (`false` keeps the historical
    /// bytes for every existing caller).
    #[tokio::test]
    async fn standby_flag_reaches_open_volume_request() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        let captured = std::sync::Arc::new(std::sync::Mutex::new(None));
        {
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            let service = MockStord {
                capture_open: Some(captured.clone()),
                ..MockStord::default()
            };
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                            service,
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }

        let mut client = StordClient::connect(&socket).await.unwrap();
        client
            .open_volume(
                "vol-standby",
                "nfs",
                "/mnt/chv-shared/vol-standby.img",
                None,
                true,
                Some("op-standby"),
            )
            .await
            .expect("standby open succeeds");
        let request = captured.lock().unwrap().clone().expect("open captured");
        assert!(request.standby, "the standby flag must reach the wire");
        assert!(
            request.lease.is_none(),
            "a standby open carries no VolumeLeaseGrant"
        );

        client
            .open_volume(
                "vol-write",
                "nfs",
                "/mnt/chv-shared/vol-write.img",
                None,
                false,
                Some("op-write"),
            )
            .await
            .expect("write open succeeds");
        let request = captured.lock().unwrap().clone().expect("open captured");
        assert!(!request.standby, "an ordinary open keeps standby = false");
    }

    /// #953 follow-up: stord's in-band `INVALID_ARGUMENT` is a deterministic
    /// request refusal and must reach the Core runtime as the typed
    /// `InvalidArgument`, with the human summary preserved. Every other code
    /// keeps the historical `BackendUnavailable` flattening.
    #[tokio::test]
    async fn open_volume_preserves_invalid_argument_and_flattens_other_codes() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        let summary =
            "requested size_bytes 1073741824 is smaller than the seed image 3758096384 bytes";
        let open_error = std::sync::Arc::new(std::sync::Mutex::new(Some((
            ErrorCode::INVALID_ARGUMENT.to_string(),
            summary.to_string(),
        ))));
        let service = MockStord {
            open_error: Some(open_error.clone()),
            ..MockStord::default()
        };
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                        service,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });

        let mut client = StordClient::connect(&socket).await.unwrap();
        let err = client
            .open_volume(
                "vol-undersized",
                "local",
                "vol-undersized.img",
                None,
                false,
                Some("op-undersized"),
            )
            .await
            .expect_err("an in-band INVALID_ARGUMENT is a refusal");
        match err {
            ChvError::InvalidArgument { field, reason } => {
                assert_eq!(field, "open_volume");
                assert_eq!(reason, summary, "the stord summary must survive verbatim");
            }
            other => panic!("expected InvalidArgument, got {other:?}"),
        }

        // Case-insensitive, as the wire contract does not guarantee casing.
        *open_error.lock().unwrap() = Some((
            ErrorCode::INVALID_ARGUMENT.to_ascii_lowercase(),
            summary.to_string(),
        ));
        let err = client
            .open_volume(
                "vol-undersized-lower",
                "local",
                "vol-undersized-lower.img",
                None,
                false,
                Some("op-undersized-lower"),
            )
            .await
            .expect_err("a lowercase invalid_argument is still the same refusal");
        assert!(
            matches!(err, ChvError::InvalidArgument { .. }),
            "lowercase INVALID_ARGUMENT must be preserved, got {err:?}"
        );

        *open_error.lock().unwrap() = Some((
            ErrorCode::INTERNAL.to_string(),
            "stord exploded".to_string(),
        ));
        let err = client
            .open_volume(
                "vol-internal",
                "local",
                "vol-internal.img",
                None,
                false,
                Some("op-internal"),
            )
            .await
            .expect_err("a non-refusal error remains a backend failure");
        match err {
            ChvError::BackendUnavailable { backend, reason } => {
                assert_eq!(backend, "stord");
                assert!(
                    reason.contains("stord exploded"),
                    "the historical flattening must keep the summary: {reason}"
                );
            }
            other => panic!("expected BackendUnavailable, got {other:?}"),
        }
    }

    /// Issue #1395: witness promotion reuses stord's lease-confirmed
    /// `OpenVolume` with the exact committed control-plane grant and preserves
    /// stord's stable `NFS_*` refusal codes as typed `LeaseRefused` errors.
    #[tokio::test]
    async fn promote_volume_lease_witness_sends_committed_grant_and_preserves_refusal_codes() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        let captured = std::sync::Arc::new(std::sync::Mutex::new(None));
        let open_error: SharedOpenError = std::sync::Arc::new(std::sync::Mutex::new(None));
        {
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            let service = MockStord {
                capture_open: Some(captured.clone()),
                open_error: Some(open_error.clone()),
                ..MockStord::default()
            };
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                            service,
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }
        let mut client = StordClient::connect(&socket).await.unwrap();
        let grant = VolumeLeaseGrant {
            lease_epoch: 2,
            lease_holder_node_id: "node2".to_string(),
            lease_operation_id: "op-destination".to_string(),
            lease_expires_unix_ms: 1_700_000_030_000,
        };
        let mut options = std::collections::HashMap::new();
        options.insert("image_type".to_string(), "raw".to_string());
        options.insert("nfs_fsid".to_string(), "0x5f3a1c2b0000000a".to_string());

        client
            .promote_volume_lease_witness(
                "vol-1",
                "nfs",
                "/mnt/chv-shared/vol-1.img",
                options.clone(),
                grant.clone(),
                Some("op-destination"),
            )
            .await
            .expect("witness promotion open succeeds");
        let request = captured.lock().unwrap().clone().expect("open captured");
        let sent_grant = request.lease.expect("promotion must carry the grant");
        assert_eq!(sent_grant.lease_epoch, 2);
        assert_eq!(sent_grant.lease_holder_node_id, "node2");
        assert_eq!(sent_grant.lease_operation_id, "op-destination");
        assert_eq!(sent_grant.lease_expires_unix_ms, 1_700_000_030_000);
        assert!(
            !request.standby,
            "witness promotion is a committed-epoch open, not a standby open"
        );
        assert_eq!(request.attachment_id, "");
        assert_eq!(
            request.meta.as_ref().map(|meta| meta.operation_id.as_str()),
            Some("op-destination")
        );
        let backend = request.backend.expect("backend locator");
        assert_eq!(backend.backend_class, "nfs");
        assert_eq!(backend.locator, "/mnt/chv-shared/vol-1.img");
        assert_eq!(
            backend.options.get("image_type").map(String::as_str),
            Some("raw")
        );
        assert_eq!(
            backend.options.get("nfs_fsid").map(String::as_str),
            Some("0x5f3a1c2b0000000a")
        );
        assert_eq!(
            backend.options.get("volume_id").map(String::as_str),
            Some("vol-1"),
            "the shared request builder keeps the canonical volume_id option"
        );

        // An incomplete grant is refused locally without inventing authority.
        let invalid = client
            .promote_volume_lease_witness(
                "vol-1",
                "nfs",
                "/mnt/chv-shared/vol-1.img",
                options.clone(),
                VolumeLeaseGrant {
                    lease_epoch: 0,
                    ..grant.clone()
                },
                None,
            )
            .await
            .expect_err("epoch 0 is not a committed grant");
        match invalid {
            ChvError::LeaseRefused { code, .. } => assert_eq!(code, "NFS_LEASE_INVALID"),
            other => panic!("expected LeaseRefused, got {other:?}"),
        }

        for (summary, expected_code) in [
            (
                "NFS_LEASE_FENCED: volume lease witness is held at epoch 3",
                "NFS_LEASE_FENCED",
            ),
            (
                "volume lease witness refused: NFS_LEASE_STALE: holder node1",
                "NFS_LEASE_STALE",
            ),
            (
                "NFS_EXPORT_IDENTITY_MISMATCH: fsid differs",
                "NFS_EXPORT_IDENTITY_MISMATCH",
            ),
            (
                "NFS_LEASE_INVALID: witness grant is malformed",
                "NFS_LEASE_INVALID",
            ),
            (
                "NFS_LEASE_UNAVAILABLE: witness io failed",
                "NFS_LEASE_UNAVAILABLE",
            ),
        ] {
            *open_error.lock().unwrap() =
                Some(("FAILED_PRECONDITION".to_string(), summary.to_string()));
            let error = client
                .promote_volume_lease_witness(
                    "vol-1",
                    "nfs",
                    "/mnt/chv-shared/vol-1.img",
                    options.clone(),
                    grant.clone(),
                    Some("op-destination"),
                )
                .await
                .expect_err("witness refusal must fail promotion");
            match error {
                ChvError::LeaseRefused {
                    code,
                    volume_id,
                    message,
                } => {
                    assert_eq!(code, expected_code);
                    assert_eq!(volume_id, "vol-1");
                    assert_eq!(message, summary);
                }
                other => panic!("expected LeaseRefused {expected_code}, got {other:?}"),
            }
        }

        // A token that only shares a prefix is not a witness refusal and keeps
        // the generic backend-failure shape.
        *open_error.lock().unwrap() = Some((
            ErrorCode::INTERNAL.to_string(),
            "NFS_LEASE_FENCED_EXTRA: unrelated error".to_string(),
        ));
        let error = client
            .promote_volume_lease_witness(
                "vol-1",
                "nfs",
                "/mnt/chv-shared/vol-1.img",
                options,
                grant,
                Some("op-destination"),
            )
            .await
            .expect_err("unmatched stord error is still a failure");
        assert!(
            matches!(error, ChvError::BackendUnavailable { .. }),
            "expected BackendUnavailable, got {error:?}"
        );
    }

    /// #1396: witness promotion with an explicit attachment identity sends it
    /// in the lease-confirmed `OpenVolume` request while keeping the committed
    /// grant and `standby=false`; the legacy method still sends it empty.
    #[tokio::test]
    async fn promote_volume_lease_witness_with_attachment_sends_explicit_attachment_id() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        let captured = std::sync::Arc::new(std::sync::Mutex::new(None));
        {
            let uds = tokio::net::UnixListener::bind(&socket).unwrap();
            let service = MockStord {
                capture_open: Some(captured.clone()),
                ..MockStord::default()
            };
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(
                        chv_stord_api::chv_stord_api::storage_service_server::StorageServiceServer::new(
                            service,
                        ),
                    )
                    .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                    .await
                    .ok();
            });
        }
        let mut client = StordClient::connect(&socket).await.unwrap();
        let grant = VolumeLeaseGrant {
            lease_epoch: 3,
            lease_holder_node_id: "node2".to_string(),
            lease_operation_id: "op-destination".to_string(),
            lease_expires_unix_ms: 1_700_000_030_000,
        };
        let options = std::collections::HashMap::from([
            ("image_type".to_string(), "raw".to_string()),
            ("nfs_fsid".to_string(), "0x5f3a1c2b0000000a".to_string()),
        ]);

        client
            .promote_volume_lease_witness_with_attachment(
                "vol-1",
                "nfs",
                "/mnt/chv-shared/vol-1.img",
                options.clone(),
                grant.clone(),
                Some("op-destination"),
                Some("disk-shared-7"),
            )
            .await
            .expect("witness promotion open succeeds");
        let request = captured.lock().unwrap().clone().expect("open captured");
        assert_eq!(request.attachment_id, "disk-shared-7");
        let sent_grant = request.lease.expect("promotion must carry the grant");
        assert_eq!(sent_grant.lease_epoch, 3);
        assert_eq!(sent_grant.lease_holder_node_id, "node2");
        assert_eq!(sent_grant.lease_operation_id, "op-destination");
        assert_eq!(sent_grant.lease_expires_unix_ms, 1_700_000_030_000);
        assert!(
            !request.standby,
            "witness promotion is a committed-epoch open, not a standby open"
        );
        assert_eq!(
            request.meta.as_ref().map(|meta| meta.operation_id.as_str()),
            Some("op-destination")
        );

        client
            .promote_volume_lease_witness(
                "vol-1",
                "nfs",
                "/mnt/chv-shared/vol-1.img",
                options,
                grant,
                Some("op-destination"),
            )
            .await
            .expect("legacy witness promotion open succeeds");
        let legacy = captured.lock().unwrap().clone().expect("open captured");
        assert_eq!(
            legacy.attachment_id, "",
            "legacy witness promotion must keep the empty attachment id"
        );
        assert!(!legacy.standby);
    }

    #[test]
    fn image_result_codes_and_stream_status_preserve_typed_contract() {
        let result = |status: &str, code: &str| chv_stord_api::chv_stord_api::Result {
            status: status.to_string(),
            error_code: code.to_string(),
            human_summary: "detail".to_string(),
        };
        assert!(map_image_result(Some(&result("OK", "")), "import_image").is_ok());
        for code in [
            "IMAGE_SIZE_MISMATCH",
            "IMAGE_CHECKSUM_MISMATCH",
            "INVALID_IMAGE_FORMAT",
            "INSUFFICIENT_STORAGE",
            "IMAGE_LOCAL_BACKEND_REQUIRED",
            "UPLOAD_CANCELLED",
        ] {
            let err = map_image_result(Some(&result("FAILED", code)), "import_image").unwrap_err();
            match err {
                ChvError::Precondition { code: got, reason } => {
                    assert_eq!(got, code);
                    assert!(reason.contains(code), "{reason}");
                }
                other => panic!("expected precondition {code}, got {other:?}"),
            }
        }
        assert!(matches!(
            map_image_result(Some(&result("FAILED", "UNIMPLEMENTED")), "import_image"),
            Err(ChvError::Unimplemented { .. })
        ));
        assert!(matches!(
            map_image_result(Some(&result("FAILED", "OUTCOME_UNKNOWN")), "import_image"),
            Err(ChvError::OutcomeUnknown { .. })
        ));
        assert!(matches!(
            map_image_result(None, "import_image"),
            Err(ChvError::BackendUnavailable { .. })
        ));

        // Old stord / old agent returns gRPC Unimplemented -> typed
        // Unimplemented that CP maps to 501 FEATURE_UNAVAILABLE.
        let status = Status::unimplemented("image service missing");
        assert!(matches!(
            map_stord_stream_status(status, "import_image"),
            ChvError::Unimplemented { .. }
        ));
        let status = Status::unavailable("down");
        assert!(matches!(
            map_stord_stream_status(status, "delete_image"),
            ChvError::BackendUnavailable { .. }
        ));
    }

    #[test]
    fn image_stord_methods_use_the_expected_deadline_routes() {
        assert!(StordMethod::ImportImage.uses_copy_client());
        assert!(!StordMethod::DeleteImage.uses_copy_client());
    }
}
