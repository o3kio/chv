#[derive(Debug, thiserror::Error)]
pub enum ChvError {
    #[error("not found: {resource} {id}")]
    NotFound { resource: String, id: String },

    #[error("already exists: {resource} {id}")]
    AlreadyExists { resource: String, id: String },

    #[error("invalid argument: {field} — {reason}")]
    InvalidArgument { field: String, reason: String },

    #[error("bad request: {reason}")]
    BadRequest { reason: String },

    #[error("unauthorized: {reason}")]
    Unauthorized { reason: String },

    #[error("access denied: {resource} — {reason}")]
    AccessDenied { resource: String, reason: String },

    #[error("quota exceeded: {resource} — limit {limit}, used {used}, requested {requested}")]
    QuotaExceeded {
        resource: String,
        limit: i64,
        used: i64,
        requested: i64,
    },

    #[error("backend unavailable: {backend} — {reason}")]
    BackendUnavailable { backend: String, reason: String },

    /// A downstream service refused the request because a capacity/admission
    /// bound is currently full. Distinct from `QuotaExceeded` (a structured
    /// per-resource quota) so callers can retry a transient admission
    /// rejection without guessing from the message text.
    #[error("resource exhausted: {reason}")]
    ResourceExhausted { reason: String },

    #[error("network unavailable: {resource} — {reason}")]
    NetworkUnavailable { resource: String, reason: String },

    #[error("unimplemented: {reason}")]
    Unimplemented { reason: String },

    /// A cluster capability is present but disabled by configuration
    /// (`cluster.enabled`/`migration.live.enabled`/… is false). Distinct from
    /// `Unimplemented` so callers and operators can tell "not built" from
    /// "built but switched off". Maps to `FEATURE_DISABLED` (HTTP 501,
    /// gRPC `UNIMPLEMENTED`).
    #[error("feature disabled: {feature}")]
    FeatureDisabled { feature: String },

    /// The declared deployment topology conflicts with the configured
    /// listeners (`deployment.topology` vs `[agent.grpc]`/gRPC bind). Maps to
    /// `TOPOLOGY_MISMATCH` (HTTP 409, gRPC `INVALID_ARGUMENT`).
    #[error("topology mismatch: {reason}")]
    TopologyMismatch { reason: String },

    #[error("conflict: {resource} {id}")]
    Conflict { resource: String, id: String },

    /// A read-only admission check refused the request (E09 preflight
    /// refusals). Carries the contract's machine-readable `code` so the
    /// operation row, the HTTP/gRPC surface, and alerting all key on the
    /// same token. Maps to `FAILED_PRECONDITION` (HTTP 409), which is
    /// deliberately distinct from `Conflict`/`ALREADY_EXISTS`: a
    /// precondition refusal is about the request's current state, not
    /// about an object id colliding.
    #[error("{code}: {reason}")]
    Precondition { code: String, reason: String },

    /// E09 (#936): a direct-intent attach found the disk already present in
    /// the live VMM but opened buffered. Never a success: migration/precopy
    /// would read page-cache-backed data. The caller must detach and
    /// re-attach; this error must never trigger stord detach/close because the
    /// live device already owns the session.
    #[error("disk {attachment_id} is already attached without direct I/O: {reason}")]
    AttachDiskBufferedIo {
        attachment_id: String,
        reason: String,
    },

    /// E09 (#936): the live disk matched the attach request but its
    /// `config.direct` could not be determined (missing/non-boolean, or an
    /// ambiguous id/path identity). Fail closed; never unwind the live
    /// session.
    #[error("disk {attachment_id} live open mode is unresolved: {reason}")]
    AttachDiskLiveSpecUnresolved {
        attachment_id: String,
        reason: String,
    },

    /// #1251: the live disk matched the attach request but carries a serial
    /// different from the one the caller requested. Reporting success or
    /// persisting the requested serial would make `vm-config.json` claim a
    /// guest identity the running device does not own; fail closed without
    /// persisting or unwinding the live session.
    #[error("disk {attachment_id} live serial mismatch: {reason}")]
    AttachDiskSerialMismatch {
        attachment_id: String,
        reason: String,
    },

    /// E09 (#936): an add-disk may have reached the VMM but the follow-up
    /// inspection could not establish the resulting live state. The session
    /// must be preserved because the guest may already own the device.
    #[error("disk {attachment_id} live state is unknown: {reason}")]
    AttachDiskLiveStateUnknown {
        attachment_id: String,
        reason: String,
    },

    /// E09 (#936): the add-disk was proven not to have reached the live VMM
    /// (re-inspection established absence). Only this outcome is safe to
    /// unwind by detaching/closing the stord session.
    #[error("disk attach was not applied: {reason}")]
    AttachDiskNotApplied { reason: String },

    /// ADR-053 O2c: the live network device matching an attach request could
    /// not be proven absent or matching (malformed/ambiguous `config.net`).
    /// Fail closed before or around `vm.add-net`; never claim success.
    #[error("network interface {attachment_id} live spec is unresolved: {reason}")]
    AttachNetLiveSpecUnresolved {
        attachment_id: String,
        reason: String,
    },

    /// ADR-053 O2c: a network hot-add may have reached the VMM but the
    /// follow-up inspection could not establish the resulting live state.
    /// Preserve the nwd port because the guest may already own the NIC.
    #[error("network interface {attachment_id} live state is unknown: {reason}")]
    AttachNetLiveStateUnknown {
        attachment_id: String,
        reason: String,
    },

    /// ADR-053 O2c: the network hot-add was proven not to have reached the
    /// live VMM (re-inspection established exact absence). Only this outcome
    /// is safe to unwind by detaching the newly created nwd port.
    #[error("network attach was not applied: {reason}")]
    AttachNetNotApplied { reason: String },

    #[error("stale generation: {resource} {id} — expected >= {expected}, got {got}")]
    StaleGeneration {
        resource: String,
        id: String,
        expected: String,
        got: String,
    },

    /// A peer refused the offered intent because its journal already holds
    /// a higher generation (#801). Unlike [`Self::StaleGeneration`] the
    /// structured fields are not known here — the refusal arrives as a
    /// `FAILED_PRECONDITION` status tagged with
    /// [`STALE_GENERATION_REFUSAL`] — but the consequence is
    /// the same and deterministic: this intent can never apply, so the
    /// caller must terminalise it instead of retrying.
    #[error("stale generation refused by peer: {reason}")]
    StaleGenerationRefused { reason: String },

    /// #1032: the VMM accepted the boot request (and reports `Running`), but
    /// no Linux kernel banner was observed on the serial console within the
    /// bounded liveness window, so guest execution was not proven.
    ///
    /// The VMM is deliberately left running: a boot may still complete after
    /// the window, and a create that already materialised the VMM/storage must
    /// retain it for an explicit delete or retry (`BOOT_DID_NOT_EXECUTE` is
    /// the same stable code the Core executor uses). Maps to
    /// `FAILED_PRECONDITION`, the Core code's terminal class.
    #[error("guest execution was not observed for vm {vm_id}: {detail}")]
    BootDidNotExecute { vm_id: String, detail: String },

    /// #951: the agent accepted a core-managed topology mutation but the Core
    /// journal row was still `Accepted`/`Running` when the agent's bounded
    /// wait expired. This is retryable and explicitly **not** a rejection:
    /// the operation may still complete, so the control plane must keep
    /// observing/re-dispatching it without writing a terminal `Failed` row or
    /// consuming the dispatch-retry budget. Maps to `FAILED_PRECONDITION`
    /// (HTTP 409) carrying [`CORE_OPERATION_PENDING_MARKER`].
    #[error("core operation {operation_id} is still pending after {waited_secs}s")]
    CoreOperationPending {
        operation_id: String,
        waited_secs: u64,
    },

    /// E04 snapshot refusal: the source volume is attached to a running VM
    /// that is not paused, so a consistent snapshot cannot be taken. Maps to
    /// the contract's `SNAPSHOT_IN_USE` code (HTTP 409).
    #[error("snapshot source volume {volume_id} is in use: {reason}")]
    SnapshotInUse { volume_id: String, reason: String },

    /// #1080 volume delete refusal: the volume still has a live attachment,
    /// pending session, or unconfirmed lease authority, so its backing store
    /// must not be destroyed. Maps to `VOLUME_IN_USE` (gRPC `ABORTED`),
    /// distinct from `SNAPSHOT_IN_USE` so callers can tell copy refusal from
    /// destructive-action refusal.
    #[error("volume {volume_id} is in use: {reason}")]
    VolumeInUse { volume_id: String, reason: String },

    /// E04 snapshot refusal: the backend cannot produce a snapshot (for
    /// example a remote class). Maps to `SNAPSHOT_UNSUPPORTED_BACKEND` (HTTP
    /// 501, gRPC `UNIMPLEMENTED`).
    #[error("snapshot unsupported by backend {backend} for {volume_id}: {reason}")]
    SnapshotUnsupportedBackend {
        volume_id: String,
        backend: String,
        reason: String,
    },

    /// E04 clone refusal: the destination lacks capacity for the copy. Maps
    /// to `CLONE_CAPACITY` (gRPC `RESOURCE_EXHAUSTED`, HTTP 429).
    #[error("clone capacity exceeded for {volume_id}: {reason}")]
    CloneCapacity { volume_id: String, reason: String },

    /// E04 in-doubt operation: restart found a non-terminal operation whose
    /// external side effects are unknown. Never retried blindly; surfaced for
    /// operator inspection. Maps to `OPERATION_IN_DOUBT` (HTTP 409).
    #[error("operation {operation_id} is in doubt: {reason}")]
    OperationInDoubt {
        operation_id: String,
        reason: String,
    },

    /// #1032 firmware-boot preflight: the raw boot image has a readable
    /// partition table that proves it carries no EFI system partition. The
    /// bundled edk2 firmware has no BIOS fallback, so the create is refused
    /// before the VMM process or its API socket is created. The transient
    /// runtime dir and prepared volume/NIC sessions are unwound. Maps to
    /// `BOOT_ARTIFACT_MISSING_ESP` (gRPC `FAILED_PRECONDITION`).
    #[error("firmware boot target has no EFI system partition: {detail}")]
    BootArtifactMissingEsp { detail: String },

    /// #1032 firmware-boot preflight: the boot artifact could not be
    /// inspected (unreadable image or a malformed/truncated protective-MBR
    /// GPT). Fail closed with a deterministic, non-retryable code rather
    /// than treating an unknown image shape as bootable. Maps to
    /// `BOOT_ARTIFACT_PROBE_FAILED` (gRPC `INTERNAL`).
    #[error("boot artifact probe failed: {reason}")]
    BootArtifactProbeFailed { reason: String },

    /// A control-plane volume-lease refusal or authority-loss signal (D-CL1).
    ///
    /// `code` is always the contract code the control plane (or stord) sent —
    /// `NFS_LEASE_HELD`, `NFS_LEASE_STALE`, `NFS_LEASE_FENCED`,
    /// `NFS_LEASE_SUSPECT`, `NFS_LEASE_INVALID`, `NFS_LEASE_UNAVAILABLE`, … —
    /// never a synthesized one. Keeping it a structured field (instead of
    /// flattening the message) preserves the greppable code through every
    /// rendering, including the gRPC status back to the control plane.
    #[error("volume lease refused: {code} on {volume_id} — {message}")]
    LeaseRefused {
        code: String,
        volume_id: String,
        message: String,
    },

    #[error("control plane unavailable: {reason}")]
    ControlPlaneUnavailable { reason: String },

    /// A raw gRPC status from a downstream call, preserving the status code.
    ///
    /// Flattening every RPC failure into [`Self::ControlPlaneUnavailable`]
    /// erases the distinction between a deterministic refusal (e.g.
    /// `NOT_FOUND` for a row that no longer exists) and a retryable transport
    /// failure. Callers that must make that call — such as the agent's
    /// pending-message queue — use this variant; the `From` impl converts it
    /// back to the identical [`tonic::Status`] code.
    #[error("gRPC {code:?}: {message}")]
    GrpcStatus { code: tonic::Code, message: String },

    #[error("io error on {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },

    /// A bounded operation did not finish in time. Distinct from `Internal` so
    /// callers can tell "we stopped waiting but the remote side may still be
    /// running" from a definitive failure (e.g. a Cloud Hypervisor migration
    /// call whose transfer keeps running after the agent's own wait expires).
    #[error("timed out after {secs}s: {operation}")]
    Timeout { operation: String, secs: u64 },

    /// The request was fully delivered, but no definitive response was read
    /// (the connection failed or closed mid-response). The remote side may
    /// still be acting on it, so callers must not treat this as a definitive
    /// failure — in particular they must not unpause a VM that a possibly-live
    /// migration transfer is still using.
    #[error("outcome unknown for {operation}: {reason}")]
    OutcomeUnknown { operation: String, reason: String },

    /// A failed send-migration worker was observed to have exited and Cloud
    /// Hypervisor reported the source VM resumed. This is the only post-send
    /// failure signal that proves the VMM definitively stopped the transfer.
    /// It does not by itself authorize source-side recovery: the agent must
    /// also successfully confirm the source is running via `resume_vm` before
    /// clearing the durable migration intent or reconciling the source. Every
    /// other post-send error must fail closed.
    #[error("send-migration for vm {vm_id} failed: Cloud Hypervisor resumed the source VM (the receiver aborted or the transfer errored)")]
    MigrationSourceResumed { vm_id: String },

    /// A `vm.send-migration` worker timeout under the `Cancel` strategy was
    /// proven by Cloud Hypervisor's explicit `timeout_s` diagnostic in the
    /// VMM stderr log appended after the pre-send watermark, and the source VM
    /// was observed running again through the read-only VMM lifecycle probe.
    /// Unlike [`Self::Timeout`] and [`Self::OutcomeUnknown`], this is a
    /// definite source-still-running failure: Cloud Hypervisor stopped the
    /// transfer and left the source authoritative, so the operation may
    /// terminate as `Failed` with this typed reason instead of staying
    /// outcome-unknown. Elapsed client time alone never emits this variant.
    #[error("MIGRATION_TIMEOUT_CANCELED: send-migration for vm {vm_id} hit the Cloud Hypervisor worker timeout for {timeout_s}s under Cancel; Cloud Hypervisor stopped the transfer and the source VM remains running")]
    MigrationTimeoutCanceled { vm_id: String, timeout_s: u64 },

    /// ADR-056 §6: Cloud Hypervisor classified a TLS handshake failure on the
    /// destination receive path. The destination does not observe the source
    /// VM and must never claim the source-running-proof
    /// `MIGRATION_TLS_HANDSHAKE_FAILED` precondition; this structured internal
    /// classification lets the destination cleanup worker distinguish a proven
    /// handshake failure from generic post-receive-start ambiguity without
    /// exposing a terminal typed failure code.
    #[error("migration TLS handshake failed for vm {vm_id} (stage=tls_handshake classification={classification}): {reason}")]
    MigrationTlsHandshakeFailed {
        vm_id: String,
        classification: String,
        reason: String,
    },

    #[error("internal error: {reason}")]
    Internal { reason: String },
}

pub struct ErrorCode;

/// gRPC **response-status** metadata key naming a machine-readable refusal
/// **class** carried on a `FAILED_PRECONDITION` status.
///
/// Two values are currently defined:
/// [`STALE_GENERATION_REFUSAL`] is deterministic for the offered intent
/// (terminalise it, never retry), while [`CORE_OPERATION_PENDING_MARKER`] is
/// retryable (the same operation id is still in flight; observe/retry it,
/// never terminalise it or revert topology). Consumers must key on this
/// marker, never on the human-readable message text. An unmarked
/// `FAILED_PRECONDITION` stays unclassified and keeps the historical
/// `Internal` mapping — several agent preconditions are explicitly retryable,
/// such as "create is still in flight".
pub const REFUSAL_REASON_METADATA_KEY: &str = "chv-refusal-reason";

/// gRPC **response-status** metadata key carrying the structured contract
/// code of a [`ChvError::Precondition`] refusal (for example
/// `VOLUME_MIGRATION_SOURCE_BUSY`).
///
/// Like [`REFUSAL_REASON_METADATA_KEY`], this exists so a relay hop (the
/// control plane → agent → stord path of E08) can preserve the
/// machine-readable refusal instead of re-deriving it from the message.
pub const REFUSAL_CODE_METADATA_KEY: &str = "chv-refusal-code";

/// [`REFUSAL_REASON_METADATA_KEY`] value: the offered intent's generation
/// is below the receiving journal's high-water mark. The same intent can
/// never apply, so callers must not retry it.
pub const STALE_GENERATION_REFUSAL: &str = "stale-generation";

/// [`REFUSAL_REASON_METADATA_KEY`] value: the agent accepted the mutation into
/// the Core journal, but the operation had not reached a terminal state when
/// the agent's bounded wait expired (#951). This is retryable: observe/retry
/// the same operation id and do not revert the optimistic attachment topology.
/// It must never be terminalised as `AGENT_REJECTED`, because the Core
/// operation may still complete.
pub const CORE_OPERATION_PENDING_MARKER: &str = "core-operation-pending";

/// gRPC **response-status** metadata key carrying the Core journal operation id
/// behind [`CORE_OPERATION_PENDING_MARKER`] (#951). The control plane reads it
/// to keep the typed error's `operation_id` without parsing the message text.
pub const CORE_OPERATION_ID_METADATA_KEY: &str = "x-chv-operation-id";

#[allow(non_upper_case_globals)]
impl ErrorCode {
    pub const OK: &str = "OK";
    pub const NOT_FOUND: &str = "NOT_FOUND";
    pub const ALREADY_EXISTS: &str = "ALREADY_EXISTS";
    pub const INVALID_ARGUMENT: &str = "INVALID_ARGUMENT";
    pub const BAD_REQUEST: &str = "BAD_REQUEST";
    pub const UNAUTHORIZED: &str = "UNAUTHORIZED";
    pub const ACCESS_DENIED: &str = "ACCESS_DENIED";
    pub const QUOTA_EXCEEDED: &str = "QUOTA_EXCEEDED";
    pub const BACKEND_UNAVAILABLE: &str = "BACKEND_UNAVAILABLE";
    pub const RESOURCE_EXHAUSTED: &str = "RESOURCE_EXHAUSTED";
    pub const NETWORK_UNAVAILABLE: &str = "NETWORK_UNAVAILABLE";
    pub const UNIMPLEMENTED: &str = "UNIMPLEMENTED";
    pub const FEATURE_DISABLED: &str = "FEATURE_DISABLED";
    pub const TOPOLOGY_MISMATCH: &str = "TOPOLOGY_MISMATCH";
    pub const CONFLICT: &str = "CONFLICT";
    pub const FAILED_PRECONDITION: &str = "FAILED_PRECONDITION";
    pub const ATTACH_DISK_BUFFERED_IO: &str = "ATTACH_DISK_BUFFERED_IO";
    pub const ATTACH_DISK_LIVE_SPEC_UNRESOLVED: &str = "ATTACH_DISK_LIVE_SPEC_UNRESOLVED";
    pub const ATTACH_DISK_SERIAL_MISMATCH: &str = "ATTACH_DISK_SERIAL_MISMATCH";
    pub const ATTACH_DISK_LIVE_STATE_UNKNOWN: &str = "ATTACH_DISK_LIVE_STATE_UNKNOWN";
    pub const ATTACH_DISK_NOT_APPLIED: &str = "ATTACH_DISK_NOT_APPLIED";
    pub const ATTACH_NET_LIVE_SPEC_UNRESOLVED: &str = "ATTACH_NET_LIVE_SPEC_UNRESOLVED";
    pub const ATTACH_NET_LIVE_STATE_UNKNOWN: &str = "ATTACH_NET_LIVE_STATE_UNKNOWN";
    pub const ATTACH_NET_NOT_APPLIED: &str = "ATTACH_NET_NOT_APPLIED";
    /// #1081: a node-local volume was offered to a VM on another node.
    /// The BFF/control-plane accept boundary refuses synchronously with
    /// HTTP 409 and journals no operation.
    pub const VOLUME_NODE_MISMATCH: &str = "VOLUME_NODE_MISMATCH";
    pub const STALE_GENERATION: &str = "STALE_GENERATION";
    pub const CORE_OPERATION_PENDING: &str = "CORE_OPERATION_PENDING";
    pub const BOOT_DID_NOT_EXECUTE: &str = "BOOT_DID_NOT_EXECUTE";
    pub const SNAPSHOT_IN_USE: &str = "SNAPSHOT_IN_USE";
    pub const VOLUME_IN_USE: &str = "VOLUME_IN_USE";
    pub const SNAPSHOT_UNSUPPORTED_BACKEND: &str = "SNAPSHOT_UNSUPPORTED_BACKEND";
    pub const CLONE_CAPACITY: &str = "CLONE_CAPACITY";
    pub const OPERATION_IN_DOUBT: &str = "OPERATION_IN_DOUBT";
    pub const BOOT_ARTIFACT_MISSING_ESP: &str = "BOOT_ARTIFACT_MISSING_ESP";
    pub const BOOT_ARTIFACT_PROBE_FAILED: &str = "BOOT_ARTIFACT_PROBE_FAILED";
    pub const NFS_LEASE: &str = "NFS_LEASE";
    /// E09 (ADR-033 §3 / `chv-live-migration-v1` §5.1): `pause_first=true`
    /// was sent with `mode=shared_storage_memory`. Request-validation
    /// refusal; the legacy `local_precopy` gate keeps its existing 400.
    pub const MIGRATION_PAUSE_FIRST_UNSUPPORTED: &str = "MIGRATION_PAUSE_FIRST_UNSUPPORTED";
    /// Issue #1247: a send-migration timed out under `Cancel` and the source
    /// was confirmed running again. Definite terminal failure, not
    /// `OUTCOME_UNKNOWN`.
    pub const MIGRATION_TIMEOUT_CANCELED: &str = "MIGRATION_TIMEOUT_CANCELED";
    /// #1249: a legacy NMI dispatch failed ambiguously (transport loss,
    /// timeout, or lost acknowledgement) after the guest may already have
    /// received the interrupt. The operation is terminal and must never be
    /// automatically retried/re-delivered.
    pub const INJECT_NMI_VM_OUTCOME_UNKNOWN: &str = "INJECT_NMI_VM_OUTCOME_UNKNOWN";
    pub const CONTROL_PLANE_UNAVAILABLE: &str = "CONTROL_PLANE_UNAVAILABLE";
    pub const IO: &str = "IO_ERROR";
    pub const TIMEOUT: &str = "TIMEOUT";
    pub const OUTCOME_UNKNOWN: &str = "OUTCOME_UNKNOWN";
    pub const INTERNAL: &str = "INTERNAL_ERROR";
}

impl ChvError {
    pub fn error_code(&self) -> &'static str {
        match self {
            ChvError::NotFound { .. } => ErrorCode::NOT_FOUND,
            ChvError::AlreadyExists { .. } => ErrorCode::ALREADY_EXISTS,
            ChvError::InvalidArgument { .. } => ErrorCode::INVALID_ARGUMENT,
            ChvError::BadRequest { .. } => ErrorCode::BAD_REQUEST,
            ChvError::Unauthorized { .. } => ErrorCode::UNAUTHORIZED,
            ChvError::AccessDenied { .. } => ErrorCode::ACCESS_DENIED,
            ChvError::QuotaExceeded { .. } => ErrorCode::QUOTA_EXCEEDED,
            ChvError::BackendUnavailable { .. } => ErrorCode::BACKEND_UNAVAILABLE,
            ChvError::ResourceExhausted { .. } => ErrorCode::RESOURCE_EXHAUSTED,
            ChvError::NetworkUnavailable { .. } => ErrorCode::NETWORK_UNAVAILABLE,
            ChvError::Unimplemented { .. } => ErrorCode::UNIMPLEMENTED,
            ChvError::Precondition { .. } => ErrorCode::FAILED_PRECONDITION,
            ChvError::FeatureDisabled { .. } => ErrorCode::FEATURE_DISABLED,
            ChvError::TopologyMismatch { .. } => ErrorCode::TOPOLOGY_MISMATCH,
            ChvError::Conflict { .. } => ErrorCode::CONFLICT,
            ChvError::AttachDiskBufferedIo { .. } => ErrorCode::ATTACH_DISK_BUFFERED_IO,
            ChvError::AttachDiskLiveSpecUnresolved { .. } => {
                ErrorCode::ATTACH_DISK_LIVE_SPEC_UNRESOLVED
            }
            ChvError::AttachDiskSerialMismatch { .. } => ErrorCode::ATTACH_DISK_SERIAL_MISMATCH,
            ChvError::AttachDiskLiveStateUnknown { .. } => {
                ErrorCode::ATTACH_DISK_LIVE_STATE_UNKNOWN
            }
            ChvError::AttachDiskNotApplied { .. } => ErrorCode::ATTACH_DISK_NOT_APPLIED,
            ChvError::AttachNetLiveSpecUnresolved { .. } => {
                ErrorCode::ATTACH_NET_LIVE_SPEC_UNRESOLVED
            }
            ChvError::AttachNetLiveStateUnknown { .. } => ErrorCode::ATTACH_NET_LIVE_STATE_UNKNOWN,
            ChvError::AttachNetNotApplied { .. } => ErrorCode::ATTACH_NET_NOT_APPLIED,
            ChvError::StaleGeneration { .. } => ErrorCode::STALE_GENERATION,
            ChvError::StaleGenerationRefused { .. } => ErrorCode::STALE_GENERATION,
            ChvError::CoreOperationPending { .. } => ErrorCode::CORE_OPERATION_PENDING,
            ChvError::BootDidNotExecute { .. } => ErrorCode::BOOT_DID_NOT_EXECUTE,
            ChvError::SnapshotInUse { .. } => ErrorCode::SNAPSHOT_IN_USE,
            ChvError::VolumeInUse { .. } => ErrorCode::VOLUME_IN_USE,
            ChvError::SnapshotUnsupportedBackend { .. } => ErrorCode::SNAPSHOT_UNSUPPORTED_BACKEND,
            ChvError::CloneCapacity { .. } => ErrorCode::CLONE_CAPACITY,
            ChvError::OperationInDoubt { .. } => ErrorCode::OPERATION_IN_DOUBT,
            ChvError::BootArtifactMissingEsp { .. } => ErrorCode::BOOT_ARTIFACT_MISSING_ESP,
            ChvError::BootArtifactProbeFailed { .. } => ErrorCode::BOOT_ARTIFACT_PROBE_FAILED,
            ChvError::LeaseRefused { .. } => ErrorCode::NFS_LEASE,
            ChvError::ControlPlaneUnavailable { .. } => ErrorCode::CONTROL_PLANE_UNAVAILABLE,
            ChvError::GrpcStatus { code, .. } => match code {
                tonic::Code::NotFound => ErrorCode::NOT_FOUND,
                tonic::Code::AlreadyExists => ErrorCode::ALREADY_EXISTS,
                tonic::Code::InvalidArgument => ErrorCode::INVALID_ARGUMENT,
                tonic::Code::Unauthenticated => ErrorCode::UNAUTHORIZED,
                tonic::Code::PermissionDenied => ErrorCode::ACCESS_DENIED,
                tonic::Code::ResourceExhausted => ErrorCode::RESOURCE_EXHAUSTED,
                tonic::Code::Unavailable | tonic::Code::DeadlineExceeded => {
                    ErrorCode::CONTROL_PLANE_UNAVAILABLE
                }
                tonic::Code::Unimplemented => ErrorCode::UNIMPLEMENTED,
                tonic::Code::FailedPrecondition => ErrorCode::FAILED_PRECONDITION,
                _ => ErrorCode::INTERNAL,
            },
            ChvError::Io { .. } => ErrorCode::IO,
            ChvError::Timeout { .. } => ErrorCode::TIMEOUT,
            ChvError::OutcomeUnknown { .. } => ErrorCode::OUTCOME_UNKNOWN,
            ChvError::MigrationSourceResumed { .. } => ErrorCode::INTERNAL,
            ChvError::MigrationTimeoutCanceled { .. } => ErrorCode::MIGRATION_TIMEOUT_CANCELED,
            ChvError::MigrationTlsHandshakeFailed { .. } => ErrorCode::INTERNAL,
            ChvError::Internal { .. } => ErrorCode::INTERNAL,
        }
    }

    pub fn status(&self) -> &'static str {
        "error"
    }

    pub fn to_result_fields(&self) -> (&'static str, &'static str, String) {
        (self.status(), self.error_code(), self.to_string())
    }

    pub fn ok_result_fields() -> (&'static str, &'static str, String) {
        (ErrorCode::OK, ErrorCode::OK, String::new())
    }
}

impl From<ChvError> for tonic::Status {
    fn from(err: ChvError) -> tonic::Status {
        match &err {
            ChvError::NotFound { resource, id } => {
                tonic::Status::not_found(format!("{resource} {id}"))
            }
            ChvError::AlreadyExists { resource, id } => {
                tonic::Status::already_exists(format!("{resource} {id}"))
            }
            ChvError::InvalidArgument { field, reason } => {
                tonic::Status::invalid_argument(format!("{field}: {reason}"))
            }
            ChvError::BadRequest { reason } => tonic::Status::invalid_argument(reason.clone()),
            ChvError::AccessDenied { resource, reason } => {
                tonic::Status::permission_denied(format!("{resource}: {reason}"))
            }
            ChvError::Unauthorized { .. } => tonic::Status::unauthenticated("unauthorized"),
            ChvError::QuotaExceeded { resource, .. } => {
                tonic::Status::resource_exhausted(format!("{resource} quota exceeded"))
            }
            ChvError::Conflict { resource, id } => {
                tonic::Status::already_exists(format!("{resource} {id}"))
            }
            ChvError::Precondition { code, reason } => {
                let mut status = tonic::Status::failed_precondition(format!("{code}: {reason}"));
                if let Ok(value) = tonic::metadata::MetadataValue::try_from(code.as_str()) {
                    status
                        .metadata_mut()
                        .insert(REFUSAL_CODE_METADATA_KEY, value);
                }
                status
            }
            ChvError::AttachDiskBufferedIo {
                attachment_id,
                reason,
            } => tonic::Status::failed_precondition(format!(
                "{}: disk {attachment_id} is already attached without direct I/O: {reason}",
                ErrorCode::ATTACH_DISK_BUFFERED_IO
            )),
            ChvError::AttachDiskLiveSpecUnresolved {
                attachment_id,
                reason,
            } => tonic::Status::failed_precondition(format!(
                "{}: disk {attachment_id} live open mode is unresolved: {reason}",
                ErrorCode::ATTACH_DISK_LIVE_SPEC_UNRESOLVED
            )),
            ChvError::AttachDiskSerialMismatch {
                attachment_id,
                reason,
            } => tonic::Status::failed_precondition(format!(
                "{}: disk {attachment_id} live serial mismatch: {reason}",
                ErrorCode::ATTACH_DISK_SERIAL_MISMATCH
            )),
            ChvError::AttachDiskLiveStateUnknown {
                attachment_id,
                reason,
            } => tonic::Status::failed_precondition(format!(
                "{}: disk {attachment_id} live state is unknown: {reason}",
                ErrorCode::ATTACH_DISK_LIVE_STATE_UNKNOWN
            )),
            ChvError::AttachDiskNotApplied { reason } => tonic::Status::internal(format!(
                "{}: disk attach was not applied: {reason}",
                ErrorCode::ATTACH_DISK_NOT_APPLIED
            )),
            ChvError::AttachNetLiveSpecUnresolved {
                attachment_id,
                reason,
            } => tonic::Status::failed_precondition(format!(
                "{}: network interface {attachment_id} live spec is unresolved: {reason}",
                ErrorCode::ATTACH_NET_LIVE_SPEC_UNRESOLVED
            )),
            ChvError::AttachNetLiveStateUnknown {
                attachment_id,
                reason,
            } => tonic::Status::failed_precondition(format!(
                "{}: network interface {attachment_id} live state is unknown: {reason}",
                ErrorCode::ATTACH_NET_LIVE_STATE_UNKNOWN
            )),
            ChvError::AttachNetNotApplied { reason } => tonic::Status::internal(format!(
                "{}: network attach was not applied: {reason}",
                ErrorCode::ATTACH_NET_NOT_APPLIED
            )),
            ChvError::StaleGeneration {
                resource,
                id,
                expected,
                got,
            } => tonic::Status::failed_precondition(format!(
                "stale generation on {resource} {id}: expected >= {expected}, got {got}"
            )),
            // #801: keep the machine-readable marker on the way out, so a
            // refusal relayed through another hop is still terminal for
            // the receiving control plane instead of re-entering the
            // retry arm as a generic `Internal`.
            ChvError::StaleGenerationRefused { reason } => {
                let mut status = tonic::Status::failed_precondition(reason.clone());
                status.metadata_mut().insert(
                    REFUSAL_REASON_METADATA_KEY,
                    tonic::metadata::MetadataValue::from_static(STALE_GENERATION_REFUSAL),
                );
                status
            }
            // #951: a still-pending Core operation is retryable, but it is
            // not a generic `unavailable` (that would flatten to `Internal`
            // downstream) and it is not a rejection. Keep `FAILED_PRECONDITION`
            // plus the same machine-readable marker shape as the
            // stale-generation refusal, and carry the Core operation id in
            // dedicated metadata so the control plane can re-dispatch without
            // parsing the message.
            ChvError::CoreOperationPending {
                operation_id,
                waited_secs,
            } => {
                let mut status = tonic::Status::failed_precondition(format!(
                    "core operation {operation_id} is still pending after {waited_secs}s"
                ));
                status.metadata_mut().insert(
                    REFUSAL_REASON_METADATA_KEY,
                    tonic::metadata::MetadataValue::from_static(CORE_OPERATION_PENDING_MARKER),
                );
                if let Ok(value) = operation_id.parse() {
                    status
                        .metadata_mut()
                        .insert(CORE_OPERATION_ID_METADATA_KEY, value);
                }
                status
            }
            ChvError::SnapshotInUse { volume_id, reason } => {
                tonic::Status::aborted(format!("{volume_id}: {reason}"))
            }
            ChvError::VolumeInUse { volume_id, reason } => {
                tonic::Status::aborted(format!("{volume_id}: {reason}"))
            }
            ChvError::BootDidNotExecute { vm_id, detail } => {
                tonic::Status::failed_precondition(format!(
                    "{}: guest execution was not observed for vm {vm_id}: {detail}",
                    ErrorCode::BOOT_DID_NOT_EXECUTE
                ))
            }
            ChvError::SnapshotUnsupportedBackend {
                volume_id,
                backend,
                reason,
            } => tonic::Status::unimplemented(format!(
                "{volume_id}: backend {backend} cannot snapshot: {reason}"
            )),
            ChvError::CloneCapacity { volume_id, reason } => {
                tonic::Status::resource_exhausted(format!("{volume_id}: {reason}"))
            }
            ChvError::OperationInDoubt {
                operation_id,
                reason,
            } => tonic::Status::aborted(format!("{operation_id}: {reason}")),
            ChvError::BootArtifactMissingEsp { detail } => tonic::Status::failed_precondition(
                format!("{}: {detail}", ErrorCode::BOOT_ARTIFACT_MISSING_ESP),
            ),
            ChvError::BootArtifactProbeFailed { reason } => tonic::Status::internal(format!(
                "{}: {reason}",
                ErrorCode::BOOT_ARTIFACT_PROBE_FAILED
            )),
            ChvError::LeaseRefused {
                code,
                volume_id,
                message,
            } => {
                let text = format!("{code} on {volume_id}: {message}");
                match code.as_str() {
                    "NFS_LEASE_HELD" => tonic::Status::already_exists(text),
                    "NFS_LEASE_INVALID" => tonic::Status::invalid_argument(text),
                    "NFS_LEASE_UNAVAILABLE" => tonic::Status::unavailable(text),
                    _ => tonic::Status::failed_precondition(text),
                }
            }
            ChvError::BackendUnavailable { backend, .. } => {
                tonic::Status::unavailable(format!("{backend} unavailable"))
            }
            ChvError::ResourceExhausted { reason } => {
                tonic::Status::resource_exhausted(reason.clone())
            }
            ChvError::ControlPlaneUnavailable { .. } => {
                tonic::Status::unavailable("control plane unavailable")
            }
            ChvError::GrpcStatus { code, message } => tonic::Status::new(*code, message.clone()),
            ChvError::NetworkUnavailable { resource, .. } => {
                tonic::Status::unavailable(format!("{resource} unavailable"))
            }
            ChvError::Unimplemented { reason } => tonic::Status::unimplemented(reason.clone()),
            ChvError::FeatureDisabled { feature } => {
                tonic::Status::unimplemented(format!("feature disabled: {feature}"))
            }
            ChvError::TopologyMismatch { reason } => {
                tonic::Status::invalid_argument(format!("topology mismatch: {reason}"))
            }
            ChvError::Timeout { operation, secs } => {
                tonic::Status::deadline_exceeded(format!("{operation} timed out after {secs}s"))
            }
            ChvError::OutcomeUnknown { .. } => tonic::Status::internal("operation outcome unknown"),
            ChvError::MigrationTimeoutCanceled { vm_id, timeout_s } => {
                tonic::Status::internal(format!(
                    "{}: send-migration for vm {vm_id} timed out after {timeout_s}s under Cancel; source VM remains running",
                    ErrorCode::MIGRATION_TIMEOUT_CANCELED
                ))
            }
            ChvError::Io { .. }
            | ChvError::MigrationSourceResumed { .. }
            | ChvError::MigrationTlsHandshakeFailed { .. }
            | ChvError::Internal { .. } => tonic::Status::internal("internal error"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #378 §7 fast-fail piece: the `Unimplemented` variant must keep
    /// the error's identity through every structured rendering — the
    /// structured error code (consumed by e.g. nwd's `ResultMeta`
    /// rendering via `to_result_fields`), the Display text (which rides
    /// the operations row's `error_message`), and the tonic round-trip
    /// (`From<ChvError> for tonic::Status` maps it back to
    /// `Code::Unimplemented`, never the generic internal flattening).
    #[test]
    fn unimplemented_variant_preserves_identity_in_structured_renderings() {
        let err = ChvError::Unimplemented {
            reason: "snapshot_volume failed: status: Unimplemented, message: \
                     \"snapshot_volume is unsupported in core-managed mode\""
                .to_string(),
        };

        assert_eq!(err.error_code(), ErrorCode::UNIMPLEMENTED);
        assert_eq!(ErrorCode::UNIMPLEMENTED, "UNIMPLEMENTED");

        let (status, code, message) = err.to_result_fields();
        assert_eq!(status, "error");
        assert_eq!(code, ErrorCode::UNIMPLEMENTED);
        assert!(
            message.contains("snapshot_volume is unsupported in core-managed mode"),
            "the refusal text must ride the Display rendering: {message}"
        );
        assert!(
            message.starts_with("unimplemented: "),
            "the Display names the class: {message}"
        );

        let tonic_status = tonic::Status::from(err);
        assert_eq!(tonic_status.code(), tonic::Code::Unimplemented);
    }

    /// #801: the typed stale-generation refusal must keep its identity on
    /// every rendering — the structured code (written into the operation
    /// row), the Display text (operator-facing cause), and the tonic
    /// round-trip, which must carry the machine-readable marker so a
    /// relayed refusal stays terminal downstream.
    #[test]
    fn stale_generation_refused_preserves_identity_in_structured_renderings() {
        let err = ChvError::StaleGenerationRefused {
            reason:
                "stop_vm failed: stale generation for vm vm-1: offered 100 is below journaled 101"
                    .to_string(),
        };

        assert_eq!(err.error_code(), ErrorCode::STALE_GENERATION);
        let (status, code, message) = err.to_result_fields();
        assert_eq!(status, "error");
        assert_eq!(code, ErrorCode::STALE_GENERATION);
        assert!(
            message.contains("offered 100 is below journaled 101"),
            "the refusal text must ride the Display rendering: {message}"
        );

        let tonic_status = tonic::Status::from(err);
        assert_eq!(tonic_status.code(), tonic::Code::FailedPrecondition);
        assert_eq!(
            tonic_status
                .metadata()
                .get(REFUSAL_REASON_METADATA_KEY)
                .expect("refusal marker")
                .to_str()
                .unwrap(),
            STALE_GENERATION_REFUSAL
        );
    }

    /// #951: a still-pending Core topology operation is retryable and
    /// explicitly not a rejection. It must keep its own structured code, map
    /// to `FAILED_PRECONDITION` (never `UNAVAILABLE`), carry the pending
    /// marker, and name the Core operation id in both the message and
    /// dedicated metadata.
    #[test]
    fn core_operation_pending_preserves_identity_in_structured_renderings() {
        let err = ChvError::CoreOperationPending {
            operation_id: "core-op-951".to_string(),
            waited_secs: 20,
        };

        assert_eq!(err.error_code(), ErrorCode::CORE_OPERATION_PENDING);
        let (status, code, message) = err.to_result_fields();
        assert_eq!(status, "error");
        assert_eq!(code, ErrorCode::CORE_OPERATION_PENDING);
        assert!(
            message.contains("core-op-951") && message.contains("20s"),
            "the Display must name the operation and wait: {message}"
        );

        let tonic_status = tonic::Status::from(err);
        assert_eq!(tonic_status.code(), tonic::Code::FailedPrecondition);
        assert!(
            tonic_status.message().contains("core-op-951"),
            "{}",
            tonic_status.message()
        );
        assert_eq!(
            tonic_status
                .metadata()
                .get(REFUSAL_REASON_METADATA_KEY)
                .expect("pending marker")
                .to_str()
                .unwrap(),
            CORE_OPERATION_PENDING_MARKER
        );
        assert_eq!(
            tonic_status
                .metadata()
                .get(CORE_OPERATION_ID_METADATA_KEY)
                .expect("operation id metadata")
                .to_str()
                .unwrap(),
            "core-op-951"
        );
    }

    /// #1032: a boot-liveness failure keeps the Core executor's stable code,
    /// renders the human-readable "guest execution was not observed" wording,
    /// and maps to `FAILED_PRECONDITION` (the Core code's terminal class).
    #[test]
    fn boot_did_not_execute_preserves_code_and_maps_to_failed_precondition() {
        let err = ChvError::BootDidNotExecute {
            vm_id: "vm-1".to_string(),
            detail: "no Linux kernel banner appeared on the serial console within 15s".to_string(),
        };
        assert_eq!(err.error_code(), ErrorCode::BOOT_DID_NOT_EXECUTE);
        assert_eq!(err.error_code(), "BOOT_DID_NOT_EXECUTE");
        let (status, code, message) = err.to_result_fields();
        assert_eq!(status, "error");
        assert_eq!(code, ErrorCode::BOOT_DID_NOT_EXECUTE);
        assert!(
            message.contains("guest execution was not observed"),
            "{message}"
        );
        assert!(!message.contains("did not execute"), "{message}");

        let tonic_status = tonic::Status::from(err);
        assert_eq!(tonic_status.code(), tonic::Code::FailedPrecondition);
        assert!(
            tonic_status
                .message()
                .starts_with("BOOT_DID_NOT_EXECUTE: guest execution was not observed"),
            "{}",
            tonic_status.message()
        );
    }

    /// E04: snapshot/clone refusals keep their contract code through the
    /// structured error code and map to the documented gRPC status class.
    #[test]
    fn e04_snapshot_clone_errors_preserve_contract_codes() {
        let in_use = ChvError::SnapshotInUse {
            volume_id: "vol-a".to_string(),
            reason: "attached to a running VM".to_string(),
        };
        assert_eq!(in_use.error_code(), ErrorCode::SNAPSHOT_IN_USE);
        assert_eq!(tonic::Status::from(in_use).code(), tonic::Code::Aborted);

        // #1080: volume-delete refusal keeps a distinct code from the
        // snapshot copy refusal while mapping to the same gRPC class.
        let volume_in_use = ChvError::VolumeInUse {
            volume_id: "vol-a".to_string(),
            reason: "attached to a VM".to_string(),
        };
        assert_eq!(volume_in_use.error_code(), ErrorCode::VOLUME_IN_USE);
        assert_eq!(volume_in_use.error_code(), "VOLUME_IN_USE");
        assert_eq!(
            tonic::Status::from(volume_in_use).code(),
            tonic::Code::Aborted
        );

        let unsupported = ChvError::SnapshotUnsupportedBackend {
            volume_id: "vol-a".to_string(),
            backend: "remote".to_string(),
            reason: "no snapshot primitive".to_string(),
        };
        assert_eq!(
            unsupported.error_code(),
            ErrorCode::SNAPSHOT_UNSUPPORTED_BACKEND
        );
        assert_eq!(
            tonic::Status::from(unsupported).code(),
            tonic::Code::Unimplemented
        );

        let capacity = ChvError::CloneCapacity {
            volume_id: "vol-b".to_string(),
            reason: "destination full".to_string(),
        };
        assert_eq!(capacity.error_code(), ErrorCode::CLONE_CAPACITY);
        assert_eq!(
            tonic::Status::from(capacity).code(),
            tonic::Code::ResourceExhausted
        );

        let in_doubt = ChvError::OperationInDoubt {
            operation_id: "op-1".to_string(),
            reason: "restart found an unknown side effect".to_string(),
        };
        assert_eq!(in_doubt.error_code(), ErrorCode::OPERATION_IN_DOUBT);
        assert_eq!(tonic::Status::from(in_doubt).code(), tonic::Code::Aborted);

        // #939: a copy-time capacity failure uses the existing
        // resource-exhausted class, not `BACKEND_UNAVAILABLE`, on both the
        // structured code and the gRPC status.
        let exhausted = ChvError::ResourceExhausted {
            reason: "CAPACITY_EXHAUSTED: failed to copy file: No space left on device".to_string(),
        };
        assert_eq!(exhausted.error_code(), ErrorCode::RESOURCE_EXHAUSTED);
        assert_eq!(
            tonic::Status::from(exhausted).code(),
            tonic::Code::ResourceExhausted
        );
    }

    /// E00: a built-but-disabled cluster feature is `FEATURE_DISABLED`, not
    /// the generic `UNIMPLEMENTED` code, and still maps to gRPC
    /// `UNIMPLEMENTED`.
    #[test]
    fn feature_disabled_preserves_its_code_and_maps_to_unimplemented() {
        let err = ChvError::FeatureDisabled {
            feature: "migration.live".to_string(),
        };
        assert_eq!(err.error_code(), ErrorCode::FEATURE_DISABLED);
        assert_eq!(err.error_code(), "FEATURE_DISABLED");
        let (_, code, message) = err.to_result_fields();
        assert_eq!(code, ErrorCode::FEATURE_DISABLED);
        assert!(message.contains("migration.live"), "{message}");
        assert_eq!(tonic::Status::from(err).code(), tonic::Code::Unimplemented);
    }

    /// E00: a topology declaration that disagrees with the listeners is
    /// `TOPOLOGY_MISMATCH` and maps to gRPC `INVALID_ARGUMENT`.
    #[test]
    fn topology_mismatch_preserves_its_code_and_maps_to_invalid_argument() {
        let err = ChvError::TopologyMismatch {
            reason: "multi-host with a loopback bind".to_string(),
        };
        assert_eq!(err.error_code(), ErrorCode::TOPOLOGY_MISMATCH);
        assert_eq!(err.error_code(), "TOPOLOGY_MISMATCH");
        assert_eq!(
            tonic::Status::from(err).code(),
            tonic::Code::InvalidArgument
        );
    }

    /// E09 (#936): each attach-disk refusal keeps its distinct typed code and
    /// gRPC `FAILED_PRECONDITION` so the refusal identity survives the
    /// Core/agent surfaces instead of collapsing to `INTERNAL`.
    #[test]
    fn attach_disk_refusals_preserve_their_codes_and_map_to_failed_precondition() {
        let buffered = ChvError::AttachDiskBufferedIo {
            attachment_id: "vol-1".to_string(),
            reason: "the live device is buffered".to_string(),
        };
        assert_eq!(buffered.error_code(), ErrorCode::ATTACH_DISK_BUFFERED_IO);
        assert_eq!(
            tonic::Status::from(buffered).code(),
            tonic::Code::FailedPrecondition
        );

        let unresolved = ChvError::AttachDiskLiveSpecUnresolved {
            attachment_id: "vol-1".to_string(),
            reason: "config.direct is not a boolean".to_string(),
        };
        assert_eq!(
            unresolved.error_code(),
            ErrorCode::ATTACH_DISK_LIVE_SPEC_UNRESOLVED
        );
        assert_eq!(
            tonic::Status::from(unresolved).code(),
            tonic::Code::FailedPrecondition
        );

        let serial_mismatch = ChvError::AttachDiskSerialMismatch {
            attachment_id: "vol-1".to_string(),
            reason: "the live serial differs".to_string(),
        };
        assert_eq!(
            serial_mismatch.error_code(),
            ErrorCode::ATTACH_DISK_SERIAL_MISMATCH
        );
        assert_eq!(
            tonic::Status::from(serial_mismatch).code(),
            tonic::Code::FailedPrecondition
        );

        let unknown = ChvError::AttachDiskLiveStateUnknown {
            attachment_id: "vol-1".to_string(),
            reason: "re-inspection failed".to_string(),
        };
        assert_eq!(
            unknown.error_code(),
            ErrorCode::ATTACH_DISK_LIVE_STATE_UNKNOWN
        );
        assert_eq!(
            tonic::Status::from(unknown).code(),
            tonic::Code::FailedPrecondition
        );

        let not_applied = ChvError::AttachDiskNotApplied {
            reason: "re-inspection proved absence".to_string(),
        };
        assert_eq!(not_applied.error_code(), ErrorCode::ATTACH_DISK_NOT_APPLIED);
        assert_eq!(
            tonic::Status::from(not_applied).code(),
            tonic::Code::Internal
        );
    }

    /// ADR-053 O2c: each live NIC attach refusal keeps its distinct typed code.
    #[test]
    fn attach_net_refusals_preserve_their_codes_and_map_to_failed_precondition() {
        let unresolved = ChvError::AttachNetLiveSpecUnresolved {
            attachment_id: "nic-1".to_string(),
            reason: "config.net is ambiguous".to_string(),
        };
        assert_eq!(
            unresolved.error_code(),
            ErrorCode::ATTACH_NET_LIVE_SPEC_UNRESOLVED
        );
        assert_eq!(
            tonic::Status::from(unresolved).code(),
            tonic::Code::FailedPrecondition
        );
        let unknown = ChvError::AttachNetLiveStateUnknown {
            attachment_id: "nic-1".to_string(),
            reason: "re-inspection failed".to_string(),
        };
        assert_eq!(
            unknown.error_code(),
            ErrorCode::ATTACH_NET_LIVE_STATE_UNKNOWN
        );
        assert_eq!(
            tonic::Status::from(unknown).code(),
            tonic::Code::FailedPrecondition
        );
        let not_applied = ChvError::AttachNetNotApplied {
            reason: "re-inspection proved absence".to_string(),
        };
        assert_eq!(not_applied.error_code(), ErrorCode::ATTACH_NET_NOT_APPLIED);
        assert_eq!(
            tonic::Status::from(not_applied).code(),
            tonic::Code::Internal
        );
    }

    /// E09 (`chv-live-migration-v1` §5.2): a preflight refusal is
    /// `FAILED_PRECONDITION` on both surfaces, and the contract code survives
    /// as the structured error code so the operation row and alerting can key
    /// on it.
    #[test]
    fn precondition_preserves_the_contract_code_and_maps_to_failed_precondition() {
        let err = ChvError::Precondition {
            code: "MIGRATION_DEST_PATH_MISMATCH".to_string(),
            reason: "volume vol-1 exports differ".to_string(),
        };
        assert_eq!(err.error_code(), ErrorCode::FAILED_PRECONDITION);
        assert_eq!(err.error_code(), "FAILED_PRECONDITION");
        let (status, code, message) = err.to_result_fields();
        assert_eq!(status, "error");
        assert_eq!(code, ErrorCode::FAILED_PRECONDITION);
        assert!(
            message.starts_with("MIGRATION_DEST_PATH_MISMATCH: "),
            "the contract code leads the Display rendering: {message}"
        );
        let tonic_status = tonic::Status::from(err);
        assert_eq!(tonic_status.code(), tonic::Code::FailedPrecondition);
        assert!(
            tonic_status
                .message()
                .contains("MIGRATION_DEST_PATH_MISMATCH"),
            "{}",
            tonic_status.message()
        );
    }

    /// #1032: the firmware-boot image-shape refusals carry stable codes
    /// across the structured rendering and the gRPC status. A missing ESP is
    /// a precondition refusal; a probe failure is a deterministic local
    /// inspection failure (never a retry-class backend outage).
    #[test]
    fn firmware_boot_artifact_codes_survive_structured_and_grpc_renderings() {
        let missing = ChvError::BootArtifactMissingEsp {
            detail: "root.img: MBR partition types [0x83] contain no ESP".to_string(),
        };
        assert_eq!(missing.error_code(), ErrorCode::BOOT_ARTIFACT_MISSING_ESP);
        assert_eq!(missing.error_code(), "BOOT_ARTIFACT_MISSING_ESP");
        let (status, code, message) = missing.to_result_fields();
        assert_eq!(status, "error");
        assert_eq!(code, ErrorCode::BOOT_ARTIFACT_MISSING_ESP);
        assert!(message.contains("root.img"), "{message}");
        let tonic_status = tonic::Status::from(missing);
        assert_eq!(tonic_status.code(), tonic::Code::FailedPrecondition);
        assert!(
            tonic_status
                .message()
                .contains(ErrorCode::BOOT_ARTIFACT_MISSING_ESP),
            "{}",
            tonic_status.message()
        );

        let probe = ChvError::BootArtifactProbeFailed {
            reason: "root.img: short read of LBA0".to_string(),
        };
        assert_eq!(probe.error_code(), ErrorCode::BOOT_ARTIFACT_PROBE_FAILED);
        assert_eq!(probe.error_code(), "BOOT_ARTIFACT_PROBE_FAILED");
        let (_, code, message) = probe.to_result_fields();
        assert_eq!(code, ErrorCode::BOOT_ARTIFACT_PROBE_FAILED);
        assert!(message.contains("short read"), "{message}");
        let tonic_status = tonic::Status::from(probe);
        assert_eq!(tonic_status.code(), tonic::Code::Internal);
        assert!(
            tonic_status
                .message()
                .contains(ErrorCode::BOOT_ARTIFACT_PROBE_FAILED),
            "{}",
            tonic_status.message()
        );
    }

    /// The CH-resumed signal is intentionally an `INTERNAL`-class error: the
    /// send still failed, and only the source agent's recovery policy may use
    /// the typed variant. Its structured rendering must keep the VM identity
    /// and diagnosis, while the gRPC surface stays a non-retryable internal
    /// failure rather than inventing a new public error code.
    #[test]
    fn migration_source_resumed_has_internal_taxonomy() {
        let err = ChvError::MigrationSourceResumed {
            vm_id: "vm-1".to_string(),
        };
        assert_eq!(err.error_code(), ErrorCode::INTERNAL);
        let (status, code, message) = err.to_result_fields();
        assert_eq!(status, "error");
        assert_eq!(code, ErrorCode::INTERNAL);
        assert!(message.contains("vm-1"), "{message}");
        assert!(message.contains("resumed the source VM"), "{message}");

        let tonic_status = tonic::Status::from(err);
        assert_eq!(tonic_status.code(), tonic::Code::Internal);
        assert_eq!(tonic_status.message(), "internal error");
    }
    /// E08: a coded refusal keeps its contract code as the machine-readable
    /// code, and the transport class is `FAILED_PRECONDITION` (409) so a
    /// caller never retries it as a transient failure.
    #[test]
    fn precondition_keeps_the_contract_code_and_maps_to_failed_precondition() {
        let err = ChvError::Precondition {
            code: "VOLUME_MIGRATION_IN_PROGRESS".to_string(),
            reason: "another copy is live".to_string(),
        };
        assert_eq!(err.error_code(), ErrorCode::FAILED_PRECONDITION);
        let status = tonic::Status::from(err);
        assert_eq!(status.code(), tonic::Code::FailedPrecondition);
        assert!(
            status.message().contains("VOLUME_MIGRATION_IN_PROGRESS"),
            "the contract code must survive the transport mapping: {}",
            status.message()
        );
        // A relay hop (agent → control plane) must not have to parse the
        // message to recover the code.
        assert_eq!(
            status
                .metadata()
                .get(REFUSAL_CODE_METADATA_KEY)
                .expect("refusal code metadata")
                .to_str()
                .unwrap(),
            "VOLUME_MIGRATION_IN_PROGRESS"
        );
    }
}
