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

    #[error("internal error: {reason}")]
    Internal { reason: String },
}

pub struct ErrorCode;

/// gRPC **response-status** metadata key carrying a machine-readable
/// refusal reason (#801).
///
/// The agent attaches it to a `FAILED_PRECONDITION` status when the cause
/// is deterministic for the offered intent, so the control plane can act
/// on it without string-matching the human-readable message. Absent on
/// every other status (including retryable preconditions such as "create
/// is still in flight"), which keeps `FAILED_PRECONDITION` itself
/// unclassified.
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
    pub const STALE_GENERATION: &str = "STALE_GENERATION";
    pub const NFS_LEASE: &str = "NFS_LEASE";
    /// E09 (ADR-033 §3 / `chv-live-migration-v1` §5.1): `pause_first=true`
    /// was sent with `mode=shared_storage_memory`. Request-validation
    /// refusal; the legacy `local_precopy` gate keeps its existing 400.
    pub const MIGRATION_PAUSE_FIRST_UNSUPPORTED: &str = "MIGRATION_PAUSE_FIRST_UNSUPPORTED";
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
            ChvError::StaleGeneration { .. } => ErrorCode::STALE_GENERATION,
            ChvError::StaleGenerationRefused { .. } => ErrorCode::STALE_GENERATION,
            ChvError::LeaseRefused { .. } => ErrorCode::NFS_LEASE,
            ChvError::ControlPlaneUnavailable { .. } => ErrorCode::CONTROL_PLANE_UNAVAILABLE,
            ChvError::Io { .. } => ErrorCode::IO,
            ChvError::Timeout { .. } => ErrorCode::TIMEOUT,
            ChvError::OutcomeUnknown { .. } => ErrorCode::OUTCOME_UNKNOWN,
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
                    STALE_GENERATION_REFUSAL.parse().expect("static ASCII"),
                );
                status
            }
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
            ChvError::Io { .. } | ChvError::Internal { .. } => {
                tonic::Status::internal("internal error")
            }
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
