//! Live migration orchestrator state machine.
//!
//! Drives VM migration through phases: PreCopyDisk -> ConvergingDisk -> MemoryMigration -> Paused -> Completed.
//! Handles rollback at each phase according to spec.

use crate::node_client_pool::NodeClientPool;
use crate::node_endpoint::resolve_node_endpoint;
use chv_common::migration_auth::{
    MigrationTokenCodec, DEFAULT_MIGRATION_TOKEN_TTL, MAX_MIGRATION_TOKEN_TTL,
};
use chv_common::migration_tuning::{
    MigrationSendOptions, MigrationTimeoutStrategy, MigrationTuningError,
};
use chv_config::AgentTransportConfig;
use chv_controlplane_store::{
    InterruptedMigrationOutcome, InterruptedMigrationUpdate, MigrationRecord, MigrationRepository,
    NodeRepository, ObservedStateRepository, PlacementError, PlacementRefusal, PlacementRepository,
    StorePool,
};
use chv_controlplane_types::domain::Generation;
use chv_errors::ChvError;
use control_plane_node_api::control_plane_node_api as proto;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tracing::{error, info, warn};

/// Phases of a live migration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationPhase {
    Pending,
    PreCopyDisk,
    ConvergingDisk,
    MemoryMigration,
    Paused,
    Completed,
    Failed,
    RolledBack,
    // E09 / D-CL2 shared-storage phase set. `PreCopyDisk`/`ConvergingDisk` are
    // never entered in shared mode.
    PreflightPassed,
    Prepared,
    Transferring,
    Cutover,
    Activating,
    NeedsAttention,
}

impl MigrationPhase {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::PreCopyDisk => "PreCopyDisk",
            Self::ConvergingDisk => "ConvergingDisk",
            Self::MemoryMigration => "MemoryMigration",
            Self::Paused => "Paused",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
            Self::RolledBack => "RolledBack",
            Self::PreflightPassed => "PreflightPassed",
            Self::Prepared => "Prepared",
            Self::Transferring => "Transferring",
            Self::Cutover => "Cutover",
            Self::Activating => "Activating",
            Self::NeedsAttention => "NeedsAttention",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "Pending" => Some(Self::Pending),
            "PreCopyDisk" => Some(Self::PreCopyDisk),
            "ConvergingDisk" => Some(Self::ConvergingDisk),
            "MemoryMigration" => Some(Self::MemoryMigration),
            "Paused" => Some(Self::Paused),
            "Completed" => Some(Self::Completed),
            "Failed" => Some(Self::Failed),
            "RolledBack" => Some(Self::RolledBack),
            "PreflightPassed" => Some(Self::PreflightPassed),
            "Prepared" => Some(Self::Prepared),
            "Transferring" => Some(Self::Transferring),
            "Cutover" => Some(Self::Cutover),
            "Activating" => Some(Self::Activating),
            "NeedsAttention" => Some(Self::NeedsAttention),
            _ => None,
        }
    }

    /// Convert to proto enum value.
    pub fn to_proto(&self) -> i32 {
        match self {
            Self::Pending => proto::MigrationPhase::Pending as i32,
            Self::PreCopyDisk => proto::MigrationPhase::PrecopyDisk as i32,
            Self::ConvergingDisk => proto::MigrationPhase::ConvergingDisk as i32,
            Self::MemoryMigration => proto::MigrationPhase::MemoryMigration as i32,
            Self::Paused => proto::MigrationPhase::Paused as i32,
            Self::Completed => proto::MigrationPhase::Completed as i32,
            Self::Failed => proto::MigrationPhase::Failed as i32,
            Self::RolledBack => proto::MigrationPhase::RolledBack as i32,
            Self::PreflightPassed => proto::MigrationPhase::PreflightPassed as i32,
            Self::Prepared => proto::MigrationPhase::Prepared as i32,
            Self::Transferring => proto::MigrationPhase::Transferring as i32,
            Self::Cutover => proto::MigrationPhase::Cutover as i32,
            Self::Activating => proto::MigrationPhase::Activating as i32,
            Self::NeedsAttention => proto::MigrationPhase::NeedsAttention as i32,
        }
    }

    /// Whether this phase ends control-plane ownership.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::RolledBack | Self::NeedsAttention
        )
    }
}

/// E09 (ADR-033 D-CL2): the migration data path.
///
/// `LocalPrecopy` is the legacy behavior and the default for an absent
/// mode. This plumbing only carries and validates the mode; the state
/// machine does not branch on it yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MigrationMode {
    #[default]
    LocalPrecopy,
    SharedStorageMemory,
}

impl MigrationMode {
    /// The correlation_id token (`:mode=<token>`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LocalPrecopy => "local_precopy",
            Self::SharedStorageMemory => "shared_storage_memory",
        }
    }

    /// Parse the correlation_id token. An unknown token is ignored so the
    /// absent/legacy default applies, matching the pre-#1247 lenient keys
    /// (`pause_first`, `mode`) in the correlation format. Issue #1247 tuning
    /// keys are strict and fail closed via [`MigrationTuningError`].
    pub fn parse(token: &str) -> Option<Self> {
        match token {
            "local_precopy" => Some(Self::LocalPrecopy),
            "shared_storage_memory" => Some(Self::SharedStorageMemory),
            _ => None,
        }
    }

    /// Map the proto enum value. `None` means UNSPECIFIED (legacy absent).
    pub fn from_proto(value: i32) -> Option<Self> {
        match value {
            x if x == proto::MigrationMode::LocalPrecopy as i32 => Some(Self::LocalPrecopy),
            x if x == proto::MigrationMode::SharedStorageMemory as i32 => {
                Some(Self::SharedStorageMemory)
            }
            _ => None,
        }
    }

    /// Convert to the proto enum value.
    pub fn to_proto(self) -> i32 {
        match self {
            Self::LocalPrecopy => proto::MigrationMode::LocalPrecopy as i32,
            Self::SharedStorageMemory => proto::MigrationMode::SharedStorageMemory as i32,
        }
    }

    /// Whether the proto value is a known mode (or UNSPECIFIED).
    pub fn is_valid_proto(value: i32) -> bool {
        value == proto::MigrationMode::Unspecified as i32 || Self::from_proto(value).is_some()
    }
}

/// Fixed fallback destination port for legacy `local_precopy` TCP migration
/// (mirrors the agent-side legacy fallback).
pub(crate) const DEFAULT_MIGRATION_PORT: u16 = 49152;

/// Validate a caller-supplied `unix:` migration receiver endpoint.
///
/// Only same-node legacy `local_precopy` uses `unix:` endpoints. Requiring an
/// absolute socket path and rejecting NUL/control bytes fails closed on
/// malformed or truncated URLs before admission/journaling. The proto
/// round-trip preserves `receiver_url` unchanged as a dispatch field; the
/// durable `operations.correlation_id` boundary follows the existing
/// `receiver_url=` unix suffix contract below, and no TLS secrets, `tls_dir`
/// paths, certificate material, or fingerprints are ever persisted there.
pub(crate) fn validate_unix_migration_url(receiver_url: &str) -> Result<(), String> {
    let Some(path) = receiver_url.strip_prefix("unix:") else {
        return Err(format!(
            "receiver_url {receiver_url:?} is not a unix: migration endpoint"
        ));
    };
    if path.is_empty() {
        return Err("unix migration receiver_url requires a socket path".to_string());
    }
    if !path.starts_with('/') {
        return Err(format!(
            "unix migration receiver_url {receiver_url:?} must name an absolute socket path"
        ));
    }
    if path.bytes().any(|b| b == 0 || b < 0x20 || b == 0x7f) {
        return Err(format!(
            "unix migration receiver_url {receiver_url:?} contains a NUL or control byte"
        ));
    }
    Ok(())
}

fn percent_encode_receiver_url(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        let unreserved =
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/');
        if unreserved {
            encoded.push(byte as char);
        } else {
            encoded.push('%');
            encoded.push(HEX[(byte >> 4) as usize] as char);
            encoded.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    encoded
}

fn percent_decode_receiver_url(value: &str) -> Result<String, String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err("truncated percent escape in receiver_url".to_string());
            }
            let hi = (bytes[index + 1] as char).to_digit(16);
            let lo = (bytes[index + 2] as char).to_digit(16);
            let (Some(hi), Some(lo)) = (hi, lo) else {
                return Err("invalid percent escape in receiver_url".to_string());
            };
            decoded.push(((hi << 4) | lo) as u8);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded)
        .map_err(|_| "receiver_url percent-decodes to invalid UTF-8".to_string())
}

/// Encode the additive `:receiver_url=` correlation_id suffix for a validated
/// legacy `unix:` local_precopy endpoint.
///
/// The suffix is omitted for every TCP/default request so pre-existing
/// correlation strings stay byte-identical. The endpoint is percent-encoded
/// because `:` is the correlation_id key delimiter. Proto round-trips preserve
/// `receiver_url` on the transient dispatch config, while this durable carrier
/// stays limited to the validated unix endpoint; no TLS secrets, `tls_dir`
/// paths, certificates, or fingerprints are ever placed in it.
pub(crate) fn correlation_receiver_url_suffix(receiver_url: &str) -> Result<String, String> {
    if receiver_url.is_empty() {
        return Ok(String::new());
    }
    validate_unix_migration_url(receiver_url)?;
    Ok(format!(
        ":receiver_url={}",
        percent_encode_receiver_url(receiver_url)
    ))
}

/// Configuration parameters for a migration operation.
#[derive(Debug, Clone)]
pub struct MigrationConfig {
    pub dirty_threshold_blocks: u32,
    pub max_convergence_rounds: u32,
    pub block_size_bytes: u32,
    pub total_timeout_seconds: u32,
    /// Multiplier applied to all phase timeouts for slow storage (default 1.0).
    ///
    /// A value > 1.0 extends all phase timeouts proportionally, useful for
    /// migrations involving slow backends (e.g., NFS, remote storage).
    pub timeout_multiplier: f64,
    /// Issue #394 Option C: opt-in stop-the-world mode — pause the VM
    /// before disk pre-copy instead of only at final sync. Not
    /// representable in the correlation-id format (defaults false there).
    pub pause_first: bool,
    /// E09 (ADR-033): the migration mode. Carried in the correlation_id as
    /// `:mode=<token>`; an absent suffix defaults to legacy local precopy.
    pub mode: MigrationMode,
    /// Issue #1247: explicit Cloud Hypervisor v53 send tuning. Carried in the
    /// correlation_id only when it differs from CHV defaults so legacy
    /// correlation strings stay byte-identical.
    pub migration_options: MigrationSendOptions,
    /// ADR-056: memory-stream transport security. `TLS_REQUIRED` is required
    /// for every `tcp:` dispatch; `unix:` is unchanged. Never persisted in
    /// `operations.correlation_id` (filled at dispatch from CP config).
    pub stream_security: i32,
    /// ADR-056: public SHA-256 fingerprint of the CP migration CA expected by
    /// this migration. Not a secret; filled at dispatch from CP startup config.
    pub migration_tls_ca_sha256: String,
    /// Dispatch receiver endpoint carried over the RPC (the proto round-trip
    /// preserves it unchanged). It is not a TLS secret/path carrier: durable
    /// persistence is limited to the existing validated `unix:` local_precopy
    /// correlation suffix, while TCP endpoints are derived at dispatch from
    /// the preflighted destination migration address.
    pub receiver_url: String,
}

impl Default for MigrationConfig {
    fn default() -> Self {
        Self {
            dirty_threshold_blocks: 1024,
            max_convergence_rounds: 10,
            block_size_bytes: 4_194_304, // 4MB
            total_timeout_seconds: 0,    // 0 = use calculated default
            timeout_multiplier: 1.0,
            pause_first: false,
            mode: MigrationMode::LocalPrecopy,
            migration_options: MigrationSendOptions::default(),
            stream_security: 0,
            migration_tls_ca_sha256: String::new(),
            receiver_url: String::new(),
        }
    }
}

impl MigrationConfig {
    /// Parse and validate the additive proto tuning fields (#1247). Absent
    /// optional fields select CHV-owned v53 defaults; explicit zero,
    /// out-of-range scalars, or an unknown timeout strategy fail closed.
    pub fn tuning_from_proto(
        proto: &proto::MigrationConfig,
    ) -> Result<MigrationSendOptions, MigrationTuningError> {
        let timeout_strategy = match proto.timeout_strategy {
            None => None,
            Some(value) if value == proto::MigrationTimeoutStrategy::Unspecified as i32 => None,
            Some(value) if value == proto::MigrationTimeoutStrategy::Cancel as i32 => {
                Some(MigrationTimeoutStrategy::Cancel)
            }
            Some(value) if value == proto::MigrationTimeoutStrategy::Ignore as i32 => {
                Some(MigrationTimeoutStrategy::Ignore)
            }
            Some(other) => {
                return Err(chv_common::migration_tuning::MigrationTuningError {
                    field: "timeout_strategy",
                    reason: format!(
                        "unknown migration timeout_strategy {other}: expected \
                         MIGRATION_TIMEOUT_STRATEGY_CANCEL or MIGRATION_TIMEOUT_STRATEGY_IGNORE"
                    ),
                })
            }
        };
        let options = MigrationSendOptions::resolve_optional(
            proto.downtime_ms,
            proto.timeout_s,
            timeout_strategy,
            proto.connections,
        )?;
        options.validate_for_destination_url(&proto.receiver_url)?;
        Ok(options)
    }

    /// Parse from proto message.
    pub fn from_proto(proto: &proto::MigrationConfig) -> Result<Self, MigrationTuningError> {
        let defaults = Self::default();
        Ok(Self {
            dirty_threshold_blocks: if proto.dirty_threshold_blocks > 0 {
                proto.dirty_threshold_blocks
            } else {
                defaults.dirty_threshold_blocks
            },
            max_convergence_rounds: if proto.max_convergence_rounds > 0 {
                proto.max_convergence_rounds
            } else {
                defaults.max_convergence_rounds
            },
            block_size_bytes: if proto.block_size_bytes > 0 {
                proto.block_size_bytes
            } else {
                defaults.block_size_bytes
            },
            total_timeout_seconds: proto.total_timeout_seconds,
            timeout_multiplier: defaults.timeout_multiplier,
            pause_first: proto.pause_first,
            mode: MigrationMode::from_proto(proto.mode).unwrap_or_default(),
            migration_options: Self::tuning_from_proto(proto)?,
            stream_security: proto.stream_security,
            migration_tls_ca_sha256: proto.migration_tls_ca_sha256.clone(),
            receiver_url: proto.receiver_url.clone(),
        })
    }

    /// Convert to proto message.
    pub fn to_proto(&self) -> proto::MigrationConfig {
        proto::MigrationConfig {
            dirty_threshold_blocks: self.dirty_threshold_blocks,
            max_convergence_rounds: self.max_convergence_rounds,
            block_size_bytes: self.block_size_bytes,
            total_timeout_seconds: self.total_timeout_seconds,
            pause_first: self.pause_first,
            // Transient dispatch data, never part of the persisted config.
            volume_authorizations: Vec::new(),
            allow_insecure_unauthenticated: false,
            mode: self.mode.to_proto(),
            receiver_url: self.receiver_url.clone(),
            downtime_ms: Some(self.migration_options.downtime_ms),
            timeout_s: Some(self.migration_options.timeout_s),
            timeout_strategy: Some(match self.migration_options.timeout_strategy {
                MigrationTimeoutStrategy::Cancel => proto::MigrationTimeoutStrategy::Cancel as i32,
                MigrationTimeoutStrategy::Ignore => proto::MigrationTimeoutStrategy::Ignore as i32,
            }),
            connections: Some(self.migration_options.connections),
            stream_security: self.stream_security,
            migration_tls_ca_sha256: self.migration_tls_ca_sha256.clone(),
        }
    }

    /// Parse from correlation_id format:
    /// `source={source_node_id}:dest={dest_node_id}:threshold={N}:rounds={N}:block_size={N}:timeout={N}:timeout_multiplier={F}`
    ///
    /// Issue #394 Option C adds an optional `pause_first=true` key (any
    /// other value means false — the pre-#1247 correlation keys are lenient
    /// with unparseable values; the #1247 tuning keys are strict and fail
    /// closed via [`MigrationTuningError`]). Without the key the mode is off:
    /// the correlation_id is the ONLY carrier from the RPC's
    /// `MigrationConfig` to the migration state machine, so a dropped key
    /// would silently downgrade an operator's stop-the-world request to
    /// quiescent-assumed — the exact #394 failure mode the mode exists to
    /// close.
    ///
    /// E09 (ADR-033) adds an optional `mode={local_precopy|
    /// shared_storage_memory}` key. An absent or unknown token keeps the
    /// legacy `local_precopy` default; the state machine does not branch on
    /// the mode yet.
    ///
    /// Issue #1247 tuning keys (`downtime_ms`, `timeout_s`,
    /// `timeout_strategy`, `connections`) are strict: an absent key selects the
    /// CHV default, but a present malformed, out-of-range, or unknown-strategy
    /// token fails closed with a typed [`MigrationTuningError`] instead of
    /// silently running replay with defaults.
    ///
    /// ADR-056: the optional `receiver_url=` token is the durable carrier for
    /// a caller-supplied legacy `unix:` local_precopy endpoint only. It is
    /// percent-encoded (no `:` delimiter inside), carries no TLS material or
    /// `tls_dir` path, and fails closed if malformed or if it names a non-unix
    /// endpoint. TCP destination endpoints are always derived from the
    /// preflighted advertised address, never from durable caller input.
    pub fn from_correlation_id(corr: &str) -> Result<(String, String, Self), MigrationTuningError> {
        let mut source_node = String::new();
        let mut dest_node = String::new();
        let mut config = Self::default();

        for part in corr.split(':') {
            if let Some(val) = part.strip_prefix("source=") {
                source_node = val.to_string();
            } else if let Some(val) = part.strip_prefix("dest=") {
                dest_node = val.to_string();
            } else if let Some(val) = part.strip_prefix("threshold=") {
                if let Ok(v) = val.parse::<u32>() {
                    config.dirty_threshold_blocks = v;
                }
            } else if let Some(val) = part.strip_prefix("rounds=") {
                if let Ok(v) = val.parse::<u32>() {
                    config.max_convergence_rounds = v;
                }
            } else if let Some(val) = part.strip_prefix("block_size=") {
                if let Ok(v) = val.parse::<u32>() {
                    config.block_size_bytes = v;
                }
            } else if let Some(val) = part.strip_prefix("timeout=") {
                if let Ok(v) = val.parse::<u32>() {
                    config.total_timeout_seconds = v;
                }
            } else if let Some(val) = part.strip_prefix("pause_first=") {
                if val == "true" {
                    config.pause_first = true;
                }
            } else if let Some(val) = part.strip_prefix("mode=") {
                if let Some(mode) = MigrationMode::parse(val) {
                    config.mode = mode;
                }
            } else if let Some(val) = part.strip_prefix("downtime_ms=") {
                let parsed = val.parse::<u64>().map_err(|error| MigrationTuningError {
                    field: "downtime_ms",
                    reason: format!("invalid integer token {val:?}: {error}"),
                })?;
                if parsed < chv_common::migration_tuning::MIN_MIGRATION_DOWNTIME_MS {
                    return Err(MigrationTuningError {
                        field: "downtime_ms",
                        reason: format!(
                            "must be >= {}, got {parsed}",
                            chv_common::migration_tuning::MIN_MIGRATION_DOWNTIME_MS
                        ),
                    });
                }
                config.migration_options.downtime_ms = parsed;
            } else if let Some(val) = part.strip_prefix("timeout_s=") {
                let parsed = val.parse::<u64>().map_err(|error| MigrationTuningError {
                    field: "timeout_s",
                    reason: format!("invalid integer token {val:?}: {error}"),
                })?;
                if parsed < chv_common::migration_tuning::MIN_MIGRATION_TIMEOUT_S {
                    return Err(MigrationTuningError {
                        field: "timeout_s",
                        reason: format!(
                            "must be >= {}, got {parsed}",
                            chv_common::migration_tuning::MIN_MIGRATION_TIMEOUT_S
                        ),
                    });
                }
                config.migration_options.timeout_s = parsed;
            } else if let Some(val) = part.strip_prefix("timeout_strategy=") {
                let strategy =
                    MigrationTimeoutStrategy::parse(val).ok_or_else(|| MigrationTuningError {
                        field: "timeout_strategy",
                        reason: format!(
                            "expected Cancel or Ignore (case-insensitive), got {val:?}"
                        ),
                    })?;
                config.migration_options.timeout_strategy = strategy;
            } else if let Some(val) = part.strip_prefix("connections=") {
                let parsed = val.parse::<u32>().map_err(|error| MigrationTuningError {
                    field: "connections",
                    reason: format!("invalid integer token {val:?}: {error}"),
                })?;
                if !(chv_common::migration_tuning::MIN_MIGRATION_CONNECTIONS
                    ..=chv_common::migration_tuning::MAX_MIGRATION_CONNECTIONS)
                    .contains(&parsed)
                {
                    return Err(MigrationTuningError {
                        field: "connections",
                        reason: format!(
                            "must be in {}..={}, got {parsed}",
                            chv_common::migration_tuning::MIN_MIGRATION_CONNECTIONS,
                            chv_common::migration_tuning::MAX_MIGRATION_CONNECTIONS
                        ),
                    });
                }
                config.migration_options.connections = parsed;
            } else if let Some(val) = part.strip_prefix("receiver_url=") {
                if !config.receiver_url.is_empty() {
                    return Err(MigrationTuningError {
                        field: "receiver_url",
                        reason: "duplicate receiver_url token".to_string(),
                    });
                }
                let decoded =
                    percent_decode_receiver_url(val).map_err(|reason| MigrationTuningError {
                        field: "receiver_url",
                        reason,
                    })?;
                validate_unix_migration_url(&decoded).map_err(|reason| MigrationTuningError {
                    field: "receiver_url",
                    reason,
                })?;
                config.receiver_url = decoded;
            }
        }

        if !config.receiver_url.is_empty() && config.mode != MigrationMode::LocalPrecopy {
            return Err(MigrationTuningError {
                field: "receiver_url",
                reason: "a unix: receiver_url is supported only for local_precopy migration"
                    .to_string(),
            });
        }

        Ok((source_node, dest_node, config))
    }
}

/// Encode only non-default CHV migration tuning keys for the correlation_id.
///
/// Omitted/default requests produce an empty suffix so pre-#1247 correlation
/// strings and replay equality stay byte-identical. Non-default values are
/// written in a stable order and round-trip through
/// [`MigrationConfig::from_correlation_id`].
pub fn correlation_tuning_suffix(options: &MigrationSendOptions) -> String {
    let defaults = MigrationSendOptions::chv_defaults();
    let mut suffix = String::new();
    if options.downtime_ms != defaults.downtime_ms {
        suffix.push_str(&format!(":downtime_ms={}", options.downtime_ms));
    }
    if options.timeout_s != defaults.timeout_s {
        suffix.push_str(&format!(":timeout_s={}", options.timeout_s));
    }
    if options.timeout_strategy != defaults.timeout_strategy {
        suffix.push_str(&format!(
            ":timeout_strategy={}",
            options.timeout_strategy.as_str().to_ascii_lowercase()
        ));
    }
    if options.connections != defaults.connections {
        suffix.push_str(&format!(":connections={}", options.connections));
    }
    suffix
}

/// Tracks the current state of a live migration.
#[derive(Debug, Clone)]
pub struct MigrationState {
    pub migration_id: String,
    pub operation_id: String,
    pub vm_id: String,
    pub source_node_id: String,
    pub dest_node_id: String,
    pub phase: MigrationPhase,
    pub config: MigrationConfig,
    pub bytes_transferred: u64,
    pub total_bytes: u64,
    pub convergence_round: u32,
    pub dirty_blocks_remaining: u64,
    /// The `vms.placement_generation` observed when this migration started.
    /// Completion is a compare-and-set against it: a concurrent placement
    /// mutation wins and the stale completion is refused.
    pub expected_placement_generation: u64,
}

/// How many optimistic retries the startup recovery pass attempts when a
/// progress report moves a row between the scan and the guarded update.
const RESTART_RECOVERY_MAX_ATTEMPTS: usize = 3;

/// One migration that a control-plane restart interrupted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveredMigration {
    pub migration_id: String,
    pub operation_id: String,
    pub vm_id: String,
    /// The non-terminal phase observed on disk at startup.
    pub interrupted_phase: String,
    /// The terminal phase written by recovery.
    pub recovered_phase: MigrationPhase,
}

/// Result of the startup reconciliation pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MigrationRecoveryReport {
    /// Non-terminal rows reconciled to a terminal phase by this pass.
    pub reconciled: Vec<RecoveredMigration>,
    /// Rows that reached a terminal phase between the scan and the guarded
    /// update (for example a late progress report that raced startup). They
    /// were left exactly as found.
    pub already_terminal: usize,
    /// Rows that could not be reconciled after the retry budget (or
    /// disappeared mid-pass). A row that still exists remains non-terminal for
    /// the reaper/operator; the pass never guesses a terminal state.
    pub unresolved: usize,
    /// P7-5: Core-lane rows left non-terminal for the idempotent Core
    /// executor/orchestrator to resume from their immutable fences and durable
    /// markers. Startup recovery never terminalizes, rolls back, or forward-
    /// recovers a Core row through legacy helpers.
    pub deferred_core: usize,
    /// P7-5: parent `MigrateVm` operations of Core migration rows that were
    /// still `Running` at startup and were returned to `Accepted` for the
    /// normal orchestrator claim/dispatch path to drive through the idempotent
    /// Core executor. Includes terminal Core migration rows whose parent
    /// operation was not finished before the crash.
    pub requeued_core: usize,
}

impl MigrationRecoveryReport {
    pub fn is_empty(&self) -> bool {
        self.reconciled.is_empty()
            && self.already_terminal == 0
            && self.unresolved == 0
            && self.deferred_core == 0
            && self.requeued_core == 0
    }
}

/// Durable, restart-scoped view of tracked migrations.
///
/// The `migrations` table — not an in-process map — is the source of truth.
/// A fresh registry is constructed during control-plane startup; its
/// [`Self::recover_after_restart`] pass converts rows left non-terminal by the
/// previous process into an inspectable terminal state. Terminal rows are never
/// touched (a `Completed` migration must never be resurrected).
pub struct MigrationRegistry {
    repository: MigrationRepository,
}

impl MigrationRegistry {
    pub fn new(pool: StorePool) -> Self {
        Self {
            repository: MigrationRepository::new(pool),
        }
    }

    /// Reconcile every migration row left non-terminal by a previous
    /// control-plane process.
    ///
    /// Mapping is deterministic and conservative:
    /// - `Pending`, `PreCopyDisk`, `ConvergingDisk` → `RolledBack`: the source
    ///   VM is *presumed* authoritative, so abandoning the migration there is
    ///   the least destructive choice. This is an inference, not proof: the
    ///   control-plane task did not survive, but the agent-side task may still
    ///   be running.
    /// - `MemoryMigration`, `Paused`, and any unrecognized non-terminal phase →
    ///   `Failed`: VM state may already be on the destination, so even a
    ///   presumed rollback would be unsafe.
    ///
    /// No recovered row gets an automatic source-VM resume, in either mapping.
    /// Once the row is terminal the progress path drops late reports, so the
    /// reaper's "sender has been silent" evidence would be self-fulfilling
    /// rather than proof that the agent-side task stopped. Operators inspect
    /// the row and resume placement explicitly. Under the pause-first gate the
    /// source is normally paused even in the pre-memory phases, so "confirm the
    /// VM is running on the source" must include an explicit resume step.
    ///
    /// The original phase is preserved in `interrupted_from_phase` and the
    /// reason in `error_message`; the parent operation is failed with
    /// `MIGRATION_INTERRUPTED`. Reconciliation is idempotent: a second pass
    /// finds only terminal rows and changes nothing.
    pub async fn recover_after_restart(&self) -> Result<MigrationRecoveryReport, ChvError> {
        let mut report = MigrationRecoveryReport::default();
        let rows = self
            .repository
            .list_non_terminal()
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to scan migrations for restart recovery: {e}"),
            })?;

        for row in rows {
            match self.reconcile_row(row).await? {
                ReconcileRowOutcome::Reconciled(recovered) => {
                    metrics::counter!(
                        chv_observability::CHV_MIGRATION_RESTART_RECONCILED_TOTAL,
                        "recovered_phase" => recovered.recovered_phase.as_str()
                    )
                    .increment(1);
                    warn!(
                        migration_id = %recovered.migration_id,
                        operation_id = %recovered.operation_id,
                        vm_id = %recovered.vm_id,
                        interrupted_phase = %recovered.interrupted_phase,
                        recovered_phase = %recovered.recovered_phase.as_str(),
                        "migration interrupted by control-plane restart; reconciled"
                    );
                    report.reconciled.push(recovered);
                }
                ReconcileRowOutcome::AlreadyTerminal => report.already_terminal += 1,
                ReconcileRowOutcome::Unresolved => report.unresolved += 1,
                ReconcileRowOutcome::DeferredCore => report.deferred_core += 1,
            }
        }

        // P7-5: a Core row is driven only by the idempotent Core executor from
        // its immutable fences and durable markers. Startup recovery runs
        // before workers start, so:
        //   * `Running` parent `MigrateVm` operations of Core rows are CAS-
        //     requeued to `Accepted` (including terminal migration rows whose
        //     parent operation was not finished before the crash);
        //   * every exact Core row whose parent operation is claimable or
        //     recoverable (`Accepted`, `Running`, or defensively
        //     `RetryPending`) has `updated_at` refreshed so admitted-but-
        //     unclaimed rows and repeated crashes between requeue and claim
        //     stay fresh for the next orchestrator tick.
        // Both happen in one `BEGIN IMMEDIATE` transaction, so there is no
        // window where an operation is claimable while its migration freshness
        // is stale and an immediate reaper scan cannot see a just-recovered row
        // as stalled. Only `Running -> Accepted` changes operation status;
        // legacy and unknown-lane rows are untouched, and no Core
        // fence/report/marker/retry counter is mutated.
        let core_recovery = self
            .repository
            .recover_core_migration_operations_after_restart()
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to recover Core migration operations: {e}"),
            })?;
        report.requeued_core = core_recovery.requeued_operation_ids.len();
        if !core_recovery.requeued_operation_ids.is_empty() {
            tracing::warn!(
                count = core_recovery.requeued_operation_ids.len(),
                refreshed_core_rows = core_recovery.refreshed_core_rows,
                operation_ids = ?core_recovery.requeued_operation_ids,
                "restart recovery requeued Running Core migration operations to Accepted for \
                 idempotent Core execution"
            );
        }
        if core_recovery.refreshed_core_rows > 0 {
            tracing::info!(
                refreshed_core_rows = core_recovery.refreshed_core_rows,
                requeued = core_recovery.requeued_operation_ids.len(),
                "restart recovery refreshed Core migration freshness for claimable/recoverable \
                 operations"
            );
        }

        // Review follow-up: a release that failed during a rollback leaves a
        // prepared ticket no owner will ever reclaim (the row is terminal and
        // is never rescanned). Sweep every ticket named by a terminal legacy
        // migration (or a missing row) now, before any new attempt can collide
        // with it. Core/unknown-lane rows are excluded: Core ticket cleanup is
        // owner-scoped on the Core lane and never runs through legacy sweeps.
        let released =
            crate::migration_shared::release_orphaned_handoff_tickets(self.repository.pool()).await;
        if released > 0 {
            tracing::info!(
                released,
                "released handoff tickets left behind by terminal migrations"
            );
        }

        Ok(report)
    }

    async fn reconcile_row(
        &self,
        mut row: MigrationRecord,
    ) -> Result<ReconcileRowOutcome, ChvError> {
        // P7-5: branch on the persisted lane before any legacy recovery.
        // Core rows are resumed idempotently by `execute_core_migration` from
        // their immutable fences and durable markers, so startup recovery must
        // leave them non-terminal (never run legacy phase-only rollback,
        // `forward_recover_post_cutover`, or `release_stale_handoff_tickets`).
        // Unknown lanes fail closed untouched.
        match crate::migration_core::MigrationLane::from_persisted(&row.migration_lane) {
            Ok(crate::migration_core::MigrationLane::Core) => {
                tracing::warn!(
                    migration_id = %row.migration_id,
                    operation_id = %row.operation_id,
                    phase = %row.phase,
                    "Core migration row left non-terminal for idempotent Core recovery; \
                     legacy restart reconciliation skipped"
                );
                return Ok(ReconcileRowOutcome::DeferredCore);
            }
            Ok(crate::migration_core::MigrationLane::Legacy) => {}
            Err(error) => {
                tracing::warn!(
                    migration_id = %row.migration_id,
                    operation_id = %row.operation_id,
                    lane = %row.migration_lane,
                    error = %error,
                    "migration row has an unknown lane; refusing legacy restart recovery"
                );
                return Ok(ReconcileRowOutcome::Unresolved);
            }
        }

        // D-CL2 hard rule 7: a shared migration interrupted after cutover may
        // already have moved the only writer to the destination. Recovery must
        // finish activation and placement forward before any terminal mapping;
        // only a definitive refusal falls through to the guarded
        // `NeedsAttention` transition below.
        let mut forward_refusal = None;
        if row.mode == "shared_storage_memory"
            && matches!(row.phase.as_str(), "Cutover" | "Activating")
        {
            match crate::migration_shared::forward_recover_post_cutover(
                self.repository.pool(),
                &row,
            )
            .await
            {
                Ok(crate::migration_shared::ForwardRecovery::Completed) => {
                    warn!(
                        migration_id = %row.migration_id,
                        operation_id = %row.operation_id,
                        vm_id = %row.vm_id,
                        interrupted_phase = %row.phase,
                        "recovered a post-cutover shared migration forward to Completed"
                    );
                    return Ok(ReconcileRowOutcome::Reconciled(RecoveredMigration {
                        migration_id: row.migration_id,
                        operation_id: row.operation_id,
                        vm_id: row.vm_id,
                        interrupted_phase: row.phase,
                        recovered_phase: MigrationPhase::Completed,
                    }));
                }
                Ok(crate::migration_shared::ForwardRecovery::Refused(reason)) => {
                    warn!(
                        migration_id = %row.migration_id,
                        reason = %reason,
                        "post-cutover forward recovery was refused; falling back to NeedsAttention"
                    );
                    forward_refusal = Some(reason);
                }
                Err(e) => {
                    warn!(
                        migration_id = %row.migration_id,
                        error = %e,
                        "post-cutover forward recovery failed; falling back to NeedsAttention"
                    );
                    forward_refusal = Some(format!("forward recovery error: {e}"));
                }
            }
        }

        for _ in 0..RESTART_RECOVERY_MAX_ATTEMPTS {
            let recovered_phase = recovery_phase(&row.phase, row.send_invoked_at.is_some());
            let base_reason = migration_interrupted_reason(&row.phase, recovered_phase);
            let error_message = match (&forward_refusal, recovered_phase) {
                (Some(reason), MigrationPhase::NeedsAttention) => format!(
                    "{base_reason} Forward recovery was attempted first and refused: {reason}"
                ),
                _ => base_reason,
            };
            let update = InterruptedMigrationUpdate {
                migration_id: row.migration_id.clone(),
                operation_id: row.operation_id.clone(),
                observed_phase: row.phase.clone(),
                observed_updated_at: row.updated_at.clone(),
                terminal_phase: recovered_phase.as_str().to_string(),
                error_message,
            };

            match self.repository.reconcile_interrupted(&update).await {
                Ok(InterruptedMigrationOutcome::Reconciled) => {
                    // E09 §9.1: a shared migration interrupted before the
                    // send marker may have left the destination's
                    // non-writable tickets behind. Recovery is the only
                    // owner left, so release them rather than wedging every
                    // later migration of these volumes.
                    if row.mode == "shared_storage_memory"
                        && recovered_phase == MigrationPhase::RolledBack
                    {
                        crate::migration_shared::release_stale_handoff_tickets(
                            self.repository.pool(),
                            &row.vm_id,
                            &row.destination_node_id,
                            &row.operation_id,
                        )
                        .await;
                    }
                    return Ok(ReconcileRowOutcome::Reconciled(RecoveredMigration {
                        migration_id: row.migration_id,
                        operation_id: row.operation_id,
                        vm_id: row.vm_id,
                        interrupted_phase: row.phase,
                        recovered_phase,
                    }));
                }
                Ok(InterruptedMigrationOutcome::AlreadyTerminal) => {
                    return Ok(ReconcileRowOutcome::AlreadyTerminal);
                }
                Ok(InterruptedMigrationOutcome::Missing) => {
                    warn!(
                        migration_id = %row.migration_id,
                        "migration disappeared during restart recovery; leaving it to the reaper"
                    );
                    return Ok(ReconcileRowOutcome::Unresolved);
                }
                Ok(InterruptedMigrationOutcome::PhaseChanged) => {
                    // A progress report (or another phase transition) landed
                    // while we were looking. Re-read and re-plan against the
                    // fresh state rather than overwriting it.
                    match self.repository.get(&row.migration_id).await.map_err(|e| {
                        ChvError::Internal {
                            reason: format!(
                                "failed to re-read migration {} during restart recovery: {e}",
                                row.migration_id
                            ),
                        }
                    })? {
                        Some(fresh) if !chv_controlplane_store::is_terminal_phase(&fresh.phase) => {
                            row = fresh;
                        }
                        Some(_) => return Ok(ReconcileRowOutcome::AlreadyTerminal),
                        None => return Ok(ReconcileRowOutcome::Unresolved),
                    }
                }
                Err(e) => {
                    return Err(ChvError::Internal {
                        reason: format!(
                            "failed to reconcile interrupted migration {}: {e}",
                            row.migration_id
                        ),
                    });
                }
            }
        }

        let marked = self
            .repository
            .record_restart_observed(&row.migration_id, &row.phase, &row.updated_at)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!(
                    "failed to record restart observation for migration {}: {e}",
                    row.migration_id
                ),
            })?;
        warn!(
            migration_id = %row.migration_id,
            phase = %row.phase,
            marked,
            "migration kept changing during restart recovery; leaving it non-terminal for the reaper"
        );
        Ok(ReconcileRowOutcome::Unresolved)
    }
}

enum ReconcileRowOutcome {
    Reconciled(RecoveredMigration),
    AlreadyTerminal,
    Unresolved,
    DeferredCore,
}

/// Deterministic terminal mapping for a non-terminal phase observed at
/// startup. No mapping authorizes an automatic source-VM resume.
///
/// `post_send` is `send_invoked_at.is_some()`: the durable marker written
/// immediately before the source `MigrateVm` dispatch. Once it is set the
/// source may own no VM state, so E09 §9.2 requires `NeedsAttention` rather
/// than a `Failed` (which the reaper could treat as resume-eligible) or a
/// rollback. `Cutover`/`Activating` imply the marker.
fn recovery_phase(phase: &str, post_send: bool) -> MigrationPhase {
    if post_send || matches!(phase, "Cutover" | "Activating") {
        return MigrationPhase::NeedsAttention;
    }
    match phase {
        // E09: `Prepared`/`Transferring` without the send marker are still
        // rollback-safe — the source has not entered the send path.
        "Pending" | "PreCopyDisk" | "ConvergingDisk" | "PreflightPassed" | "Prepared"
        | "Transferring" => MigrationPhase::RolledBack,
        // Memory transfer, final sync, and unknown/future phases are all
        // ambiguous: VM state may already live on the destination. Fail closed
        // and require an operator to inspect placement.
        _ => MigrationPhase::Failed,
    }
}

fn migration_interrupted_reason(observed_phase: &str, recovered_phase: MigrationPhase) -> String {
    match recovered_phase {
        MigrationPhase::RolledBack => format!(
            "control-plane restarted while migration was in phase {observed_phase}; \
             no control-plane migration task survived, but the agent-side task may still \
             be running. Recovery marked it RolledBack because the source VM is presumed \
             authoritative. No automatic resume is queued: inspect both nodes, then resume \
             the source explicitly if needed (it is normally paused under pause-first). \
             The migration is not retried automatically."
        ),
        MigrationPhase::NeedsAttention => format!(
            "control-plane restarted while migration was in phase {observed_phase}, after the \
             source `send_migration` dispatch was released; the source may own no VM state and \
             the destination may already be the only writer. Recovery marked it NeedsAttention: \
             it is never rolled back, never auto-resumed, and never retried automatically. \
             Follow the migration runbook (inspect both nodes and the destination console) \
             before any operator action."
        ),
        _ => format!(
            "control-plane restarted while migration was in phase {observed_phase}; \
             no control-plane migration task survived, but the agent-side task may still \
             be running. VM state may already be on the destination, so recovery marked it \
             Failed rather than guess a rollback. Inspect VM placement on both nodes before \
             resuming or retrying; no automatic action is taken."
        ),
    }
}

/// Calculate phase timeouts based on VM resource sizes.
pub struct PhaseTimeouts {
    pub precopy_disk_secs: u64,
    pub converging_disk_per_round_secs: u64,
    pub converging_disk_total_secs: u64,
    pub memory_migration_secs: u64,
    pub paused_secs: u64,
    pub total_secs: u64,
}

impl PhaseTimeouts {
    /// Calculate timeouts based on VM disk and memory sizes.
    ///
    /// - PreCopyDisk: disk_size_gb * 60s
    /// - ConvergingDisk: 300s per round, total 3000s max
    /// - MemoryMigration: memory_size_gb * 30s + 120s
    /// - Paused (final sync): 60s
    /// - Total: sum + 300s buffer
    ///
    /// The `timeout_multiplier` is applied to all phase timeouts to accommodate
    /// slow storage backends. A multiplier of 1.0 leaves timeouts unchanged.
    pub fn calculate(disk_size_gb: u64, memory_size_gb: u64, timeout_multiplier: f64) -> Self {
        let multiplier = if timeout_multiplier > 0.0 {
            timeout_multiplier
        } else {
            1.0
        };

        let precopy_disk_secs = ((disk_size_gb.max(1) * 60) as f64 * multiplier) as u64;
        let converging_disk_per_round_secs = (300.0 * multiplier) as u64;
        let converging_disk_total_secs = (3000.0 * multiplier) as u64;
        let memory_migration_secs = ((memory_size_gb.max(1) * 30 + 120) as f64 * multiplier) as u64;
        let paused_secs = (60.0 * multiplier) as u64;
        let total_secs = precopy_disk_secs
            + converging_disk_total_secs
            + memory_migration_secs
            + paused_secs
            + (300.0 * multiplier) as u64;

        Self {
            precopy_disk_secs,
            converging_disk_per_round_secs,
            converging_disk_total_secs,
            memory_migration_secs,
            paused_secs,
            total_secs,
        }
    }
}

/// Maximum allowed age of a source node heartbeat for migration to proceed.
pub(crate) const SOURCE_NODE_HEARTBEAT_MAX_AGE_SECS: i64 = 30;

/// Hard cap on the disk-convergence loop.
const MAX_TOTAL_SECS: u64 = 7200;

/// Maximum age of a migration row before its agent is considered to have
/// stopped reporting. The agent's disk-poll loop reports every ~5 s, so a row
/// this old means ~18 consecutive missed reports — the agent (or its telemetry
/// path) is dead or wedged. Bulk-copy progress is invisible in the row
/// (stord's `bytes_transferred` only accumulates dirty re-send bytes), so
/// freshness — not byte movement — is the liveness signal.
///
/// Shared with the migration reaper: it uses this as the minimum quiescence
/// window before it is willing to resume a source VM after a reap. Resuming
/// while the sender may still be streaming would unpause a VM whose memory is
/// still being transferred.
pub(crate) const STALE_ROW_SECS: i64 = 90;

/// Validate preconditions before starting a migration.
///
/// Checks:
/// 1. Source node heartbeat is within 30 seconds (node is healthy and reachable).
/// 2. Destination node is in a schedulable state (not Maintenance, Draining,
///    Failed, etc.); a missing desired-state row is the implicit
///    `TenantReady` default.
/// 3. No other migration is currently in progress for the same VM.
///
/// These checks prevent wasted multi-hour migrations that would inevitably fail.
pub(crate) async fn validate_preconditions(
    pool: &StorePool,
    state: &MigrationState,
) -> Result<(), ChvError> {
    // Check 1: Source node heartbeat freshness.
    // The node_observed_state.last_seen_at is updated on every state report from the agent.
    let source_last_seen: Option<(Option<String>,)> =
        sqlx::query_as("SELECT last_seen_at FROM node_observed_state WHERE node_id = ?")
            .bind(&state.source_node_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to query source node heartbeat: {e}"),
            })?;

    match source_last_seen {
        None => {
            return Err(ChvError::BadRequest {
                reason: format!(
                    "source node '{}' has no observed state record (never reported)",
                    state.source_node_id
                ),
            });
        }
        Some((None,)) => {
            return Err(ChvError::BadRequest {
                reason: format!(
                    "source node '{}' has no last_seen_at timestamp",
                    state.source_node_id
                ),
            });
        }
        Some((Some(last_seen_str),)) => {
            let last_seen = chv_common::datetime::parse_rfc3339(&last_seen_str).map_err(|e| {
                ChvError::Internal {
                    reason: format!(
                        "failed to parse source node last_seen_at '{}': {e}",
                        last_seen_str
                    ),
                }
            })?;
            let age_secs = (time::OffsetDateTime::now_utc() - last_seen).whole_seconds();

            if age_secs > SOURCE_NODE_HEARTBEAT_MAX_AGE_SECS {
                return Err(ChvError::BadRequest {
                    reason: format!(
                        "source node '{}' last heartbeat was {}s ago (max {}s), node may be unhealthy",
                        state.source_node_id, age_secs, SOURCE_NODE_HEARTBEAT_MAX_AGE_SECS
                    ),
                });
            }
        }
    }

    // Check 2: Destination node is in a schedulable state.
    // We check node_desired_state.desired_state — nodes in Maintenance, Draining, or Failed
    // states should not receive new workloads.
    //
    // A node with no `node_desired_state` row has never had an operator
    // intent recorded. Every read path renders that as the implicit
    // `TenantReady` default (`COALESCE(NULLIF(nds.desired_state, ''),
    // 'TenantReady')`, see the BFF node list and cluster metrics), so a
    // migration must not disagree with what the operator was shown: absence
    // is eligible and unpaused. Treating absence as refusal stranded every
    // freshly enrolled node until someone wrote an unrelated desired state.
    let dest_state: Option<(String, bool)> = sqlx::query_as(
        r#"SELECT COALESCE(NULLIF(desired_state, ''), 'TenantReady'),
                  COALESCE(scheduling_paused, 0)
           FROM node_desired_state WHERE node_id = ?"#,
    )
    .bind(&state.dest_node_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to query destination node state: {e}"),
    })?;

    match dest_state {
        None => {}
        Some((state_str, scheduling_paused)) => {
            match state_str.as_str() {
                "Maintenance" | "Draining" | "Failed" | "Unreachable" => {
                    return Err(ChvError::BadRequest {
                        reason: format!(
                            "destination node '{}' is in state '{}', not eligible to receive migrations",
                            state.dest_node_id, state_str
                        ),
                    });
                }
                _ => {}
            }

            if scheduling_paused {
                return Err(ChvError::BadRequest {
                    reason: format!(
                        "destination node '{}' has scheduling paused",
                        state.dest_node_id
                    ),
                });
            }
        }
    }

    // Check 3: No other migration currently in progress for the same VM.
    // Query the migrations table directly — active migrations are in non-terminal phases.
    let active_migration: Option<(String, String)> = sqlx::query_as(
        r#"SELECT migration_id, phase FROM migrations
           WHERE vm_id = ? AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
           AND migration_id != ?
           LIMIT 1"#,
    )
    .bind(&state.vm_id)
    .bind(&state.migration_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to query active migrations for vm: {e}"),
    })?;

    if let Some((existing_id, existing_phase)) = active_migration {
        return Err(ChvError::Conflict {
            resource: "migration".to_string(),
            id: format!(
                "MIGRATION_IN_PROGRESS: VM '{}' already has an active migration '{}' in phase '{}'",
                state.vm_id, existing_id, existing_phase
            ),
        });
    }

    // Check 4: the destination must not already host another member of this
    // VM's hard anti-affinity group (`MIGRATION_ANTI_AFFINITY`). Placement is
    // committed atomically with the terminal `Completed` transition (contract
    // §4 rule 9) and `commit_placement_on` only fences the generation, so a
    // group violation discovered there would be a post-cutover incident. This
    // is the last point where it can be refused before the guest moves.
    //
    // The membership test uses `live_vms` (a succeeded delete leaves a
    // tombstone row whose `node_id` no longer describes a running VM) and also
    // counts a same-group member with a non-terminal migration *to* this
    // destination: two admissions racing each other would otherwise both see
    // the other member at its source and both cut over. The journal row for
    // each attempt is inserted before this check runs (`create_migration_record`
    // precedes the state machine), so the first attempt's non-terminal row is
    // visible to every later admission; there is no check-then-act window
    // between two different VMs.
    let anti_affinity_conflict: Option<String> = sqlx::query_scalar(
        r#"SELECT other.vm_id
             FROM anti_affinity_members me
             JOIN anti_affinity_members other
               ON other.group_id = me.group_id AND other.vm_id != me.vm_id
            WHERE me.vm_id = ?
              AND (
                    EXISTS (
                        SELECT 1 FROM live_vms v
                         WHERE v.vm_id = other.vm_id AND v.node_id = ?
                    )
                 OR EXISTS (
                        SELECT 1 FROM migrations m
                         WHERE m.vm_id = other.vm_id
                           AND m.destination_node_id = ?
                           AND m.phase NOT IN
                               ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
                    )
              )
            LIMIT 1"#,
    )
    .bind(&state.vm_id)
    .bind(&state.dest_node_id)
    .bind(&state.dest_node_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to query anti-affinity membership for vm: {e}"),
    })?;
    if let Some(other) = anti_affinity_conflict {
        return Err(crate::migration_shared::refusal(
            "MIGRATION_ANTI_AFFINITY",
            format!(
                "destination '{}' already hosts (or is receiving) '{}', a member of the same \
                 anti-affinity group as '{}'",
                state.dest_node_id, other, state.vm_id
            ),
        ));
    }

    Ok(())
}

/// Mint one short-lived migration authorization per attached volume
/// (issue #663).
///
/// The control plane is the only minter. The tokens are transient dispatch
/// data: they are never written to the operations row, migrations table, or
/// correlation_id. A missing signing secret fails closed before the agent is
/// contacted unless the deployment explicitly opted into the development-only
/// insecure mode on both sides.
async fn build_migration_volume_authorizations(
    pool: &StorePool,
    state: &MigrationState,
    signing_secret: Option<&[u8]>,
    token_ttl: Duration,
    allow_insecure_unauthenticated: bool,
) -> Result<Vec<proto::MigrationVolumeAuthorization>, ChvError> {
    let rows: Vec<(String, i64)> = sqlx::query_as(
        r#"SELECT v.volume_id, v.capacity_bytes
           FROM volume_desired_state vds
           JOIN volumes v ON v.volume_id = vds.volume_id
           WHERE vds.attached_vm_id = ?
           ORDER BY v.volume_id"#,
    )
    .bind(&state.vm_id)
    .fetch_all(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to query attached volumes for migration authorization: {e}"),
    })?;

    if rows.is_empty() {
        // A diskless VM has no destination volume creation to authorize.
        return Ok(Vec::new());
    }

    let Some(secret) = signing_secret else {
        if allow_insecure_unauthenticated {
            warn!(
                migration_id = %state.migration_id,
                vm_id = %state.vm_id,
                "SECURITY: dispatching a disk migration WITHOUT control-plane authorizations \
                 (migration.allow_insecure_unauthenticated = true, development-only)"
            );
            return Ok(Vec::new());
        }
        return Err(ChvError::Unauthorized {
            reason: "disk migration requires a dedicated migration signing secret, but none is \
                     configured on the control plane; set [migration].signing_secret_file (or \
                     CHV_MIGRATION_SIGNING_SECRET). Refusing to dispatch an unauthorized \
                     migration"
                .to_string(),
        });
    };

    let codec = MigrationTokenCodec::new(secret).map_err(|e| ChvError::Unauthorized {
        reason: format!("invalid migration signing secret: {e}"),
    })?;
    let ttl = if token_ttl.is_zero() {
        DEFAULT_MIGRATION_TOKEN_TTL
    } else {
        token_ttl.min(MAX_MIGRATION_TOKEN_TTL)
    };

    let mut authorizations = Vec::with_capacity(rows.len());
    for (volume_id, capacity_bytes) in rows {
        let size_bytes = u64::try_from(capacity_bytes).map_err(|_| ChvError::Internal {
            reason: format!(
                "volume {volume_id} has a negative capacity ({capacity_bytes}); cannot authorize \
                 its migration"
            ),
        })?;
        let token = codec
            .mint(
                &state.source_node_id,
                &state.dest_node_id,
                &volume_id,
                size_bytes,
                ttl,
            )
            .map_err(|e| ChvError::Internal {
                reason: format!(
                    "failed to mint migration authorization for volume {volume_id}: {e}"
                ),
            })?;
        authorizations.push(proto::MigrationVolumeAuthorization { volume_id, token });
    }
    Ok(authorizations)
}

/// Execute the full migration state machine.
///
/// This drives the migration through all phases:
/// 1. Pending -> PreCopyDisk: Send migrate_vm to source agent to start disk precopy
/// 2. PreCopyDisk -> ConvergingDisk: Iteratively sync dirty blocks until convergence
/// 3. ConvergingDisk -> MemoryMigration: Transfer VM memory to destination
/// 4. MemoryMigration -> Paused: Pause VM for final sync
/// 5. Paused -> Completed: Resume VM on destination
///
/// Returns Ok(()) if migration completed successfully, Err if failed or rolled back.
#[tracing::instrument(
    skip(pool, node_client_pool, state),
    fields(
        migration_id = %state.migration_id,
        vm_id = %state.vm_id,
        source = %state.source_node_id,
        dest = %state.dest_node_id,
    )
)]
pub async fn execute_migration(
    pool: &StorePool,
    node_client_pool: &NodeClientPool,
    agent_transport: &AgentTransportConfig,
    state: &mut MigrationState,
    migration_signing_secret: Option<&[u8]>,
    migration_token_ttl: Duration,
    allow_insecure_unauthenticated: bool,
) -> Result<(), ChvError> {
    info!(
        migration_id = %state.migration_id,
        vm_id = %state.vm_id,
        source = %state.source_node_id,
        dest = %state.dest_node_id,
        "starting live migration"
    );
    metrics::counter!("chv_migration_started_total").increment(1);

    // Validate preconditions before committing to the migration.
    // These checks prevent wasted multi-hour migrations that would inevitably fail.
    validate_preconditions(pool, state).await?;

    // Look up VM disk and memory sizes for timeout calculation
    let (disk_size_gb, memory_size_gb) = get_vm_sizes(pool, &state.vm_id).await?;
    let timeouts = PhaseTimeouts::calculate(
        disk_size_gb,
        memory_size_gb,
        state.config.timeout_multiplier,
    );

    // Use configured total_timeout if provided, otherwise use calculated
    let total_timeout = if state.config.total_timeout_seconds > 0 {
        Duration::from_secs(state.config.total_timeout_seconds as u64)
    } else {
        Duration::from_secs(timeouts.total_secs)
    };

    // Issue #663: mint per-volume authorizations BEFORE contacting the
    // source agent. If the secret is missing/misconfigured this fails here,
    // so no unauthorized migration can start and no destination volume can
    // be provisioned.
    let volume_authorizations = build_migration_volume_authorizations(
        pool,
        state,
        migration_signing_secret,
        migration_token_ttl,
        allow_insecure_unauthenticated,
    )
    .await?;

    let migration_result = tokio::time::timeout(total_timeout, async {
        // Phase 1: PreCopyDisk - dispatch migrate_vm to source agent
        transition_phase(pool, state, MigrationPhase::PreCopyDisk).await?;

        // Cooperative cancel check: a cancel issued before precopy starts must
        // short-circuit before we contact the source agent at all.
        if is_cancel_requested(pool, &state.migration_id).await? {
            info!(
                migration_id = %state.migration_id,
                "cancel observed before precopy dispatch; rolling back"
            );
            rollback_precopy(pool, state).await?;
            return Err(ChvError::Internal {
                reason: format!(
                    "migration {} cancelled by operator (PreCopyDisk)",
                    state.migration_id
                ),
            });
        }

        let vm_generation = get_vm_generation(pool, &state.vm_id).await?;

        let node_repo = NodeRepository::new(pool.clone());
        let source_endpoint =
            resolve_node_endpoint(&node_repo, agent_transport, &state.source_node_id).await?;
        let mut source_client = node_client_pool
            .get_or_connect(&state.source_node_id, &source_endpoint)
            .await?;

        // Tokens ride the transient MigrateVm request only. They are never
        // written to the operation row/correlation_id.
        let mut dispatch_config = state.config.to_proto();
        dispatch_config.volume_authorizations = volume_authorizations;
        // The tokenless marker is explicit and rides only the transient
        // dispatch config. It is true only when this CP opted into the
        // development bypass AND no tokens were minted (no secret); the
        // source agent still requires its own opt-in gate.
        dispatch_config.allow_insecure_unauthenticated =
            allow_insecure_unauthenticated && dispatch_config.volume_authorizations.is_empty();

        let precopy_result = tokio::time::timeout(
            Duration::from_secs(timeouts.precopy_disk_secs),
            source_client.migrate_vm(
                &state.source_node_id,
                &state.vm_id,
                &vm_generation,
                &state.source_node_id,
                &state.dest_node_id,
                dispatch_config,
                &state.operation_id,
                None,
            ),
        )
        .await;

        match precopy_result {
            Ok(Ok(_ack)) => {
                info!(
                    migration_id = %state.migration_id,
                    "precopy disk phase initiated on source agent"
                );
            }
            Ok(Err(e)) => {
                warn!(
                    migration_id = %state.migration_id,
                    error = %e,
                    "precopy disk failed, initiating rollback"
                );
                rollback_precopy(pool, state).await?;
                return Err(e);
            }
            Err(_elapsed) => {
                warn!(
                    migration_id = %state.migration_id,
                    "precopy disk timed out, initiating rollback"
                );
                rollback_precopy(pool, state).await?;
                return Err(ChvError::Internal {
                    reason: format!(
                        "migration {} precopy disk timed out after {}s",
                        state.migration_id, timeouts.precopy_disk_secs
                    ),
                });
            }
        }

        // Phase 2: ConvergingDisk - wait for agent to converge dirty blocks
        transition_phase(pool, state, MigrationPhase::ConvergingDisk).await?;

        let converge_result = tokio::time::timeout(
            Duration::from_secs(timeouts.converging_disk_total_secs),
            wait_for_convergence(pool, state),
        )
        .await;

        match converge_result {
            Ok(Ok(())) => {
                info!(
                    migration_id = %state.migration_id,
                    "disk convergence achieved"
                );
            }
            Ok(Err(e)) => {
                warn!(
                    migration_id = %state.migration_id,
                    error = %e,
                    "disk convergence failed, initiating rollback"
                );
                rollback_precopy(pool, state).await?;
                return Err(e);
            }
            Err(_elapsed) => {
                warn!(
                    migration_id = %state.migration_id,
                    "disk convergence timed out, initiating rollback"
                );
                rollback_precopy(pool, state).await?;
                return Err(ChvError::Internal {
                    reason: format!(
                        "migration {} converging disk timed out after {}s",
                        state.migration_id, timeouts.converging_disk_total_secs
                    ),
                });
            }
        }

        // Phase 3: MemoryMigration - transfer VM memory
        // Cooperative cancel check between disk convergence and memory migration —
        // last clean rollback point before CH owns the live transfer.
        if is_cancel_requested(pool, &state.migration_id).await? {
            info!(
                migration_id = %state.migration_id,
                "cancel observed before memory migration; rolling back"
            );
            rollback_precopy(pool, state).await?;
            return Err(ChvError::Internal {
                reason: format!(
                    "migration {} cancelled by operator (before MemoryMigration)",
                    state.migration_id
                ),
            });
        }

        transition_phase(pool, state, MigrationPhase::MemoryMigration).await?;

        let memory_result = tokio::time::timeout(
            Duration::from_secs(timeouts.memory_migration_secs),
            wait_for_memory_migration(pool, state),
        )
        .await;

        match memory_result {
            Ok(Ok(())) => {
                info!(
                    migration_id = %state.migration_id,
                    "memory migration completed"
                );
            }
            Ok(Err(e)) => {
                // Cannot cleanly rollback during memory migration
                error!(
                    migration_id = %state.migration_id,
                    error = %e,
                    "memory migration failed, cannot rollback cleanly"
                );
                transition_phase(pool, state, MigrationPhase::Failed).await?;
                return Err(e);
            }
            Err(_elapsed) => {
                error!(
                    migration_id = %state.migration_id,
                    "memory migration timed out, marking failed (no clean rollback possible)"
                );
                transition_phase(pool, state, MigrationPhase::Failed).await?;
                return Err(ChvError::Internal {
                    reason: format!(
                        "migration {} memory migration timed out after {}s",
                        state.migration_id, timeouts.memory_migration_secs
                    ),
                });
            }
        }

        // The source agent reports `Completed` only after the Cloud
        // Hypervisor send-migration succeeded, so the authoritative VM state is
        // already on the destination and there is no safe rollback from here.
        // Pause-first mode (the only supported mode since #656) can leave the
        // destination VM paused, so resume it before moving placement, then
        // finalize idempotently. A failure in this handshake must never resume
        // a stale source VM.
        if post_memory_migration_action(pool, &state.migration_id).await?
            == PostMemoryMigration::AgentReportedCompleted
        {
            info!(
                migration_id = %state.migration_id,
                "source agent reported Completed; finalizing destination placement without rollback"
            );
            let resumer = NodeClientDestinationResumer {
                node_client_pool,
                agent_transport,
                paused_timeout_secs: timeouts.paused_secs,
            };
            finalize_agent_reported_completion(pool, state, &resumer).await?;
            notify_overlay_after_migration(pool, node_client_pool, agent_transport, state).await;
            return Ok(());
        }

        // Phase 4: Paused - final sync, VM is paused
        // Cooperative cancel check before we explicitly pause the source. After
        // memory migration succeeded, CH holds VM state on the destination, so
        // honoring cancel here means attempting `rollback_paused` (resume on
        // source) — best-effort and may fail if source has already released state.
        // Once paused, source VM state is on destination; cancel becomes "attempt
        // to resume on source" which is best-effort and may fail.
        if is_cancel_requested(pool, &state.migration_id).await? {
            warn!(
                migration_id = %state.migration_id,
                "cancel observed after memory migration; attempting best-effort rollback to source"
            );
            rollback_paused(pool, state, node_client_pool, agent_transport).await?;
            return Err(ChvError::Internal {
                reason: format!(
                    "migration {} cancelled by operator (post-MemoryMigration, best-effort)",
                    state.migration_id
                ),
            });
        }

        // Explicitly pause the source VM before final sync to ensure no writes
        // can occur during the final data transfer. Cloud Hypervisor's send-migration
        // typically pauses the VM internally, but we enforce it here for coordination.
        let node_repo = NodeRepository::new(pool.clone());
        let source_endpoint_for_pause =
            resolve_node_endpoint(&node_repo, agent_transport, &state.source_node_id).await?;
        let pause_result = node_client_pool
            .get_or_connect(&state.source_node_id, &source_endpoint_for_pause)
            .await;

        match pause_result {
            Ok(mut pause_client) => {
                if let Err(e) = pause_client
                    .pause_vm(
                        &state.source_node_id,
                        &state.vm_id,
                        &vm_generation,
                        &state.operation_id,
                        Some("control-plane"),
                    )
                    .await
                {
                    // Log but don't fail — the VM may already be paused by CH's
                    // send-migration protocol. If it truly isn't paused, the final
                    // sync will still work but may have slightly more dirty data.
                    warn!(
                        migration_id = %state.migration_id,
                        vm_id = %state.vm_id,
                        error = %e,
                        "failed to explicitly pause source VM for final sync (may already be paused by CH)"
                    );
                }
                info!(
                    migration_id = %state.migration_id,
                    vm_id = %state.vm_id,
                    "source VM paused for final sync"
                );
            }
            Err(e) => {
                warn!(
                    migration_id = %state.migration_id,
                    vm_id = %state.vm_id,
                    error = %e,
                    "could not connect to source agent for explicit pause (VM may already be paused)"
                );
            }
        }

        transition_phase(pool, state, MigrationPhase::Paused).await?;

        let node_repo = NodeRepository::new(pool.clone());
        let dest_endpoint =
            resolve_node_endpoint(&node_repo, agent_transport, &state.dest_node_id).await?;
        let mut dest_client = node_client_pool
            .get_or_connect(&state.dest_node_id, &dest_endpoint)
            .await?;

        // Resume VM on destination
        let resume_result = tokio::time::timeout(
            Duration::from_secs(timeouts.paused_secs),
            dest_client.resume_vm(
                &state.dest_node_id,
                &state.vm_id,
                &vm_generation,
                &state.operation_id,
                None,
            ),
        )
        .await;

        match resume_result {
            Ok(Ok(_ack)) => {
                info!(
                    migration_id = %state.migration_id,
                    "VM resumed on destination, migration complete"
                );
            }
            Ok(Err(e)) => {
                // Destination failed to resume - try to resume on source
                warn!(
                    migration_id = %state.migration_id,
                    error = %e,
                    "destination resume failed, attempting rollback to source"
                );
                rollback_paused(pool, state, node_client_pool, agent_transport).await?;
                return Err(e);
            }
            Err(_elapsed) => {
                warn!(
                    migration_id = %state.migration_id,
                    "destination resume timed out, attempting rollback to source"
                );
                rollback_paused(pool, state, node_client_pool, agent_transport).await?;
                return Err(ChvError::Internal {
                    reason: format!(
                        "migration {} paused phase timed out after {}s",
                        state.migration_id, timeouts.paused_secs
                    ),
                });
            }
        }

        // Phase 5: Completed — transition phase and update placement atomically
        // to prevent split-brain if crash occurs between the two operations.
        complete_migration_atomically(pool, state).await?;

        // Best-effort: send gratuitous ARP from the destination node so
        // peers' ARP caches and the fabric's kernel MAC learning re-point
        // to the VM's new location (ADR-021: correctness never depends on
        // control-plane-pushed FDB entries).
        notify_overlay_after_migration(pool, node_client_pool, agent_transport, state).await;

        Ok(())
    })
    .await;

    match migration_result {
        Ok(Ok(())) => {
            metrics::counter!("chv_migration_completed_total").increment(1);
            info!(
                migration_id = %state.migration_id,
                "migration completed successfully"
            );
            // Best-effort: disable dirty tracking on source volumes
            disable_source_dirty_tracking(pool, node_client_pool, agent_transport, state).await;
            Ok(())
        }
        Ok(Err(e)) => {
            metrics::counter!("chv_migration_failed_total").increment(1);
            // Migration failed (already marked Failed or RolledBack in the inner logic)
            // Best-effort: disable dirty tracking on source volumes
            disable_source_dirty_tracking(pool, node_client_pool, agent_transport, state).await;
            Err(e)
        }
        Err(_elapsed) => {
            metrics::counter!("chv_migration_failed_total").increment(1);
            // Total timeout exceeded
            error!(
                migration_id = %state.migration_id,
                "total migration timeout exceeded"
            );
            transition_phase(pool, state, MigrationPhase::Failed).await?;
            // Best-effort: disable dirty tracking on source volumes
            disable_source_dirty_tracking(pool, node_client_pool, agent_transport, state).await;
            Err(ChvError::Internal {
                reason: format!(
                    "migration {} exceeded total timeout of {}s",
                    state.migration_id,
                    total_timeout.as_secs()
                ),
            })
        }
    }
}

/// Transition the migration to a new phase, updating the database.
pub(crate) async fn transition_phase(
    pool: &StorePool,
    state: &mut MigrationState,
    new_phase: MigrationPhase,
) -> Result<(), ChvError> {
    state.phase = new_phase;
    update_migration_phase(pool, &state.migration_id, new_phase).await
}

/// Rollback during PreCopyDisk or ConvergingDisk phases.
/// VM continues on source, abort migration, mark as RolledBack.
async fn rollback_precopy(pool: &StorePool, state: &mut MigrationState) -> Result<(), ChvError> {
    warn!(
        migration_id = %state.migration_id,
        phase = %state.phase.as_str(),
        "rolling back migration (precopy/converge phase)"
    );
    transition_phase(pool, state, MigrationPhase::RolledBack).await?;
    Ok(())
}

/// Rollback during Paused phase.
/// If destination fails to resume, try to resume on source.
async fn rollback_paused(
    pool: &StorePool,
    state: &mut MigrationState,
    node_client_pool: &NodeClientPool,
    agent_transport: &AgentTransportConfig,
) -> Result<(), ChvError> {
    warn!(
        migration_id = %state.migration_id,
        "attempting rollback: resuming VM on source"
    );

    let node_repo = NodeRepository::new(pool.clone());
    let source_endpoint =
        resolve_node_endpoint(&node_repo, agent_transport, &state.source_node_id).await?;
    let resume_source = node_client_pool
        .get_or_connect(&state.source_node_id, &source_endpoint)
        .await;

    match resume_source {
        Ok(mut client) => {
            let gen = get_vm_generation(pool, &state.vm_id)
                .await
                .unwrap_or_else(|_| "1".to_string());
            match client
                .resume_vm(
                    &state.source_node_id,
                    &state.vm_id,
                    &gen,
                    &state.operation_id,
                    None,
                )
                .await
            {
                Ok(_) => {
                    info!(
                        migration_id = %state.migration_id,
                        "VM resumed on source after failed destination resume"
                    );
                    transition_phase(pool, state, MigrationPhase::RolledBack).await?;
                }
                Err(e) => {
                    error!(
                        migration_id = %state.migration_id,
                        error = %e,
                        "failed to resume VM on source during rollback, marking Failed"
                    );
                    transition_phase(pool, state, MigrationPhase::Failed).await?;
                }
            }
        }
        Err(e) => {
            error!(
                migration_id = %state.migration_id,
                error = %e,
                "failed to connect to source agent during rollback, marking Failed"
            );
            transition_phase(pool, state, MigrationPhase::Failed).await?;
        }
    }

    Ok(())
}

/// Disable dirty tracking on all source volumes after migration completes (success or failure).
///
/// Per ADR-012: "Dirty tracking MUST be disabled on source after migration completes
/// (success or failure)." Leaving it enabled causes ~15-20% I/O degradation.
///
/// This is best-effort: failures are logged as warnings but do not fail the overall operation.
async fn disable_source_dirty_tracking(
    pool: &StorePool,
    node_client_pool: &NodeClientPool,
    agent_transport: &AgentTransportConfig,
    state: &MigrationState,
) {
    // Query volumes attached to the migrating VM.
    let volumes: Result<Vec<(String,)>, _> =
        sqlx::query_as("SELECT volume_id FROM volume_desired_state WHERE attached_vm_id = ?")
            .bind(&state.vm_id)
            .fetch_all(pool)
            .await;

    let volume_ids = match volumes {
        Ok(rows) => rows,
        Err(e) => {
            warn!(
                migration_id = %state.migration_id,
                vm_id = %state.vm_id,
                error = %e,
                "failed to query volumes for dirty tracking cleanup (best-effort)"
            );
            return;
        }
    };

    if volume_ids.is_empty() {
        return;
    }

    // Connect to the source agent.
    let node_repo = NodeRepository::new(pool.clone());
    let source_endpoint =
        match resolve_node_endpoint(&node_repo, agent_transport, &state.source_node_id).await {
            Ok(endpoint) => endpoint,
            Err(e) => {
                warn!(
                    migration_id = %state.migration_id,
                    vm_id = %state.vm_id,
                    error = %e,
                    "failed to resolve source agent endpoint (best-effort)"
                );
                return;
            }
        };
    let mut source_client = match node_client_pool
        .get_or_connect(&state.source_node_id, &source_endpoint)
        .await
    {
        Ok(client) => client,
        Err(e) => {
            warn!(
                migration_id = %state.migration_id,
                source_node_id = %state.source_node_id,
                error = %e,
                "failed to connect to source agent for dirty tracking cleanup (best-effort)"
            );
            return;
        }
    };

    // For each volume, send a desired state update that disables dirty tracking.
    // The agent interprets a volume spec with `dirty_tracking: false` as a signal
    // to stop tracking dirty blocks on the volume.
    for (volume_id,) in &volume_ids {
        let spec_json = serde_json::json!({
            "dirty_tracking": false
        });
        let spec_bytes = serde_json::to_vec(&spec_json).unwrap_or_default();

        match source_client
            .apply_volume_desired_state(
                &state.source_node_id,
                volume_id,
                "0", // generation 0 — best-effort cleanup, no ordering guarantee needed
                spec_bytes,
                &state.operation_id,
                Some("control-plane"),
            )
            .await
        {
            Ok(_) => {
                info!(
                    migration_id = %state.migration_id,
                    volume_id = %volume_id,
                    source_node_id = %state.source_node_id,
                    "disabled dirty tracking on source volume"
                );
            }
            Err(e) => {
                warn!(
                    migration_id = %state.migration_id,
                    volume_id = %volume_id,
                    source_node_id = %state.source_node_id,
                    error = %e,
                    "failed to disable dirty tracking on source volume (best-effort)"
                );
            }
        }
    }
}

/// Query the volume IDs attached to a VM.
/// Wait for disk convergence by polling the migration record.
/// Wait for disk convergence by polling the migration record.
///
/// The agent reports stord's per-volume status (max convergence round, max
/// dirty blocks remaining) via telemetry roughly every 5 s; this loop polls
/// the persisted row on the same cadence.
///
/// Convergence is declared when either:
/// - the agent-reported dirty count drops to or below the configured
///   threshold AND the disk transfer has demonstrably reached dirty sync
///   (`convergence_round >= 1` — see the guard comment at the primary check
///   below), or
/// - the agent reports the disk work done (`MemoryMigration` phase or
///   beyond) — the path diskless VMs converge through, since they skip the
///   disk loop and never run a dirty round.
///
/// Safety nets:
/// - Row freshness: if the row stops being updated the agent has stopped
///   reporting, and the migration is rolled back.
/// - Dirty-sync caps: once dirty sync has begun (`round >= 1`), the loop
///   proceeds to the memory phase after the round cap or a bounded amount
///   of dirty-sync poll time without convergence — matching stord's own
///   forced cutover at MAX_DIRTY_ROUNDS (the sender moves to final sync
///   there, it does not fail). The memory phase's timeout budget bounds
///   the remaining work.
/// - Max total: 7200 s hard cap, and the outer per-phase timeout
///   (PhaseTimeouts) always applies.
pub(crate) async fn wait_for_convergence(
    pool: &StorePool,
    state: &MigrationState,
) -> Result<(), ChvError> {
    let max_rounds = state.config.max_convergence_rounds;
    let threshold = state.config.dirty_threshold_blocks as i64;
    let mut poll_count: u32 = 0;
    let mut dirty_sync_polls: u32 = 0;
    let started = tokio::time::Instant::now();

    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        poll_count += 1;

        // Cooperative cancel check: observe the flag at every iteration. This
        // is a safe point — we have not yet read other state for this round,
        // so an early return here cannot leave anything inconsistent.
        if is_cancel_requested(pool, &state.migration_id).await? {
            info!(
                migration_id = %state.migration_id,
                round = state.convergence_round,
                "cancel observed during convergence; rolling back"
            );
            return Err(ChvError::Internal {
                reason: format!(
                    "migration {} cancelled by operator during convergence",
                    state.migration_id
                ),
            });
        }

        // Enforce max total time
        if started.elapsed().as_secs() >= MAX_TOTAL_SECS {
            warn!(
                migration_id = %state.migration_id,
                elapsed_secs = started.elapsed().as_secs(),
                "convergence exceeded max total time (7200s), forcing transition"
            );
            return Err(ChvError::Internal {
                reason: format!(
                    "migration {} convergence timeout: exceeded max total time ({}s)",
                    state.migration_id, MAX_TOTAL_SECS
                ),
            });
        }

        let row: Option<(String, i64, i64, String)> = sqlx::query_as(
            "SELECT phase, convergence_round, dirty_blocks_remaining, updated_at FROM migrations WHERE migration_id = ?",
        )
        .bind(&state.migration_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to poll migration convergence: {e}"),
        })?;

        match row {
            Some((phase, round, dirty_remaining, updated_at)) => {
                if phase == "Failed" || phase == "RolledBack" {
                    return Err(ChvError::Internal {
                        reason: format!(
                            "migration {} entered terminal phase {} during convergence",
                            state.migration_id, phase
                        ),
                    });
                }

                // Primary check: agent-reported dirty blocks below
                // threshold — guarded by evidence that the disk
                // transfer has actually reached dirty sync (#582).
                //
                // `dirty_blocks_remaining` is 0 until stord's first
                // dirty-sync round snapshots the bitmap (and the
                // migration row is created with 0), so a bare
                // `dirty <= threshold` is vacuously true during bulk
                // copy: it declared convergence on the first poll of
                // any migration while the transfer was still running,
                // and the memory phase then ran under its own timeout
                // budget with the VM paused for the remainder of the
                // disk transfer.
                //
                // `round >= 1` closes that: stord sets
                // `convergence_round` to 1 at the top of dirty-sync
                // round 1 — before any dirty count exists — and a
                // Completed task always passes through at least round
                // 1, so round >= 1 means bulk copy has finished. It
                // also covers the pre-telemetry window (the row is
                // created with round 0). The agent reports the max
                // round across volumes, so this holds once ANY volume
                // has finished bulk copy.
                //
                // Disclosed residual (#582, see the adoption record):
                // in multi-volume skew — an early volume converged
                // (round >= 1, dirty 0) while a later volume is still
                // in bulk copy — the max-dirty signal is 0 and this
                // check passes early. The row cannot express that
                // state today: stord's `bytes_transferred` excludes
                // bulk bytes and the agent's phase vocabulary has no
                // "all volumes finished bulk" value. The migration
                // still completes correctly (the final sync waits for
                // every volume); the cost is that the memory phase's
                // timeout budget starts early. Pinned by
                // `test_wait_for_convergence_multi_volume_skew_residual_is_pinned`.
                // (`dirty_remaining >= 0` is deliberate defense, not a
                // tautology: the column is INTEGER NOT NULL but SQLite
                // integers can be negative, and corrupt telemetry must
                // not count as "below threshold".)
                if round >= 1 && dirty_remaining >= 0 && dirty_remaining <= threshold {
                    info!(
                        migration_id = %state.migration_id,
                        round = round,
                        dirty_remaining = dirty_remaining,
                        "convergence achieved: dirty blocks below threshold"
                    );
                    return Ok(());
                }

                // Agent-reported disk-work-done signal: the agent
                // reports `MemoryMigration` once all volumes completed
                // — or, in default mode, at the final-sync pause — and
                // immediately for diskless VMs, which skip the disk
                // loop entirely (no dirty rounds, so the round signal
                // above can never fire for them). `Paused`/`Completed`
                // are further still (accepted defensively: the agent
                // does not report `Paused`/`Completed` during this
                // window today, but they are unambiguous disk-done
                // signals if its vocabulary grows). In multi-volume
                // skew this fires early too — the early volume's
                // final-sync pause — the phase-based trigger of the
                // disclosed residual (the round-based trigger is at
                // the primary check). The CP last wrote
                // `ConvergingDisk` to this row, so any of these phases
                // was written by the agent. Without this signal a
                // diskless migration could never converge (pre-fix it
                // "worked" only via the vacuous first-poll check).
                if phase == "MemoryMigration" || phase == "Paused" || phase == "Completed" {
                    info!(
                        migration_id = %state.migration_id,
                        phase = %phase,
                        "convergence achieved: agent reported disk work complete"
                    );
                    return Ok(());
                }

                // Liveness: the agent's disk-poll loop reports every
                // ~5 s and the agent daemon flushes the pending
                // telemetry queue every ~5 s tick, refreshing
                // `updated_at` even when the values are unchanged
                // (bulk copy freezes them at 0 — bulk progress is
                // invisible in this row). A row older than
                // STALE_ROW_SECS means the agent stopped reporting.
                // (Both the row's timestamp and `OffsetDateTime::now_utc()` come from
                // the same host, so only a forward clock step > 90 s
                // during a healthy migration could false-fire this —
                // fail-safe: it rolls back, it never corrupts.)
                let row_age_secs = match chv_common::datetime::parse_rfc3339(&updated_at) {
                    Ok(ts) => Some((time::OffsetDateTime::now_utc() - ts).whole_seconds()),
                    Err(e) => {
                        // The column is written by our own strftime
                        // ('%Y-%m-%dT%H:%M:%SZ'), so this should be
                        // impossible — fail open for this poll (the
                        // outer timeouts still bound the phase) but
                        // say so.
                        warn!(
                            migration_id = %state.migration_id,
                            updated_at = %updated_at,
                            error = %e,
                            "unparseable updated_at; freshness check skipped for this poll"
                        );
                        None
                    }
                };
                if row_age_secs.is_some_and(|age| age > STALE_ROW_SECS) {
                    warn!(
                        migration_id = %state.migration_id,
                        round = round,
                        dirty_remaining = dirty_remaining,
                        row_age_secs = row_age_secs,
                        "migration row stale: agent stopped reporting"
                    );
                    return Err(ChvError::Internal {
                        reason: format!(
                            "migration {} stalled: no telemetry update for over {}s (round {})",
                            state.migration_id, STALE_ROW_SECS, round
                        ),
                    });
                }

                // Dirty-sync time bookkeeping: count polls only once
                // dirty sync has begun — bulk-copy time (round 0) must
                // not consume the dirty-sync budget.
                if round >= 1 {
                    dirty_sync_polls += 1;
                }

                // Dirty-sync caps: once round >= 1, bound how long we
                // wait for the dirty count to fall below threshold —
                // the round cap, or a bounded amount of dirty-sync
                // poll time (bulk-copy polls are excluded above). On
                // cap we PROCEED to the memory phase — matching
                // stord's own forced cutover at MAX_DIRTY_ROUNDS (the
                // sender moves to final sync there, it does not fail)
                // and this branch's original stated intent. The memory
                // phase's timeout budget bounds the remaining work.
                //
                // During round 0 (bulk copy) these caps must not fire
                // at all: bulk progress is invisible in the row, so a
                // legitimately long bulk copy would otherwise be
                // mistaken for non-convergence. Round-0 time is bounded
                // by MAX_TOTAL_SECS and the outer phase timeout.
                // `max_convergence_rounds` is operator-supplied and
                // unvalidated above the proto layer's defaults, so bound
                // the multiplication against overflow (a giant config
                // value saturates the cap rather than wrapping).
                if round >= 1
                    && (round >= max_rounds as i64
                        || dirty_sync_polls >= max_rounds.saturating_mul(6))
                {
                    warn!(
                        migration_id = %state.migration_id,
                        rounds = round,
                        poll_count = poll_count,
                        dirty_sync_polls = dirty_sync_polls,
                        dirty_remaining = dirty_remaining,
                        "convergence round limit reached, proceeding to memory migration"
                    );
                    return Ok(());
                }
            }
            None => {
                return Err(ChvError::Internal {
                    reason: format!("migration {} record not found", state.migration_id),
                });
            }
        }
    }
}

/// Wait for memory migration to complete by polling the migration record.
async fn wait_for_memory_migration(
    pool: &StorePool,
    state: &MigrationState,
) -> Result<(), ChvError> {
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;

        let row: Option<(String,)> =
            sqlx::query_as("SELECT phase FROM migrations WHERE migration_id = ?")
                .bind(&state.migration_id)
                .fetch_optional(pool)
                .await
                .map_err(|e| ChvError::Internal {
                    reason: format!("failed to poll migration memory phase: {e}"),
                })?;

        match row {
            Some((phase,)) => {
                // Agent transitions to Paused when memory migration is done
                if phase == "Paused" || phase == "Completed" {
                    return Ok(());
                }
                if phase == "Failed" || phase == "RolledBack" {
                    return Err(ChvError::Internal {
                        reason: format!(
                            "migration {} entered terminal phase {} during memory migration",
                            state.migration_id, phase
                        ),
                    });
                }
                // Still in MemoryMigration, keep waiting
            }
            None => {
                return Err(ChvError::Internal {
                    reason: format!("migration {} record not found", state.migration_id),
                });
            }
        }
    }
}

/// Update the migration phase in the database.
pub(crate) async fn update_migration_phase(
    pool: &StorePool,
    migration_id: &str,
    phase: MigrationPhase,
) -> Result<(), ChvError> {
    let completed_at = if phase.is_terminal() {
        Some("strftime('%Y-%m-%dT%H:%M:%SZ', 'now')")
    } else {
        None
    };

    // A terminal row must never move again: the reaper/recovery/operator
    // already ended control-plane ownership, and a zombie in-process task
    // transitioning it back to a non-terminal phase would resurrect it (and
    // could make the agent-cancel drain abort a task that is live again).
    // The same guard is applied to terminal transitions so Failed cannot be
    // rewritten to Completed/RolledBack behind the new owner's back.
    let affected = if completed_at.is_some() {
        // A terminal `Failed`/`RolledBack` transition ends control-plane
        // ownership, but the source and destination agents' detached
        // `MigrateVm` tasks may still be alive. Queue a bounded cancel for
        // the reaper to drain (#656). `Completed` clears any stale marker:
        // its tasks have already finished.
        sqlx::query(
            r#"UPDATE migrations
               SET phase = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                   agent_cancel_pending = CASE
                       WHEN ? = 'Completed' THEN 0
                       WHEN ? IN ('Failed', 'RolledBack')
                            AND migration_lane = 'legacy' THEN 1
                       ELSE agent_cancel_pending
                   END
               WHERE migration_id = ?
                 AND migration_lane = 'legacy'
                 AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')"#,
        )
        .bind(phase.as_str())
        .bind(phase.as_str())
        .bind(phase.as_str())
        .bind(migration_id)
        .execute(pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to update migration phase: {e}"),
        })?
        .rows_affected()
    } else {
        sqlx::query(
            r#"UPDATE migrations
               SET phase = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
               WHERE migration_id = ?
                 AND migration_lane = 'legacy'
                 AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')"#,
        )
        .bind(phase.as_str())
        .bind(migration_id)
        .execute(pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to update migration phase: {e}"),
        })?
        .rows_affected()
    };

    if affected == 0 {
        // The row is missing or already terminal. Both are no-ops for the
        // database; the local state machine may still be finishing cleanup,
        // but it must not be allowed to drive the persisted phase again.
        warn!(
            migration_id = %migration_id,
            requested_phase = phase.as_str(),
            "migration phase transition skipped: row is missing or already terminal"
        );
    }

    Ok(())
}

/// Check whether a cooperative cancel has been requested for the given migration.
///
/// Cancel is signalled by the `cancel_requested_at` column being non-NULL. This
/// function is invoked at safe points by the long-running migration loop so that
/// an operator-initiated cancel can be observed without forcing a hard abort.
pub(crate) async fn is_cancel_requested(
    pool: &StorePool,
    migration_id: &str,
) -> Result<bool, ChvError> {
    let result: Option<Option<String>> =
        sqlx::query_scalar("SELECT cancel_requested_at FROM migrations WHERE migration_id = ?")
            .bind(migration_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to check cancel flag: {e}"),
            })?;
    Ok(result.flatten().is_some())
}

/// Outcome of a cooperative cancel request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelMigrationOutcome {
    /// Cancel flag has been set; migration loop will observe it at the next safe point.
    Requested,
    /// Cancel flag was already set on a prior call; idempotent no-op.
    AlreadyRequested,
    /// Migration is already terminal. `Completed` is a true no-op; for
    /// `Failed`/`RolledBack` the call still queues an agent-side cancel of any
    /// surviving detached task.
    AlreadyTerminal,
    /// No migration with the given ID was found.
    NotFound,
}

/// Public API: request a cooperative cancel for an in-flight migration.
///
/// This is a sideband signal — it does not change the FSM phase. The long-running
/// migration loop polls the `cancel_requested_at` column at safe points and
/// transitions to `RolledBack` (or best-effort recovery during MemoryMigration /
/// Paused) when the flag is observed.
///
/// The call is idempotent: setting the flag twice is harmless. `Completed` is a
/// true no-op because both detached agent tasks have finished. `Failed` and
/// `RolledBack` cannot be rolled back any further, but they still queue a
/// durable `agent_cancel_pending` marker so the reaper aborts any detached
/// `MigrateVm` task that outlived control-plane ownership.
///
/// Cancel is honored at:
///  - Pending → no-op until the loop starts; observed at PreCopyDisk entry.
///  - PreCopyDisk → observed between phases; triggers `rollback_precopy`.
///  - ConvergingDisk → observed at top of each `wait_for_convergence` iteration.
///  - Paused → operator must call `rollback_paused` separately; here we just mark
///    the flag, and the existing destination-resume failure path takes over if
///    relevant. Once paused, source VM state is on destination; cancel becomes
///    "attempt to resume on source" which is best-effort and may fail.
///  - MemoryMigration → flag is observable but cancel is best-effort: CH may be
///    mid-transfer with no clean rollback path.
///  - Completed/Failed/RolledBack → no-op (`AlreadyTerminal`).
pub async fn request_migration_cancel(
    pool: &StorePool,
    migration_id: &str,
) -> Result<CancelMigrationOutcome, ChvError> {
    request_migration_cancel_with_audit(pool, migration_id, None).await
}

/// Audited form of [`request_migration_cancel`].
///
/// The phase read, cancel-flag update, terminal agent-cancel marker, and the
/// audit outbox row all share one `BEGIN IMMEDIATE` transaction. A failure to
/// enqueue the evidence rolls the mutation back (fail-closed); the ticket is
/// only marked committed after the transaction commits. Deterministic
/// outcomes pre-stamp their final status (202 requested/already-requested,
/// 200 already-terminal, 404 not-found) before the outbox row is written.
pub async fn request_migration_cancel_with_audit(
    pool: &StorePool,
    migration_id: &str,
    audit: Option<&chv_webui_bff::audit::AuditTicket>,
) -> Result<CancelMigrationOutcome, ChvError> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE;")
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to begin migration cancel transaction for {migration_id}: {e}"),
        })?;

    // Look up current phase, lane, cancel state, and durable boundary markers
    // in one read inside the tx.
    #[derive(sqlx::FromRow)]
    struct CancelLookupRow {
        phase: String,
        cancel_requested_at: Option<String>,
        migration_lane: String,
        core_cancel_state: String,
        send_invoked_at: Option<String>,
        destination_receiver_ready_at: Option<String>,
    }
    let row: Option<CancelLookupRow> = sqlx::query_as(
        "SELECT phase, cancel_requested_at, migration_lane, core_cancel_state, \
                send_invoked_at, destination_receiver_ready_at \
           FROM migrations WHERE migration_id = ?",
    )
    .bind(migration_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to look up migration {migration_id} for cancel: {e}"),
    })?;

    let repo = chv_controlplane_store::MigrationRepository::new(pool.clone());
    let outcome = match row {
        None => CancelMigrationOutcome::NotFound,
        Some(CancelLookupRow {
            phase,
            cancel_requested_at: existing_flag,
            migration_lane,
            core_cancel_state,
            send_invoked_at,
            destination_receiver_ready_at,
        }) => {
            let lane = crate::migration_core::MigrationLane::from_persisted(&migration_lane)
                .map_err(|error| ChvError::Precondition {
                    code: "MIGRATION_LANE_UNKNOWN".to_string(),
                    reason: format!(
                        "migration {migration_id} has unknown persisted lane \
                         {migration_lane:?}; refusing cancel: {error}"
                    ),
                })?;
            let terminal = matches!(
                phase.as_str(),
                "Completed" | "Failed" | "RolledBack" | "NeedsAttention"
            );
            match lane {
                crate::migration_core::MigrationLane::Legacy => {
                    // Once terminal, cancel is meaningless — do not flip the flag. A
                    // `Failed`/`RolledBack` row, however, may still have a detached source
                    // agent task: queue the agent-side cancel so an operator-initiated
                    // cancel of an already-terminal migration can still abort it (#656).
                    if terminal {
                        if matches!(phase.as_str(), "Failed" | "RolledBack") {
                            repo.mark_agent_cancel_pending_in_tx(&mut tx, migration_id)
                                .await
                                .map_err(|e| ChvError::Internal {
                                    reason: format!(
                                        "failed to queue agent cancel for terminal migration {migration_id}: {e}"
                                    ),
                                })?;
                        }
                        CancelMigrationOutcome::AlreadyTerminal
                    } else if existing_flag.is_some() {
                        CancelMigrationOutcome::AlreadyRequested
                    } else {
                        // Set the flag. The phase guard in WHERE is belt-and-suspenders against a
                        // race where the migration completed between the SELECT above and this UPDATE.
                        let affected = sqlx::query(
                            r#"UPDATE migrations
                                  SET cancel_requested_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                                WHERE migration_id = ?
                                  AND migration_lane = 'legacy'
                                  AND cancel_requested_at IS NULL
                                  AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')"#,
                        )
                        .bind(migration_id)
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| ChvError::Internal {
                            reason: format!("failed to set cancel flag for {migration_id}: {e}"),
                        })?
                        .rows_affected();

                        if affected == 0 {
                            // Race: another writer set the flag, or migration reached terminal
                            // phase. Re-read inside the same transaction for a precise outcome.
                            let phase_now: Option<String> = sqlx::query_scalar(
                                "SELECT phase FROM migrations WHERE migration_id = ?",
                            )
                            .bind(migration_id)
                            .fetch_optional(&mut *tx)
                            .await
                            .map_err(|e| ChvError::Internal {
                                reason: format!("failed to recheck phase after cancel race: {e}"),
                            })?;
                            match phase_now.as_deref() {
                                Some("Failed") | Some("RolledBack") => {
                                    // We lost the race to a terminal transition that may have been
                                    // written by an older/agent-reported path. Queue the
                                    // agent-side cancel here too instead of assuming it happened.
                                    repo.mark_agent_cancel_pending_in_tx(&mut tx, migration_id)
                                        .await
                                        .map_err(|e| ChvError::Internal {
                                            reason: format!(
                                                "failed to queue agent cancel after terminal race for {migration_id}: {e}"
                                            ),
                                        })?;
                                    CancelMigrationOutcome::AlreadyTerminal
                                }
                                Some("Completed") | Some("NeedsAttention") => {
                                    CancelMigrationOutcome::AlreadyTerminal
                                }
                                Some(_) => CancelMigrationOutcome::AlreadyRequested,
                                None => CancelMigrationOutcome::NotFound,
                            }
                        } else {
                            CancelMigrationOutcome::Requested
                        }
                    }
                }
                crate::migration_core::MigrationLane::Core => {
                    // P7-5: Core cancellation never queues the legacy detached-task
                    // marker and never confirms from an ack here. Pre-send/pre-
                    // receiver-ready cancellation enters `requested` for the Core
                    // cleanup drain; once send or durable receiver-ready is reached
                    // it is parked `needs_attention` and can never roll back/confirm.
                    if terminal {
                        CancelMigrationOutcome::AlreadyTerminal
                    } else if existing_flag.is_some()
                        || !matches!(core_cancel_state.as_str(), "none")
                    {
                        CancelMigrationOutcome::AlreadyRequested
                    } else {
                        let boundary_reached = send_invoked_at.is_some()
                            || destination_receiver_ready_at.is_some()
                            || matches!(phase.as_str(), "Cutover" | "Activating");
                        let next_state = if boundary_reached {
                            "needs_attention"
                        } else {
                            "requested"
                        };
                        let affected = sqlx::query(
                            r#"UPDATE migrations
                                  SET cancel_requested_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
                                      core_cancel_state = ?
                                WHERE migration_id = ?
                                  AND migration_lane = 'core'
                                  AND cancel_requested_at IS NULL
                                  AND core_cancel_state = 'none'
                                  AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')"#,
                        )
                        .bind(next_state)
                        .bind(migration_id)
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| ChvError::Internal {
                            reason: format!(
                                "failed to set Core cancel state for {migration_id}: {e}"
                            ),
                        })?
                        .rows_affected();
                        if affected == 0 {
                            let phase_now: Option<String> = sqlx::query_scalar(
                                "SELECT phase FROM migrations WHERE migration_id = ?",
                            )
                            .bind(migration_id)
                            .fetch_optional(&mut *tx)
                            .await
                            .map_err(|e| ChvError::Internal {
                                reason: format!(
                                    "failed to recheck Core phase after cancel race: {e}"
                                ),
                            })?;
                            match phase_now.as_deref() {
                                Some("Completed")
                                | Some("Failed")
                                | Some("RolledBack")
                                | Some("NeedsAttention") => CancelMigrationOutcome::AlreadyTerminal,
                                Some(_) => CancelMigrationOutcome::AlreadyRequested,
                                None => CancelMigrationOutcome::NotFound,
                            }
                        } else {
                            CancelMigrationOutcome::Requested
                        }
                    }
                }
            }
        }
    };

    if let Some(ticket) = audit {
        ticket.set_resource(Some("migration"), Some(migration_id));
        let (outcome_label, status_code) = match outcome {
            CancelMigrationOutcome::Requested | CancelMigrationOutcome::AlreadyRequested => {
                (chv_controlplane_store::AUDIT_OUTCOME_SUCCESS, 202_i64)
            }
            CancelMigrationOutcome::AlreadyTerminal => {
                (chv_controlplane_store::AUDIT_OUTCOME_SUCCESS, 200_i64)
            }
            CancelMigrationOutcome::NotFound => {
                (chv_controlplane_store::AUDIT_OUTCOME_FAILED, 404_i64)
            }
        };
        ticket.set_final_outcome(outcome_label, status_code);
        if let Some(inner) = ticket.as_ref() {
            let insert = inner.outbox_insert();
            chv_controlplane_store::audit_outbox::enqueue_on_tx(&mut tx, &insert)
                .await
                .map_err(|e| ChvError::Internal {
                    reason: format!("failed to enqueue migration cancel audit evidence: {e}"),
                })?;
        }
    }

    tx.commit().await.map_err(|e| ChvError::Internal {
        reason: format!("failed to commit migration cancel for {migration_id}: {e}"),
    })?;
    if let Some(ticket) = audit {
        ticket.mark_committed();
    }

    if matches!(outcome, CancelMigrationOutcome::Requested) {
        info!(
            migration_id = %migration_id,
            "cancel requested for migration"
        );
        metrics::counter!("chv_migration_cancel_requested_total").increment(1);
    }
    Ok(outcome)
}

/// Create a migration record in the database.
///
/// Admission is the journal write. The contract requires at most one
/// non-terminal migration per VM, enforced in the store; the preflight check
/// is a check-then-act race, so the insert itself must refuse when another
/// live row exists. `INSERT ... WHERE NOT EXISTS` is one SQLite statement
/// under the write lock and `ux_migrations_one_active_per_vm` is the hard
/// backstop.
pub async fn create_migration_record(
    pool: &StorePool,
    state: &MigrationState,
) -> Result<(), ChvError> {
    // `mode` is durable at journal time and must never change afterwards
    // (contract §4 rule 1): recovery, the reaper, and progress handling all
    // branch on it.
    let result = sqlx::query(
        r#"INSERT INTO migrations (migration_id, operation_id, vm_id, source_node_id, destination_node_id, phase, mode)
           SELECT ?, ?, ?, ?, ?, ?, ?
            WHERE NOT EXISTS (
                SELECT 1 FROM migrations
                 WHERE vm_id = ?
                   AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
                   AND migration_id != ?
            )"#,
    )
    .bind(&state.migration_id)
    .bind(&state.operation_id)
    .bind(&state.vm_id)
    .bind(&state.source_node_id)
    .bind(&state.dest_node_id)
    .bind(state.phase.as_str())
    .bind(state.config.mode.as_str())
    .bind(&state.vm_id)
    .bind(&state.migration_id)
    .execute(pool)
    .await
    .map_err(|e| {
        if e.as_database_error()
            .is_some_and(|db| db.is_unique_violation())
        {
            ChvError::Conflict {
                resource: "migration".to_string(),
                id: format!(
                    "MIGRATION_IN_PROGRESS: vm {} already has a non-terminal migration",
                    state.vm_id
                ),
            }
        } else {
            ChvError::Internal {
                reason: format!("failed to create migration record: {e}"),
            }
        }
    })?;
    if result.rows_affected() != 1 {
        let active: Option<(String, String)> = sqlx::query_as(
            r#"SELECT migration_id, phase FROM migrations
                WHERE vm_id = ?
                  AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
                  AND migration_id != ?
                LIMIT 1"#,
        )
        .bind(&state.vm_id)
        .bind(&state.migration_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to read the conflicting migration: {e}"),
        })?;
        let detail = match active {
            Some((migration_id, phase)) => format!("{migration_id} is in phase {phase}"),
            None => "another non-terminal row exists".to_string(),
        };
        return Err(ChvError::Conflict {
            resource: "migration".to_string(),
            id: format!(
                "MIGRATION_IN_PROGRESS: vm {} already has a non-terminal migration ({detail})",
                state.vm_id
            ),
        });
    }
    Ok(())
}

/// What a re-dispatched `MigrateVm` operation must do with the migration row
/// an earlier attempt may have left behind.
///
/// The migration state machine is not resumable. Re-running it from
/// `Pending` would re-commit handoff tickets and — worst case — re-invoke
/// the source send after the first attempt already moved the guest. The
/// orchestrator retries every failed dispatch, so the distinction has to be
/// durable, not a local flag:
///
/// * [`RestartPreSend`](Self::RestartPreSend): no row, or a row a
///   rollback terminalised **before** the source send. Discarding it and
///   journaling a fresh attempt is safe and is how a transient preflight
///   failure (destination unreachable, node briefly unschedulable) recovers
///   on the operation's own retry.
/// * [`Terminal`](Self::Terminal): the source send was invoked, or the row
///   is `NeedsAttention`/`Completed`. The control plane no longer owns the
///   guest; a retry must never restart the machine.
/// * [`InFlight`](Self::InFlight): a non-terminal pre-send row with no send
///   marker (for example a control-plane restart between journal and
///   prepare). Recovery or the reaper owns it; a second state machine for
///   the same operation is forbidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MigrationRetryDisposition {
    RestartPreSend,
    Terminal,
    InFlight,
}

/// Lift the stable `MIGRATION_*` code out of a migration error.
///
/// The shared state machine prefixes every refusal/failure with its contract
/// code (`refusal()`), and the operation row is the operator-visible surface.
/// Storing the specific code instead of the generic `MIGRATION_FAILED` is what
/// lets the UI, alerting, and retry policy key on it.
pub(crate) fn migration_error_code(err: &ChvError) -> String {
    let text = err.to_string();
    text.split(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
        .find(|token| {
            (token.starts_with("MIGRATION_") && token.len() > "MIGRATION_".len())
                || *token == "INVALID_ARGUMENT"
        })
        .unwrap_or("MIGRATION_FAILED")
        .to_string()
}

/// Deterministic admission refusals (`chv-live-migration-v1` §5.1/§5.2).
///
/// Re-running the same request cannot change the answer, so the dispatcher
/// must not spend its retry budget on it: the operator changes the
/// configuration and sends a new request. Every other pre-send failure stays
/// retryable, because those are transport/timing failures.
const TERMINAL_MIGRATION_REFUSALS: &[&str] = &[
    "MIGRATION_UNSUPPORTED_LOCAL_STORAGE",
    "MIGRATION_UNSUPPORTED_QCOW2",
    "MIGRATION_DISK_BUFFERED_IO",
    "MIGRATION_DISK_SPEC_UNRESOLVED",
    "MIGRATION_UNSUPPORTED_NETWORK",
    "MIGRATION_UNSUPPORTED_NAT",
    "MIGRATION_CPU_INCOMPATIBLE",
    "MIGRATION_ARCHITECTURE_MISMATCH",
    "MIGRATION_BOOT_IDENTITY_INVALID",
    "MIGRATION_BOOT_ARCHITECTURE_UNRESOLVED",
    "MIGRATION_MEMORY_NOT_SHARED",
    "MIGRATION_DEST_PATH_MISMATCH",
    "MIGRATION_DEST_CAPACITY",
    "MIGRATION_IN_PROGRESS",
    "MIGRATION_NETWORK_UNISOLATED",
    "MIGRATION_LEASE_CONFLICT",
    "MIGRATION_PAUSE_FIRST_UNSUPPORTED",
    "MIGRATION_VM_UNHEALTHY",
    "MIGRATION_SEED_LOCAL",
    "MIGRATION_VOLUME_READ_ONLY",
    "MIGRATION_ANTI_AFFINITY",
    "MIGRATION_DEST_CONFLICT",
    "MIGRATION_PRECONDITION_FAILED",
    "MIGRATION_HUGE_PAGE_UNSUPPORTED",
    "MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE",
    "MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED",
    "MIGRATION_HUGE_PAGE_POLICY_MISMATCH",
    chv_common::migration_tls::MIGRATION_TLS_UNSUPPORTED,
    chv_common::migration_tls::MIGRATION_TLS_MATERIAL_MISSING,
    chv_common::migration_tls::MIGRATION_TLS_MATERIAL_INVALID,
    chv_common::migration_tls::MIGRATION_TLS_MATERIAL_EXPIRED,
    chv_common::migration_tls::MIGRATION_TLS_TRUST_MISMATCH,
];

/// Whether `code` is a deterministic migration preflight refusal that must
/// never be retried or auto-resumed by the dispatcher/reaper (contract §5.1
/// plus ADR-056 §5 `MIGRATION_TLS_*` codes).
pub(crate) fn is_terminal_migration_refusal(code: &str) -> bool {
    TERMINAL_MIGRATION_REFUSALS.contains(&code)
}

/// Read the durable row for a `MigrateVm` retry and classify it.
pub(crate) async fn migration_retry_disposition(
    pool: &StorePool,
    migration_id: &str,
) -> Result<MigrationRetryDisposition, ChvError> {
    let mut conn = pool.acquire().await.map_err(|e| ChvError::Internal {
        reason: format!("failed to acquire connection for migration retry: {e}"),
    })?;
    migration_retry_disposition_on(&mut conn, migration_id).await
}

/// Transactional form of [`migration_retry_disposition`] so classification
/// and the following operation terminal write observe the same row version.
pub(crate) async fn migration_retry_disposition_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    migration_id: &str,
) -> Result<MigrationRetryDisposition, ChvError> {
    migration_retry_disposition_on(&mut *tx, migration_id).await
}

async fn migration_retry_disposition_on(
    conn: &mut sqlx::SqliteConnection,
    migration_id: &str,
) -> Result<MigrationRetryDisposition, ChvError> {
    let row: Option<(String, Option<String>, String)> = sqlx::query_as(
        "SELECT phase, send_invoked_at, operation_id FROM migrations WHERE migration_id = ?",
    )
    .bind(migration_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to read migration row for retry: {e}"),
    })?;

    let Some((phase, send_invoked_at, operation_id)) = row else {
        return Ok(MigrationRetryDisposition::RestartPreSend);
    };

    if send_invoked_at.is_some() || matches!(phase.as_str(), "NeedsAttention" | "Completed") {
        return Ok(MigrationRetryDisposition::Terminal);
    }

    if matches!(phase.as_str(), "Failed" | "RolledBack") {
        // The operation row carries the contract code the refusal was recorded
        // under (`migration_error_code`). A deterministic admission refusal is
        // terminal; anything else (dispatch timeout, agent unreachable) is a
        // retryable pre-send failure.
        let error_code: Option<String> =
            sqlx::query_scalar("SELECT error_code FROM operations WHERE operation_id = ?")
                .bind(&operation_id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(|e| ChvError::Internal {
                    reason: format!("failed to read the migration retry cause: {e}"),
                })?;
        if error_code
            .as_deref()
            .is_some_and(|code| TERMINAL_MIGRATION_REFUSALS.contains(&code))
        {
            return Ok(MigrationRetryDisposition::Terminal);
        }
        return Ok(MigrationRetryDisposition::RestartPreSend);
    }

    Ok(MigrationRetryDisposition::InFlight)
}

/// How often a dropped terminal progress report is logged for the same
/// migration. The counter is never rate-limited; only the log line is.
const DROPPED_PROGRESS_WARN_INTERVAL: Duration = Duration::from_secs(60);

/// Last time a dropped-progress warning was emitted per migration. A late
/// `Completed` report bypasses the limiter because it is the highest-signal
/// case: the destination may be claiming success after recovery already
/// declared the migration terminal.
static DROPPED_PROGRESS_WARN_AT: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();

fn should_warn_dropped_progress(migration_id: &str, reported_phase: &str) -> bool {
    if reported_phase == "Completed" {
        return true;
    }

    let now = Instant::now();
    let mut last_warned = DROPPED_PROGRESS_WARN_AT
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Bound the map: entries older than ten intervals can no longer suppress
    // a warning, so dropping them is lossless.
    last_warned.retain(|_, at| now.duration_since(*at) < DROPPED_PROGRESS_WARN_INTERVAL * 10);
    match last_warned.get(migration_id) {
        Some(at) if now.duration_since(*at) < DROPPED_PROGRESS_WARN_INTERVAL => false,
        _ => {
            last_warned.insert(migration_id.to_string(), now);
            true
        }
    }
}

/// Update migration progress in the database (called from telemetry).
///
/// `node_id` is the authenticated sender (the control plane pins it to the
/// mTLS peer certificate before calling this). The update is scoped to a
/// migration the sender actually participates in, so a compromised node
/// cannot overwrite another node's migration row even though it holds a valid
/// cluster certificate. A late report for a migration that already reached a
/// terminal phase is dropped (returns `Ok`): the reaper may have failed the
/// row and resumed the source VM, and a queued `ConvergingDisk` report must
/// never resurrect it.
#[allow(clippy::too_many_arguments)]
pub async fn update_migration_progress(
    pool: &StorePool,
    node_id: &str,
    vm_id: &str,
    operation_id: &str,
    phase: i32,
    bytes_transferred: u64,
    total_bytes: u64,
    convergence_round: u32,
    dirty_blocks_remaining: u64,
) -> Result<(), ChvError> {
    let phase_str = proto_phase_to_str(phase);

    // E09: shared-storage reports are translated onto that mode's durable
    // phase set. The agent's `Completed` is *not* a terminal report there —
    // it means the memory stream finished (`Cutover`); only the control plane
    // may write `Completed`, and only after destination activation. A
    // destination post-send `Failed`/`RolledBack` is `NeedsAttention`: the
    // destination may be the only surviving side, so the row must never
    // become resume-eligible.
    //
    // A *source* post-send failure is not terminal evidence. Cloud Hypervisor
    // exits the source VMM after a successful send, so a source that loses
    // the API channel before it can observe the exit status reports
    // `Failed`/`RolledBack` for a transfer the destination already completed.
    // The destination's own report is the authority: hold the row and let
    // `wait_for_cutover` apply its bounded deadline, so a destination
    // `Completed` still advances the row.
    let shared_row: Option<SharedMigrationRow> = sqlx::query_as(
        r#"SELECT mode, phase, send_invoked_at, source_node_id, destination_node_id,
                  migration_lane
           FROM migrations
           WHERE vm_id = ? AND operation_id = ?
           ORDER BY started_at DESC
           LIMIT 1"#,
    )
    .bind(vm_id)
    .bind(operation_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to classify migration progress report: {e}"),
    })?;

    // P7-5: legacy progress reports may only ever mutate legacy rows. Core
    // rows are driven exclusively by durable Core markers and strict
    // observation; unknown lanes fail closed. Dropping with Ok avoids a poison
    // pill while guaranteeing no legacy `SharedTerminal::AgentCancel` or phase
    // write can touch Core state.
    if let Some((_, stored_phase, _, _, _, migration_lane)) = shared_row.as_ref() {
        if migration_lane != "legacy" {
            metrics::counter!(
                chv_observability::CHV_MIGRATION_PROGRESS_DROPPED_TOTAL,
                "stored_phase" => stored_phase.clone(),
                "reported_phase" => phase_str,
            )
            .increment(1);
            warn!(
                vm_id = %vm_id,
                operation_id = %operation_id,
                migration_lane = %migration_lane,
                stored_phase = %stored_phase,
                reported_phase = %phase_str,
                "dropped legacy progress report for a non-legacy migration lane"
            );
            return Ok(());
        }
    }

    let mut effective_phase = phase_str;
    let mut shared_terminal = SharedTerminal::None;
    if let Some((
        Some(mode),
        stored_phase,
        send_invoked_at,
        source_node_id,
        _destination_node_id,
        _migration_lane,
    )) = shared_row.as_ref()
    {
        if mode == "shared_storage_memory"
            && !chv_controlplane_store::is_terminal_phase(stored_phase)
        {
            let source_post_send_failure = send_invoked_at.is_some()
                && node_id == source_node_id
                && matches!(phase_str, "Failed" | "RolledBack");
            if source_post_send_failure {
                metrics::counter!(
                    chv_observability::CHV_MIGRATION_PROGRESS_DROPPED_TOTAL,
                    "stored_phase" => stored_phase.clone(),
                    "reported_phase" => phase_str,
                )
                .increment(1);
                warn!(
                    vm_id = %vm_id,
                    operation_id = %operation_id,
                    reported_phase = %phase_str,
                    stored_phase = %stored_phase,
                    node_id = %node_id,
                    "source could not verify its send result after the cutover; \
                     waiting for the destination's outcome report"
                );
                return Ok(());
            }
            match shared_progress_decision(phase_str, stored_phase, send_invoked_at.is_some()) {
                SharedProgressDecision::Apply { phase, terminal } => {
                    effective_phase = phase;
                    shared_terminal = terminal;
                }
                SharedProgressDecision::Drop => {
                    metrics::counter!(
                        chv_observability::CHV_MIGRATION_PROGRESS_DROPPED_TOTAL,
                        "stored_phase" => stored_phase.clone(),
                        "reported_phase" => phase_str,
                    )
                    .increment(1);
                    warn!(
                        vm_id = %vm_id,
                        operation_id = %operation_id,
                        reported_phase = %phase_str,
                        stored_phase = %stored_phase,
                        "dropped a shared-storage progress report that would regress the phase"
                    );
                    return Ok(());
                }
            }
        }
    }

    // The agent can report a terminal phase itself. If it reports
    // `Failed`/`RolledBack`, control-plane ownership has ended even though the
    // reporting agent may still be winding its task down; queue the same
    // durable cancel as the CP-owned paths so the other endpoint (and a
    // retry/restart of this one) is not left running. `Completed` clears any
    // stale marker because both detached tasks have finished.
    let completed_at_clause = match shared_terminal {
        SharedTerminal::NeedsAttention => {
            // Post-send ambiguity: the destination receiver may be live. Never
            // queue an agent cancel (it could abort the only surviving side),
            // and never clear the marker a pre-send path may have set.
            //
            // A `NeedsAttention` row is terminal and only an operator can
            // resolve it, so it must explain itself: run 8 reached this state
            // with an empty `error_message`, leaving the operator with no
            // hint about which side reported what. The reason is recorded
            // first and never overwrites a more specific one.
            let role = if shared_row
                .as_ref()
                .is_some_and(|(_, _, _, source, _, _)| source == node_id)
            {
                "source"
            } else {
                "destination"
            };
            let reason = format!(
                "MIGRATION_OUTCOME_UNVERIFIED: the {role} reported {phase_str} after the \
                 migration send was invoked; the VM state is ambiguous and both nodes must be \
                 inspected before any further action (source resume is forbidden)"
            );
            sqlx::query(
                "UPDATE migrations SET error_message = COALESCE(error_message, ?) \
                 WHERE vm_id = ? AND operation_id = ? \
                   AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')",
            )
            .bind(reason)
            .bind(vm_id)
            .bind(operation_id)
            .execute(pool)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to record the needs-attention reason: {e}"),
            })?;
            ", completed_at = COALESCE(completed_at, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"
        }
        SharedTerminal::AgentCancel => {
            ", completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), \
             agent_cancel_pending = 1"
        }
        SharedTerminal::None => match effective_phase {
            "Completed" => {
                ", completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), \
                 agent_cancel_pending = 0"
            }
            "Failed" | "RolledBack" => {
                ", completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), \
                 agent_cancel_pending = 1"
            }
            _ => "",
        },
    };

    let sql = format!(
        r#"UPDATE migrations
           SET phase = ?,
               bytes_transferred = ?,
               total_bytes = ?,
               convergence_round = ?,
               dirty_blocks_remaining = ?,
               updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
               {}
           WHERE vm_id = ? AND operation_id = ?
             AND migration_lane = 'legacy'
             AND (source_node_id = ? OR destination_node_id = ?)
             AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')"#,
        completed_at_clause
    );

    let result = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(effective_phase)
        .bind(bytes_transferred as i64)
        .bind(total_bytes as i64)
        .bind(convergence_round as i32)
        .bind(dirty_blocks_remaining as i64)
        .bind(vm_id)
        .bind(operation_id)
        .bind(node_id)
        .bind(node_id)
        .execute(pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to update migration progress: {e}"),
        })?;

    if result.rows_affected() > 0 {
        return Ok(());
    }

    // The guarded update matched nothing. Classify the no-op so the caller
    // can distinguish "late terminal report, safely dropped" (Ok) from
    // "this node does not own this migration" (denied) and "no such row".
    let row: Option<(String, String, String, String)> = sqlx::query_as(
        r#"SELECT migration_id, source_node_id, destination_node_id, phase
           FROM migrations
           WHERE vm_id = ? AND operation_id = ?
           ORDER BY started_at DESC
           LIMIT 1"#,
    )
    .bind(vm_id)
    .bind(operation_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to classify migration progress update: {e}"),
    })?;

    let Some((migration_id, source_node_id, destination_node_id, current_phase)) = row else {
        // Progress can race the control plane's own record creation; treat a
        // missing row as an idempotent no-op rather than a poison-pill error
        // that the agent would retry forever.
        return Ok(());
    };

    if source_node_id != node_id && destination_node_id != node_id {
        return Err(ChvError::AccessDenied {
            resource: format!("migration {operation_id}"),
            reason: format!("node {node_id} is neither the source nor destination"),
        });
    }

    if matches!(
        current_phase.as_str(),
        "Completed" | "Failed" | "RolledBack" | "NeedsAttention"
    ) {
        // Terminal: the report arrived too late (reaper or restart recovery
        // won). Dropping it is correct; returning an error would make the agent
        // retry forever. Keep it observable, though: a still-running agent task
        // is exactly the case restart recovery cannot prove is gone, and a late
        // `Completed` after recovery is the highest-signal variant.
        metrics::counter!(
            chv_observability::CHV_MIGRATION_PROGRESS_DROPPED_TOTAL,
            "stored_phase" => current_phase.clone(),
            "reported_phase" => phase_str,
        )
        .increment(1);
        if should_warn_dropped_progress(&migration_id, phase_str) {
            warn!(
                migration_id = %migration_id,
                operation_id = %operation_id,
                vm_id = %vm_id,
                node_id = %node_id,
                reported_phase = %phase_str,
                stored_phase = %current_phase,
                "dropped migration progress report for a terminal migration; \
                 an agent-side task may still be running"
            );
        }
        // A `Completed` report after the control plane terminalized the row as
        // `Failed`/`RolledBack` means the detached agent finished the transfer:
        // the VM may now live on the destination even though the row says the
        // migration failed. The reaper must not auto-resume the source under
        // that ambiguity; leave it blocked for operator review.
        if phase_str == "Completed"
            && matches!(
                current_phase.as_str(),
                "Failed" | "RolledBack" | "NeedsAttention"
            )
        {
            // If this write fails, return the error: the agent's at-least-once
            // queue retries the idempotent report, and acked-but-not-blocked
            // would let the reaper auto-resume the source under a destination
            // that may already own the VM.
            sqlx::query(
                "UPDATE migrations SET reaper_resume_state = 'blocked' \
                 WHERE migration_id = ? AND phase IN ('Failed', 'RolledBack', 'NeedsAttention')",
            )
            .bind(&migration_id)
            .execute(pool)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!(
                    "failed to block source resume after a late agent-reported Completed for {migration_id}: {e}"
                ),
            })?;
            warn!(
                migration_id = %migration_id,
                operation_id = %operation_id,
                stored_phase = %current_phase,
                "agent reported Completed after the control plane terminalized the row; \
                 blocking automatic source resume for operator review"
            );
        }
        return Ok(());
    }

    // The row exists, the sender participates, and the phase is still
    // non-terminal — the update should have matched. Treat this as an
    // internal inconsistency rather than silently acknowledging it.
    Err(ChvError::Internal {
        reason: format!(
            "migration progress update matched no rows for operation {operation_id} in phase {current_phase}"
        ),
    })
}

/// Fetch the current generation for a VM from the desired state store.
pub(crate) async fn get_vm_generation(pool: &StorePool, vm_id: &str) -> Result<String, ChvError> {
    let gen: Option<(Option<i64>,)> =
        sqlx::query_as("SELECT desired_generation FROM vm_desired_state WHERE vm_id = ?")
            .bind(vm_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to fetch generation for VM {vm_id}: {e}"),
            })?;

    match gen {
        Some((Some(g),)) => Ok(g.to_string()),
        _ => Ok("1".to_string()),
    }
}

/// Get VM disk and memory sizes in GB for timeout calculation.
pub(crate) async fn get_vm_sizes(pool: &StorePool, vm_id: &str) -> Result<(u64, u64), ChvError> {
    let row: Option<(Option<i64>, Option<i64>)> = sqlx::query_as(
        r#"SELECT
            (SELECT COALESCE(SUM(v.capacity_bytes), 0)
             FROM volume_desired_state vds
             JOIN volumes v ON v.volume_id = vds.volume_id
             WHERE vds.attached_vm_id = ?) as disk_bytes,
            vms_ds.memory_bytes
           FROM vm_desired_state vms_ds
           WHERE vms_ds.vm_id = ?"#,
    )
    .bind(vm_id)
    .bind(vm_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to query VM sizes for migration timeout: {e}"),
    })?;

    let (disk_bytes, memory_bytes) = row.unwrap_or((Some(0), Some(0)));
    let disk_gb = (disk_bytes.unwrap_or(0) as u64) / (1024 * 1024 * 1024);
    let memory_gb = (memory_bytes.unwrap_or(0) as u64) / (1024 * 1024 * 1024);

    Ok((disk_gb.max(1), memory_gb.max(1)))
}

fn migration_bridge_name(net_id: &str) -> String {
    // One definition for the agent runtime, legacy reconcile, nwd teardown,
    // migration, and dnsmasq: truncate+hash ids that exceed IFNAMSIZ.
    chv_common::bridge_name_for_network(net_id)
}

/// What the control plane should do after the agent-side memory migration
/// stops reporting progress.
#[derive(Debug, PartialEq, Eq)]
enum PostMemoryMigration {
    /// The source agent reported `Completed`: Cloud Hypervisor has already
    /// moved the VM, so finalize placement (after resuming the destination in
    /// pause-first mode) instead of running the legacy pause/resume handshake.
    AgentReportedCompleted,
    /// The row is still `Paused` (or another non-terminal phase): run the
    /// legacy pause/cancel/rollback handshake.
    NeedsLegacyHandshake,
}

/// Decide the post-memory-migration path from the row's current phase.
///
/// Kept separate from `execute_migration` so the decision that skips the
/// legacy rollback (and, in the supported pause-first mode, *must* resume the
/// destination) has a direct regression test.
async fn post_memory_migration_action(
    pool: &StorePool,
    migration_id: &str,
) -> Result<PostMemoryMigration, ChvError> {
    let reported_phase: Option<String> =
        sqlx::query_scalar("SELECT phase FROM migrations WHERE migration_id = ?")
            .bind(migration_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!(
                    "failed to re-read migration {migration_id} after memory migration: {e}"
                ),
            })?;
    Ok(if reported_phase.as_deref() == Some("Completed") {
        PostMemoryMigration::AgentReportedCompleted
    } else {
        PostMemoryMigration::NeedsLegacyHandshake
    })
}

/// Seam over the destination resume so the finalize ordering (resume before
/// placement move, failure recorded without blocking placement) is testable.
#[async_trait::async_trait]
trait DestinationResumer: Send + Sync {
    /// Returns `None` on success, or a human-readable failure reason.
    async fn resume(&self, pool: &StorePool, state: &MigrationState) -> Option<String>;
}

struct NodeClientDestinationResumer<'a> {
    node_client_pool: &'a NodeClientPool,
    agent_transport: &'a AgentTransportConfig,
    paused_timeout_secs: u64,
}

#[async_trait::async_trait]
impl DestinationResumer for NodeClientDestinationResumer<'_> {
    async fn resume(&self, pool: &StorePool, state: &MigrationState) -> Option<String> {
        resume_destination_after_migration(
            pool,
            state,
            self.node_client_pool,
            self.agent_transport,
            self.paused_timeout_secs,
        )
        .await
    }
}

/// Finish a migration whose source agent already reported `Completed`.
///
/// The report is sent only after `send-migration` succeeds, so the
/// authoritative VM state is on the destination. In the supported pause-first
/// mode Cloud Hypervisor can leave the destination VM paused, so resume it
/// first (bounded retries) and only then move placement. A resume failure is
/// recorded on the row and as a metric, but placement still moves: the VM
/// state is on the destination, and resuming the stale source would risk
/// split-brain. The operator can resume the paused VM on the destination.
async fn finalize_agent_reported_completion(
    pool: &StorePool,
    state: &mut MigrationState,
    resumer: &dyn DestinationResumer,
) -> Result<(), ChvError> {
    if let Some(reason) = resumer.resume(pool, state).await {
        error!(
            migration_id = %state.migration_id,
            vm_id = %state.vm_id,
            dest_node_id = %state.dest_node_id,
            reason = %reason,
            "destination VM resume failed after the source agent reported Completed; \
             placement will still move to the destination, but the VM may be paused there"
        );
        metrics::counter!("chv_migration_destination_resume_failures_total").increment(1);
        // `Completed` is already terminal; store the failure for the operator
        // without changing the phase or resurrecting the row.
        sqlx::query(
            "UPDATE migrations SET error_message = ? \
             WHERE migration_id = ? AND phase = 'Completed' AND error_message IS NULL",
        )
        .bind(&reason)
        .bind(&state.migration_id)
        .execute(pool)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!(
                "failed to record destination-resume failure for migration {}: {e}",
                state.migration_id
            ),
        })?;
    }

    complete_migration_atomically(pool, state).await
}

/// Best-effort resume of the destination VM after an agent-reported
/// `Completed`. Returns `None` on success and a human-readable reason on
/// failure. Never fails the migration on its own; the caller records it.
async fn resume_destination_after_migration(
    pool: &StorePool,
    state: &MigrationState,
    node_client_pool: &NodeClientPool,
    agent_transport: &AgentTransportConfig,
    paused_timeout_secs: u64,
) -> Option<String> {
    const ATTEMPTS: u64 = 3;

    let node_repo = NodeRepository::new(pool.clone());
    let resolved =
        match resolve_node_endpoint(&node_repo, agent_transport, &state.dest_node_id).await {
            Ok(resolved) => resolved,
            Err(e) => return Some(format!("cannot resolve destination agent endpoint: {e}")),
        };
    let mut client = match node_client_pool
        .get_or_connect(&state.dest_node_id, &resolved)
        .await
    {
        Ok(client) => client,
        Err(e) => return Some(format!("cannot connect to destination agent: {e}")),
    };
    let generation = match get_vm_generation(pool, &state.vm_id).await {
        Ok(generation) => generation,
        Err(e) => return Some(format!("cannot read VM generation: {e}")),
    };

    let op_id = format!("agent-completed-resume-{}", state.migration_id);
    let mut last_error = String::new();
    for attempt in 1..=ATTEMPTS {
        let result = tokio::time::timeout(
            Duration::from_secs(paused_timeout_secs),
            client.resume_vm(
                &state.dest_node_id,
                &state.vm_id,
                &generation,
                &op_id,
                Some("control-plane"),
            ),
        )
        .await;
        match result {
            Ok(Ok(_)) => return None,
            Ok(Err(e)) => last_error = format!("resume_vm failed: {e}"),
            Err(_) => {
                last_error = format!("resume_vm timed out after {paused_timeout_secs}s");
            }
        }
        if attempt < ATTEMPTS {
            tokio::time::sleep(Duration::from_secs(attempt)).await;
        }
    }
    Some(last_error)
}

/// Atomically mark migration as Completed AND update VM placement.
/// Both operations run in a single SQLite transaction to prevent split-brain
/// if a crash occurs between them.
pub(crate) async fn complete_migration_atomically(
    pool: &StorePool,
    state: &mut MigrationState,
) -> Result<(), ChvError> {
    let mut tx = pool.begin().await.map_err(|e| ChvError::Internal {
        reason: format!("failed to begin transaction for migration completion: {e}"),
    })?;

    let expected_placement_generation = i64::try_from(state.expected_placement_generation)
        .map_err(|e| ChvError::Internal {
            reason: format!("invalid expected placement generation: {e}"),
        })?;

    // Only the current non-terminal owner may complete the migration. A
    // reaper/operator/recovery terminal transition (or a queued agent cancel)
    // means another actor ended control-plane ownership; resurrecting the row
    // would hide that outcome and strand the cancellation. An already
    // `Completed` row is idempotent success: the source agent reports
    // `Completed` *before* the control plane resumes placement, so this path
    // must still move `vm_desired_state` to the destination.
    //
    // P7-5: Core rows additionally require their persisted immutable fences,
    // exact placement generation, and every durable Core proof marker
    // (receiver-ready, send-invoked, cutover, activation observed, destination
    // promoted) with no pending/cancelled state. Unknown lanes fail closed;
    // the legacy predicate is unchanged.
    let updated = sqlx::query(
        r#"UPDATE migrations
           SET phase = 'Completed',
               updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
               completed_at = COALESCE(completed_at, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
           WHERE migration_id = ?
             AND phase NOT IN ('Failed', 'RolledBack', 'NeedsAttention')
             AND agent_cancel_pending = 0
             AND (
                   migration_lane = 'legacy'
                OR (
                       migration_lane = 'core'
                   AND mode = 'shared_storage_memory'
                   AND phase IN ('Activating', 'Completed')
                   AND vm_id = ?
                   AND destination_node_id = ?
                   AND send_invoked_at IS NOT NULL
                   AND destination_receiver_ready_at IS NOT NULL
                   AND cutover_at IS NOT NULL
                   AND destination_activation_observed_at IS NOT NULL
                   AND destination_promoted_at IS NOT NULL
                   AND source_expected_vm_version > 0
                   AND destination_expected_vm_version > 0
                   AND core_placement_generation = ?
                   AND core_handoff_epoch > 0
                   AND source_core_operation_id IS NOT NULL
                   AND destination_core_operation_id IS NOT NULL
                   AND cancel_source_core_operation_id IS NOT NULL
                   AND cancel_destination_core_operation_id IS NOT NULL
                   AND preflight_report_json IS NOT NULL
                   AND core_cancel_state = 'none'
                   AND cancel_requested_at IS NULL
                )
             )"#,
    )
    .bind(&state.migration_id)
    .bind(&state.vm_id)
    .bind(&state.dest_node_id)
    .bind(expected_placement_generation)
    .execute(&mut *tx)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to mark migration completed: {e}"),
    })?;
    if updated.rows_affected() != 1 {
        let lane: Option<String> =
            sqlx::query_scalar("SELECT migration_lane FROM migrations WHERE migration_id = ?")
                .bind(&state.migration_id)
                .fetch_optional(&mut *tx)
                .await
                .unwrap_or(None);
        if lane.as_deref() == Some("core") {
            return Err(ChvError::Precondition {
                code: "MIGRATION_CORE_FENCE_MISMATCH".to_string(),
                reason: format!(
                    "Core migration {} cannot Complete: persisted lane/markers/fences, \
                     placement generation, or cancellation state do not satisfy Core \
                     completion guards",
                    state.migration_id
                ),
            });
        }
        if lane.is_some() && lane.as_deref() != Some("legacy") {
            return Err(ChvError::Precondition {
                code: "MIGRATION_LANE_UNKNOWN".to_string(),
                reason: format!(
                    "migration {} has unknown persisted lane {:?}; refusing completion",
                    state.migration_id, lane
                ),
            });
        }
        return Err(ChvError::Internal {
            reason: format!(
                "migration {} is no longer owned by this task (terminal or cancel pending); refusing to mark it Completed",
                state.migration_id
            ),
        });
    }

    sqlx::query("UPDATE vm_desired_state SET target_node_id = ? WHERE vm_id = ?")
        .bind(&state.dest_node_id)
        .bind(&state.vm_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to update VM placement: {e}"),
        })?;

    // cluster-1.0 E05: the durable placement record moves with the same
    // transaction, so `vms.node_id` and its generation never lag the
    // desired-state target. The generation bump is the fencing signal a
    // concurrent placement caller compares against.
    let placement_generation = match PlacementRepository::commit_placement_on(
        &mut tx,
        &state.vm_id,
        &state.dest_node_id,
        state.expected_placement_generation,
    )
    .await
    {
        Ok(generation) => generation,
        Err(PlacementError::Refused(PlacementRefusal::StaleGeneration { expected, current })) => {
            // The transaction rolls back, including the desired-target update.
            return Err(ChvError::StaleGeneration {
                resource: "vm".into(),
                id: state.vm_id.clone(),
                expected: expected.to_string(),
                got: current.to_string(),
            });
        }
        Err(PlacementError::Refused(refusal)) => {
            return Err(ChvError::Conflict {
                resource: "vm".into(),
                id: format!("{} ({refusal})", state.vm_id),
            });
        }
        Err(PlacementError::Store(error)) => {
            return Err(ChvError::Internal {
                reason: format!("failed to update durable VM placement: {error}"),
            });
        }
    };

    // #1246: move the CP observed-state projection to the destination in the
    // same transaction as placement. Core lanes use one global generation
    // domain end to end: the migration operation's durable
    // `operations.desired_generation` is the generation dispatched to the
    // agents, the identity observed in the Core journal, the converged
    // observed row, and the lifecycle-conflict fence. The placement
    // generation (`expected -> expected + 1`) remains strictly a placement
    // fence and is never mixed into the lifecycle domain.
    //
    // Legacy lanes keep their historical documented safe path: they have no
    // Core journal identity binding, so the converged row uses the newly
    // minted placement generation and the lifecycle fence also includes the
    // expected placement generation. Superseded/non-Running desired intent
    // or a newer lifecycle operation makes the guarded convergence a no-op,
    // never an error.
    let lane: Option<String> =
        sqlx::query_scalar("SELECT migration_lane FROM migrations WHERE migration_id = ?")
            .bind(&state.migration_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!(
                    "failed to read migration lane for {}: {e}",
                    state.migration_id
                ),
            })?
            .flatten();
    let operation_generation: Option<i64> =
        sqlx::query_scalar("SELECT desired_generation FROM operations WHERE operation_id = ?")
            .bind(&state.operation_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!(
                    "failed to read migration operation generation for {}: {e}",
                    state.operation_id
                ),
            })?
            .flatten();
    let operation_generation = operation_generation
        .and_then(|generation| u64::try_from(generation).ok())
        .filter(|generation| *generation > 0);
    let (observed_generation, lifecycle_generation) = match lane.as_deref() {
        Some("core") => {
            let migration_generation =
                operation_generation.ok_or_else(|| ChvError::Precondition {
                    code: "MIGRATION_CORE_FENCE_MISMATCH".to_string(),
                    reason: format!(
                    "Core migration {} operation {} has no positive durable desired_generation; \
                     refusing completion convergence without a global lifecycle generation",
                    state.migration_id, state.operation_id
                ),
                })?;
            (
                Generation::new(migration_generation),
                Generation::new(migration_generation),
            )
        }
        _ => (
            Generation::new(placement_generation),
            Generation::new(
                operation_generation
                    .unwrap_or(state.expected_placement_generation)
                    .max(state.expected_placement_generation),
            ),
        ),
    };
    ObservedStateRepository::converge_migrated_vm_observed_state_on(
        &mut tx,
        &state.vm_id,
        &state.dest_node_id,
        observed_generation,
        lifecycle_generation,
    )
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!(
            "failed to converge observed state for migrated VM {}: {e}",
            state.vm_id
        ),
    })?;

    tx.commit().await.map_err(|e| ChvError::Internal {
        reason: format!("failed to commit migration completion transaction: {e}"),
    })?;

    state.phase = MigrationPhase::Completed;
    Ok(())
}

/// E09: the stored shape a shared-mode progress report is classified against:
/// `(mode, phase, send_invoked_at, source_node_id, destination_node_id)`.
type SharedMigrationRow = (
    Option<String>,
    String,
    Option<String>,
    String,
    String,
    String,
);

/// E09: the durable phase outcome of one shared-mode progress report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SharedTerminal {
    /// Leave the terminal columns untouched.
    None,
    /// Post-send failure: terminal, but never queue an agent cancel.
    NeedsAttention,
    /// Pre-send failure: queue the idempotent cancel for both agents.
    AgentCancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SharedProgressDecision {
    Apply {
        phase: &'static str,
        terminal: SharedTerminal,
    },
    Drop,
}

/// Ordering of the shared-storage phases (`Pending` lowest). Terminal phases
/// are absent: they are handled by the caller's terminal guard.
fn shared_phase_rank(phase: &str) -> Option<u8> {
    Some(match phase {
        "Pending" => 0,
        "PreflightPassed" => 1,
        "Prepared" => 2,
        "Transferring" => 3,
        "Cutover" => 4,
        "Activating" => 5,
        "Completed" => 6,
        _ => return None,
    })
}

/// Translate one agent report onto the shared phase machine.
///
/// `post_send` is the durable `send_invoked_at` marker: after it, a failure is
/// ambiguous (the source may already be stopped) and resolves to
/// `NeedsAttention`, never to a resume-eligible terminal phase.
fn shared_progress_decision(
    reported: &str,
    stored: &str,
    post_send: bool,
) -> SharedProgressDecision {
    let stored_rank = shared_phase_rank(stored);
    match reported {
        "Failed" | "RolledBack" => {
            if post_send {
                SharedProgressDecision::Apply {
                    phase: "NeedsAttention",
                    terminal: SharedTerminal::NeedsAttention,
                }
            } else {
                SharedProgressDecision::Apply {
                    phase: if reported == "Failed" {
                        "Failed"
                    } else {
                        "RolledBack"
                    },
                    terminal: SharedTerminal::AgentCancel,
                }
            }
        }
        // The source/destination task finished the memory stream. That is the
        // cutover point, not control-plane completion.
        "Completed" => {
            if stored_rank.is_some_and(|rank| rank < 4) {
                SharedProgressDecision::Apply {
                    phase: "Cutover",
                    terminal: SharedTerminal::None,
                }
            } else {
                SharedProgressDecision::Drop
            }
        }
        // The legacy progress vocabulary carries the memory transfer as
        // `MemoryMigration`; `Paused` is the stop-and-copy window.
        "MemoryMigration" | "Paused" => {
            if stored_rank.is_some_and(|rank| rank <= 3) {
                SharedProgressDecision::Apply {
                    phase: "Transferring",
                    terminal: SharedTerminal::None,
                }
            } else {
                SharedProgressDecision::Drop
            }
        }
        other => match (shared_phase_rank(other), stored_rank) {
            (Some(reported_rank), Some(stored_rank)) if reported_rank >= stored_rank => {
                SharedProgressDecision::Apply {
                    phase: match other {
                        "Pending" => "Pending",
                        "PreflightPassed" => "PreflightPassed",
                        "Prepared" => "Prepared",
                        "Transferring" => "Transferring",
                        _ => unreachable!("ranked shared phase"),
                    },
                    terminal: SharedTerminal::None,
                }
            }
            _ => SharedProgressDecision::Drop,
        },
    }
}

/// Convert proto MigrationPhase enum int to string.
fn proto_phase_to_str(phase: i32) -> &'static str {
    match phase {
        x if x == proto::MigrationPhase::Pending as i32 => "Pending",
        x if x == proto::MigrationPhase::PrecopyDisk as i32 => "PreCopyDisk",
        x if x == proto::MigrationPhase::ConvergingDisk as i32 => "ConvergingDisk",
        x if x == proto::MigrationPhase::MemoryMigration as i32 => "MemoryMigration",
        x if x == proto::MigrationPhase::Paused as i32 => "Paused",
        x if x == proto::MigrationPhase::Completed as i32 => "Completed",
        x if x == proto::MigrationPhase::Failed as i32 => "Failed",
        x if x == proto::MigrationPhase::RolledBack as i32 => "RolledBack",
        x if x == proto::MigrationPhase::PreflightPassed as i32 => "PreflightPassed",
        x if x == proto::MigrationPhase::Prepared as i32 => "Prepared",
        x if x == proto::MigrationPhase::Transferring as i32 => "Transferring",
        x if x == proto::MigrationPhase::Cutover as i32 => "Cutover",
        x if x == proto::MigrationPhase::Activating as i32 => "Activating",
        x if x == proto::MigrationPhase::NeedsAttention as i32 => "NeedsAttention",
        _ => "Unknown",
    }
}

/// VM NIC info needed for the post-migration gratuitous ARP.
struct VmNicInfo {
    network_id: String,
    ip_address: String,
}

/// Fetch all NICs for a VM that are on overlay networks (vni > 0).
async fn get_vm_overlay_nics(pool: &StorePool, vm_id: &str) -> Result<Vec<VmNicInfo>, ChvError> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        r#"SELECT vn.network_id, vn.ip_address
           FROM vm_nic_desired_state vn
           JOIN networks n ON n.network_id = vn.network_id
           WHERE vn.vm_id = ? AND COALESCE(n.vni, 0) > 0
             AND vn.mac_address IS NOT NULL"#,
    )
    .bind(vm_id)
    .fetch_all(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to query VM NIC overlay info: {e}"),
    })?;

    Ok(rows
        .into_iter()
        .map(|(network_id, ip_address)| VmNicInfo {
            network_id,
            ip_address,
        })
        .collect())
}

/// Best-effort post-migration overlay notification.
///
/// Sends gratuitous ARP from the destination node for every overlay-backed
/// NIC so peers' ARP caches and the fabric's kernel MAC learning re-point
/// to the VM's new location. Per ADR-021 the control plane no longer
/// re-points per-VM unicast FDB entries (the legacy datapath was retired);
/// fabric plan re-dispatch on placement change is owned by the
/// orchestrator's UpdateOverlay arm. Failures are logged as warnings but
/// do not fail the migration.
pub(crate) async fn notify_overlay_after_migration(
    pool: &StorePool,
    node_client_pool: &NodeClientPool,
    agent_transport: &AgentTransportConfig,
    state: &MigrationState,
) {
    let nics = match get_vm_overlay_nics(pool, &state.vm_id).await {
        Ok(nics) => nics,
        Err(e) => {
            warn!(
                migration_id = %state.migration_id,
                vm_id = %state.vm_id,
                error = %e,
                "failed to query VM NICs for post-migration overlay update"
            );
            return;
        }
    };

    if nics.is_empty() {
        return;
    }

    // Resolve the destination endpoint once for this migration; a missing
    // node or advertisement is not per-NIC, so there is no point retrying the
    // lookup for every NIC.
    let node_repo = NodeRepository::new(pool.clone());
    let dest_endpoint =
        match resolve_node_endpoint(&node_repo, agent_transport, &state.dest_node_id).await {
            Ok(endpoint) => endpoint,
            Err(e) => {
                warn!(
                    migration_id = %state.migration_id,
                    vm_id = %state.vm_id,
                    error = %e,
                    "failed to resolve destination agent endpoint (best-effort)"
                );
                return;
            }
        };

    // Bridge name follows chv_common::bridge_name_for_network: "chvbr0" for
    // the default network, "br-<id>" while it fits IFNAMSIZ, otherwise
    // "br-<first 8><fnv16>". The agent resolves the actual interface; we
    // pass the same derivation for the ARP request.
    for nic in &nics {
        let bridge_name = migration_bridge_name(&nic.network_id);

        // Send gratuitous ARP from the destination node: the GARP is
        // flooded across the fabric, and every peer's kernel MAC learning
        // re-points the VM's MAC to its new VTEP.
        match node_client_pool
            .get_or_connect(&state.dest_node_id, &dest_endpoint)
            .await
        {
            Ok(mut client) => {
                if let Err(e) = client
                    .send_gratuitous_arp(
                        &state.dest_node_id,
                        &nic.network_id,
                        &nic.ip_address,
                        &bridge_name,
                        &state.operation_id,
                        Some("control-plane"),
                    )
                    .await
                {
                    warn!(
                        migration_id = %state.migration_id,
                        vm_id = %state.vm_id,
                        network_id = %nic.network_id,
                        vm_ip = %nic.ip_address,
                        error = %e,
                        "post-migration gratuitous ARP failed (best-effort)"
                    );
                }
            }
            Err(e) => {
                warn!(
                    migration_id = %state.migration_id,
                    vm_id = %state.vm_id,
                    dest_node_id = %state.dest_node_id,
                    error = %e,
                    "failed to connect to dest node for gratuitous ARP (best-effort)"
                );
            }
        }
    }

    info!(
        migration_id = %state.migration_id,
        vm_id = %state.vm_id,
        nic_count = nics.len(),
        "post-migration overlay update completed"
    );
}

#[cfg(test)]
mod tests {
    use chv_controlplane_types::domain::{NodeId, ResourceId};

    #[test]
    fn terminal_migration_refusals_cover_every_contract_5_1_and_adr_056_tls_code() {
        // chv-live-migration-v1 §5.1 / §6.4: every deterministic preflight
        // refusal code is terminal and must not spend the retry budget.
        for code in [
            "MIGRATION_UNSUPPORTED_LOCAL_STORAGE",
            "MIGRATION_UNSUPPORTED_QCOW2",
            "MIGRATION_VOLUME_READ_ONLY",
            "MIGRATION_DISK_BUFFERED_IO",
            "MIGRATION_DISK_SPEC_UNRESOLVED",
            "MIGRATION_UNSUPPORTED_NETWORK",
            "MIGRATION_UNSUPPORTED_NAT",
            "MIGRATION_CPU_INCOMPATIBLE",
            "MIGRATION_ARCHITECTURE_MISMATCH",
            "MIGRATION_BOOT_IDENTITY_INVALID",
            "MIGRATION_BOOT_ARCHITECTURE_UNRESOLVED",
            "MIGRATION_MEMORY_NOT_SHARED",
            "MIGRATION_DEST_PATH_MISMATCH",
            "MIGRATION_DEST_CAPACITY",
            "MIGRATION_IN_PROGRESS",
            "MIGRATION_NETWORK_UNISOLATED",
            "MIGRATION_LEASE_CONFLICT",
            "MIGRATION_PAUSE_FIRST_UNSUPPORTED",
            "MIGRATION_VM_UNHEALTHY",
            "MIGRATION_SEED_LOCAL",
            "MIGRATION_ANTI_AFFINITY",
            "MIGRATION_DEST_CONFLICT",
            "MIGRATION_HUGE_PAGE_UNSUPPORTED",
            "MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE",
            "MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED",
            "MIGRATION_HUGE_PAGE_POLICY_MISMATCH",
        ] {
            assert!(
                TERMINAL_MIGRATION_REFUSALS.contains(&code),
                "§5.1 code {code} must be classified terminal"
            );
        }
    }

    #[test]
    fn terminal_migration_refusals_cover_all_adr_056_tls_codes_and_handshake_stays_runtime() {
        for code in chv_common::migration_tls::MIGRATION_TLS_REFUSAL_CODES {
            assert!(
                TERMINAL_MIGRATION_REFUSALS.contains(code),
                "ADR-056 refusal {code} must be classified terminal"
            );
            assert!(is_terminal_migration_refusal(code));
        }
        assert!(
            !is_terminal_migration_refusal(
                chv_common::migration_tls::MIGRATION_TLS_HANDSHAKE_FAILED
            ),
            "the runtime post-send handshake failure is not a preflight refusal"
        );
    }

    use super::*;

    #[test]
    fn test_migration_phase_roundtrip() {
        let phases = [
            MigrationPhase::Pending,
            MigrationPhase::PreCopyDisk,
            MigrationPhase::ConvergingDisk,
            MigrationPhase::MemoryMigration,
            MigrationPhase::Paused,
            MigrationPhase::Completed,
            MigrationPhase::Failed,
            MigrationPhase::RolledBack,
        ];

        for phase in &phases {
            let s = phase.as_str();
            let recovered = MigrationPhase::parse(s).expect("should parse");
            assert_eq!(*phase, recovered);
        }
    }

    #[test]
    fn test_migration_phase_transitions() {
        // Valid transitions: Pending -> PreCopyDisk -> ConvergingDisk -> MemoryMigration -> Paused -> Completed
        let transitions = [
            (MigrationPhase::Pending, MigrationPhase::PreCopyDisk),
            (MigrationPhase::PreCopyDisk, MigrationPhase::ConvergingDisk),
            (
                MigrationPhase::ConvergingDisk,
                MigrationPhase::MemoryMigration,
            ),
            (MigrationPhase::MemoryMigration, MigrationPhase::Paused),
            (MigrationPhase::Paused, MigrationPhase::Completed),
        ];

        for (from, to) in &transitions {
            assert_ne!(from, to, "transition should change phase");
        }
    }

    #[test]
    fn test_rollback_phases() {
        // PreCopyDisk and ConvergingDisk can rollback to RolledBack
        let rollbackable = [MigrationPhase::PreCopyDisk, MigrationPhase::ConvergingDisk];
        for phase in &rollbackable {
            assert!(
                matches!(
                    phase,
                    MigrationPhase::PreCopyDisk | MigrationPhase::ConvergingDisk
                ),
                "phase {:?} should be rollbackable",
                phase
            );
        }

        // MemoryMigration cannot cleanly rollback - goes to Failed
        assert_eq!(MigrationPhase::MemoryMigration.as_str(), "MemoryMigration");

        // Paused can rollback by resuming on source
        assert_eq!(MigrationPhase::Paused.as_str(), "Paused");
    }

    #[test]
    fn test_phase_timeout_calculation() {
        // 100GB disk, 16GB memory, default multiplier
        let timeouts = PhaseTimeouts::calculate(100, 16, 1.0);

        assert_eq!(timeouts.precopy_disk_secs, 6000); // 100 * 60
        assert_eq!(timeouts.converging_disk_per_round_secs, 300);
        assert_eq!(timeouts.converging_disk_total_secs, 3000);
        assert_eq!(timeouts.memory_migration_secs, 600); // 16 * 30 + 120
        assert_eq!(timeouts.paused_secs, 60);
        assert_eq!(timeouts.total_secs, 6000 + 3000 + 600 + 60 + 300); // 9960
    }

    #[test]
    fn test_phase_timeout_minimum_sizes() {
        // 0GB disk, 0GB memory - should use minimum of 1GB
        let timeouts = PhaseTimeouts::calculate(0, 0, 1.0);

        assert_eq!(timeouts.precopy_disk_secs, 60); // max(0,1) * 60
        assert_eq!(timeouts.memory_migration_secs, 150); // max(0,1) * 30 + 120
    }

    #[test]
    fn test_migration_config_defaults() {
        let config = MigrationConfig::default();
        assert_eq!(config.dirty_threshold_blocks, 1024);
        assert_eq!(config.max_convergence_rounds, 10);
        assert_eq!(config.block_size_bytes, 4_194_304);
        assert_eq!(config.total_timeout_seconds, 0);
        assert_eq!(config.timeout_multiplier, 1.0);
    }

    #[test]
    fn test_migration_config_from_correlation_id() {
        let corr =
            "source=node-001:dest=node-002:threshold=512:rounds=5:block_size=2097152:timeout=3600";
        let (source, dest, config) =
            MigrationConfig::from_correlation_id(corr).expect("valid legacy correlation");

        assert_eq!(source, "node-001");
        assert_eq!(dest, "node-002");
        assert_eq!(config.dirty_threshold_blocks, 512);
        assert_eq!(config.max_convergence_rounds, 5);
        assert_eq!(config.block_size_bytes, 2_097_152);
        assert_eq!(config.total_timeout_seconds, 3600);
    }

    #[test]
    fn test_migration_config_from_correlation_id_partial() {
        let corr = "source=node-a:dest=node-b";
        let (source, dest, config) =
            MigrationConfig::from_correlation_id(corr).expect("valid partial correlation");

        assert_eq!(source, "node-a");
        assert_eq!(dest, "node-b");
        // Should use defaults for missing fields
        assert_eq!(config.dirty_threshold_blocks, 1024);
        assert_eq!(config.max_convergence_rounds, 10);
        assert_eq!(config.block_size_bytes, 4_194_304);
        assert_eq!(config.total_timeout_seconds, 0);
    }

    /// Issue #394 Option C: the correlation_id is the only carrier from
    /// the `MigrateVm` RPC's config to the migration state machine — the
    /// pause-first opt-in must survive the trip, and any non-`true` value
    /// (or absence) must mean false, never a parse error.
    #[test]
    fn test_migration_config_pause_first_from_correlation_id() {
        let (.., config) = MigrationConfig::from_correlation_id("source=a:dest=b:pause_first=true")
            .expect("pause_first=true correlation");
        assert!(config.pause_first, "pause_first=true must carry");

        let (.., config) =
            MigrationConfig::from_correlation_id("source=a:dest=b:pause_first=false")
                .expect("pause_first=false correlation");
        assert!(!config.pause_first, "pause_first=false must stay off");

        let (.., config) =
            MigrationConfig::from_correlation_id("source=a:dest=b").expect("absent pause_first");
        assert!(!config.pause_first, "absence must mean false (the default)");
    }

    /// E09 M3: the operation row must carry the specific contract code, not
    /// the generic `MIGRATION_FAILED`, so alerting and retry policy can key on
    /// it.
    #[test]
    fn migration_error_code_lifts_the_contract_code_or_falls_back() {
        let refusal = ChvError::Conflict {
            resource: "migration".to_string(),
            id: "MIGRATION_LEASE_CONFLICT: volume v is held by node-b".to_string(),
        };
        assert_eq!(migration_error_code(&refusal), "MIGRATION_LEASE_CONFLICT");

        let internal = ChvError::Internal {
            reason: "MIGRATION_CUTOVER_UNKNOWN: activation did not complete".to_string(),
        };
        assert_eq!(migration_error_code(&internal), "MIGRATION_CUTOVER_UNKNOWN");

        let generic = ChvError::Internal {
            reason: "database is locked".to_string(),
        };
        assert_eq!(migration_error_code(&generic), "MIGRATION_FAILED");

        let invalid_tuning = ChvError::Precondition {
            code: "INVALID_ARGUMENT".to_string(),
            reason: "malformed persisted migration tuning".to_string(),
        };
        assert_eq!(migration_error_code(&invalid_tuning), "INVALID_ARGUMENT");
    }

    /// E09 (ADR-033): the mode token rides the correlation_id and an absent
    /// suffix keeps the legacy local-precopy default.
    #[test]
    fn test_migration_config_mode_from_correlation_id() {
        let (.., config) =
            MigrationConfig::from_correlation_id("source=a:dest=b:mode=shared_storage_memory")
                .expect("shared_storage_memory mode correlation");
        assert_eq!(config.mode, MigrationMode::SharedStorageMemory);

        let (.., config) =
            MigrationConfig::from_correlation_id("source=a:dest=b:mode=local_precopy")
                .expect("local_precopy mode correlation");
        assert_eq!(config.mode, MigrationMode::LocalPrecopy);

        let (.., config) =
            MigrationConfig::from_correlation_id("source=a:dest=b").expect("absent mode");
        assert_eq!(
            config.mode,
            MigrationMode::LocalPrecopy,
            "absence must default to legacy local precopy"
        );

        let (.., config) = MigrationConfig::from_correlation_id("source=a:dest=b:mode=not_a_mode")
            .expect("unknown mode token stays lenient");
        assert_eq!(
            config.mode,
            MigrationMode::LocalPrecopy,
            "an unknown token must not fabricate a mode"
        );
    }

    #[test]
    fn test_migration_config_from_proto() {
        let proto_config = proto::MigrationConfig {
            dirty_threshold_blocks: 2048,
            max_convergence_rounds: 15,
            block_size_bytes: 8_388_608,
            total_timeout_seconds: 7200,
            pause_first: true,
            volume_authorizations: Vec::new(),
            allow_insecure_unauthenticated: false,
            mode: proto::MigrationMode::SharedStorageMemory as i32,
            receiver_url: "tcp://10.0.0.5:49152".to_string(),
            ..Default::default()
        };
        let config = MigrationConfig::from_proto(&proto_config)
            .expect("matching proto tuning fields must be accepted");

        assert_eq!(config.dirty_threshold_blocks, 2048);
        assert_eq!(config.max_convergence_rounds, 15);
        assert_eq!(config.block_size_bytes, 8_388_608);
        assert_eq!(config.total_timeout_seconds, 7200);
        assert!(config.pause_first);
    }

    #[test]
    fn test_migration_config_from_proto_zeros_use_defaults() {
        let proto_config = proto::MigrationConfig {
            dirty_threshold_blocks: 0,
            max_convergence_rounds: 0,
            block_size_bytes: 0,
            total_timeout_seconds: 0,
            pause_first: false,
            volume_authorizations: Vec::new(),
            allow_insecure_unauthenticated: false,
            mode: proto::MigrationMode::Unspecified as i32,
            receiver_url: String::new(),
            ..Default::default()
        };
        let config = MigrationConfig::from_proto(&proto_config)
            .expect("absent tuning fields must select CHV defaults");
        let defaults = MigrationConfig::default();

        assert_eq!(
            config.dirty_threshold_blocks,
            defaults.dirty_threshold_blocks
        );
        assert_eq!(
            config.max_convergence_rounds,
            defaults.max_convergence_rounds
        );
        assert_eq!(config.block_size_bytes, defaults.block_size_bytes);
        assert_eq!(config.total_timeout_seconds, 0); // 0 is valid (means use calculated)
        assert_eq!(config.mode, MigrationMode::LocalPrecopy);
    }

    /// E09: the proto mode survives the domain mapping, and the transient
    /// `receiver_url` field survives a real prost encode/decode without
    /// becoming part of the persisted config.
    #[test]
    fn test_migration_config_mode_and_receiver_url_proto_round_trip() {
        use prost::Message;

        let proto_config = proto::MigrationConfig {
            mode: proto::MigrationMode::SharedStorageMemory as i32,
            receiver_url: "tcp://10.0.0.9:49160".to_string(),
            ..Default::default()
        };
        let encoded = proto_config.encode_to_vec();
        let decoded = proto::MigrationConfig::decode(encoded.as_slice()).expect("decode");
        assert_eq!(
            decoded.mode,
            proto::MigrationMode::SharedStorageMemory as i32
        );
        assert_eq!(decoded.receiver_url, "tcp://10.0.0.9:49160");

        let config = MigrationConfig::from_proto(&decoded)
            .expect("absent additive tuning fields must default");
        assert_eq!(config.mode, MigrationMode::SharedStorageMemory);
        assert_eq!(
            config.receiver_url, "tcp://10.0.0.9:49160",
            "receiver_url is a transient dispatch field carried in the RPC config"
        );
        let out = config.to_proto();
        assert_eq!(out.mode, proto::MigrationMode::SharedStorageMemory as i32);
        assert_eq!(
            out.receiver_url, "tcp://10.0.0.9:49160",
            "receiver_url is injected at dispatch and carried over the RPC only"
        );
        let tuning_suffix = correlation_tuning_suffix(&config.migration_options);
        assert!(
            !tuning_suffix.contains("receiver_url")
                && !tuning_suffix.contains("stream_security")
                && !tuning_suffix.contains("migration_tls"),
            "transient dispatch fields must not persist in correlation_id: {tuning_suffix}"
        );
        let serialized_correlation = format!(
            "source=node-a:dest=node-b:pause_first=true{suffix}",
            suffix = tuning_suffix
        );
        for forbidden in [
            "receiver_url",
            "stream_security",
            "migration_tls",
            "tls_dir",
            "BEGIN CERTIFICATE",
            "PRIVATE KEY",
        ] {
            assert!(
                !serialized_correlation.contains(forbidden),
                "correlation serialization must not carry transient/TLS field {forbidden}: \
                 {serialized_correlation}"
            );
        }
    }

    #[test]
    fn test_migration_unix_receiver_url_correlation_suffix_round_trips_and_fails_closed() {
        assert_eq!(correlation_receiver_url_suffix("").expect("empty"), "");

        for unix_url in [
            "unix:///tmp/chv-migration.sock",
            "unix:/run/chv/mig.sock",
            "unix:/run/chv/mig with:colon.sock",
        ] {
            let suffix = correlation_receiver_url_suffix(unix_url).expect("valid unix url");
            assert!(suffix.starts_with(":receiver_url="), "{suffix}");
            assert!(
                !suffix.contains(":receiver_url=unix:"),
                "scheme must be encoded"
            );
            assert!(!suffix.contains("stream_security"));
            assert!(!suffix.contains("migration_tls"));
            for forbidden in ["tls_dir", "ca_sha256", "BEGIN CERTIFICATE", "PRIVATE KEY"] {
                assert!(
                    !suffix.contains(forbidden),
                    "unix correlation suffix must not carry TLS field {forbidden}: {suffix}"
                );
            }
            let corr =
                format!("source=node-a:dest=node-b:pause_first=true:mode=local_precopy{suffix}");
            let (source, dest, config) =
                MigrationConfig::from_correlation_id(&corr).expect("round-trip unix url");
            assert_eq!(source, "node-a");
            assert_eq!(dest, "node-b");
            assert!(config.pause_first);
            assert_eq!(config.mode, MigrationMode::LocalPrecopy);
            assert_eq!(
                config.receiver_url, unix_url,
                "caller unix endpoint must survive the durable carrier byte-identically"
            );
            assert_eq!(config.stream_security, 0);
            assert!(config.migration_tls_ca_sha256.is_empty());
        }

        for bad_url in [
            "unix:",
            "unix:relative.sock",
            "tcp://10.44.0.12:49152",
            "http://example.invalid",
            "unix:/run/bad\0.sock",
        ] {
            assert!(
                correlation_receiver_url_suffix(bad_url).is_err(),
                "malformed/unsupported receiver_url must fail suffix encoding: {bad_url:?}"
            );
        }

        for bad_corr in [
            "source=a:dest=b:mode=local_precopy:receiver_url=unix",
            "source=a:dest=b:mode=local_precopy:receiver_url=unix%3Arelative",
            "source=a:dest=b:mode=local_precopy:receiver_url=unix%3A",
            "source=a:dest=b:mode=local_precopy:receiver_url=unix%3A%2",
            "source=a:dest=b:mode=local_precopy:receiver_url=unix%3A%ZZ",
            "source=a:dest=b:mode=local_precopy:receiver_url=tcp%3A%2F%2F10.44.0.12%3A49152",
            "source=a:dest=b:mode=shared_storage_memory:receiver_url=unix%3A%2Frun%2Fr.sock",
        ] {
            let error = MigrationConfig::from_correlation_id(bad_corr).expect_err(&format!(
                "malformed persisted receiver_url must fail: {bad_corr}"
            ));
            assert_eq!(error.field, "receiver_url", "{bad_corr}");
        }
        let duplicate = "source=a:dest=b:mode=local_precopy:\
                         receiver_url=unix%3A%2Fa.sock:receiver_url=unix%3A%2Fb.sock";
        let error = MigrationConfig::from_correlation_id(duplicate)
            .expect_err("duplicate receiver_url token must fail closed");
        assert_eq!(error.field, "receiver_url");
    }

    #[test]
    fn test_migration_config_proto_tuning_defaults_and_overrides_round_trip() {
        use prost::Message;

        let absent = proto::MigrationConfig {
            pause_first: true,
            ..Default::default()
        };
        let config = MigrationConfig::from_proto(&absent).expect("absent tuning defaults");
        assert_eq!(
            config.migration_options,
            chv_common::migration_tuning::MigrationSendOptions::default()
        );
        assert_eq!(
            config.migration_options,
            chv_common::migration_tuning::MigrationSendOptions {
                downtime_ms: 300,
                timeout_s: 3600,
                timeout_strategy: chv_common::migration_tuning::MigrationTimeoutStrategy::Cancel,
                connections: 1,
            }
        );

        let explicit = proto::MigrationConfig {
            downtime_ms: Some(750),
            timeout_s: Some(120),
            timeout_strategy: Some(proto::MigrationTimeoutStrategy::Ignore as i32),
            connections: Some(4),
            ..Default::default()
        };
        let encoded = explicit.encode_to_vec();
        let decoded = proto::MigrationConfig::decode(encoded.as_slice()).expect("decode");
        let parsed = MigrationConfig::from_proto(&decoded).expect("valid tuning");
        assert_eq!(
            parsed.migration_options,
            chv_common::migration_tuning::MigrationSendOptions {
                downtime_ms: 750,
                timeout_s: 120,
                timeout_strategy: chv_common::migration_tuning::MigrationTimeoutStrategy::Ignore,
                connections: 4,
            }
        );

        let out = parsed.to_proto();
        assert_eq!(out.downtime_ms, Some(750));
        assert_eq!(out.timeout_s, Some(120));
        assert_eq!(
            out.timeout_strategy,
            Some(proto::MigrationTimeoutStrategy::Ignore as i32)
        );
        assert_eq!(out.connections, Some(4));
        let round_trip = MigrationConfig::from_proto(&out).expect("to_proto round trip");
        assert_eq!(round_trip.migration_options, parsed.migration_options);

        // UNSPECIFIED is the additive wire default and selects Cancel.
        let unspecified = proto::MigrationConfig {
            timeout_strategy: Some(proto::MigrationTimeoutStrategy::Unspecified as i32),
            ..Default::default()
        };
        assert_eq!(
            MigrationConfig::from_proto(&unspecified)
                .expect("UNSPECIFIED defaults")
                .migration_options
                .timeout_strategy,
            chv_common::migration_tuning::MigrationTimeoutStrategy::Cancel
        );
    }

    #[test]
    fn test_migration_config_proto_tuning_rejects_invalid_values() {
        use chv_common::migration_tuning::MigrationTuningError;

        for (label, proto_config) in [
            (
                "zero downtime",
                proto::MigrationConfig {
                    downtime_ms: Some(0),
                    ..Default::default()
                },
            ),
            (
                "zero timeout",
                proto::MigrationConfig {
                    timeout_s: Some(0),
                    ..Default::default()
                },
            ),
            (
                "zero connections",
                proto::MigrationConfig {
                    connections: Some(0),
                    ..Default::default()
                },
            ),
            (
                "too many connections",
                proto::MigrationConfig {
                    connections: Some(129),
                    ..Default::default()
                },
            ),
            (
                "unknown strategy",
                proto::MigrationConfig {
                    timeout_strategy: Some(99),
                    ..Default::default()
                },
            ),
            (
                "unix endpoint with multiple connections",
                proto::MigrationConfig {
                    receiver_url: "unix:/run/chv/mig.sock".into(),
                    connections: Some(2),
                    ..Default::default()
                },
            ),
        ] {
            let error = MigrationConfig::from_proto(&proto_config)
                .expect_err(&format!("{label} must be refused"));
            let MigrationTuningError { field, .. } = error;
            assert!(matches!(
                field,
                "downtime_ms" | "timeout_s" | "connections" | "timeout_strategy"
            ));
        }
    }

    #[test]
    fn test_migration_config_tuning_correlation_suffix_preserves_legacy_and_round_trips() {
        use chv_common::migration_tuning::{MigrationSendOptions, MigrationTimeoutStrategy};

        let defaults = MigrationSendOptions::default();
        assert_eq!(
            correlation_tuning_suffix(&defaults),
            "",
            "default tuning must keep pre-#1247 correlation strings byte-identical"
        );
        let (source, dest, parsed) = MigrationConfig::from_correlation_id(
            "source=node-656-a:dest=node-656-b:pause_first=true",
        )
        .expect("legacy default tuning correlation");
        assert_eq!(source, "node-656-a");
        assert_eq!(dest, "node-656-b");
        assert!(parsed.pause_first);
        assert_eq!(parsed.migration_options, defaults);

        let overridden = MigrationSendOptions {
            downtime_ms: 750,
            timeout_s: 120,
            timeout_strategy: MigrationTimeoutStrategy::Ignore,
            connections: 4,
        };
        let suffix = correlation_tuning_suffix(&overridden);
        assert_eq!(
            suffix,
            ":downtime_ms=750:timeout_s=120:timeout_strategy=ignore:connections=4"
        );
        let corr = format!("source=node-a:dest=node-b:pause_first=true:mode=local_precopy{suffix}");
        let (source, dest, parsed) =
            MigrationConfig::from_correlation_id(&corr).expect("valid tuning suffix must parse");
        assert_eq!(source, "node-a");
        assert_eq!(dest, "node-b");
        assert_eq!(parsed.migration_options, overridden);
        assert!(parsed.pause_first);

        // Present-but-malformed, out-of-range, or unknown tuning tokens fail
        // closed on replay instead of silently changing policy to defaults.
        for (token, expected_field) in [
            ("downtime_ms=0", "downtime_ms"),
            ("downtime_ms=not-a-number", "downtime_ms"),
            ("timeout_s=0", "timeout_s"),
            ("timeout_s=not-a-number", "timeout_s"),
            ("timeout_strategy=bogus", "timeout_strategy"),
            ("timeout_strategy=", "timeout_strategy"),
            ("connections=0", "connections"),
            ("connections=129", "connections"),
            ("connections=not-a-number", "connections"),
        ] {
            let corr = format!("source=a:dest=b:{token}");
            let error = MigrationConfig::from_correlation_id(&corr)
                .expect_err(&format!("present tuning token {token:?} must fail closed"));
            assert_eq!(error.field, expected_field, "token {token:?}");
        }

        // Absent tuning keys still select the CHV defaults.
        let (_, _, absent) =
            MigrationConfig::from_correlation_id("source=a:dest=b").expect("absent tuning keys");
        assert_eq!(absent.migration_options, defaults);
    }

    /// E09: every `MigrationPhase` value maps to a stable string. A new
    /// variant must be added above rather than silently falling through to
    /// "Unknown".
    #[test]
    fn test_proto_phase_to_str_is_exhaustive() {
        let phases = [
            proto::MigrationPhase::Pending,
            proto::MigrationPhase::PrecopyDisk,
            proto::MigrationPhase::ConvergingDisk,
            proto::MigrationPhase::MemoryMigration,
            proto::MigrationPhase::Paused,
            proto::MigrationPhase::Completed,
            proto::MigrationPhase::Failed,
            proto::MigrationPhase::RolledBack,
            proto::MigrationPhase::PreflightPassed,
            proto::MigrationPhase::Prepared,
            proto::MigrationPhase::Transferring,
            proto::MigrationPhase::Cutover,
            proto::MigrationPhase::Activating,
            proto::MigrationPhase::NeedsAttention,
        ];
        for phase in phases {
            let mapped = proto_phase_to_str(phase as i32);
            assert_ne!(mapped, "Unknown", "phase {phase:?} must map");
        }
        assert_eq!(
            proto_phase_to_str(proto::MigrationPhase::PreflightPassed as i32),
            "PreflightPassed"
        );
        assert_eq!(
            proto_phase_to_str(proto::MigrationPhase::NeedsAttention as i32),
            "NeedsAttention"
        );
    }

    #[test]
    fn test_proto_phase_to_str() {
        assert_eq!(
            proto_phase_to_str(proto::MigrationPhase::Pending as i32),
            "Pending"
        );
        assert_eq!(
            proto_phase_to_str(proto::MigrationPhase::PrecopyDisk as i32),
            "PreCopyDisk"
        );
        assert_eq!(
            proto_phase_to_str(proto::MigrationPhase::ConvergingDisk as i32),
            "ConvergingDisk"
        );
        assert_eq!(
            proto_phase_to_str(proto::MigrationPhase::MemoryMigration as i32),
            "MemoryMigration"
        );
        assert_eq!(
            proto_phase_to_str(proto::MigrationPhase::Paused as i32),
            "Paused"
        );
        assert_eq!(
            proto_phase_to_str(proto::MigrationPhase::Completed as i32),
            "Completed"
        );
        assert_eq!(
            proto_phase_to_str(proto::MigrationPhase::Failed as i32),
            "Failed"
        );
        assert_eq!(
            proto_phase_to_str(proto::MigrationPhase::RolledBack as i32),
            "RolledBack"
        );
    }

    async fn seed_migration_for_progress(pool: &StorePool, phase: &str) {
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-progress', 'vm-progress')")
            .execute(pool)
            .await
            .expect("insert vm");
        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_at)
               VALUES ('op-progress', 'idem-progress', 'vm', 'vm-progress',
                       'Migrate', 'Running', strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"#,
        )
        .execute(pool)
        .await
        .expect("insert operation");
        sqlx::query(
            r#"INSERT INTO migrations
                   (migration_id, operation_id, vm_id, source_node_id,
                    destination_node_id, phase)
               VALUES ('mig-progress', 'op-progress', 'vm-progress',
                       'node-a', 'node-b', ?)"#,
        )
        .bind(phase)
        .execute(pool)
        .await
        .expect("insert migration");
    }

    /// Seed one migration row (plus its VM and parent operation) for the
    /// restart-recovery tests. Returns `(migration_id, operation_id)`.
    async fn seed_migration_row(
        pool: &StorePool,
        suffix: &str,
        phase: &str,
        updated_offset_secs: i64,
    ) -> (String, String) {
        let migration_id = format!("mig-{suffix}");
        let operation_id = format!("op-{suffix}");
        let vm_id = format!("vm-{suffix}");

        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
            .bind(&vm_id)
            .bind(&vm_id)
            .execute(pool)
            .await
            .expect("insert vm");

        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_at)
               VALUES (?, ?, 'vm', ?, 'Migrate', 'Running',
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"#,
        )
        .bind(&operation_id)
        .bind(format!("idem-{suffix}"))
        .bind(&vm_id)
        .execute(pool)
        .await
        .expect("insert operation");

        sqlx::query(
            r#"INSERT INTO migrations
                   (migration_id, operation_id, vm_id, source_node_id,
                    destination_node_id, phase, started_at, updated_at)
               VALUES (?, ?, ?, 'node-a', 'node-b', ?,
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-60 seconds'),
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ?))"#,
        )
        .bind(&migration_id)
        .bind(&operation_id)
        .bind(&vm_id)
        .bind(phase)
        .bind(format!("{updated_offset_secs} seconds"))
        .execute(pool)
        .await
        .expect("insert migration");

        (migration_id, operation_id)
    }

    #[derive(sqlx::FromRow)]
    struct RecoveredRow {
        phase: String,
        interrupted_from_phase: Option<String>,
        interrupted_at: Option<String>,
        completed_at: Option<String>,
        error_message: Option<String>,
        reaper_resume_state: Option<String>,
    }

    async fn recovered_row(pool: &StorePool, migration_id: &str) -> RecoveredRow {
        sqlx::query_as(
            r#"SELECT phase, interrupted_from_phase, interrupted_at, completed_at,
                      error_message, reaper_resume_state
               FROM migrations WHERE migration_id = ?"#,
        )
        .bind(migration_id)
        .fetch_one(pool)
        .await
        .expect("read recovered migration")
    }

    /// Acceptance: a restart mid-migration leaves a recoverable, inspectable
    /// terminal state, and a fresh registry against the same database observes
    /// it deterministically instead of guessing `Completed`.
    #[tokio::test]
    async fn restart_recovery_reconciles_in_flight_migrations_deterministically() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;

        let cases = [
            ("pending", "Pending", "RolledBack"),
            ("precopy", "PreCopyDisk", "RolledBack"),
            ("converging", "ConvergingDisk", "RolledBack"),
            // Ambiguous: VM state may already be on the destination. Fail
            // closed and leave the resume decision to an operator.
            ("memory", "MemoryMigration", "Failed"),
            ("paused", "Paused", "Failed"),
        ];
        for (suffix, phase, _) in cases {
            seed_migration_row(&test_db.pool, suffix, phase, -10).await;
        }

        let registry = MigrationRegistry::new(test_db.pool.clone());
        let report = registry
            .recover_after_restart()
            .await
            .expect("restart recovery should succeed");
        assert_eq!(
            report.reconciled.len(),
            cases.len(),
            "every in-flight row must be reconciled"
        );
        assert_eq!(report.already_terminal, 0);
        assert_eq!(report.unresolved, 0);

        // Simulate a second control-plane start: drop the old registry and
        // construct a fresh one against the same database.
        drop(registry);
        let restarted = MigrationRegistry::new(test_db.pool.clone());
        let second = restarted
            .recover_after_restart()
            .await
            .expect("second recovery should succeed");
        assert!(second.is_empty(), "recovery must be idempotent: {second:?}");

        for (suffix, interrupted_phase, recovered_phase) in cases {
            let migration_id = format!("mig-{suffix}");
            let operation_id = format!("op-{suffix}");
            let row = recovered_row(&test_db.pool, &migration_id).await;

            assert_eq!(row.phase, recovered_phase, "unexpected phase for {suffix}");
            assert_ne!(
                row.phase, "Completed",
                "an interrupted migration must never be marked Completed"
            );
            assert_eq!(
                row.interrupted_from_phase.as_deref(),
                Some(interrupted_phase),
                "the interrupted phase must stay inspectable"
            );
            assert!(row.interrupted_at.is_some(), "interruption time missing");
            assert!(row.completed_at.is_some(), "terminal time missing");
            let message = row.error_message.expect("interruption reason");
            assert!(
                message.contains("control-plane restarted") && message.contains(interrupted_phase),
                "reason must identify the restart and original phase: {message}"
            );

            assert_eq!(
                row.reaper_resume_state, None,
                "restart recovery must not queue an automatic source resume for {suffix}"
            );

            let (status, error_code): (String, Option<String>) =
                sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                    .bind(&operation_id)
                    .fetch_one(&test_db.pool)
                    .await
                    .expect("read operation");
            assert_eq!(
                status, "Failed",
                "operation {operation_id} must not stay Running"
            );
            assert_eq!(error_code.as_deref(), Some("MIGRATION_INTERRUPTED"));
        }
    }

    /// D-CL2 hard rule 7 wiring: a shared row interrupted after cutover is run
    /// through forward recovery first; when recovery cannot prove the
    /// destination owns every disk it terminalises as `NeedsAttention` (never
    /// `Failed`/`RolledBack`) and records why.
    #[tokio::test]
    async fn restart_recovery_attempts_forward_recovery_before_needs_attention() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_migration_row(&test_db.pool, "shared-cutover", "Cutover", -10).await;
        sqlx::query(
            "UPDATE migrations SET mode = 'shared_storage_memory', \
             send_invoked_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
             WHERE migration_id = 'mig-shared-cutover'",
        )
        .execute(&test_db.pool)
        .await
        .expect("mark the row as post-cutover shared storage");

        let report = MigrationRegistry::new(test_db.pool.clone())
            .recover_after_restart()
            .await
            .expect("restart recovery should succeed");
        assert_eq!(report.reconciled.len(), 1);

        let row = recovered_row(&test_db.pool, "mig-shared-cutover").await;
        assert_eq!(row.phase, "NeedsAttention");
        assert_eq!(row.interrupted_from_phase.as_deref(), Some("Cutover"));
        let message = row.error_message.expect("interruption reason");
        assert!(
            message.contains("Forward recovery was attempted first and refused"),
            "the reason must record the forward-recovery attempt: {message}"
        );
        assert!(
            message.contains("MIGRATION_ACTIVATION_FAILED"),
            "the refusal must carry the contract code: {message}"
        );
        assert_eq!(row.reaper_resume_state, None);

        let (status, error_code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind("op-shared-cutover")
                .fetch_one(&test_db.pool)
                .await
                .expect("read operation");
        assert_eq!(status, "Failed");
        assert_eq!(error_code.as_deref(), Some("MIGRATION_INTERRUPTED"));
    }

    /// Terminal rows are evidence, not work: a restart must not rewrite their
    /// phase, reason, completion time, or resume bookkeeping.
    #[tokio::test]
    async fn restart_recovery_never_touches_or_resurrects_terminal_rows() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;

        for (suffix, phase) in [
            ("completed", "Completed"),
            ("failed", "Failed"),
            ("rolledback", "RolledBack"),
        ] {
            let (migration_id, _) = seed_migration_row(&test_db.pool, suffix, phase, -600).await;
            sqlx::query(
                r#"UPDATE migrations
                   SET completed_at = '2026-01-01T00:00:00Z',
                       error_message = ?,
                       reaper_resume_state = 'resumed'
                   WHERE migration_id = ?"#,
            )
            .bind(format!("preserved-{suffix}"))
            .bind(&migration_id)
            .execute(&test_db.pool)
            .await
            .expect("annotate terminal row");
        }
        seed_migration_row(&test_db.pool, "live", "ConvergingDisk", -10).await;

        let report = MigrationRegistry::new(test_db.pool.clone())
            .recover_after_restart()
            .await
            .expect("restart recovery should succeed");
        assert_eq!(report.reconciled.len(), 1);
        assert_eq!(report.reconciled[0].migration_id, "mig-live");

        for (suffix, expected_phase) in [
            ("completed", "Completed"),
            ("failed", "Failed"),
            ("rolledback", "RolledBack"),
        ] {
            let migration_id = format!("mig-{suffix}");
            let row = recovered_row(&test_db.pool, &migration_id).await;
            assert_eq!(row.phase, expected_phase);
            assert_eq!(row.interrupted_from_phase, None);
            assert_eq!(row.interrupted_at, None);
            assert_eq!(row.completed_at.as_deref(), Some("2026-01-01T00:00:00Z"));
            let expected_message = format!("preserved-{suffix}");
            assert_eq!(
                row.error_message.as_deref(),
                Some(expected_message.as_str())
            );
            assert_eq!(row.reaper_resume_state.as_deref(), Some("resumed"));
        }
    }

    /// After recovery the row is terminal, so the existing RPC paths must
    /// behave: cancel is a no-op and a late progress report is acknowledged
    /// without resurrecting the migration.
    #[tokio::test]
    async fn cancel_and_progress_after_restart_cannot_resurrect_interrupted_migration() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_migration_row(&test_db.pool, "cancel", "ConvergingDisk", -10).await;

        MigrationRegistry::new(test_db.pool.clone())
            .recover_after_restart()
            .await
            .expect("restart recovery should succeed");

        assert_eq!(
            request_migration_cancel(&test_db.pool, "mig-cancel")
                .await
                .expect("cancel lookup"),
            CancelMigrationOutcome::AlreadyTerminal,
            "cancelling an interrupted (already terminal) migration is a no-op"
        );

        // Recovery already queued the agent-side cancel. The operator cancel
        // of the terminal row must leave it queued, not clear it.
        let (pending, confirmed): (i64, Option<String>) = sqlx::query_as(
            "SELECT agent_cancel_pending, agent_cancel_confirmed_at FROM migrations \
             WHERE migration_id = 'mig-cancel'",
        )
        .fetch_one(&test_db.pool)
        .await
        .expect("read agent cancel state");
        assert_eq!(pending, 1);
        assert!(confirmed.is_none());

        update_migration_progress(
            &test_db.pool,
            "node-a",
            "vm-cancel",
            "op-cancel",
            proto::MigrationPhase::MemoryMigration as i32,
            100,
            200,
            4,
            7,
        )
        .await
        .expect("late progress is acknowledged and dropped");

        let (phase, round, bytes): (String, i32, i64) = sqlx::query_as(
            "SELECT phase, convergence_round, bytes_transferred FROM migrations \
             WHERE migration_id = 'mig-cancel'",
        )
        .fetch_one(&test_db.pool)
        .await
        .expect("read migration");
        assert_eq!(phase, "RolledBack");
        assert_eq!(round, 0, "late progress must not mutate a terminal row");
        assert_eq!(bytes, 0, "late progress must not mutate a terminal row");
    }

    /// A terminal row is final. A zombie in-process state machine must not be
    /// able to flip it back to a non-terminal phase (which would also let the
    /// reaper's cancel drain abort a task that is live again).
    #[tokio::test]
    async fn terminal_row_cannot_be_resurrected_by_phase_transition() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_migration_row(&test_db.pool, "zombie", "Failed", -10).await;
        sqlx::query(
            "UPDATE migrations SET completed_at = '2026-01-01T00:00:00Z' \
             WHERE migration_id = 'mig-zombie'",
        )
        .execute(&test_db.pool)
        .await
        .expect("set terminal timestamp");

        update_migration_phase(&test_db.pool, "mig-zombie", MigrationPhase::Paused)
            .await
            .expect("resurrection attempt is a no-op");
        update_migration_phase(&test_db.pool, "mig-zombie", MigrationPhase::Completed)
            .await
            .expect("terminal rewrite attempt is a no-op");

        let (phase, completed_at): (String, Option<String>) = sqlx::query_as(
            "SELECT phase, completed_at FROM migrations WHERE migration_id = 'mig-zombie'",
        )
        .fetch_one(&test_db.pool)
        .await
        .expect("read migration");
        assert_eq!(phase, "Failed");
        assert_eq!(
            completed_at.as_deref(),
            Some("2026-01-01T00:00:00Z"),
            "the original terminal transition must be preserved"
        );
    }

    /// A terminal (or cancel-pending) row must not be marked `Completed`:
    /// another actor owns the outcome, and flipping it would hide the failure
    /// and strand the queued agent cancel. Placement must stay untouched.
    #[tokio::test]
    async fn completion_refuses_terminal_or_cancel_pending_rows() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_migration_row(&test_db.pool, "complete-failed", "Failed", -10).await;
        seed_migration_row(&test_db.pool, "complete-pending", "ConvergingDisk", -10).await;
        sqlx::query(
            "UPDATE migrations SET agent_cancel_pending = 1 WHERE migration_id = 'mig-complete-pending'",
        )
        .execute(&test_db.pool)
        .await
        .expect("queue agent cancel");
        for node in ["node-a", "node-b"] {
            sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
                .bind(node)
                .bind(node)
                .bind(node)
                .execute(&test_db.pool)
                .await
                .expect("seed node");
        }

        for (suffix, expected_phase) in [
            ("complete-failed", "Failed"),
            ("complete-pending", "ConvergingDisk"),
        ] {
            let vm_id = format!("vm-{suffix}");
            sqlx::query(
                "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id) \
                 VALUES (?, 1, 'node-a')",
            )
            .bind(&vm_id)
            .execute(&test_db.pool)
            .await
            .expect("seed placement");

            let mut state = migration_state_for(&vm_id);
            state.migration_id = format!("mig-{suffix}");
            state.operation_id = format!("op-{suffix}");
            state.dest_node_id = "node-b".to_string();

            complete_migration_atomically(&test_db.pool, &mut state)
                .await
                .expect_err("a non-owned row must not complete");

            let (phase, target): (String, String) = sqlx::query_as(
                "SELECT m.phase, d.target_node_id \
                 FROM migrations m JOIN vm_desired_state d ON d.vm_id = m.vm_id \
                 WHERE m.migration_id = ?",
            )
            .bind(format!("mig-{suffix}"))
            .fetch_one(&test_db.pool)
            .await
            .expect("read phase and placement");
            assert_eq!(phase, expected_phase, "the terminal row must not change");
            assert_eq!(
                target, "node-a",
                "placement must not move for a row this task does not own"
            );
            assert_eq!(
                state.phase,
                MigrationPhase::Pending,
                "the in-memory state must not claim completion"
            );
        }
    }

    /// The source agent reports `Completed` before the control plane moves
    /// placement. That row is already terminal by the time the state machine
    /// calls `complete_migration_atomically`, so completion must be
    /// idempotent and still move `vm_desired_state` to the destination.
    #[tokio::test]
    async fn completion_accepts_agent_reported_completed_and_moves_placement() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_migration_row(&test_db.pool, "agent-completed", "MemoryMigration", -10).await;
        for node in ["node-a", "node-b"] {
            sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
                .bind(node)
                .bind(node)
                .bind(node)
                .execute(&test_db.pool)
                .await
                .expect("seed node");
        }
        sqlx::query(
            "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id) \
             VALUES ('vm-agent-completed', 1, 'node-a')",
        )
        .execute(&test_db.pool)
        .await
        .expect("seed placement");
        // The durable placement record (cluster-1.0 E05) moves with the
        // desired target; the generation bump is the fencing signal.
        // `seed_migration_row` already inserted the VM shell.
        sqlx::query(
            "UPDATE vms SET node_id = 'node-a', placement_generation = 1 \
             WHERE vm_id = 'vm-agent-completed'",
        )
        .execute(&test_db.pool)
        .await
        .expect("seed durable placement");

        update_migration_progress(
            &test_db.pool,
            "node-a",
            "vm-agent-completed",
            "op-agent-completed",
            proto::MigrationPhase::Completed as i32,
            0,
            0,
            0,
            0,
        )
        .await
        .expect("agent-reported completion");
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT phase FROM migrations WHERE migration_id = 'mig-agent-completed'",
            )
            .fetch_one(&test_db.pool)
            .await
            .expect("read reported phase"),
            "Completed"
        );

        let mut state = migration_state_for("vm-agent-completed");
        state.migration_id = "mig-agent-completed".to_string();
        state.operation_id = "op-agent-completed".to_string();
        state.dest_node_id = "node-b".to_string();
        state.expected_placement_generation = 1;
        complete_migration_atomically(&test_db.pool, &mut state)
            .await
            .expect("an already-Completed row must complete idempotently");

        let (phase, target): (String, String) = sqlx::query_as(
            "SELECT m.phase, d.target_node_id \
             FROM migrations m JOIN vm_desired_state d ON d.vm_id = m.vm_id \
             WHERE m.migration_id = 'mig-agent-completed'",
        )
        .fetch_one(&test_db.pool)
        .await
        .expect("read migration");
        assert_eq!(phase, "Completed");
        assert_eq!(
            target, "node-b",
            "placement must move to the destination even when the agent already reported Completed"
        );
        let (node_id, generation): (String, i64) = sqlx::query_as(
            "SELECT node_id, placement_generation FROM vms WHERE vm_id = 'vm-agent-completed'",
        )
        .fetch_one(&test_db.pool)
        .await
        .expect("read durable placement");
        assert_eq!(
            node_id, "node-b",
            "vms.node_id must not lag the desired target after cutover"
        );
        assert_eq!(
            generation, 2,
            "every committed move bumps the fencing generation exactly once"
        );
        assert_eq!(state.phase, MigrationPhase::Completed);
    }

    /// Completion is a compare-and-set: a placement mutation that commits
    /// after the migration started wins, and the stale completion is refused
    /// without moving either the desired target or `vms.node_id`.
    #[tokio::test]
    async fn completion_refuses_when_placement_generation_changed() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_migration_row(&test_db.pool, "stale", "MemoryMigration", -10).await;
        for node in ["node-a", "node-b"] {
            sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
                .bind(node)
                .bind(node)
                .bind(node)
                .execute(&test_db.pool)
                .await
                .expect("seed node");
        }
        sqlx::query(
            "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id) \
             VALUES ('vm-stale', 1, 'node-a')",
        )
        .execute(&test_db.pool)
        .await
        .expect("seed placement");
        sqlx::query(
            "UPDATE vms SET node_id = 'node-a', placement_generation = 1 \
             WHERE vm_id = 'vm-stale'",
        )
        .execute(&test_db.pool)
        .await
        .expect("seed durable placement");

        let mut state = migration_state_for("vm-stale");
        state.migration_id = "mig-stale".to_string();
        state.operation_id = "op-stale".to_string();
        state.dest_node_id = "node-b".to_string();
        state.expected_placement_generation = 1;

        // A concurrent placement mutation wins the generation.
        sqlx::query("UPDATE vms SET placement_generation = 2 WHERE vm_id = 'vm-stale'")
            .execute(&test_db.pool)
            .await
            .expect("simulate concurrent move");

        let error = complete_migration_atomically(&test_db.pool, &mut state)
            .await
            .expect_err("a stale completion must be refused");
        assert!(
            matches!(error, ChvError::StaleGeneration { .. }),
            "expected StaleGeneration, got {error:?}"
        );

        let (node_id, generation): (String, i64) = sqlx::query_as(
            "SELECT node_id, placement_generation FROM vms WHERE vm_id = 'vm-stale'",
        )
        .fetch_one(&test_db.pool)
        .await
        .expect("read durable placement");
        assert_eq!(node_id, "node-a");
        assert_eq!(generation, 2, "the winning move is not overwritten");
        let target: String = sqlx::query_scalar(
            "SELECT target_node_id FROM vm_desired_state WHERE vm_id = 'vm-stale'",
        )
        .fetch_one(&test_db.pool)
        .await
        .expect("read desired target");
        assert_eq!(target, "node-a", "the refused transaction rolls back");
    }

    /// The post-memory-migration decision must finalize an agent-reported
    /// `Completed` row and fall through to the legacy handshake otherwise.
    #[tokio::test]
    async fn post_memory_migration_action_distinguishes_agent_completion() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_migration_row(&test_db.pool, "decision-done", "Completed", -10).await;
        seed_migration_row(&test_db.pool, "decision-paused", "Paused", -10).await;

        assert_eq!(
            post_memory_migration_action(&test_db.pool, "mig-decision-done")
                .await
                .expect("read phase"),
            PostMemoryMigration::AgentReportedCompleted
        );
        assert_eq!(
            post_memory_migration_action(&test_db.pool, "mig-decision-paused")
                .await
                .expect("read phase"),
            PostMemoryMigration::NeedsLegacyHandshake
        );
    }

    struct StubResumer {
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        failure: Option<String>,
        placement_at_resume: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    }

    #[async_trait::async_trait]
    impl DestinationResumer for StubResumer {
        async fn resume(&self, pool: &StorePool, state: &MigrationState) -> Option<String> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let target: Option<String> =
                sqlx::query_scalar("SELECT target_node_id FROM vm_desired_state WHERE vm_id = ?")
                    .bind(&state.vm_id)
                    .fetch_optional(pool)
                    .await
                    .expect("read placement at resume time");
            *self.placement_at_resume.lock().unwrap() = target;
            self.failure.clone()
        }
    }

    /// Finalizing an agent-reported `Completed` migration must resume the
    /// destination *before* moving placement. Without the resume every
    /// pause-first migration would leave the destination VM paused.
    #[tokio::test]
    async fn finalize_agent_completion_resumes_destination_before_placement() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_migration_row(&test_db.pool, "finalize-ok", "Completed", -10).await;
        for node in ["node-a", "node-b"] {
            sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
                .bind(node)
                .bind(node)
                .bind(node)
                .execute(&test_db.pool)
                .await
                .expect("seed node");
        }
        sqlx::query(
            "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id) \
             VALUES ('vm-finalize-ok', 1, 'node-a')",
        )
        .execute(&test_db.pool)
        .await
        .expect("seed placement");

        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let placement_at_resume = std::sync::Arc::new(std::sync::Mutex::new(None));
        let resumer = StubResumer {
            calls: calls.clone(),
            failure: None,
            placement_at_resume: placement_at_resume.clone(),
        };
        let mut state = migration_state_for("vm-finalize-ok");
        state.migration_id = "mig-finalize-ok".to_string();
        state.operation_id = "op-finalize-ok".to_string();

        finalize_agent_reported_completion(&test_db.pool, &mut state, &resumer)
            .await
            .expect("finalize succeeds when the resume succeeds");

        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the destination resume must run before placement moves"
        );
        assert_eq!(
            placement_at_resume.lock().unwrap().as_deref(),
            Some("node-a"),
            "placement must still name the source while the destination is being resumed"
        );
        let (phase, target, error): (String, String, Option<String>) = sqlx::query_as(
            "SELECT m.phase, d.target_node_id, m.error_message \
             FROM migrations m JOIN vm_desired_state d ON d.vm_id = m.vm_id \
             WHERE m.migration_id = 'mig-finalize-ok'",
        )
        .fetch_one(&test_db.pool)
        .await
        .expect("read migration");
        assert_eq!(phase, "Completed");
        assert_eq!(target, "node-b", "placement must move to the destination");
        assert!(error.is_none());
        assert_eq!(state.phase, MigrationPhase::Completed);
    }

    /// A destination resume failure is recorded for the operator (and counted)
    /// but must not block placement: the VM state is on the destination, so
    /// leaving it on the source would split-brain.
    #[tokio::test]
    async fn finalize_agent_completion_records_resume_failure_and_still_moves_placement() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_migration_row(&test_db.pool, "finalize-fail", "Completed", -10).await;
        for node in ["node-a", "node-b"] {
            sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
                .bind(node)
                .bind(node)
                .bind(node)
                .execute(&test_db.pool)
                .await
                .expect("seed node");
        }
        sqlx::query(
            "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id) \
             VALUES ('vm-finalize-fail', 1, 'node-a')",
        )
        .execute(&test_db.pool)
        .await
        .expect("seed placement");

        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let placement_at_resume = std::sync::Arc::new(std::sync::Mutex::new(None));
        let resumer = StubResumer {
            calls: calls.clone(),
            failure: Some("resume_vm failed: agent unreachable".to_string()),
            placement_at_resume: placement_at_resume.clone(),
        };
        let mut state = migration_state_for("vm-finalize-fail");
        state.migration_id = "mig-finalize-fail".to_string();
        state.operation_id = "op-finalize-fail".to_string();

        finalize_agent_reported_completion(&test_db.pool, &mut state, &resumer)
            .await
            .expect("a resume failure must not fail finalization");

        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            placement_at_resume.lock().unwrap().as_deref(),
            Some("node-a"),
            "the failed resume must still run before placement moves"
        );
        let (phase, target, error): (String, String, Option<String>) = sqlx::query_as(
            "SELECT m.phase, d.target_node_id, m.error_message \
             FROM migrations m JOIN vm_desired_state d ON d.vm_id = m.vm_id \
             WHERE m.migration_id = 'mig-finalize-fail'",
        )
        .fetch_one(&test_db.pool)
        .await
        .expect("read migration");
        assert_eq!(phase, "Completed");
        assert_eq!(
            target, "node-b",
            "placement must still move when only the resume failed"
        );
        assert_eq!(
            error.as_deref(),
            Some("resume_vm failed: agent unreachable"),
            "the operator must see why the destination is still paused"
        );
        assert_eq!(state.phase, MigrationPhase::Completed);
    }

    /// An operator cancel of a fresh terminal `Failed`/`RolledBack` row queues
    /// the detached-task cancel even when restart recovery did not run.
    /// `Completed` stays a true no-op.
    #[tokio::test]
    async fn operator_cancel_of_terminal_rows_queues_only_failure_paths() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_migration_row(&test_db.pool, "cancel-failed", "Failed", -10).await;
        seed_migration_row(&test_db.pool, "cancel-rolled", "RolledBack", -10).await;
        seed_migration_row(&test_db.pool, "cancel-completed", "Completed", -10).await;

        for id in [
            "mig-cancel-failed",
            "mig-cancel-rolled",
            "mig-cancel-completed",
        ] {
            assert_eq!(
                request_migration_cancel(&test_db.pool, id)
                    .await
                    .expect("cancel terminal row"),
                CancelMigrationOutcome::AlreadyTerminal
            );
        }

        for (id, expected) in [
            ("mig-cancel-failed", 1),
            ("mig-cancel-rolled", 1),
            ("mig-cancel-completed", 0),
        ] {
            let pending: i64 = sqlx::query_scalar(
                "SELECT agent_cancel_pending FROM migrations WHERE migration_id = ?",
            )
            .bind(id)
            .fetch_one(&test_db.pool)
            .await
            .expect("read agent cancel pending");
            assert_eq!(pending, expected, "unexpected queueing for {id}");
        }
    }

    /// If the migration reaches a terminal failure between the operator
    /// cancel's phase read and its flag update, the cancel is still queued for
    /// the detached agent task. A regression that only returned
    /// `AlreadyTerminal` would strand the task.
    #[tokio::test]
    async fn operator_cancel_losing_to_terminal_transition_still_queues_agent_cancel() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_migration_row(&test_db.pool, "cancel-race", "ConvergingDisk", -10).await;

        // Make the row terminal at the exact moment the cancel tries to set
        // `cancel_requested_at`, then ignore that flag write (the same
        // RAISE(IGNORE) pattern as `simulate_progress_race`).
        sqlx::query(
            r#"CREATE TRIGGER simulate_terminal_cancel_race
               BEFORE UPDATE OF cancel_requested_at ON migrations
               WHEN OLD.migration_id = 'mig-cancel-race'
               BEGIN
                   UPDATE migrations
                      SET phase = 'Failed',
                          completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                    WHERE migration_id = OLD.migration_id;
                   SELECT RAISE(IGNORE);
               END"#,
        )
        .execute(&test_db.pool)
        .await
        .expect("create terminal-race trigger");

        assert_eq!(
            request_migration_cancel(&test_db.pool, "mig-cancel-race")
                .await
                .expect("cancel race"),
            CancelMigrationOutcome::AlreadyTerminal
        );

        let (phase, pending, confirmed): (String, i64, Option<String>) = sqlx::query_as(
            "SELECT phase, agent_cancel_pending, agent_cancel_confirmed_at \
             FROM migrations WHERE migration_id = 'mig-cancel-race'",
        )
        .fetch_one(&test_db.pool)
        .await
        .expect("read raced row");
        assert_eq!(phase, "Failed");
        assert_eq!(
            pending, 1,
            "losing the race to a terminal transition must still queue the agent cancel"
        );
        assert!(confirmed.is_none(), "queueing is not a confirmation");
    }

    /// A terminal phase reported by the agent itself also ends control-plane
    /// ownership, so `Failed`/`RolledBack` must queue the cancel and
    /// `Completed` must clear any stale marker.
    #[tokio::test]
    async fn agent_reported_terminal_progress_queues_agent_cancel() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_migration_row(&test_db.pool, "reported-failed", "MemoryMigration", -10).await;
        seed_migration_row(&test_db.pool, "reported-completed", "MemoryMigration", -10).await;
        // A stale marker from an earlier cancel must be cleared by a
        // Completed report; seed it so the assertion below is not vacuous.
        sqlx::query(
            "UPDATE migrations SET agent_cancel_pending = 1 \
             WHERE migration_id = 'mig-reported-completed'",
        )
        .execute(&test_db.pool)
        .await
        .expect("seed stale pending marker");

        update_migration_progress(
            &test_db.pool,
            "node-a",
            "vm-reported-failed",
            "op-reported-failed",
            proto::MigrationPhase::Failed as i32,
            1,
            2,
            0,
            0,
        )
        .await
        .expect("agent-reported failure");
        update_migration_progress(
            &test_db.pool,
            "node-a",
            "vm-reported-completed",
            "op-reported-completed",
            proto::MigrationPhase::Completed as i32,
            1,
            2,
            0,
            0,
        )
        .await
        .expect("agent-reported completion");

        for (id, expected) in [("mig-reported-failed", 1), ("mig-reported-completed", 0)] {
            let pending: i64 = sqlx::query_scalar(
                "SELECT agent_cancel_pending FROM migrations WHERE migration_id = ?",
            )
            .bind(id)
            .fetch_one(&test_db.pool)
            .await
            .expect("read agent cancel pending");
            assert_eq!(pending, expected, "unexpected queueing for {id}");
        }
    }

    /// A `Failed`/`RolledBack` transition ends control-plane ownership while
    /// the agent may still hold the detached task, so it queues a cancel.
    /// `Completed` does not: its task already finished.
    #[tokio::test]
    async fn terminal_transition_queues_agent_cancel_only_for_failure_paths() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_migration_row(&test_db.pool, "failed", "MemoryMigration", -10).await;
        seed_migration_row(&test_db.pool, "rolled", "PreCopyDisk", -10).await;
        seed_migration_row(&test_db.pool, "completed", "MemoryMigration", -10).await;
        // A stale marker from an earlier cancel must be cleared by the
        // Completed transition; seed it so the assertion below is not vacuous.
        sqlx::query(
            "UPDATE migrations SET agent_cancel_pending = 1 \
             WHERE migration_id = 'mig-completed'",
        )
        .execute(&test_db.pool)
        .await
        .expect("seed stale pending marker");

        update_migration_phase(&test_db.pool, "mig-failed", MigrationPhase::Failed)
            .await
            .expect("fail transition");
        update_migration_phase(&test_db.pool, "mig-rolled", MigrationPhase::RolledBack)
            .await
            .expect("rollback transition");
        update_migration_phase(&test_db.pool, "mig-completed", MigrationPhase::Completed)
            .await
            .expect("complete transition");

        for (id, expected) in [("mig-failed", 1), ("mig-rolled", 1), ("mig-completed", 0)] {
            let pending: i64 = sqlx::query_scalar(
                "SELECT agent_cancel_pending FROM migrations WHERE migration_id = ?",
            )
            .bind(id)
            .fetch_one(&test_db.pool)
            .await
            .expect("read agent cancel pending");
            assert_eq!(
                pending, expected,
                "unexpected agent cancel queueing for {id}"
            );
        }
    }

    /// Unknown or future non-terminal phases fail closed: `Failed`, original
    /// phase preserved, no automatic source resume.
    #[tokio::test]
    async fn restart_recovery_fails_closed_on_unknown_non_terminal_phase() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_migration_row(&test_db.pool, "future", "SomeFuturePhase", -10).await;

        let report = MigrationRegistry::new(test_db.pool.clone())
            .recover_after_restart()
            .await
            .expect("restart recovery should succeed");
        assert_eq!(report.reconciled.len(), 1);

        let row = recovered_row(&test_db.pool, "mig-future").await;
        assert_eq!(row.phase, "Failed");
        assert_eq!(
            row.interrupted_from_phase.as_deref(),
            Some("SomeFuturePhase")
        );
        assert_eq!(
            row.reaper_resume_state, None,
            "an unrecognized phase must not trigger an automatic source resume"
        );
    }

    /// A progress writer that keeps moving the row makes every guarded update
    /// lose. Recovery must exhaust its retry budget, re-read and re-plan each
    /// time, then leave the row non-terminal, record only the observation
    /// marker, and report it unresolved.
    #[tokio::test]
    async fn restart_recovery_exhausts_retry_budget_and_marks_row_unresolved() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_migration_row(&test_db.pool, "racing", "ConvergingDisk", -10).await;

        // Simulate a competing progress writer: every attempt to terminalize
        // the row advances its phase and is ignored, so the guarded UPDATE
        // affects zero rows and recovery must re-read/re-plan.
        sqlx::query("CREATE TABLE reconcile_attempts (attempt INTEGER)")
            .execute(&test_db.pool)
            .await
            .expect("create attempt log");
        sqlx::query(
            r#"CREATE TRIGGER simulate_progress_race
               BEFORE UPDATE OF phase ON migrations
               WHEN OLD.migration_id = 'mig-racing'
               BEGIN
                   INSERT INTO reconcile_attempts(attempt) VALUES (NULL);
                   UPDATE migrations
                      SET phase = CASE OLD.phase
                          WHEN 'ConvergingDisk' THEN 'MemoryMigration'
                          WHEN 'MemoryMigration' THEN 'Paused'
                          ELSE 'ConvergingDisk'
                      END
                    WHERE migration_id = OLD.migration_id;
                   SELECT RAISE(IGNORE);
               END"#,
        )
        .execute(&test_db.pool)
        .await
        .expect("create race trigger");

        let repo = chv_controlplane_store::MigrationRepository::new(test_db.pool.clone());
        let row = repo.get("mig-racing").await.unwrap().expect("seeded row");
        let outcome = MigrationRegistry::new(test_db.pool.clone())
            .reconcile_row(row)
            .await
            .expect("racing recovery should complete");

        assert!(
            matches!(outcome, ReconcileRowOutcome::Unresolved),
            "a row that keeps changing must be reported unresolved"
        );
        let attempts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM reconcile_attempts")
            .fetch_one(&test_db.pool)
            .await
            .expect("read attempt count");
        assert_eq!(
            attempts, RESTART_RECOVERY_MAX_ATTEMPTS as i64,
            "recovery must use its full retry budget"
        );

        let row = repo.get("mig-racing").await.unwrap().expect("row remains");
        assert!(
            !chv_controlplane_store::is_terminal_phase(&row.phase),
            "recovery must never write a terminal phase while racing a writer: {}",
            row.phase
        );
        assert_eq!(row.phase, "ConvergingDisk");
        assert_eq!(
            row.interrupted_from_phase.as_deref(),
            Some("ConvergingDisk")
        );
        assert!(row.interrupted_at.is_some(), "observation marker missing");
        assert_eq!(row.completed_at, None);
        assert_eq!(row.error_message, None);
        assert_eq!(row.reaper_resume_state, None);

        let operation_status: String =
            sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = 'op-racing'")
                .fetch_one(&test_db.pool)
                .await
                .expect("read operation");
        assert_eq!(
            operation_status, "Running",
            "the parent operation must not be failed when the row was never terminalized"
        );
    }

    #[tokio::test]
    async fn progress_from_a_non_participant_node_is_denied_and_not_persisted() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_migration_for_progress(&test_db.pool, "ConvergingDisk").await;

        let result = update_migration_progress(
            &test_db.pool,
            "node-c",
            "vm-progress",
            "op-progress",
            proto::MigrationPhase::MemoryMigration as i32,
            1,
            2,
            3,
            4,
        )
        .await;

        assert!(matches!(result, Err(ChvError::AccessDenied { .. })));
        let (phase, round): (String, i32) = sqlx::query_as(
            "SELECT phase, convergence_round FROM migrations WHERE migration_id = 'mig-progress'",
        )
        .fetch_one(&test_db.pool)
        .await
        .expect("read migration");
        assert_eq!(phase, "ConvergingDisk");
        assert_eq!(round, 0, "a denied update must not mutate the row");
    }

    #[tokio::test]
    async fn progress_from_either_participant_is_accepted() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_migration_for_progress(&test_db.pool, "ConvergingDisk").await;

        for node in ["node-a", "node-b"] {
            update_migration_progress(
                &test_db.pool,
                node,
                "vm-progress",
                "op-progress",
                proto::MigrationPhase::ConvergingDisk as i32,
                10,
                20,
                1,
                5,
            )
            .await
            .expect("source and destination may both report progress");
        }

        let round: i32 = sqlx::query_scalar(
            "SELECT convergence_round FROM migrations WHERE migration_id = 'mig-progress'",
        )
        .fetch_one(&test_db.pool)
        .await
        .expect("read migration");
        assert_eq!(round, 1);
    }

    /// Seed a VM plus attached volumes (`volumes` + `volume_desired_state`).
    async fn seed_attached_volumes(pool: &StorePool, vm_id: &str, volumes: &[(&str, i64)]) {
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
            .bind(vm_id)
            .bind(vm_id)
            .execute(pool)
            .await
            .expect("insert vm");
        for (volume_id, capacity_bytes) in volumes {
            sqlx::query(
                "INSERT INTO volumes (volume_id, display_name, capacity_bytes) VALUES (?, ?, ?)",
            )
            .bind(volume_id)
            .bind(volume_id)
            .bind(capacity_bytes)
            .execute(pool)
            .await
            .expect("insert volume");
            sqlx::query(
                "INSERT INTO volume_desired_state \
                 (volume_id, desired_generation, attached_vm_id) VALUES (?, 1, ?)",
            )
            .bind(volume_id)
            .bind(vm_id)
            .execute(pool)
            .await
            .expect("insert volume desired state");
        }
    }

    fn migration_state_for(vm_id: &str) -> MigrationState {
        MigrationState {
            migration_id: "mig-authz".to_string(),
            operation_id: "op-authz".to_string(),
            vm_id: vm_id.to_string(),
            source_node_id: "node-a".to_string(),
            dest_node_id: "node-b".to_string(),
            phase: MigrationPhase::Pending,
            config: MigrationConfig::default(),
            bytes_transferred: 0,
            total_bytes: 0,
            convergence_round: 0,
            dirty_blocks_remaining: 0,
            expected_placement_generation: 0,
        }
    }

    const TEST_MIGRATION_SECRET: &[u8] = b"test-migration-signing-secret-0123456789abcdef";

    #[tokio::test]
    async fn migration_authorizations_fail_closed_when_volumes_exist_and_no_secret() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_attached_volumes(&test_db.pool, "vm-authz", &[("vol-1", 4096)]).await;
        let state = migration_state_for("vm-authz");

        let result = build_migration_volume_authorizations(
            &test_db.pool,
            &state,
            None,
            DEFAULT_MIGRATION_TOKEN_TTL,
            false,
        )
        .await;

        assert!(matches!(result, Err(ChvError::Unauthorized { .. })));
        let message = result.unwrap_err().to_string();
        assert!(message.contains("signing secret"), "{message}");
    }

    #[tokio::test]
    async fn migration_authorizations_diskless_vm_is_empty_even_without_secret() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-diskless', 'vm-diskless')")
            .execute(&test_db.pool)
            .await
            .expect("insert vm");
        let state = migration_state_for("vm-diskless");

        let result = build_migration_volume_authorizations(
            &test_db.pool,
            &state,
            None,
            DEFAULT_MIGRATION_TOKEN_TTL,
            false,
        )
        .await
        .expect("no destination volume means nothing to authorize");
        assert!(result.is_empty());
    }

    #[tokio::test]
    async fn migration_authorizations_insecure_mode_returns_empty_only_when_explicitly_allowed() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_attached_volumes(&test_db.pool, "vm-insecure", &[("vol-1", 4096)]).await;
        let state = migration_state_for("vm-insecure");

        let result = build_migration_volume_authorizations(
            &test_db.pool,
            &state,
            None,
            DEFAULT_MIGRATION_TOKEN_TTL,
            true,
        )
        .await
        .expect("explicit insecure opt-in returns no tokens");
        assert!(result.is_empty());
    }

    async fn minted_tokens_for(
        state: &MigrationState,
        ttl: Duration,
    ) -> Vec<proto::MigrationVolumeAuthorization> {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_attached_volumes(
            &test_db.pool,
            &state.vm_id,
            &[("vol-a", 4096), ("vol-b", 8192)],
        )
        .await;
        build_migration_volume_authorizations(
            &test_db.pool,
            state,
            Some(TEST_MIGRATION_SECRET),
            ttl,
            false,
        )
        .await
        .expect("secret is configured")
    }

    #[tokio::test]
    async fn migration_authorizations_bind_each_volume_and_normalize_zero_ttl() {
        let state = migration_state_for("vm-tokens");
        let tokens = minted_tokens_for(&state, Duration::ZERO).await;
        assert_eq!(tokens.len(), 2, "one token per attached volume");
        assert_eq!(tokens[0].volume_id, "vol-a");
        assert_eq!(tokens[1].volume_id, "vol-b");

        let first = MigrationTokenCodec::decode_claims_unverified(&tokens[0].token).unwrap();
        let second = MigrationTokenCodec::decode_claims_unverified(&tokens[1].token).unwrap();
        assert_eq!(first.source_node, state.source_node_id);
        assert_eq!(first.destination_node, state.dest_node_id);
        assert_eq!(first.volume_id, "vol-a");
        assert_eq!(first.size_bytes, 4096);
        assert_eq!(second.volume_id, "vol-b");
        assert_eq!(second.size_bytes, 8192);
        assert_ne!(
            first.nonce, second.nonce,
            "each volume gets an independent single-use nonce"
        );
        assert_eq!(
            first.expires_at_unix_ms - first.issued_at_unix_ms,
            DEFAULT_MIGRATION_TOKEN_TTL.as_millis() as i64,
            "token_ttl_seconds = 0 must normalize to the 300 s default"
        );
    }

    #[tokio::test]
    async fn migration_authorizations_clamp_overlong_ttl_to_900_seconds() {
        let state = migration_state_for("vm-long-ttl");
        let tokens = minted_tokens_for(&state, Duration::from_secs(86_400)).await;
        let claims = MigrationTokenCodec::decode_claims_unverified(&tokens[0].token).unwrap();
        assert_eq!(
            claims.expires_at_unix_ms - claims.issued_at_unix_ms,
            MAX_MIGRATION_TOKEN_TTL.as_millis() as i64
        );
    }

    #[tokio::test]
    async fn migration_authorizations_reject_negative_capacity() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_attached_volumes(&test_db.pool, "vm-negative", &[("vol-negative", -1)]).await;
        let state = migration_state_for("vm-negative");

        let result = build_migration_volume_authorizations(
            &test_db.pool,
            &state,
            Some(TEST_MIGRATION_SECRET),
            DEFAULT_MIGRATION_TOKEN_TTL,
            false,
        )
        .await;

        assert!(matches!(result, Err(ChvError::Internal { .. })));
        let message = result.unwrap_err().to_string();
        assert!(message.contains("negative capacity"), "{message}");
        assert!(message.contains("vol-negative"), "{message}");
    }

    #[tokio::test]
    async fn late_progress_cannot_resurrect_a_terminal_migration() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_migration_for_progress(&test_db.pool, "Failed").await;

        // A queued non-terminal report arrives after the reaper failed the
        // row: it must be acknowledged (so the agent drops it) but ignored.
        update_migration_progress(
            &test_db.pool,
            "node-a",
            "vm-progress",
            "op-progress",
            proto::MigrationPhase::ConvergingDisk as i32,
            1,
            2,
            9,
            9,
        )
        .await
        .expect("a late report is dropped, not retried forever");

        let (phase, round): (String, i32) = sqlx::query_as(
            "SELECT phase, convergence_round FROM migrations WHERE migration_id = 'mig-progress'",
        )
        .fetch_one(&test_db.pool)
        .await
        .expect("read migration");
        assert_eq!(phase, "Failed");
        assert_eq!(round, 0);
    }

    /// A `Completed` report that loses to a terminal `Failed` state means the
    /// detached agent finished the transfer after the control plane gave up:
    /// the VM may live on the destination, so automatic source resume must be
    /// blocked for operator review.
    #[tokio::test]
    async fn late_completed_blocks_automatic_source_resume() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        seed_migration_for_progress(&test_db.pool, "Failed").await;
        sqlx::query(
            "UPDATE migrations SET reaper_resume_state = 'pending' \
             WHERE migration_id = 'mig-progress'",
        )
        .execute(&test_db.pool)
        .await
        .expect("seed pending resume");

        update_migration_progress(
            &test_db.pool,
            "node-a",
            "vm-progress",
            "op-progress",
            proto::MigrationPhase::Completed as i32,
            0,
            0,
            0,
            0,
        )
        .await
        .expect("a late Completed report is acknowledged and dropped");

        let (phase, resume_state): (String, Option<String>) = sqlx::query_as(
            "SELECT phase, reaper_resume_state FROM migrations WHERE migration_id = 'mig-progress'",
        )
        .fetch_one(&test_db.pool)
        .await
        .expect("read migration");
        assert_eq!(phase, "Failed", "the terminal phase must not change");
        assert_eq!(
            resume_state.as_deref(),
            Some("blocked"),
            "a late Completed report must block automatic source resume"
        );
    }
    // E09: shared-storage progress translation. The agent's `Completed` is
    // the cutover report, not control-plane completion, and a post-send
    // failure must never become resume-eligible.
    #[test]
    fn shared_progress_maps_reports_onto_the_shared_phase_machine() {
        use SharedProgressDecision::{Apply, Drop};

        assert_eq!(
            shared_progress_decision("MemoryMigration", "Transferring", true),
            Apply {
                phase: "Transferring",
                terminal: SharedTerminal::None
            }
        );
        assert_eq!(
            shared_progress_decision("MemoryMigration", "Prepared", true),
            Apply {
                phase: "Transferring",
                terminal: SharedTerminal::None
            }
        );
        assert_eq!(
            shared_progress_decision("Completed", "Transferring", true),
            Apply {
                phase: "Cutover",
                terminal: SharedTerminal::None
            }
        );
        assert_eq!(
            shared_progress_decision("Completed", "Cutover", true),
            Drop,
            "a late Completed must not regress or terminalise the row"
        );
        assert_eq!(
            shared_progress_decision("Completed", "Activating", true),
            Drop,
            "completion is control-plane-owned after activation starts"
        );
        assert_eq!(
            shared_progress_decision("MemoryMigration", "Cutover", true),
            Drop,
            "a transfer report must not regress a cut-over row"
        );
        assert_eq!(
            shared_progress_decision("Failed", "Transferring", true),
            Apply {
                phase: "NeedsAttention",
                terminal: SharedTerminal::NeedsAttention
            }
        );
        assert_eq!(
            shared_progress_decision("RolledBack", "Cutover", true),
            Apply {
                phase: "NeedsAttention",
                terminal: SharedTerminal::NeedsAttention
            },
            "post-send failures are ambiguous regardless of the stored phase"
        );
        assert_eq!(
            shared_progress_decision("Failed", "Transferring", false),
            Apply {
                phase: "Failed",
                terminal: SharedTerminal::AgentCancel
            }
        );
        assert_eq!(
            shared_progress_decision("RolledBack", "Prepared", false),
            Apply {
                phase: "RolledBack",
                terminal: SharedTerminal::AgentCancel
            }
        );
    }

    async fn seed_shared_migration(
        pool: &StorePool,
        suffix: &str,
        phase: &str,
        post_send: bool,
    ) -> (String, String, String) {
        let migration_id = format!("mig-{suffix}");
        let operation_id = format!("op-{suffix}");
        let vm_id = format!("vm-{suffix}");
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
            .bind(&vm_id)
            .bind(&vm_id)
            .execute(pool)
            .await
            .expect("insert vm");
        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_at)
               VALUES (?, ?, 'vm', ?, 'Migrate', 'Running',
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"#,
        )
        .bind(&operation_id)
        .bind(format!("idem-{suffix}"))
        .bind(&vm_id)
        .execute(pool)
        .await
        .expect("insert operation");
        sqlx::query(
            r#"INSERT INTO migrations
                   (migration_id, operation_id, vm_id, source_node_id,
                    destination_node_id, phase, mode, send_invoked_at)
               VALUES (?, ?, ?, 'node-a', 'node-b', ?, 'shared_storage_memory', ?)"#,
        )
        .bind(&migration_id)
        .bind(&operation_id)
        .bind(&vm_id)
        .bind(phase)
        .bind(post_send.then_some("2026-12-11T00:00:00Z"))
        .execute(pool)
        .await
        .expect("insert migration");
        (migration_id, operation_id, vm_id)
    }

    #[tokio::test]
    async fn shared_completed_report_becomes_cutover_not_completed() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let (migration_id, operation_id, vm_id) =
            seed_shared_migration(&test_db.pool, "shared-completed", "Transferring", true).await;

        update_migration_progress(
            &test_db.pool,
            "node-a",
            &vm_id,
            &operation_id,
            proto::MigrationPhase::Completed as i32,
            4096,
            8192,
            0,
            0,
        )
        .await
        .expect("shared Completed is acknowledged");

        let (phase, completed_at, cancel): (String, Option<String>, i64) = sqlx::query_as(
            "SELECT phase, completed_at, agent_cancel_pending FROM migrations WHERE migration_id = ?",
        )
        .bind(&migration_id)
        .fetch_one(&test_db.pool)
        .await
        .expect("read migration");
        assert_eq!(phase, "Cutover");
        assert!(
            completed_at.is_none(),
            "the control plane completes only after activation"
        );
        assert_eq!(cancel, 0, "a cutover report must not queue an agent cancel");
    }

    #[tokio::test]
    async fn shared_source_post_send_failure_waits_for_the_destination_verdict() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let (migration_id, operation_id, vm_id) =
            seed_shared_migration(&test_db.pool, "shared-post-fail", "Transferring", true).await;

        // Cloud Hypervisor exits the source VMM after a successful send, so
        // the source probe can lose the API channel and report `Failed` for a
        // transfer the destination completed (E09-lab run 8). The destination
        // is the authority; hold the row instead of terminalising it.
        update_migration_progress(
            &test_db.pool,
            "node-a",
            &vm_id,
            &operation_id,
            proto::MigrationPhase::Failed as i32,
            0,
            0,
            0,
            0,
        )
        .await
        .expect("an unverified source failure is acknowledged");

        let (phase, completed_at, cancel, error): (String, Option<String>, i64, Option<String>) =
            sqlx::query_as(
                "SELECT phase, completed_at, agent_cancel_pending, error_message \
                 FROM migrations WHERE migration_id = ?",
            )
            .bind(&migration_id)
            .fetch_one(&test_db.pool)
            .await
            .expect("read migration");
        assert_eq!(
            phase, "Transferring",
            "the destination's report still decides the outcome"
        );
        assert!(
            completed_at.is_none(),
            "the row is not terminal before the destination answers"
        );
        assert_eq!(
            cancel, 0,
            "the possibly-live receiver must never be cancelled"
        );
        assert!(
            error.is_none(),
            "an unverified source failure is not a recorded reason yet"
        );
    }

    #[tokio::test]
    async fn shared_source_failure_then_destination_completed_reaches_cutover() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let (migration_id, operation_id, vm_id) =
            seed_shared_migration(&test_db.pool, "shared-fail-then-done", "Transferring", true)
                .await;

        update_migration_progress(
            &test_db.pool,
            "node-a",
            &vm_id,
            &operation_id,
            proto::MigrationPhase::Failed as i32,
            0,
            0,
            0,
            0,
        )
        .await
        .expect("source failure is held");

        update_migration_progress(
            &test_db.pool,
            "node-b",
            &vm_id,
            &operation_id,
            proto::MigrationPhase::Completed as i32,
            4096,
            8192,
            0,
            0,
        )
        .await
        .expect("the destination's completion is authoritative");

        let (phase, error): (String, Option<String>) =
            sqlx::query_as("SELECT phase, error_message FROM migrations WHERE migration_id = ?")
                .bind(&migration_id)
                .fetch_one(&test_db.pool)
                .await
                .expect("read migration");
        assert_eq!(phase, "Cutover");
        assert!(error.is_none(), "a completed handoff records no failure");
    }

    #[tokio::test]
    async fn shared_destination_post_send_failure_becomes_needs_attention_without_cancel() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let (migration_id, operation_id, vm_id) =
            seed_shared_migration(&test_db.pool, "shared-dest-fail", "Transferring", true).await;

        update_migration_progress(
            &test_db.pool,
            "node-b",
            &vm_id,
            &operation_id,
            proto::MigrationPhase::Failed as i32,
            0,
            0,
            0,
            0,
        )
        .await
        .expect("post-send destination failure is acknowledged");

        let (phase, completed_at, cancel, error): (String, Option<String>, i64, Option<String>) =
            sqlx::query_as(
                "SELECT phase, completed_at, agent_cancel_pending, error_message \
                 FROM migrations WHERE migration_id = ?",
            )
            .bind(&migration_id)
            .fetch_one(&test_db.pool)
            .await
            .expect("read migration");
        assert_eq!(phase, "NeedsAttention");
        assert!(
            completed_at.is_some(),
            "the terminal instant must be recorded"
        );
        assert_eq!(
            cancel, 0,
            "the possibly-live receiver must never be agent-cancelled"
        );
        let error = error.expect("NeedsAttention must explain itself");
        assert!(
            error.starts_with("MIGRATION_OUTCOME_UNVERIFIED") && error.contains("destination"),
            "unexpected reason: {error}"
        );
    }

    #[tokio::test]
    async fn shared_pre_send_failure_stays_resume_eligible() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let (migration_id, operation_id, vm_id) =
            seed_shared_migration(&test_db.pool, "shared-pre-fail", "Prepared", false).await;

        update_migration_progress(
            &test_db.pool,
            "node-a",
            &vm_id,
            &operation_id,
            proto::MigrationPhase::RolledBack as i32,
            0,
            0,
            0,
            0,
        )
        .await
        .expect("pre-send rollback is acknowledged");

        let (phase, cancel): (String, i64) = sqlx::query_as(
            "SELECT phase, agent_cancel_pending FROM migrations WHERE migration_id = ?",
        )
        .bind(&migration_id)
        .fetch_one(&test_db.pool)
        .await
        .expect("read migration");
        assert_eq!(phase, "RolledBack");
        assert_eq!(
            cancel, 1,
            "a pre-send failure still cancels both detached agent tasks"
        );
    }

    #[tokio::test]
    async fn shared_late_completed_does_not_regress_an_activating_row() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let (migration_id, operation_id, vm_id) =
            seed_shared_migration(&test_db.pool, "shared-activating", "Activating", true).await;

        update_migration_progress(
            &test_db.pool,
            "node-b",
            &vm_id,
            &operation_id,
            proto::MigrationPhase::Completed as i32,
            1,
            2,
            0,
            0,
        )
        .await
        .expect("a late report is acknowledged and dropped");

        let (phase, bytes): (String, i64) = sqlx::query_as(
            "SELECT phase, bytes_transferred FROM migrations WHERE migration_id = ?",
        )
        .bind(&migration_id)
        .fetch_one(&test_db.pool)
        .await
        .expect("read migration");
        assert_eq!(phase, "Activating");
        assert_eq!(bytes, 0, "a dropped report must not mutate the row");
    }
    // ---------------------------------------------------------------------------
    // P7-5 Core migration recovery/cancel/progress/completion lane tests.
    // ---------------------------------------------------------------------------

    async fn seed_core_migration_row_for_tests(
        pool: &StorePool,
        vm_id: &str,
        phase: &str,
    ) -> MigrationRecord {
        let fixture = crate::migration_core::tests::core_migration_test_row(vm_id);
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
            .bind(vm_id)
            .bind(vm_id)
            .execute(pool)
            .await
            .expect("insert core vm");
        sqlx::query(
            r#"INSERT INTO operations
               (operation_id, idempotency_key, resource_kind, resource_id,
                operation_type, status, desired_generation, requested_at)
           VALUES (?, ?, 'vm', ?, 'MigrateVm', 'Running', 9000,
                   strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"#,
        )
        .bind(&fixture.operation_id)
        .bind(format!("idem-{vm_id}"))
        .bind(vm_id)
        .execute(pool)
        .await
        .expect("insert core operation");

        let repo = MigrationRepository::new(pool.clone());
        repo.create_core_migration(&chv_controlplane_store::NewCoreMigration {
            migration_id: &fixture.migration_id,
            operation_id: &fixture.operation_id,
            vm_id,
            source_node_id: &fixture.source_node_id,
            destination_node_id: &fixture.destination_node_id,
            source_expected_vm_version: fixture.source_expected_vm_version.unwrap() as u64,
            destination_expected_vm_version: fixture.destination_expected_vm_version.unwrap()
                as u64,
            placement_generation: fixture.core_placement_generation.unwrap() as u64,
            handoff_epoch: fixture.core_handoff_epoch.unwrap() as u64,
            source_core_operation_id: fixture.source_core_operation_id.as_deref().unwrap(),
            destination_core_operation_id: fixture
                .destination_core_operation_id
                .as_deref()
                .unwrap(),
            cancel_source_core_operation_id: fixture
                .cancel_source_core_operation_id
                .as_deref()
                .unwrap(),
            cancel_destination_core_operation_id: fixture
                .cancel_destination_core_operation_id
                .as_deref()
                .unwrap(),
            source_observed_at_ms: fixture.source_observed_at_ms.unwrap(),
            destination_observed_at_ms: fixture.destination_observed_at_ms.unwrap(),
            preflight_report_json: fixture.preflight_report_json.as_deref(),
        })
        .await
        .expect("insert core migration");
        if phase != "PreflightPassed" {
            sqlx::query("UPDATE migrations SET phase = ? WHERE migration_id = ?")
                .bind(phase)
                .bind(&fixture.migration_id)
                .execute(pool)
                .await
                .expect("set core phase");
        }
        repo.get(&fixture.migration_id)
            .await
            .expect("read core migration")
            .expect("core migration exists")
    }

    #[tokio::test]
    async fn core_rows_are_deferred_by_restart_recovery_and_never_reconciled_as_legacy() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let seeded =
            seed_core_migration_row_for_tests(&test_db.pool, "vm-core-restart", "Prepared").await;
        // Make the Core row stale so recovery must refresh its liveness in the
        // same transaction as the operation requeue, otherwise an immediate
        // reaper scan would see a just-recovered row as stalled.
        sqlx::query(
            "UPDATE migrations SET updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-3600 seconds') \
             WHERE migration_id = ?",
        )
        .bind(&seeded.migration_id)
        .execute(&test_db.pool)
        .await
        .unwrap();
        let row = MigrationRepository::new(test_db.pool.clone())
            .get(&seeded.migration_id)
            .await
            .unwrap()
            .unwrap();
        let legacy_id = seed_migration_row(&test_db.pool, "legacy-restart", "ConvergingDisk", -10)
            .await
            .0;

        let registry = MigrationRegistry::new(test_db.pool.clone());
        let report = registry
            .recover_after_restart()
            .await
            .expect("restart recovery");
        assert_eq!(report.deferred_core, 1);
        assert_eq!(report.requeued_core, 1);
        assert_eq!(report.reconciled.len(), 1);
        assert_eq!(report.reconciled[0].migration_id, legacy_id);
        assert!(!report.is_empty());

        let after = MigrationRepository::new(test_db.pool.clone())
            .get(&row.migration_id)
            .await
            .unwrap()
            .unwrap();
        let mut expected = row.clone();
        expected.updated_at = after.updated_at.clone();
        assert_eq!(
            after, expected,
            "Core row fences/report/markers must remain untouched for idempotent Core recovery"
        );
        assert!(
            after.updated_at > row.updated_at,
            "requeue must refresh the stale Core migration freshness ({} -> {})",
            row.updated_at,
            after.updated_at
        );
        let (status, error_code, retry_count, next_retry_at, updated_by): (
            String,
            Option<String>,
            i64,
            Option<String>,
            Option<String>,
        ) = sqlx::query_as(
            "SELECT status, error_code, retry_count, next_retry_at, updated_by \
             FROM operations WHERE operation_id = ?",
        )
        .bind(&row.operation_id)
        .fetch_one(&test_db.pool)
        .await
        .unwrap();
        assert_eq!(
            status, "Accepted",
            "Core parent operation must be requeued for the orchestrator claim path"
        );
        assert_eq!(error_code, None);
        assert_eq!(retry_count, 0, "requeue must not consume retry accounting");
        assert_eq!(next_retry_at, None);
        assert_eq!(updated_by.as_deref(), Some("migration_registry"));
        // Every Core fence remains intact.
        let fences: (String, i64, i64, i64, i64) = sqlx::query_as(
            "SELECT migration_lane, source_expected_vm_version, destination_expected_vm_version, \
                core_placement_generation, core_handoff_epoch \
           FROM migrations WHERE migration_id = ?",
        )
        .bind(&row.migration_id)
        .fetch_one(&test_db.pool)
        .await
        .unwrap();
        assert_eq!(fences.0, "core");
        assert_eq!(fences.1, 11);
        assert_eq!(fences.2, 1);
        assert_eq!(fences.3, 7);
        assert_eq!(fences.4, 8);

        let second = MigrationRegistry::new(test_db.pool.clone())
            .recover_after_restart()
            .await
            .unwrap();
        assert_eq!(
            second.deferred_core, 1,
            "Core row stays deferred across restart"
        );
        assert_eq!(
            second.requeued_core, 0,
            "an already-Accepted Core operation must not be requeued again"
        );
        assert_eq!(second.reconciled.len(), 0);
        let (status_after, error_code_after): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind(&row.operation_id)
                .fetch_one(&test_db.pool)
                .await
                .unwrap();
        assert_eq!(status_after, "Accepted");
        assert_eq!(error_code_after, None);
    }

    #[tokio::test]
    async fn restart_recovery_requeues_only_running_core_migrate_vm_operations() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let pool = &test_db.pool;

        // Terminal Core rows whose parent MigrateVm operation was not finished
        // before the crash must still be claimable so the executor can either
        // converge the operation to Succeeded or fail it truthfully.
        let core_completed =
            seed_core_migration_row_for_tests(pool, "vm-core-recovery-completed", "Completed")
                .await;
        let core_failed =
            seed_core_migration_row_for_tests(pool, "vm-core-recovery-failed", "Failed").await;

        // A legacy row (even terminal, with a Running MigrateVm parent) is
        // never selected by the Core requeue guard.
        sqlx::query(
            "INSERT INTO vms (vm_id, display_name) VALUES ('vm-legacy-done', 'vm-legacy-done')",
        )
        .execute(pool)
        .await
        .expect("insert legacy vm");
        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_at)
               VALUES ('MigrateVm-legacy-done', 'idem-legacy-done', 'vm', 'vm-legacy-done',
                       'MigrateVm', 'Running', strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"#,
        )
        .execute(pool)
        .await
        .expect("insert legacy operation");
        sqlx::query(
            r#"INSERT INTO migrations
                   (migration_id, operation_id, vm_id, source_node_id,
                    destination_node_id, phase, started_at, updated_at)
               VALUES ('mig-MigrateVm-legacy-done', 'MigrateVm-legacy-done', 'vm-legacy-done',
                       'node-a', 'node-b', 'Completed',
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-60 seconds'),
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"#,
        )
        .execute(pool)
        .await
        .expect("insert legacy migration");

        // An unknown-lane row fails closed: recovery neither reconciles it as
        // legacy nor requeues a Core operation for it, even when the parent
        // MigrateVm operation is Running and the row is non-terminal.
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-unknown-recovery', 'vm-unknown-recovery')")
            .execute(pool)
            .await
            .expect("insert unknown-lane vm");
        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_at)
               VALUES ('MigrateVm-unknown-recovery', 'idem-unknown-recovery', 'vm',
                       'vm-unknown-recovery', 'MigrateVm', 'Running',
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"#,
        )
        .execute(pool)
        .await
        .expect("insert unknown-lane operation");
        let mut conn = pool.acquire().await.expect("acquire SQLite connection");
        sqlx::query("PRAGMA ignore_check_constraints = ON")
            .execute(&mut *conn)
            .await
            .expect("disable CHECK constraints for raw unknown-lane row");
        sqlx::query(
            r#"INSERT INTO migrations
                   (migration_id, operation_id, vm_id, source_node_id,
                    destination_node_id, phase, started_at, updated_at,
                    migration_lane)
               VALUES ('mig-MigrateVm-unknown-recovery', 'MigrateVm-unknown-recovery',
                       'vm-unknown-recovery', 'node-a', 'node-b', 'Transferring',
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-60 seconds'),
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), 'mystery')"#,
        )
        .execute(&mut *conn)
        .await
        .expect("insert raw unknown-lane migration");
        sqlx::query("PRAGMA ignore_check_constraints = OFF")
            .execute(&mut *conn)
            .await
            .expect("restore CHECK constraints after raw unknown-lane row");
        drop(conn);

        let legacy_before = MigrationRepository::new(pool.clone())
            .get("mig-MigrateVm-legacy-done")
            .await
            .unwrap()
            .expect("legacy row");
        let unknown_before = MigrationRepository::new(pool.clone())
            .get("mig-MigrateVm-unknown-recovery")
            .await
            .unwrap()
            .expect("unknown-lane row");

        let report = MigrationRegistry::new(pool.clone())
            .recover_after_restart()
            .await
            .expect("restart recovery");
        assert_eq!(report.requeued_core, 2);
        assert_eq!(report.deferred_core, 0);
        assert_eq!(report.unresolved, 1);

        for row in [&core_completed, &core_failed] {
            let status: String =
                sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
                    .bind(&row.operation_id)
                    .fetch_one(pool)
                    .await
                    .unwrap();
            assert_eq!(status, "Accepted", "{}", row.operation_id);
        }
        for (operation_id, expected_status) in [
            ("MigrateVm-legacy-done", "Running"),
            ("MigrateVm-unknown-recovery", "Running"),
        ] {
            let status: String =
                sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
                    .bind(operation_id)
                    .fetch_one(pool)
                    .await
                    .unwrap();
            assert_eq!(
                status, expected_status,
                "non-Core row must not be requeued: {operation_id}"
            );
        }
        assert_eq!(
            MigrationRepository::new(pool.clone())
                .get("mig-MigrateVm-legacy-done")
                .await
                .unwrap()
                .expect("legacy row after recovery"),
            legacy_before
        );
        assert_eq!(
            MigrationRepository::new(pool.clone())
                .get("mig-MigrateVm-unknown-recovery")
                .await
                .unwrap()
                .expect("unknown-lane row after recovery"),
            unknown_before
        );

        let second = MigrationRegistry::new(pool.clone())
            .recover_after_restart()
            .await
            .expect("second restart recovery");
        assert_eq!(second.requeued_core, 0);
        assert_eq!(second.unresolved, 1);
    }

    #[tokio::test]
    async fn core_cancel_is_requested_pre_send_and_parks_post_boundary_without_legacy_queue() {
        for (label, phase, send_at, receiver_at, expected_state) in [
            ("pre-send", "Prepared", None, None, "requested"),
            (
                "post-send",
                "Transferring",
                Some("2026-12-25T00:00:01Z"),
                None,
                "needs_attention",
            ),
            (
                "receiver-ready",
                "Prepared",
                None,
                Some("2026-12-25T00:00:01Z"),
                "needs_attention",
            ),
            ("cutover", "Cutover", None, None, "needs_attention"),
            ("activating", "Activating", None, None, "needs_attention"),
        ] {
            let test_db = chv_controlplane_store::test_util::TestDb::new().await;
            let row = seed_core_migration_row_for_tests(
                &test_db.pool,
                &format!("vm-core-cancel-{label}"),
                phase,
            )
            .await;
            if send_at.is_some() || receiver_at.is_some() {
                sqlx::query(
                    "UPDATE migrations SET send_invoked_at = ?, destination_receiver_ready_at = ? \
                 WHERE migration_id = ?",
                )
                .bind(send_at)
                .bind(receiver_at)
                .bind(&row.migration_id)
                .execute(&test_db.pool)
                .await
                .unwrap();
            }
            assert_eq!(
                request_migration_cancel(&test_db.pool, &row.migration_id)
                    .await
                    .unwrap(),
                CancelMigrationOutcome::Requested,
                "{label}"
            );
            let stored: (String, Option<String>, i64) = sqlx::query_as(
                "SELECT core_cancel_state, cancel_requested_at, agent_cancel_pending \
             FROM migrations WHERE migration_id = ?",
            )
            .bind(&row.migration_id)
            .fetch_one(&test_db.pool)
            .await
            .unwrap();
            assert_eq!(stored.0, expected_state, "{label}");
            assert!(stored.1.is_some(), "{label}");
            assert_eq!(
                stored.2, 0,
                "{label}: Core cancel must never queue legacy agent cancellation"
            );
            assert_eq!(
                request_migration_cancel(&test_db.pool, &row.migration_id)
                    .await
                    .unwrap(),
                CancelMigrationOutcome::AlreadyRequested,
                "{label}: repeated cancel must be idempotent"
            );
        }

        // Terminal Core rows are a no-op and never queue legacy cancellation.
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let row =
            seed_core_migration_row_for_tests(&test_db.pool, "vm-core-cancel-terminal", "Failed")
                .await;
        assert_eq!(
            request_migration_cancel(&test_db.pool, &row.migration_id)
                .await
                .unwrap(),
            CancelMigrationOutcome::AlreadyTerminal
        );
        let pending: i64 = sqlx::query_scalar(
            "SELECT agent_cancel_pending FROM migrations WHERE migration_id = ?",
        )
        .bind(&row.migration_id)
        .fetch_one(&test_db.pool)
        .await
        .unwrap();
        assert_eq!(pending, 0);
    }

    #[tokio::test]
    async fn progress_reports_cannot_mutate_core_rows_while_legacy_shared_regression_stays_green() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let core =
            seed_core_migration_row_for_tests(&test_db.pool, "vm-core-progress", "Transferring")
                .await;
        update_migration_progress(
            &test_db.pool,
            "node-b",
            &core.vm_id,
            &core.operation_id,
            proto::MigrationPhase::Failed as i32,
            1,
            2,
            0,
            0,
        )
        .await
        .expect("legacy report for Core row is acknowledged and dropped");
        let after = MigrationRepository::new(test_db.pool.clone())
            .get(&core.migration_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            after, core,
            "Core row must remain governed by durable markers/strict observation"
        );

        // Explicit legacy shared regression: the unchanged legacy progress path
        // still translates reports for legacy rows.
        let (migration_id, operation_id, vm_id) =
            seed_shared_migration(&test_db.pool, "legacy-regression", "Transferring", true).await;
        update_migration_progress(
            &test_db.pool,
            "node-b",
            &vm_id,
            &operation_id,
            proto::MigrationPhase::Completed as i32,
            4096,
            8192,
            0,
            0,
        )
        .await
        .unwrap();
        let phase: String =
            sqlx::query_scalar("SELECT phase FROM migrations WHERE migration_id = ?")
                .bind(&migration_id)
                .fetch_one(&test_db.pool)
                .await
                .unwrap();
        assert_eq!(phase, "Cutover");
    }

    async fn seed_ready_core_completion(pool: &StorePool, vm_id: &str) -> MigrationRecord {
        let row = seed_core_migration_row_for_tests(pool, vm_id, "Activating").await;
        sqlx::query(
            "UPDATE migrations
                SET send_invoked_at = '2026-12-25T00:00:01Z',
                    destination_receiver_ready_at = '2026-12-25T00:00:01Z',
                    cutover_at = '2026-12-25T00:00:02Z',
                    destination_activation_observed_at = '2026-12-25T00:00:03Z',
                    destination_promoted_at = '2026-12-25T00:00:04Z'
              WHERE migration_id = ?",
        )
        .bind(&row.migration_id)
        .execute(pool)
        .await
        .unwrap();
        for node in ["node-a", "node-b"] {
            sqlx::query(
                "INSERT OR IGNORE INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)",
            )
            .bind(node)
            .bind(node)
            .bind(node)
            .execute(pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id) \
             VALUES (?, 1, 'node-a')",
        )
        .bind(vm_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("UPDATE vms SET node_id = 'node-a', placement_generation = ? WHERE vm_id = ?")
            .bind(row.core_placement_generation.unwrap())
            .bind(vm_id)
            .execute(pool)
            .await
            .unwrap();
        row
    }

    #[tokio::test]
    async fn core_completion_requires_all_markers_fences_and_matching_placement_generation() {
        // Success: atomic completion moves placement exactly once and requires
        // every durable Core proof.
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let row = seed_ready_core_completion(&test_db.pool, "vm-core-complete-ok").await;
        let mut state = migration_state_for("vm-core-complete-ok");
        state.migration_id = row.migration_id.clone();
        state.operation_id = row.operation_id.clone();
        state.dest_node_id = row.destination_node_id.clone();
        state.expected_placement_generation = row.core_placement_generation.unwrap() as u64;
        complete_migration_atomically(&test_db.pool, &mut state)
            .await
            .expect("valid Core completion");
        assert_eq!(state.phase, MigrationPhase::Completed);
        let (phase, node_id, generation, target): (String, String, i64, String) = sqlx::query_as(
            "SELECT m.phase, v.node_id, v.placement_generation, d.target_node_id \
           FROM migrations m JOIN vms v ON v.vm_id = m.vm_id \
           JOIN vm_desired_state d ON d.vm_id = m.vm_id WHERE m.migration_id = ?",
        )
        .bind(&row.migration_id)
        .fetch_one(&test_db.pool)
        .await
        .unwrap();
        assert_eq!(phase, "Completed");
        assert_eq!(node_id, "node-b");
        assert_eq!(target, "node-b");
        assert_eq!(generation, row.core_placement_generation.unwrap() + 1);

        // Each missing proof/cancel/fence condition refuses and rolls back.
        let mutations: [(&str, &'static str); 7] = [
        (
            "destination_receiver_ready_at = NULL",
            "UPDATE migrations SET destination_receiver_ready_at = NULL WHERE migration_id = ?",
        ),
        (
            "send_invoked_at = NULL",
            "UPDATE migrations SET send_invoked_at = NULL WHERE migration_id = ?",
        ),
        (
            "cutover_at = NULL",
            "UPDATE migrations SET cutover_at = NULL WHERE migration_id = ?",
        ),
        (
            "destination_activation_observed_at = NULL",
            "UPDATE migrations SET destination_activation_observed_at = NULL WHERE migration_id = ?",
        ),
        (
            "destination_promoted_at = NULL",
            "UPDATE migrations SET destination_promoted_at = NULL WHERE migration_id = ?",
        ),
        (
            "core_cancel_state = 'requested'",
            "UPDATE migrations SET core_cancel_state = 'requested' WHERE migration_id = ?",
        ),
        (
            "cancel_requested_at = '2026-12-25T00:00:05Z'",
            "UPDATE migrations SET cancel_requested_at = '2026-12-25T00:00:05Z' WHERE migration_id = ?",
        ),
    ];
        for (idx, (mutation, sql)) in mutations.into_iter().enumerate() {
            let test_db = chv_controlplane_store::test_util::TestDb::new().await;
            let vm_id = format!("vm-core-complete-refuse-{idx}");
            let row = seed_ready_core_completion(&test_db.pool, &vm_id).await;
            sqlx::query(sql)
                .bind(&row.migration_id)
                .execute(&test_db.pool)
                .await
                .unwrap();
            let mut state = migration_state_for(&vm_id);
            state.migration_id = row.migration_id.clone();
            state.operation_id = row.operation_id.clone();
            state.dest_node_id = row.destination_node_id.clone();
            state.expected_placement_generation = row.core_placement_generation.unwrap() as u64;
            let err = complete_migration_atomically(&test_db.pool, &mut state)
                .await
                .expect_err("incomplete Core proof must refuse completion");
            match err {
                ChvError::Precondition { code, .. } => {
                    assert_eq!(code, "MIGRATION_CORE_FENCE_MISMATCH", "{mutation}")
                }
                other => panic!("expected fence mismatch for {mutation}, got {other:?}"),
            }
            let (phase, node_id, target): (String, String, String) = sqlx::query_as(
                "SELECT m.phase, v.node_id, d.target_node_id \
               FROM migrations m JOIN vms v ON v.vm_id = m.vm_id \
               JOIN vm_desired_state d ON d.vm_id = m.vm_id WHERE m.migration_id = ?",
            )
            .bind(&row.migration_id)
            .fetch_one(&test_db.pool)
            .await
            .unwrap();
            assert_eq!(phase, "Activating", "{mutation}");
            assert_eq!(node_id, "node-a", "{mutation}");
            assert_eq!(target, "node-a", "{mutation}");
            assert_eq!(state.phase, MigrationPhase::Pending);
        }

        // Persisted placement fence mismatching the executor expectation refuses.
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let row = seed_ready_core_completion(&test_db.pool, "vm-core-complete-fence").await;
        let mut state = migration_state_for("vm-core-complete-fence");
        state.migration_id = row.migration_id.clone();
        state.operation_id = row.operation_id.clone();
        state.dest_node_id = row.destination_node_id.clone();
        state.expected_placement_generation = row.core_placement_generation.unwrap() as u64 + 1;
        let err = complete_migration_atomically(&test_db.pool, &mut state)
            .await
            .unwrap_err();
        assert!(
            matches!(err, ChvError::Precondition { code, .. } if code == "MIGRATION_CORE_FENCE_MISMATCH")
        );

        // A concurrent placement bump between the SQL guard and commit_placement_on
        // surfaces as StaleGeneration and rolls back the row update too.
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let row = seed_ready_core_completion(&test_db.pool, "vm-core-complete-stale").await;
        sqlx::query(
            "UPDATE vms SET placement_generation = placement_generation + 1 WHERE vm_id = ?",
        )
        .bind(&row.vm_id)
        .execute(&test_db.pool)
        .await
        .unwrap();
        let mut state = migration_state_for("vm-core-complete-stale");
        state.migration_id = row.migration_id.clone();
        state.operation_id = row.operation_id.clone();
        state.dest_node_id = row.destination_node_id.clone();
        state.expected_placement_generation = row.core_placement_generation.unwrap() as u64;
        let err = complete_migration_atomically(&test_db.pool, &mut state)
            .await
            .unwrap_err();
        assert!(
            matches!(err, ChvError::StaleGeneration { .. }),
            "got {err:?}"
        );
        let (phase, target): (String, String) = sqlx::query_as(
            "SELECT m.phase, d.target_node_id FROM migrations m \
         JOIN vm_desired_state d ON d.vm_id = m.vm_id WHERE m.migration_id = ?",
        )
        .bind(&row.migration_id)
        .fetch_one(&test_db.pool)
        .await
        .unwrap();
        assert_eq!(phase, "Activating");
        assert_eq!(target, "node-a");
    }

    #[tokio::test]
    async fn core_completion_converges_observed_state_in_global_generation_and_fences_stale_source()
    {
        for source_generation in [7000i64, 8000] {
            let test_db = chv_controlplane_store::test_util::TestDb::new().await;
            let vm_id = format!("vm-core-complete-observed-{source_generation}");
            let row = seed_ready_core_completion(&test_db.pool, &vm_id).await;
            let placement_generation = row.core_placement_generation.unwrap();
            assert_eq!(placement_generation, 7);
            let migration_generation: i64 = sqlx::query_scalar(
                "SELECT desired_generation FROM operations WHERE operation_id = ?",
            )
            .bind(&row.operation_id)
            .fetch_one(&test_db.pool)
            .await
            .unwrap();
            assert_eq!(migration_generation, 9000);
            assert_ne!(
                migration_generation, placement_generation,
                "the migration lifecycle generation is a different domain than placement"
            );

            sqlx::query(
                "UPDATE vm_desired_state \
                 SET desired_generation = ?, desired_status = 'Active', \
                     desired_power_state = 'Running' \
                 WHERE vm_id = ?",
            )
            .bind(migration_generation)
            .bind(&vm_id)
            .execute(&test_db.pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO vm_observed_state \
                 (vm_id, observed_generation, runtime_status, health_status, node_id, \
                  cloud_hypervisor_pid, api_socket_path, last_error, observed_power_state, \
                  memory_actual_bytes) \
                 VALUES (?, ?, 'Running', 'Unknown', 'node-a', 1234, '/run/source.sock', \
                         'stale source error', 'Running', 1024)",
            )
            .bind(&vm_id)
            .bind(source_generation)
            .execute(&test_db.pool)
            .await
            .unwrap();

            let mut state = migration_state_for(&vm_id);
            state.migration_id = row.migration_id.clone();
            state.operation_id = row.operation_id.clone();
            state.dest_node_id = row.destination_node_id.clone();
            state.expected_placement_generation = placement_generation as u64;
            complete_migration_atomically(&test_db.pool, &mut state)
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "valid Core completion at source generation {source_generation} failed: {error:?}"
                    )
                });
            assert_eq!(state.phase, MigrationPhase::Completed);

            let (node_id, placement): (String, i64) =
                sqlx::query_as("SELECT node_id, placement_generation FROM vms WHERE vm_id = ?")
                    .bind(&vm_id)
                    .fetch_one(&test_db.pool)
                    .await
                    .unwrap();
            assert_eq!(node_id, "node-b");
            assert_eq!(placement, placement_generation + 1);

            type ConvergedObservedRow = (
                i64,
                String,
                Option<String>,
                String,
                Option<i64>,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<i64>,
            );
            let select_observed = r#"SELECT observed_generation, runtime_status, health_status, node_id,
                                           cloud_hypervisor_pid, api_socket_path, last_error,
                                           observed_power_state, memory_actual_bytes
                                    FROM vm_observed_state WHERE vm_id = ?"#;
            let observed: ConvergedObservedRow = sqlx::query_as(select_observed)
                .bind(&vm_id)
                .fetch_one(&test_db.pool)
                .await
                .unwrap();
            assert_eq!(
                observed,
                (
                    9000,
                    "Running".into(),
                    None,
                    "node-b".into(),
                    None,
                    None,
                    None,
                    Some("Running".into()),
                    None,
                ),
                "source observed_generation {source_generation} vs placement 7 must not no-op \
                 convergence at the global migration generation 9000; stale source runtime \
                 details are dropped"
            );

            // A stale source report at a global generation below the
            // migration generation (even after convergence) must be rejected.
            let observed_repo = ObservedStateRepository::new(test_db.pool.clone());
            observed_repo
                .upsert_vm(&chv_controlplane_store::VmObservedStateInput {
                    vm_id: ResourceId::new(&vm_id).unwrap(),
                    observed_generation: Generation::new(8000),
                    runtime_status: "Running".into(),
                    health_status: Some("healthy".into()),
                    observed_power_state: Some("Running".into()),
                    memory_actual_bytes: Some(2048),
                    node_id: Some(NodeId::new("node-a").unwrap()),
                    cloud_hypervisor_pid: Some(999),
                    api_socket_path: Some("/run/stale-source.sock".into()),
                    last_error: Some("stale source error".into()),
                    last_transition_unix_ms: None,
                    observed_unix_ms: 2_000,
                })
                .await
                .unwrap();
            let after_stale: ConvergedObservedRow = sqlx::query_as(select_observed)
                .bind(&vm_id)
                .fetch_one(&test_db.pool)
                .await
                .unwrap();
            assert_eq!(
                after_stale, observed,
                "a source report at global generation 8000 below migration generation 9000 \
                 must not overwrite the converged destination observation"
            );

            // Destination telemetry at the same global migration generation
            // refreshes the converged placeholder row with real node/memory/
            // health data.
            observed_repo
                .upsert_vm(&chv_controlplane_store::VmObservedStateInput {
                    vm_id: ResourceId::new(&vm_id).unwrap(),
                    observed_generation: Generation::new(9000),
                    runtime_status: "Running".into(),
                    health_status: Some("healthy".into()),
                    observed_power_state: Some("Running".into()),
                    memory_actual_bytes: Some(4096),
                    node_id: Some(NodeId::new("node-b").unwrap()),
                    cloud_hypervisor_pid: Some(4321),
                    api_socket_path: Some("/run/dest.sock".into()),
                    last_error: None,
                    last_transition_unix_ms: None,
                    observed_unix_ms: 3_000,
                })
                .await
                .unwrap();
            let refreshed: ConvergedObservedRow = sqlx::query_as(select_observed)
                .bind(&vm_id)
                .fetch_one(&test_db.pool)
                .await
                .unwrap();
            assert_eq!(
                refreshed,
                (
                    9000,
                    "Running".into(),
                    Some("healthy".into()),
                    "node-b".into(),
                    Some(4321),
                    Some("/run/dest.sock".into()),
                    None,
                    Some("Running".into()),
                    Some(4096),
                ),
                "destination telemetry at migration generation 9000 refreshes the converged row"
            );

            // A delayed source report still cannot overwrite after the
            // destination telemetry refresh.
            observed_repo
                .upsert_vm(&chv_controlplane_store::VmObservedStateInput {
                    vm_id: ResourceId::new(&vm_id).unwrap(),
                    observed_generation: Generation::new(8000),
                    runtime_status: "Paused".into(),
                    health_status: Some("unhealthy".into()),
                    observed_power_state: Some("Paused".into()),
                    memory_actual_bytes: Some(512),
                    node_id: Some(NodeId::new("node-a").unwrap()),
                    cloud_hypervisor_pid: None,
                    api_socket_path: None,
                    last_error: Some("delayed source error".into()),
                    last_transition_unix_ms: None,
                    observed_unix_ms: 4_000,
                })
                .await
                .unwrap();
            let after_delayed: ConvergedObservedRow = sqlx::query_as(select_observed)
                .bind(&vm_id)
                .fetch_one(&test_db.pool)
                .await
                .unwrap();
            assert_eq!(
                after_delayed, refreshed,
                "delayed source telemetry cannot overwrite the destination after convergence"
            );
        }
    }

    #[tokio::test]
    async fn core_completion_convergence_is_blocked_by_newer_lifecycle_operation() {
        let test_db = chv_controlplane_store::test_util::TestDb::new().await;
        let vm_id = "vm-core-complete-newer-lifecycle";
        let row = seed_ready_core_completion(&test_db.pool, vm_id).await;
        let placement_generation = row.core_placement_generation.unwrap();
        sqlx::query(
            "UPDATE vm_desired_state \
             SET desired_generation = 9000, desired_status = 'Active', \
                 desired_power_state = 'Running' \
             WHERE vm_id = ?",
        )
        .bind(vm_id)
        .execute(&test_db.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, health_status, node_id, \
              last_error, observed_power_state, memory_actual_bytes) \
             VALUES (?, 8000, 'Running', 'Unknown', 'node-a', 'stale source error', \
                     'Running', 1024)",
        )
        .bind(vm_id)
        .execute(&test_db.pool)
        .await
        .unwrap();
        sqlx::query(
            r#"INSERT INTO operations
               (operation_id, idempotency_key, resource_kind, resource_id,
                operation_type, status, desired_generation, requested_at)
               VALUES ('op-newer-lifecycle-9001', 'idem-newer-lifecycle-9001', 'vm', ?,
                       'StartVm', 'Running', 9001,
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"#,
        )
        .bind(vm_id)
        .execute(&test_db.pool)
        .await
        .unwrap();

        let mut state = migration_state_for(vm_id);
        state.migration_id = row.migration_id.clone();
        state.operation_id = row.operation_id.clone();
        state.dest_node_id = row.destination_node_id.clone();
        state.expected_placement_generation = placement_generation as u64;
        complete_migration_atomically(&test_db.pool, &mut state)
            .await
            .expect("migration itself completes even when convergence is superseded");
        assert_eq!(state.phase, MigrationPhase::Completed);

        let (phase, node_id, placement): (String, String, i64) = sqlx::query_as(
            "SELECT m.phase, v.node_id, v.placement_generation \
             FROM migrations m JOIN vms v ON v.vm_id = m.vm_id \
             WHERE m.migration_id = ?",
        )
        .bind(&row.migration_id)
        .fetch_one(&test_db.pool)
        .await
        .unwrap();
        assert_eq!(phase, "Completed");
        assert_eq!(node_id, "node-b");
        assert_eq!(placement, placement_generation + 1);

        let observed: (i64, String, Option<String>, Option<i64>) = sqlx::query_as(
            "SELECT observed_generation, node_id, last_error, memory_actual_bytes \
             FROM vm_observed_state WHERE vm_id = ?",
        )
        .bind(vm_id)
        .fetch_one(&test_db.pool)
        .await
        .unwrap();
        assert_eq!(
            observed,
            (
                8000,
                "node-a".into(),
                Some("stale source error".into()),
                Some(1024)
            ),
            "a newer lifecycle operation at desired_generation 9001 blocks convergence at 9000"
        );
    }

    #[tokio::test]
    async fn core_completion_fails_closed_without_positive_migration_generation() {
        for invalid_generation in [None, Some(0i64)] {
            let test_db = chv_controlplane_store::test_util::TestDb::new().await;
            let vm_id = format!("vm-core-complete-no-generation-{invalid_generation:?}");
            let row = seed_ready_core_completion(&test_db.pool, &vm_id).await;
            sqlx::query(
                "UPDATE vm_desired_state \
                 SET desired_generation = 9000, desired_status = 'Active', \
                     desired_power_state = 'Running' \
                 WHERE vm_id = ?",
            )
            .bind(&vm_id)
            .execute(&test_db.pool)
            .await
            .unwrap();
            sqlx::query("UPDATE operations SET desired_generation = ? WHERE operation_id = ?")
                .bind(invalid_generation)
                .bind(&row.operation_id)
                .execute(&test_db.pool)
                .await
                .unwrap();

            let mut state = migration_state_for(&vm_id);
            state.migration_id = row.migration_id.clone();
            state.operation_id = row.operation_id.clone();
            state.dest_node_id = row.destination_node_id.clone();
            state.expected_placement_generation = row.core_placement_generation.unwrap() as u64;
            let err = complete_migration_atomically(&test_db.pool, &mut state)
                .await
                .expect_err("missing/non-positive migration generation must fail closed");
            match err {
                ChvError::Precondition { code, .. } => {
                    assert_eq!(code, "MIGRATION_CORE_FENCE_MISMATCH")
                }
                other => panic!("expected MIGRATION_CORE_FENCE_MISMATCH, got {other:?}"),
            }
            assert_eq!(
                state.phase,
                MigrationPhase::Pending,
                "failed completion must leave in-memory state untouched"
            );

            let (phase, node_id, placement): (String, String, i64) = sqlx::query_as(
                "SELECT m.phase, v.node_id, v.placement_generation \
                 FROM migrations m JOIN vms v ON v.vm_id = m.vm_id \
                 WHERE m.migration_id = ?",
            )
            .bind(&row.migration_id)
            .fetch_one(&test_db.pool)
            .await
            .unwrap();
            assert_eq!(phase, "Activating");
            assert_eq!(node_id, "node-a");
            assert_eq!(placement, 7);
            let target: String =
                sqlx::query_scalar("SELECT target_node_id FROM vm_desired_state WHERE vm_id = ?")
                    .bind(&vm_id)
                    .fetch_one(&test_db.pool)
                    .await
                    .unwrap();
            assert_eq!(target, "node-a");
            let observed_count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM vm_observed_state WHERE vm_id = ?")
                    .bind(&vm_id)
                    .fetch_one(&test_db.pool)
                    .await
                    .unwrap();
            assert_eq!(
                observed_count, 0,
                "the completion transaction must roll back convergence as well"
            );
        }
    }
}
