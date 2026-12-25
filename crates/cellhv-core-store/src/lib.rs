//! Durable SQLite authority beneath the existing `chv-agent` runtime.
//!
//! This crate performs no provider or VMM side effects. Existing databases are
//! opened fail-closed: corruption, unknown schema versions, and altered
//! migration checksums are errors and never cause replacement or re-creation.

use cellhv_core_types::{
    canonical_json as domain_canonical_json, canonical_request_fingerprint,
    migration_cancel_operation_id, migration_operation_id, parse_migration_receiver_url,
    HostCapabilities, HostId, HostIdentity, IdempotencyKey, MigrationId, MigrationMode,
    MigrationPhase, MigrationRestartClass, MigrationRole, ObservedPowerState, Operation,
    OperationEvent, OperationId, OperationKind, OperationRequestMetadata, OperationStatus,
    OperationStep, OperationSubject, OwnershipMarker, RequestedPowerState, ResourceVersion,
    UpdateVmEffect, VmDefinition, VmId, VolumeId, LEGACY_OPERATION_ID_PREFIX,
};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use thiserror::Error;

const APPLICATION_ID: i32 = 0x4348_5643; // CHVC
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const MIGRATION_SQL: &str = include_str!("../migrations/0001_core_authority.sql");
const EXECUTION_FENCING_MIGRATION_SQL: &str =
    include_str!("../migrations/0002_operation_execution_fencing.sql");
const RECOVERY_ASSESSMENT_MIGRATION_SQL: &str =
    include_str!("../migrations/0003_operation_recovery_assessments.sql");
const OPERATION_REQUEST_METADATA_MIGRATION_SQL: &str =
    include_str!("../migrations/0004_operation_request_metadata.sql");
const OPERATIONS_RECOVERY_INDEX_MIGRATION_SQL: &str =
    include_str!("../migrations/0005_operations_recovery_index.sql");
const RECOVERY_RESOLUTION_EVENT_BACKFILL_MIGRATION_SQL: &str =
    include_str!("../migrations/0006_recovery_resolution_event_backfill.sql");
const SNAPSHOT_CLONE_OPERATIONS_MIGRATION_SQL: &str =
    include_str!("../migrations/0007_snapshot_clone_operations.sql");
const DELETE_VOLUME_OPERATION_MIGRATION_SQL: &str =
    include_str!("../migrations/0008_delete_volume_operation.sql");
const DELETE_VOLUME_SNAPSHOT_OPERATION_MIGRATION_SQL: &str =
    include_str!("../migrations/0009_delete_volume_snapshot_operation.sql");
const CREATE_VOLUME_OPERATION_MIGRATION_SQL: &str =
    include_str!("../migrations/0010_create_volume_operation.sql");
const RESIZE_VOLUME_OPERATION_MIGRATION_SQL: &str =
    include_str!("../migrations/0011_resize_volume_operation.sql");
const RESTORE_VOLUME_OPERATION_MIGRATION_SQL: &str =
    include_str!("../migrations/0012_restore_volume_operation.sql");
const RESTORE_SNAPSHOT_OPERATION_MIGRATION_SQL: &str =
    include_str!("../migrations/0013_restore_snapshot_operation.sql");
const PAUSE_RESUME_OPERATIONS_MIGRATION_SQL: &str =
    include_str!("../migrations/0014_pause_resume_operations.sql");
const MIGRATION_OPERATIONS_MIGRATION_SQL: &str =
    include_str!("../migrations/0015_migration_operations.sql");
// Additive schema expansion for the two-phase pre-send cleanup window. The
// migration lives in its own additive 0016 file so the 0015 ledger checksum
// and P7-3 databases remain upgradeable without rewriting an already-published
// migration.
const MIGRATION_CLEANUP_PENDING_SQL: &str =
    include_str!("../migrations/0016_migration_cleanup_pending.sql");
// Additive schema expansion for the Core-managed stopped-VM network
// attachment operation family (`replace_network_attachment`); preserves the
// already-published 0015/0016 checksums.
const NETWORK_ATTACHMENT_OPERATIONS_MIGRATION_SQL: &str =
    include_str!("../migrations/0017_network_attachment_operations.sql");
// Additive destination-definition staging ownership/provenance for Core-managed
// shared-storage migration (P7-5).
const MIGRATION_DESTINATION_STAGING_SQL: &str =
    include_str!("../migrations/0018_migration_destination_staging.sql");
const MAX_RECOVERY_EVIDENCE_BYTES: usize = 16 * 1024;
static STAGING_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn effective_uid() -> u32 {
    // SAFETY: `geteuid` takes no arguments, has no preconditions, and only
    // reads the calling process's effective user ID.
    unsafe { libc::geteuid() }
}

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("core store already exists: {0}")]
    AlreadyExists(PathBuf),
    #[error("core store does not exist: {0}")]
    Missing(PathBuf),
    #[error("core store failed integrity validation: {0}")]
    Integrity(String),
    #[error("core store schema is incompatible: {0}")]
    Schema(String),
    #[error("resource {kind} {id} was not found")]
    NotFound { kind: &'static str, id: String },
    #[error("resource {kind} {id} already exists")]
    Conflict { kind: &'static str, id: String },
    #[error("stale resource version for {kind} {id}: expected {expected}, actual {actual}")]
    StaleVersion {
        kind: &'static str,
        id: String,
        expected: u64,
        actual: u64,
    },
    #[error("stale generation for {kind} {id}: offered {offered} is below journaled {journaled}")]
    StaleGeneration {
        kind: &'static str,
        id: String,
        offered: u64,
        journaled: u64,
    },
    #[error("idempotency key {key} in scope {scope} has a different request fingerprint")]
    IdempotencyConflict { scope: String, key: String },
    #[error("invalid Core domain value: {0}")]
    InvalidDomain(String),
    #[error("SQLite operation failed: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("JSON operation failed: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, StoreError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostRecord {
    pub identity: HostIdentity,
    pub capabilities: HostCapabilities,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Acceptance {
    Accepted,
    Replay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationDisposition {
    Imported,
    Replay,
    Cutover,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptedOperation {
    pub disposition: Acceptance,
    pub operation: Operation,
    pub accepted_resource_version: ResourceVersion,
}

/// Durable node-local migration progress record keyed by `(migration_id,
/// role)`. This is migration-specific state, not a second operation journal:
/// the operation journal row remains authoritative for acceptance/claims/
/// outcome while this record carries role markers and fences consulted by the
/// executor, cancellation, and start/recovery fences.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct MigrationRecord {
    pub migration_id: MigrationId,
    pub role: MigrationRole,
    pub operation_id: OperationId,
    pub vm_id: VmId,
    pub peer_node_id: HostId,
    pub mode: MigrationMode,
    pub placement_generation: ResourceVersion,
    pub handoff_epoch: ResourceVersion,
    pub receiver_url: String,
    pub local_phase: MigrationPhase,
    pub intent_recorded_at: Option<String>,
    pub intent_cleared_at: Option<String>,
    pub intent_clear_reason: Option<String>,
    pub send_invoked_at: Option<String>,
    pub receiver_ready_at: Option<String>,
    pub receive_started_at: Option<String>,
    pub receive_completed_at: Option<String>,
    pub cutover_observed_at: Option<String>,
    pub activation_observed_at: Option<String>,
    pub activated_at: Option<String>,
    pub refusal_code: Option<String>,
    pub refusal_reason: Option<String>,
    /// Durable operator resolution evidence. Kept separate from the original
    /// refusal code/reason so an operator note never destroys the refusal
    /// evidence recorded when the migration entered NeedsAttention.
    pub resolution_note: Option<String>,
    pub resolution_completed: Option<bool>,
    pub resolution_recorded_at: Option<String>,
    pub terminal_at: Option<String>,
    pub active: bool,
}

impl MigrationRecord {
    /// Restart classification derived exclusively from durable markers, with
    /// no process memory or legacy NodeCache dependency.
    pub fn restart_class(&self) -> MigrationRestartClass {
        match self.role {
            MigrationRole::Source => {
                if self.cutover_observed_at.is_some()
                    || matches!(
                        self.local_phase,
                        MigrationPhase::CutoverObserved
                            | MigrationPhase::Activated
                            | MigrationPhase::Completed
                    )
                {
                    MigrationRestartClass::PostCutover
                } else if self.send_invoked_at.is_some() {
                    MigrationRestartClass::SendInvokedAmbiguous
                } else {
                    MigrationRestartClass::PreSend
                }
            }
            MigrationRole::Destination => {
                if self.cutover_observed_at.is_some()
                    || self.receive_completed_at.is_some()
                    || self.activation_observed_at.is_some()
                    || self.activated_at.is_some()
                    || matches!(
                        self.local_phase,
                        MigrationPhase::CutoverObserved
                            | MigrationPhase::Activated
                            | MigrationPhase::Completed
                    )
                {
                    MigrationRestartClass::PostCutoverObserved
                } else {
                    MigrationRestartClass::PreCutover
                }
            }
        }
    }

    pub fn has_unresolved_source_intent(&self) -> bool {
        self.role == MigrationRole::Source
            && self.intent_recorded_at.is_some()
            && self.intent_cleared_at.is_none()
    }

    pub fn holds_start_fence(&self) -> bool {
        if self.has_unresolved_source_intent() {
            return true;
        }
        self.role == MigrationRole::Destination
            && self.active
            && !matches!(
                self.local_phase,
                MigrationPhase::Completed | MigrationPhase::Refused | MigrationPhase::RolledBack
            )
            && self.activated_at.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct MigrationCancellation {
    pub operation_id: OperationId,
    pub migration_id: MigrationId,
    pub target_role: MigrationRole,
    pub target_operation_id: OperationId,
    pub vm_id: VmId,
    pub placement_generation: ResourceVersion,
    pub handoff_epoch: ResourceVersion,
    pub requested_at: String,
    pub consumed_at: Option<String>,
    pub outcome: Option<MigrationCancellationOutcome>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationCancellationOutcome {
    PreSendRollback,
    PostSendForward,
    NeedsAttention,
}

impl MigrationCancellationOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreSendRollback => "pre_send_rollback",
            Self::PostSendForward => "post_send_forward",
            Self::NeedsAttention => "needs_attention",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "pre_send_rollback" => Ok(Self::PreSendRollback),
            "post_send_forward" => Ok(Self::PostSendForward),
            "needs_attention" => Ok(Self::NeedsAttention),
            other => Err(StoreError::Integrity(format!(
                "unknown migration cancellation outcome {other}"
            ))),
        }
    }
}

/// Read-only Core VM state observation used by the control plane's migration
/// preflight. Never mutates any state and returns no definition payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmCoreStateObservation {
    pub vm_id: VmId,
    pub status: VmCoreStateStatus,
    pub resource_version: Option<ResourceVersion>,
    pub requested_power_state: Option<RequestedPowerState>,
    pub observed_power_state: Option<ObservedPowerState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VmCoreStateStatus {
    Found,
    Absent,
    CleanStagingTombstone,
}

/// Durable destination staging provenance row.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct MigrationDestinationStaging {
    pub migration_id: MigrationId,
    pub vm_id: VmId,
    pub operation_id: OperationId,
    pub definition_fingerprint: String,
    pub definition_json: String,
    pub staged_vm_version: ResourceVersion,
    pub state: String,
    pub cleaned_vm_version: Option<ResourceVersion>,
    pub activated_vm_version: Option<ResourceVersion>,
    pub staged_at: String,
    pub cleaned_at: Option<String>,
    pub activated_at: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub enum MigrationAccept<'a> {
    Migrate {
        migration_id: &'a MigrationId,
        vm_id: &'a VmId,
        role: MigrationRole,
        peer_node_id: &'a HostId,
        mode: MigrationMode,
        placement_generation: ResourceVersion,
        handoff_epoch: ResourceVersion,
        receiver_url: &'a str,
        /// P7-5 destination-only staged definition. Validated with the shared
        /// migration validator and atomically staged with staging provenance.
        destination_definition: Option<&'a VmDefinition>,
    },
    Cancel {
        migration_id: &'a MigrationId,
        vm_id: &'a VmId,
        target_role: MigrationRole,
        target_operation_id: &'a OperationId,
        placement_generation: ResourceVersion,
        handoff_epoch: ResourceVersion,
    },
}

#[derive(Debug)]
pub struct AcceptMigration<'a> {
    pub operation: &'a Operation,
    pub request: &'a serde_json::Value,
    pub metadata: &'a OperationRequestMetadata,
    pub idempotency_scope: &'a str,
    pub idempotency_key: &'a IdempotencyKey,
    pub expected_vm_version: Option<ResourceVersion>,
    pub migration: MigrationAccept<'a>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct MigrationStartFence {
    pub migration_id: MigrationId,
    pub role: MigrationRole,
    pub operation_id: OperationId,
    pub phase: MigrationPhase,
    pub restart_class: MigrationRestartClass,
    pub reason: &'static str,
}

#[derive(Debug)]
pub struct AcceptOperation<'a> {
    pub operation: &'a Operation,
    /// Canonical, platform-neutral mutation request retained for replay/audit.
    pub request: &'a serde_json::Value,
    /// Complete desired VM state at the accepted resource version. Required
    /// for create/update/power mutations and absent for delete.
    pub desired_vm: Option<&'a VmDefinition>,
    /// Durable requester / external operation / timestamp audit metadata.
    pub metadata: &'a OperationRequestMetadata,
    pub idempotency_scope: &'a str,
    pub idempotency_key: &'a IdempotencyKey,
    /// Expected VM version for VM-subject mutations; `None` for
    /// volume-subject snapshot/clone operations (which never touch the VM
    /// desired-state axis).
    pub expected_vm_version: Option<ResourceVersion>,
}

/// #368 C1 requeue submission: re-drive the create of a VM whose latest
/// journaled create operation terminally failed.
///
/// Unlike [`AcceptOperation`] this carries NO desired state: the definition
/// is re-derived from the live `vms` row inside the store transaction (the
/// strongest form of the "definition re-derived from the journal" rule — no
/// TOCTOU between reading the spec and the CAS), and the `vms` row itself is
/// never rewritten (the requeue reserves no new desired state and bumps no
/// resource version).
#[derive(Debug)]
pub struct RequeueCreateRequest<'a> {
    pub vm_id: &'a VmId,
    /// CAS: must equal the live row's current resource version. Any spec or
    /// generation change bumps the version, so this is the spec-generation
    /// check — a requeue can never silently re-drive a superseded spec.
    pub expected_vm_version: ResourceVersion,
    pub operation_id: &'a OperationId,
    pub max_attempts: u32,
    pub metadata: &'a OperationRequestMetadata,
    pub idempotency_scope: &'a str,
    pub idempotency_key: &'a IdempotencyKey,
}

/// Journal-derived state of one VM's latest CreateVm operation, used by the
/// agent dispatch shim (create-vs-redrive routing) and the telemetry loop
/// (P1 failed-create reporting). `error_code` is the public-safe code from
/// the terminally failed operation's `error_json` (e.g. `RUNTIME_UNAVAILABLE`).
#[derive(Debug, Clone, PartialEq)]
pub struct LatestCreateState {
    pub operation_id: OperationId,
    pub status: OperationStatus,
    pub error_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct OperationJournalEntry {
    pub operation: Operation,
    pub request: serde_json::Value,
    pub result: Option<serde_json::Value>,
    pub error: Option<serde_json::Value>,
    pub request_metadata: Option<OperationRequestMetadata>,
    /// Latest recovery assessment for this operation, present exactly when
    /// the operation carries the durable restart-interruption marker (or an
    /// abandonment/assessment record). This is the operator-discovery
    /// surface: `status == Running` + this field means InspectRequired
    /// (stuck, resolvable via the agent resolve RPC), while `Running`
    /// without it is in flight in the live process.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery_assessment: Option<RecoveryAssessmentRecord>,
    /// Authoritative `UpdateVm` execution classification derived at
    /// acceptance. Stored as an operation-scoped journal event (not in the
    /// canonical request), so pre-B2 requests and their fingerprints are
    /// byte-identical. Legacy rows lack the event and return `None`, which
    /// retains the existing compute-update execution path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_vm_effect: Option<UpdateVmEffect>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimDisposition {
    Acquired,
    Replay,
    /// The claim was acquired and then terminally refused by a claim-time
    /// fence: the operation is already terminal (Failed) when this is
    /// returned and MUST NOT be executed against any provider. Today the
    /// only fence is the create-vs-tombstone guard (#368 C1): a CreateVm
    /// operation whose VM row is tombstoned (or missing) never runs.
    Refused,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClaimedOperation {
    pub disposition: ClaimDisposition,
    pub entry: OperationJournalEntry,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IncompleteExecutionOperation {
    pub entry: OperationJournalEntry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionDisposition {
    Applied,
    Replay,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompletedOperation {
    pub disposition: CompletionDisposition,
    pub entry: OperationJournalEntry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum RecoveryClassification {
    OwnershipMatched,
    OwnedAliveSocketUnavailable,
    ExitedOwned,
    ForeignConflict,
    AmbiguousPreserve,
    DuplicateConflict,
    CorruptOwnership,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum RecoveryDisposition {
    OwnershipMatchedPendingControl,
    ExitedPendingPolicy,
    Quarantined,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct RecoveryAssessmentRecord {
    pub revision: u64,
    pub classification: RecoveryClassification,
    pub disposition: RecoveryDisposition,
    pub evidence_fingerprint: String,
    pub evidence: serde_json::Value,
}

struct StoredRecoveryAssessment {
    record: RecoveryAssessmentRecord,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssessmentDisposition {
    Applied,
    Replay,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RecordedRecoveryAssessment {
    pub disposition: AssessmentDisposition,
    pub record: RecoveryAssessmentRecord,
}

struct StoredOperationColumns {
    request: String,
    result: Option<String>,
    error: Option<String>,
    active_attempt_token: Option<String>,
    completed_attempt_token: Option<String>,
    completed_at: Option<String>,
    requested_by: Option<String>,
    external_operation_id: Option<String>,
    request_unix_ms: Option<i64>,
    legacy_generation: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyMigrationState {
    pub source: String,
    pub checksum: String,
    pub cutover: bool,
}

struct Migration {
    version: i64,
    name: &'static str,
    sql: &'static str,
}

const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "core_authority",
        sql: MIGRATION_SQL,
    },
    Migration {
        version: 2,
        name: "operation_execution_fencing",
        sql: EXECUTION_FENCING_MIGRATION_SQL,
    },
    Migration {
        version: 3,
        name: "operation_recovery_assessments",
        sql: RECOVERY_ASSESSMENT_MIGRATION_SQL,
    },
    Migration {
        version: 4,
        name: "operation_request_metadata",
        sql: OPERATION_REQUEST_METADATA_MIGRATION_SQL,
    },
    Migration {
        version: 5,
        name: "operations_recovery_index",
        sql: OPERATIONS_RECOVERY_INDEX_MIGRATION_SQL,
    },
    Migration {
        version: 6,
        name: "recovery_resolution_event_backfill",
        sql: RECOVERY_RESOLUTION_EVENT_BACKFILL_MIGRATION_SQL,
    },
    Migration {
        version: 7,
        name: "snapshot_clone_operations",
        sql: SNAPSHOT_CLONE_OPERATIONS_MIGRATION_SQL,
    },
    Migration {
        version: 8,
        name: "delete_volume_operation",
        sql: DELETE_VOLUME_OPERATION_MIGRATION_SQL,
    },
    Migration {
        version: 9,
        name: "delete_volume_snapshot_operation",
        sql: DELETE_VOLUME_SNAPSHOT_OPERATION_MIGRATION_SQL,
    },
    Migration {
        version: 10,
        name: "create_volume_operation",
        sql: CREATE_VOLUME_OPERATION_MIGRATION_SQL,
    },
    Migration {
        version: 11,
        name: "resize_volume_operation",
        sql: RESIZE_VOLUME_OPERATION_MIGRATION_SQL,
    },
    Migration {
        version: 12,
        name: "restore_volume_operation",
        sql: RESTORE_VOLUME_OPERATION_MIGRATION_SQL,
    },
    Migration {
        version: 13,
        name: "restore_snapshot_operation",
        sql: RESTORE_SNAPSHOT_OPERATION_MIGRATION_SQL,
    },
    Migration {
        version: 14,
        name: "pause_resume_operations",
        sql: PAUSE_RESUME_OPERATIONS_MIGRATION_SQL,
    },
    Migration {
        version: 15,
        name: "migration_operations",
        sql: MIGRATION_OPERATIONS_MIGRATION_SQL,
    },
    Migration {
        version: 16,
        name: "migration_cleanup_pending",
        sql: MIGRATION_CLEANUP_PENDING_SQL,
    },
    Migration {
        version: 17,
        name: "network_attachment_operations",
        sql: NETWORK_ATTACHMENT_OPERATIONS_MIGRATION_SQL,
    },
    Migration {
        version: 18,
        name: "migration_destination_staging",
        sql: MIGRATION_DESTINATION_STAGING_SQL,
    },
];

pub struct CoreStore {
    conn: Connection,
}

impl CoreStore {
    pub fn has_any_migration_state(&self) -> Result<bool> {
        Ok(self
            .conn
            .query_row("SELECT EXISTS(SELECT 1 FROM migration_state)", [], |row| {
                row.get::<_, i64>(0)
            })?
            != 0)
    }

    /// Whether migration state exists from any source other than `source`.
    /// The NodeCache cutover writes its marker under its own source name;
    /// markers from any other source mean an unknown importer produced this
    /// authority.
    pub fn has_migration_state_other_than(&self, source: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM migration_state WHERE source != ?1)",
            [source],
            |row| row.get::<_, i64>(0),
        )? != 0)
    }

    pub fn is_pristine_migration_target(&self) -> Result<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT (SELECT count(*) FROM host_identity) + (SELECT count(*) FROM vms) + (SELECT count(*) FROM attachments) + (SELECT count(*) FROM operations) + (SELECT count(*) FROM operation_steps) + (SELECT count(*) FROM idempotency_keys) + (SELECT count(*) FROM events) + (SELECT count(*) FROM ownership_markers) + (SELECT count(*) FROM operation_recovery_assessments) + (SELECT count(*) FROM migration_state) + (SELECT count(*) FROM migration_records) + (SELECT count(*) FROM migration_cancellations)",
            [],
            |row| row.get(0),
        )?;
        Ok(count == 0)
    }
    pub fn legacy_migration_state(&self, source: &str) -> Result<Option<LegacyMigrationState>> {
        self.conn
            .query_row(
                "SELECT source,source_checksum,state FROM migration_state WHERE source=?1",
                [source],
                |row| {
                    let state: String = row.get(2)?;
                    Ok(LegacyMigrationState {
                        source: row.get(0)?,
                        checksum: row.get(1)?,
                        cutover: state == "cutover",
                    })
                },
            )
            .optional()
            .map_err(StoreError::from)
    }

    /// Imports a validated legacy snapshot without changing the source file.
    /// The marker, host identity, and VM definitions commit atomically.
    pub fn import_legacy_snapshot(
        &mut self,
        source: &str,
        source_checksum: &str,
        host: &HostIdentity,
        capabilities: &HostCapabilities,
        definitions: &[VmDefinition],
    ) -> Result<MigrationDisposition> {
        if source.trim().is_empty() || source_checksum.trim().is_empty() {
            return Err(StoreError::InvalidDomain(
                "migration source and checksum must not be empty".to_owned(),
            ));
        }
        for definition in definitions {
            validate_definition(definition)?;
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<(String, String)> = tx
            .query_row(
                "SELECT state,source_checksum FROM migration_state WHERE source=?1",
                [source],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((state, checksum)) = existing {
            if checksum != source_checksum {
                return Err(StoreError::Conflict {
                    kind: "migration",
                    id: source.to_owned(),
                });
            }
            let disposition = match state.as_str() {
                "imported" => MigrationDisposition::Replay,
                "cutover" => MigrationDisposition::Cutover,
                _ => {
                    return Err(StoreError::Conflict {
                        kind: "migration",
                        id: source.to_owned(),
                    })
                }
            };
            tx.commit()?;
            return Ok(disposition);
        }
        let occupied: i64 = tx.query_row(
            "SELECT (SELECT count(*) FROM host_identity) + (SELECT count(*) FROM vms)",
            [],
            |row| row.get(0),
        )?;
        if occupied != 0 {
            return Err(StoreError::Conflict {
                kind: "migration_target",
                id: source.to_owned(),
            });
        }
        tx.execute(
            "INSERT INTO host_identity (singleton_key,host_id,capabilities_json,resource_version) VALUES (1,?1,?2,?3)",
            params![host.id.as_str(), serde_json::to_string(capabilities)?, version_i64(host.resource_version)?],
        )?;
        for definition in definitions {
            tx.execute(
                "INSERT INTO vms (vm_id,definition_json,requested_power_state,observed_power_state,resource_version) VALUES (?1,?2,?3,?4,?5)",
                params![definition.id.as_str(), serde_json::to_string(definition)?, requested_text(definition.requested_power_state), observed_text(definition.observed_power_state), version_i64(definition.resource_version)?],
            ).map_err(|error| map_constraint(error, "vm", definition.id.as_str()))?;
            insert_attachments(&tx, definition)?;
        }
        let mut imported_vm_ids = definitions
            .iter()
            .map(|definition| definition.id.as_str().to_owned())
            .collect::<Vec<_>>();
        imported_vm_ids.sort();
        tx.execute(
            "INSERT INTO migration_state (source,state,source_checksum,imported_host_id,imported_vm_ids_json,imported_at) VALUES (?1,'imported',?2,?3,?4,strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            params![source, source_checksum, host.id.as_str(), canonical_json(&serde_json::json!(imported_vm_ids))?],
        )?;
        tx.commit()?;
        Ok(MigrationDisposition::Imported)
    }

    /// Activates Core authority only after an exact imported-source match.
    pub fn cutover_legacy_snapshot(
        &mut self,
        source: &str,
        checksum: &str,
    ) -> Result<MigrationDisposition> {
        let changed = self.conn.execute(
            "UPDATE migration_state SET state='cutover',cutover_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE source=?1 AND source_checksum=?2 AND state='imported'",
            params![source, checksum],
        )?;
        if changed == 1 {
            return Ok(MigrationDisposition::Cutover);
        }
        let row: Option<(String, String)> = self
            .conn
            .query_row(
                "SELECT state,source_checksum FROM migration_state WHERE source=?1",
                [source],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match row {
            Some((state, actual)) if actual == checksum && state == "cutover" => {
                Ok(MigrationDisposition::Cutover)
            }
            Some(_) => Err(StoreError::Conflict {
                kind: "migration",
                id: source.to_owned(),
            }),
            None => Err(StoreError::NotFound {
                kind: "migration",
                id: source.to_owned(),
            }),
        }
    }

    /// Atomically reserve a new file and initialize it. Parent directories
    /// must already exist; a pre-existing file is never opened or removed.
    pub fn create_new(path: &Path) -> Result<Self> {
        let file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                // A crash or power loss during a previous `create_new`
                // bootstrap can leave an empty scrap file (the whole
                // bootstrap is one transaction — see `apply_migrations`):
                // no committed schema, no authority state. Replace it and
                // retry. Anything else keeps the never-clobber guarantee.
                if !is_bootstrap_scrap(path) {
                    return Err(StoreError::AlreadyExists(path.to_path_buf()));
                }
                remove_database_files(path).map_err(|cleanup| {
                    StoreError::Integrity(format!(
                        "cannot replace interrupted-bootstrap scrap {}: {cleanup}",
                        path.display()
                    ))
                })?;
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(path)
                    .map_err(|error| {
                        StoreError::Integrity(format!("cannot create {}: {error}", path.display()))
                    })?
            }
            Err(error) => {
                return Err(StoreError::Integrity(format!(
                    "cannot create {}: {error}",
                    path.display()
                )))
            }
        };
        drop(file);

        let result = (|| {
            validate_database_sidecars(path)?;
            let mut conn = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            configure(&conn)?;
            enforce_database_modes(path)?;
            apply_migrations(&mut conn)?;
            validate(&conn)?;
            Ok(Self { conn })
        })();
        if result.is_err() {
            let _ = remove_database_files(path);
        }
        result
    }

    /// Creates an empty schema-only authority and publishes it atomically:
    /// the bootstrap runs in a private staging sibling that is renamed into
    /// place only after it fully validates, so the externally visible path is
    /// never a schema-empty scrap — a crash or power loss mid-bootstrap
    /// leaves only the staging sibling (harmless; the next attempt picks a
    /// fresh staging name), never an authority-shaped file that
    /// `open_existing` would choke on.
    ///
    /// This is the migration-target flavor of [`Self::create_new_with_host`]:
    /// schema only, no host identity — the legacy import writes the host
    /// afterwards and carries its own idempotent crash recovery (the
    /// migration-marker state machine in `cellhv-core-startup`, plus the
    /// pristine-target re-import arm). The parent-directory acceptance is
    /// deliberately identical to the previous in-place `create_new` behavior
    /// (no fresh-path parent-mode requirement): the legacy-migration cutover
    /// must not newly reject directory layouts that already worked.
    pub fn create_new_staged(path: &Path) -> Result<Self> {
        let staging = staging_path(path)?;
        let mut published = false;
        let result = (|| {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&staging)
                .map_err(|error| {
                    StoreError::Integrity(format!(
                        "cannot create migration-target staging file {}: {error}",
                        staging.display()
                    ))
                })?;
            drop(file);

            let mut conn = Connection::open_with_flags(
                &staging,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            configure(&conn)?;
            enforce_database_modes(&staging)?;
            apply_migrations(&mut conn)?;
            validate(&conn)?;
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
            drop(conn);
            remove_sidecars(&staging)?;
            std::fs::OpenOptions::new()
                .read(true)
                .open(&staging)
                .and_then(|file| file.sync_all())
                .map_err(|error| {
                    StoreError::Integrity(format!(
                        "cannot sync migration-target Core store {}: {error}",
                        staging.display()
                    ))
                })?;
            rename_noreplace(&staging, path)?;
            published = true;
            sync_parent(path)?;
            Self::open_existing(path)
        })();

        if result.is_err() && !published {
            let _ = remove_database_files(&staging);
        }
        result
    }

    /// Creates a complete fresh authority and publishes it atomically.
    ///
    /// The externally visible path is never an identity-empty database: schema
    /// and host identity commit together in a private sibling file, which is
    /// fsynced and renamed into place without replacing an existing authority.
    pub fn create_new_with_host(
        path: &Path,
        identity: &HostIdentity,
        capabilities: &HostCapabilities,
    ) -> Result<Self> {
        Self::create_new_with_host_inner(path, identity, capabilities, || Ok(()), |_| Ok(()))
    }

    fn create_new_with_host_inner(
        path: &Path,
        identity: &HostIdentity,
        capabilities: &HostCapabilities,
        before_host_insert: impl FnOnce() -> Result<()>,
        after_publish: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<Self> {
        validate_fresh_host(identity)?;
        validate_fresh_parent(path)?;
        let staging = staging_path(path)?;
        let mut published = false;
        let result = (|| {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&staging)
                .map_err(|error| {
                    StoreError::Integrity(format!(
                        "cannot create fresh Core staging file {}: {error}",
                        staging.display()
                    ))
                })?;
            drop(file);

            let mut conn = Connection::open_with_flags(
                &staging,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            configure(&conn)?;
            enforce_database_modes(&staging)?;
            apply_migrations_with_host(&mut conn, identity, capabilities, before_host_insert)?;
            validate(&conn)?;
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
            drop(conn);
            remove_sidecars(&staging)?;
            std::fs::OpenOptions::new()
                .read(true)
                .open(&staging)
                .and_then(|file| file.sync_all())
                .map_err(|error| {
                    StoreError::Integrity(format!(
                        "cannot sync fresh Core store {}: {error}",
                        staging.display()
                    ))
                })?;
            rename_noreplace(&staging, path)?;
            published = true;
            after_publish(path)?;
            sync_parent(path)?;
            Self::open_existing(path)
        })();

        if result.is_err() && !published {
            let _ = remove_database_files(&staging);
        }
        result
    }

    pub fn open_existing(path: &Path) -> Result<Self> {
        validate_database_file(path)?;
        validate_database_sidecars(path)?;
        // Validate through a read-only handle first. In particular, an empty,
        // corrupt, or foreign file must not be initialized by connection
        // pragmas before it has proved it is a compatible Core store.
        let read_only = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        read_only.busy_timeout(BUSY_TIMEOUT)?;
        let requires_upgrade = validate_openable_schema(&read_only)?;
        drop(read_only);
        let mut conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        configure(&conn)?;
        enforce_database_modes(path)?;
        if requires_upgrade {
            apply_pending_migrations(&mut conn)?;
        }
        validate(&conn)?;
        Ok(Self { conn })
    }

    /// Open a READ-ONLY handle to an existing store (#356 N5).
    ///
    /// For durable observers of a store another process owns and writes
    /// (the agent's last-detach network-usage lookup): the schema is
    /// validated through the same read-only path `open_existing` uses, but
    /// the retained connection stays read-only — this handle can never
    /// mutate the authority, initialize a foreign file, or run migrations.
    /// Pending migrations are NOT applied (a reader must not write); a
    /// store that requires an upgrade simply opens and reports what it
    /// sees, and callers fail closed on read errors.
    pub fn open_read_only(path: &Path) -> Result<Self> {
        validate_database_file(path)?;
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        validate_openable_schema(&conn)?;
        Ok(Self { conn })
    }

    /// Establish the single durable identity for this store.
    pub fn create_host(
        &self,
        identity: &HostIdentity,
        capabilities: &HostCapabilities,
    ) -> Result<HostRecord> {
        self.conn
            .execute(
                "INSERT INTO host_identity (singleton_key,host_id,capabilities_json,resource_version) VALUES (1,?1,?2,?3)",
                params![identity.id.as_str(), serde_json::to_string(capabilities)?, version_i64(identity.resource_version)?],
            )
            .map_err(|error| map_constraint(error, "host", identity.id.as_str()))?;
        self.host()
    }

    pub fn host(&self) -> Result<HostRecord> {
        let raw: Option<(String, String, i64)> = self
            .conn
            .query_row(
                "SELECT host_id,capabilities_json,resource_version FROM host_identity WHERE singleton_key=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let (id, capabilities, version) = raw.ok_or_else(|| StoreError::NotFound {
            kind: "host",
            id: "singleton".to_owned(),
        })?;
        Ok(HostRecord {
            identity: HostIdentity {
                id: host_id(id)?,
                resource_version: resource_version(version)?,
            },
            capabilities: serde_json::from_str(&capabilities)?,
        })
    }

    pub fn update_host(
        &self,
        expected: ResourceVersion,
        capabilities: &HostCapabilities,
    ) -> Result<HostRecord> {
        let changed = self.conn.execute(
            "UPDATE host_identity SET capabilities_json=?1,resource_version=resource_version+1,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE singleton_key=1 AND resource_version=?2",
            params![serde_json::to_string(capabilities)?, version_i64(expected)?],
        )?;
        if changed == 0 {
            return Err(self.host_version_error(expected)?);
        }
        self.host()
    }

    #[cfg(test)]
    fn create_vm(&mut self, definition: &VmDefinition) -> Result<VmDefinition> {
        validate_definition(definition)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO vms (vm_id,definition_json,requested_power_state,observed_power_state,resource_version) VALUES (?1,?2,?3,?4,?5)",
            params![definition.id.as_str(), serde_json::to_string(definition)?, requested_text(definition.requested_power_state), observed_text(definition.observed_power_state), version_i64(definition.resource_version)?],
        ).map_err(|error| map_constraint(error, "vm", definition.id.as_str()))?;
        insert_attachments(&tx, definition)?;
        tx.commit()?;
        self.get_vm(&definition.id)
    }

    /// B3: validate durable attachment and strict stopped-state evidence for
    /// a Core-managed volume resize. A detached resize must carry no
    /// `attached_vm_id`; an attached resize must name the single durable
    /// storage attachment owner, whose live VM must be `Stopped` in both
    /// desired and observed state. Fail closed with coded domain errors.
    pub fn validate_volume_resize_attachment(
        &self,
        volume_id: &str,
        attached_vm_id: Option<&str>,
    ) -> Result<()> {
        validate_volume_resize_attachment_conn(&self.conn, volume_id, attached_vm_id, None, false)
    }

    /// Validate an offline or explicit online resize attachment binding.
    pub fn validate_volume_resize_attachment_binding(
        &self,
        volume_id: &str,
        attached_vm_id: Option<&str>,
        attachment_id: Option<&str>,
        online: bool,
    ) -> Result<()> {
        validate_volume_resize_attachment_conn(
            &self.conn,
            volume_id,
            attached_vm_id,
            attachment_id,
            online,
        )
    }

    pub fn get_vm(&self, vm_id: &VmId) -> Result<VmDefinition> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT definition_json FROM vms WHERE vm_id=?1 AND deleted_at IS NULL",
                [vm_id.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        raw.map(|json| serde_json::from_str(&json))
            .transpose()?
            .ok_or_else(|| StoreError::NotFound {
                kind: "vm",
                id: vm_id.to_string(),
            })
    }

    pub fn list_vms(&self) -> Result<Vec<VmDefinition>> {
        let mut statement = self
            .conn
            .prepare("SELECT definition_json FROM vms WHERE deleted_at IS NULL ORDER BY vm_id")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        let mut definitions = Vec::new();
        for row in rows {
            definitions.push(serde_json::from_str(&row?)?);
        }
        Ok(definitions)
    }

    /// Ids whose VM row is retained as a delete tombstone (#792/#974).
    ///
    /// A normal Core-managed delete tombstones the `vms` row at accept time
    /// and deliberately leaves `vms/<vm_id>/` plus the volume backing in
    /// place. Those rows are absent from [`Self::list_vms`] but are NOT
    /// authority-unknown orphans: startup projection-less reclamation must
    /// treat them as retained storage and leave them for the explicit #974
    /// reclamation path. Ordered by id for deterministic startup snapshots.
    pub fn list_retained_deleted_vm_ids(&self) -> Result<Vec<String>> {
        let mut statement = self
            .conn
            .prepare("SELECT vm_id FROM vms WHERE deleted_at IS NOT NULL ORDER BY vm_id")?;
        let ids = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(ids)
    }

    #[cfg(test)]
    fn update_vm(
        &mut self,
        expected: ResourceVersion,
        definition: &VmDefinition,
    ) -> Result<VmDefinition> {
        validate_definition(definition)?;
        if definition.resource_version.get() != expected.get() + 1 {
            return Err(StoreError::InvalidDomain(
                "updated VM definition must carry expected resource version + 1".to_owned(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE vms SET definition_json=?1,requested_power_state=?2,observed_power_state=?3,resource_version=?4,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE vm_id=?5 AND resource_version=?6",
            params![serde_json::to_string(definition)?, requested_text(definition.requested_power_state), observed_text(definition.observed_power_state), version_i64(definition.resource_version)?, definition.id.as_str(), version_i64(expected)?],
        )?;
        if changed == 0 {
            return Err(vm_version_error(&tx, &definition.id, expected)?);
        }
        require_same_attachments(&tx, definition)?;
        tx.commit()?;
        self.get_vm(&definition.id)
    }

    #[cfg(test)]
    fn delete_vm(&self, vm_id: &VmId, expected: ResourceVersion) -> Result<()> {
        let next = expected
            .next()
            .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
        let changed = self.conn.execute(
            "UPDATE vms SET deleted_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),resource_version=?1,definition_json=json_set(definition_json,'$.resource_version',?1),updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE vm_id=?2 AND resource_version=?3 AND deleted_at IS NULL",
            params![version_i64(next)?, vm_id.as_str(), version_i64(expected)?],
        )?;
        if changed == 0 {
            return Err(vm_version_error(&self.conn, vm_id, expected)?);
        }
        Ok(())
    }

    /// Atomically writes the operation, scoped idempotency mapping, and first
    /// correlated event before a caller may execute external side effects.
    pub fn accept_operation(&mut self, request: &AcceptOperation<'_>) -> Result<AcceptedOperation> {
        if request.idempotency_scope.trim().is_empty() {
            return Err(StoreError::InvalidDomain(
                "idempotency scope must not be empty".to_owned(),
            ));
        }
        request
            .metadata
            .validate()
            .map_err(StoreError::InvalidDomain)?;
        if request
            .operation
            .id
            .as_str()
            .starts_with(LEGACY_OPERATION_ID_PREFIX)
            && request.metadata.legacy_generation.is_none()
        {
            return Err(StoreError::InvalidDomain(
                "legacy-provenance operation requires a legacy generation".to_owned(),
            ));
        }
        let operation = request.operation;
        let computed_fingerprint = canonical_request_fingerprint(request.request)?;
        if operation.request_fingerprint != computed_fingerprint {
            return Err(StoreError::InvalidDomain(
                "operation request fingerprint does not match canonical request".to_owned(),
            ));
        }
        let request_json = canonical_json(request.request)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some((fingerprint, operation_id, accepted_version)) = tx
            .query_row(
                "SELECT request_fingerprint,operation_id,accepted_resource_version FROM idempotency_keys WHERE scope=?1 AND idempotency_key=?2",
                params![request.idempotency_scope, request.idempotency_key.as_str()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?)),
            )
            .optional()?
        {
            if fingerprint != operation.request_fingerprint {
                return Err(StoreError::IdempotencyConflict {
                    scope: request.idempotency_scope.to_owned(),
                    key: request.idempotency_key.to_string(),
                });
            }
            let existing = read_operation_entry(&tx, &operation_id)?;
            if canonical_json(&existing.request)? != request_json {
                return Err(StoreError::Integrity(format!(
                    "idempotency mapping for {operation_id} disagrees with its request"
                )));
            }
            tx.commit()?;
            return Ok(AcceptedOperation {
                disposition: Acceptance::Replay,
                operation: existing.operation,
                accepted_resource_version: resource_version(accepted_version)?,
            });
        }

        validate_operation_for_acceptance(operation)?;
        // #801: lifecycle-ordering fence. The agent's arrival-time
        // optimistic-concurrency probe (`authority_vm_version_or_status`)
        // reads the resource version *when the RPC arrives*. A lifecycle RPC
        // that was already in flight when a newer mutation was accepted
        // therefore reads the post-newer version, passes the version CAS,
        // and would apply its older intent last — the residual #798 left
        // open. The control plane's per-node generation is monotonic and
        // rides every legacy submission (`request.metadata.legacy_generation`),
        // so compare it with the VM's journaled high-water mark instead: a
        // submission below it belongs to an intent a newer accepted mutation
        // has already superseded. Exact replays are resolved above and
        // create re-drives use `requeue_failed_create`, so only a genuinely
        // stale *new* submission can be refused here. This is fail-closed:
        // if generations ever regress (e.g. a control-plane database
        // restore below the journal's high-water), new mutations for that VM
        // surface as `StaleGeneration` instead of silently reordering.
        if let Some(offered) = request.metadata.legacy_generation {
            let subject = match (operation.vm_id(), operation.volume_id()) {
                (Some(vm_id), _) => Some(("vm", vm_id.as_str())),
                // E04 m7: volume-subject snapshot/clone intents ride the same
                // monotonic per-node generation, so they need the same
                // ordering fence. Without it a delayed older volume RPC could
                // be accepted after a newer one and copy/snapshot the wrong
                // generation of the volume.
                (None, Some(volume_id)) => Some(("volume", volume_id.as_str())),
                (None, None) => None,
            };
            if let Some((kind, id)) = subject {
                let journaled: Option<i64> = if kind == "vm" {
                    tx.query_row(
                        "SELECT max(legacy_generation) FROM operations WHERE vm_id=?1",
                        [id],
                        |row| row.get(0),
                    )?
                } else {
                    tx.query_row(
                        "SELECT max(legacy_generation) FROM operations WHERE volume_id=?1",
                        [id],
                        |row| row.get(0),
                    )?
                };
                if let Some(journaled) = journaled {
                    let journaled = u64::try_from(journaled).map_err(|_| {
                        StoreError::Integrity(format!(
                            "negative journaled generation {journaled} for {kind} {id}"
                        ))
                    })?;
                    if offered < journaled {
                        return Err(StoreError::StaleGeneration {
                            kind,
                            id: id.to_string(),
                            offered,
                            journaled,
                        });
                    }
                }
            }
        }
        let update_vm_effect = derive_update_vm_effect(&tx, request)?;
        let accepted_version = persist_accepted_desired_state(&tx, request)?;
        tx.execute(
            "INSERT INTO operations (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,status,retry_count,max_retries,requested_by,external_operation_id,request_unix_ms,legacy_generation) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
            params![operation.id.as_str(), operation_kind_text(operation.kind), operation.vm_id().map(VmId::as_str), operation.volume_id().map(VolumeId::as_str), operation.request_fingerprint, request_json, operation_status_text(operation.status), i64::from(operation.attempt_count), i64::from(operation.max_attempts), request.metadata.requested_by, request.metadata.external_operation_id, request.metadata.request_unix_ms, legacy_generation_i64(request.metadata.legacy_generation)?],
        ).map_err(|error| map_constraint(error, "operation", operation.id.as_str()))?;
        tx.execute(
            "INSERT INTO idempotency_keys (scope,idempotency_key,request_fingerprint,operation_id,accepted_resource_version) VALUES (?1,?2,?3,?4,?5)",
            params![request.idempotency_scope, request.idempotency_key.as_str(), operation.request_fingerprint, operation.id.as_str(), version_i64(accepted_version)?],
        )?;
        tx.execute(
            "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) VALUES (?1,(SELECT coalesce(max(sequence),0)+1 FROM events),?2,?3,'operation.accepted','{}')",
            params![format!("{}:accepted", operation.id.as_str()), operation.id.as_str(), operation.vm_id().map(VmId::as_str)],
        )?;
        if let Some(effect) = update_vm_effect {
            tx.execute(
                "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) VALUES (?1,(SELECT coalesce(max(sequence),0)+1 FROM events),?2,?3,'operation.update_vm_effect',?4)",
                params![
                    format!("{}:update-vm-effect", operation.id.as_str()),
                    operation.id.as_str(),
                    operation.vm_id().map(VmId::as_str),
                    serde_json::to_string(&serde_json::json!({ "effect": effect }))?,
                ],
            )?;
        }
        let accepted = read_operation(&tx, operation.id.as_str())?;
        tx.commit()?;
        Ok(AcceptedOperation {
            disposition: Acceptance::Accepted,
            operation: accepted,
            accepted_resource_version: accepted_version,
        })
    }

    /// Atomically accepts one node-local migration role operation or
    /// cancellation control: journal row + scoped idempotency mapping +
    /// accepted event + migration record/cancellation marker in one Immediate
    /// transaction. Replay is resolved before any live-state/fence check.
    pub fn accept_migration_operation(
        &mut self,
        request: &AcceptMigration<'_>,
    ) -> Result<AcceptedOperation> {
        if request.idempotency_scope.trim().is_empty() {
            return Err(StoreError::InvalidDomain(
                "idempotency scope must not be empty".to_owned(),
            ));
        }
        request
            .metadata
            .validate()
            .map_err(StoreError::InvalidDomain)?;
        if request
            .operation
            .id
            .as_str()
            .starts_with(LEGACY_OPERATION_ID_PREFIX)
            && request.metadata.legacy_generation.is_none()
        {
            return Err(StoreError::InvalidDomain(
                "legacy-provenance operation requires a legacy generation".to_owned(),
            ));
        }
        let operation = request.operation;
        let computed_fingerprint = canonical_request_fingerprint(request.request)?;
        if operation.request_fingerprint != computed_fingerprint {
            return Err(StoreError::InvalidDomain(
                "operation request fingerprint does not match canonical request".to_owned(),
            ));
        }
        let request_json = canonical_json(request.request)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some((fingerprint, operation_id, accepted_version)) = tx
            .query_row(
                "SELECT request_fingerprint,operation_id,accepted_resource_version FROM idempotency_keys WHERE scope=?1 AND idempotency_key=?2",
                params![request.idempotency_scope, request.idempotency_key.as_str()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?)),
            )
            .optional()?
        {
            if fingerprint != operation.request_fingerprint {
                return Err(StoreError::IdempotencyConflict {
                    scope: request.idempotency_scope.to_owned(),
                    key: request.idempotency_key.to_string(),
                });
            }
            let existing = read_operation_entry(&tx, &operation_id)?;
            if canonical_json(&existing.request)? != request_json {
                return Err(StoreError::Integrity(format!(
                    "idempotency mapping for {operation_id} disagrees with its request"
                )));
            }
            tx.commit()?;
            return Ok(AcceptedOperation {
                disposition: Acceptance::Replay,
                operation: existing.operation,
                accepted_resource_version: resource_version(accepted_version)?,
            });
        }

        validate_operation_for_acceptance(operation)?;
        let expected = request.expected_vm_version.ok_or_else(|| {
            StoreError::InvalidDomain(
                "migration operation requires an expected VM resource version".to_owned(),
            )
        })?;
        match request.migration {
            MigrationAccept::Migrate {
                migration_id,
                vm_id,
                role,
                peer_node_id,
                mode,
                placement_generation,
                handoff_epoch,
                receiver_url,
                destination_definition,
            } => {
                if operation.kind != OperationKind::MigrateVm || operation.vm_id() != Some(vm_id) {
                    return Err(StoreError::InvalidDomain(
                        "MigrateVm acceptance requires a migrate_vm VM-subject operation"
                            .to_owned(),
                    ));
                }
                if migration_request_sets_pause_first(request.request, mode) {
                    return Err(StoreError::InvalidDomain(
                        "MIGRATION_PAUSE_FIRST_UNSUPPORTED: pause_first=true is not supported with mode=shared_storage_memory".to_owned(),
                    ));
                }
                validate_positive_fence(placement_generation, "placement_generation")?;
                validate_positive_fence(handoff_epoch, "handoff_epoch")?;
                parse_migration_receiver_url(receiver_url).map_err(|reason| {
                    StoreError::InvalidDomain(format!("MIGRATION_NETWORK_UNISOLATED: {reason}"))
                })?;
                let deterministic = migration_operation_id(migration_id, role)
                    .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
                if deterministic != operation.id {
                    return Err(StoreError::InvalidDomain(
                        "migration role operation id must equal migration:{id}:{role}".to_owned(),
                    ));
                }
                if peer_node_id.as_str().trim().is_empty() {
                    return Err(StoreError::InvalidDomain(
                        "peer_node_id must not be empty".to_owned(),
                    ));
                }
                if role == MigrationRole::Source && destination_definition.is_some() {
                    return Err(StoreError::InvalidDomain(
                        "destination_vm_definition_json is valid only for Core role=destination shared-storage migration".to_owned(),
                    ));
                }
                let mut staged_destination: Option<(VmDefinition, String, ResourceVersion)> = None;
                if let Some(definition) = destination_definition {
                    if role != MigrationRole::Destination {
                        return Err(StoreError::InvalidDomain(
                            "destination_vm_definition_json is valid only for Core role=destination shared-storage migration".to_owned(),
                        ));
                    }
                    if definition.id != *vm_id {
                        return Err(StoreError::InvalidDomain(
                            "MIGRATION_PRECONDITION_FAILED: destination_vm_definition_json vm id differs from migration vm_id".to_owned(),
                        ));
                    }
                    cellhv_core_types::validate_migration_definition(definition, "local")
                        .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
                    validate_definition(definition)?;
                    let existing: Option<(i64, Option<String>)> = tx
                        .query_row(
                            "SELECT resource_version,deleted_at FROM vms WHERE vm_id=?1",
                            [vm_id.as_str()],
                            |row| Ok((row.get(0)?, row.get(1)?)),
                        )
                        .optional()?;
                    let staged_version = match existing {
                        None => {
                            if expected.get() != 1 {
                                return Err(StoreError::InvalidDomain(
                                    "MIGRATION_PRECONDITION_FAILED: absent destination staging requires expected_vm_version=1".to_owned(),
                                ));
                            }
                            ResourceVersion::ONE
                        }
                        Some((_, None)) => {
                            return Err(StoreError::InvalidDomain(format!(
                                "MIGRATION_DEST_CONFLICT: destination vm {vm_id} already has a live definition"
                            )));
                        }
                        Some((current_version, Some(_))) => {
                            let current_version = resource_version(current_version)?;
                            if current_version != expected {
                                return Err(StoreError::StaleVersion {
                                    kind: "vm",
                                    id: vm_id.to_string(),
                                    expected: expected.get(),
                                    actual: current_version.get(),
                                });
                            }
                            if !staging_tombstone_is_exact_cleaned_row(&tx, vm_id, current_version)?
                            {
                                return Err(StoreError::InvalidDomain(format!(
                                    "MIGRATION_DEST_CONFLICT: destination vm {vm_id} has a non-staging tombstone"
                                )));
                            }
                            current_version
                                .next()
                                .map_err(|error| StoreError::InvalidDomain(error.to_string()))?
                        }
                    };
                    let mut staged_definition = definition.clone();
                    staged_definition.resource_version = staged_version;
                    staged_definition.requested_power_state = RequestedPowerState::Stopped;
                    staged_definition.observed_power_state = ObservedPowerState::Unknown;
                    let definition_json = serde_json::to_string(&staged_definition)?;
                    let fingerprint =
                        canonical_request_fingerprint(&serde_json::to_value(&staged_definition)?)?;
                    match existing {
                        None => {
                            tx.execute(
                                "INSERT INTO vms (vm_id,definition_json,requested_power_state,observed_power_state,resource_version) VALUES (?1,?2,?3,?4,?5)",
                                params![
                                    vm_id.as_str(),
                                    definition_json,
                                    requested_text(staged_definition.requested_power_state),
                                    observed_text(staged_definition.observed_power_state),
                                    version_i64(staged_version)?,
                                ],
                            )
                            .map_err(|error| map_constraint(error, "vm", vm_id.as_str()))?;
                        }
                        Some(_) => {
                            let changed = tx.execute(
                                "UPDATE vms SET definition_json=?1,requested_power_state=?2,observed_power_state=?3,resource_version=?4,deleted_at=NULL,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE vm_id=?5 AND resource_version=?6 AND deleted_at IS NOT NULL",
                                params![
                                    definition_json,
                                    requested_text(staged_definition.requested_power_state),
                                    observed_text(staged_definition.observed_power_state),
                                    version_i64(staged_version)?,
                                    vm_id.as_str(),
                                    version_i64(expected)?,
                                ],
                            )?;
                            if changed != 1 {
                                return Err(StoreError::Conflict {
                                    kind: "vm",
                                    id: vm_id.to_string(),
                                });
                            }
                            tx.execute("DELETE FROM attachments WHERE vm_id=?1", [vm_id.as_str()])?;
                        }
                    }
                    insert_attachments(&tx, &staged_definition)?;
                    staged_destination = Some((staged_definition, fingerprint, staged_version));
                }
                if staged_destination.is_none() {
                    let current = vm_version(&tx, vm_id)?;
                    if current != expected {
                        return Err(vm_version_error(&tx, vm_id, expected)?);
                    }
                }
                let active: Option<String> = tx
                    .query_row(
                        "SELECT migration_id FROM migration_records WHERE active=1 AND vm_id=?1",
                        [vm_id.as_str()],
                        |row| row.get(0),
                    )
                    .optional()?;
                if let Some(active) = active {
                    return Err(StoreError::Conflict {
                        kind: "migration",
                        id: active,
                    });
                }
                enforce_legacy_generation_fence(&tx, operation, request.metadata)?;
                tx.execute(
                    "INSERT INTO operations (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,status,retry_count,max_retries,requested_by,external_operation_id,request_unix_ms,legacy_generation) VALUES (?1,?2,?3,NULL,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                    params![operation.id.as_str(), operation_kind_text(operation.kind), vm_id.as_str(), operation.request_fingerprint, request_json, operation_status_text(operation.status), i64::from(operation.attempt_count), i64::from(operation.max_attempts), request.metadata.requested_by, request.metadata.external_operation_id, request.metadata.request_unix_ms, legacy_generation_i64(request.metadata.legacy_generation)?],
                ).map_err(|error| map_constraint(error, "operation", operation.id.as_str()))?;
                tx.execute(
                    "INSERT INTO idempotency_keys (scope,idempotency_key,request_fingerprint,operation_id,accepted_resource_version) VALUES (?1,?2,?3,?4,?5)",
                    params![request.idempotency_scope, request.idempotency_key.as_str(), operation.request_fingerprint, operation.id.as_str(), version_i64(expected)?],
                )?;
                tx.execute(
                    "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) VALUES (?1,(SELECT coalesce(max(sequence),0)+1 FROM events),?2,?3,'operation.accepted','{}')",
                    params![format!("{}:accepted", operation.id.as_str()), operation.id.as_str(), vm_id.as_str()],
                )?;
                tx.execute(
                    "INSERT INTO migration_records (migration_id,role,operation_id,vm_id,peer_node_id,mode,placement_generation,handoff_epoch,receiver_url,local_phase,active) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,'accepted',1)",
                    params![
                        migration_id.as_str(),
                        role.as_str(),
                        operation.id.as_str(),
                        vm_id.as_str(),
                        peer_node_id.as_str(),
                        mode.as_str(),
                        version_i64(placement_generation)?,
                        version_i64(handoff_epoch)?,
                        receiver_url,
                    ],
                )
                .map_err(|error| map_constraint(error, "migration", migration_id.as_str()))?;
                if let Some((staged_definition, fingerprint, staged_version)) = staged_destination {
                    tx.execute(
                        "INSERT INTO migration_destination_staging (migration_id,vm_id,operation_id,definition_fingerprint,definition_json,staged_vm_version,state) VALUES (?1,?2,?3,?4,?5,?6,'staged')",
                        params![
                            migration_id.as_str(),
                            vm_id.as_str(),
                            operation.id.as_str(),
                            fingerprint,
                            serde_json::to_string(&staged_definition)?,
                            version_i64(staged_version)?,
                        ],
                    )
                    .map_err(|error| map_constraint(error, "migration", migration_id.as_str()))?;
                }
            }
            MigrationAccept::Cancel {
                migration_id,
                vm_id,
                target_role,
                target_operation_id,
                placement_generation,
                handoff_epoch,
            } => {
                if operation.kind != OperationKind::CancelMigration
                    || operation.vm_id() != Some(vm_id)
                {
                    return Err(StoreError::InvalidDomain(
                        "CancelMigration acceptance requires a cancel_migration VM-subject operation"
                            .to_owned(),
                    ));
                }
                validate_positive_fence(placement_generation, "placement_generation")?;
                validate_positive_fence(handoff_epoch, "handoff_epoch")?;
                let deterministic = migration_cancel_operation_id(migration_id, target_role)
                    .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
                if deterministic != operation.id {
                    return Err(StoreError::InvalidDomain(
                        "cancel migration operation id must equal migration:{id}:cancel:{role}"
                            .to_owned(),
                    ));
                }
                let expected_target = migration_operation_id(migration_id, target_role)
                    .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
                if expected_target != *target_operation_id {
                    return Err(StoreError::InvalidDomain(
                        "cancel target_operation_id must equal migration:{id}:{role}".to_owned(),
                    ));
                }
                let current = vm_version(&tx, vm_id)?;
                if current != expected {
                    return Err(vm_version_error(&tx, vm_id, expected)?);
                }
                if let Some(existing) =
                    read_migration_record_by_key(&tx, migration_id, target_role)?
                {
                    if existing.operation_id != *target_operation_id
                        || existing.vm_id != *vm_id
                        || existing.placement_generation != placement_generation
                        || existing.handoff_epoch != handoff_epoch
                    {
                        return Err(StoreError::InvalidDomain(
                            "MIGRATION_PRECONDITION_FAILED: cancellation target identity or authority fence differs from the durable migration record".to_owned(),
                        ));
                    }
                }
                enforce_legacy_generation_fence(&tx, operation, request.metadata)?;
                tx.execute(
                    "INSERT INTO operations (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,status,retry_count,max_retries,requested_by,external_operation_id,request_unix_ms,legacy_generation) VALUES (?1,?2,?3,NULL,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                    params![operation.id.as_str(), operation_kind_text(operation.kind), vm_id.as_str(), operation.request_fingerprint, request_json, operation_status_text(operation.status), i64::from(operation.attempt_count), i64::from(operation.max_attempts), request.metadata.requested_by, request.metadata.external_operation_id, request.metadata.request_unix_ms, legacy_generation_i64(request.metadata.legacy_generation)?],
                ).map_err(|error| map_constraint(error, "operation", operation.id.as_str()))?;
                tx.execute(
                    "INSERT INTO idempotency_keys (scope,idempotency_key,request_fingerprint,operation_id,accepted_resource_version) VALUES (?1,?2,?3,?4,?5)",
                    params![request.idempotency_scope, request.idempotency_key.as_str(), operation.request_fingerprint, operation.id.as_str(), version_i64(expected)?],
                )?;
                tx.execute(
                    "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) VALUES (?1,(SELECT coalesce(max(sequence),0)+1 FROM events),?2,?3,'operation.accepted','{}')",
                    params![format!("{}:accepted", operation.id.as_str()), operation.id.as_str(), vm_id.as_str()],
                )?;
                tx.execute(
                    "INSERT INTO migration_cancellations (operation_id,migration_id,target_role,target_operation_id,vm_id,placement_generation,handoff_epoch) VALUES (?1,?2,?3,?4,?5,?6,?7)",
                    params![
                        operation.id.as_str(),
                        migration_id.as_str(),
                        target_role.as_str(),
                        target_operation_id.as_str(),
                        vm_id.as_str(),
                        version_i64(placement_generation)?,
                        version_i64(handoff_epoch)?,
                    ],
                )
                .map_err(|error| map_constraint(error, "migration cancellation", operation.id.as_str()))?;
            }
        }
        let accepted = read_operation(&tx, operation.id.as_str())?;
        tx.commit()?;
        Ok(AcceptedOperation {
            disposition: Acceptance::Accepted,
            operation: accepted,
            accepted_resource_version: expected,
        })
    }

    /// Read-only Core VM state observation. Never mutates any journal, VM,
    /// runtime, or lease state; the returned version is positive only when a
    /// row exists.
    pub fn observe_vm_core_state(&self, vm_id: &VmId) -> Result<VmCoreStateObservation> {
        let row: Option<(i64, String, String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT resource_version,requested_power_state,observed_power_state,deleted_at FROM vms WHERE vm_id=?1",
                [vm_id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((version, requested_raw, observed_raw, deleted_at)) = row else {
            return Ok(VmCoreStateObservation {
                vm_id: vm_id.clone(),
                status: VmCoreStateStatus::Absent,
                resource_version: None,
                requested_power_state: None,
                observed_power_state: None,
            });
        };
        let version = resource_version(version)?;
        let requested = parse_requested_power_state(&requested_raw)?;
        let observed = parse_observed_power_state(&observed_raw)?;
        let status = if deleted_at.is_some()
            && staging_tombstone_is_exact_cleaned_row(&self.conn, vm_id, version)?
        {
            VmCoreStateStatus::CleanStagingTombstone
        } else {
            VmCoreStateStatus::Found
        };
        Ok(VmCoreStateObservation {
            vm_id: vm_id.clone(),
            status,
            resource_version: Some(version),
            requested_power_state: Some(requested),
            observed_power_state: Some(observed),
        })
    }

    pub fn migration_destination_staging(
        &self,
        migration_id: &MigrationId,
        vm_id: &VmId,
    ) -> Result<Option<MigrationDestinationStaging>> {
        read_destination_staging_row(&self.conn, migration_id, vm_id)
    }

    /// Controlled pre-send cleanup of a staging-owned destination definition.
    /// Tombstones only the exact staging-owned live `vms` row (never physical
    /// deletion and never an unrelated VM), records the staging provenance as
    /// `cleaned`, and refuses after durable `receiver_ready_at`/send.
    pub fn cleanup_migration_destination_staging(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
    ) -> Result<MigrationRecord> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = require_migration_record(&tx, migration_id, MigrationRole::Destination)?;
        require_migration_operation_binding(&tx, &record, operation_id, None)?;
        if migration_pre_send_boundary_reached(&record) {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (post-send/post-receiver-ready staging cleanup forbidden)"
                ),
            });
        }
        if !record.active || record.terminal_at.is_some() {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!("{migration_id} (staging cleanup requires an active pre-send record)"),
            });
        }
        let expected_request = destination_staging_request_definition(&tx, &record.operation_id)?;
        let Some(staging) = read_destination_staging_row(&tx, migration_id, &record.vm_id)? else {
            if expected_request.is_some() {
                return Err(staging_conflict(
                    migration_id,
                    "staged destination definition provenance is missing at cleanup",
                ));
            }
            tx.commit()?;
            return Ok(record);
        };
        if staging.operation_id != record.operation_id {
            return Err(staging_conflict(
                migration_id,
                "destination staging row does not bind to the migration operation",
            ));
        }
        let staged = verify_destination_staging_definition(
            &tx,
            migration_id,
            &staging,
            expected_request.as_ref(),
        )?;
        match staging.state.as_str() {
            "activated" => {
                return Err(StoreError::Conflict {
                    kind: "migration",
                    id: format!("{migration_id} (activated staging cannot be cleaned)"),
                });
            }
            "cleaned" => {
                verify_cleaned_destination_staging_tombstone(&tx, migration_id, &staging, &staged)?;
                tx.commit()?;
                return Ok(record);
            }
            "staged" => {}
            other => {
                return Err(StoreError::Integrity(format!(
                    "unknown destination staging state {other}"
                )));
            }
        }
        if staging.cleaned_vm_version.is_some() || staging.activated_vm_version.is_some() {
            return Err(staging_conflict(
                migration_id,
                "staged destination provenance carries inconsistent cleanup/activation versions",
            ));
        }
        let current_version =
            verify_live_vm_matches_staged_definition(&tx, migration_id, &staging, &staged)?;
        let next = current_version
            .next()
            .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
        let changed = tx.execute(
            "UPDATE vms SET deleted_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),resource_version=?1,definition_json=json_set(definition_json,'$.resource_version',?1),updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE vm_id=?2 AND resource_version=?3 AND deleted_at IS NULL",
            params![
                version_i64(next)?,
                record.vm_id.as_str(),
                version_i64(current_version)?,
            ],
        )?;
        if changed != 1 {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!("{migration_id} (staging cleanup tombstone raced)"),
            });
        }
        tx.execute(
            "DELETE FROM attachments WHERE vm_id=?1",
            [record.vm_id.as_str()],
        )?;
        let changed = tx.execute(
            "UPDATE migration_destination_staging SET state='cleaned',cleaned_vm_version=?1,cleaned_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?2 AND operation_id=?3 AND vm_id=?4 AND state='staged' AND cleaned_vm_version IS NULL",
            params![
                version_i64(next)?,
                migration_id.as_str(),
                operation_id.as_str(),
                record.vm_id.as_str(),
            ],
        )?;
        if changed != 1 {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!("{migration_id} (staging provenance cleanup raced)"),
            });
        }
        let updated = require_migration_record(&tx, migration_id, MigrationRole::Destination)?;
        tx.commit()?;
        Ok(updated)
    }

    pub fn migration_record(
        &self,
        migration_id: &MigrationId,
        role: MigrationRole,
    ) -> Result<Option<MigrationRecord>> {
        read_migration_record_by_key(&self.conn, migration_id, role)
    }

    pub fn migration_record_by_operation(
        &self,
        operation_id: &OperationId,
    ) -> Result<Option<MigrationRecord>> {
        let raw: Option<RawMigrationRow> = self
            .conn
            .query_row(
                &format!("{MIGRATION_RECORD_SELECT} WHERE r.operation_id=?1"),
                [operation_id.as_str()],
                raw_migration_row,
            )
            .optional()?;
        raw.map(parse_migration_record).transpose()
    }

    pub fn active_migration_for_vm(&self, vm_id: &VmId) -> Result<Option<MigrationRecord>> {
        let raw: Option<RawMigrationRow> = self
            .conn
            .query_row(
                &format!("{MIGRATION_RECORD_SELECT} WHERE r.vm_id=?1 AND r.active=1"),
                [vm_id.as_str()],
                raw_migration_row,
            )
            .optional()?;
        raw.map(parse_migration_record).transpose()
    }

    pub fn list_migration_records(&self) -> Result<Vec<MigrationRecord>> {
        let mut statement = self.conn.prepare(&format!(
            "{MIGRATION_RECORD_SELECT} ORDER BY r.migration_id,r.role"
        ))?;
        let rows = statement.query_map([], raw_migration_row)?;
        let mut records = Vec::new();
        for row in rows {
            records.push(parse_migration_record(row?)?);
        }
        Ok(records)
    }

    /// Source-side unresolved intent query by `vm_id`, independent of process
    /// memory or legacy NodeCache.
    pub fn source_migration_intent_for_vm(&self, vm_id: &VmId) -> Result<Option<MigrationRecord>> {
        let raw: Option<RawMigrationRow> = self
            .conn
            .query_row(
                &format!("{MIGRATION_RECORD_SELECT} WHERE r.vm_id=?1 AND r.role='source' AND r.intent_recorded_at IS NOT NULL AND r.intent_cleared_at IS NULL ORDER BY r.created_at DESC, r.rowid DESC LIMIT 1"),
                [vm_id.as_str()],
                raw_migration_row,
            )
            .optional()?;
        raw.map(parse_migration_record).transpose()
    }

    /// Start-family fence oracle query: an unresolved source intent or a
    /// destination standby/receiver that has not been CP-activated blocks
    /// create/start/resume/reboot/automatic recovery.
    pub fn migration_start_fence_for_vm(
        &self,
        vm_id: &VmId,
    ) -> Result<Option<MigrationStartFence>> {
        // Source intent is retained across terminal completion when send was
        // invoked, and can also be unresolved before send. It is queried
        // independently of `active` so no completed/needs-attention source row
        // can ever become startable after a send.
        if let Some(record) = self.source_migration_intent_for_vm(vm_id)? {
            if record.has_unresolved_source_intent() {
                let restart_class = record.restart_class();
                return Ok(Some(MigrationStartFence {
                    migration_id: record.migration_id,
                    role: record.role,
                    operation_id: record.operation_id,
                    phase: record.local_phase,
                    restart_class,
                    reason: if record.send_invoked_at.is_some() {
                        "source migration send invoked; source must never resume"
                    } else {
                        "source migration intent is unresolved"
                    },
                }));
            }
        }
        if let Some(record) = self.active_migration_for_vm(vm_id)? {
            if record.role == MigrationRole::Destination && record.holds_start_fence() {
                let restart_class = record.restart_class();
                return Ok(Some(MigrationStartFence {
                    migration_id: record.migration_id,
                    role: record.role,
                    operation_id: record.operation_id,
                    phase: record.local_phase,
                    restart_class,
                    reason: "destination standby/prepared hint is not CP-activated",
                }));
            }
        }
        Ok(None)
    }

    pub fn unresolved_source_migration_intent(&self, vm_id: &VmId) -> Result<bool> {
        Ok(self.source_migration_intent_for_vm(vm_id)?.is_some())
    }

    pub fn prepared_destination_migration_for_vm(
        &self,
        vm_id: &VmId,
    ) -> Result<Option<MigrationRecord>> {
        let raw: Option<RawMigrationRow> = self
            .conn
            .query_row(
                &format!("{MIGRATION_RECORD_SELECT} WHERE r.vm_id=?1 AND r.role='destination' AND r.active=1 AND r.activated_at IS NULL AND r.local_phase NOT IN ('completed','refused','rolled_back') ORDER BY r.created_at DESC LIMIT 1"),
                [vm_id.as_str()],
                raw_migration_row,
            )
            .optional()?;
        raw.map(parse_migration_record).transpose()
    }

    pub fn migration_cancellation(
        &self,
        operation_id: &OperationId,
    ) -> Result<Option<MigrationCancellation>> {
        let raw: Option<RawCancellationRow> = self
            .conn
            .query_row(
                &format!("{MIGRATION_CANCELLATION_SELECT} WHERE operation_id=?1"),
                [operation_id.as_str()],
                raw_cancellation_row,
            )
            .optional()?;
        raw.map(parse_migration_cancellation).transpose()
    }

    pub fn migration_cancellations_for_target(
        &self,
        target_operation_id: &OperationId,
    ) -> Result<Vec<MigrationCancellation>> {
        let mut statement = self.conn.prepare(&format!(
            "{MIGRATION_CANCELLATION_SELECT} WHERE target_operation_id=?1 ORDER BY requested_at,operation_id"
        ))?;
        let rows = statement.query_map([target_operation_id.as_str()], raw_cancellation_row)?;
        let mut values = Vec::new();
        for row in rows {
            values.push(parse_migration_cancellation(row?)?);
        }
        Ok(values)
    }

    pub fn pending_migration_cancellation(
        &self,
        target_operation_id: &OperationId,
    ) -> Result<Option<MigrationCancellation>> {
        Ok(self
            .migration_cancellations_for_target(target_operation_id)?
            .into_iter()
            .find(|cancellation| cancellation.consumed_at.is_none()))
    }

    /// Consumes the dispatch-scoped cancellation marker at a safe point. The
    /// first consumer records the outcome; an exact replay returns the stored
    /// marker, and a conflicting outcome is refused.
    pub fn consume_migration_cancellation(
        &mut self,
        operation_id: &OperationId,
        target_operation_id: &OperationId,
        outcome: MigrationCancellationOutcome,
    ) -> Result<MigrationCancellation> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = read_migration_cancellation(&tx, operation_id)?.ok_or_else(|| {
            StoreError::NotFound {
                kind: "migration cancellation",
                id: operation_id.to_string(),
            }
        })?;
        if existing.target_operation_id != *target_operation_id {
            return Err(StoreError::InvalidDomain(
                "MIGRATION_PRECONDITION_FAILED: cancellation target operation differs from the durable marker".to_owned(),
            ));
        }
        let target_record =
            read_migration_record_by_key(&tx, &existing.migration_id, existing.target_role)?;
        if let Some(record) = &target_record {
            if record.operation_id != existing.target_operation_id
                || record.vm_id != existing.vm_id
                || record.placement_generation != existing.placement_generation
                || record.handoff_epoch != existing.handoff_epoch
            {
                return Err(StoreError::InvalidDomain(
                    "MIGRATION_PRECONDITION_FAILED: cancellation target identity or authority fence differs from the durable migration record".to_owned(),
                ));
            }
            if outcome == MigrationCancellationOutcome::PreSendRollback
                && migration_pre_send_boundary_reached(record)
            {
                return Err(StoreError::Conflict {
                    kind: "migration cancellation",
                    id: format!(
                        "{operation_id} (pre-send rollback forbidden after send/receiver-ready boundary)"
                    ),
                });
            }
        }
        if let Some(stored_outcome) = existing.outcome {
            if stored_outcome == outcome {
                tx.commit()?;
                return Ok(existing);
            }
            return Err(StoreError::Conflict {
                kind: "migration cancellation",
                id: operation_id.to_string(),
            });
        }
        tx.execute(
            "UPDATE migration_cancellations SET consumed_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),outcome=?1 WHERE operation_id=?2 AND consumed_at IS NULL AND outcome IS NULL",
            params![outcome.as_str(), operation_id.as_str()],
        )?;
        let updated = read_migration_cancellation(&tx, operation_id)?.ok_or_else(|| {
            StoreError::Integrity("updated cancellation marker is missing".to_owned())
        })?;
        tx.commit()?;
        Ok(updated)
    }

    /// Records the durable source intent before any `send_migration` call.
    /// Preconditions are fenced in the same transaction: the record must be
    /// the source role, active, and its operation must still be claimed
    /// (`running` with the matching attempt token when supplied).
    pub fn record_migration_source_intent(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        attempt_token: Option<&str>,
    ) -> Result<MigrationRecord> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = require_migration_record(&tx, migration_id, MigrationRole::Source)?;
        require_migration_operation_binding(&tx, &record, operation_id, attempt_token)?;
        if record.role != MigrationRole::Source {
            return Err(StoreError::InvalidDomain(
                "source intent is only valid for the source role".to_owned(),
            ));
        }
        if !record.active
            || record.terminal_at.is_some()
            || !matches!(
                record.local_phase,
                MigrationPhase::Accepted | MigrationPhase::Prepared
            )
        {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (source intent requires an active pre-send source record)"
                ),
            });
        }
        if record.send_invoked_at.is_some() {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: migration_id.to_string(),
            });
        }
        if record.intent_cleared_at.is_some() {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: migration_id.to_string(),
            });
        }
        if record.intent_recorded_at.is_none() {
            let changed = tx.execute(
                "UPDATE migration_records SET intent_recorded_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),local_phase='prepared',updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?1 AND role='source' AND intent_recorded_at IS NULL AND active=1 AND terminal_at IS NULL AND local_phase IN ('accepted','prepared')",
                [migration_id.as_str()],
            )?;
            if changed != 1 {
                return Err(StoreError::Conflict {
                    kind: "migration",
                    id: format!("{migration_id} (source intent transition raced)"),
                });
            }
        }
        let updated = require_migration_record(&tx, migration_id, MigrationRole::Source)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Persists the local send-invoked marker after the source intent is
    /// durable and immediately before/around invoking `send_migration`. A
    /// second write is an idempotent read; the executor independently refuses
    /// to invoke send twice when this marker is already set.
    pub fn record_migration_send_invoked(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        attempt_token: Option<&str>,
    ) -> Result<MigrationRecord> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = require_migration_record(&tx, migration_id, MigrationRole::Source)?;
        require_migration_operation_binding(&tx, &record, operation_id, attempt_token)?;
        if record.intent_recorded_at.is_none() {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!("{migration_id} (source intent not recorded)"),
            });
        }
        if !record.active
            || record.terminal_at.is_some()
            || !matches!(
                record.local_phase,
                MigrationPhase::Prepared | MigrationPhase::Transferring
            )
        {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (source send requires an active pre-send source record)"
                ),
            });
        }
        if record.send_invoked_at.is_none() {
            let changed = tx.execute(
                "UPDATE migration_records SET send_invoked_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),local_phase='transferring',updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?1 AND role='source' AND send_invoked_at IS NULL AND active=1 AND terminal_at IS NULL AND local_phase IN ('prepared','transferring')",
                [migration_id.as_str()],
            )?;
            if changed != 1 {
                return Err(StoreError::Conflict {
                    kind: "migration",
                    id: format!("{migration_id} (source send transition raced)"),
                });
            }
        }
        let updated = require_migration_record(&tx, migration_id, MigrationRole::Source)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Records the typed `MigrationSourceResumed` proof that the hypervisor
    /// resumed the source after a failed send. The source intent is cleared
    /// (the source is proven to be the live writer again), while the durable
    /// send-invoked marker is retained as evidence.
    ///
    /// The proof is only valid for an active, non-terminal source record in
    /// `transferring` before cutover/activation evidence exists. Stale proofs
    /// after cutover, NeedsAttention, cleanup, or terminalization fail closed
    /// and never alter the record.
    pub fn record_migration_source_resumed(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
    ) -> Result<MigrationRecord> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = require_migration_record(&tx, migration_id, MigrationRole::Source)?;
        require_migration_operation_binding(&tx, &record, operation_id, None)?;
        if !record.active
            || record.terminal_at.is_some()
            || record.local_phase != MigrationPhase::Transferring
            || record.send_invoked_at.is_none()
            || record.cutover_observed_at.is_some()
            || record.activation_observed_at.is_some()
            || record.activated_at.is_some()
            || record.intent_recorded_at.is_none()
            || record.intent_cleared_at.is_some()
        {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (source resumed proof requires an active transferring pre-cutover source with unresolved intent)"
                ),
            });
        }
        let changed = tx.execute(
            "UPDATE migration_records SET intent_cleared_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),intent_clear_reason='source_resumed',local_phase='rolled_back',active=0,terminal_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?1 AND role='source' AND active=1 AND terminal_at IS NULL AND local_phase='transferring' AND send_invoked_at IS NOT NULL AND cutover_observed_at IS NULL AND activation_observed_at IS NULL AND activated_at IS NULL AND intent_recorded_at IS NOT NULL AND intent_cleared_at IS NULL",
            [migration_id.as_str()],
        )?;
        if changed != 1 {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!("{migration_id} (source resumed transition raced)"),
            });
        }
        let updated = require_migration_record(&tx, migration_id, MigrationRole::Source)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Records the typed `MIGRATION_TIMEOUT_CANCELED` proof that a
    /// `vm.send-migration` timed out under Cloud Hypervisor's `Cancel`
    /// strategy and the hypervisor resumed the source, leaving it
    /// authoritative. Like [`Self::record_migration_source_resumed`], only an
    /// active transferring pre-cutover source with unresolved intent qualifies;
    /// the distinct `intent_clear_reason` preserves the typed timeout reason on
    /// replay without a schema change.
    pub fn record_migration_timeout_canceled(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
    ) -> Result<MigrationRecord> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = require_migration_record(&tx, migration_id, MigrationRole::Source)?;
        require_migration_operation_binding(&tx, &record, operation_id, None)?;
        if !record.active
            || record.terminal_at.is_some()
            || record.local_phase != MigrationPhase::Transferring
            || record.send_invoked_at.is_none()
            || record.cutover_observed_at.is_some()
            || record.activation_observed_at.is_some()
            || record.activated_at.is_some()
            || record.intent_recorded_at.is_none()
            || record.intent_cleared_at.is_some()
        {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (timeout-canceled source proof requires an active transferring pre-cutover source with unresolved intent)"
                ),
            });
        }
        let changed = tx.execute(
            "UPDATE migration_records SET intent_cleared_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),intent_clear_reason='timeout_canceled',local_phase='rolled_back',active=0,terminal_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?1 AND role='source' AND active=1 AND terminal_at IS NULL AND local_phase='transferring' AND send_invoked_at IS NOT NULL AND cutover_observed_at IS NULL AND activation_observed_at IS NULL AND activated_at IS NULL AND intent_recorded_at IS NOT NULL AND intent_cleared_at IS NULL",
            [migration_id.as_str()],
        )?;
        if changed != 1 {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!("{migration_id} (timeout-canceled source transition raced)"),
            });
        }
        let updated = require_migration_record(&tx, migration_id, MigrationRole::Source)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Clears a source intent only when send was provably never invoked and
    /// the record is still in an active pre-send `accepted`/`prepared` phase.
    /// Active `cleanup_pending` and `needs_attention` records must use their
    /// explicit cleanup/finalization paths instead of bypassing quarantine.
    pub fn clear_migration_source_intent_pre_send(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        reason: &str,
    ) -> Result<MigrationRecord> {
        if reason.trim().is_empty() {
            return Err(StoreError::InvalidDomain(
                "pre-send source intent clear requires a non-empty reason".to_owned(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = require_migration_record(&tx, migration_id, MigrationRole::Source)?;
        require_migration_operation_binding(&tx, &record, operation_id, None)?;
        if !record.active
            || record.terminal_at.is_some()
            || !matches!(
                record.local_phase,
                MigrationPhase::Accepted | MigrationPhase::Prepared
            )
            || migration_pre_send_boundary_reached(&record)
            || record.send_invoked_at.is_some()
            || record.intent_recorded_at.is_none()
            || record.intent_cleared_at.is_some()
        {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (pre-send intent clear requires an active non-terminal pre-send source with unresolved intent)"
                ),
            });
        }
        let changed = tx.execute(
            "UPDATE migration_records SET intent_cleared_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),intent_clear_reason=?1,local_phase='rolled_back',active=0,terminal_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?2 AND role='source' AND active=1 AND terminal_at IS NULL AND local_phase IN ('accepted','prepared') AND send_invoked_at IS NULL AND cutover_observed_at IS NULL AND activation_observed_at IS NULL AND activated_at IS NULL AND intent_recorded_at IS NOT NULL AND intent_cleared_at IS NULL",
            params![reason, migration_id.as_str()],
        )?;
        if changed != 1 {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!("{migration_id} (pre-send source intent clear raced)"),
            });
        }
        let updated = require_migration_record(&tx, migration_id, MigrationRole::Source)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Commit the durable destination preparation marker immediately before
    /// creating standby resources. Replaying a record past `Accepted` must
    /// fail closed to inspection instead of re-preparing or confusing a
    /// partial standby for a fresh destination conflict.
    pub fn record_migration_standby_preparing(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        attempt_token: Option<&str>,
    ) -> Result<MigrationRecord> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = require_migration_record(&tx, migration_id, MigrationRole::Destination)?;
        require_migration_operation_binding(&tx, &record, operation_id, attempt_token)?;
        if record.role != MigrationRole::Destination {
            return Err(StoreError::InvalidDomain(
                "standby preparation is only valid for the destination role".to_owned(),
            ));
        }
        if record.receiver_ready_at.is_some()
            || matches!(
                record.local_phase,
                MigrationPhase::Transferring
                    | MigrationPhase::CutoverObserved
                    | MigrationPhase::Activated
                    | MigrationPhase::Completed
                    | MigrationPhase::Refused
                    | MigrationPhase::RolledBack
                    | MigrationPhase::CleanupPending
                    | MigrationPhase::NeedsAttention
            )
        {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!("{migration_id} (destination already progressed)"),
            });
        }
        if record.local_phase == MigrationPhase::Accepted {
            tx.execute(
                "UPDATE migration_records SET local_phase='prepared',updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?1 AND role='destination' AND local_phase='accepted' AND active=1 AND receiver_ready_at IS NULL",
                [migration_id.as_str()],
            )?;
        }
        let updated = require_migration_record(&tx, migration_id, MigrationRole::Destination)?;
        tx.commit()?;
        Ok(updated)
    }

    pub fn record_migration_receiver_ready(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        attempt_token: Option<&str>,
    ) -> Result<MigrationRecord> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = require_migration_record(&tx, migration_id, MigrationRole::Destination)?;
        require_migration_operation_binding(&tx, &record, operation_id, attempt_token)?;
        if !record.active
            || record.terminal_at.is_some()
            || !matches!(
                record.local_phase,
                MigrationPhase::Accepted | MigrationPhase::Prepared
            )
            || record.receive_started_at.is_some()
            || record.receive_completed_at.is_some()
            || record.cutover_observed_at.is_some()
            || record.activation_observed_at.is_some()
            || record.activated_at.is_some()
        {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (receiver readiness requires an active pre-transfer destination)"
                ),
            });
        }
        if record.receiver_ready_at.is_none() {
            tx.execute(
                "UPDATE migration_records SET receiver_ready_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),local_phase='prepared',updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?1 AND role='destination' AND receiver_ready_at IS NULL AND active=1",
                [migration_id.as_str()],
            )?;
        }
        let updated = require_migration_record(&tx, migration_id, MigrationRole::Destination)?;
        tx.commit()?;
        Ok(updated)
    }

    pub fn record_migration_receive_started(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        attempt_token: Option<&str>,
    ) -> Result<MigrationRecord> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = require_migration_record(&tx, migration_id, MigrationRole::Destination)?;
        require_migration_operation_binding(&tx, &record, operation_id, attempt_token)?;
        if record.receiver_ready_at.is_none() {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!("{migration_id} (receiver not ready)"),
            });
        }
        if !record.active
            || record.terminal_at.is_some()
            || !matches!(
                record.local_phase,
                MigrationPhase::Prepared | MigrationPhase::Transferring
            )
            || record.receive_completed_at.is_some()
            || record.cutover_observed_at.is_some()
            || record.activation_observed_at.is_some()
            || record.activated_at.is_some()
        {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!("{migration_id} (receive start requires an active prepared receiver)"),
            });
        }
        if record.receive_started_at.is_none() {
            tx.execute(
                "UPDATE migration_records SET receive_started_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),local_phase='transferring',updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?1 AND role='destination' AND receive_started_at IS NULL AND active=1",
                [migration_id.as_str()],
            )?;
        }
        let updated = require_migration_record(&tx, migration_id, MigrationRole::Destination)?;
        tx.commit()?;
        Ok(updated)
    }

    pub fn record_migration_receive_completed(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        attempt_token: Option<&str>,
    ) -> Result<MigrationRecord> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = require_migration_record(&tx, migration_id, MigrationRole::Destination)?;
        require_migration_operation_binding(&tx, &record, operation_id, attempt_token)?;
        if record.send_invoked_at.is_some() {
            return Err(StoreError::InvalidDomain(
                "destination record cannot carry source send marker".to_owned(),
            ));
        }
        if !record.active
            || record.terminal_at.is_some()
            || record.local_phase != MigrationPhase::Transferring
            || record.receiver_ready_at.is_none()
            || record.receive_started_at.is_none()
            || record.receive_completed_at.is_some()
            || record.cutover_observed_at.is_some()
            || record.activation_observed_at.is_some()
            || record.activated_at.is_some()
        {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (receive completion requires an active transferring destination awaiting receive completion)"
                ),
            });
        }
        let changed = tx.execute(
            "UPDATE migration_records SET receive_completed_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),cutover_observed_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),local_phase='cutover_observed',updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?1 AND role='destination' AND active=1 AND terminal_at IS NULL AND local_phase='transferring' AND receiver_ready_at IS NOT NULL AND receive_started_at IS NOT NULL AND receive_completed_at IS NULL AND cutover_observed_at IS NULL AND activation_observed_at IS NULL AND activated_at IS NULL",
            [migration_id.as_str()],
        )?;
        if changed != 1 {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!("{migration_id} (receive completion transition raced)"),
            });
        }
        let updated = require_migration_record(&tx, migration_id, MigrationRole::Destination)?;
        tx.commit()?;
        Ok(updated)
    }

    pub fn record_migration_cutover_observed(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        attempt_token: Option<&str>,
    ) -> Result<MigrationRecord> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = require_migration_record(&tx, migration_id, MigrationRole::Source)?;
        require_migration_operation_binding(&tx, &record, operation_id, attempt_token)?;
        if !record.active
            || record.terminal_at.is_some()
            || record.local_phase != MigrationPhase::Transferring
            || record.send_invoked_at.is_none()
            || record.cutover_observed_at.is_some()
            || record.activation_observed_at.is_some()
            || record.activated_at.is_some()
            || record.intent_recorded_at.is_none()
            || record.intent_cleared_at.is_some()
        {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (cutover observation requires an active transferring source after send)"
                ),
            });
        }
        let changed = tx.execute(
            "UPDATE migration_records SET cutover_observed_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),local_phase='cutover_observed',updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?1 AND role='source' AND active=1 AND terminal_at IS NULL AND local_phase='transferring' AND send_invoked_at IS NOT NULL AND cutover_observed_at IS NULL AND activation_observed_at IS NULL AND activated_at IS NULL AND intent_recorded_at IS NOT NULL AND intent_cleared_at IS NULL",
            [migration_id.as_str()],
        )?;
        if changed != 1 {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!("{migration_id} (cutover observation transition raced)"),
            });
        }
        let updated = require_migration_record(&tx, migration_id, MigrationRole::Source)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Destination activation observation. CP activation/promotion is a
    /// separate authority; activation cannot be observed before receive
    /// completion, so a destination that is merely running without CP proof
    /// remains fenced.
    pub fn record_migration_activation_observed(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        attempt_token: Option<&str>,
    ) -> Result<MigrationRecord> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = require_migration_record(&tx, migration_id, MigrationRole::Destination)?;
        require_migration_operation_binding(&tx, &record, operation_id, attempt_token)?;
        if !record.active
            || record.terminal_at.is_some()
            || record.local_phase != MigrationPhase::CutoverObserved
            || record.receive_completed_at.is_none()
            || record.activation_observed_at.is_some()
            || record.activated_at.is_some()
        {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (activation observation requires an active cutover-observed destination after receive completion)"
                ),
            });
        }
        let changed = tx.execute(
            "UPDATE migration_records SET activation_observed_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),local_phase='activated',updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?1 AND role='destination' AND active=1 AND terminal_at IS NULL AND local_phase='cutover_observed' AND receive_completed_at IS NOT NULL AND activation_observed_at IS NULL AND activated_at IS NULL",
            [migration_id.as_str()],
        )?;
        if changed != 1 {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!("{migration_id} (activation observation transition raced)"),
            });
        }
        let updated = require_migration_record(&tx, migration_id, MigrationRole::Destination)?;
        tx.commit()?;
        Ok(updated)
    }

    pub fn record_migration_activated(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        attempt_token: Option<&str>,
    ) -> Result<MigrationRecord> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = require_migration_record(&tx, migration_id, MigrationRole::Destination)?;
        require_migration_operation_binding(&tx, &record, operation_id, attempt_token)?;
        if !record.active
            || record.terminal_at.is_some()
            || record.local_phase != MigrationPhase::Activated
            || record.receive_completed_at.is_none()
            || record.activation_observed_at.is_none()
            || record.activated_at.is_some()
        {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (activation requires an active activated destination with observed activation proof)"
                ),
            });
        }
        let activation_staging = prepare_destination_staging_activation(&tx, &record)?;
        let changed = tx.execute(
            "UPDATE migration_records SET activated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),local_phase='completed',active=0,terminal_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?1 AND role='destination' AND active=1 AND terminal_at IS NULL AND local_phase='activated' AND activated_at IS NULL AND activation_observed_at IS NOT NULL AND receive_completed_at IS NOT NULL",
            [migration_id.as_str()],
        )?;
        if changed != 1 {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!("{migration_id} (activation transition raced)"),
            });
        }
        promote_destination_staging(&tx, &record, activation_staging.as_ref())?;
        let updated = require_migration_record(&tx, migration_id, MigrationRole::Destination)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Terminal source completion at proven cutover. The source intent is
    /// deliberately retained (never cleared) because the source must never
    /// resume after send.
    pub fn record_migration_source_completed(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        attempt_token: Option<&str>,
    ) -> Result<MigrationRecord> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = require_migration_record(&tx, migration_id, MigrationRole::Source)?;
        require_migration_operation_binding(&tx, &record, operation_id, attempt_token)?;
        if !record.active
            || record.terminal_at.is_some()
            || record.local_phase != MigrationPhase::CutoverObserved
            || record.send_invoked_at.is_none()
            || record.cutover_observed_at.is_none()
        {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (source completion requires an active cutover-observed source with send and cutover proof)"
                ),
            });
        }
        let changed = tx.execute(
            "UPDATE migration_records SET local_phase='completed',active=0,terminal_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?1 AND role='source' AND active=1 AND terminal_at IS NULL AND local_phase='cutover_observed' AND send_invoked_at IS NOT NULL AND cutover_observed_at IS NOT NULL",
            [migration_id.as_str()],
        )?;
        if changed != 1 {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!("{migration_id} (source completion transition raced)"),
            });
        }
        let updated = require_migration_record(&tx, migration_id, MigrationRole::Source)?;
        tx.commit()?;
        Ok(updated)
    }

    pub fn record_migration_refused(
        &mut self,
        migration_id: &MigrationId,
        role: MigrationRole,
        operation_id: &OperationId,
        code: &str,
        reason: &str,
    ) -> Result<MigrationRecord> {
        if code.trim().is_empty() || reason.trim().is_empty() {
            return Err(StoreError::InvalidDomain(
                "migration refusal requires a non-empty code and reason".to_owned(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = require_migration_record(&tx, migration_id, role)?;
        require_migration_operation_binding(&tx, &record, operation_id, None)?;
        if migration_pre_send_boundary_reached(&record) {
            // Post-send / post-receiver-ready failures cannot roll back to
            // Refused; they must converge through needs_attention.
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (post-send/post-receiver-ready refusal must be needs_attention)"
                ),
            });
        }
        if record.terminal_at.is_none() {
            if role == MigrationRole::Source
                && record.intent_recorded_at.is_some()
                && record.intent_cleared_at.is_none()
            {
                // A proven pre-send refusal clears the source intent so the
                // VM is not left fenced against a start that never sent.
                tx.execute(
                    "UPDATE migration_records SET local_phase='refused',refusal_code=?1,refusal_reason=?2,intent_cleared_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),intent_clear_reason='refused_pre_send',active=0,terminal_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?3 AND role=?4 AND active=1 AND send_invoked_at IS NULL",
                    params![code, reason, migration_id.as_str(), role.as_str()],
                )?;
            } else {
                tx.execute(
                    "UPDATE migration_records SET local_phase='refused',refusal_code=?1,refusal_reason=?2,active=0,terminal_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?3 AND role=?4 AND active=1",
                    params![code, reason, migration_id.as_str(), role.as_str()],
                )?;
            }
        }
        let updated = require_migration_record(&tx, migration_id, role)?;
        tx.commit()?;
        Ok(updated)
    }

    pub fn record_migration_rolled_back(
        &mut self,
        migration_id: &MigrationId,
        role: MigrationRole,
        operation_id: &OperationId,
        reason: &str,
    ) -> Result<MigrationRecord> {
        if reason.trim().is_empty() {
            return Err(StoreError::InvalidDomain(
                "rollback requires a non-empty reason".to_owned(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = require_migration_record(&tx, migration_id, role)?;
        require_migration_operation_binding(&tx, &record, operation_id, None)?;
        if migration_pre_send_boundary_reached(&record) {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!("{migration_id} (post-send/post-receiver-ready rollback forbidden)"),
            });
        }
        if record.terminal_at.is_none() {
            if role == MigrationRole::Source && record.intent_recorded_at.is_some() {
                tx.execute(
                    "UPDATE migration_records SET local_phase='rolled_back',intent_cleared_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),intent_clear_reason=?1,active=0,terminal_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?2 AND role=?3 AND send_invoked_at IS NULL AND active=1",
                    params![reason, migration_id.as_str(), role.as_str()],
                )?;
            } else {
                tx.execute(
                    "UPDATE migration_records SET local_phase='rolled_back',active=0,terminal_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?1 AND role=?2 AND active=1",
                    params![migration_id.as_str(), role.as_str()],
                )?;
            }
        }
        let updated = require_migration_record(&tx, migration_id, role)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Enters the durable two-phase cleanup window for a provably pre-send
    /// refusal/rollback. The record remains active and non-terminal until the
    /// destructive standby cleanup is confirmed by a terminal Refused or
    /// RolledBack transition. Cleanup failure converges through
    /// `record_migration_needs_attention` while keeping the record active and
    /// resolvable.
    pub fn record_migration_cleanup_pending(
        &mut self,
        migration_id: &MigrationId,
        role: MigrationRole,
        operation_id: &OperationId,
        code: &str,
        reason: &str,
    ) -> std::result::Result<MigrationRecord, StoreError> {
        if reason.trim().is_empty() || code.trim().is_empty() {
            return Err(StoreError::InvalidDomain(
                "cleanup-pending transition requires a non-empty reason and non-empty code"
                    .to_owned(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = require_migration_record(&tx, migration_id, role)?;
        require_migration_operation_binding(&tx, &record, operation_id, None)?;
        if migration_pre_send_boundary_reached(&record) {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (post-send/post-receiver-ready cleanup pending forbidden)"
                ),
            });
        }
        if record.local_phase == MigrationPhase::CleanupPending {
            if !record.active || record.terminal_at.is_some() {
                return Err(StoreError::Conflict {
                    kind: "migration",
                    id: format!("{migration_id} (cleanup pending record is not active)"),
                });
            }
            if record.refusal_code.as_deref() != Some(code)
                || record.refusal_reason.as_deref() != Some(reason)
            {
                let changed = tx.execute(
                    "UPDATE migration_records SET refusal_code=?1,refusal_reason=?2,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?3 AND role=?4 AND local_phase='cleanup_pending' AND active=1 AND terminal_at IS NULL",
                    params![code, reason, migration_id.as_str(), role.as_str()],
                )?;
                if changed != 1 {
                    return Err(StoreError::Conflict {
                        kind: "migration",
                        id: format!("{migration_id} (cleanup pending refresh raced)"),
                    });
                }
            }
            let updated = require_migration_record(&tx, migration_id, role)?;
            tx.commit()?;
            return Ok(updated);
        }
        if !record.active
            || record.terminal_at.is_some()
            || !matches!(
                record.local_phase,
                MigrationPhase::Accepted
                    | MigrationPhase::Prepared
                    | MigrationPhase::NeedsAttention
            )
        {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (cleanup pending requires an active pre-send accepted/prepared/needs_attention record)"
                ),
            });
        }
        // A provably pre-send NeedsAttention record (for example a failed
        // standby cleanup) may re-enter the cleanup window. The boundary
        // guard above keeps post-send/post-receiver-ready NeedsAttention
        // quarantined. Clearing resolution evidence starts a fresh cleanup
        // attempt; the prior resolution remains in the migration event log.
        let changed = tx.execute(
            "UPDATE migration_records SET local_phase='cleanup_pending',refusal_code=?1,refusal_reason=?2,resolution_note=NULL,resolution_completed=NULL,resolution_recorded_at=NULL,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?3 AND role=?4 AND active=1 AND terminal_at IS NULL AND local_phase IN ('accepted','prepared','needs_attention')",
            params![code, reason, migration_id.as_str(), role.as_str()],
        )?;
        if changed != 1 {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!("{migration_id} (cleanup pending transition raced)"),
            });
        }
        let updated = require_migration_record(&tx, migration_id, role)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Parks an active non-terminal migration in durable NeedsAttention. A
    /// nullable code is retained in the signature for compatibility, but a
    /// non-empty code and reason are required together so the paired refusal
    /// columns can never be stored as (NULL, reason) or fail as a raw SQLite
    /// constraint error.
    pub fn record_migration_needs_attention(
        &mut self,
        migration_id: &MigrationId,
        role: MigrationRole,
        operation_id: &OperationId,
        code: Option<&str>,
        reason: &str,
    ) -> Result<MigrationRecord> {
        let Some(code) = code.filter(|value| !value.trim().is_empty()) else {
            return Err(StoreError::InvalidDomain(
                "needs-attention transition requires a non-empty code and reason".to_owned(),
            ));
        };
        if reason.trim().is_empty() {
            return Err(StoreError::InvalidDomain(
                "needs-attention transition requires a non-empty code and reason".to_owned(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = require_migration_record(&tx, migration_id, role)?;
        require_migration_operation_binding(&tx, &record, operation_id, None)?;
        if !record.active
            || record.terminal_at.is_some()
            || matches!(
                record.local_phase,
                MigrationPhase::Completed | MigrationPhase::Refused | MigrationPhase::RolledBack
            )
        {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (needs_attention requires an active non-terminal record)"
                ),
            });
        }
        if record.local_phase == MigrationPhase::NeedsAttention
            && record.refusal_code.as_deref() == Some(code)
            && record.refusal_reason.as_deref() == Some(reason)
        {
            tx.commit()?;
            return Ok(record);
        }
        let changed = if record.local_phase == MigrationPhase::NeedsAttention {
            tx.execute(
                "UPDATE migration_records SET refusal_code=?1,refusal_reason=?2,resolution_note=NULL,resolution_completed=NULL,resolution_recorded_at=NULL,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?3 AND role=?4 AND local_phase='needs_attention' AND active=1 AND terminal_at IS NULL",
                params![code, reason, migration_id.as_str(), role.as_str()],
            )?
        } else {
            tx.execute(
                "UPDATE migration_records SET local_phase='needs_attention',refusal_code=?1,refusal_reason=?2,resolution_note=NULL,resolution_completed=NULL,resolution_recorded_at=NULL,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?3 AND role=?4 AND active=1 AND terminal_at IS NULL AND local_phase NOT IN ('completed','refused','rolled_back')",
                params![code, reason, migration_id.as_str(), role.as_str()],
            )?
        };
        if changed != 1 {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!("{migration_id} (needs_attention transition raced)"),
            });
        }
        let updated = require_migration_record(&tx, migration_id, role)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Explicit operator resolution of a provably pre-send NeedsAttention
    /// record (for example a failed standby cleanup) to a terminal
    /// non-success phase (`Refused` or `RolledBack`) with durable evidence.
    ///
    /// Guard conditions:
    /// - `note` must be non-empty; `terminal_phase` must be `Refused` or
    ///   `RolledBack`;
    /// - the record must be the bound operation's active, non-terminal
    ///   `NeedsAttention` record with paired refusal evidence;
    /// - the role-appropriate post-send / receiver-ready markers must all be
    ///   absent (`!migration_pre_send_boundary_reached`). Post-send or
    ///   ambiguous NeedsAttention stays quarantined and can never be
    ///   terminalized, resumed, or rolled back here.
    ///
    /// Preserves the original refusal code/reason, stores the operator note as
    /// `resolution_note` with `resolution_completed = 0`, clears an unresolved
    /// source intent only because the failure is proven pre-send, frees the
    /// per-VM active slot, and emits a resolution event.
    pub fn finalize_migration_needs_attention_pre_send(
        &mut self,
        migration_id: &MigrationId,
        role: MigrationRole,
        operation_id: &OperationId,
        terminal_phase: MigrationPhase,
        note: &str,
    ) -> Result<MigrationRecord> {
        if note.trim().is_empty() {
            return Err(StoreError::InvalidDomain(
                "pre-send needs-attention resolution requires a non-empty note".to_owned(),
            ));
        }
        if !matches!(
            terminal_phase,
            MigrationPhase::Refused | MigrationPhase::RolledBack
        ) {
            return Err(StoreError::InvalidDomain(
                "pre-send needs-attention resolution must finalize to refused or rolled_back"
                    .to_owned(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = require_migration_record(&tx, migration_id, role)?;
        require_migration_operation_binding(&tx, &record, operation_id, None)?;
        if !record.active
            || record.terminal_at.is_some()
            || record.local_phase != MigrationPhase::NeedsAttention
        {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (resolution requires an active needs_attention record)"
                ),
            });
        }
        if migration_pre_send_boundary_reached(&record) {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (post-send/post-receiver-ready needs_attention is quarantined)"
                ),
            });
        }
        let has_refusal_evidence = record
            .refusal_code
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
            && record
                .refusal_reason
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty());
        if !has_refusal_evidence {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (pre-send resolution requires paired refusal evidence)"
                ),
            });
        }
        let intent_clear_reason = match terminal_phase {
            MigrationPhase::Refused => "refused_pre_send",
            MigrationPhase::RolledBack => "rolled_back_pre_send",
            _ => unreachable!("terminal phase validated above"),
        };
        let changed = tx.execute(
            "UPDATE migration_records SET local_phase=?1,resolution_note=?2,resolution_completed=0,resolution_recorded_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),intent_cleared_at=CASE WHEN role='source' AND intent_recorded_at IS NOT NULL AND intent_cleared_at IS NULL AND send_invoked_at IS NULL THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') ELSE intent_cleared_at END,intent_clear_reason=CASE WHEN role='source' AND intent_recorded_at IS NOT NULL AND intent_cleared_at IS NULL AND send_invoked_at IS NULL THEN ?3 ELSE intent_clear_reason END,active=0,terminal_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?4 AND role=?5 AND local_phase='needs_attention' AND active=1 AND terminal_at IS NULL",
            params![
                terminal_phase.as_str(),
                note,
                intent_clear_reason,
                migration_id.as_str(),
                role.as_str()
            ],
        )?;
        if changed != 1 {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!("{migration_id} (needs_attention pre-send resolution raced)"),
            });
        }
        let prior_events: i64 = tx.query_row(
            "SELECT count(*) FROM events WHERE kind='migration.needs_attention_resolved' AND operation_id=?1",
            [record.operation_id.as_str()],
            |row| row.get(0),
        )?;
        let payload = serde_json::json!({
            "migration_id": migration_id.as_str(),
            "role": role.as_str(),
            "completed": false,
            "terminal_phase": terminal_phase.as_str(),
            "note": note,
            "previous_local_phase": record.local_phase.as_str(),
            "refusal_code": record.refusal_code,
            "refusal_reason": record.refusal_reason,
            "receive_started_at": record.receive_started_at,
            "receive_completed_at": record.receive_completed_at,
            "cutover_observed_at": record.cutover_observed_at,
            "activation_observed_at": record.activation_observed_at,
            "activated_at": record.activated_at,
        });
        tx.execute(
            "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) VALUES (?1,(SELECT coalesce(max(sequence),0)+1 FROM events),?2,?3,'migration.needs_attention_resolved',?4)",
            params![
                format!(
                    "{}:migration-resolution:{}",
                    record.operation_id.as_str(),
                    prior_events + 1
                ),
                record.operation_id.as_str(),
                record.vm_id.as_str(),
                canonical_json(&payload)?,
            ],
        )?;
        let updated = require_migration_record(&tx, migration_id, role)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Resolves an active migration record after operator inspection without
    /// ever authorizing source resume. Only an explicit forward-completion
    /// resolution (destination/activated or VM deletion/destination selection)
    /// may clear the source intent.
    pub fn resolve_migration_needs_attention(
        &mut self,
        migration_id: &MigrationId,
        role: MigrationRole,
        operation_id: &OperationId,
        completed: bool,
        note: &str,
    ) -> Result<MigrationRecord> {
        if note.trim().is_empty() {
            return Err(StoreError::InvalidDomain(
                "migration resolution requires a non-empty note".to_owned(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = require_migration_record(&tx, migration_id, role)?;
        require_migration_operation_binding(&tx, &record, operation_id, None)?;
        if record.local_phase != MigrationPhase::NeedsAttention
            || !record.active
            || record.terminal_at.is_some()
        {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (resolution requires an active needs_attention record)"
                ),
            });
        }
        if completed {
            match role {
                MigrationRole::Destination if record.activated_at.is_none() => {
                    return Err(StoreError::Conflict {
                        kind: "migration",
                        id: format!(
                            "{migration_id} (destination completion requires activation proof)"
                        ),
                    });
                }
                MigrationRole::Source
                    if record.send_invoked_at.is_none() || record.cutover_observed_at.is_none() =>
                {
                    return Err(StoreError::Conflict {
                        kind: "migration",
                        id: format!(
                            "{migration_id} (source completion requires send and cutover proof)"
                        ),
                    });
                }
                _ => {}
            }
        }
        let changed = if completed {
            tx.execute(
                "UPDATE migration_records SET local_phase='completed',resolution_note=?1,resolution_completed=1,resolution_recorded_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),active=0,terminal_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?2 AND role=?3 AND local_phase='needs_attention' AND active=1",
                params![note, migration_id.as_str(), role.as_str()],
            )?
        } else {
            tx.execute(
                "UPDATE migration_records SET resolution_note=?1,resolution_completed=0,resolution_recorded_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?2 AND role=?3 AND local_phase='needs_attention' AND active=1",
                params![note, migration_id.as_str(), role.as_str()],
            )?
        };
        if changed != 1 {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!("{migration_id} (needs_attention resolution raced or was not active)"),
            });
        }
        let prior_events: i64 = tx.query_row(
            "SELECT count(*) FROM events WHERE kind='migration.needs_attention_resolved' AND operation_id=?1",
            [record.operation_id.as_str()],
            |row| row.get(0),
        )?;
        let payload = serde_json::json!({
            "migration_id": migration_id.as_str(),
            "role": role.as_str(),
            "completed": completed,
            "note": note,
            "previous_local_phase": record.local_phase.as_str(),
            "refusal_code": record.refusal_code,
            "refusal_reason": record.refusal_reason,
            "receive_started_at": record.receive_started_at,
            "receive_completed_at": record.receive_completed_at,
            "cutover_observed_at": record.cutover_observed_at,
            "activation_observed_at": record.activation_observed_at,
            "activated_at": record.activated_at,
        });
        tx.execute(
            "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) VALUES (?1,(SELECT coalesce(max(sequence),0)+1 FROM events),?2,?3,'migration.needs_attention_resolved',?4)",
            params![
                format!(
                    "{}:migration-resolution:{}",
                    record.operation_id.as_str(),
                    prior_events + 1
                ),
                record.operation_id.as_str(),
                record.vm_id.as_str(),
                canonical_json(&payload)?,
            ],
        )?;
        let updated = require_migration_record(&tx, migration_id, role)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Explicit forward-completion resolution for an active `NeedsAttention`
    /// record whose durable post-cutover proof is already present and has been
    /// re-verified by the caller.
    ///
    /// This is the only path that may turn a quarantined `NeedsAttention`
    /// record into a terminal `Completed` record. Normal progress transitions
    /// still reject active quarantine. Destination completion requires durable
    /// `receive_completed_at` plus `activation_observed_at` proofs and records
    /// `activated_at` if it was not already set; source completion requires
    /// durable `send_invoked_at` plus `cutover_observed_at` proofs and always
    /// retains the unresolved source intent (the source must never resume
    /// after send). Original refusal evidence is preserved and an explicit
    /// resolution event is emitted.
    pub fn resolve_migration_needs_attention_forward_complete(
        &mut self,
        migration_id: &MigrationId,
        role: MigrationRole,
        operation_id: &OperationId,
        note: &str,
    ) -> Result<MigrationRecord> {
        if note.trim().is_empty() {
            return Err(StoreError::InvalidDomain(
                "migration forward-completion resolution requires a non-empty note".to_owned(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = require_migration_record(&tx, migration_id, role)?;
        require_migration_operation_binding(&tx, &record, operation_id, None)?;
        if !record.active
            || record.terminal_at.is_some()
            || record.local_phase != MigrationPhase::NeedsAttention
        {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (forward-completion requires an active needs_attention record)"
                ),
            });
        }
        match role {
            MigrationRole::Destination
                if record.receive_completed_at.is_none()
                    || record.activation_observed_at.is_none() =>
            {
                return Err(StoreError::Conflict {
                    kind: "migration",
                    id: format!(
                        "{migration_id} (destination forward-completion requires receive-completed and activation-observed proofs)"
                    ),
                });
            }
            MigrationRole::Source
                if record.send_invoked_at.is_none()
                    || record.cutover_observed_at.is_none()
                    || record.intent_recorded_at.is_none()
                    || record.intent_cleared_at.is_some()
                    || record.intent_clear_reason.is_some() =>
            {
                return Err(StoreError::Conflict {
                    kind: "migration",
                    id: format!(
                        "{migration_id} (source forward-completion requires send-invoked, cutover-observed, and unresolved source intent proofs)"
                    ),
                });
            }
            _ => {}
        }
        let destination_activation_staging = if role == MigrationRole::Destination {
            Some(prepare_destination_staging_activation(&tx, &record)?)
        } else {
            None
        };
        let changed = match role {
            MigrationRole::Destination => tx.execute(
                "UPDATE migration_records SET activated_at=coalesce(activated_at,strftime('%Y-%m-%dT%H:%M:%fZ','now')),local_phase='completed',resolution_note=?1,resolution_completed=1,resolution_recorded_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),active=0,terminal_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?2 AND role='destination' AND local_phase='needs_attention' AND active=1 AND terminal_at IS NULL AND receive_completed_at IS NOT NULL AND activation_observed_at IS NOT NULL",
                params![note, migration_id.as_str()],
            )?,
            MigrationRole::Source => tx.execute(
                "UPDATE migration_records SET local_phase='completed',resolution_note=?1,resolution_completed=1,resolution_recorded_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),active=0,terminal_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?2 AND role='source' AND local_phase='needs_attention' AND active=1 AND terminal_at IS NULL AND send_invoked_at IS NOT NULL AND cutover_observed_at IS NOT NULL AND intent_recorded_at IS NOT NULL AND intent_cleared_at IS NULL AND intent_clear_reason IS NULL",
                params![note, migration_id.as_str()],
            )?,
        };
        if changed != 1 {
            return Err(StoreError::Conflict {
                kind: "migration",
                id: format!(
                    "{migration_id} (forward-completion resolution raced or was not active)"
                ),
            });
        }
        if let Some(activation_staging) = destination_activation_staging.as_ref() {
            promote_destination_staging(&tx, &record, activation_staging.as_ref())?;
        }
        let updated = require_migration_record(&tx, migration_id, role)?;
        let prior_events: i64 = tx.query_row(
            "SELECT count(*) FROM events WHERE kind='migration.needs_attention_resolved' AND operation_id=?1",
            [record.operation_id.as_str()],
            |row| row.get(0),
        )?;
        let payload = serde_json::json!({
            "migration_id": migration_id.as_str(),
            "role": role.as_str(),
            "completed": true,
            "note": note,
            "previous_local_phase": record.local_phase.as_str(),
            "refusal_code": updated.refusal_code,
            "refusal_reason": updated.refusal_reason,
            "send_invoked_at": updated.send_invoked_at,
            "receive_started_at": updated.receive_started_at,
            "receive_completed_at": updated.receive_completed_at,
            "cutover_observed_at": updated.cutover_observed_at,
            "activation_observed_at": updated.activation_observed_at,
            "activated_at": updated.activated_at,
        });
        tx.execute(
            "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) VALUES (?1,(SELECT coalesce(max(sequence),0)+1 FROM events),?2,?3,'migration.needs_attention_resolved',?4)",
            params![
                format!(
                    "{}:migration-resolution:{}",
                    record.operation_id.as_str(),
                    prior_events + 1
                ),
                record.operation_id.as_str(),
                record.vm_id.as_str(),
                canonical_json(&payload)?,
            ],
        )?;
        tx.commit()?;
        Ok(updated)
    }

    /// Resolves an existing scoped idempotency mapping without consulting VM
    /// state. This permits exact replay after later mutation or tombstoning.
    pub fn resolve_idempotency(
        &self,
        scope: &str,
        key: &IdempotencyKey,
        fingerprint: &str,
        request: &serde_json::Value,
    ) -> Result<Option<AcceptedOperation>> {
        let mapping: Option<(String, String, i64)> = self.conn.query_row(
            "SELECT request_fingerprint,operation_id,accepted_resource_version FROM idempotency_keys WHERE scope=?1 AND idempotency_key=?2",
            params![scope, key.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).optional()?;
        let Some((stored_fingerprint, operation_id, accepted_version)) = mapping else {
            return Ok(None);
        };
        if stored_fingerprint != fingerprint {
            return Err(StoreError::IdempotencyConflict {
                scope: scope.to_owned(),
                key: key.to_string(),
            });
        }
        let entry = read_operation_entry(&self.conn, &operation_id)?;
        if canonical_json(&entry.request)? != canonical_json(request)? {
            return Err(StoreError::Integrity(format!(
                "idempotency mapping for {operation_id} disagrees with its request"
            )));
        }
        Ok(Some(AcceptedOperation {
            disposition: Acceptance::Replay,
            operation: entry.operation,
            accepted_resource_version: resource_version(accepted_version)?,
        }))
    }

    /// ADR-053 O2a: same-operation retry for an online `ResizeVolume` that
    /// terminally recorded the typed partial state
    /// (`RESIZE_STORAGE_GROWN_DEVICE_PENDING`). Re-arms the exact existing
    /// operation to `accepted` while preserving its request/fingerprint,
    /// idempotency mapping, and durable step events. The next claim retries
    /// the execution; the runtime revalidates the exact stord claim/carrier
    /// size and retries only the device step.
    ///
    /// Returns `Ok(None)` when the operation is not a terminal partial online
    /// resize (so callers keep ordinary replay semantics); fails closed on
    /// mapping/fingerprint drift or a competing resize operation.
    pub fn rearm_partial_resize_operation(
        &mut self,
        id: &OperationId,
        scope: &str,
        key: &IdempotencyKey,
        fingerprint: &str,
    ) -> Result<Option<AcceptedOperation>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let entry = read_operation_entry(&tx, id.as_str())?;
        if entry.operation.kind != OperationKind::ResizeVolume
            || entry.operation.status != OperationStatus::Failed
            || entry
                .error
                .as_ref()
                .and_then(|error| error.get("code"))
                .and_then(|code| code.as_str())
                != Some("RESIZE_STORAGE_GROWN_DEVICE_PENDING")
        {
            tx.commit()?;
            return Ok(None);
        }
        let parsed = resize_volume_attachment_request(&entry.request)?;
        if !parsed.online {
            return Err(StoreError::InvalidDomain(
                "RESIZE_ONLINE_FIELDS_INVALID: partial resize rearm requires online=true"
                    .to_owned(),
            ));
        }
        if entry.operation.volume_id().map(|value| value.as_str())
            != Some(parsed.volume_id.as_str())
        {
            return Err(StoreError::InvalidDomain(
                "partial resize operation volume subject disagrees with request".to_owned(),
            ));
        }
        let mapping: Option<(String, String, i64)> = tx
            .query_row(
                "SELECT request_fingerprint,operation_id,accepted_resource_version FROM idempotency_keys WHERE scope=?1 AND idempotency_key=?2",
                params![scope, key.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((stored_fingerprint, mapped_id, accepted_version)) = mapping else {
            return Err(StoreError::Integrity(format!(
                "partial resize operation {id} has no idempotency mapping"
            )));
        };
        if mapped_id != id.as_str()
            || stored_fingerprint != fingerprint
            || entry.operation.request_fingerprint != fingerprint
            || canonical_request_fingerprint(&entry.request)? != fingerprint
        {
            return Err(StoreError::Integrity(format!(
                "partial resize operation {id} idempotency mapping/fingerprint disagrees"
            )));
        }
        if has_competing_resize_conflict(&tx, &parsed.volume_id, id.as_str())? {
            return Err(StoreError::InvalidDomain(format!(
                "RESIZE_OPERATION_CONFLICT: volume {} already has another active or device-pending resize operation",
                parsed.volume_id
            )));
        }
        let changed = tx.execute(
            "UPDATE operations SET status='accepted',result_json=NULL,error_json=NULL,retry_count=0,active_attempt_token=NULL,completed_attempt_token=NULL,completed_at=NULL WHERE operation_id=?1 AND status='failed' AND error_json IS NOT NULL AND completed_at IS NOT NULL",
            [id.as_str()],
        )?;
        if changed != 1 {
            return Err(StoreError::Conflict {
                kind: "operation",
                id: id.to_string(),
            });
        }
        let rearm_event_id =
            next_labeled_event_id(&tx, id.as_str(), "operation.rearmed", "rearmed")?;
        tx.execute(
            "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) VALUES (?1,(SELECT coalesce(max(sequence),0)+1 FROM events),?2,?3,'operation.rearmed',?4)",
            params![
                rearm_event_id,
                id.as_str(),
                entry.operation.vm_id().map(VmId::as_str),
                canonical_json(&serde_json::json!({
                    "code": "RESIZE_STORAGE_GROWN_DEVICE_PENDING",
                    "operation_id": id.as_str(),
                }))?,
            ],
        )?;
        let operation = read_operation(&tx, id.as_str())?;
        let accepted_resource_version = resource_version(accepted_version)?;
        tx.commit()?;
        Ok(Some(AcceptedOperation {
            disposition: Acceptance::Replay,
            operation,
            accepted_resource_version,
        }))
    }

    pub fn operation(&self, id: &OperationId) -> Result<Operation> {
        read_operation(&self.conn, id.as_str())
    }

    pub fn operation_entry(&self, id: &OperationId) -> Result<OperationJournalEntry> {
        read_operation_entry(&self.conn, id.as_str())
    }

    /// Latest CreateVm operation state for one VM (`None` when the VM has no
    /// journaled create). Read-only; used by the agent's create-vs-redrive
    /// dispatch routing and P1 telemetry derivation.
    pub fn latest_create_state(&self, vm_id: &VmId) -> Result<Option<LatestCreateState>> {
        read_latest_create_state(&self.conn, vm_id)
    }

    /// Latest CreateVm operation state for every LIVE VM, ordered by vm id.
    /// One store call (no per-VM actor round trips); the P1 telemetry loop
    /// calls this each report cycle.
    pub fn latest_create_states(&self) -> Result<Vec<(VmId, Option<LatestCreateState>)>> {
        let mut statement = self
            .conn
            .prepare("SELECT vm_id FROM vms WHERE deleted_at IS NULL ORDER BY vm_id")?;
        let vm_ids = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        vm_ids
            .iter()
            .map(|id| {
                let vm_id = vm_id_type(id.clone())?;
                let state = read_latest_create_state(&self.conn, &vm_id)?;
                Ok((vm_id, state))
            })
            .collect()
    }

    /// #368 C1 requeue primitive: insert a NEW CreateVm-kind operation (in
    /// `accepted` state) that re-drives a terminally failed create.
    ///
    /// All checks run in one Immediate transaction against the live journal:
    ///
    /// - scoped idempotency replay (a duplicate submission of the same
    ///   requeue converges on the one requeued operation — no unbounded
    ///   requeue from dispatcher retries);
    /// - the `vms` row must exist and be live (a tombstoned VM is refused —
    ///   ids are never reused, no resurrection);
    /// - the caller's `expected_vm_version` must CAS-match the live row (a
    ///   superseded spec can never be re-driven);
    /// - the VM must have a journaled create whose LATEST outcome is
    ///   terminally `failed`, and no incomplete create may exist (an
    ///   accepted/running create — including an InspectRequired one —
    ///   refuses the requeue);
    /// - the requeued operation's request envelope is derived inside the
    ///   transaction from the live row's definition, so the existing create
    ///   effector re-executes it residue-idempotently.
    ///
    /// The failed original stays terminal: requeue inserts a NEW operation
    /// and never mutates the old one.
    pub fn requeue_failed_create(
        &mut self,
        request: &RequeueCreateRequest<'_>,
    ) -> Result<AcceptedOperation> {
        if request.idempotency_scope.trim().is_empty() {
            return Err(StoreError::InvalidDomain(
                "idempotency scope must not be empty".to_owned(),
            ));
        }
        request
            .metadata
            .validate()
            .map_err(StoreError::InvalidDomain)?;
        if request
            .operation_id
            .as_str()
            .starts_with(LEGACY_OPERATION_ID_PREFIX)
            && request.metadata.legacy_generation.is_none()
        {
            return Err(StoreError::InvalidDomain(
                "legacy-provenance operation requires a legacy generation".to_owned(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Idempotency first: an exact replay of a prior requeue must resolve
        // even after later mutation or tombstoning (mirrors accept_operation).
        if let Some((fingerprint, operation_id, accepted_version)) = tx
            .query_row(
                "SELECT request_fingerprint,operation_id,accepted_resource_version FROM idempotency_keys WHERE scope=?1 AND idempotency_key=?2",
                params![request.idempotency_scope, request.idempotency_key.as_str()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?)),
            )
            .optional()?
        {
            let existing = read_operation_entry(&tx, &operation_id)?;
            if existing.operation.request_fingerprint != fingerprint {
                return Err(StoreError::IdempotencyConflict {
                    scope: request.idempotency_scope.to_owned(),
                    key: request.idempotency_key.to_string(),
                });
            }
            tx.commit()?;
            return Ok(AcceptedOperation {
                disposition: Acceptance::Replay,
                operation: existing.operation,
                accepted_resource_version: resource_version(accepted_version)?,
            });
        }
        // Live-row CAS. A tombstoned VM refuses the requeue outright: the id
        // is permanently occupied and must never be resurrected.
        let row: Option<(String, i64, Option<String>)> = tx
            .query_row(
                "SELECT definition_json,resource_version,deleted_at FROM vms WHERE vm_id=?1",
                [request.vm_id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?;
        let (definition_json, live_version, deleted_at) =
            row.ok_or_else(|| StoreError::NotFound {
                kind: "vm",
                id: request.vm_id.to_string(),
            })?;
        if deleted_at.is_some() {
            return Err(StoreError::NotFound {
                kind: "vm",
                id: request.vm_id.to_string(),
            });
        }
        let live_version = resource_version(live_version)?;
        if live_version != request.expected_vm_version {
            return Err(vm_version_error(
                &tx,
                request.vm_id,
                request.expected_vm_version,
            )?);
        }
        // No incomplete create may exist (this also covers an InspectRequired
        // requeued create: `running` refuses until the operator resolves it).
        if let Some((incomplete_id, _)) = latest_create_columns(&tx, request.vm_id, true)? {
            return Err(StoreError::Conflict {
                kind: "operation",
                id: incomplete_id,
            });
        }
        // The latest create must be terminally failed. A succeeded create
        // (duplicate dispatch) or an unsupported one refuses the requeue.
        let Some((latest_id, latest_status)) = latest_create_columns(&tx, request.vm_id, false)?
        else {
            return Err(StoreError::InvalidDomain(
                "VM has no journaled create operation to re-drive".to_owned(),
            ));
        };
        if latest_status != "failed" {
            return Err(StoreError::Conflict {
                kind: "operation",
                id: latest_id,
            });
        }
        // Derive the new create request from the live row: a fresh-create
        // shape (observed power state unknown — observed state is journal
        // bookkeeping, never an effector input) at the CAS'd version.
        let mut definition: VmDefinition = serde_json::from_str(&definition_json)?;
        definition.observed_power_state = ObservedPowerState::Unknown;
        validate_definition(&definition)?;
        let command = create_vm_command_shape(&definition);
        let request_value = serde_json::json!({
            "command": command,
            "expected_vm_version": live_version.get(),
        });
        let request_json = canonical_json(&request_value)?;
        let fingerprint = cellhv_core_types::canonical_request_fingerprint(&request_value)?;
        let operation = Operation {
            id: request.operation_id.clone(),
            kind: OperationKind::CreateVm,
            subject: OperationSubject::Vm(request.vm_id.clone()),
            status: OperationStatus::Accepted,
            request_fingerprint: fingerprint,
            attempt_count: 0,
            max_attempts: request.max_attempts,
        };
        validate_operation_for_acceptance(&operation)?;
        tx.execute(
            "INSERT INTO operations (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,status,retry_count,max_retries,requested_by,external_operation_id,request_unix_ms,legacy_generation) VALUES (?1,?2,?3,NULL,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            params![operation.id.as_str(), operation_kind_text(operation.kind), operation.vm_id().map(VmId::as_str), operation.request_fingerprint, request_json, operation_status_text(operation.status), i64::from(operation.attempt_count), i64::from(operation.max_attempts), request.metadata.requested_by, request.metadata.external_operation_id, request.metadata.request_unix_ms, legacy_generation_i64(request.metadata.legacy_generation)?],
        ).map_err(|error| map_constraint(error, "operation", operation.id.as_str()))?;
        tx.execute(
            "INSERT INTO idempotency_keys (scope,idempotency_key,request_fingerprint,operation_id,accepted_resource_version) VALUES (?1,?2,?3,?4,?5)",
            params![request.idempotency_scope, request.idempotency_key.as_str(), operation.request_fingerprint, operation.id.as_str(), version_i64(live_version)?],
        )?;
        tx.execute(
            "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) VALUES (?1,(SELECT coalesce(max(sequence),0)+1 FROM events),?2,?3,'operation.accepted',?4)",
            params![format!("{}:accepted", operation.id.as_str()), operation.id.as_str(), operation.vm_id().map(VmId::as_str), canonical_json(&serde_json::json!({"requeued_from": latest_id}))?],
        )?;
        let accepted = read_operation(&tx, operation.id.as_str())?;
        tx.commit()?;
        Ok(AcceptedOperation {
            disposition: Acceptance::Accepted,
            operation: accepted,
            accepted_resource_version: live_version,
        })
    }

    /// Returns operations whose durable outcome must be classified after a
    /// process restart. Ordering is stable to make recovery planning repeatable.
    pub fn list_incomplete_operations(&self) -> Result<Vec<OperationJournalEntry>> {
        let mut statement = self.conn.prepare(
            "SELECT operation_id FROM operations WHERE status IN ('accepted','running') ORDER BY accepted_at,operation_id",
        )?;
        let ids = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        ids.iter()
            .map(|id| read_operation_entry(&self.conn, id))
            .collect()
    }

    #[doc(hidden)]
    pub fn list_incomplete_execution_operations(
        &self,
    ) -> Result<Vec<IncompleteExecutionOperation>> {
        let mut statement = self.conn.prepare(
            "SELECT operation_id FROM operations WHERE status IN ('accepted','running') ORDER BY accepted_at,operation_id",
        )?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        rows.map(|row| {
            let id = row?;
            Ok(IncompleteExecutionOperation {
                entry: read_operation_entry(&self.conn, &id)?,
            })
        })
        .collect()
    }

    pub fn latest_recovery_assessment(
        &self,
        id: &OperationId,
    ) -> Result<Option<RecoveryAssessmentRecord>> {
        Ok(read_latest_recovery_assessment(&self.conn, id.as_str())?.map(|stored| stored.record))
    }

    /// Appends evidence about one fenced running attempt without resolving it.
    #[doc(hidden)]
    pub fn persist_observed_vm_state(
        &mut self,
        vm_id: &VmId,
        observed: cellhv_core_types::ObservedPowerState,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        let updated = tx.execute(
            "UPDATE vms SET observed_power_state=?1, definition_json=json_set(definition_json,'$.observed_power_state',?1), updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE vm_id=?2 AND deleted_at IS NULL",
            rusqlite::params![observed_text(observed), vm_id.as_str()],
        )?;
        if updated == 0 {
            return Err(StoreError::NotFound {
                kind: "vm",
                id: vm_id.as_str().to_string(),
            });
        }
        tx.commit()?;
        Ok(())
    }

    pub fn record_recovery_assessment(
        &mut self,
        id: &OperationId,
        attempt_token: &str,
        expected_revision: u64,
        classification: RecoveryClassification,
        disposition: RecoveryDisposition,
        evidence: &serde_json::Value,
    ) -> Result<RecordedRecoveryAssessment> {
        validate_attempt_token(attempt_token)?;
        validate_recovery_mapping(classification, disposition)?;
        if !evidence.is_object() {
            return Err(StoreError::InvalidDomain(
                "recovery evidence must be a JSON object".to_owned(),
            ));
        }
        let evidence_json = canonical_json(evidence)?;
        if evidence_json.len() > MAX_RECOVERY_EVIDENCE_BYTES {
            return Err(StoreError::InvalidDomain(
                "recovery evidence exceeds 16 KiB".to_owned(),
            ));
        }
        let evidence_fingerprint = hex::encode(Sha256::digest(evidence_json.as_bytes()));
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (status, active_token): (String, Option<String>) = tx
            .query_row(
                "SELECT status,active_attempt_token FROM operations WHERE operation_id=?1",
                [id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound {
                kind: "operation",
                id: id.to_string(),
            })?;
        if status != "running" || active_token.as_deref() != Some(attempt_token) {
            return Err(StoreError::Conflict {
                kind: "operation",
                id: id.to_string(),
            });
        }
        if let Some(existing) = read_recovery_assessment_by_fingerprint(
            &tx,
            id.as_str(),
            attempt_token,
            &evidence_fingerprint,
        )? {
            if existing.record.classification == classification
                && existing.record.disposition == disposition
                && canonical_json(&existing.record.evidence)? == evidence_json
            {
                tx.commit()?;
                return Ok(RecordedRecoveryAssessment {
                    disposition: AssessmentDisposition::Replay,
                    record: existing.record,
                });
            }
            return Err(StoreError::Integrity(format!(
                "recovery evidence fingerprint collision for {id}"
            )));
        }
        let latest = read_latest_recovery_assessment(&tx, id.as_str())?;
        let actual_revision = latest.as_ref().map_or(0, |stored| stored.record.revision);
        if actual_revision != expected_revision {
            return Err(StoreError::Conflict {
                kind: "recovery assessment",
                id: id.to_string(),
            });
        }
        let revision = actual_revision
            .checked_add(1)
            .ok_or_else(|| StoreError::InvalidDomain("recovery revision overflow".to_owned()))?;
        tx.execute(
            "INSERT INTO operation_recovery_assessments (operation_id,revision,active_attempt_token,classification,disposition,evidence_fingerprint,evidence_json) VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![id.as_str(), i64::try_from(revision).map_err(|_| StoreError::InvalidDomain("recovery revision exceeds SQLite range".to_owned()))?, attempt_token, recovery_classification_text(classification), recovery_disposition_text(disposition), evidence_fingerprint, evidence_json],
        )?;
        let operation = read_operation(&tx, id.as_str())?;
        tx.execute(
            "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) VALUES (?1,(SELECT coalesce(max(sequence),0)+1 FROM events),?2,?3,'operation.recovery_assessed',?4)",
            params![format!("{}:recovery-assessed:{revision}", id.as_str()), id.as_str(), operation.vm_id().map(VmId::as_str), canonical_json(&serde_json::json!({"revision":revision,"classification":recovery_classification_text(classification),"disposition":recovery_disposition_text(disposition),"evidence_fingerprint":evidence_fingerprint}))?],
        )?;
        let record = read_latest_recovery_assessment(&tx, id.as_str())?.ok_or_else(|| {
            StoreError::Integrity("inserted recovery assessment is missing".to_owned())
        })?;
        tx.commit()?;
        Ok(RecordedRecoveryAssessment {
            disposition: AssessmentDisposition::Applied,
            record: record.record,
        })
    }

    /// Durably marks every operation still `running` as restart-interrupted,
    /// using each operation's stored attempt token.
    ///
    /// This is the durable marker that distinguishes a *stuck* operation (its
    /// owning process is gone; the store was reopened by this process) from an
    /// operation in flight in the *current* process: after this call,
    /// `running` + marker means `InspectRequired`, while `running` without a
    /// marker can only have been claimed by the live executor of this process.
    /// Composition must run this exactly once, before the executor starts
    /// claiming. The evidence is deliberately stable so crash-loop restarts
    /// are idempotent: re-running with identical evidence is a no-op for
    /// already-marked operations.
    pub fn classify_running_operations_interrupted(
        &mut self,
        evidence: &serde_json::Value,
    ) -> Result<Vec<OperationId>> {
        if !evidence.is_object() {
            return Err(StoreError::InvalidDomain(
                "restart classification evidence must be a JSON object".to_owned(),
            ));
        }
        let evidence_json = canonical_json(evidence)?;
        if evidence_json.len() > MAX_RECOVERY_EVIDENCE_BYTES {
            return Err(StoreError::InvalidDomain(
                "restart classification evidence exceeds 16 KiB".to_owned(),
            ));
        }
        let evidence_fingerprint = hex::encode(Sha256::digest(evidence_json.as_bytes()));
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut statement = tx.prepare(
            "SELECT operation_id,active_attempt_token FROM operations WHERE status='running' ORDER BY accepted_at,operation_id",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(statement);
        let mut classified = Vec::new();
        for (operation_id, active_token) in rows {
            let attempt_token = active_token.ok_or_else(|| {
                StoreError::Integrity(format!(
                    "running operation {operation_id} has no active attempt token"
                ))
            })?;
            validate_attempt_token(&attempt_token)?;
            if read_recovery_assessment_by_fingerprint(
                &tx,
                &operation_id,
                &attempt_token,
                &evidence_fingerprint,
            )?
            .is_some()
            {
                continue;
            }
            let latest = read_latest_recovery_assessment(&tx, &operation_id)?;
            let revision = latest.as_ref().map_or(0, |stored| stored.record.revision);
            let revision = revision.checked_add(1).ok_or_else(|| {
                StoreError::InvalidDomain("recovery revision overflow".to_owned())
            })?;
            validate_recovery_mapping(
                RecoveryClassification::ExitedOwned,
                RecoveryDisposition::ExitedPendingPolicy,
            )?;
            tx.execute(
                "INSERT INTO operation_recovery_assessments (operation_id,revision,active_attempt_token,classification,disposition,evidence_fingerprint,evidence_json) VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![operation_id, i64::try_from(revision).map_err(|_| StoreError::InvalidDomain("recovery revision exceeds SQLite range".to_owned()))?, attempt_token, recovery_classification_text(RecoveryClassification::ExitedOwned), recovery_disposition_text(RecoveryDisposition::ExitedPendingPolicy), evidence_fingerprint, evidence_json],
            )?;
            let operation = read_operation(&tx, &operation_id)?;
            tx.execute(
                "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) VALUES (?1,(SELECT coalesce(max(sequence),0)+1 FROM events),?2,?3,'operation.recovery_assessed',?4)",
                params![format!("{}:recovery-assessed:{revision}", operation_id), operation_id, operation.vm_id().map(VmId::as_str), canonical_json(&serde_json::json!({"revision":revision,"classification":recovery_classification_text(RecoveryClassification::ExitedOwned),"disposition":recovery_disposition_text(RecoveryDisposition::ExitedPendingPolicy),"evidence_fingerprint":evidence_fingerprint}))?],
            )?;
            classified.push(
                OperationId::new(operation_id)
                    .map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
            );
        }
        tx.commit()?;
        Ok(classified)
    }

    /// Durably marks one operation abandoned by the executor of this process:
    /// it was claimed, execution failed ambiguously (invalid result, ambiguous
    /// claim or finish), and it is deliberately left `running` because
    /// finishing it would guess a terminal outcome.
    ///
    /// The marker makes the operation `InspectRequired` — visible to the
    /// restart snapshot and resolvable by operator inspection — immediately,
    /// without waiting for a process restart. No-op when the operation is no
    /// longer `running` (for example an ambiguous finish whose write actually
    /// landed). Returns whether the operation now carries this marker.
    pub fn mark_operation_abandoned(&mut self, id: &OperationId, code: &str) -> Result<bool> {
        let evidence = serde_json::json!({"source": "executor-abandonment", "code": code});
        let evidence_json = canonical_json(&evidence)?;
        if evidence_json.len() > MAX_RECOVERY_EVIDENCE_BYTES {
            return Err(StoreError::InvalidDomain(
                "abandonment evidence exceeds 16 KiB".to_owned(),
            ));
        }
        let evidence_fingerprint = hex::encode(Sha256::digest(evidence_json.as_bytes()));
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (current_status, active_token): (String, Option<String>) = tx
            .query_row(
                "SELECT status,active_attempt_token FROM operations WHERE operation_id=?1",
                [id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound {
                kind: "operation",
                id: id.to_string(),
            })?;
        if current_status != "running" {
            tx.commit()?;
            return Ok(false);
        }
        let attempt_token = active_token.ok_or_else(|| {
            StoreError::Integrity(format!(
                "running operation {id} has no active attempt token"
            ))
        })?;
        validate_attempt_token(&attempt_token)?;
        if read_recovery_assessment_by_fingerprint(
            &tx,
            id.as_str(),
            &attempt_token,
            &evidence_fingerprint,
        )?
        .is_some()
        {
            tx.commit()?;
            return Ok(true);
        }
        let latest = read_latest_recovery_assessment(&tx, id.as_str())?;
        let revision = latest.as_ref().map_or(0, |stored| stored.record.revision);
        let revision = revision
            .checked_add(1)
            .ok_or_else(|| StoreError::InvalidDomain("recovery revision overflow".to_owned()))?;
        validate_recovery_mapping(
            RecoveryClassification::ExitedOwned,
            RecoveryDisposition::ExitedPendingPolicy,
        )?;
        tx.execute(
            "INSERT INTO operation_recovery_assessments (operation_id,revision,active_attempt_token,classification,disposition,evidence_fingerprint,evidence_json) VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![id.as_str(), i64::try_from(revision).map_err(|_| StoreError::InvalidDomain("recovery revision exceeds SQLite range".to_owned()))?, attempt_token, recovery_classification_text(RecoveryClassification::ExitedOwned), recovery_disposition_text(RecoveryDisposition::ExitedPendingPolicy), evidence_fingerprint, evidence_json],
        )?;
        let operation = read_operation(&tx, id.as_str())?;
        tx.execute(
            "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) VALUES (?1,(SELECT coalesce(max(sequence),0)+1 FROM events),?2,?3,'operation.recovery_assessed',?4)",
            params![format!("{}:recovery-assessed:{revision}", id.as_str()), id.as_str(), operation.vm_id().map(VmId::as_str), canonical_json(&serde_json::json!({"revision":revision,"classification":recovery_classification_text(RecoveryClassification::ExitedOwned),"disposition":recovery_disposition_text(RecoveryDisposition::ExitedPendingPolicy),"evidence_fingerprint":evidence_fingerprint}))?],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Terminal-persists one restart-interrupted (`InspectRequired`)
    /// operation after explicit operator inspection, recording the resolution
    /// as recovery evidence.
    ///
    /// Fail-closed: the operation must carry the restart-interruption marker
    /// (latest assessment `ExitedOwned`/`ExitedPendingPolicy`), the stored
    /// attempt token fences the transition, and only `Succeeded`/`Failed` are
    /// valid resolution outcomes. An idempotent retry of an already-applied
    /// resolution returns [`CompletionDisposition::Replay`].
    pub fn resolve_interrupted_operation(
        &mut self,
        id: &OperationId,
        status: OperationStatus,
        payload: Option<&serde_json::Value>,
        evidence: &serde_json::Value,
    ) -> Result<CompletedOperation> {
        if !matches!(status, OperationStatus::Succeeded | OperationStatus::Failed) {
            return Err(StoreError::InvalidDomain(
                "resolution outcome must be Succeeded or Failed".to_owned(),
            ));
        }
        let error_payload = match status {
            OperationStatus::Failed => Some(payload.ok_or_else(|| {
                StoreError::InvalidDomain("failed resolution requires an error payload".to_owned())
            })?),
            OperationStatus::Succeeded => None,
            _ => unreachable!("status validated above"),
        };
        if !evidence.is_object() {
            return Err(StoreError::InvalidDomain(
                "resolution evidence must be a JSON object".to_owned(),
            ));
        }
        let evidence_json = canonical_json(evidence)?;
        if evidence_json.len() > MAX_RECOVERY_EVIDENCE_BYTES {
            return Err(StoreError::InvalidDomain(
                "resolution evidence exceeds 16 KiB".to_owned(),
            ));
        }
        let result = match status {
            OperationStatus::Succeeded => payload.map(canonical_json).transpose()?,
            _ => None,
        };
        let error = error_payload.map(canonical_json).transpose()?;
        let evidence_fingerprint = hex::encode(Sha256::digest(evidence_json.as_bytes()));
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (current_status, active_token, completed_token): (String, Option<String>, Option<String>) = tx
            .query_row(
                "SELECT status,active_attempt_token,completed_attempt_token FROM operations WHERE operation_id=?1",
                [id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound {
                kind: "operation",
                id: id.to_string(),
            })?;
        // The interruption marker is mandatory even for an idempotent retry:
        // a normally-completed operation is never resolvable, and a resolved
        // operation keeps its marker as the latest assessment.
        let marker = read_latest_recovery_assessment(&tx, id.as_str())?.ok_or_else(|| {
            StoreError::Conflict {
                kind: "operation",
                id: format!("{id} (no restart-interruption marker)"),
            }
        })?;
        if marker.record.classification != RecoveryClassification::ExitedOwned
            || marker.record.disposition != RecoveryDisposition::ExitedPendingPolicy
        {
            return Err(StoreError::Conflict {
                kind: "operation",
                id: format!("{id} (latest assessment is not resolvable)"),
            });
        }
        if current_status != "running" {
            // Idempotent retry: this operation was already resolved.
            if current_status == operation_status_text(status)
                && completed_token.is_some()
                && read_recovery_assessment_by_fingerprint(
                    &tx,
                    id.as_str(),
                    completed_token.as_deref().unwrap_or_default(),
                    &evidence_fingerprint,
                )?
                .is_some()
            {
                tx.commit()?;
                return Ok(CompletedOperation {
                    disposition: CompletionDisposition::Replay,
                    entry: self.operation_entry(id)?,
                });
            }
            return Err(StoreError::Conflict {
                kind: "operation",
                id: id.to_string(),
            });
        }
        let attempt_token = active_token.ok_or_else(|| {
            StoreError::Integrity(format!(
                "running operation {id} has no active attempt token"
            ))
        })?;
        validate_attempt_token(&attempt_token)?;
        let revision =
            marker.record.revision.checked_add(1).ok_or_else(|| {
                StoreError::InvalidDomain("recovery revision overflow".to_owned())
            })?;
        validate_recovery_mapping(
            RecoveryClassification::ExitedOwned,
            RecoveryDisposition::ExitedPendingPolicy,
        )?;
        tx.execute(
            "INSERT INTO operation_recovery_assessments (operation_id,revision,active_attempt_token,classification,disposition,evidence_fingerprint,evidence_json) VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![id.as_str(), i64::try_from(revision).map_err(|_| StoreError::InvalidDomain("recovery revision exceeds SQLite range".to_owned()))?, attempt_token, recovery_classification_text(RecoveryClassification::ExitedOwned), recovery_disposition_text(RecoveryDisposition::ExitedPendingPolicy), evidence_fingerprint, evidence_json],
        )?;
        let operation = read_operation(&tx, id.as_str())?;
        // The resolution assessment MUST carry its `operation.recovery_assessed`
        // event like every other assessment writer: the load-time
        // `validate_recovery_assessment_rows` check requires assessments and
        // events to be one-to-one, and a resolution without its event left
        // the store permanently unopenable — the agent crash-looped on every
        // restart after an operator resolved an InspectRequired operation
        // (found by the M2.5 run-10 qualification: section 9b's agent
        // restart died with
        // `Integrity("recovery assessments and recovery events are not
        // one-to-one")` 5 ms after enabling the boot watchdog).
        tx.execute(
            "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) VALUES (?1,(SELECT coalesce(max(sequence),0)+1 FROM events),?2,?3,'operation.recovery_assessed',?4)",
            params![format!("{}:recovery-assessed:{revision}", id.as_str()), id.as_str(), operation.vm_id().map(VmId::as_str), canonical_json(&serde_json::json!({"revision":revision,"classification":recovery_classification_text(RecoveryClassification::ExitedOwned),"disposition":recovery_disposition_text(RecoveryDisposition::ExitedPendingPolicy),"evidence_fingerprint":evidence_fingerprint}))?],
        )?;
        let changed = tx.execute(
            "UPDATE operations SET status=?1,result_json=?2,error_json=?3,completed_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),active_attempt_token=NULL,completed_attempt_token=?5 WHERE operation_id=?4 AND status='running' AND active_attempt_token=?5",
            params![operation_status_text(status), result, error, id.as_str(), attempt_token],
        )?;
        if changed != 1 {
            return Err(StoreError::Conflict {
                kind: "operation",
                id: id.to_string(),
            });
        }
        let terminal_event_id = next_terminal_event_id(&tx, id.as_str())?;
        tx.execute(
            "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) VALUES (?1,(SELECT coalesce(max(sequence),0)+1 FROM events),?2,?3,?4,?5)",
            params![terminal_event_id, id.as_str(), operation.vm_id().map(VmId::as_str), format!("operation.{}", operation_status_text(status)), canonical_json(&serde_json::json!({"status":operation_status_text(status)}))?],
        )?;
        let entry = read_operation_entry(&tx, id.as_str())?;
        tx.commit()?;
        Ok(CompletedOperation {
            disposition: CompletionDisposition::Applied,
            entry,
        })
    }

    /// Lists up to `limit` operations — the NEWEST `limit`, returned in
    /// ascending `(accepted_at, operation_id)` order for stable output.
    /// Bounded by design: the per-operation entry reads and every listing
    /// reply must not grow with retained history on a long-lived node.
    pub fn list_operations(&self, limit: u32) -> Result<Vec<OperationJournalEntry>> {
        let mut statement = self.conn.prepare(
            "SELECT operation_id FROM operations ORDER BY accepted_at DESC,operation_id DESC LIMIT ?1",
        )?;
        let ids = statement
            .query_map([limit], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        ids.iter()
            .rev()
            .map(|id| read_operation_entry(&self.conn, id))
            .collect()
    }

    /// Whether the journal holds any non-terminal (`accepted` or `running`)
    /// operation whose subject is `vm_id` (#1070).
    ///
    /// Purpose-built for startup reconciliation: [`Self::list_operations`] is
    /// a bounded newest-first window, so an old in-flight operation could be
    /// missed by scanning it. This predicate is a single indexed existence
    /// check over the whole journal.
    pub fn has_non_terminal_vm_operation(&self, vm_id: &str) -> Result<bool> {
        let exists: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM operations WHERE vm_id=?1 AND status IN ('accepted','running'))",
            [vm_id],
            |row| row.get(0),
        )?;
        Ok(exists)
    }

    /// Append one operation-scoped durable event using the existing `events`
    /// table. `event_id` is a deterministic idempotency key: replaying the
    /// same `(operation, event_id, kind, payload)` returns the existing
    /// event, while conflicting reuse fails closed with `Integrity`.
    pub fn append_operation_event(
        &mut self,
        operation_id: &OperationId,
        event_id: &str,
        kind: &str,
        payload: serde_json::Value,
    ) -> Result<OperationEvent> {
        let event_id = cellhv_core_types::EventId::new(event_id)
            .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
        if event_id.as_str().len() > 256
            || !event_id
                .as_str()
                .bytes()
                .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'/' | b'\\'))
        {
            return Err(StoreError::InvalidDomain(
                "event_id must be bounded printable ASCII without path separators".to_owned(),
            ));
        }
        if kind.trim().is_empty() {
            return Err(StoreError::InvalidDomain(
                "event kind must not be empty".to_owned(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let vm_id: Option<String> = tx
            .query_row(
                "SELECT vm_id FROM operations WHERE operation_id=?1",
                [operation_id.as_str()],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound {
                kind: "operation",
                id: operation_id.to_string(),
            })?;
        if let Some((existing_seq, existing_operation, existing_vm, existing_kind, existing_payload)) =
            tx.query_row(
                "SELECT sequence,operation_id,vm_id,kind,payload_json FROM events WHERE event_id=?1",
                [event_id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()?
        {
            let existing_payload: serde_json::Value = serde_json::from_str(&existing_payload)?;
            if existing_operation.as_deref() != Some(operation_id.as_str())
                || existing_vm != vm_id
                || existing_kind != kind
                || existing_payload != payload
            {
                return Err(StoreError::Integrity(format!(
                    "event {event_id} already exists with different operation/kind/payload"
                )));
            }
            let event = OperationEvent {
                id: event_id,
                sequence: u64::try_from(existing_seq).map_err(|_| {
                    StoreError::Integrity(format!("invalid event sequence {existing_seq}"))
                })?,
                operation_id: Some(operation_id.clone()),
                vm_id: vm_id
                    .map(VmId::new)
                    .transpose()
                    .map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
                kind: existing_kind,
                payload: existing_payload,
            };
            event
                .validate()
                .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
            tx.commit()?;
            return Ok(event);
        }
        let sequence: i64 = tx.query_row(
            "SELECT coalesce(max(sequence),0)+1 FROM events",
            [],
            |row| row.get(0),
        )?;
        let payload_json = serde_json::to_string(&payload)?;
        let event = OperationEvent {
            id: event_id,
            sequence: u64::try_from(sequence)
                .map_err(|_| StoreError::Integrity(format!("invalid event sequence {sequence}")))?,
            operation_id: Some(operation_id.clone()),
            vm_id: vm_id
                .clone()
                .map(VmId::new)
                .transpose()
                .map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
            kind: kind.to_owned(),
            payload,
        };
        event
            .validate()
            .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
        tx.execute(
            "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                event.id.as_str(),
                sequence,
                operation_id.as_str(),
                vm_id,
                kind,
                payload_json,
            ],
        )?;
        tx.commit()?;
        Ok(event)
    }

    /// List durable events for one operation in sequence order.
    pub fn list_operation_events(&self, operation_id: &OperationId) -> Result<Vec<OperationEvent>> {
        let mut statement = self.conn.prepare(
            "SELECT event_id,sequence,operation_id,vm_id,kind,payload_json FROM events WHERE operation_id=?1 ORDER BY sequence",
        )?;
        let rows = statement.query_map([operation_id.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?;
        let mut events = Vec::new();
        for row in rows {
            let (id, sequence, operation_id, vm_id, kind, payload) = row?;
            let event = OperationEvent {
                id: cellhv_core_types::EventId::new(id)
                    .map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
                sequence: u64::try_from(sequence).map_err(|_| {
                    StoreError::Integrity(format!("invalid event sequence {sequence}"))
                })?,
                operation_id: operation_id
                    .map(OperationId::new)
                    .transpose()
                    .map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
                vm_id: vm_id
                    .map(VmId::new)
                    .transpose()
                    .map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
                kind,
                payload: serde_json::from_str(&payload)?,
            };
            event
                .validate()
                .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
            events.push(event);
        }
        Ok(events)
    }

    pub fn list_events_after(
        &self,
        after_sequence: u64,
        limit: u32,
    ) -> Result<Vec<OperationEvent>> {
        let limit = limit.clamp(1, 1_000);
        let after = i64::try_from(after_sequence).map_err(|_| {
            StoreError::InvalidDomain("event sequence exceeds SQLite range".to_owned())
        })?;
        let mut statement = self.conn.prepare(
            "SELECT event_id,sequence,operation_id,vm_id,kind,payload_json FROM events WHERE sequence>?1 ORDER BY sequence LIMIT ?2",
        )?;
        let rows = statement.query_map(params![after, i64::from(limit)], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?;
        let mut events = Vec::new();
        for row in rows {
            let (id, sequence, operation_id, vm_id, kind, payload) = row?;
            let event = OperationEvent {
                id: cellhv_core_types::EventId::new(id)
                    .map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
                sequence: u64::try_from(sequence).map_err(|_| {
                    StoreError::Integrity(format!("invalid event sequence {sequence}"))
                })?,
                operation_id: operation_id
                    .map(OperationId::new)
                    .transpose()
                    .map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
                vm_id: vm_id
                    .map(VmId::new)
                    .transpose()
                    .map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
                kind,
                payload: serde_json::from_str(&payload)?,
            };
            event
                .validate()
                .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
            events.push(event);
        }
        Ok(events)
    }

    /// Persistence primitive for the application service. Callers must not
    /// perform side effects until this transition has committed.
    #[doc(hidden)]
    pub fn claim_operation(
        &mut self,
        id: &OperationId,
        attempt_token: &str,
    ) -> Result<ClaimedOperation> {
        validate_attempt_token(attempt_token)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = read_operation(&tx, id.as_str())?;
        let active_token: Option<String> = tx.query_row(
            "SELECT active_attempt_token FROM operations WHERE operation_id=?1",
            [id.as_str()],
            |row| row.get(0),
        )?;
        if current.status == OperationStatus::Running
            && active_token.as_deref() == Some(attempt_token)
        {
            tx.commit()?;
            return Ok(ClaimedOperation {
                disposition: ClaimDisposition::Replay,
                entry: self.operation_entry(id)?,
            });
        }
        if current.status != OperationStatus::Accepted
            || active_token.is_some()
            || current.attempt_count >= current.max_attempts
        {
            return Err(StoreError::Conflict {
                kind: "operation",
                id: id.to_string(),
            });
        }
        let attempt = current.attempt_count + 1;
        let changed = tx.execute(
            "UPDATE operations SET status='running',retry_count=?1,active_attempt_token=?2 WHERE operation_id=?3 AND status='accepted' AND retry_count=?4 AND active_attempt_token IS NULL",
            params![i64::from(attempt), attempt_token, id.as_str(), i64::from(current.attempt_count)],
        )?;
        if changed != 1 {
            return Err(StoreError::Conflict {
                kind: "operation",
                id: id.to_string(),
            });
        }
        let running_event_id = next_running_event_id(&tx, id.as_str())?;
        tx.execute(
            "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) VALUES (?1,(SELECT coalesce(max(sequence),0)+1 FROM events),?2,?3,'operation.running',?4)",
            params![running_event_id, id.as_str(), current.vm_id().map(VmId::as_str), canonical_json(&serde_json::json!({"attempt":attempt}))?],
        )?;
        // #368 C1 claim-time fence: a CreateVm operation must never execute
        // against a tombstoned (or missing) VM row. A concurrent DeleteVm
        // tombstones at accept, so a claimable create for a tombstoned VM is
        // reachable whenever a create can be pending behind a delete — which
        // the requeue primitive makes routine. Refuse fail-closed: the claim
        // succeeds (the operation is ours to decide) and is terminally
        // persisted as Failed with `VM_TOMBSTONED` in the SAME transaction,
        // so no provider side effect can ever run and the executor learns the
        // outcome through the `Refused` disposition instead of a quarantine.
        if current.kind == OperationKind::CreateVm {
            let vm_row: Option<Option<String>> = tx
                .query_row(
                    "SELECT deleted_at FROM vms WHERE vm_id=?1",
                    [current.vm_id().map(VmId::as_str)],
                    |row| row.get(0),
                )
                .optional()?;
            match vm_row {
                // Live row: the create may run.
                Some(None) => {}
                // Tombstoned (or missing — fail closed either way, an
                // accepted create always inserted its row): terminal-refuse.
                Some(Some(_)) | None => {
                    let error = canonical_json(&serde_json::json!({
                        "code": "VM_TOMBSTONED",
                        "reason": "create claimed for a tombstoned VM"
                    }))?;
                    let changed = tx.execute(
                        "UPDATE operations SET status='failed',error_json=?1,completed_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),active_attempt_token=NULL,completed_attempt_token=?2 WHERE operation_id=?3 AND status='running' AND active_attempt_token=?2 AND completed_attempt_token IS NULL",
                        params![error, attempt_token, id.as_str()],
                    )?;
                    if changed != 1 {
                        return Err(StoreError::Conflict {
                            kind: "operation",
                            id: id.to_string(),
                        });
                    }
                    let terminal_event_id = next_terminal_event_id(&tx, id.as_str())?;
                    tx.execute(
                        "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) VALUES (?1,(SELECT coalesce(max(sequence),0)+1 FROM events),?2,?3,?4,?5)",
                        params![terminal_event_id, id.as_str(), current.vm_id().map(VmId::as_str), "operation.failed", canonical_json(&serde_json::json!({"status":"failed"}))?],
                    )?;
                    let entry = read_operation_entry(&tx, id.as_str())?;
                    tx.commit()?;
                    return Ok(ClaimedOperation {
                        disposition: ClaimDisposition::Refused,
                        entry,
                    });
                }
            }
        }
        let entry = read_operation_entry(&tx, id.as_str())?;
        tx.commit()?;
        Ok(ClaimedOperation {
            disposition: ClaimDisposition::Acquired,
            entry,
        })
    }

    /// Persistence primitive used by the single operation application service.
    #[doc(hidden)]
    pub fn persist_terminal_operation(
        &mut self,
        id: &OperationId,
        attempt_token: &str,
        status: OperationStatus,
        result: Option<&serde_json::Value>,
        error: Option<&serde_json::Value>,
    ) -> Result<CompletedOperation> {
        validate_attempt_token(attempt_token)?;
        if !matches!(
            status,
            OperationStatus::Succeeded | OperationStatus::Failed | OperationStatus::Unsupported
        ) || (result.is_some() && error.is_some())
            || (status == OperationStatus::Succeeded && error.is_some())
            || (matches!(
                status,
                OperationStatus::Failed | OperationStatus::Unsupported
            ) && error.is_none())
        {
            return Err(StoreError::InvalidDomain(
                "terminal operation outcome has inconsistent status/result/error".to_owned(),
            ));
        }
        let result = result.map(canonical_json).transpose()?;
        let error = error.map(canonical_json).transpose()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut effective_status = status;
        let mut effective_error = error;
        if matches!(
            status,
            OperationStatus::Failed | OperationStatus::Unsupported
        ) {
            let entry = read_operation_entry(&tx, id.as_str())?;
            let online_resize = entry.operation.kind == OperationKind::ResizeVolume
                && resize_volume_attachment_request(&entry.request)
                    .map(|parsed| parsed.online)
                    .unwrap_or(false);
            if online_resize {
                let storage_grown: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM events WHERE operation_id=?1 AND kind='resize.storage_grown')",
                    [id.as_str()],
                    |row| row.get(0),
                )?;
                let device_resized: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM events WHERE operation_id=?1 AND kind='resize.device_resized')",
                    [id.as_str()],
                    |row| row.get(0),
                )?;
                if storage_grown && !device_resized {
                    let original_error = effective_error
                        .as_deref()
                        .map(|raw| {
                            serde_json::from_str::<serde_json::Value>(raw)
                                .unwrap_or_else(|_| serde_json::Value::String(raw.to_owned()))
                        })
                        .unwrap_or(serde_json::Value::Null);
                    let cause_code = original_error
                        .get("code")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned);
                    if cause_code.as_deref() != Some("RESIZE_STORAGE_GROWN_DEVICE_PENDING") {
                        let reason = match cause_code.as_deref() {
                            Some(code) => format!(
                                "storage carrier was grown to the requested size but the live device resize is pending after {code}; retry the same operation to retry only the device step"
                            ),
                            None => "storage carrier was grown to the requested size but the live device resize is pending; retry the same operation to retry only the device step".to_owned(),
                        };
                        let mut rewritten = serde_json::json!({
                            "code": "RESIZE_STORAGE_GROWN_DEVICE_PENDING",
                            "reason": reason,
                            "partial": true,
                            "storage_grown": true,
                            "device_pending": true,
                            "cause": original_error,
                        });
                        if let Some(code) = cause_code {
                            rewritten["cause_code"] = serde_json::Value::String(code);
                        }
                        effective_status = OperationStatus::Failed;
                        effective_error = Some(canonical_json(&rewritten)?);
                    } else {
                        // Partial resize is terminal `Failed` by contract even
                        // if the caller reported it as Unsupported.
                        effective_status = OperationStatus::Failed;
                    }
                }
            }
        }
        let changed = tx.execute(
            "UPDATE operations SET status=?1,result_json=?2,error_json=?3,completed_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),active_attempt_token=NULL,completed_attempt_token=?5 WHERE operation_id=?4 AND status='running' AND active_attempt_token=?5 AND completed_attempt_token IS NULL",
            params![operation_status_text(effective_status), result, effective_error, id.as_str(), attempt_token],
        )?;
        if changed != 1 {
            let existing = read_operation_entry(&tx, id.as_str())?;
            let completed_token: Option<String> = tx.query_row(
                "SELECT completed_attempt_token FROM operations WHERE operation_id=?1",
                [id.as_str()],
                |row| row.get(0),
            )?;
            let exact_replay = completed_token.as_deref() == Some(attempt_token)
                && existing.operation.status == effective_status
                && existing.result.as_ref().map(canonical_json).transpose()? == result
                && existing.error.as_ref().map(canonical_json).transpose()? == effective_error;
            if exact_replay {
                tx.commit()?;
                return Ok(CompletedOperation {
                    disposition: CompletionDisposition::Replay,
                    entry: self.operation_entry(id)?,
                });
            }
            return Err(StoreError::Conflict {
                kind: "operation",
                id: id.to_string(),
            });
        }
        let operation = read_operation(&tx, id.as_str())?;
        let terminal_event_id = next_terminal_event_id(&tx, id.as_str())?;
        tx.execute(
            "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) VALUES (?1,(SELECT coalesce(max(sequence),0)+1 FROM events),?2,?3,?4,?5)",
            params![terminal_event_id, id.as_str(), operation.vm_id().map(VmId::as_str), format!("operation.{}", operation_status_text(effective_status)), canonical_json(&serde_json::json!({"status":operation_status_text(effective_status)}))?],
        )?;
        let entry = read_operation_entry(&tx, id.as_str())?;
        tx.commit()?;
        Ok(CompletedOperation {
            disposition: CompletionDisposition::Applied,
            entry,
        })
    }

    fn host_version_error(&self, expected: ResourceVersion) -> Result<StoreError> {
        match self.host() {
            Ok(host) => Ok(StoreError::StaleVersion {
                kind: "host",
                id: host.identity.id.to_string(),
                expected: expected.get(),
                actual: host.identity.resource_version.get(),
            }),
            Err(StoreError::NotFound { .. }) => Ok(StoreError::NotFound {
                kind: "host",
                id: "singleton".to_owned(),
            }),
            Err(error) => Err(error),
        }
    }
}

fn enforce_database_modes(path: &Path) -> Result<()> {
    for candidate in [
        path.to_path_buf(),
        PathBuf::from(format!("{}-wal", path.display())),
        PathBuf::from(format!("{}-shm", path.display())),
    ] {
        match std::fs::symlink_metadata(&candidate) {
            Ok(metadata)
                if metadata.file_type().is_file()
                    && metadata.uid() == effective_uid()
                    && metadata.nlink() == 1 =>
            {
                std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o600))
                    .map_err(|error| {
                        StoreError::Integrity(format!(
                            "cannot secure {}: {error}",
                            candidate.display()
                        ))
                    })?;
            }
            Ok(_) => {
                return Err(StoreError::Integrity(format!(
                    "{} must be an owner-owned regular file with one link",
                    candidate.display()
                )))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(StoreError::Integrity(format!(
                    "cannot inspect {}: {error}",
                    candidate.display()
                )))
            }
        }
    }
    Ok(())
}

fn validate_database_sidecars(path: &Path) -> Result<()> {
    for suffix in ["-wal", "-shm"] {
        let candidate = PathBuf::from(format!("{}{suffix}", path.display()));
        match std::fs::symlink_metadata(&candidate) {
            Ok(metadata)
                if metadata.file_type().is_file()
                    && metadata.uid() == effective_uid()
                    && metadata.permissions().mode() & 0o077 == 0
                    && metadata.nlink() == 1 => {}
            Ok(_) => {
                return Err(StoreError::Integrity(format!(
                    "{} must be an owner-owned owner-only regular file with one link",
                    candidate.display()
                )))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(StoreError::Integrity(format!(
                    "cannot inspect {}: {error}",
                    candidate.display()
                )))
            }
        }
    }
    Ok(())
}

fn validate_database_file(path: &Path) -> Result<()> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            StoreError::Missing(path.to_path_buf())
        } else {
            StoreError::Integrity(format!("cannot inspect {}: {error}", path.display()))
        }
    })?;
    if !metadata.file_type().is_file()
        || metadata.uid() != effective_uid()
        || metadata.permissions().mode() & 0o777 != 0o600
        || metadata.nlink() != 1
    {
        return Err(StoreError::Integrity(format!(
            "{} must be an owner-owned 0600 regular file with one link",
            path.display()
        )));
    }
    Ok(())
}

fn configure(conn: &Connection) -> Result<()> {
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.execute_batch(
        "PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL; PRAGMA trusted_schema=OFF;",
    )?;
    let mode: String = conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
    let foreign_keys: i64 = conn.query_row("PRAGMA foreign_keys", [], |row| row.get(0))?;
    let synchronous: i64 = conn.query_row("PRAGMA synchronous", [], |row| row.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") || foreign_keys != 1 || synchronous != 2 {
        return Err(StoreError::Integrity(
            "WAL, foreign_keys, or FULL synchronous is inactive".to_owned(),
        ));
    }
    Ok(())
}

fn checksum(sql: &str) -> String {
    hex::encode(Sha256::digest(sql.as_bytes()))
}

fn apply_migrations_with_host(
    conn: &mut Connection,
    identity: &HostIdentity,
    capabilities: &HostCapabilities,
    before_host_insert: impl FnOnce() -> Result<()>,
) -> Result<()> {
    with_foreign_keys_disabled(conn, |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.pragma_update(None, "application_id", APPLICATION_ID)?;
        tx.execute_batch("CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY,name TEXT NOT NULL UNIQUE,checksum TEXT NOT NULL,schema_fingerprint TEXT NOT NULL,applied_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))) STRICT;")?;
        for migration in MIGRATIONS {
            tx.execute_batch(migration.sql)?;
            tx.pragma_update(None, "user_version", migration.version)?;
            let fingerprint = schema_fingerprint(&tx)?;
            tx.execute(
                "INSERT INTO schema_migrations (version,name,checksum,schema_fingerprint) VALUES (?1,?2,?3,?4)",
                params![migration.version, migration.name, checksum(migration.sql), fingerprint],
            )?;
        }
        before_host_insert()?;
        tx.execute(
            "INSERT INTO host_identity (singleton_key,host_id,capabilities_json,resource_version) VALUES (1,?1,?2,?3)",
            params![identity.id.as_str(), serde_json::to_string(capabilities)?, version_i64(identity.resource_version)?],
        )
        .map_err(|error| map_constraint(error, "host", identity.id.as_str()))?;
        tx.commit()?;
        Ok(())
    })
}

/// Read-only probe: is `path` a scrap left by an interrupted bootstrap?
/// True only when the file carries NO committed schema of any kind (zero
/// user objects — tables, views, triggers, indexes — and `user_version` 0):
/// an empty or header-only database. Any real authority has migration-0001
/// tables and a nonzero `user_version`; unreadable or foreign content —
/// including a foreign database holding only views or triggers — is NOT a
/// scrap (fail closed: `create_new` then keeps its never-clobber error).
fn is_bootstrap_scrap(path: &Path) -> bool {
    let Ok(conn) = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return false;
    };
    let user_version: std::result::Result<i64, _> =
        conn.query_row("PRAGMA user_version", [], |row| row.get(0));
    match user_version {
        Ok(0) => {}
        _ => return false,
    }
    matches!(
        conn.query_row(
            // Any user object of any type disqualifies the file from being
            // a bootstrap scrap: counting only tables would let a foreign
            // database whose schema consists of views (or triggers) be
            // deleted as "scrap".
            "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
            [],
            |row| row.get::<_, i64>(0),
        ),
        Ok(0)
    )
}

fn apply_migrations(conn: &mut Connection) -> Result<()> {
    // The whole bootstrap is ONE transaction: a crash or power loss
    // mid-bootstrap leaves a file with no committed schema — an empty scrap
    // that `CoreStore::create_new` detects and replaces on the next attempt
    // (see `is_bootstrap_scrap`) — instead of a half-bootstrapped ledger
    // that neither opens nor re-creates.
    with_foreign_keys_disabled(conn, |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(&format!("PRAGMA application_id={APPLICATION_ID};"))?;
        tx.execute_batch("CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY,name TEXT NOT NULL UNIQUE,checksum TEXT NOT NULL,schema_fingerprint TEXT NOT NULL,applied_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))) STRICT;")?;
        for migration in MIGRATIONS {
            tx.execute_batch(migration.sql)?;
            tx.pragma_update(None, "user_version", migration.version)?;
            let fingerprint = schema_fingerprint(&tx)?;
            tx.execute(
                "INSERT INTO schema_migrations (version,name,checksum,schema_fingerprint) VALUES (?1,?2,?3,?4)",
                params![migration.version, migration.name, checksum(migration.sql), fingerprint],
            )?;
        }
        tx.commit()?;
        Ok(())
    })
}

fn validate_migration_0016_compatibility(conn: &Connection) -> Result<()> {
    let mut statement = conn.prepare(
        "SELECT migration_id,role,local_phase,refusal_code,refusal_reason,active,terminal_at FROM migration_records ORDER BY migration_id,role",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, i64>(5)?,
            row.get::<_, Option<String>>(6)?,
        ))
    })?;
    for row in rows {
        let (migration_id, role, local_phase, refusal_code, refusal_reason, active, terminal_at) =
            row?;
        let incompatibility = if refusal_code.is_some() != refusal_reason.is_some() {
            Some("refusal code/reason pairing is incomplete".to_owned())
        } else if refusal_code
            .as_deref()
            .is_some_and(|value| value.trim().is_empty())
            || refusal_reason
                .as_deref()
                .is_some_and(|value| value.trim().is_empty())
        {
            Some("refusal code/reason must be non-empty when present".to_owned())
        } else if matches!(local_phase.as_str(), "cleanup_pending" | "needs_attention")
            && (active != 1 || terminal_at.is_some())
        {
            Some(
                "terminal/inactive needs_attention (or cleanup_pending) cannot be safely normalized because its original terminal outcome is unrecoverable"
                    .to_owned(),
            )
        } else if matches!(local_phase.as_str(), "cleanup_pending" | "needs_attention")
            && refusal_code.is_none()
        {
            Some("paired refusal code/reason evidence is required".to_owned())
        } else {
            None
        };
        if let Some(reason) = incompatibility {
            return Err(StoreError::Integrity(format!(
                "cannot upgrade to migration 0016: legacy migration record {migration_id} ({role}, phase {local_phase}) is incompatible: {reason}; repair the record and reopen"
            )));
        }
    }
    Ok(())
}

fn apply_pending_migrations(conn: &mut Connection) -> Result<()> {
    let current: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    with_foreign_keys_disabled(conn, |conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for migration in MIGRATIONS
            .iter()
            .filter(|migration| migration.version > current)
        {
            if migration.version == 16 {
                validate_migration_0016_compatibility(&tx)?;
            }
            tx.execute_batch(migration.sql)?;
            tx.pragma_update(None, "user_version", migration.version)?;
            let fingerprint = schema_fingerprint(&tx)?;
            tx.execute(
                "INSERT INTO schema_migrations (version,name,checksum,schema_fingerprint) VALUES (?1,?2,?3,?4)",
                params![migration.version, migration.name, checksum(migration.sql), fingerprint],
            )?;
        }
        // Full validation (including `PRAGMA foreign_key_check`) inside the
        // upgrade transaction: a rebuild that broke a reference must roll
        // back, never publish a half-upgraded authority.
        validate(&tx)?;
        tx.commit()?;
        Ok(())
    })
}

/// Run a migration body with foreign-key enforcement disabled, restoring the
/// connection setting afterwards.
///
/// SQLite's documented table-rebuild procedure requires enforcement off:
/// dropping a table referenced by `ON DELETE RESTRICT` children otherwise
/// performs an implicit delete that the migration cannot satisfy. The body
/// must run its own `PRAGMA foreign_key_check` (or full `validate`) before
/// committing; this helper only manages the connection mode.
fn with_foreign_keys_disabled<T>(
    conn: &mut Connection,
    apply: impl FnOnce(&mut Connection) -> Result<T>,
) -> Result<T> {
    let enabled: i64 = conn.query_row("PRAGMA foreign_keys", [], |row| row.get(0))?;
    if enabled == 0 {
        return apply(conn);
    }
    conn.pragma_update(None, "foreign_keys", false)?;
    let result = apply(conn);
    let restored = conn.pragma_update(None, "foreign_keys", true);
    match (result, restored) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(StoreError::Sqlite(error)),
    }
}

/// Verifies that an existing database is either current or an exact,
/// registered schema prefix that can be upgraded transactionally.
fn validate_openable_schema(conn: &Connection) -> Result<bool> {
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(|error| StoreError::Integrity(error.to_string()))?;
    if integrity != "ok" {
        return Err(StoreError::Integrity(integrity));
    }
    let application_id: i32 = conn.query_row("PRAGMA application_id", [], |row| row.get(0))?;
    if application_id != APPLICATION_ID {
        return Err(StoreError::Schema(format!(
            "application_id {application_id} is not CellHV Core"
        )));
    }
    let user_version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let latest = MIGRATIONS
        .last()
        .ok_or_else(|| StoreError::Schema("migration registry is empty".to_owned()))?
        .version;
    if user_version == latest {
        validate(conn)?;
        return Ok(false);
    }
    if user_version <= 0 || user_version >= latest {
        return Err(StoreError::Schema(format!(
            "user_version {user_version} is unsupported; expected at most {latest}"
        )));
    }
    let expected = MIGRATIONS
        .iter()
        .filter(|migration| migration.version <= user_version)
        .collect::<Vec<_>>();
    let mut statement = conn
        .prepare("SELECT version,name,checksum FROM schema_migrations ORDER BY version")
        .map_err(|error| StoreError::Schema(format!("migration ledger unavailable: {error}")))?;
    let actual = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if actual.len() != expected.len()
        || actual.iter().zip(expected.iter()).any(|(row, migration)| {
            row != &(
                migration.version,
                migration.name.to_owned(),
                checksum(migration.sql),
            )
        })
    {
        return Err(StoreError::Schema(
            "upgrade source migration ledger mismatch".to_owned(),
        ));
    }
    let recorded_fingerprint: String = conn.query_row(
        "SELECT schema_fingerprint FROM schema_migrations WHERE version=?1",
        [user_version],
        |row| row.get(0),
    )?;
    if recorded_fingerprint != schema_fingerprint(conn)? {
        return Err(StoreError::Schema(
            "upgrade source schema fingerprint mismatch".to_owned(),
        ));
    }
    Ok(true)
}

fn validate_fresh_host(identity: &HostIdentity) -> Result<()> {
    if identity.resource_version.get() != 1 {
        return Err(StoreError::InvalidDomain(
            "fresh host identity resource_version must be 1".to_owned(),
        ));
    }
    let id = identity.id.as_str().trim();
    if id.is_empty()
        || ["unknown", "unset", "none", "null"]
            .iter()
            .any(|reserved| id.eq_ignore_ascii_case(reserved))
    {
        return Err(StoreError::InvalidDomain(
            "fresh host identity must not be empty or reserved".to_owned(),
        ));
    }
    Ok(())
}

fn validate_fresh_parent(path: &Path) -> Result<()> {
    if path.as_os_str().to_str().is_none() {
        return Err(StoreError::Integrity(
            "fresh Core authority path must be valid UTF-8".to_owned(),
        ));
    }
    let parent = path.parent().ok_or_else(|| {
        StoreError::Integrity(format!("{} has no parent directory", path.display()))
    })?;
    let metadata = std::fs::symlink_metadata(parent).map_err(|error| {
        StoreError::Integrity(format!(
            "cannot inspect fresh Core parent {}: {error}",
            parent.display()
        ))
    })?;
    if !metadata.file_type().is_dir()
        || metadata.uid() != effective_uid()
        || (metadata.permissions().mode() & 0o777 != 0o700
            && metadata.permissions().mode() & 0o777 != 0o750)
    {
        return Err(StoreError::Integrity(format!(
            "fresh Core parent {} must be a real euid-owned 0700 or 0750 directory",
            parent.display()
        )));
    }
    Ok(())
}

fn staging_path(path: &Path) -> Result<PathBuf> {
    let parent = path.parent().ok_or_else(|| {
        StoreError::Integrity(format!("{} has no parent directory", path.display()))
    })?;
    let name = path
        .file_name()
        .ok_or_else(|| StoreError::Integrity(format!("{} has no file name", path.display())))?;
    let name = name.to_str().ok_or_else(|| {
        StoreError::Integrity("fresh Core authority file name must be valid UTF-8".to_owned())
    })?;
    for _ in 0..64 {
        let sequence = STAGING_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{}.fresh-{}-{sequence}", name, std::process::id()));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(StoreError::Integrity(format!(
        "cannot allocate a fresh Core staging path beside {}",
        path.display()
    )))
}

fn remove_database_files(path: &Path) -> std::io::Result<()> {
    for candidate in [
        path.to_path_buf(),
        PathBuf::from(format!("{}-wal", path.display())),
        PathBuf::from(format!("{}-shm", path.display())),
    ] {
        match std::fs::remove_file(candidate) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn remove_sidecars(path: &Path) -> Result<()> {
    for candidate in [
        PathBuf::from(format!("{}-wal", path.display())),
        PathBuf::from(format!("{}-shm", path.display())),
    ] {
        match std::fs::remove_file(&candidate) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(StoreError::Integrity(format!(
                    "cannot remove staging sidecar {}: {error}",
                    candidate.display()
                )))
            }
        }
    }
    Ok(())
}

fn rename_noreplace(source: &Path, destination: &Path) -> Result<()> {
    let source = CString::new(source.as_os_str().as_bytes())
        .map_err(|_| StoreError::Integrity("fresh Core staging path contains NUL".to_owned()))?;
    let destination = CString::new(destination.as_os_str().as_bytes())
        .map_err(|_| StoreError::Integrity("fresh Core authority path contains NUL".to_owned()))?;
    // SAFETY: both C strings are NUL-terminated and valid for the call;
    // AT_FDCWD selects the current working directory and the kernel does not
    // retain either pointer after `renameat2` returns.
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
            destination.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == std::io::ErrorKind::AlreadyExists {
        Err(StoreError::AlreadyExists(PathBuf::from(
            destination.to_string_lossy().into_owned(),
        )))
    } else {
        Err(StoreError::Integrity(format!(
            "cannot publish fresh Core authority: {error}"
        )))
    }
}

fn sync_parent(path: &Path) -> Result<()> {
    let parent = path.parent().ok_or_else(|| {
        StoreError::Integrity(format!("{} has no parent directory", path.display()))
    })?;
    std::fs::File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| {
            StoreError::Integrity(format!(
                "cannot sync Core authority directory {}: {error}",
                parent.display()
            ))
        })
}

fn validate(conn: &Connection) -> Result<()> {
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(|error| StoreError::Integrity(error.to_string()))?;
    if integrity != "ok" {
        return Err(StoreError::Integrity(integrity));
    }
    let application_id: i32 = conn.query_row("PRAGMA application_id", [], |row| row.get(0))?;
    if application_id != APPLICATION_ID {
        return Err(StoreError::Schema(format!(
            "application_id {application_id} is not CellHV Core"
        )));
    }
    let user_version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let latest = MIGRATIONS
        .last()
        .ok_or_else(|| StoreError::Schema("migration registry is empty".to_owned()))?
        .version;
    if user_version != latest {
        return Err(StoreError::Schema(format!(
            "user_version {user_version} is unsupported; expected {latest}"
        )));
    }
    let mut statement = conn
        .prepare("SELECT version,name,checksum FROM schema_migrations ORDER BY version")
        .map_err(|error| StoreError::Schema(format!("migration ledger unavailable: {error}")))?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let actual = rows.collect::<std::result::Result<Vec<_>, _>>()?;
    if actual.len() != MIGRATIONS.len() {
        return Err(StoreError::Schema("migration count mismatch".to_owned()));
    }
    for (row, migration) in actual.iter().zip(MIGRATIONS) {
        if row
            != &(
                migration.version,
                migration.name.to_owned(),
                checksum(migration.sql),
            )
        {
            return Err(StoreError::Schema(format!(
                "migration {} metadata/checksum mismatch",
                migration.version
            )));
        }
    }
    let recorded_fingerprint: String = conn.query_row(
        "SELECT schema_fingerprint FROM schema_migrations WHERE version=?1",
        [latest],
        |row| row.get(0),
    )?;
    if recorded_fingerprint != schema_fingerprint(conn)? {
        return Err(StoreError::Schema(
            "sqlite_master schema fingerprint mismatch".to_owned(),
        ));
    }
    let foreign_key_failure: Option<(String, i64, String, i64)> = conn
        .query_row("PRAGMA foreign_key_check", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .optional()?;
    if foreign_key_failure.is_some() {
        return Err(StoreError::Integrity(
            "foreign_key_check reported an invalid reference".to_owned(),
        ));
    }
    validate_schema_objects(conn)?;
    validate_host_rows(conn)?;
    validate_vm_rows(conn)?;
    validate_journal_rows(conn)?;
    validate_recovery_assessment_rows(conn)?;
    validate_migration_rows(conn)?;
    Ok(())
}

fn validate_recovery_assessment_rows(conn: &Connection) -> Result<()> {
    let mut expected_events = Vec::new();
    let mut statement = conn.prepare(
        "SELECT a.operation_id,a.revision,a.active_attempt_token,a.classification,a.disposition,a.evidence_fingerprint,a.evidence_json,o.status,o.active_attempt_token,o.completed_attempt_token,o.vm_id FROM operation_recovery_assessments a JOIN operations o ON o.operation_id=a.operation_id ORDER BY a.operation_id,a.revision",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
            row.get::<_, String>(6)?,
            row.get::<_, String>(7)?,
            row.get::<_, Option<String>>(8)?,
            row.get::<_, Option<String>>(9)?,
            row.get::<_, Option<String>>(10)?,
        ))
    })?;
    let mut previous: Option<(String, u64)> = None;
    for row in rows {
        let (
            operation_id,
            revision,
            token,
            classification,
            disposition,
            fingerprint,
            evidence,
            operation_status,
            operation_token,
            completed_token,
            vm_id,
        ) = row?;
        let correlated = match operation_status.as_str() {
            "running" => operation_token.as_deref() == Some(token.as_str()),
            "succeeded" | "failed" | "unsupported" => {
                operation_token.is_none() && completed_token.as_deref() == Some(token.as_str())
            }
            _ => false,
        };
        if !correlated {
            return Err(StoreError::Integrity(format!(
                "recovery assessment for {operation_id} is not fenced to its running operation"
            )));
        }
        let record = recovery_record((
            revision,
            token,
            classification,
            disposition,
            fingerprint,
            evidence,
        ))?;
        validate_recovery_mapping(record.record.classification, record.record.disposition)
            .map_err(|error| StoreError::Integrity(error.to_string()))?;
        let expected = match &previous {
            Some((previous_id, previous_revision)) if previous_id == &operation_id => {
                previous_revision + 1
            }
            _ => 1,
        };
        if record.record.revision != expected {
            return Err(StoreError::Integrity(format!(
                "recovery assessment revisions for {operation_id} are not contiguous"
            )));
        }
        expected_events.push((
            operation_id.clone(),
            vm_id,
            record.record.revision,
            record.record.classification,
            record.record.disposition,
            record.record.evidence_fingerprint.clone(),
        ));
        previous = Some((operation_id, record.record.revision));
    }
    drop(statement);

    let mut recovery_events = conn.prepare(
        "SELECT event_id,operation_id,vm_id,payload_json FROM events WHERE kind='operation.recovery_assessed' ORDER BY operation_id,event_id",
    )?;
    let actual_events = recovery_events
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if actual_events.len() != expected_events.len() {
        return Err(StoreError::Integrity(
            "recovery assessments and recovery events are not one-to-one".to_owned(),
        ));
    }
    for (operation_id, vm_id, revision, classification, disposition, fingerprint) in expected_events
    {
        let expected_id = format!("{operation_id}:recovery-assessed:{revision}");
        let event = actual_events
            .iter()
            .find(|event| event.0 == expected_id)
            .ok_or_else(|| {
                StoreError::Integrity(format!(
                    "recovery event is missing for assessment {operation_id}/{revision}"
                ))
            })?;
        let expected_payload = serde_json::json!({
            "revision": revision,
            "classification": recovery_classification_text(classification),
            "disposition": recovery_disposition_text(disposition),
            "evidence_fingerprint": fingerprint,
        });
        let payload: serde_json::Value = serde_json::from_str(&event.3)?;
        if event.1.as_deref() != Some(operation_id.as_str())
            || event.2 != vm_id
            || payload != expected_payload
        {
            return Err(StoreError::Integrity(format!(
                "recovery event does not correlate with assessment {operation_id}/{revision}"
            )));
        }
    }
    Ok(())
}

fn validate_migration_rows(conn: &Connection) -> Result<()> {
    let mut statement = conn.prepare(
        "SELECT source,state,source_checksum,imported_host_id,imported_vm_ids_json,imported_at,cutover_at FROM migration_state",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, Option<String>>(5)?,
            row.get::<_, Option<String>>(6)?,
        ))
    })?;
    for row in rows {
        let (source, state, checksum, host, vm_ids, imported_at, cutover_at) = row?;
        if source.trim().is_empty() || checksum.trim().is_empty() {
            return Err(StoreError::Integrity(
                "migration source/checksum is empty".to_owned(),
            ));
        }
        match state.as_str() {
            "pending"
                if host.is_none()
                    && vm_ids.is_none()
                    && imported_at.is_none()
                    && cutover_at.is_none() => {}
            "imported" | "cutover" => {
                if host.as_deref().is_none_or(|value| value.trim().is_empty())
                    || imported_at
                        .as_deref()
                        .is_none_or(|value| value.trim().is_empty())
                {
                    return Err(StoreError::Integrity(format!(
                        "migration {source} has incomplete import metadata"
                    )));
                }
                let ids: Vec<String> = serde_json::from_str(vm_ids.as_deref().unwrap_or(""))
                    .map_err(|error| {
                        StoreError::Integrity(format!(
                            "migration {source} VM manifest is invalid: {error}"
                        ))
                    })?;
                if ids.iter().any(|id| id.trim().is_empty())
                    || !ids.windows(2).all(|pair| pair[0] < pair[1])
                {
                    return Err(StoreError::Integrity(format!(
                        "migration {source} VM manifest is not sorted and unique"
                    )));
                }
                let imported_valid: i64 = conn.query_row(
                    "SELECT julianday(?1) IS NOT NULL",
                    [imported_at.as_deref().unwrap_or("")],
                    |row| row.get(0),
                )?;
                if imported_valid != 1 {
                    return Err(StoreError::Integrity(format!(
                        "migration {source} imported timestamp is invalid"
                    )));
                }
                if (state == "cutover")
                    != cutover_at
                        .as_deref()
                        .is_some_and(|value| !value.trim().is_empty())
                {
                    return Err(StoreError::Integrity(format!(
                        "migration {source} cutover timestamp disagrees with state"
                    )));
                }
                if let Some(cutover_at) = cutover_at.as_deref() {
                    let cutover_valid: i64 =
                        conn.query_row("SELECT julianday(?1) IS NOT NULL", [cutover_at], |row| {
                            row.get(0)
                        })?;
                    if cutover_valid != 1 {
                        return Err(StoreError::Integrity(format!(
                            "migration {source} cutover timestamp is invalid"
                        )));
                    }
                }
                if state == "imported" {
                    let actual_host: Option<String> = conn
                        .query_row(
                            "SELECT host_id FROM host_identity WHERE singleton_key=1",
                            [],
                            |row| row.get(0),
                        )
                        .optional()?;
                    let mut vm_statement = conn.prepare("SELECT vm_id FROM vms ORDER BY vm_id")?;
                    let actual_ids = vm_statement
                        .query_map([], |row| row.get::<_, String>(0))?
                        .collect::<std::result::Result<Vec<_>, _>>()?;
                    if actual_host.as_deref() != host.as_deref() || actual_ids != ids {
                        return Err(StoreError::Integrity(format!(
                            "migration {source} import manifest disagrees with authority state"
                        )));
                    }
                }
            }
            _ => {
                return Err(StoreError::Integrity(format!(
                    "migration {source} state is invalid"
                )))
            }
        }
    }
    drop(statement);
    validate_migration_operation_rows(conn)?;
    Ok(())
}

fn validate_migration_operation_rows(conn: &Connection) -> Result<()> {
    let missing_records: i64 = conn.query_row(
        "SELECT count(*) FROM operations o WHERE o.kind='migrate_vm' AND NOT EXISTS (SELECT 1 FROM migration_records r WHERE r.operation_id=o.operation_id)",
        [],
        |row| row.get(0),
    )?;
    if missing_records != 0 {
        return Err(StoreError::Integrity(
            "migrate_vm operation is missing its migration record".to_owned(),
        ));
    }
    let missing_cancels: i64 = conn.query_row(
        "SELECT count(*) FROM operations o WHERE o.kind='cancel_migration' AND NOT EXISTS (SELECT 1 FROM migration_cancellations c WHERE c.operation_id=o.operation_id)",
        [],
        |row| row.get(0),
    )?;
    if missing_cancels != 0 {
        return Err(StoreError::Integrity(
            "cancel_migration operation is missing its cancellation marker".to_owned(),
        ));
    }
    let mut statement = conn.prepare(
        "SELECT r.migration_id,r.role,r.operation_id,r.vm_id,r.peer_node_id,r.mode,r.placement_generation,r.handoff_epoch,r.receiver_url,r.local_phase,r.intent_recorded_at,r.intent_cleared_at,r.intent_clear_reason,r.send_invoked_at,r.receiver_ready_at,r.receive_started_at,r.receive_completed_at,r.cutover_observed_at,r.activation_observed_at,r.activated_at,r.refusal_code,r.refusal_reason,r.terminal_at,r.active,o.kind,o.vm_id,r.resolution_note,r.resolution_completed,r.resolution_recorded_at FROM migration_records r JOIN operations o ON o.operation_id=r.operation_id ORDER BY r.migration_id,r.role",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
            row.get::<_, i64>(6)?,
            row.get::<_, i64>(7)?,
            row.get::<_, String>(8)?,
            row.get::<_, String>(9)?,
            row.get::<_, Option<String>>(10)?,
            row.get::<_, Option<String>>(11)?,
            row.get::<_, Option<String>>(12)?,
            row.get::<_, Option<String>>(13)?,
            row.get::<_, Option<String>>(14)?,
            row.get::<_, Option<String>>(15)?,
            row.get::<_, Option<String>>(16)?,
            row.get::<_, Option<String>>(17)?,
            row.get::<_, Option<String>>(18)?,
            row.get::<_, Option<String>>(19)?,
            row.get::<_, Option<String>>(20)?,
            row.get::<_, Option<String>>(21)?,
            row.get::<_, Option<String>>(22)?,
            row.get::<_, i64>(23)?,
            row.get::<_, String>(24)?,
            row.get::<_, Option<String>>(25)?,
            row.get::<_, Option<String>>(26)?,
            row.get::<_, Option<i64>>(27)?,
            row.get::<_, Option<String>>(28)?,
        ))
    })?;
    for row in rows {
        let (
            migration_id,
            role,
            operation_id,
            vm_id,
            peer_node_id,
            mode,
            placement_generation,
            handoff_epoch,
            receiver_url,
            local_phase,
            intent_recorded_at,
            intent_cleared_at,
            intent_clear_reason,
            send_invoked_at,
            receiver_ready_at,
            receive_started_at,
            receive_completed_at,
            cutover_observed_at,
            activation_observed_at,
            activated_at,
            refusal_code,
            refusal_reason,
            terminal_at,
            active,
            operation_kind,
            operation_vm_id,
            resolution_note,
            resolution_completed,
            resolution_recorded_at,
        ) = row?;
        let migration_id = MigrationId::new(migration_id.clone())
            .map_err(|error| StoreError::Integrity(error.to_string()))?;
        let role = MigrationRole::parse(&role).map_err(|error| {
            StoreError::Integrity(format!("migration {migration_id} role: {error}"))
        })?;
        let operation_id = OperationId::new(operation_id.clone())
            .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
        let vm_id =
            VmId::new(vm_id.clone()).map_err(|error| StoreError::Integrity(error.to_string()))?;
        HostId::new(peer_node_id.clone())
            .map_err(|error| StoreError::Integrity(error.to_string()))?;
        MigrationMode::parse(&mode).map_err(|error| StoreError::Integrity(error.to_string()))?;
        MigrationPhase::parse(&local_phase)
            .map_err(|error| StoreError::Integrity(error.to_string()))?;
        parse_migration_receiver_url(&receiver_url).map_err(|reason| {
            StoreError::Integrity(format!("migration {migration_id}: {reason}"))
        })?;
        if placement_generation < 1 || handoff_epoch < 1 {
            return Err(StoreError::Integrity(format!(
                "migration {migration_id} has a non-positive fence"
            )));
        }
        if operation_kind != "migrate_vm" || operation_vm_id.as_deref() != Some(vm_id.as_str()) {
            return Err(StoreError::Integrity(format!(
                "migration {migration_id} operation disagrees with its record"
            )));
        }
        let expected_operation_id = migration_operation_id(&migration_id, role)
            .map_err(|error| StoreError::Integrity(error.to_string()))?;
        if expected_operation_id != operation_id {
            return Err(StoreError::Integrity(format!(
                "migration {migration_id} role operation id is not deterministic"
            )));
        }
        if role == MigrationRole::Destination
            && (intent_recorded_at.is_some()
                || intent_cleared_at.is_some()
                || intent_clear_reason.is_some()
                || send_invoked_at.is_some())
        {
            return Err(StoreError::Integrity(format!(
                "destination migration {migration_id} carries source-only markers"
            )));
        }
        if intent_cleared_at.is_some() && intent_recorded_at.is_none() {
            return Err(StoreError::Integrity(format!(
                "migration {migration_id} cleared an intent that was never recorded"
            )));
        }
        if send_invoked_at.is_some() && intent_recorded_at.is_none() {
            return Err(StoreError::Integrity(format!(
                "migration {migration_id} invoked send without a durable intent"
            )));
        }
        if activated_at.is_some()
            && (activation_observed_at.is_none() || receive_completed_at.is_none())
        {
            return Err(StoreError::Integrity(format!(
                "migration {migration_id} activated before receive/observation proof"
            )));
        }
        if refusal_code.is_some() != refusal_reason.is_some() {
            return Err(StoreError::Integrity(format!(
                "migration {migration_id} refusal details are incomplete"
            )));
        }
        if refusal_code
            .as_deref()
            .is_some_and(|value| value.trim().is_empty())
            || refusal_reason
                .as_deref()
                .is_some_and(|value| value.trim().is_empty())
        {
            return Err(StoreError::Integrity(format!(
                "migration {migration_id} refusal details must be non-empty"
            )));
        }
        if matches!(local_phase.as_str(), "cleanup_pending" | "needs_attention")
            && refusal_code.is_none()
        {
            return Err(StoreError::Integrity(format!(
                "migration {migration_id} {local_phase} requires paired refusal evidence"
            )));
        }
        let active_flag = active == 1;
        if active_flag != terminal_at.is_none() {
            return Err(StoreError::Integrity(format!(
                "migration {migration_id} active flag disagrees with terminal marker"
            )));
        }
        if matches!(
            local_phase.as_str(),
            "completed" | "refused" | "rolled_back"
        ) && terminal_at.is_none()
        {
            return Err(StoreError::Integrity(format!(
                "migration {migration_id} terminal phase lacks terminal marker"
            )));
        }
        if local_phase == "cleanup_pending" && (!active_flag || terminal_at.is_some()) {
            return Err(StoreError::Integrity(format!(
                "migration {migration_id} cleanup_pending must be active and non-terminal"
            )));
        }
        if local_phase == "needs_attention" && (!active_flag || terminal_at.is_some()) {
            return Err(StoreError::Integrity(format!(
                "migration {migration_id} needs_attention must be active and non-terminal"
            )));
        }
        if resolution_note.is_some() != resolution_recorded_at.is_some()
            || resolution_note.is_some() != resolution_completed.is_some()
        {
            return Err(StoreError::Integrity(format!(
                "migration {migration_id} resolution evidence is incomplete"
            )));
        }
        if let Some(note) = resolution_note.as_deref() {
            if note.trim().is_empty() || !matches!(resolution_completed, Some(0) | Some(1)) {
                return Err(StoreError::Integrity(format!(
                    "migration {migration_id} resolution note/outcome is invalid"
                )));
            }
            let resolved_completed = resolution_completed == Some(1);
            let phase_valid = if resolved_completed {
                local_phase == "completed" && !active_flag && terminal_at.is_some()
            } else {
                (local_phase == "needs_attention" && active_flag && terminal_at.is_none())
                    || (matches!(local_phase.as_str(), "refused" | "rolled_back")
                        && !active_flag
                        && terminal_at.is_some())
            };
            if !phase_valid {
                return Err(StoreError::Integrity(format!(
                    "migration {migration_id} resolution outcome disagrees with phase"
                )));
            }
        }
        let _ = (receiver_ready_at, receive_started_at, cutover_observed_at);
    }
    drop(statement);

    let mut cancellations = conn.prepare(
        "SELECT c.operation_id,c.migration_id,c.target_role,c.target_operation_id,c.vm_id,c.placement_generation,c.handoff_epoch,c.requested_at,c.consumed_at,c.outcome,o.kind,o.vm_id FROM migration_cancellations c JOIN operations o ON o.operation_id=c.operation_id ORDER BY c.operation_id",
    )?;
    for row in cancellations.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, i64>(5)?,
            row.get::<_, i64>(6)?,
            row.get::<_, String>(7)?,
            row.get::<_, Option<String>>(8)?,
            row.get::<_, Option<String>>(9)?,
            row.get::<_, String>(10)?,
            row.get::<_, Option<String>>(11)?,
        ))
    })? {
        let (
            operation_id,
            migration_id,
            target_role,
            target_operation_id,
            vm_id,
            placement_generation,
            handoff_epoch,
            requested_at,
            consumed_at,
            outcome,
            operation_kind,
            operation_vm_id,
        ) = row?;
        let migration_id = MigrationId::new(migration_id)
            .map_err(|error| StoreError::Integrity(error.to_string()))?;
        let target_role = MigrationRole::parse(&target_role)
            .map_err(|error| StoreError::Integrity(error.to_string()))?;
        let target_operation_id = OperationId::new(target_operation_id)
            .map_err(|error| StoreError::Integrity(error.to_string()))?;
        let vm_id = VmId::new(vm_id).map_err(|error| StoreError::Integrity(error.to_string()))?;
        if placement_generation < 1 || handoff_epoch < 1 {
            return Err(StoreError::Integrity(format!(
                "cancellation {operation_id} has a non-positive fence"
            )));
        }
        if operation_kind != "cancel_migration"
            || operation_vm_id.as_deref() != Some(vm_id.as_str())
        {
            return Err(StoreError::Integrity(format!(
                "cancellation {operation_id} disagrees with its operation"
            )));
        }
        let expected_cancel_id = migration_cancel_operation_id(&migration_id, target_role)
            .map_err(|error| StoreError::Integrity(error.to_string()))?;
        if expected_cancel_id.as_str() != operation_id {
            return Err(StoreError::Integrity(format!(
                "cancellation {operation_id} operation id is not deterministic"
            )));
        }
        let expected_target_id = migration_operation_id(&migration_id, target_role)
            .map_err(|error| StoreError::Integrity(error.to_string()))?;
        if expected_target_id != target_operation_id {
            return Err(StoreError::Integrity(format!(
                "cancellation {operation_id} target operation id is not deterministic"
            )));
        }
        let requested_valid: i64 =
            conn.query_row("SELECT julianday(?1) IS NOT NULL", [requested_at], |row| {
                row.get(0)
            })?;
        if requested_valid != 1 || consumed_at.is_some() != outcome.is_some() {
            return Err(StoreError::Integrity(format!(
                "cancellation {operation_id} timestamp/outcome state is invalid"
            )));
        }
        if let Some(outcome) = outcome.as_deref() {
            MigrationCancellationOutcome::parse(outcome)?;
        }
        let target: Option<(String, String, i64, i64)> = conn
            .query_row(
                "SELECT operation_id,vm_id,placement_generation,handoff_epoch FROM migration_records WHERE migration_id=?1 AND role=?2",
                params![migration_id.as_str(), target_role.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        if let Some((target_op, target_vm, target_generation, target_epoch)) = target {
            if target_op != target_operation_id.as_str()
                || target_vm != vm_id.as_str()
                || target_generation != placement_generation
                || target_epoch != handoff_epoch
            {
                return Err(StoreError::Integrity(format!(
                    "cancellation {operation_id} disagrees with its target migration record"
                )));
            }
        }
    }
    Ok(())
}

fn validate_host_rows(conn: &Connection) -> Result<()> {
    let row: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT host_id,capabilities_json,resource_version FROM host_identity WHERE singleton_key=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    if let Some((id, capabilities, version)) = row {
        host_id(id.clone()).map_err(|error| {
            StoreError::Integrity(format!("host {id} identity is invalid: {error}"))
        })?;
        resource_version(version).map_err(|error| {
            StoreError::Integrity(format!("host {id} resource version is invalid: {error}"))
        })?;
        serde_json::from_str::<HostCapabilities>(&capabilities).map_err(|error| {
            StoreError::Integrity(format!("host {id} capabilities are invalid: {error}"))
        })?;
    }
    Ok(())
}

fn validate_schema_objects(conn: &Connection) -> Result<()> {
    const REQUIRED: &[(&str, &str)] = &[
        ("table", "schema_migrations"),
        ("table", "host_identity"),
        ("table", "vms"),
        ("table", "attachments"),
        ("table", "operations"),
        ("table", "operation_steps"),
        ("table", "idempotency_keys"),
        ("table", "events"),
        ("table", "ownership_markers"),
        ("table", "migration_state"),
        ("table", "operation_recovery_assessments"),
        ("table", "migration_records"),
        ("table", "migration_cancellations"),
        ("index", "operations_vm_id_idx"),
        ("index", "operations_volume_id_idx"),
        ("index", "operations_recovery_idx"),
        ("index", "operations_listing_idx"),
        ("index", "operations_volume_recovery_idx"),
        ("index", "events_operation_id_idx"),
        ("index", "events_vm_id_idx"),
        ("index", "operation_recovery_latest_idx"),
        ("index", "migration_records_active_vm_idx"),
        ("index", "migration_records_vm_role_idx"),
        ("index", "migration_records_source_intent_idx"),
        ("index", "migration_records_terminal_idx"),
        ("index", "migration_cancellations_target_idx"),
        ("index", "migration_cancellations_vm_idx"),
    ];
    for (kind, name) in REQUIRED {
        let count: i64 = conn.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type=?1 AND name=?2",
            params![kind, name],
            |row| row.get(0),
        )?;
        if count != 1 {
            return Err(StoreError::Schema(format!(
                "required {kind} {name} is missing"
            )));
        }
    }
    Ok(())
}

fn recovery_classification_text(value: RecoveryClassification) -> &'static str {
    match value {
        RecoveryClassification::OwnershipMatched => "ownership_matched",
        RecoveryClassification::OwnedAliveSocketUnavailable => "owned_alive_socket_unavailable",
        RecoveryClassification::ExitedOwned => "exited_owned",
        RecoveryClassification::ForeignConflict => "foreign_conflict",
        RecoveryClassification::AmbiguousPreserve => "ambiguous_preserve",
        RecoveryClassification::DuplicateConflict => "duplicate_conflict",
        RecoveryClassification::CorruptOwnership => "corrupt_ownership",
    }
}

fn recovery_classification(value: &str) -> Result<RecoveryClassification> {
    match value {
        "ownership_matched" => Ok(RecoveryClassification::OwnershipMatched),
        "owned_alive_socket_unavailable" => Ok(RecoveryClassification::OwnedAliveSocketUnavailable),
        "exited_owned" => Ok(RecoveryClassification::ExitedOwned),
        "foreign_conflict" => Ok(RecoveryClassification::ForeignConflict),
        "ambiguous_preserve" => Ok(RecoveryClassification::AmbiguousPreserve),
        "duplicate_conflict" => Ok(RecoveryClassification::DuplicateConflict),
        "corrupt_ownership" => Ok(RecoveryClassification::CorruptOwnership),
        other => Err(StoreError::Integrity(format!(
            "invalid recovery classification {other}"
        ))),
    }
}

fn recovery_disposition_text(value: RecoveryDisposition) -> &'static str {
    match value {
        RecoveryDisposition::OwnershipMatchedPendingControl => "ownership_matched_pending_control",
        RecoveryDisposition::ExitedPendingPolicy => "exited_pending_policy",
        RecoveryDisposition::Quarantined => "quarantined",
    }
}

fn recovery_disposition(value: &str) -> Result<RecoveryDisposition> {
    match value {
        "ownership_matched_pending_control" => {
            Ok(RecoveryDisposition::OwnershipMatchedPendingControl)
        }
        "exited_pending_policy" => Ok(RecoveryDisposition::ExitedPendingPolicy),
        "quarantined" => Ok(RecoveryDisposition::Quarantined),
        other => Err(StoreError::Integrity(format!(
            "invalid recovery disposition {other}"
        ))),
    }
}

fn validate_recovery_mapping(
    classification: RecoveryClassification,
    disposition: RecoveryDisposition,
) -> Result<()> {
    let valid = matches!(
        (classification, disposition),
        (
            RecoveryClassification::OwnershipMatched,
            RecoveryDisposition::OwnershipMatchedPendingControl
        ) | (
            RecoveryClassification::ExitedOwned,
            RecoveryDisposition::ExitedPendingPolicy
        ) | (
            RecoveryClassification::OwnedAliveSocketUnavailable,
            RecoveryDisposition::Quarantined
        ) | (
            RecoveryClassification::ForeignConflict,
            RecoveryDisposition::Quarantined
        ) | (
            RecoveryClassification::AmbiguousPreserve,
            RecoveryDisposition::Quarantined
        ) | (
            RecoveryClassification::DuplicateConflict,
            RecoveryDisposition::Quarantined
        ) | (
            RecoveryClassification::CorruptOwnership,
            RecoveryDisposition::Quarantined
        )
    );
    if valid {
        Ok(())
    } else {
        Err(StoreError::InvalidDomain(
            "recovery classification/disposition mismatch".to_owned(),
        ))
    }
}

fn read_latest_recovery_assessment(
    conn: &Connection,
    operation_id: &str,
) -> Result<Option<StoredRecoveryAssessment>> {
    conn.query_row(
        "SELECT revision,active_attempt_token,classification,disposition,evidence_fingerprint,evidence_json FROM operation_recovery_assessments WHERE operation_id=?1 ORDER BY revision DESC LIMIT 1",
        [operation_id],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, String>(3)?, row.get::<_, String>(4)?, row.get::<_, String>(5)?)),
    ).optional()?.map(recovery_record).transpose()
}

fn read_recovery_assessment_by_fingerprint(
    conn: &Connection,
    operation_id: &str,
    attempt_token: &str,
    fingerprint: &str,
) -> Result<Option<StoredRecoveryAssessment>> {
    conn.query_row(
        "SELECT revision,active_attempt_token,classification,disposition,evidence_fingerprint,evidence_json FROM operation_recovery_assessments WHERE operation_id=?1 AND active_attempt_token=?2 AND evidence_fingerprint=?3",
        params![operation_id, attempt_token, fingerprint],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, String>(3)?, row.get::<_, String>(4)?, row.get::<_, String>(5)?)),
    ).optional()?.map(recovery_record).transpose()
}

fn recovery_record(
    raw: (i64, String, String, String, String, String),
) -> Result<StoredRecoveryAssessment> {
    let (revision, active_attempt_token, classification, disposition, fingerprint, evidence) = raw;
    validate_attempt_token(&active_attempt_token)?;
    if fingerprint.len() != 64
        || !fingerprint
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(StoreError::Integrity(
            "invalid recovery evidence fingerprint".to_owned(),
        ));
    }
    if evidence.len() > MAX_RECOVERY_EVIDENCE_BYTES {
        return Err(StoreError::Integrity(
            "recovery evidence exceeds 16 KiB".to_owned(),
        ));
    }
    let evidence: serde_json::Value = serde_json::from_str(&evidence)?;
    if !evidence.is_object() {
        return Err(StoreError::Integrity(
            "recovery evidence is not an object".to_owned(),
        ));
    }
    let actual = hex::encode(Sha256::digest(canonical_json(&evidence)?.as_bytes()));
    if actual != fingerprint {
        return Err(StoreError::Integrity(
            "recovery evidence fingerprint mismatch".to_owned(),
        ));
    }
    Ok(StoredRecoveryAssessment {
        record: RecoveryAssessmentRecord {
            revision: u64::try_from(revision)
                .map_err(|_| StoreError::Integrity("invalid recovery revision".to_owned()))?,
            classification: recovery_classification(&classification)?,
            disposition: recovery_disposition(&disposition)?,
            evidence_fingerprint: fingerprint,
            evidence,
        },
    })
}

fn validate_vm_rows(conn: &Connection) -> Result<()> {
    let mut statement = conn.prepare("SELECT vm_id,definition_json,requested_power_state,observed_power_state,resource_version FROM vms")?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, i64>(4)?,
        ))
    })?;
    for row in rows {
        let (id, json, requested, observed, version) = row?;
        let definition: VmDefinition = serde_json::from_str(&json).map_err(|error| {
            StoreError::Integrity(format!("VM {id} definition is invalid: {error}"))
        })?;
        if definition.id.as_str() != id
            || requested_text(definition.requested_power_state) != requested
            || observed_text(definition.observed_power_state) != observed
            || version_i64(definition.resource_version)? != version
        {
            return Err(StoreError::Integrity(format!(
                "VM {id} indexed columns disagree with definition_json"
            )));
        }
        let mut expected = definition
            .storage
            .iter()
            .map(|item| {
                (
                    item.attachment_id.clone(),
                    "storage".to_owned(),
                    item.storage_ref.clone(),
                )
            })
            .chain(definition.networks.iter().map(|item| {
                (
                    item.attachment_id.clone(),
                    "network".to_owned(),
                    item.network_ref.clone(),
                )
            }))
            .collect::<Vec<_>>();
        expected.sort();
        let mut attachment_statement = conn.prepare(
            "SELECT attachment_id,kind,provider_ref FROM attachments WHERE vm_id=?1 ORDER BY attachment_id",
        )?;
        let mut actual = attachment_statement
            .query_map([id.as_str()], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<std::result::Result<Vec<(String, String, String)>, _>>()?;
        actual.sort();
        if actual != expected {
            return Err(StoreError::Integrity(format!(
                "VM {id} attachment rows disagree with definition_json"
            )));
        }
    }
    Ok(())
}

fn validate_journal_rows(conn: &Connection) -> Result<()> {
    let mut operations =
        conn.prepare("SELECT operation_id FROM operations ORDER BY operation_id")?;
    for id in operations.query_map([], |row| row.get::<_, String>(0))? {
        let entry = read_operation_entry(conn, &id?)?;
        let stored = conn.query_row(
            "SELECT request_json,result_json,error_json,active_attempt_token,completed_attempt_token,completed_at,requested_by,external_operation_id,request_unix_ms,legacy_generation FROM operations WHERE operation_id=?1",
            [entry.operation.id.as_str()],
            |row| Ok(StoredOperationColumns {
                request: row.get(0)?,
                result: row.get(1)?,
                error: row.get(2)?,
                active_attempt_token: row.get(3)?,
                completed_attempt_token: row.get(4)?,
                completed_at: row.get(5)?,
                requested_by: row.get(6)?,
                external_operation_id: row.get(7)?,
                request_unix_ms: row.get(8)?,
                legacy_generation: row.get(9)?,
            }),
        )?;
        let canonical_result = entry.result.as_ref().map(canonical_json).transpose()?;
        let canonical_error = entry.error.as_ref().map(canonical_json).transpose()?;
        if stored.request != canonical_json(&entry.request)?
            || stored.result != canonical_result
            || stored.error != canonical_error
        {
            return Err(StoreError::Integrity(format!(
                "operation {} request/result/error JSON is not canonical",
                entry.operation.id
            )));
        }
        if let Some(token) = stored
            .active_attempt_token
            .as_deref()
            .or(stored.completed_attempt_token.as_deref())
        {
            validate_attempt_token(token).map_err(|_| {
                StoreError::Integrity(format!(
                    "operation {} has a non-canonical attempt token",
                    entry.operation.id
                ))
            })?;
        }
        let execution_columns_valid = match entry.operation.status {
            OperationStatus::Accepted => {
                entry.operation.attempt_count == 0
                    && stored.active_attempt_token.is_none()
                    && stored.completed_attempt_token.is_none()
                    && stored.completed_at.is_none()
            }
            OperationStatus::Running => {
                entry.operation.attempt_count > 0
                    && stored.active_attempt_token.is_some()
                    && stored.completed_attempt_token.is_none()
                    && stored.completed_at.is_none()
            }
            OperationStatus::Succeeded | OperationStatus::Failed | OperationStatus::Unsupported => {
                stored.active_attempt_token.is_none()
                    && stored.completed_attempt_token.is_some()
                    && stored.completed_at.is_some()
            }
        };
        if !execution_columns_valid {
            return Err(StoreError::Integrity(format!(
                "operation {} execution columns disagree with status",
                entry.operation.id
            )));
        }
        let computed = canonical_request_fingerprint(&entry.request)?;
        if entry.operation.request_fingerprint != computed {
            return Err(StoreError::Integrity(format!(
                "operation {} request fingerprint mismatch",
                entry.operation.id
            )));
        }
        enforce_request_metadata_invariants(&entry, &stored)?;
    }

    let mut mappings = conn.prepare("SELECT scope,idempotency_key,request_fingerprint,operation_id FROM idempotency_keys ORDER BY scope,idempotency_key")?;
    for row in mappings.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })? {
        let (scope, key, fingerprint, operation_id) = row?;
        let operation = read_operation_entry(conn, &operation_id)?;
        if fingerprint != operation.operation.request_fingerprint
            || fingerprint != canonical_request_fingerprint(&operation.request)?
        {
            return Err(StoreError::Integrity(format!(
                "idempotency mapping {scope}/{key} disagrees with operation {operation_id}"
            )));
        }
    }

    let mut steps = conn.prepare("SELECT operation_id,step_index,name,status,attempt_count,last_error FROM operation_steps ORDER BY operation_id,step_index")?;
    for row in steps.query_map([], |row| {
        Ok(serde_json::json!({
            "operation_id": row.get::<_, String>(0)?,
            "index": row.get::<_, i64>(1)?,
            "name": row.get::<_, String>(2)?,
            "status": row.get::<_, String>(3)?,
            "attempt_count": row.get::<_, i64>(4)?,
            "last_error": row.get::<_, Option<String>>(5)?,
        }))
    })? {
        serde_json::from_value::<OperationStep>(row?)
            .map_err(|error| StoreError::Integrity(format!("invalid operation step: {error}")))?;
    }

    let mut events = conn.prepare("SELECT event_id,sequence,operation_id,vm_id,kind,payload_json FROM events ORDER BY sequence")?;
    let mut expected_event_sequence = 1_i64;
    for row in events.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
        ))
    })? {
        let (id, sequence, operation_id, vm_id, kind, payload) = row?;
        if sequence != expected_event_sequence {
            return Err(StoreError::Integrity(format!(
                "event sequence {sequence} is not contiguous; expected {expected_event_sequence}"
            )));
        }
        expected_event_sequence = expected_event_sequence
            .checked_add(1)
            .ok_or_else(|| StoreError::Integrity("event sequence overflow".to_owned()))?;
        let value = serde_json::json!({
            "id": id, "sequence": sequence, "operation_id": operation_id,
            "vm_id": vm_id, "kind": kind,
            "payload": serde_json::from_str::<serde_json::Value>(&payload)?,
        });
        serde_json::from_value::<OperationEvent>(value)
            .map_err(|error| StoreError::Integrity(format!("invalid event: {error}")))?;
    }

    let mut markers = conn.prepare("SELECT vm_id,owner_id,ownership,recovery,marker_version FROM ownership_markers ORDER BY vm_id")?;
    for row in markers.query_map([], |row| {
        Ok(serde_json::json!({
            "vm_id": row.get::<_, String>(0)?, "owner_id": row.get::<_, String>(1)?,
            "ownership": row.get::<_, String>(2)?, "recovery": row.get::<_, String>(3)?,
            "marker_version": row.get::<_, i64>(4)?,
        }))
    })? {
        serde_json::from_value::<OwnershipMarker>(row?)
            .map_err(|error| StoreError::Integrity(format!("invalid ownership marker: {error}")))?;
    }
    Ok(())
}

/// Enforces the durable request-metadata invariants for one operation row.
///
/// 1. `requested_by`/`external_operation_id`/`request_unix_ms` are all-or-nothing.
/// 2. All-NULL rows are pre-0004 rows and always allowed regardless of id
///    prefix; a stray `legacy_generation` with no other metadata is corruption.
/// 3. Present metadata must pass `OperationRequestMetadata::validate()`.
/// 4. Legacy-origin enforcement applies only when metadata is present: a
///    `legacy:` operation must carry a legacy generation.
/// 5. A stored legacy generation must be at least one.
///
/// The stored-vs-entry `legacy_generation` cross-check (agreement between the
/// reconstructed entry and the stored column) is deliberately defensive: both
/// sides are reconstructed from the same SQLite column, so it cannot detect a
/// divergence no external writer produced. The meaningful guards are rule 4
/// (a `legacy:` operation with metadata must still carry a generation) and
/// rule 2's stray-generation rejection (a generation with no metadata is
/// corruption); the remaining cross-checks only catch local reconstruction
/// bugs.
fn enforce_request_metadata_invariants(
    entry: &OperationJournalEntry,
    stored: &StoredOperationColumns,
) -> Result<()> {
    let core_any_present = stored.requested_by.is_some()
        | stored.external_operation_id.is_some()
        | stored.request_unix_ms.is_some();
    let core_all_present = stored.requested_by.is_some()
        && stored.external_operation_id.is_some()
        && stored.request_unix_ms.is_some();
    if core_any_present != core_all_present {
        return Err(StoreError::Integrity(format!(
            "operation {} has partial request metadata",
            entry.operation.id
        )));
    }
    if let Some(generation) = stored.legacy_generation {
        if generation < 1 {
            return Err(StoreError::Integrity(format!(
                "operation {} has a stored legacy generation below one",
                entry.operation.id
            )));
        }
    }
    if !core_all_present {
        // All-NULL rows are pre-0004 rows (the only state they can have). They
        // carry no metadata and are always legitimate; a legacy generation
        // without any other metadata column is stray corruption.
        if entry.request_metadata.is_some() {
            return Err(StoreError::Integrity(format!(
                "operation {} request metadata columns disagree with reconstructed entry",
                entry.operation.id
            )));
        }
        if stored.legacy_generation.is_some() {
            return Err(StoreError::Integrity(format!(
                "operation {} has a stray legacy generation without request metadata",
                entry.operation.id
            )));
        }
        return Ok(());
    }
    let metadata = entry.request_metadata.as_ref().ok_or_else(|| {
        StoreError::Integrity(format!(
            "operation {} request metadata columns disagree with reconstructed entry",
            entry.operation.id
        ))
    })?;
    metadata.validate().map_err(|error| {
        StoreError::Integrity(format!(
            "operation {} has invalid request metadata: {error}",
            entry.operation.id
        ))
    })?;
    if entry
        .operation
        .id
        .as_str()
        .starts_with(LEGACY_OPERATION_ID_PREFIX)
        && metadata.legacy_generation.is_none()
    {
        return Err(StoreError::Integrity(format!(
            "operation {} is legacy-provenance but lacks a legacy generation",
            entry.operation.id
        )));
    }
    if stored.legacy_generation.is_some() != metadata.legacy_generation.is_some() {
        return Err(StoreError::Integrity(format!(
            "operation {} legacy generation columns disagree with reconstructed entry",
            entry.operation.id
        )));
    }
    Ok(())
}

/// Derive the authoritative `UpdateVm` execution effect inside the
/// acceptance transaction, before the desired definition overwrites the VM
/// row. Compute-only, metadata-only, combined, and complete no-op updates all
/// keep the existing `UpdateVm` journal kind. Every compute-unchanged update
/// (metadata changed or not) is classified `metadata_only`; only an actual
/// compute change takes the compute-execution path.
fn derive_update_vm_effect(
    conn: &Connection,
    request: &AcceptOperation<'_>,
) -> Result<Option<UpdateVmEffect>> {
    if request.operation.kind != OperationKind::UpdateVm {
        return Ok(None);
    }
    let vm_id = required_vm_id(request.operation)?;
    let desired = required_desired_vm(request)?;
    let current_json: String = conn
        .query_row(
            "SELECT definition_json FROM vms WHERE vm_id=?1 AND deleted_at IS NULL",
            [vm_id.as_str()],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound {
            kind: "vm",
            id: vm_id.to_string(),
        })?;
    let current: VmDefinition = serde_json::from_str(&current_json)?;
    let compute_changed = desired.compute != current.compute;
    Ok(Some(if compute_changed {
        UpdateVmEffect::ComputeChanged
    } else {
        UpdateVmEffect::MetadataOnly
    }))
}

const UPDATE_VM_EFFECT_EVENT_KIND: &str = "operation.update_vm_effect";

fn read_update_vm_effect(
    conn: &Connection,
    operation: &Operation,
) -> Result<Option<UpdateVmEffect>> {
    let mut statement = conn.prepare(
        "SELECT vm_id,payload_json FROM events WHERE operation_id=?1 AND kind=?2 ORDER BY sequence",
    )?;
    let rows = statement
        .query_map(
            params![operation.id.as_str(), UPDATE_VM_EFFECT_EVENT_KIND],
            |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, String>(1)?)),
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if rows.is_empty() {
        return Ok(None);
    }
    if operation.kind != OperationKind::UpdateVm {
        return Err(StoreError::Integrity(format!(
            "operation {} carries an update_vm_effect event on kind {}",
            operation.id,
            operation_kind_text(operation.kind)
        )));
    }
    if rows.len() != 1 {
        return Err(StoreError::Integrity(format!(
            "operation {} carries multiple update_vm_effect events",
            operation.id
        )));
    }
    let (event_vm_id, payload_json) = &rows[0];
    if event_vm_id.as_deref() != operation.vm_id().map(VmId::as_str) {
        return Err(StoreError::Integrity(format!(
            "operation {} update_vm_effect event targets a different VM",
            operation.id
        )));
    }
    let payload: serde_json::Value = serde_json::from_str(payload_json).map_err(|error| {
        StoreError::Integrity(format!(
            "operation {} update_vm_effect event is malformed: {error}",
            operation.id
        ))
    })?;
    let object = payload.as_object().ok_or_else(|| {
        StoreError::Integrity(format!(
            "operation {} update_vm_effect event must be a JSON object",
            operation.id
        ))
    })?;
    if object.len() != 1 || !object.contains_key("effect") {
        return Err(StoreError::Integrity(format!(
            "operation {} update_vm_effect event must contain only effect",
            operation.id
        )));
    }
    let effect: UpdateVmEffect =
        serde_json::from_value(object["effect"].clone()).map_err(|error| {
            StoreError::Integrity(format!(
                "operation {} update_vm_effect event is invalid: {error}",
                operation.id
            ))
        })?;
    Ok(Some(effect))
}

/// ADR-053 O2a: refuse a new resize while any other resize operation for the
/// same volume is non-terminal or is a terminal typed partial waiting for
/// same-operation retry/operator resolution. This applies to offline and
/// online resize requests alike so a different-size operation cannot shadow
/// an unresolved or device-pending online resize.
fn has_competing_resize_conflict(
    conn: &Connection,
    volume_id: &str,
    exclude_operation_id: &str,
) -> Result<bool> {
    let mut statement = conn.prepare(
        "SELECT operation_id,status,error_json FROM operations WHERE volume_id=?1 AND kind='resize_volume' AND operation_id<>?2 ORDER BY operation_id",
    )?;
    let rows = statement.query_map(params![volume_id, exclude_operation_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
        ))
    })?;
    for row in rows {
        let (_id, status, error_json) = row?;
        if status == "accepted" || status == "running" {
            return Ok(true);
        }
        if status == "failed" {
            if let Some(error_json) = error_json {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(&error_json) {
                    if value.get("code").and_then(|code| code.as_str())
                        == Some("RESIZE_STORAGE_GROWN_DEVICE_PENDING")
                    {
                        return Ok(true);
                    }
                }
            }
        }
    }
    Ok(false)
}

/// Count-based unique event-id helper for per-attempt running events. A
/// same-operation retry (ADR-053 O2a partial retry) re-arms the operation to
/// `accepted` and claims it again, so attempt ordinal alone can collide.
fn next_running_event_id(conn: &Connection, operation_id: &str) -> Result<String> {
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM events WHERE operation_id=?1 AND kind='operation.running'",
        [operation_id],
        |row| row.get(0),
    )?;
    Ok(format!(
        "{operation_id}:running:{}",
        count.saturating_add(1)
    ))
}

/// Count-based unique terminal event id. Pre-existing rows used
/// `{operation_id}:terminal`; the first terminal event keeps that exact id
/// and subsequent terminal events after a same-operation re-arm are suffixed
/// with `:2`, `:3`, ...
fn next_terminal_event_id(conn: &Connection, operation_id: &str) -> Result<String> {
    let legacy = format!("{operation_id}:terminal");
    let prefix = format!("{legacy}:");
    let legacy_exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM events WHERE event_id=?1)",
        [&legacy],
        |row| row.get(0),
    )?;
    let prefixed: i64 = conn.query_row(
        "SELECT count(*) FROM events WHERE operation_id=?1 AND substr(event_id,1,?2)=?3",
        params![
            operation_id,
            i64::try_from(prefix.len()).unwrap_or(i64::MAX),
            prefix
        ],
        |row| row.get(0),
    )?;
    let count = i64::from(legacy_exists).saturating_add(prefixed);
    if count == 0 {
        Ok(legacy)
    } else {
        Ok(format!("{legacy}:{}", count.saturating_add(1)))
    }
}

fn next_labeled_event_id(
    conn: &Connection,
    operation_id: &str,
    kind: &str,
    label: &str,
) -> Result<String> {
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM events WHERE operation_id=?1 AND kind=?2",
        params![operation_id, kind],
        |row| row.get(0),
    )?;
    Ok(format!(
        "{operation_id}:{label}:{}",
        count.saturating_add(1)
    ))
}

fn validate_volume_resize_attachment_conn(
    conn: &Connection,
    volume_id: &str,
    attached_vm_id: Option<&str>,
    attachment_id: Option<&str>,
    online: bool,
) -> Result<()> {
    if !online {
        if attachment_id.is_some() {
            return Err(StoreError::InvalidDomain(
                "RESIZE_ONLINE_FIELDS_INVALID: attachment_id is only valid with online=true"
                    .to_owned(),
            ));
        }
    } else {
        if attached_vm_id.is_none() {
            return Err(StoreError::InvalidDomain(
                "RESIZE_ATTACHED_VM_REQUIRED: online resize requires attached_vm_id".to_owned(),
            ));
        }
        match attachment_id {
            None | Some("") => {
                return Err(StoreError::InvalidDomain(
                    "RESIZE_ATTACHMENT_ID_REQUIRED: online resize requires a non-empty attachment_id"
                        .to_owned(),
                ));
            }
            Some(value) => {
                cellhv_core_types::require_safe_id(value, "attachment_id")
                    .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
            }
        }
    }
    let mut statement = conn.prepare(
        "SELECT vm_id, attachment_id FROM attachments WHERE kind='storage' AND provider_ref=?1 ORDER BY vm_id, attachment_id",
    )?;
    let owners = statement
        .query_map([volume_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if owners.len() > 1 {
        return Err(StoreError::InvalidDomain(format!(
            "RESIZE_ATTACHMENT_AMBIGUOUS: volume {volume_id} has multiple durable storage attachment owners: {}",
            owners
                .iter()
                .map(|(vm, _)| vm.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    match (owners.first(), attached_vm_id) {
        (None, None) => {
            if online {
                return Err(StoreError::InvalidDomain(format!(
                    "RESIZE_ATTACHED_VM_MISMATCH: online resize requires volume {volume_id} to be attached"
                )));
            }
            Ok(())
        }
        (None, Some(vm_id)) => Err(StoreError::InvalidDomain(format!(
            "RESIZE_ATTACHED_VM_MISMATCH: volume {volume_id} has no durable storage attachment but resize supplied attached_vm_id '{vm_id}'"
        ))),
        (Some(_), None) => Err(StoreError::InvalidDomain(format!(
            "RESIZE_ATTACHED_VM_REQUIRED: volume {volume_id} is durably attached; an attached resize must carry the durable attached_vm_id"
        ))),
        (Some((owner, durable_attachment_id)), Some(vm_id)) => {
            if owner != vm_id {
                return Err(StoreError::InvalidDomain(format!(
                    "RESIZE_ATTACHED_VM_MISMATCH: volume {volume_id} is attached to VM '{owner}', not supplied VM '{vm_id}'"
                )));
            }
            if online {
                let supplied = attachment_id.unwrap_or_default();
                if durable_attachment_id != supplied {
                    return Err(StoreError::InvalidDomain(format!(
                        "RESIZE_ATTACHMENT_ID_MISMATCH: volume {volume_id} on VM '{vm_id}' is attached with attachment_id '{durable_attachment_id}', not supplied '{supplied}'"
                    )));
                }
            }
            let power: Option<(String, String, Option<String>)> = conn
                .query_row(
                    "SELECT requested_power_state, observed_power_state, deleted_at FROM vms WHERE vm_id=?1",
                    [vm_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            let Some((requested, observed, deleted_at)) = power else {
                return Err(StoreError::InvalidDomain(format!(
                    "RESIZE_VM_NOT_FOUND: volume {volume_id} is attached to missing VM '{vm_id}'"
                )));
            };
            if deleted_at.is_some() {
                return Err(StoreError::InvalidDomain(format!(
                    "RESIZE_VM_NOT_FOUND: volume {volume_id} is attached to deleted VM '{vm_id}'"
                )));
            }
            if online {
                if requested != "running" {
                    return Err(StoreError::InvalidDomain(format!(
                        "RESIZE_VM_NOT_RUNNING: volume {volume_id} attached VM '{vm_id}' desired_power_state is '{requested}', not 'running'"
                    )));
                }
                if observed == "unknown" {
                    return Err(StoreError::InvalidDomain(format!(
                        "RESIZE_VM_STATE_UNOBSERVED: volume {volume_id} attached VM '{vm_id}' has no observed power state"
                    )));
                }
                if observed != "running" {
                    return Err(StoreError::InvalidDomain(format!(
                        "RESIZE_VM_NOT_RUNNING: volume {volume_id} attached VM '{vm_id}' observed_power_state is '{observed}', not 'running'"
                    )));
                }
                return Ok(());
            }
            if requested != "stopped" {
                return Err(StoreError::InvalidDomain(format!(
                    "RESIZE_VM_NOT_STOPPED: volume {volume_id} attached VM '{vm_id}' desired_power_state is '{requested}', not 'stopped'"
                )));
            }
            if observed == "unknown" {
                return Err(StoreError::InvalidDomain(format!(
                    "RESIZE_VM_STATE_UNOBSERVED: volume {volume_id} attached VM '{vm_id}' has no observed power state"
                )));
            }
            if observed != "stopped" {
                return Err(StoreError::InvalidDomain(format!(
                    "RESIZE_VM_NOT_STOPPED: volume {volume_id} attached VM '{vm_id}' observed_power_state is '{observed}', not 'stopped'"
                )));
            }
            Ok(())
        }
    }
}

struct AttachVolumeRequest {
    vm_id: String,
    storage_ref: String,
    attachment_id: String,
    online: bool,
}

/// Parse the raw canonical `AttachVolume` request so forged/direct store calls
/// fail closed. Offline parsing only extracts the identity/online flag to
/// preserve every pre-existing stopped/next-boot behavior; online parsing
/// validates the complete qualified field set and rejects partial/malformed
/// wire fields before any desired-state or attachment row is written.
fn attach_volume_request(request: &serde_json::Value) -> Result<AttachVolumeRequest> {
    let command = request
        .get("command")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| {
            StoreError::InvalidDomain("attach request has no command object".to_owned())
        })?;
    if command.get("command").and_then(serde_json::Value::as_str) != Some("attach_volume") {
        return Err(StoreError::InvalidDomain(
            "attach request command tag is not attach_volume".to_owned(),
        ));
    }
    let vm_id = command
        .get("vm_id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| StoreError::InvalidDomain("attach request has no vm_id".to_owned()))?
        .to_owned();
    cellhv_core_types::require_safe_id(&vm_id, "vm_id")
        .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
    let attachment = command
        .get("attachment")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| {
            StoreError::InvalidDomain("attach request has no attachment object".to_owned())
        })?;
    let storage_ref = attachment
        .get("storage_ref")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| StoreError::InvalidDomain("attach request has no storage_ref".to_owned()))?
        .to_owned();
    let attachment_id = attachment
        .get("attachment_id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| StoreError::InvalidDomain("attach request has no attachment_id".to_owned()))?
        .to_owned();
    cellhv_core_types::require_safe_id(&storage_ref, "storage.storage_ref")
        .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
    cellhv_core_types::require_safe_id(&attachment_id, "storage.attachment_id")
        .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
    let online = match command.get("online") {
        None => false,
        Some(serde_json::Value::Bool(value)) => *value,
        Some(_) => {
            return Err(StoreError::InvalidDomain(
                "ATTACH_ONLINE_FIELDS_INVALID: attach request online must be a boolean".to_owned(),
            ))
        }
    };
    if online {
        if attachment_id == storage_ref {
            return Err(StoreError::InvalidDomain(
                "ATTACH_LEGACY_ID_FORBIDDEN: online attach requires an explicit attachment_id \
                 distinct from volume_id"
                    .to_owned(),
            ));
        }
        let allowed = [
            "attachment_id",
            "storage_ref",
            "read_only",
            "size_bytes",
            "seed_from",
            "backend_class",
            "nfs_mount_path",
            "nfs_fsid",
            "image_type",
            "migratable",
            "direct",
            "locator",
        ];
        if let Some(unknown) = attachment
            .keys()
            .find(|key| !allowed.contains(&key.as_str()))
        {
            return Err(StoreError::InvalidDomain(format!(
                "ATTACH_ONLINE_FIELDS_INVALID: online attach attachment has unknown field '{unknown}'"
            )));
        }
        let invalid = |reason: &str| {
            StoreError::InvalidDomain(format!("ATTACH_ONLINE_FIELDS_INVALID: {reason}"))
        };
        match attachment.get("read_only") {
            Some(serde_json::Value::Bool(false)) => {}
            Some(serde_json::Value::Bool(true)) => {
                return Err(invalid("online attach only qualifies writable volumes"))
            }
            _ => return Err(invalid("online attach read_only must be boolean false")),
        }
        for (key, label) in [
            ("size_bytes", "size_bytes"),
            ("seed_from", "seed_from"),
            ("nfs_mount_path", "nfs_mount_path"),
            ("nfs_fsid", "nfs_fsid"),
            ("migratable", "migratable"),
            ("direct", "direct"),
        ] {
            if !matches!(attachment.get(key), None | Some(serde_json::Value::Null)) {
                return Err(invalid(&format!(
                    "online attach must not carry {label} provisioning/export/copy fields"
                )));
            }
        }
        match attachment.get("backend_class") {
            None | Some(serde_json::Value::Null) => {}
            Some(serde_json::Value::String(value)) if value == "local" => {}
            _ => return Err(invalid("online attach only qualifies backend_class local")),
        }
        match attachment.get("image_type") {
            None | Some(serde_json::Value::Null) => {}
            Some(serde_json::Value::String(value)) if value == "raw" => {}
            _ => return Err(invalid("online attach only qualifies raw images")),
        }
        let expected_locator = format!("{storage_ref}.img");
        match attachment.get("locator") {
            Some(serde_json::Value::String(locator)) if *locator == expected_locator => {}
            _ => {
                return Err(invalid(&format!(
                    "online attach requires the canonical locator '{expected_locator}'"
                )))
            }
        }
    }
    Ok(AttachVolumeRequest {
        vm_id,
        storage_ref,
        attachment_id,
        online,
    })
}

/// ADR-053 O2b: validate durable VM state and clean detached volume/attachment
/// ownership for an online attach inside the acceptance transaction.
fn validate_online_attach_binding_conn(
    conn: &Connection,
    vm_id: &str,
    attachment_id: &str,
    storage_ref: &str,
) -> Result<()> {
    if attachment_id == storage_ref {
        return Err(StoreError::InvalidDomain(
            "ATTACH_LEGACY_ID_FORBIDDEN: online attach requires an explicit attachment_id \
             distinct from volume_id"
                .to_owned(),
        ));
    }
    let power: Option<(String, String, Option<String>)> = conn
        .query_row(
            "SELECT requested_power_state, observed_power_state, deleted_at FROM vms WHERE vm_id=?1",
            [vm_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((requested, observed, deleted_at)) = power else {
        return Err(StoreError::InvalidDomain(format!(
            "ATTACH_VM_NOT_FOUND: online attach target VM '{vm_id}' does not exist"
        )));
    };
    if deleted_at.is_some() {
        return Err(StoreError::InvalidDomain(format!(
            "ATTACH_VM_NOT_FOUND: online attach target VM '{vm_id}' is deleted"
        )));
    }
    if requested != "running" {
        return Err(StoreError::InvalidDomain(format!(
            "ATTACH_VM_NOT_RUNNING: online attach target VM '{vm_id}' desired_power_state is '{requested}', not 'running'"
        )));
    }
    if observed == "unknown" {
        return Err(StoreError::InvalidDomain(format!(
            "ATTACH_VM_STATE_UNOBSERVED: online attach target VM '{vm_id}' has no observed power state"
        )));
    }
    if observed != "running" {
        return Err(StoreError::InvalidDomain(format!(
            "ATTACH_VM_NOT_RUNNING: online attach target VM '{vm_id}' observed_power_state is '{observed}', not 'running'"
        )));
    }
    // A volume may already have exactly this desired attachment row when a
    // fresh retry converges after a prior accepted attempt; any other owner
    // (another VM, another attachment id) is a conflict and fails closed.
    let mut volume_owners = conn.prepare(
        "SELECT vm_id, attachment_id FROM attachments WHERE kind='storage' AND provider_ref=?1 ORDER BY vm_id, attachment_id",
    )?;
    let volume_owners = volume_owners
        .query_map([storage_ref], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for (owner_vm, owner_attachment) in volume_owners {
        if owner_vm == vm_id && owner_attachment == attachment_id {
            continue;
        }
        if owner_vm == vm_id {
            return Err(StoreError::InvalidDomain(format!(
                "ATTACH_ATTACHMENT_CONFLICT: volume '{storage_ref}' on VM '{vm_id}' already has attachment_id '{owner_attachment}', not '{attachment_id}'"
            )));
        }
        return Err(StoreError::InvalidDomain(format!(
            "ATTACH_VOLUME_ATTACHED: online attach requires a clean detached volume; volume '{storage_ref}' is already attached to VM '{owner_vm}'"
        )));
    }
    let mut attachment_owners = conn.prepare(
        "SELECT vm_id, provider_ref FROM attachments WHERE kind='storage' AND attachment_id=?1 ORDER BY vm_id",
    )?;
    let attachment_owners = attachment_owners
        .query_map([attachment_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for (owner_vm, owner_volume) in attachment_owners {
        if owner_vm == vm_id && owner_volume == storage_ref {
            continue;
        }
        return Err(StoreError::InvalidDomain(format!(
            "ATTACH_ATTACHMENT_CONFLICT: attachment_id '{attachment_id}' is already owned by VM '{owner_vm}' for volume '{owner_volume}'"
        )));
    }
    Ok(())
}

struct AttachNetworkRequest {
    vm_id: String,
    attachment_id: String,
    network_ref: String,
    online: bool,
    attachment: Option<cellhv_core_types::NetworkAttachmentRef>,
}

/// Parse and validate a canonical `AttachNetwork` request. Offline (B1
/// stopped) parsing only extracts the identity/online flag so every
/// pre-existing stopped behavior is preserved; online parsing requires the
/// complete access-mode attachment field set and rejects unknown/partial/
/// malformed wire fields and the legacy derived attachment id before any
/// desired-state or attachment row is written.
fn attach_network_request(request: &serde_json::Value) -> Result<AttachNetworkRequest> {
    let command = request
        .get("command")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| {
            StoreError::InvalidDomain("attach request has no command object".to_owned())
        })?;
    if command.get("command").and_then(serde_json::Value::as_str) != Some("attach_network") {
        return Err(StoreError::InvalidDomain(
            "attach request command tag is not attach_network".to_owned(),
        ));
    }
    let vm_id = command
        .get("vm_id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| StoreError::InvalidDomain("attach request has no vm_id".to_owned()))?
        .to_owned();
    cellhv_core_types::require_safe_id(&vm_id, "vm_id")
        .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
    let attachment_object = command
        .get("attachment")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| {
            StoreError::InvalidDomain("attach request has no attachment object".to_owned())
        })?;
    let attachment_id = attachment_object
        .get("attachment_id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| StoreError::InvalidDomain("attach request has no attachment_id".to_owned()))?
        .to_owned();
    let network_ref = attachment_object
        .get("network_ref")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| StoreError::InvalidDomain("attach request has no network_ref".to_owned()))?
        .to_owned();
    cellhv_core_types::require_safe_network_attachment_id(&attachment_id, "network.attachment_id")
        .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
    cellhv_core_types::require_safe_network_attachment_id(&network_ref, "network.network_ref")
        .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
    let online = match command.get("online") {
        None => false,
        Some(serde_json::Value::Bool(value)) => *value,
        Some(_) => {
            return Err(StoreError::InvalidDomain(
                "ATTACH_ONLINE_FIELDS_INVALID: attach request online must be a boolean".to_owned(),
            ))
        }
    };
    if !online {
        return Ok(AttachNetworkRequest {
            vm_id,
            attachment_id,
            network_ref,
            online,
            attachment: None,
        });
    }
    let legacy_id = format!("{vm_id}-{network_ref}");
    if attachment_id == network_ref || attachment_id == legacy_id || attachment_id == vm_id {
        return Err(StoreError::InvalidDomain(
            "ATTACH_LEGACY_ID_FORBIDDEN: online attach requires an explicit attachment_id not \
             derived from vm/network identity"
                .to_owned(),
        ));
    }
    let allowed_command = ["command", "vm_id", "attachment", "online"];
    if let Some(unknown) = command
        .keys()
        .find(|key| !allowed_command.contains(&key.as_str()))
    {
        return Err(StoreError::InvalidDomain(format!(
            "ATTACH_ONLINE_FIELDS_INVALID: online attach command has unknown field '{unknown}'"
        )));
    }
    let attachment_value = command
        .get("attachment")
        .cloned()
        .ok_or_else(|| StoreError::InvalidDomain("attach request has no attachment".to_owned()))?;
    let attachment: cellhv_core_types::NetworkAttachmentRef =
        serde_json::from_value(attachment_value).map_err(|error| {
            StoreError::InvalidDomain(format!(
                "ATTACH_ONLINE_FIELDS_INVALID: online attach attachment is malformed: {error}"
            ))
        })?;
    if attachment.attachment_id != attachment_id || attachment.network_ref != network_ref {
        return Err(StoreError::InvalidDomain(
            "ATTACH_ONLINE_FIELDS_INVALID: online attach attachment identity is malformed"
                .to_owned(),
        ));
    }
    if attachment.mac_address.is_none() {
        return Err(StoreError::InvalidDomain(
            "ATTACH_ONLINE_FIELDS_INVALID: online attach requires an explicit canonical MAC address"
                .to_owned(),
        ));
    }
    let Some(addressing) = attachment.addressing.as_ref() else {
        return Err(StoreError::InvalidDomain(
            "ATTACH_ONLINE_FIELDS_INVALID: online attach requires explicit IPv4 addressing"
                .to_owned(),
        ));
    };
    if addressing.cidr.trim().is_empty() || addressing.gateway.trim().is_empty() {
        return Err(StoreError::InvalidDomain(
            "ATTACH_ONLINE_FIELDS_INVALID: online attach requires complete explicit IPv4 \
             addressing (ip_address, cidr, gateway)"
                .to_owned(),
        ));
    }
    let access_mode = attachment.l2.as_ref().is_some_and(|l2| {
        l2.vlan_id.is_some()
            || l2
                .uplink_iface
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty())
            || l2
                .l2_segment_id
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty())
            || l2.migratable
            || l2
                .role
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty() && value.trim() != "tenant")
    });
    if !access_mode {
        return Err(StoreError::InvalidDomain(
            "ATTACH_ONLINE_FIELDS_INVALID: online attach only qualifies access-mode network attachments"
                .to_owned(),
        ));
    }
    Ok(AttachNetworkRequest {
        vm_id,
        attachment_id,
        network_ref,
        online,
        attachment: Some(attachment),
    })
}

/// ADR-053 O2c: validate durable VM state and attachment ownership for an
/// online NIC attach inside the acceptance transaction. Multiple NICs on the
/// same network are allowed; only the exact attachment id identity must be
/// unique.
fn validate_online_network_attach_binding_conn(
    conn: &Connection,
    vm_id: &str,
    attachment_id: &str,
    network_ref: &str,
) -> Result<()> {
    let legacy_id = format!("{vm_id}-{network_ref}");
    if attachment_id == network_ref || attachment_id == legacy_id || attachment_id == vm_id {
        return Err(StoreError::InvalidDomain(
            "ATTACH_LEGACY_ID_FORBIDDEN: online attach requires an explicit attachment_id not \
             derived from vm/network identity"
                .to_owned(),
        ));
    }
    let power: Option<(String, String, Option<String>)> = conn
        .query_row(
            "SELECT requested_power_state, observed_power_state, deleted_at FROM vms WHERE vm_id=?1",
            [vm_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((requested, observed, deleted_at)) = power else {
        return Err(StoreError::InvalidDomain(format!(
            "ATTACH_VM_NOT_FOUND: online attach target VM '{vm_id}' does not exist"
        )));
    };
    if deleted_at.is_some() {
        return Err(StoreError::InvalidDomain(format!(
            "ATTACH_VM_NOT_FOUND: online attach target VM '{vm_id}' is deleted"
        )));
    }
    if requested != "running" {
        return Err(StoreError::InvalidDomain(format!(
            "ATTACH_VM_NOT_RUNNING: online attach target VM '{vm_id}' desired_power_state is '{requested}', not 'running'"
        )));
    }
    if observed == "unknown" {
        return Err(StoreError::InvalidDomain(format!(
            "ATTACH_VM_STATE_UNOBSERVED: online attach target VM '{vm_id}' has no observed power state"
        )));
    }
    if observed != "running" {
        return Err(StoreError::InvalidDomain(format!(
            "ATTACH_VM_NOT_RUNNING: online attach target VM '{vm_id}' observed_power_state is '{observed}', not 'running'"
        )));
    }
    let mut attachment_owners = conn.prepare(
        "SELECT vm_id, provider_ref FROM attachments WHERE kind='network' AND attachment_id=?1 ORDER BY vm_id, provider_ref",
    )?;
    let attachment_owners = attachment_owners
        .query_map([attachment_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for (owner_vm, owner_network) in attachment_owners {
        if owner_vm == vm_id && owner_network == network_ref {
            continue;
        }
        return Err(StoreError::InvalidDomain(format!(
            "ATTACH_ATTACHMENT_CONFLICT: attachment_id '{attachment_id}' is already owned by VM '{owner_vm}' for network '{owner_network}'"
        )));
    }
    Ok(())
}

struct ResizeVolumeAttachmentRequest {
    volume_id: String,
    attached_vm_id: Option<String>,
    attachment_id: Option<String>,
    online: bool,
}

fn resize_volume_attachment_request(
    request: &serde_json::Value,
) -> Result<ResizeVolumeAttachmentRequest> {
    let command = request
        .get("command")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| {
            StoreError::InvalidDomain("resize request has no command object".to_owned())
        })?;
    if command.get("command").and_then(serde_json::Value::as_str) != Some("resize_volume") {
        return Err(StoreError::InvalidDomain(
            "resize request command tag is not resize_volume".to_owned(),
        ));
    }
    let volume_id = command
        .get("volume_id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| StoreError::InvalidDomain("resize request has no volume_id".to_owned()))?
        .to_owned();
    let attached_vm_id = match command.get("attached_vm_id") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(vm_id)) => Some(vm_id.clone()),
        Some(_) => {
            return Err(StoreError::InvalidDomain(
                "resize request attached_vm_id must be a string".to_owned(),
            ))
        }
    };
    if let Some(vm_id) = attached_vm_id.as_deref() {
        cellhv_core_types::require_safe_id(vm_id, "attached_vm_id")
            .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
    }
    let online = match command.get("online") {
        None => false,
        Some(serde_json::Value::Bool(value)) => *value,
        Some(_) => {
            return Err(StoreError::InvalidDomain(
                "RESIZE_ONLINE_FIELDS_INVALID: resize request online must be a boolean".to_owned(),
            ))
        }
    };
    let attachment_id = match command.get("attachment_id") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(value)) => Some(value.clone()),
        Some(_) => {
            return Err(StoreError::InvalidDomain(
                "RESIZE_ONLINE_FIELDS_INVALID: resize request attachment_id must be a string"
                    .to_owned(),
            ))
        }
    };
    match (online, attachment_id.as_deref()) {
        (true, None) | (true, Some("")) => {
            return Err(StoreError::InvalidDomain(
                "RESIZE_ATTACHMENT_ID_REQUIRED: online resize requires a non-empty attachment_id"
                    .to_owned(),
            ))
        }
        (true, Some(value)) => {
            cellhv_core_types::require_safe_id(value, "attachment_id")
                .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
            if attached_vm_id.is_none() {
                return Err(StoreError::InvalidDomain(
                    "RESIZE_ATTACHED_VM_REQUIRED: online resize requires attached_vm_id".to_owned(),
                ));
            }
        }
        (false, Some(_)) => {
            return Err(StoreError::InvalidDomain(
                "RESIZE_ONLINE_FIELDS_INVALID: attachment_id requires online=true".to_owned(),
            ))
        }
        (false, None) => {}
    }
    Ok(ResizeVolumeAttachmentRequest {
        volume_id,
        attached_vm_id,
        attachment_id,
        online,
    })
}

fn persist_accepted_desired_state(
    conn: &Connection,
    request: &AcceptOperation<'_>,
) -> Result<ResourceVersion> {
    let operation = request.operation;
    match operation.kind {
        OperationKind::CreateVm => {
            let expected = required_expected_vm_version(request)?;
            let desired = required_desired_vm(request)?;
            if desired.resource_version != expected {
                return Err(StoreError::InvalidDomain(
                    "create desired state must carry the accepted resource version".to_owned(),
                ));
            }
            conn.execute(
                "INSERT INTO vms (vm_id,definition_json,requested_power_state,observed_power_state,resource_version) VALUES (?1,?2,?3,?4,?5)",
                params![desired.id.as_str(), serde_json::to_string(desired)?, requested_text(desired.requested_power_state), observed_text(desired.observed_power_state), version_i64(desired.resource_version)?],
            ).map_err(|error| map_constraint(error, "vm", desired.id.as_str()))?;
            insert_attachments(conn, desired)?;
            Ok(desired.resource_version)
        }
        OperationKind::DeleteVm => {
            if request.desired_vm.is_some() {
                return Err(StoreError::InvalidDomain(
                    "delete must not include desired VM state".to_owned(),
                ));
            }
            let expected = required_expected_vm_version(request)?;
            let vm_id = required_vm_id(operation)?;
            let accepted = expected
                .next()
                .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
            let changed = conn.execute(
                "UPDATE vms SET deleted_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),resource_version=?1,definition_json=json_set(definition_json,'$.resource_version',?1),updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE vm_id=?2 AND resource_version=?3 AND deleted_at IS NULL",
                params![version_i64(accepted)?, vm_id.as_str(), version_i64(expected)?],
            )?;
            if changed != 1 {
                return Err(vm_version_error(conn, vm_id, expected)?);
            }
            Ok(accepted)
        }
        // E04/row-4: snapshot/clone/restore/delete operations are journal-only.
        // They never write the VM desired-state row, never bump a resource
        // version, and never require a desired VM. A volume-subject operation
        // has no VM to advance; a VM snapshot or VM snapshot restore leaves
        // the VM definition untouched.
        OperationKind::SnapshotVolume
        | OperationKind::CloneVolume
        | OperationKind::DeleteVolume
        | OperationKind::DeleteVolumeSnapshot
        | OperationKind::CreateVolume
        | OperationKind::ResizeVolume
        | OperationKind::RestoreVolume
        | OperationKind::SnapshotVm
        | OperationKind::RestoreSnapshot
        | OperationKind::MigrateVm
        | OperationKind::CancelMigration => {
            if request.desired_vm.is_some() {
                return Err(StoreError::InvalidDomain(
                    "journal-only operation must not include desired VM state".to_owned(),
                ));
            }
            match operation.subject {
                OperationSubject::Vm(_) => {
                    let expected = request.expected_vm_version.ok_or_else(|| {
                        StoreError::InvalidDomain(
                            "journal-only VM operation requires an expected VM resource version"
                                .to_owned(),
                        )
                    })?;
                    // Snapshot/restore writes nothing, but it must still
                    // refuse a missing VM or a stale expected version:
                    // accepting an operation against a generation that does
                    // not exist makes the journal lie about what was
                    // snapshotted or restored.
                    let vm_id = operation.vm_id().ok_or_else(|| {
                        StoreError::InvalidDomain(
                            "journal-only VM operation requires a VM subject".to_owned(),
                        )
                    })?;
                    let current = vm_version(conn, vm_id)?;
                    if current != expected {
                        return Err(vm_version_error(conn, vm_id, expected)?);
                    }
                    Ok(expected)
                }
                OperationSubject::Volume(_) => {
                    if request.expected_vm_version.is_some() {
                        return Err(StoreError::InvalidDomain(
                            "journal-only volume operation must not carry an expected VM version"
                                .to_owned(),
                        ));
                    }
                    if operation.kind == OperationKind::ResizeVolume {
                        let parsed = resize_volume_attachment_request(request.request)?;
                        if operation.volume_id().map(|id| id.as_str())
                            != Some(parsed.volume_id.as_str())
                        {
                            return Err(StoreError::InvalidDomain(format!(
                                "resize command volume_id '{}' disagrees with operation subject volume",
                                parsed.volume_id
                            )));
                        }
                        validate_volume_resize_attachment_conn(
                            conn,
                            &parsed.volume_id,
                            parsed.attached_vm_id.as_deref(),
                            parsed.attachment_id.as_deref(),
                            parsed.online,
                        )?;
                        if has_competing_resize_conflict(
                            conn,
                            &parsed.volume_id,
                            operation.id.as_str(),
                        )? {
                            return Err(StoreError::InvalidDomain(format!(
                                "RESIZE_OPERATION_CONFLICT: volume {} already has a non-terminal or device-pending resize operation",
                                parsed.volume_id
                            )));
                        }
                    }
                    // The idempotency ledger requires a positive version on
                    // replay. Volume operations carry their generation inside
                    // the fingerprint; 1 is a neutral journal marker that is
                    // never applied to any VM row (documented in
                    // docs/specs/cellhv-core-local-store.md).
                    ResourceVersion::new(1)
                        .map_err(|error| StoreError::InvalidDomain(error.to_string()))
                }
            }
        }
        // E07: attach/detach are dedicated attachment operations. The
        // accepted desired VM state carries the complete next topology, so
        // the VM row advances exactly like every other mutation, while the
        // attachment rows are reconciled to match it (insert on attach,
        // delete on detach). The generic arm below must not be used: it
        // rejects any topology change via `require_same_attachments`.
        OperationKind::AttachVolume => {
            let expected = required_expected_vm_version(request)?;
            let requested_vm_id = required_vm_id(operation)?;
            let desired = required_desired_vm(request)?;
            let accepted = expected
                .next()
                .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
            if desired.resource_version != accepted {
                return Err(StoreError::InvalidDomain(
                    "desired VM state must carry expected resource version + 1".to_owned(),
                ));
            }
            let parsed = attach_volume_request(request.request)?;
            if parsed.vm_id != requested_vm_id.as_str() {
                return Err(StoreError::InvalidDomain(
                    "attach command vm_id disagrees with operation subject VM".to_owned(),
                ));
            }
            if !desired.storage.iter().any(|item| {
                item.attachment_id == parsed.attachment_id && item.storage_ref == parsed.storage_ref
            }) {
                return Err(StoreError::InvalidDomain(
                    "attach desired topology does not carry the requested attachment".to_owned(),
                ));
            }
            if parsed.online {
                validate_online_attach_binding_conn(
                    conn,
                    &parsed.vm_id,
                    &parsed.attachment_id,
                    &parsed.storage_ref,
                )?;
            }
            let changed = conn.execute(
                "UPDATE vms SET definition_json=?1,requested_power_state=?2,observed_power_state=?3,resource_version=?4,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE vm_id=?5 AND resource_version=?6 AND deleted_at IS NULL",
                params![serde_json::to_string(desired)?, requested_text(desired.requested_power_state), observed_text(desired.observed_power_state), version_i64(accepted)?, desired.id.as_str(), version_i64(expected)?],
            )?;
            if changed != 1 {
                return Err(vm_version_error(conn, requested_vm_id, expected)?);
            }
            sync_storage_attachments(conn, desired, accepted)?;
            Ok(accepted)
        }
        OperationKind::DetachVolume => {
            let expected = required_expected_vm_version(request)?;
            let requested_vm_id = required_vm_id(operation)?;
            let desired = required_desired_vm(request)?;
            let accepted = expected
                .next()
                .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
            if desired.resource_version != accepted {
                return Err(StoreError::InvalidDomain(
                    "desired VM state must carry expected resource version + 1".to_owned(),
                ));
            }
            let changed = conn.execute(
                "UPDATE vms SET definition_json=?1,requested_power_state=?2,observed_power_state=?3,resource_version=?4,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE vm_id=?5 AND resource_version=?6 AND deleted_at IS NULL",
                params![serde_json::to_string(desired)?, requested_text(desired.requested_power_state), observed_text(desired.observed_power_state), version_i64(accepted)?, desired.id.as_str(), version_i64(expected)?],
            )?;
            if changed != 1 {
                return Err(vm_version_error(conn, requested_vm_id, expected)?);
            }
            sync_storage_attachments(conn, desired, accepted)?;
            Ok(accepted)
        }
        // B1: network attach/detach/replace are dedicated attachment
        // operations too. The accepted desired VM state carries the complete
        // next topology, so the VM row advances and the network attachment
        // rows are reconciled to match it.
        OperationKind::AttachNetwork => {
            let expected = required_expected_vm_version(request)?;
            let requested_vm_id = required_vm_id(operation)?;
            let desired = required_desired_vm(request)?;
            let accepted = expected
                .next()
                .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
            if desired.resource_version != accepted {
                return Err(StoreError::InvalidDomain(
                    "desired VM state must carry expected resource version + 1".to_owned(),
                ));
            }
            let parsed = attach_network_request(request.request)?;
            if parsed.vm_id != requested_vm_id.as_str() {
                return Err(StoreError::InvalidDomain(
                    "attach command vm_id disagrees with operation subject VM".to_owned(),
                ));
            }
            if parsed.online {
                let attachment = parsed.attachment.as_ref().ok_or_else(|| {
                    StoreError::InvalidDomain(
                        "ATTACH_ONLINE_FIELDS_INVALID: online attach has no validated attachment"
                            .to_owned(),
                    )
                })?;
                if !desired.networks.iter().any(|item| item == attachment) {
                    return Err(StoreError::InvalidDomain(
                        "online attach desired topology does not carry the requested attachment"
                            .to_owned(),
                    ));
                }
                validate_online_network_attach_binding_conn(
                    conn,
                    &parsed.vm_id,
                    &parsed.attachment_id,
                    &parsed.network_ref,
                )?;
            }
            let changed = conn.execute(
                "UPDATE vms SET definition_json=?1,requested_power_state=?2,observed_power_state=?3,resource_version=?4,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE vm_id=?5 AND resource_version=?6 AND deleted_at IS NULL",
                params![serde_json::to_string(desired)?, requested_text(desired.requested_power_state), observed_text(desired.observed_power_state), version_i64(accepted)?, desired.id.as_str(), version_i64(expected)?],
            )?;
            if changed != 1 {
                return Err(vm_version_error(conn, requested_vm_id, expected)?);
            }
            sync_network_attachments(conn, desired, accepted)?;
            Ok(accepted)
        }
        OperationKind::DetachNetwork | OperationKind::ReplaceNetworkAttachment => {
            let expected = required_expected_vm_version(request)?;
            let requested_vm_id = required_vm_id(operation)?;
            let desired = required_desired_vm(request)?;
            let accepted = expected
                .next()
                .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
            if desired.resource_version != accepted {
                return Err(StoreError::InvalidDomain(
                    "desired VM state must carry expected resource version + 1".to_owned(),
                ));
            }
            let changed = conn.execute(
                "UPDATE vms SET definition_json=?1,requested_power_state=?2,observed_power_state=?3,resource_version=?4,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE vm_id=?5 AND resource_version=?6 AND deleted_at IS NULL",
                params![serde_json::to_string(desired)?, requested_text(desired.requested_power_state), observed_text(desired.observed_power_state), version_i64(accepted)?, desired.id.as_str(), version_i64(expected)?],
            )?;
            if changed != 1 {
                return Err(vm_version_error(conn, requested_vm_id, expected)?);
            }
            sync_network_attachments(conn, desired, accepted)?;
            Ok(accepted)
        }
        _ => {
            let expected = required_expected_vm_version(request)?;
            let requested_vm_id = required_vm_id(operation)?;
            let desired = required_desired_vm(request)?;
            let accepted = expected
                .next()
                .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
            if desired.resource_version != accepted {
                return Err(StoreError::InvalidDomain(
                    "desired VM state must carry expected resource version + 1".to_owned(),
                ));
            }
            let changed = conn.execute(
                "UPDATE vms SET definition_json=?1,requested_power_state=?2,observed_power_state=?3,resource_version=?4,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE vm_id=?5 AND resource_version=?6 AND deleted_at IS NULL",
                params![serde_json::to_string(desired)?, requested_text(desired.requested_power_state), observed_text(desired.observed_power_state), version_i64(accepted)?, desired.id.as_str(), version_i64(expected)?],
            )?;
            if changed != 1 {
                return Err(vm_version_error(conn, requested_vm_id, expected)?);
            }
            require_same_attachments(conn, desired)?;

            Ok(accepted)
        }
    }
}

fn required_expected_vm_version(request: &AcceptOperation<'_>) -> Result<ResourceVersion> {
    request.expected_vm_version.ok_or_else(|| {
        StoreError::InvalidDomain("VM mutation requires an expected resource version".to_owned())
    })
}

fn required_vm_id(operation: &Operation) -> Result<&VmId> {
    operation.vm_id().ok_or_else(|| {
        StoreError::InvalidDomain(format!(
            "operation {} kind {} requires a VM subject",
            operation.id,
            operation_kind_text(operation.kind)
        ))
    })
}

fn required_desired_vm<'a>(request: &'a AcceptOperation<'_>) -> Result<&'a VmDefinition> {
    let desired = request.desired_vm.ok_or_else(|| {
        StoreError::InvalidDomain("mutation requires complete desired VM state".to_owned())
    })?;
    validate_definition(desired)?;
    if desired.id != *required_vm_id(request.operation)? {
        return Err(StoreError::InvalidDomain(
            "operation and desired VM identifiers differ".to_owned(),
        ));
    }
    Ok(desired)
}

fn canonical_json(value: &serde_json::Value) -> Result<String> {
    Ok(domain_canonical_json(value)?)
}

fn schema_fingerprint(conn: &Connection) -> Result<String> {
    let mut statement = conn.prepare(
        "SELECT type,name,tbl_name,sql FROM sqlite_master WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%' ORDER BY type,name,tbl_name",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    let mut digest = Sha256::new();
    for row in rows {
        let (kind, name, table, sql) = row?;
        for value in [kind, name, table, normalize_schema_sql(&sql)] {
            digest.update((value.len() as u64).to_be_bytes());
            digest.update(value.as_bytes());
        }
    }
    Ok(hex::encode(digest.finalize()))
}

fn normalize_schema_sql(sql: &str) -> String {
    sql.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Reconcile the VM's `storage` attachment rows to the accepted topology.
///
/// Attach and detach are the only operations that legitimately change the
/// attachment set. They run this inside the acceptance transaction so the
/// durable attachment projection commits atomically with the VM row. Rows of
/// `kind = 'network'` are never touched (network attach/detach remain their
/// own operation types), and an existing storage row keeps its identity but
/// adopts the new version/provider reference.
fn sync_storage_attachments(
    conn: &Connection,
    definition: &VmDefinition,
    accepted: ResourceVersion,
) -> Result<()> {
    let desired: Vec<(&str, &str)> = definition
        .storage
        .iter()
        .map(|item| (item.attachment_id.as_str(), item.storage_ref.as_str()))
        .collect();
    // Delete storage rows that the accepted topology no longer carries.
    let existing: Vec<String> = {
        let mut statement = conn
            .prepare("SELECT attachment_id FROM attachments WHERE vm_id=?1 AND kind='storage'")?;
        let rows = statement
            .query_map([definition.id.as_str()], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };
    for attachment_id in existing {
        if !desired
            .iter()
            .any(|(desired_id, _)| *desired_id == attachment_id)
        {
            conn.execute(
                "DELETE FROM attachments WHERE vm_id=?1 AND attachment_id=?2 AND kind='storage'",
                params![definition.id.as_str(), attachment_id],
            )?;
        }
    }
    // Upsert every attachment the accepted topology carries. The primary key
    // is `(vm_id, attachment_id)`; the `UNIQUE(vm_id, kind, provider_ref)`
    // constraint still refuses a second attachment to the same volume.
    for (attachment_id, provider_ref) in desired {
        conn.execute(
            "INSERT INTO attachments (attachment_id,vm_id,kind,provider_ref,requested_state,observed_state,resource_version) VALUES (?1,?2,'storage',?3,'attached','unknown',?4) \
             ON CONFLICT(vm_id,attachment_id) DO UPDATE SET provider_ref=excluded.provider_ref,requested_state='attached',resource_version=excluded.resource_version",
            params![attachment_id, definition.id.as_str(), provider_ref, version_i64(accepted)?],
        )?;
    }
    // The VM row's version is authoritative for the storage attachment set.
    // Network rows carry their own operations and are left untouched.
    conn.execute(
        "UPDATE attachments SET resource_version=?1 WHERE vm_id=?2 AND kind='storage'",
        params![version_i64(accepted)?, definition.id.as_str()],
    )?;
    Ok(())
}

/// Reconcile the VM's `network` attachment rows to the accepted topology.
///
/// B1 attach/detach/replace are the only operations that legitimately change
/// the network attachment set. They run this inside the acceptance
/// transaction so the durable attachment projection commits atomically with
/// the VM row, while storage rows are left untouched.
fn sync_network_attachments(
    conn: &Connection,
    definition: &VmDefinition,
    accepted: ResourceVersion,
) -> Result<()> {
    let desired: Vec<(&str, &str)> = definition
        .networks
        .iter()
        .map(|item| (item.attachment_id.as_str(), item.network_ref.as_str()))
        .collect();
    let existing: Vec<String> = {
        let mut statement = conn
            .prepare("SELECT attachment_id FROM attachments WHERE vm_id=?1 AND kind='network'")?;
        let rows = statement
            .query_map([definition.id.as_str()], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };
    for attachment_id in existing {
        if !desired
            .iter()
            .any(|(desired_id, _)| *desired_id == attachment_id)
        {
            conn.execute(
                "DELETE FROM attachments WHERE vm_id=?1 AND attachment_id=?2 AND kind='network'",
                params![definition.id.as_str(), attachment_id],
            )?;
        }
    }
    for (attachment_id, provider_ref) in desired {
        conn.execute(
            "INSERT INTO attachments (attachment_id,vm_id,kind,provider_ref,requested_state,observed_state,resource_version) VALUES (?1,?2,'network',?3,'attached','unknown',?4) \
             ON CONFLICT(vm_id,attachment_id) DO UPDATE SET provider_ref=excluded.provider_ref,requested_state='attached',resource_version=excluded.resource_version",
            params![attachment_id, definition.id.as_str(), provider_ref, version_i64(accepted)?],
        )?;
    }
    conn.execute(
        "UPDATE attachments SET resource_version=?1 WHERE vm_id=?2 AND kind='network'",
        params![version_i64(accepted)?, definition.id.as_str()],
    )?;
    Ok(())
}

fn insert_attachments(conn: &Connection, definition: &VmDefinition) -> Result<()> {
    for attachment in &definition.storage {
        conn.execute("INSERT INTO attachments (attachment_id,vm_id,kind,provider_ref,requested_state,observed_state,resource_version) VALUES (?1,?2,'storage',?3,'attached','unknown',?4)", params![attachment.attachment_id, definition.id.as_str(), attachment.storage_ref, version_i64(definition.resource_version)?])?;
    }
    for attachment in &definition.networks {
        conn.execute("INSERT INTO attachments (attachment_id,vm_id,kind,provider_ref,requested_state,observed_state,resource_version) VALUES (?1,?2,'network',?3,'attached','unknown',?4)", params![attachment.attachment_id, definition.id.as_str(), attachment.network_ref, version_i64(definition.resource_version)?])?;
    }
    Ok(())
}

fn require_same_attachments(conn: &Connection, definition: &VmDefinition) -> Result<()> {
    let mut expected = definition
        .storage
        .iter()
        .map(|item| {
            (
                item.attachment_id.clone(),
                "storage".to_owned(),
                item.storage_ref.clone(),
            )
        })
        .chain(definition.networks.iter().map(|item| {
            (
                item.attachment_id.clone(),
                "network".to_owned(),
                item.network_ref.clone(),
            )
        }))
        .collect::<Vec<_>>();
    expected.sort();
    let mut statement = conn.prepare("SELECT attachment_id,kind,provider_ref FROM attachments WHERE vm_id=?1 ORDER BY attachment_id")?;
    let mut actual = statement
        .query_map([definition.id.as_str()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<std::result::Result<Vec<(String, String, String)>, _>>()?;
    actual.sort();
    if actual != expected {
        return Err(StoreError::InvalidDomain(
            "VM attachment changes require the dedicated attachment operation".to_owned(),
        ));
    }
    Ok(())
}

type RawDestinationStagingRow = (
    String,
    String,
    String,
    String,
    String,
    i64,
    String,
    Option<i64>,
    Option<i64>,
    String,
    Option<String>,
    Option<String>,
);

fn read_destination_staging_row(
    conn: &Connection,
    migration_id: &MigrationId,
    vm_id: &VmId,
) -> Result<Option<MigrationDestinationStaging>> {
    let raw: Option<RawDestinationStagingRow> = conn
        .query_row(
            "SELECT migration_id,vm_id,operation_id,definition_fingerprint,definition_json,staged_vm_version,state,cleaned_vm_version,activated_vm_version,staged_at,cleaned_at,activated_at FROM migration_destination_staging WHERE migration_id=?1 AND vm_id=?2",
            params![migration_id.as_str(), vm_id.as_str()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                    row.get(9)?,
                    row.get(10)?,
                    row.get(11)?,
                ))
            },
        )
        .optional()?;
    raw.map(
        |(
            migration_id_raw,
            vm_id_raw,
            operation_id_raw,
            definition_fingerprint,
            definition_json,
            staged_vm_version,
            state,
            cleaned_vm_version,
            activated_vm_version,
            staged_at,
            cleaned_at,
            activated_at,
        )| {
            Ok(MigrationDestinationStaging {
                migration_id: MigrationId::new(migration_id_raw)
                    .map_err(|error| StoreError::Integrity(error.to_string()))?,
                vm_id: VmId::new(vm_id_raw)
                    .map_err(|error| StoreError::Integrity(error.to_string()))?,
                operation_id: OperationId::new(operation_id_raw)
                    .map_err(|error| StoreError::Integrity(error.to_string()))?,
                definition_fingerprint,
                definition_json,
                staged_vm_version: resource_version(staged_vm_version)?,
                state,
                cleaned_vm_version: cleaned_vm_version.map(resource_version).transpose()?,
                activated_vm_version: activated_vm_version.map(resource_version).transpose()?,
                staged_at,
                cleaned_at,
                activated_at,
            })
        },
    )
    .transpose()
}

fn staging_conflict(migration_id: &MigrationId, detail: impl Into<String>) -> StoreError {
    StoreError::Conflict {
        kind: "migration",
        id: format!("{migration_id} ({})", detail.into()),
    }
}

/// Prove that a tombstoned `vms` row at `cleaned_version` is exactly the
/// tombstone produced by a cleaned destination staging record and its bound
/// migration request. Read-only and fail-closed: any missing or inconsistent
/// provenance returns `false` so observation reports a normal `FOUND`
/// tombstone and acceptance refuses to revive an unrelated row.
fn staging_tombstone_is_exact_cleaned_row(
    conn: &Connection,
    vm_id: &VmId,
    cleaned_version: ResourceVersion,
) -> Result<bool> {
    let mut statement = conn.prepare(
        "SELECT migration_id FROM migration_destination_staging WHERE vm_id=?1 AND state='cleaned' AND cleaned_vm_version=?2 ORDER BY cleaned_at DESC",
    )?;
    let migration_ids = statement
        .query_map(
            params![vm_id.as_str(), version_i64(cleaned_version)?],
            |row| row.get::<_, String>(0),
        )?
        .collect::<std::result::Result<Vec<String>, _>>()?;
    for migration_id_raw in migration_ids {
        let migration_id = match MigrationId::new(migration_id_raw) {
            Ok(migration_id) => migration_id,
            Err(_) => continue,
        };
        let Some(staging) = read_destination_staging_row(conn, &migration_id, vm_id)? else {
            continue;
        };
        if staging.state != "cleaned"
            || staging.cleaned_vm_version != Some(cleaned_version)
            || staging.activated_vm_version.is_some()
        {
            continue;
        }
        let record_matches: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM migration_records WHERE migration_id=?1 AND role='destination' AND operation_id=?2 AND vm_id=?3)",
            params![
                migration_id.as_str(),
                staging.operation_id.as_str(),
                vm_id.as_str()
            ],
            |row| row.get(0),
        )?;
        if !record_matches {
            continue;
        }
        let Ok(Some(expected_request)) =
            destination_staging_request_definition(conn, &staging.operation_id)
        else {
            continue;
        };
        let Ok(staged) = verify_destination_staging_definition(
            conn,
            &migration_id,
            &staging,
            Some(&expected_request),
        ) else {
            continue;
        };
        if verify_cleaned_destination_staging_tombstone(conn, &migration_id, &staging, &staged)
            .is_ok()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Parse the canonical migrate_vm request definition, if one was accepted.
/// Absent/null preserves the pre-P7-5 destination-VM behavior.
fn destination_staging_request_definition(
    conn: &Connection,
    operation_id: &OperationId,
) -> Result<Option<VmDefinition>> {
    let request_json: Option<String> = conn
        .query_row(
            "SELECT request_json FROM operations WHERE operation_id=?1",
            [operation_id.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    let Some(request_json) = request_json else {
        return Err(StoreError::NotFound {
            kind: "operation",
            id: operation_id.to_string(),
        });
    };
    let request: serde_json::Value = serde_json::from_str(&request_json).map_err(|error| {
        StoreError::Integrity(format!(
            "operation {operation_id} request_json is invalid: {error}"
        ))
    })?;
    let Some(command) = request.get("command") else {
        return Ok(None);
    };
    let Some(command) = command.as_object() else {
        return Ok(None);
    };
    if command.get("command").and_then(serde_json::Value::as_str) != Some("migrate_vm") {
        return Ok(None);
    }
    match command.get("destination_vm_definition") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(value) => {
            let definition: VmDefinition =
                serde_json::from_value(value.clone()).map_err(|error| {
                    StoreError::Integrity(format!(
                        "operation {operation_id} destination_vm_definition is invalid: {error}"
                    ))
                })?;
            Ok(Some(definition))
        }
    }
}

fn expected_request_matches_staged_definition(
    expected_request: Option<&VmDefinition>,
    staged: &VmDefinition,
    vm_id: &VmId,
) -> bool {
    let Some(expected) = expected_request else {
        return true;
    };
    if expected.id != *vm_id {
        return false;
    }
    let mut normalized = expected.clone();
    normalized.resource_version = staged.resource_version;
    normalized.requested_power_state = RequestedPowerState::Stopped;
    normalized.observed_power_state = ObservedPowerState::Unknown;
    normalized == *staged
}

fn verify_destination_staging_definition(
    conn: &Connection,
    migration_id: &MigrationId,
    staging: &MigrationDestinationStaging,
    expected_request: Option<&VmDefinition>,
) -> Result<VmDefinition> {
    let staged: VmDefinition = serde_json::from_str(&staging.definition_json).map_err(|error| {
        StoreError::Integrity(format!(
            "destination staging definition for {migration_id} is invalid: {error}"
        ))
    })?;
    if staged.id != staging.vm_id
        || staged.resource_version != staging.staged_vm_version
        || staged.requested_power_state != RequestedPowerState::Stopped
        || staged.observed_power_state != ObservedPowerState::Unknown
    {
        return Err(staging_conflict(
            migration_id,
            "destination staging definition shape is not canonical",
        ));
    }
    let fingerprint = canonical_request_fingerprint(&serde_json::to_value(&staged)?)?;
    if fingerprint != staging.definition_fingerprint {
        return Err(staging_conflict(
            migration_id,
            "destination staging definition fingerprint mismatch",
        ));
    }
    if !expected_request_matches_staged_definition(expected_request, &staged, &staging.vm_id) {
        return Err(staging_conflict(
            migration_id,
            "destination staging definition differs from the accepted migration request",
        ));
    }
    if staging.state == "cleaned" {
        let attachment_count: i64 = conn.query_row(
            "SELECT count(*) FROM attachments WHERE vm_id=?1",
            [staging.vm_id.as_str()],
            |row| row.get(0),
        )?;
        if attachment_count != 0 {
            return Err(staging_conflict(
                migration_id,
                "cleaned destination staging tombstone retains attachment rows",
            ));
        }
    } else if !staging_attachments_match(conn, &staged)? {
        return Err(staging_conflict(
            migration_id,
            "destination staging attachments disagree with the staged definition",
        ));
    }
    Ok(staged)
}

fn staging_attachments_match(conn: &Connection, definition: &VmDefinition) -> Result<bool> {
    let mut expected = definition
        .storage
        .iter()
        .map(|item| {
            (
                item.attachment_id.clone(),
                "storage".to_owned(),
                item.storage_ref.clone(),
            )
        })
        .chain(definition.networks.iter().map(|item| {
            (
                item.attachment_id.clone(),
                "network".to_owned(),
                item.network_ref.clone(),
            )
        }))
        .collect::<Vec<_>>();
    expected.sort();
    let mut statement = conn.prepare(
        "SELECT attachment_id,kind,provider_ref FROM attachments WHERE vm_id=?1 ORDER BY attachment_id",
    )?;
    let mut actual = statement
        .query_map([definition.id.as_str()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<std::result::Result<Vec<(String, String, String)>, _>>()?;
    actual.sort();
    Ok(actual == expected)
}

fn verify_live_vm_matches_staged_definition(
    conn: &Connection,
    migration_id: &MigrationId,
    staging: &MigrationDestinationStaging,
    staged: &VmDefinition,
) -> Result<ResourceVersion> {
    let raw: Option<(String, i64, Option<String>, String, String)> = conn
        .query_row(
            "SELECT definition_json,resource_version,deleted_at,requested_power_state,observed_power_state FROM vms WHERE vm_id=?1",
            [staging.vm_id.as_str()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?;
    let Some((definition_json, version, deleted_at, requested_column, observed_column)) = raw
    else {
        return Err(staging_conflict(
            migration_id,
            "staging-owned destination VM row is missing",
        ));
    };
    if deleted_at.is_some() {
        return Err(staging_conflict(
            migration_id,
            "staging-owned destination VM is not live",
        ));
    }
    let version = resource_version(version)?;
    if version != staging.staged_vm_version {
        return Err(staging_conflict(
            migration_id,
            "staging-owned destination VM version changed from its staged version",
        ));
    }
    let mut live: VmDefinition = serde_json::from_str(&definition_json).map_err(|error| {
        StoreError::Integrity(format!(
            "destination VM {} definition is invalid: {error}",
            staging.vm_id
        ))
    })?;
    if live.id != staging.vm_id
        || live.resource_version != version
        || requested_text(live.requested_power_state) != requested_column
        || observed_text(live.observed_power_state) != observed_column
    {
        return Err(staging_conflict(
            migration_id,
            "staging-owned destination VM columns disagree with its definition",
        ));
    }
    // `persist_observed_vm_state` legitimately updates only observed power
    // state without advancing resource_version; every other field is frozen
    // to the exact staged definition.
    live.observed_power_state = ObservedPowerState::Unknown;
    let mut normalized_staged = staged.clone();
    normalized_staged.observed_power_state = ObservedPowerState::Unknown;
    if live != normalized_staged {
        return Err(staging_conflict(
            migration_id,
            "staging-owned destination VM differs from its exact staged definition",
        ));
    }
    Ok(version)
}

fn verify_cleaned_destination_staging_tombstone(
    conn: &Connection,
    migration_id: &MigrationId,
    staging: &MigrationDestinationStaging,
    staged: &VmDefinition,
) -> Result<()> {
    let cleaned_version = staging.cleaned_vm_version.ok_or_else(|| {
        staging_conflict(
            migration_id,
            "cleaned destination staging row lacks cleaned_vm_version",
        )
    })?;
    if staging.activated_vm_version.is_some() || staging.activated_at.is_some() {
        return Err(staging_conflict(
            migration_id,
            "cleaned destination staging row carries activation provenance",
        ));
    }
    let raw: Option<(String, i64, Option<String>)> = conn
        .query_row(
            "SELECT definition_json,resource_version,deleted_at FROM vms WHERE vm_id=?1",
            [staging.vm_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((definition_json, version, deleted_at)) = raw else {
        return Err(staging_conflict(
            migration_id,
            "staging-owned destination tombstone row is missing",
        ));
    };
    if deleted_at.is_none() || resource_version(version)? != cleaned_version {
        return Err(staging_conflict(
            migration_id,
            "staging-owned destination tombstone version or state mismatch",
        ));
    }
    let mut tombstone: VmDefinition = serde_json::from_str(&definition_json).map_err(|error| {
        StoreError::Integrity(format!(
            "destination tombstone VM {} definition is invalid: {error}",
            staging.vm_id
        ))
    })?;
    if tombstone.id != staging.vm_id || tombstone.resource_version != cleaned_version {
        return Err(staging_conflict(
            migration_id,
            "staging-owned destination tombstone definition identity/version mismatch",
        ));
    }
    tombstone.observed_power_state = ObservedPowerState::Unknown;
    tombstone.resource_version = staged.resource_version;
    let mut normalized_staged = staged.clone();
    normalized_staged.observed_power_state = ObservedPowerState::Unknown;
    if tombstone != normalized_staged {
        return Err(staging_conflict(
            migration_id,
            "staging-owned destination tombstone differs from its staged definition",
        ));
    }
    let attachment_count: i64 = conn.query_row(
        "SELECT count(*) FROM attachments WHERE vm_id=?1",
        [staging.vm_id.as_str()],
        |row| row.get(0),
    )?;
    if attachment_count != 0 {
        return Err(staging_conflict(
            migration_id,
            "staging-owned destination tombstone retains attachment rows",
        ));
    }
    Ok(())
}

fn prepare_destination_staging_activation(
    conn: &Connection,
    record: &MigrationRecord,
) -> Result<Option<(OperationId, ResourceVersion)>> {
    let expected_request = destination_staging_request_definition(conn, &record.operation_id)?;
    let Some(staging) = read_destination_staging_row(conn, &record.migration_id, &record.vm_id)?
    else {
        if expected_request.is_some() {
            return Err(staging_conflict(
                &record.migration_id,
                "staged destination definition provenance is missing at activation",
            ));
        }
        return Ok(None);
    };
    if staging.operation_id != record.operation_id {
        return Err(staging_conflict(
            &record.migration_id,
            "destination staging row does not bind to the migration operation",
        ));
    }
    let staged = verify_destination_staging_definition(
        conn,
        &record.migration_id,
        &staging,
        expected_request.as_ref(),
    )?;
    if staging.state != "staged"
        || staging.cleaned_vm_version.is_some()
        || staging.activated_vm_version.is_some()
    {
        return Err(staging_conflict(
            &record.migration_id,
            "destination staging provenance is not activatable",
        ));
    }
    verify_live_vm_matches_staged_definition(conn, &record.migration_id, &staging, &staged)?;
    Ok(Some((staging.operation_id, staging.staged_vm_version)))
}

fn promote_destination_staging(
    conn: &Connection,
    record: &MigrationRecord,
    activation: Option<&(OperationId, ResourceVersion)>,
) -> Result<()> {
    let Some((operation_id, staged_version)) = activation else {
        return Ok(());
    };
    let changed = conn.execute(
        "UPDATE migration_destination_staging SET state='activated',activated_vm_version=?1,activated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?2 AND operation_id=?3 AND vm_id=?4 AND staged_vm_version=?5 AND state='staged' AND cleaned_vm_version IS NULL AND activated_vm_version IS NULL",
        params![
            version_i64(*staged_version)?,
            record.migration_id.as_str(),
            operation_id.as_str(),
            record.vm_id.as_str(),
            version_i64(*staged_version)?,
        ],
    )?;
    if changed != 1 {
        return Err(staging_conflict(
            &record.migration_id,
            "destination staging activation raced",
        ));
    }
    Ok(())
}

fn validate_definition(definition: &VmDefinition) -> Result<()> {
    definition
        .validate()
        .map_err(|error| StoreError::InvalidDomain(error.to_string()))
}

fn validate_operation_for_acceptance(operation: &Operation) -> Result<()> {
    operation
        .validate()
        .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
    if operation.status != OperationStatus::Accepted
        || operation.attempt_count != 0
        || operation.max_attempts == 0
        || operation.request_fingerprint.trim().is_empty()
    {
        return Err(StoreError::InvalidDomain(
            "new operation must be accepted, unattempted, retry-bounded, and fingerprinted"
                .to_owned(),
        ));
    }
    Ok(())
}

fn read_operation(conn: &Connection, id: &str) -> Result<Operation> {
    Ok(read_operation_entry(conn, id)?.operation)
}

fn read_operation_entry(conn: &Connection, id: &str) -> Result<OperationJournalEntry> {
    type RawOperationRow = (
        String,
        String,
        Option<String>,
        Option<String>,
        String,
        String,
        String,
        i64,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<i64>,
        Option<i64>,
    );
    let raw: Option<RawOperationRow> = conn
        .query_row("SELECT operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,status,retry_count,max_retries,result_json,error_json,requested_by,external_operation_id,request_unix_ms,legacy_generation FROM operations WHERE operation_id=?1", [id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?,row.get(7)?,row.get(8)?,row.get(9)?,row.get(10)?,row.get(11)?,row.get(12)?,row.get(13)?,row.get(14)?)))
        .optional()?;
    let (
        id,
        kind,
        vm_id,
        volume_id,
        fingerprint,
        request,
        status,
        attempts,
        max_attempts,
        result,
        error,
        requested_by,
        external_operation_id,
        request_unix_ms,
        legacy_generation,
    ) = raw.ok_or_else(|| StoreError::NotFound {
        kind: "operation",
        id: id.to_owned(),
    })?;
    let subject = match (vm_id, volume_id) {
        (Some(vm_id), None) => OperationSubject::Vm(vm_id_type(vm_id)?),
        (None, Some(volume_id)) => OperationSubject::Volume(
            VolumeId::new(volume_id)
                .map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
        ),
        (Some(_), Some(_)) => {
            return Err(StoreError::Integrity(format!(
                "operation {id} carries both a VM and a volume subject"
            )))
        }
        (None, None) => {
            return Err(StoreError::Integrity(format!(
                "operation {id} carries neither a VM nor a volume subject"
            )))
        }
    };
    let operation = Operation {
        id: operation_id(id.clone())?,
        kind: parse_operation_kind(&kind)?,
        subject,
        status: parse_operation_status(&status)?,
        request_fingerprint: fingerprint,
        attempt_count: u32_value(attempts, "attempt_count")?,
        max_attempts: u32_value(max_attempts, "max_attempts")?,
    };
    operation
        .validate()
        .map_err(|error| StoreError::Integrity(format!("operation {id} is invalid: {error}")))?;
    let request_metadata = match (requested_by, external_operation_id, request_unix_ms) {
        (Some(requested_by), Some(external_operation_id), Some(request_unix_ms)) => {
            let legacy_generation = legacy_generation
                .map(|value| {
                    u64::try_from(value).map_err(|_| {
                        StoreError::Integrity(format!(
                            "operation {id} has a negative stored legacy generation"
                        ))
                    })
                })
                .transpose()?;
            let metadata = OperationRequestMetadata {
                requested_by,
                external_operation_id,
                request_unix_ms,
                legacy_generation,
            };
            metadata
                .validate()
                .map_err(|error| StoreError::Integrity(format!("operation {id}: {error}")))?;
            Some(metadata)
        }
        (None, None, None) => None,
        _ => {
            return Err(StoreError::Integrity(format!(
                "operation {id} has partial request metadata"
            )))
        }
    };
    let update_vm_effect = read_update_vm_effect(conn, &operation)?;
    let entry = OperationJournalEntry {
        operation,
        request: serde_json::from_str(&request)?,
        result: result
            .map(|value| serde_json::from_str(&value))
            .transpose()?,
        error: error
            .map(|value| serde_json::from_str(&value))
            .transpose()?,
        request_metadata,
        // Operator-discovery surface: carry the latest recovery
        // assessment (restart-interruption marker, abandonment, or
        // resolution history) on every journal entry read.
        recovery_assessment: read_latest_recovery_assessment(conn, id.as_str())?.map(|s| s.record),
        update_vm_effect,
    };
    let outcome_valid = match entry.operation.status {
        OperationStatus::Accepted | OperationStatus::Running => {
            entry.result.is_none() && entry.error.is_none()
        }
        OperationStatus::Succeeded => entry.error.is_none(),
        OperationStatus::Failed | OperationStatus::Unsupported => entry.error.is_some(),
    };
    if !outcome_valid {
        return Err(StoreError::Integrity(format!(
            "operation {id} has an inconsistent status/result/error outcome"
        )));
    }
    Ok(entry)
}

fn vm_version(conn: &Connection, id: &VmId) -> Result<ResourceVersion> {
    let value: Option<i64> = conn
        .query_row(
            "SELECT resource_version FROM vms WHERE vm_id=?1 AND deleted_at IS NULL",
            [id.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    resource_version(value.ok_or_else(|| StoreError::NotFound {
        kind: "vm",
        id: id.to_string(),
    })?)
}

fn vm_version_error(conn: &Connection, id: &VmId, expected: ResourceVersion) -> Result<StoreError> {
    match vm_version(conn, id) {
        Ok(actual) => Ok(StoreError::StaleVersion {
            kind: "vm",
            id: id.to_string(),
            expected: expected.get(),
            actual: actual.get(),
        }),
        Err(StoreError::NotFound { .. }) => Ok(StoreError::NotFound {
            kind: "vm",
            id: id.to_string(),
        }),
        Err(error) => Err(error),
    }
}

/// Latest create-operation columns for one VM: `(operation_id, status)`.
/// `incomplete_only` restricts the search to `accepted`/`running` creates —
/// an incomplete create (including an InspectRequired one) must refuse a
/// requeue. "Latest" is insertion order (`rowid`): operations are only ever
/// inserted inside acceptance transactions, so rowid order is acceptance
/// order.
fn latest_create_columns(
    conn: &Connection,
    vm_id: &VmId,
    incomplete_only: bool,
) -> Result<Option<(String, String)>> {
    let filter = if incomplete_only {
        " AND status IN ('accepted','running')"
    } else {
        ""
    };
    let sql = format!(
        "SELECT operation_id,status FROM operations WHERE vm_id=?1 AND kind='create_vm'{filter} ORDER BY rowid DESC LIMIT 1"
    );
    Ok(conn
        .query_row(&sql, [vm_id.as_str()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .optional()?)
}

/// Read-side form of [`latest_create_columns`] for the agent-facing
/// surfaces (create-vs-redrive dispatch routing and P1 telemetry): adds the
/// public-safe `code` from the latest create's `error_json` when the latest
/// create is terminally failed.
fn read_latest_create_state(conn: &Connection, vm_id: &VmId) -> Result<Option<LatestCreateState>> {
    let raw: Option<(String, String, Option<String>)> = conn
        .query_row(
            "SELECT operation_id,status,error_json FROM operations WHERE vm_id=?1 AND kind='create_vm' ORDER BY rowid DESC LIMIT 1",
            [vm_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((id, status, error_json)) = raw else {
        return Ok(None);
    };
    let error_code = error_json
        .as_deref()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .and_then(|error| {
            error
                .get("code")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        });
    Ok(Some(LatestCreateState {
        operation_id: operation_id(id)?,
        status: parse_operation_status(&status)?,
        error_code,
    }))
}

/// The `MutationCommand::CreateVm` serialized shape from the canonical
/// journal envelope (`cellhv-core-operations`). `MutationCommand` is
/// internally tagged (`tag = "command"`, `rename_all = "snake_case"`), so
/// the variant serializes as `{"command":"create_vm","definition":{...}}`
/// and the envelope nests it under `"command"`. Duplicated locally because
/// the store must not depend on the operations crate (architecture guard);
/// the shape is cross-pinned by the `cellhv-core-operations` requeue tests,
/// which round-trip a requeued operation's request through
/// `CanonicalRequest::try_from_value`.
fn create_vm_command_shape(definition: &VmDefinition) -> serde_json::Value {
    serde_json::json!({"command": "create_vm", "definition": definition})
}

type RawMigrationRow = (
    String,
    String,
    String,
    String,
    String,
    String,
    i64,
    i64,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<String>,
    Option<String>,
    i64,
);

/// True once a migration role has crossed the durable boundary after which
/// cancellation/refusal is no longer provably pre-send. For the source that is
/// the send-invoked marker; for the destination it is the durable receiver
/// readiness marker (the completion ACK after which the control plane may
/// dispatch the source), plus every later receive/cutover/activation marker.
/// Detect a raw canonical migration request that smuggle-marks
/// `pause_first=true` with the shared-storage live mode. The typed Core
/// command intentionally has no such field; this store guard preserves the
/// contract refusal code for any synthetic/raw request that reaches
/// acceptance without the operations facade.
fn migration_request_sets_pause_first(request: &serde_json::Value, mode: MigrationMode) -> bool {
    let Some(command) = request.get("command").and_then(|value| value.as_object()) else {
        return false;
    };
    command.get("command").and_then(|value| value.as_str()) == Some("migrate_vm")
        && command.get("mode").and_then(|value| value.as_str()) == Some(mode.as_str())
        && command.get("pause_first").and_then(|value| value.as_bool()) == Some(true)
}

fn migration_pre_send_boundary_reached(record: &MigrationRecord) -> bool {
    // NeedsAttention is deliberately classified by its durable role-specific
    // markers instead of by phase alone: a cleanup failure before send (no
    // send/receiver-ready/receive markers) remains safely resolvable, while a
    // post-send or post-receiver-ready NeedsAttention keeps its quarantine.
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

const MIGRATION_RECORD_SELECT: &str = "SELECT r.migration_id,r.role,r.operation_id,r.vm_id,r.peer_node_id,r.mode,r.placement_generation,r.handoff_epoch,r.receiver_url,r.local_phase,r.intent_recorded_at,r.intent_cleared_at,r.intent_clear_reason,r.send_invoked_at,r.receiver_ready_at,r.receive_started_at,r.receive_completed_at,r.cutover_observed_at,r.activation_observed_at,r.activated_at,r.refusal_code,r.refusal_reason,r.resolution_note,r.resolution_completed,r.resolution_recorded_at,r.terminal_at,r.active FROM migration_records r";

fn raw_migration_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawMigrationRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
        row.get(10)?,
        row.get(11)?,
        row.get(12)?,
        row.get(13)?,
        row.get(14)?,
        row.get(15)?,
        row.get(16)?,
        row.get(17)?,
        row.get(18)?,
        row.get(19)?,
        row.get(20)?,
        row.get(21)?,
        row.get(22)?,
        row.get(23)?,
        row.get(24)?,
        row.get(25)?,
        row.get(26)?,
    ))
}

fn parse_migration_record(raw: RawMigrationRow) -> Result<MigrationRecord> {
    let (
        migration_id,
        role,
        operation_id,
        vm_id,
        peer_node_id,
        mode,
        placement_generation,
        handoff_epoch,
        receiver_url,
        local_phase,
        intent_recorded_at,
        intent_cleared_at,
        intent_clear_reason,
        send_invoked_at,
        receiver_ready_at,
        receive_started_at,
        receive_completed_at,
        cutover_observed_at,
        activation_observed_at,
        activated_at,
        refusal_code,
        refusal_reason,
        resolution_note,
        resolution_completed,
        resolution_recorded_at,
        terminal_at,
        active,
    ) = raw;
    Ok(MigrationRecord {
        migration_id: MigrationId::new(migration_id)
            .map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
        role: MigrationRole::parse(&role)
            .map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
        operation_id: OperationId::new(operation_id)
            .map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
        vm_id: VmId::new(vm_id).map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
        peer_node_id: HostId::new(peer_node_id)
            .map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
        mode: MigrationMode::parse(&mode)
            .map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
        placement_generation: resource_version(placement_generation)?,
        handoff_epoch: resource_version(handoff_epoch)?,
        receiver_url,
        local_phase: MigrationPhase::parse(&local_phase)
            .map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
        intent_recorded_at,
        intent_cleared_at,
        intent_clear_reason,
        send_invoked_at,
        receiver_ready_at,
        receive_started_at,
        receive_completed_at,
        cutover_observed_at,
        activation_observed_at,
        activated_at,
        refusal_code,
        refusal_reason,
        resolution_note,
        resolution_completed: resolution_completed.map(|value| value == 1),
        resolution_recorded_at,
        terminal_at,
        active: active == 1,
    })
}

fn read_migration_record_by_key(
    conn: &Connection,
    migration_id: &MigrationId,
    role: MigrationRole,
) -> Result<Option<MigrationRecord>> {
    let raw: Option<RawMigrationRow> = conn
        .query_row(
            &format!("{MIGRATION_RECORD_SELECT} WHERE r.migration_id=?1 AND r.role=?2"),
            params![migration_id.as_str(), role.as_str()],
            raw_migration_row,
        )
        .optional()?;
    raw.map(parse_migration_record).transpose()
}

fn require_migration_record(
    conn: &Connection,
    migration_id: &MigrationId,
    role: MigrationRole,
) -> Result<MigrationRecord> {
    read_migration_record_by_key(conn, migration_id, role)?.ok_or_else(|| StoreError::NotFound {
        kind: "migration",
        id: format!("{}:{}", migration_id.as_str(), role.as_str()),
    })
}

fn require_migration_operation_binding(
    conn: &Connection,
    record: &MigrationRecord,
    operation_id: &OperationId,
    attempt_token: Option<&str>,
) -> Result<()> {
    if record.operation_id != *operation_id {
        return Err(StoreError::Conflict {
            kind: "migration",
            id: format!(
                "{} (operation {} does not bind to record {})",
                record.migration_id, operation_id, record.operation_id
            ),
        });
    }
    let raw: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT status,active_attempt_token FROM operations WHERE operation_id=?1",
            [operation_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (status, active_token) = raw.ok_or_else(|| StoreError::NotFound {
        kind: "operation",
        id: operation_id.to_string(),
    })?;
    if status != "running" {
        return Err(StoreError::Conflict {
            kind: "operation",
            id: format!("{operation_id} is not running"),
        });
    }
    if let Some(token) = attempt_token {
        validate_attempt_token(token)?;
        if active_token.as_deref() != Some(token) {
            return Err(StoreError::Conflict {
                kind: "operation",
                id: format!("{operation_id} attempt token mismatch"),
            });
        }
    }
    Ok(())
}

type RawCancellationRow = (
    String,
    String,
    String,
    String,
    String,
    i64,
    i64,
    String,
    Option<String>,
    Option<String>,
);

const MIGRATION_CANCELLATION_SELECT: &str = "SELECT operation_id,migration_id,target_role,target_operation_id,vm_id,placement_generation,handoff_epoch,requested_at,consumed_at,outcome FROM migration_cancellations";

fn raw_cancellation_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawCancellationRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
    ))
}

fn parse_migration_cancellation(raw: RawCancellationRow) -> Result<MigrationCancellation> {
    let (
        operation_id,
        migration_id,
        target_role,
        target_operation_id,
        vm_id,
        placement_generation,
        handoff_epoch,
        requested_at,
        consumed_at,
        outcome,
    ) = raw;
    Ok(MigrationCancellation {
        operation_id: OperationId::new(operation_id)
            .map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
        migration_id: MigrationId::new(migration_id)
            .map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
        target_role: MigrationRole::parse(&target_role)
            .map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
        target_operation_id: OperationId::new(target_operation_id)
            .map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
        vm_id: VmId::new(vm_id).map_err(|error| StoreError::InvalidDomain(error.to_string()))?,
        placement_generation: resource_version(placement_generation)?,
        handoff_epoch: resource_version(handoff_epoch)?,
        requested_at,
        consumed_at,
        outcome: outcome
            .as_deref()
            .map(MigrationCancellationOutcome::parse)
            .transpose()?,
    })
}

fn read_migration_cancellation(
    conn: &Connection,
    operation_id: &OperationId,
) -> Result<Option<MigrationCancellation>> {
    let raw: Option<RawCancellationRow> = conn
        .query_row(
            &format!("{MIGRATION_CANCELLATION_SELECT} WHERE operation_id=?1"),
            [operation_id.as_str()],
            raw_cancellation_row,
        )
        .optional()?;
    raw.map(parse_migration_cancellation).transpose()
}

fn validate_positive_fence(value: ResourceVersion, field: &str) -> Result<()> {
    if value.get() == 0 || i64::try_from(value.get()).is_err() {
        return Err(StoreError::InvalidDomain(format!(
            "{field} must be a positive SQLite-range generation"
        )));
    }
    Ok(())
}

fn enforce_legacy_generation_fence(
    tx: &Connection,
    operation: &Operation,
    metadata: &OperationRequestMetadata,
) -> Result<()> {
    if let Some(offered) = metadata.legacy_generation {
        if operation.vm_id().is_some() {
            let journaled: Option<i64> = tx.query_row(
                "SELECT max(legacy_generation) FROM operations WHERE vm_id=?1",
                [operation.vm_id().map(VmId::as_str)],
                |row| row.get(0),
            )?;
            if let Some(journaled) = journaled {
                let journaled = u64::try_from(journaled).map_err(|_| {
                    StoreError::Integrity(format!(
                        "negative journaled generation {journaled} for vm"
                    ))
                })?;
                if offered < journaled {
                    return Err(StoreError::StaleGeneration {
                        kind: "vm",
                        id: operation
                            .vm_id()
                            .map(VmId::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        offered,
                        journaled,
                    });
                }
            }
        }
    }
    Ok(())
}

fn map_constraint(error: rusqlite::Error, kind: &'static str, id: &str) -> StoreError {
    match &error {
        rusqlite::Error::SqliteFailure(code, message)
            if code.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            let detail = message.as_deref().unwrap_or("constraint violation");
            if detail.contains("UNIQUE constraint failed")
                || detail.contains("PRIMARY KEY constraint failed")
            {
                StoreError::Conflict {
                    kind,
                    id: id.to_owned(),
                }
            } else {
                StoreError::InvalidDomain(format!(
                    "{kind} {id} violates store constraint: {detail}"
                ))
            }
        }
        _ => StoreError::Sqlite(error),
    }
}

fn host_id(value: String) -> Result<HostId> {
    HostId::new(value).map_err(|error| StoreError::InvalidDomain(error.to_string()))
}
fn vm_id_type(value: String) -> Result<VmId> {
    VmId::new(value).map_err(|error| StoreError::InvalidDomain(error.to_string()))
}
fn operation_id(value: String) -> Result<OperationId> {
    OperationId::new(value).map_err(|error| StoreError::InvalidDomain(error.to_string()))
}
fn resource_version(value: i64) -> Result<ResourceVersion> {
    let value = u64::try_from(value)
        .map_err(|_| StoreError::Schema("negative resource version".to_owned()))?;
    ResourceVersion::new(value).map_err(|error| StoreError::InvalidDomain(error.to_string()))
}
fn version_i64(value: ResourceVersion) -> Result<i64> {
    i64::try_from(value.get())
        .map_err(|_| StoreError::InvalidDomain("resource version exceeds SQLite range".to_owned()))
}
fn legacy_generation_i64(value: Option<u64>) -> Result<Option<i64>> {
    value
        .map(|generation| {
            i64::try_from(generation).map_err(|_| {
                StoreError::InvalidDomain("legacy generation exceeds SQLite range".to_owned())
            })
        })
        .transpose()
}
fn u32_value(value: i64, field: &str) -> Result<u32> {
    u32::try_from(value).map_err(|_| StoreError::Schema(format!("invalid {field}")))
}

fn parse_requested_power_state(value: &str) -> Result<RequestedPowerState> {
    match value {
        "running" => Ok(RequestedPowerState::Running),
        "stopped" => Ok(RequestedPowerState::Stopped),
        "paused" => Ok(RequestedPowerState::Paused),
        other => Err(StoreError::Integrity(format!(
            "unknown requested power state {other}"
        ))),
    }
}

fn parse_observed_power_state(value: &str) -> Result<ObservedPowerState> {
    match value {
        "unknown" => Ok(ObservedPowerState::Unknown),
        "created" => Ok(ObservedPowerState::Created),
        "running" => Ok(ObservedPowerState::Running),
        "stopped" => Ok(ObservedPowerState::Stopped),
        "paused" => Ok(ObservedPowerState::Paused),
        "failed" => Ok(ObservedPowerState::Failed),
        other => Err(StoreError::Integrity(format!(
            "unknown observed power state {other}"
        ))),
    }
}

fn requested_text(value: RequestedPowerState) -> &'static str {
    match value {
        RequestedPowerState::Running => "running",
        RequestedPowerState::Stopped => "stopped",
        RequestedPowerState::Paused => "paused",
    }
}
fn observed_text(value: ObservedPowerState) -> &'static str {
    match value {
        ObservedPowerState::Unknown => "unknown",
        ObservedPowerState::Created => "created",
        ObservedPowerState::Running => "running",
        ObservedPowerState::Stopped => "stopped",
        ObservedPowerState::Paused => "paused",
        ObservedPowerState::Failed => "failed",
    }
}
fn operation_kind_text(value: OperationKind) -> &'static str {
    match value {
        OperationKind::CreateVm => "create_vm",
        OperationKind::UpdateVm => "update_vm",
        OperationKind::DeleteVm => "delete_vm",
        OperationKind::StartVm => "start_vm",
        OperationKind::StopVm => "stop_vm",
        OperationKind::RebootVm => "reboot_vm",
        OperationKind::PauseVm => "pause_vm",
        OperationKind::ResumeVm => "resume_vm",
        OperationKind::AttachVolume => "attach_volume",
        OperationKind::DetachVolume => "detach_volume",
        OperationKind::AttachNetwork => "attach_network",
        OperationKind::DetachNetwork => "detach_network",
        OperationKind::ReplaceNetworkAttachment => "replace_network_attachment",
        OperationKind::SnapshotVolume => "snapshot_volume",
        OperationKind::CloneVolume => "clone_volume",
        OperationKind::DeleteVolume => "delete_volume",
        OperationKind::DeleteVolumeSnapshot => "delete_volume_snapshot",
        OperationKind::CreateVolume => "create_volume",
        OperationKind::ResizeVolume => "resize_volume",
        OperationKind::RestoreVolume => "restore_volume",
        OperationKind::SnapshotVm => "snapshot_vm",
        OperationKind::RestoreSnapshot => "restore_snapshot",
        OperationKind::MigrateVm => "migrate_vm",
        OperationKind::CancelMigration => "cancel_migration",
    }
}
fn parse_operation_kind(value: &str) -> Result<OperationKind> {
    match value {
        "create_vm" => Ok(OperationKind::CreateVm),
        "update_vm" => Ok(OperationKind::UpdateVm),
        "delete_vm" => Ok(OperationKind::DeleteVm),
        "start_vm" => Ok(OperationKind::StartVm),
        "stop_vm" => Ok(OperationKind::StopVm),
        "reboot_vm" => Ok(OperationKind::RebootVm),
        "pause_vm" => Ok(OperationKind::PauseVm),
        "resume_vm" => Ok(OperationKind::ResumeVm),
        "attach_volume" => Ok(OperationKind::AttachVolume),
        "detach_volume" => Ok(OperationKind::DetachVolume),
        "attach_network" => Ok(OperationKind::AttachNetwork),
        "detach_network" => Ok(OperationKind::DetachNetwork),
        "replace_network_attachment" => Ok(OperationKind::ReplaceNetworkAttachment),
        "snapshot_volume" => Ok(OperationKind::SnapshotVolume),
        "clone_volume" => Ok(OperationKind::CloneVolume),
        "delete_volume" => Ok(OperationKind::DeleteVolume),
        "delete_volume_snapshot" => Ok(OperationKind::DeleteVolumeSnapshot),
        "create_volume" => Ok(OperationKind::CreateVolume),
        "resize_volume" => Ok(OperationKind::ResizeVolume),
        "restore_volume" => Ok(OperationKind::RestoreVolume),
        "snapshot_vm" => Ok(OperationKind::SnapshotVm),
        "restore_snapshot" => Ok(OperationKind::RestoreSnapshot),
        "migrate_vm" => Ok(OperationKind::MigrateVm),
        "cancel_migration" => Ok(OperationKind::CancelMigration),
        _ => Err(StoreError::Schema(format!(
            "unknown operation kind {value}"
        ))),
    }
}
fn operation_status_text(value: OperationStatus) -> &'static str {
    match value {
        OperationStatus::Accepted => "accepted",
        OperationStatus::Running => "running",
        OperationStatus::Succeeded => "succeeded",
        OperationStatus::Failed => "failed",
        OperationStatus::Unsupported => "unsupported",
    }
}

fn validate_attempt_token(token: &str) -> Result<()> {
    if token.is_empty()
        || token.len() > 128
        || !token
            .as_bytes()
            .iter()
            .all(|byte| (b'!'..=b'~').contains(byte))
    {
        return Err(StoreError::InvalidDomain(
            "attempt token must be 1..=128 visible ASCII bytes".to_owned(),
        ));
    }
    Ok(())
}
fn parse_operation_status(value: &str) -> Result<OperationStatus> {
    match value {
        "accepted" => Ok(OperationStatus::Accepted),
        "running" => Ok(OperationStatus::Running),
        "succeeded" => Ok(OperationStatus::Succeeded),
        "failed" => Ok(OperationStatus::Failed),
        "unsupported" => Ok(OperationStatus::Unsupported),
        _ => Err(StoreError::Schema(format!(
            "unknown operation status {value}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cellhv_core_types::{BootSpec, ComputeSpec, NetworkAttachmentRef, StorageAttachmentRef};

    fn version(value: u64) -> ResourceVersion {
        ResourceVersion::new(value).unwrap()
    }
    fn vm(id: &str, resource_version: u64) -> VmDefinition {
        VmDefinition {
            id: VmId::new(id).unwrap(),

            display_name: None,
            description: None,
            labels: std::collections::BTreeMap::new(),
            name: "test".to_owned(),
            boot: BootSpec::new("kernel-ref").unwrap(),
            compute: ComputeSpec::new(2, 1_073_741_824).unwrap(),
            storage: vec![StorageAttachmentRef {
                attachment_id: "disk-0".to_owned(),
                storage_ref: "volume-1".to_owned(),
                read_only: false,
                size_bytes: None,
                seed_from: None,
                backend_class: None,
                nfs_mount_path: None,
                nfs_fsid: None,
                image_type: None,
                migratable: None,
                direct: None,
                locator: None,
            }],
            networks: vec![NetworkAttachmentRef {
                attachment_id: "nic-0".to_owned(),
                network_ref: "network-1".to_owned(),
                mac_address: None,
                addressing: None,
                firewall_policy_json: None,
                l2: None,
            }],
            requested_power_state: RequestedPowerState::Stopped,
            observed_power_state: ObservedPowerState::Unknown,
            resource_version: version(resource_version),
            cloud_init_userdata: None,
            hypervisor_tuning: None,
            vsock: None,
            platform: None,
        }
    }
    fn operation(id: &str, fingerprint: &str) -> Operation {
        Operation {
            id: OperationId::new(id).unwrap(),
            kind: OperationKind::StartVm,
            subject: OperationSubject::Vm(VmId::new("vm-1").unwrap()),
            status: OperationStatus::Accepted,
            request_fingerprint: fingerprint.to_owned(),
            attempt_count: 0,
            max_attempts: 3,
        }
    }
    fn test_metadata() -> OperationRequestMetadata {
        OperationRequestMetadata {
            requested_by: "test-requester".to_owned(),
            external_operation_id: "external-test".to_owned(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        }
    }
    fn new_store() -> (tempfile::TempDir, PathBuf, CoreStore) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("core.db");
        let store = CoreStore::create_new(&path).unwrap();
        (directory, path, store)
    }

    fn running_recovery_store(
        operation_id: &str,
    ) -> (tempfile::TempDir, PathBuf, CoreStore, OperationId) {
        let (directory, path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        let mut desired = vm("vm-1", 2);
        desired.requested_power_state = RequestedPowerState::Running;
        let request = serde_json::json!({"command":"start"});
        let operation = operation(
            operation_id,
            &canonical_request_fingerprint(&request).unwrap(),
        );
        store
            .accept_operation(&AcceptOperation {
                operation: &operation,
                request: &request,
                desired_vm: Some(&desired),
                metadata: &test_metadata(),
                idempotency_scope: "recovery-tests",
                idempotency_key: &IdempotencyKey::new(operation_id).unwrap(),
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        store
            .claim_operation(&operation.id, "attempt-recovery")
            .unwrap();
        (directory, path, store, operation.id)
    }

    fn create_v1_store(path: &Path) {
        let mut conn = Connection::open(path).unwrap();
        configure(&conn).unwrap();
        conn.execute_batch(&format!("PRAGMA application_id={APPLICATION_ID};"))
            .unwrap();
        conn.execute_batch("CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY,name TEXT NOT NULL UNIQUE,checksum TEXT NOT NULL,schema_fingerprint TEXT NOT NULL,applied_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))) STRICT;")
            .unwrap();
        let migration = &MIGRATIONS[0];
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        tx.execute_batch(migration.sql).unwrap();
        tx.pragma_update(None, "user_version", migration.version)
            .unwrap();
        let fingerprint = schema_fingerprint(&tx).unwrap();
        tx.execute(
            "INSERT INTO schema_migrations (version,name,checksum,schema_fingerprint) VALUES (?1,?2,?3,?4)",
            params![migration.version, migration.name, checksum(migration.sql), fingerprint],
        )
        .unwrap();
        tx.commit().unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(conn);
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    /// Rewinds a freshly-created latest-schema store to the exact version-5
    /// shape so the 0006/0007 upgrade path can be exercised from its real
    /// predecessor. Migration 0007 is schema-changing, so deleting only its
    /// ledger row would leave a v7 `sqlite_master` behind and trip the
    /// upgrade-source fingerprint check.
    fn drop_migration_operation_state(tx: &rusqlite::Transaction<'_>) {
        tx.execute_batch(
            "DROP TABLE IF EXISTS migration_destination_staging; DROP TABLE IF EXISTS migration_cancellations; DROP TABLE IF EXISTS migration_records;",
        )
        .unwrap();
    }

    fn rewind_to_version_five(path: &Path) {
        let mut conn = Connection::open(path).unwrap();
        configure(&conn).unwrap();
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        drop_migration_operation_state(&tx);
        tx.execute_batch(
            r#"
            CREATE TABLE operations_v5 (
                operation_id TEXT PRIMARY KEY NOT NULL CHECK (length(trim(operation_id)) > 0),
                kind TEXT NOT NULL CHECK (kind IN (
                    'create_vm', 'update_vm', 'delete_vm', 'start_vm', 'stop_vm',
                    'reboot_vm', 'attach_volume', 'detach_volume', 'attach_network',
                    'detach_network'
                )),
                vm_id TEXT NOT NULL REFERENCES vms(vm_id) ON DELETE RESTRICT,
                request_fingerprint TEXT NOT NULL CHECK (length(trim(request_fingerprint)) > 0),
                request_json TEXT NOT NULL CHECK (json_valid(request_json)),
                result_json TEXT CHECK (result_json IS NULL OR json_valid(result_json)),
                error_json TEXT CHECK (error_json IS NULL OR json_valid(error_json)),
                status TEXT NOT NULL CHECK (status IN ('accepted', 'running', 'succeeded', 'failed', 'unsupported')),
                retry_count INTEGER NOT NULL DEFAULT 0 CHECK (retry_count >= 0),
                max_retries INTEGER NOT NULL DEFAULT 0 CHECK (max_retries >= 0),
                accepted_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
                completed_at TEXT,
                active_attempt_token TEXT CHECK (
                    active_attempt_token IS NULL OR (
                        length(active_attempt_token) BETWEEN 1 AND 128
                        AND active_attempt_token NOT GLOB '*[^!-~]*'
                    )
                ),
                completed_attempt_token TEXT CHECK (
                    completed_attempt_token IS NULL OR (
                        length(completed_attempt_token) BETWEEN 1 AND 128
                        AND completed_attempt_token NOT GLOB '*[^!-~]*'
                    )
                ),
                requested_by TEXT,
                external_operation_id TEXT,
                request_unix_ms INTEGER,
                legacy_generation INTEGER,
                CHECK (retry_count <= max_retries)
            ) STRICT;
            INSERT INTO operations_v5 (
                operation_id, kind, vm_id, request_fingerprint, request_json,
                result_json, error_json, status, retry_count, max_retries,
                accepted_at, completed_at, active_attempt_token,
                completed_attempt_token, requested_by, external_operation_id,
                request_unix_ms, legacy_generation
            )
            SELECT
                operation_id, kind, vm_id, request_fingerprint, request_json,
                result_json, error_json, status, retry_count, max_retries,
                accepted_at, completed_at, active_attempt_token,
                completed_attempt_token, requested_by, external_operation_id,
                request_unix_ms, legacy_generation
            FROM operations;
            DROP TABLE operations;
            ALTER TABLE operations_v5 RENAME TO operations;
            CREATE INDEX operations_vm_id_idx ON operations(vm_id);
            CREATE INDEX operations_recovery_idx ON operations(status, accepted_at, operation_id);
            CREATE INDEX operations_listing_idx ON operations(accepted_at, operation_id);
            "#,
        )
        .unwrap();
        let fingerprint = schema_fingerprint(&tx).unwrap();
        tx.execute(
            "UPDATE schema_migrations SET schema_fingerprint=?1 WHERE version=5",
            params![fingerprint],
        )
        .unwrap();
        tx.execute_batch("DELETE FROM schema_migrations WHERE version>=6; PRAGMA user_version=5;")
            .unwrap();
        tx.commit().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
    }

    /// Rewinds a freshly-created latest-schema store to the exact version-7
    /// shape so migration 0008 can be exercised from its real predecessor.
    /// The operations table is rebuilt with the immutable 0007 schema and all
    /// five 0007 indexes; the v7 schema fingerprint is refreshed so the
    /// upgrade-source check sees a genuine v7 database.
    fn rewind_to_version_seven(path: &Path) {
        let mut conn = Connection::open(path).unwrap();
        configure(&conn).unwrap();
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        drop_migration_operation_state(&tx);
        tx.execute_batch(
            r#"
            CREATE TABLE operations_v7 (
                operation_id TEXT PRIMARY KEY NOT NULL CHECK (length(trim(operation_id)) > 0),
                kind TEXT NOT NULL CHECK (kind IN (
                    'create_vm', 'update_vm', 'delete_vm', 'start_vm', 'stop_vm',
                    'reboot_vm', 'attach_volume', 'detach_volume', 'attach_network',
                    'detach_network', 'snapshot_volume', 'clone_volume', 'snapshot_vm'
                )),
                vm_id TEXT REFERENCES vms(vm_id) ON DELETE RESTRICT,
                volume_id TEXT CHECK (volume_id IS NULL OR length(trim(volume_id)) > 0),
                request_fingerprint TEXT NOT NULL CHECK (length(trim(request_fingerprint)) > 0),
                request_json TEXT NOT NULL CHECK (json_valid(request_json)),
                result_json TEXT CHECK (result_json IS NULL OR json_valid(result_json)),
                error_json TEXT CHECK (error_json IS NULL OR json_valid(error_json)),
                status TEXT NOT NULL CHECK (status IN ('accepted', 'running', 'succeeded', 'failed', 'unsupported')),
                retry_count INTEGER NOT NULL DEFAULT 0 CHECK (retry_count >= 0),
                max_retries INTEGER NOT NULL DEFAULT 0 CHECK (max_retries >= 0),
                accepted_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
                completed_at TEXT,
                active_attempt_token TEXT CHECK (
                    active_attempt_token IS NULL OR (
                        length(active_attempt_token) BETWEEN 1 AND 128
                        AND active_attempt_token NOT GLOB '*[^!-~]*'
                    )
                ),
                completed_attempt_token TEXT CHECK (
                    completed_attempt_token IS NULL OR (
                        length(completed_attempt_token) BETWEEN 1 AND 128
                        AND completed_attempt_token NOT GLOB '*[^!-~]*'
                    )
                ),
                requested_by TEXT,
                external_operation_id TEXT,
                request_unix_ms INTEGER,
                legacy_generation INTEGER,
                CHECK ((vm_id IS NOT NULL) <> (volume_id IS NOT NULL)),
                CHECK (
                    (
                        kind IN (
                            'create_vm', 'update_vm', 'delete_vm', 'start_vm', 'stop_vm',
                            'reboot_vm', 'attach_volume', 'detach_volume', 'attach_network',
                            'detach_network', 'snapshot_vm'
                        )
                        AND vm_id IS NOT NULL
                        AND volume_id IS NULL
                    )
                    OR (
                        kind IN ('snapshot_volume', 'clone_volume')
                        AND volume_id IS NOT NULL
                        AND vm_id IS NULL
                    )
                ),
                CHECK (retry_count <= max_retries)
            ) STRICT;
            INSERT INTO operations_v7 (
                operation_id, kind, vm_id, volume_id, request_fingerprint, request_json,
                result_json, error_json, status, retry_count, max_retries, accepted_at,
                completed_at, active_attempt_token, completed_attempt_token, requested_by,
                external_operation_id, request_unix_ms, legacy_generation
            )
            SELECT
                operation_id, kind, vm_id, volume_id, request_fingerprint, request_json,
                result_json, error_json, status, retry_count, max_retries, accepted_at,
                completed_at, active_attempt_token, completed_attempt_token, requested_by,
                external_operation_id, request_unix_ms, legacy_generation
            FROM operations
            ORDER BY rowid;
            DROP TABLE operations;
            ALTER TABLE operations_v7 RENAME TO operations;
            CREATE INDEX operations_vm_id_idx ON operations(vm_id);
            CREATE INDEX operations_volume_id_idx ON operations(volume_id);
            CREATE INDEX operations_recovery_idx ON operations(status, accepted_at, operation_id);
            CREATE INDEX operations_listing_idx ON operations(accepted_at, operation_id);
            CREATE INDEX operations_volume_recovery_idx
            ON operations(volume_id, status, accepted_at, operation_id);
            "#,
        )
        .unwrap();
        let fingerprint = schema_fingerprint(&tx).unwrap();
        tx.execute(
            "UPDATE schema_migrations SET schema_fingerprint=?1 WHERE version=7",
            params![fingerprint],
        )
        .unwrap();
        tx.execute_batch("DELETE FROM schema_migrations WHERE version>=8; PRAGMA user_version=7;")
            .unwrap();
        tx.commit().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
    }

    /// Rewinds a freshly-created latest-schema store to the exact version-8
    /// shape so migrations 0009/0010/0011 can be exercised from their real
    /// predecessor. The immutable 0008 migration SQL performs the table
    /// rebuild with all five rebuilt indexes, then the ledger/user_version
    /// are moved back and the v8 schema fingerprint is refreshed so the
    /// upgrade-source check sees a genuine v8 database.
    fn rewind_to_version_eight(path: &Path) {
        let mut conn = Connection::open(path).unwrap();
        configure(&conn).unwrap();
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        drop_migration_operation_state(&tx);
        tx.execute_batch(DELETE_VOLUME_OPERATION_MIGRATION_SQL)
            .unwrap();
        let fingerprint = schema_fingerprint(&tx).unwrap();
        tx.execute(
            "UPDATE schema_migrations SET schema_fingerprint=?1 WHERE version=8",
            params![fingerprint],
        )
        .unwrap();
        tx.execute_batch("DELETE FROM schema_migrations WHERE version>=9; PRAGMA user_version=8;")
            .unwrap();
        tx.commit().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
    }

    /// Rewinds a freshly-created latest-schema store to the exact version-9
    /// shape so migration 0011 can be exercised from its real predecessor.
    fn rewind_to_version_nine(path: &Path) {
        let mut conn = Connection::open(path).unwrap();
        configure(&conn).unwrap();
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        drop_migration_operation_state(&tx);
        tx.execute_batch(CREATE_VOLUME_OPERATION_MIGRATION_SQL)
            .unwrap();
        let fingerprint = schema_fingerprint(&tx).unwrap();
        tx.execute(
            "UPDATE schema_migrations SET schema_fingerprint=?1 WHERE version=9",
            params![fingerprint],
        )
        .unwrap();
        tx.execute_batch("DELETE FROM schema_migrations WHERE version>=10; PRAGMA user_version=9;")
            .unwrap();
        tx.commit().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
    }

    /// Rewinds a freshly-created latest-schema store to the exact version-11
    /// shape so migration 0012 can be exercised from its real predecessor.
    fn rewind_to_version_eleven(path: &Path) {
        let mut conn = Connection::open(path).unwrap();
        configure(&conn).unwrap();
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        drop_migration_operation_state(&tx);
        tx.execute_batch(RESIZE_VOLUME_OPERATION_MIGRATION_SQL)
            .unwrap();
        let fingerprint = schema_fingerprint(&tx).unwrap();
        tx.execute(
            "UPDATE schema_migrations SET schema_fingerprint=?1 WHERE version=11",
            params![fingerprint],
        )
        .unwrap();
        tx.execute_batch(
            "DELETE FROM schema_migrations WHERE version>=12; PRAGMA user_version=11;",
        )
        .unwrap();
        tx.commit().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
    }

    /// Rewinds a freshly-created latest-schema store to the exact version-12
    /// shape so migration 0013 can be exercised from its real predecessor.
    fn rewind_to_version_twelve(path: &Path) {
        let mut conn = Connection::open(path).unwrap();
        configure(&conn).unwrap();
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        drop_migration_operation_state(&tx);
        tx.execute_batch(RESTORE_VOLUME_OPERATION_MIGRATION_SQL)
            .unwrap();
        let fingerprint = schema_fingerprint(&tx).unwrap();
        tx.execute(
            "UPDATE schema_migrations SET schema_fingerprint=?1 WHERE version=12",
            params![fingerprint],
        )
        .unwrap();
        tx.execute_batch(
            "DELETE FROM schema_migrations WHERE version>=13; PRAGMA user_version=12;",
        )
        .unwrap();
        tx.commit().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
    }

    /// Rewinds a freshly-created latest-schema store to the exact version-13
    /// shape so migration 0014 can be exercised from its real predecessor.
    fn rewind_to_version_thirteen(path: &Path) {
        let mut conn = Connection::open(path).unwrap();
        configure(&conn).unwrap();
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        drop_migration_operation_state(&tx);
        tx.execute_batch(
            r#"
            CREATE TABLE vms_v13 (
                vm_id TEXT PRIMARY KEY NOT NULL CHECK (length(trim(vm_id)) > 0),
                definition_json TEXT NOT NULL CHECK (json_valid(definition_json)),
                requested_power_state TEXT NOT NULL CHECK (requested_power_state IN ('running', 'stopped')),
                observed_power_state TEXT NOT NULL CHECK (observed_power_state IN ('unknown', 'created', 'running', 'stopped', 'paused', 'failed')),
                resource_version INTEGER NOT NULL CHECK (resource_version >= 1),
                deleted_at TEXT,
                created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
                updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
            ) STRICT;
            INSERT INTO vms_v13 (
                vm_id, definition_json, requested_power_state, observed_power_state,
                resource_version, deleted_at, created_at, updated_at
            )
            SELECT
                vm_id, definition_json, requested_power_state, observed_power_state,
                resource_version, deleted_at, created_at, updated_at
            FROM vms
            ORDER BY rowid;
            DROP TABLE vms;
            ALTER TABLE vms_v13 RENAME TO vms;
            "#,
        )
        .unwrap();
        tx.execute_batch(RESTORE_SNAPSHOT_OPERATION_MIGRATION_SQL)
            .unwrap();
        let fingerprint = schema_fingerprint(&tx).unwrap();
        tx.execute(
            "UPDATE schema_migrations SET schema_fingerprint=?1 WHERE version=13",
            params![fingerprint],
        )
        .unwrap();
        tx.execute_batch(
            "DELETE FROM schema_migrations WHERE version>=14; PRAGMA user_version=13;",
        )
        .unwrap();
        tx.commit().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
    }

    /// Rewinds a freshly-created latest-schema store to the exact version-15
    /// shape so migration 0016 compatibility handling can be exercised from a
    /// genuine P7-3 predecessor without touching the immutable 0015 SQL.
    fn rewind_to_version_fifteen(path: &Path) {
        let mut conn = Connection::open(path).unwrap();
        configure(&conn).unwrap();
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        tx.execute_batch(
            r#"
            CREATE TABLE migration_records_0015 (
                migration_id TEXT NOT NULL CHECK (length(trim(migration_id)) > 0),
                role TEXT NOT NULL CHECK (role IN ('source', 'destination')),
                operation_id TEXT NOT NULL UNIQUE REFERENCES operations(operation_id) ON DELETE RESTRICT,
                vm_id TEXT NOT NULL REFERENCES vms(vm_id) ON DELETE RESTRICT,
                peer_node_id TEXT NOT NULL CHECK (length(trim(peer_node_id)) > 0),
                mode TEXT NOT NULL CHECK (mode IN ('shared_storage_memory')),
                placement_generation INTEGER NOT NULL CHECK (placement_generation >= 1),
                handoff_epoch INTEGER NOT NULL CHECK (handoff_epoch >= 1),
                receiver_url TEXT NOT NULL CHECK (length(trim(receiver_url)) > 0),
                local_phase TEXT NOT NULL CHECK (local_phase IN (
                    'accepted', 'prepared', 'transferring', 'cutover_observed',
                    'activated', 'completed', 'refused', 'rolled_back', 'needs_attention'
                )),
                intent_recorded_at TEXT,
                intent_cleared_at TEXT,
                intent_clear_reason TEXT,
                send_invoked_at TEXT,
                receiver_ready_at TEXT,
                receive_started_at TEXT,
                receive_completed_at TEXT,
                cutover_observed_at TEXT,
                activation_observed_at TEXT,
                activated_at TEXT,
                refusal_code TEXT,
                refusal_reason TEXT,
                resolution_note TEXT,
                resolution_completed INTEGER CHECK (
                    resolution_completed IS NULL OR resolution_completed IN (0, 1)
                ),
                resolution_recorded_at TEXT,
                terminal_at TEXT,
                active INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
                created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
                updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
                PRIMARY KEY (migration_id, role),
                CHECK (
                    role = 'source'
                    OR (
                        intent_recorded_at IS NULL
                        AND intent_cleared_at IS NULL
                        AND intent_clear_reason IS NULL
                        AND send_invoked_at IS NULL
                    )
                ),
                CHECK ((intent_cleared_at IS NULL) = (intent_clear_reason IS NULL)),
                CHECK ((refusal_code IS NULL) = (refusal_reason IS NULL)),
                CHECK ((resolution_note IS NULL) = (resolution_recorded_at IS NULL)),
                CHECK ((resolution_note IS NULL) = (resolution_completed IS NULL))
            ) STRICT;
            INSERT INTO migration_records_0015 (
                migration_id, role, operation_id, vm_id, peer_node_id, mode,
                placement_generation, handoff_epoch, receiver_url, local_phase,
                intent_recorded_at, intent_cleared_at, intent_clear_reason, send_invoked_at,
                receiver_ready_at, receive_started_at, receive_completed_at,
                cutover_observed_at, activation_observed_at, activated_at,
                refusal_code, refusal_reason, resolution_note, resolution_completed,
                resolution_recorded_at, terminal_at, active, created_at, updated_at
            )
            SELECT
                migration_id, role, operation_id, vm_id, peer_node_id, mode,
                placement_generation, handoff_epoch, receiver_url, local_phase,
                intent_recorded_at, intent_cleared_at, intent_clear_reason, send_invoked_at,
                receiver_ready_at, receive_started_at, receive_completed_at,
                cutover_observed_at, activation_observed_at, activated_at,
                refusal_code, refusal_reason, resolution_note, resolution_completed,
                resolution_recorded_at, terminal_at, active, created_at, updated_at
            FROM migration_records
            ORDER BY rowid;
            DROP TABLE migration_records;
            ALTER TABLE migration_records_0015 RENAME TO migration_records;
            CREATE UNIQUE INDEX migration_records_active_vm_idx
            ON migration_records(vm_id) WHERE active = 1;
            CREATE INDEX migration_records_vm_role_idx ON migration_records(vm_id, role);
            CREATE INDEX migration_records_source_intent_idx
            ON migration_records(vm_id, role, intent_recorded_at, intent_cleared_at);
            CREATE INDEX migration_records_terminal_idx ON migration_records(active, terminal_at);
            DROP TABLE IF EXISTS migration_destination_staging;
            DELETE FROM schema_migrations WHERE version >= 16;
            PRAGMA user_version = 15;
            "#,
        )
        .unwrap();
        let fingerprint = schema_fingerprint(&tx).unwrap();
        tx.execute(
            "UPDATE schema_migrations SET schema_fingerprint=?1 WHERE version=15",
            params![fingerprint],
        )
        .unwrap();
        tx.commit().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
    }

    /// Rewinds a freshly-created latest-schema store to the exact version-16
    /// shape so migration 0017 can be exercised from a genuine 0016
    /// predecessor without touching the immutable 0015/0016/0017 SQL.
    fn rewind_to_version_sixteen(path: &Path) {
        let mut conn = Connection::open(path).unwrap();
        configure(&conn).unwrap();
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        tx.execute_batch(
            r#"
            CREATE TABLE attachments_0016 (
                attachment_id TEXT NOT NULL,
                vm_id TEXT NOT NULL REFERENCES vms(vm_id) ON DELETE CASCADE,
                kind TEXT NOT NULL CHECK (kind IN ('network', 'storage')),
                provider_ref TEXT NOT NULL,
                requested_state TEXT NOT NULL,
                observed_state TEXT NOT NULL,
                resource_version INTEGER NOT NULL CHECK (resource_version >= 1),
                PRIMARY KEY (vm_id, attachment_id),
                UNIQUE (vm_id, kind, provider_ref)
            ) STRICT;
            INSERT INTO attachments_0016 (
                attachment_id, vm_id, kind, provider_ref, requested_state,
                observed_state, resource_version
            )
            SELECT
                attachment_id, vm_id, kind, provider_ref, requested_state,
                observed_state, resource_version
            FROM attachments
            ORDER BY vm_id, attachment_id;
            DROP TABLE attachments;
            ALTER TABLE attachments_0016 RENAME TO attachments;

            CREATE TABLE operations_0016 (
                operation_id TEXT PRIMARY KEY NOT NULL CHECK (length(trim(operation_id)) > 0),
                kind TEXT NOT NULL CHECK (kind IN (
                    'create_vm', 'update_vm', 'delete_vm', 'start_vm', 'stop_vm',
                    'reboot_vm', 'attach_volume', 'detach_volume', 'attach_network',
                    'detach_network', 'snapshot_volume', 'clone_volume', 'delete_volume',
                    'create_volume', 'delete_volume_snapshot', 'resize_volume', 'restore_volume',
                    'snapshot_vm', 'restore_snapshot', 'pause_vm', 'resume_vm',
                    'migrate_vm', 'cancel_migration'
                )),
                vm_id TEXT REFERENCES vms(vm_id) ON DELETE RESTRICT,
                volume_id TEXT CHECK (volume_id IS NULL OR length(trim(volume_id)) > 0),
                request_fingerprint TEXT NOT NULL CHECK (length(trim(request_fingerprint)) > 0),
                request_json TEXT NOT NULL CHECK (json_valid(request_json)),
                result_json TEXT CHECK (result_json IS NULL OR json_valid(result_json)),
                error_json TEXT CHECK (error_json IS NULL OR json_valid(error_json)),
                status TEXT NOT NULL CHECK (status IN ('accepted', 'running', 'succeeded', 'failed', 'unsupported')),
                retry_count INTEGER NOT NULL DEFAULT 0 CHECK (retry_count >= 0),
                max_retries INTEGER NOT NULL DEFAULT 0 CHECK (max_retries >= 0),
                accepted_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
                completed_at TEXT,
                active_attempt_token TEXT CHECK (
                    active_attempt_token IS NULL OR (
                        length(active_attempt_token) BETWEEN 1 AND 128
                        AND active_attempt_token NOT GLOB '*[^!-~]*'
                    )
                ),
                completed_attempt_token TEXT CHECK (
                    completed_attempt_token IS NULL OR (
                        length(completed_attempt_token) BETWEEN 1 AND 128
                        AND completed_attempt_token NOT GLOB '*[^!-~]*'
                    )
                ),
                requested_by TEXT,
                external_operation_id TEXT,
                request_unix_ms INTEGER,
                legacy_generation INTEGER,
                CHECK ((vm_id IS NOT NULL) <> (volume_id IS NOT NULL)),
                CHECK (
                    (
                        kind IN (
                            'create_vm', 'update_vm', 'delete_vm', 'start_vm', 'stop_vm',
                            'reboot_vm', 'attach_volume', 'detach_volume', 'attach_network',
                            'detach_network', 'snapshot_vm', 'restore_snapshot',
                            'pause_vm', 'resume_vm', 'migrate_vm', 'cancel_migration'
                        )
                        AND vm_id IS NOT NULL
                        AND volume_id IS NULL
                    )
                    OR (
                        kind IN (
                            'snapshot_volume', 'clone_volume', 'delete_volume',
                            'delete_volume_snapshot', 'create_volume', 'resize_volume', 'restore_volume'
                        )
                        AND volume_id IS NOT NULL
                        AND vm_id IS NULL
                    )
                ),
                CHECK (retry_count <= max_retries)
            ) STRICT;
            INSERT INTO operations_0016 (
                operation_id, kind, vm_id, volume_id, request_fingerprint, request_json,
                result_json, error_json, status, retry_count, max_retries, accepted_at,
                completed_at, active_attempt_token, completed_attempt_token, requested_by,
                external_operation_id, request_unix_ms, legacy_generation
            )
            SELECT
                operation_id, kind, vm_id, volume_id, request_fingerprint, request_json,
                result_json, error_json, status, retry_count, max_retries, accepted_at,
                completed_at, active_attempt_token, completed_attempt_token, requested_by,
                external_operation_id, request_unix_ms, legacy_generation
            FROM operations
            ORDER BY rowid;
            DROP TABLE operations;
            ALTER TABLE operations_0016 RENAME TO operations;
            CREATE INDEX operations_vm_id_idx ON operations(vm_id);
            CREATE INDEX operations_volume_id_idx ON operations(volume_id);
            CREATE INDEX operations_recovery_idx ON operations(status, accepted_at, operation_id);
            CREATE INDEX operations_listing_idx ON operations(accepted_at, operation_id);
            CREATE INDEX operations_volume_recovery_idx
            ON operations(volume_id, status, accepted_at, operation_id);

            DROP TABLE IF EXISTS migration_destination_staging;
            DELETE FROM schema_migrations WHERE version >= 17;
            PRAGMA user_version = 16;
            "#,
        )
        .unwrap();
        let fingerprint = schema_fingerprint(&tx).unwrap();
        tx.execute(
            "UPDATE schema_migrations SET schema_fingerprint=?1 WHERE version=16",
            params![fingerprint],
        )
        .unwrap();
        tx.commit().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
    }

    fn host(id: &str, resource_version: u64) -> HostIdentity {
        HostIdentity {
            id: HostId::new(id).unwrap(),
            resource_version: version(resource_version),
        }
    }

    #[test]
    fn fresh_authority_is_published_with_identity_and_survives_reopen() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = directory.path().join("core.db");
        let store = CoreStore::create_new_with_host(
            &path,
            &host("host-fresh", 1),
            &HostCapabilities::default(),
        )
        .unwrap();
        assert_eq!(store.host().unwrap().identity.id.as_str(), "host-fresh");
        drop(store);
        assert_eq!(
            CoreStore::open_existing(&path)
                .unwrap()
                .host()
                .unwrap()
                .identity
                .id
                .as_str(),
            "host-fresh"
        );
    }

    #[test]
    fn exact_v1_legacy_authority_upgrades_transactionally_to_latest() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("core.db");
        create_v1_store(&path);
        let conn = Connection::open(&path).unwrap();
        configure(&conn).unwrap();
        let definition = vm("vm-1", 1);
        conn.execute(
            "INSERT INTO vms (vm_id,definition_json,requested_power_state,observed_power_state,resource_version) VALUES (?1,?2,'stopped','unknown',1)",
            params![definition.id.as_str(), serde_json::to_string(&definition).unwrap()],
        )
        .unwrap();
        insert_attachments(&conn, &definition).unwrap();
        for (id, status, retries, completed_at) in [
            ("accepted-v1", "accepted", 0, None),
            ("running-v1", "running", 1, None),
            ("succeeded-v1", "succeeded", 1, Some("2026-01-01T00:00:00Z")),
        ] {
            let request = serde_json::json!({"legacy": id});
            conn.execute(
                "INSERT INTO operations (operation_id,kind,vm_id,request_fingerprint,request_json,status,retry_count,max_retries,completed_at) VALUES (?1,'start_vm','vm-1',?2,?3,?4,?5,3,?6)",
                params![id, canonical_request_fingerprint(&request).unwrap(), canonical_json(&request).unwrap(), status, retries, completed_at],
            )
            .unwrap();
        }
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(conn);

        let store = CoreStore::open_existing(&path).unwrap();
        let user_version: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(user_version, MIGRATIONS.last().unwrap().version);
        let recovery_table: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='operation_recovery_assessments'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(recovery_table, 1);
        let fencing_column: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM pragma_table_info('operations') WHERE name='active_attempt_token'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(fencing_column, 1);
        let metadata_columns: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM pragma_table_info('operations') WHERE name IN ('requested_by','external_operation_id','request_unix_ms','legacy_generation')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(metadata_columns, 4);
        let running_token: String = store
            .conn
            .query_row(
                "SELECT active_attempt_token FROM operations WHERE operation_id='running-v1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(running_token, "legacy-ambiguous-v1");
        let terminal_token: String = store
            .conn
            .query_row(
                "SELECT completed_attempt_token FROM operations WHERE operation_id='succeeded-v1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(terminal_token, "legacy-completed-v1");
        let incomplete = store.list_incomplete_execution_operations().unwrap();
        assert_eq!(incomplete.len(), 2);
        // Pre-0004 rows carry no request metadata and must remain openable.
        for (id, expected_status) in [
            ("accepted-v1", OperationStatus::Accepted),
            ("running-v1", OperationStatus::Running),
            ("succeeded-v1", OperationStatus::Succeeded),
        ] {
            let entry = store
                .operation_entry(&OperationId::new(id).unwrap())
                .unwrap();
            assert_eq!(entry.operation.id.as_str(), id);
            assert_eq!(entry.operation.status, expected_status);
            assert_eq!(entry.request_metadata, None);
        }
        drop(store);
        CoreStore::open_existing(&path).unwrap();
    }

    #[test]
    fn v1_store_with_legacy_and_native_rows_upgrades_and_preserves_pre_0004_metadata() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("core.db");
        create_v1_store(&path);
        let conn = Connection::open(&path).unwrap();
        configure(&conn).unwrap();
        let definition = vm("vm-1", 1);
        conn.execute(
            "INSERT INTO vms (vm_id,definition_json,requested_power_state,observed_power_state,resource_version) VALUES (?1,?2,'stopped','unknown',1)",
            params![definition.id.as_str(), serde_json::to_string(&definition).unwrap()],
        )
        .unwrap();
        insert_attachments(&conn, &definition).unwrap();
        // A genuine 0003-era store: one legacy-provenance row written by the
        // M2.1a core-managed authority and one plain row, both with NULL
        // metadata columns (the only state a pre-0004 row can have).
        let mixed = [
            "legacy:control-plane-node.v1:node:6:node-a:vm:4:vm-a:operation:5:op-42",
            "non-legacy-v1",
        ];
        for id in mixed {
            let request = serde_json::json!({"legacy": id});
            conn.execute(
                "INSERT INTO operations (operation_id,kind,vm_id,request_fingerprint,request_json,status,retry_count,max_retries) VALUES (?1,'start_vm','vm-1',?2,?3,'accepted',0,3)",
                params![id, canonical_request_fingerprint(&request).unwrap(), canonical_json(&request).unwrap()],
            )
            .unwrap();
        }
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(conn);

        let store = CoreStore::open_existing(&path).unwrap();
        let user_version: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(user_version, MIGRATIONS.last().unwrap().version);
        for id in mixed {
            let entry = store
                .operation_entry(&OperationId::new(id).unwrap())
                .unwrap();
            assert_eq!(entry.operation.id.as_str(), id);
            assert_eq!(entry.request_metadata, None);
        }
        drop(store);
        drop(directory);
    }

    #[test]
    fn accepted_request_metadata_is_persisted_and_survives_reopen() {
        let (directory, path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        let mut desired = vm("vm-1", 2);
        desired.requested_power_state = RequestedPowerState::Running;
        let request = serde_json::json!({"command":"start"});
        let op = operation("op-meta", &canonical_request_fingerprint(&request).unwrap());
        store
            .accept_operation(&AcceptOperation {
                operation: &op,
                request: &request,
                desired_vm: Some(&desired),
                metadata: &test_metadata(),
                idempotency_scope: "meta-test",
                idempotency_key: &IdempotencyKey::new("meta-key").unwrap(),
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        let (requested_by, external_operation_id, request_unix_ms, legacy_generation): (
            String,
            String,
            i64,
            Option<i64>,
        ) = store
            .conn
            .query_row(
                "SELECT requested_by,external_operation_id,request_unix_ms,legacy_generation FROM operations WHERE operation_id='op-meta'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(requested_by, "test-requester");
        assert_eq!(external_operation_id, "external-test");
        assert_eq!(request_unix_ms, 1_700_000_000_000);
        assert_eq!(legacy_generation, None);
        let entry = store.operation_entry(&op.id).unwrap();
        assert_eq!(entry.request_metadata, Some(test_metadata()));
        drop(store);
        let reopened = CoreStore::open_existing(&path).unwrap();
        assert_eq!(
            reopened.operation_entry(&op.id).unwrap().request_metadata,
            Some(test_metadata())
        );
        drop(reopened);
        drop(directory);
    }

    #[test]
    fn legacy_operation_metadata_and_generation_survive_reopen() {
        let (directory, path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        let mut desired = vm("vm-1", 2);
        desired.requested_power_state = RequestedPowerState::Running;
        let request = serde_json::json!({"command":"legacy-start"});
        let op = operation(
            "legacy:test:op",
            &canonical_request_fingerprint(&request).unwrap(),
        );
        let metadata = OperationRequestMetadata {
            requested_by: "legacy-requester".to_owned(),
            external_operation_id: "external-legacy".to_owned(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: Some(7),
        };
        store
            .accept_operation(&AcceptOperation {
                operation: &op,
                request: &request,
                desired_vm: Some(&desired),
                metadata: &metadata,
                idempotency_scope: "legacy-roundtrip",
                idempotency_key: &IdempotencyKey::new("legacy-key").unwrap(),
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        // Positive round-trip: the full metadata (including the legacy
        // generation) must be readable before and after a store reopen. This is
        // independent of the legacy-origin invariant's failure modes — it pins
        // that the read path never drops or corrupts the journaled generation.
        assert_eq!(
            store.operation_entry(&op.id).unwrap().request_metadata,
            Some(metadata.clone())
        );
        drop(store);
        let reopened = CoreStore::open_existing(&path).unwrap();
        let returned = reopened
            .operation_entry(&op.id)
            .unwrap()
            .request_metadata
            .unwrap();
        assert_eq!(returned.requested_by, "legacy-requester");
        assert_eq!(returned.external_operation_id, "external-legacy");
        assert_eq!(returned.request_unix_ms, 1_700_000_000_000);
        assert_eq!(returned.legacy_generation, Some(7));
        drop(reopened);
        drop(directory);
    }

    #[test]
    fn partial_request_metadata_columns_are_rejected_on_reopen() {
        let (directory, path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        let mut desired = vm("vm-1", 2);
        desired.requested_power_state = RequestedPowerState::Running;
        let request = serde_json::json!({"command":"start"});
        let op = operation(
            "op-partial",
            &canonical_request_fingerprint(&request).unwrap(),
        );
        store
            .accept_operation(&AcceptOperation {
                operation: &op,
                request: &request,
                desired_vm: Some(&desired),
                metadata: &test_metadata(),
                idempotency_scope: "partial-test",
                idempotency_key: &IdempotencyKey::new("partial-key").unwrap(),
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        // Null out two of the three core columns, leaving a half-present row.
        store
            .conn
            .execute(
                "UPDATE operations SET external_operation_id=NULL, request_unix_ms=NULL WHERE operation_id=?1",
                [op.id.as_str()],
            )
            .unwrap();
        drop(store);
        assert!(matches!(
            CoreStore::open_existing(&path),
            Err(StoreError::Integrity(_))
        ));
        drop(directory);
    }

    #[test]
    fn legacy_provenance_operations_require_generation_when_metadata_is_present() {
        // Variant A: all-NULL `legacy:` row (a genuine pre-0004 row) opens
        // normally and reads back with `request_metadata: None`.
        {
            let (directory, path, mut store) = new_store();
            store.create_vm(&vm("vm-1", 1)).unwrap();
            let request = serde_json::json!({"legacy":"no-metadata"});
            let count = store
                .conn
                .execute(
                    "INSERT INTO operations (operation_id,kind,vm_id,request_fingerprint,request_json,status,retry_count,max_retries) VALUES ('legacy:no-metadata','start_vm','vm-1',?1,?2,'accepted',0,3)",
                    params![canonical_request_fingerprint(&request).unwrap(), canonical_json(&request).unwrap()],
                )
                .unwrap();
            assert_eq!(count, 1);
            drop(store);
            let reopened = CoreStore::open_existing(&path).unwrap();
            let entry = reopened
                .operation_entry(&OperationId::new("legacy:no-metadata").unwrap())
                .unwrap();
            assert_eq!(entry.request_metadata, None);
            drop(directory);
        }
        // Variant B: `legacy:` id with the three metadata columns but a NULL
        // legacy generation (and no other column changes) fails reopen. The
        // write path now rejects this up front, so seed the row directly.
        {
            let (directory, path, mut store) = new_store();
            store.create_vm(&vm("vm-1", 1)).unwrap();
            let request = serde_json::json!({"command":"start"});
            let count = store
                .conn
                .execute(
                    "INSERT INTO operations (operation_id,kind,vm_id,request_fingerprint,request_json,status,retry_count,max_retries,requested_by,external_operation_id,request_unix_ms,legacy_generation) VALUES ('legacy:missing-generation','start_vm','vm-1',?1,?2,'accepted',0,3,'legacy-requester','external-legacy',1700000000000,NULL)",
                    params![canonical_request_fingerprint(&request).unwrap(), canonical_json(&request).unwrap()],
                )
                .unwrap();
            assert_eq!(count, 1);
            drop(store);
            assert!(matches!(
                CoreStore::open_existing(&path),
                Err(StoreError::Integrity(_))
            ));
            drop(directory);
        }
    }

    #[test]
    fn stray_legacy_generation_without_metadata_columns_is_rejected_on_reopen() {
        let (directory, path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        let request = serde_json::json!({"command":"start"});
        // A `legacy_generation` with none of the three core metadata columns is
        // an orphan; no pre-0004 writer could have produced it, so reopen fails.
        let count = store
            .conn
            .execute(
                "INSERT INTO operations (operation_id,kind,vm_id,request_fingerprint,request_json,status,retry_count,max_retries,legacy_generation) VALUES ('orphan-generation','start_vm','vm-1',?1,?2,'accepted',0,3,1)",
                params![canonical_request_fingerprint(&request).unwrap(), canonical_json(&request).unwrap()],
            )
            .unwrap();
        assert_eq!(count, 1);
        drop(store);
        assert!(matches!(
            CoreStore::open_existing(&path),
            Err(StoreError::Integrity(_))
        ));
        drop(directory);
    }

    #[test]
    fn invalid_v1_execution_state_rolls_back_the_entire_upgrade() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("core.db");
        create_v1_store(&path);
        let conn = Connection::open(&path).unwrap();
        configure(&conn).unwrap();
        let definition = vm("vm-1", 1);
        conn.execute(
            "INSERT INTO vms (vm_id,definition_json,requested_power_state,observed_power_state,resource_version) VALUES (?1,?2,'stopped','unknown',1)",
            params![definition.id.as_str(), serde_json::to_string(&definition).unwrap()],
        )
        .unwrap();
        insert_attachments(&conn, &definition).unwrap();
        let request = serde_json::json!({"legacy":"invalid-running"});
        conn.execute(
            "INSERT INTO operations (operation_id,kind,vm_id,request_fingerprint,request_json,status,retry_count,max_retries) VALUES ('invalid-running','start_vm','vm-1',?1,?2,'running',0,3)",
            params![canonical_request_fingerprint(&request).unwrap(), canonical_json(&request).unwrap()],
        )
        .unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(conn);

        assert!(matches!(
            CoreStore::open_existing(&path),
            Err(StoreError::Integrity(_))
        ));
        let conn = Connection::open(&path).unwrap();
        let user_version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(user_version, 1);
        let fencing_columns: i64 = conn
            .query_row(
                "SELECT count(*) FROM pragma_table_info('operations') WHERE name IN ('active_attempt_token','completed_attempt_token')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(fencing_columns, 0);
    }

    #[test]
    fn failed_upgrade_reopens_at_prior_version_and_repairs_then_upgrades() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("core.db");
        create_v1_store(&path);
        let conn = Connection::open(&path).unwrap();
        configure(&conn).unwrap();
        let definition = vm("vm-1", 1);
        conn.execute(
            "INSERT INTO vms (vm_id,definition_json,requested_power_state,observed_power_state,resource_version) VALUES (?1,?2,'stopped','unknown',1)",
            params![definition.id.as_str(), serde_json::to_string(&definition).unwrap()],
        )
        .unwrap();
        insert_attachments(&conn, &definition).unwrap();
        let request = serde_json::json!({"legacy":"invalid-running-repair"});
        conn.execute(
            "INSERT INTO operations (operation_id,kind,vm_id,request_fingerprint,request_json,status,retry_count,max_retries) VALUES ('invalid-running-repair','start_vm','vm-1',?1,?2,'running',0,3)",
            params![canonical_request_fingerprint(&request).unwrap(), canonical_json(&request).unwrap()],
        )
        .unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(conn);

        // Migration to v4 leaves this `running`/`retry_count=0` row invalid, so
        // the whole upgrade transaction rolls back and the DB stays at v1.
        let first = match CoreStore::open_existing(&path).err().unwrap() {
            StoreError::Integrity(message) => message,
            other => panic!("expected integrity error on first open, got {other:?}"),
        };
        // The store is not bricked or locked: re-opening at the prior version
        // fails with the identical error, proving user_version stayed put.
        let reopened = match CoreStore::open_existing(&path).err().unwrap() {
            StoreError::Integrity(message) => message,
            other => panic!("expected integrity error on reopen, got {other:?}"),
        };
        assert_eq!(
            reopened, first,
            "reopen must fail with the SAME error at the prior version"
        );

        // Repair the offending row directly against the prior (v1) schema; a
        // fresh open must then migrate cleanly to the latest version.
        let conn = Connection::open(&path).unwrap();
        configure(&conn).unwrap();
        let fixed = conn
            .execute(
                "UPDATE operations SET status='accepted',retry_count=0 WHERE operation_id='invalid-running-repair'",
                [],
            )
            .unwrap();
        assert_eq!(fixed, 1, "the offending row must be repaired");
        let user_version_before: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(user_version_before, 1);
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(conn);

        let store = CoreStore::open_existing(&path)
            .expect("repaired store must reopen after the upgrade is unblocked");
        let user_version: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            user_version,
            MIGRATIONS.last().unwrap().version,
            "repaired store must upgrade cleanly to the latest schema"
        );
        drop(directory);
    }

    #[test]
    fn host_insert_failure_leaves_no_authority_or_staging_files() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("core.db");
        let result = CoreStore::create_new_with_host_inner(
            &path,
            &host("host-fresh", 1),
            &HostCapabilities::default(),
            || {
                Err(StoreError::Integrity(
                    "injected host insertion failure".to_owned(),
                ))
            },
            |_| Ok(()),
        );
        assert!(matches!(result, Err(StoreError::Integrity(_))));
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn post_publish_error_preserves_complete_observable_authority() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = directory.path().join("core.db");
        let observed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observer = std::sync::Arc::clone(&observed);
        let result = CoreStore::create_new_with_host_inner(
            &path,
            &host("host-published", 1),
            &HostCapabilities::default(),
            || Ok(()),
            move |published| {
                let store = CoreStore::open_existing(published)?;
                observer.store(
                    store.host()?.identity.id.as_str() == "host-published",
                    Ordering::SeqCst,
                );
                Err(StoreError::Integrity(
                    "injected post-publication failure".to_owned(),
                ))
            },
        );
        assert!(matches!(result, Err(StoreError::Integrity(_))));
        assert!(observed.load(Ordering::SeqCst));
        assert_eq!(
            CoreStore::open_existing(&path)
                .unwrap()
                .host()
                .unwrap()
                .identity
                .id
                .as_str(),
            "host-published"
        );
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn fresh_authority_rejects_unsafe_parent_and_non_utf8_path_before_mutation() {
        use std::os::unix::ffi::OsStringExt;

        let directory = tempfile::tempdir().unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = directory.path().join("core.db");
        assert!(matches!(
            CoreStore::create_new_with_host(
                &path,
                &host("host-fresh", 1),
                &HostCapabilities::default()
            ),
            Err(StoreError::Integrity(_))
        ));
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);

        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let invalid = directory
            .path()
            .join(std::ffi::OsString::from_vec(vec![b'c', 0xff, b'v']));
        assert!(matches!(
            CoreStore::create_new_with_host(
                &invalid,
                &host("host-fresh", 1),
                &HostCapabilities::default()
            ),
            Err(StoreError::Integrity(_))
        ));
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn invalid_fresh_identity_never_creates_a_file() {
        for identity in [host("reserved", 2), host("unknown", 1)] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("core.db");
            assert!(matches!(
                CoreStore::create_new_with_host(&path, &identity, &HostCapabilities::default()),
                Err(StoreError::InvalidDomain(_))
            ));
            assert!(!path.exists());
            assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn concurrent_fresh_creators_publish_exactly_one_authority() {
        use std::sync::{Arc, Barrier};

        let directory = tempfile::tempdir().unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = Arc::new(directory.path().join("core.db"));
        let barrier = Arc::new(Barrier::new(2));
        let mut joins = Vec::new();
        for id in ["host-a", "host-b"] {
            let path = Arc::clone(&path);
            let barrier = Arc::clone(&barrier);
            joins.push(std::thread::spawn(move || {
                barrier.wait();
                CoreStore::create_new_with_host(&path, &host(id, 1), &HostCapabilities::default())
                    .map(|store| store.host().unwrap().identity.id.to_string())
            }));
        }
        let results: Vec<_> = joins.into_iter().map(|join| join.join().unwrap()).collect();
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|result| matches!(result, Err(StoreError::AlreadyExists(_))))
                .count(),
            1
        );
        let winner = results.into_iter().find_map(Result::ok).unwrap();
        assert_eq!(
            CoreStore::open_existing(&path)
                .unwrap()
                .host()
                .unwrap()
                .identity
                .id
                .as_str(),
            winner
        );
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn typed_host_and_vm_crud_survive_reopen() {
        let (_directory, path, mut store) = new_store();
        let identity = HostIdentity {
            id: HostId::new("host-1").unwrap(),
            resource_version: version(1),
        };
        store
            .create_host(&identity, &HostCapabilities::default())
            .unwrap();
        assert!(matches!(
            store.create_host(&identity, &HostCapabilities::default()),
            Err(StoreError::Conflict { .. })
        ));
        assert_eq!(
            store
                .update_host(version(1), &HostCapabilities::default())
                .unwrap()
                .identity
                .resource_version,
            version(2)
        );
        store.create_vm(&vm("vm-1", 1)).unwrap();
        store.update_vm(version(1), &vm("vm-1", 2)).unwrap();
        drop(store);
        let reopened = CoreStore::open_existing(&path).unwrap();
        assert_eq!(reopened.host().unwrap().identity.id.as_str(), "host-1");
        assert_eq!(reopened.list_vms().unwrap()[0].resource_version, version(2));
    }

    #[test]
    fn scoped_idempotency_replays_and_conflicts() {
        let (_directory, _path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        let key = IdempotencyKey::new("request-1").unwrap();
        let request_json = serde_json::json!({"action":"start"});
        let first = operation(
            "op-1",
            &canonical_request_fingerprint(&request_json).unwrap(),
        );
        let mut desired = vm("vm-1", 2);
        desired.requested_power_state = RequestedPowerState::Running;
        let metadata = test_metadata();
        let request = AcceptOperation {
            operation: &first,
            request: &request_json,
            desired_vm: Some(&desired),
            metadata: &metadata,
            idempotency_scope: "caller-a",
            idempotency_key: &key,
            expected_vm_version: Some(version(1)),
        };
        assert_eq!(
            store.accept_operation(&request).unwrap().disposition,
            Acceptance::Accepted
        );
        let replay_operation = operation(
            "ignored",
            &canonical_request_fingerprint(&request_json).unwrap(),
        );
        let replay = AcceptOperation {
            operation: &replay_operation,
            ..request
        };
        assert_eq!(
            store
                .accept_operation(&replay)
                .unwrap()
                .operation
                .id
                .as_str(),
            "op-1"
        );
        let other_scope_operation = operation(
            "op-2",
            &canonical_request_fingerprint(&request_json).unwrap(),
        );
        let mut desired_v3 = desired.clone();
        desired_v3.resource_version = version(3);
        let other_scope = AcceptOperation {
            operation: &other_scope_operation,
            idempotency_scope: "caller-b",
            expected_vm_version: Some(version(2)),
            desired_vm: Some(&desired_v3),
            ..request
        };
        assert_eq!(
            store.accept_operation(&other_scope).unwrap().disposition,
            Acceptance::Accepted
        );
        let changed_json = serde_json::json!({"action":"stop"});
        let conflict_operation = operation(
            "op-3",
            &canonical_request_fingerprint(&changed_json).unwrap(),
        );
        let conflict = AcceptOperation {
            operation: &conflict_operation,
            request: &changed_json,
            ..request
        };
        assert!(matches!(
            store.accept_operation(&conflict),
            Err(StoreError::IdempotencyConflict { .. })
        ));
    }

    /// #1079 removal shape: the CP journals StartVm(G) first, then a
    /// removal-scoped StopVm whose auto-reserved generation is strictly
    /// greater than G. The Start's agent dispatch is delayed until after the
    /// Stop reaches Core. Core accepts equal generations, so the Stop must
    /// carry the newer number; the delayed Start then hits this fence instead
    /// of creating a VMM after teardown/tombstone.
    #[test]
    fn delayed_equal_generation_start_is_stale_after_newer_removal_stop() {
        let (_directory, _path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();

        const DELAYED_START_GENERATION: u64 = 2;
        const REMOVAL_STOP_GENERATION: u64 = DELAYED_START_GENERATION + 1;

        let stop_request = serde_json::json!({"action":"stop"});
        let stop_operation = Operation {
            kind: OperationKind::StopVm,
            ..operation(
                "op-removal-stop-gen-3",
                &canonical_request_fingerprint(&stop_request).unwrap(),
            )
        };
        let mut stopped = vm("vm-1", 2);
        stopped.requested_power_state = RequestedPowerState::Stopped;
        let stop_metadata = OperationRequestMetadata {
            legacy_generation: Some(REMOVAL_STOP_GENERATION),
            ..test_metadata()
        };
        store
            .accept_operation(&AcceptOperation {
                operation: &stop_operation,
                request: &stop_request,
                desired_vm: Some(&stopped),
                metadata: &stop_metadata,
                idempotency_scope: "removal",
                idempotency_key: &IdempotencyKey::new("stop").unwrap(),
                expected_vm_version: Some(version(1)),
            })
            .expect("the removal StopVm with the newer generation is accepted first");

        let start_request = serde_json::json!({"action":"start"});
        let start_operation = operation(
            "op-delayed-start-gen-2",
            &canonical_request_fingerprint(&start_request).unwrap(),
        );
        let mut running = vm("vm-1", 3);
        running.requested_power_state = RequestedPowerState::Running;
        let start_metadata = OperationRequestMetadata {
            legacy_generation: Some(DELAYED_START_GENERATION),
            ..test_metadata()
        };
        let error = store
            .accept_operation(&AcceptOperation {
                operation: &start_operation,
                request: &start_request,
                desired_vm: Some(&running),
                metadata: &start_metadata,
                idempotency_scope: "removal",
                idempotency_key: &IdempotencyKey::new("start").unwrap(),
                expected_vm_version: Some(version(2)),
            })
            .expect_err("the delayed lower-generation StartVm must be refused");
        assert!(
            matches!(
                error,
                StoreError::StaleGeneration {
                    kind: "vm",
                    ref id,
                    offered: DELAYED_START_GENERATION,
                    journaled: REMOVAL_STOP_GENERATION,
                } if id == "vm-1"
            ),
            "the refusal must come from Core's journaled-generation fence: {error:?}"
        );
        assert!(
            matches!(
                store.operation(&start_operation.id),
                Err(StoreError::NotFound { .. })
            ),
            "the stale delayed StartVm must not be journaled"
        );
        let live = store.get_vm(&VmId::new("vm-1").unwrap()).unwrap();
        assert_eq!(
            live.requested_power_state,
            RequestedPowerState::Stopped,
            "the delayed StartVm must not overwrite the removal StopVm's desired state"
        );
    }

    #[test]
    fn stale_acceptance_and_failed_event_roll_back_completely() {
        let (_directory, _path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        let key = IdempotencyKey::new("request-1").unwrap();
        let request_json = serde_json::json!({"action":"start"});
        let op = operation(
            "op-stale",
            &canonical_request_fingerprint(&request_json).unwrap(),
        );
        let mut desired = vm("vm-1", 3);
        desired.requested_power_state = RequestedPowerState::Running;
        let stale_metadata = test_metadata();
        let stale = AcceptOperation {
            operation: &op,
            request: &request_json,
            desired_vm: Some(&desired),
            metadata: &stale_metadata,
            idempotency_scope: "caller",
            idempotency_key: &key,
            expected_vm_version: Some(version(2)),
        };
        assert!(matches!(
            store.accept_operation(&stale),
            Err(StoreError::StaleVersion { .. })
        ));
        assert!(matches!(
            store.operation(&op.id),
            Err(StoreError::NotFound { .. })
        ));

        store.conn.execute_batch("CREATE TRIGGER reject_event BEFORE INSERT ON events BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
        let failed_op = operation(
            "op-failed",
            &canonical_request_fingerprint(&request_json).unwrap(),
        );
        let mut failed_desired = desired.clone();
        failed_desired.resource_version = version(2);
        let failed = AcceptOperation {
            operation: &failed_op,
            expected_vm_version: Some(version(1)),
            desired_vm: Some(&failed_desired),
            ..stale
        };
        assert!(store.accept_operation(&failed).is_err());
        assert!(matches!(
            store.operation(&failed_op.id),
            Err(StoreError::NotFound { .. })
        ));
        let mappings: i64 = store
            .conn
            .query_row("SELECT count(*) FROM idempotency_keys", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(mappings, 0);
        // Fault point 1 retry half: the rolled-back accept left nothing that
        // blocks the caller's retry — after the injected fault is gone, the
        // identical submission is accepted fresh (a crash before the accept
        // commit is invisible to the next attempt).
        store
            .conn
            .execute_batch("DROP TRIGGER reject_event")
            .unwrap();
        let accepted = store.accept_operation(&failed).unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.operation.status, OperationStatus::Accepted);
    }

    #[test]
    fn mismatched_request_fingerprint_is_rejected_without_writes() {
        let (_directory, _path, mut store) = new_store();
        let original = vm("vm-1", 1);
        store.create_vm(&original).unwrap();
        let mut desired = vm("vm-1", 2);
        desired.requested_power_state = RequestedPowerState::Running;
        let operation = operation("op-mismatch", "not-the-request-digest");
        let error = store
            .accept_operation(&AcceptOperation {
                operation: &operation,
                request: &serde_json::json!({"action":"start"}),
                desired_vm: Some(&desired),
                metadata: &test_metadata(),
                idempotency_scope: "caller",
                idempotency_key: &IdempotencyKey::new("key-mismatch").unwrap(),
                expected_vm_version: Some(version(1)),
            })
            .unwrap_err();
        assert!(matches!(error, StoreError::InvalidDomain(_)));
        assert_eq!(store.get_vm(&original.id).unwrap(), original);
        assert!(matches!(
            store.operation(&operation.id),
            Err(StoreError::NotFound { .. })
        ));
        for table in ["operations", "idempotency_keys", "events"] {
            let count: i64 = store
                .conn
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, 0, "unexpected row in {table}");
        }
    }

    #[test]
    fn corruption_empty_unknown_and_future_schema_fail_closed() {
        let directory = tempfile::tempdir().unwrap();
        for (name, bytes) in [
            ("corrupt.db", b"not sqlite".as_slice()),
            ("empty.db", b"".as_slice()),
        ] {
            let path = directory.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            assert!(CoreStore::open_existing(&path).is_err());
            assert_eq!(std::fs::read(path).unwrap(), bytes);
        }
        let (_owned, path, store) = new_store();
        store.conn.pragma_update(None, "user_version", 999).unwrap();
        drop(store);
        assert!(matches!(
            CoreStore::open_existing(&path),
            Err(StoreError::Schema(_))
        ));
    }

    #[test]
    fn missing_parent_and_existing_file_are_never_removed() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing/core.db");
        assert!(CoreStore::create_new(&missing).is_err());
        assert!(!missing.exists());
        let existing = directory.path().join("existing.db");
        std::fs::write(&existing, b"keep me").unwrap();
        assert!(matches!(
            CoreStore::create_new(&existing),
            Err(StoreError::AlreadyExists(_))
        ));
        assert_eq!(std::fs::read(existing).unwrap(), b"keep me");
    }

    #[test]
    fn migration_checksum_and_foreign_keys_are_enforced() {
        let (_directory, path, store) = new_store();
        assert!(store.conn.execute("INSERT INTO attachments (attachment_id,vm_id,kind,provider_ref,requested_state,observed_state,resource_version) VALUES ('bad','missing','network','n','attached','unknown',1)", []).is_err());
        store
            .conn
            .execute(
                "UPDATE schema_migrations SET checksum='tampered' WHERE version=1",
                [],
            )
            .unwrap();
        drop(store);
        assert!(matches!(
            CoreStore::open_existing(&path),
            Err(StoreError::Schema(_))
        ));
    }

    #[test]
    fn distinct_keys_cannot_accept_the_same_resource_version() {
        let (_directory, _path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        let first_key = IdempotencyKey::new("key-1").unwrap();
        let request_json = serde_json::json!({"action":"start"});
        let first_operation = operation(
            "op-1",
            &canonical_request_fingerprint(&request_json).unwrap(),
        );
        let mut desired = vm("vm-1", 2);
        desired.requested_power_state = RequestedPowerState::Running;
        let first_metadata = test_metadata();
        let first = AcceptOperation {
            operation: &first_operation,
            request: &request_json,
            desired_vm: Some(&desired),
            metadata: &first_metadata,
            idempotency_scope: "caller",
            idempotency_key: &first_key,
            expected_vm_version: Some(version(1)),
        };
        let accepted = store.accept_operation(&first).unwrap();
        assert_eq!(accepted.accepted_resource_version, version(2));

        let second_operation = operation(
            "op-2",
            &canonical_request_fingerprint(&request_json).unwrap(),
        );
        let second_key = IdempotencyKey::new("key-2").unwrap();
        let second = AcceptOperation {
            operation: &second_operation,
            idempotency_key: &second_key,
            ..first
        };
        assert!(matches!(
            store.accept_operation(&second),
            Err(StoreError::StaleVersion {
                expected: 1,
                actual: 2,
                ..
            })
        ));
        assert!(matches!(
            store.operation(&second_operation.id),
            Err(StoreError::NotFound { .. })
        ));
    }

    #[test]
    fn vm_deletion_is_a_tombstone_and_preserves_operation_history() {
        let (_directory, _path, mut store) = new_store();
        let vm_id = VmId::new("vm-1").unwrap();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        let key = IdempotencyKey::new("key-1").unwrap();
        let request_json = serde_json::json!({"action":"start"});
        let op = operation(
            "op-1",
            &canonical_request_fingerprint(&request_json).unwrap(),
        );
        let mut desired = vm("vm-1", 2);
        desired.requested_power_state = RequestedPowerState::Running;
        store
            .accept_operation(&AcceptOperation {
                operation: &op,
                request: &request_json,
                desired_vm: Some(&desired),
                metadata: &test_metadata(),
                idempotency_scope: "caller",
                idempotency_key: &key,
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        assert!(
            store.list_retained_deleted_vm_ids().unwrap().is_empty(),
            "a live VM is not retained-delete evidence"
        );
        store.delete_vm(&vm_id, version(2)).unwrap();
        assert!(matches!(
            store.get_vm(&vm_id),
            Err(StoreError::NotFound { .. })
        ));
        assert!(store.list_vms().unwrap().is_empty());
        assert_eq!(
            store.list_retained_deleted_vm_ids().unwrap(),
            vec!["vm-1".to_string()],
            "the tombstoned row must be exposed so startup does not treat its \
             retained runtime directory/volume backing as an orphan"
        );
        assert_eq!(store.operation(&op.id).unwrap().id, op.id);
    }

    #[test]
    fn schema_and_vm_column_tampering_fail_on_reopen() {
        let (_directory, path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        store
            .conn
            .execute(
                "UPDATE vms SET requested_power_state='running' WHERE vm_id='vm-1'",
                [],
            )
            .unwrap();
        drop(store);
        assert!(matches!(
            CoreStore::open_existing(&path),
            Err(StoreError::Integrity(_))
        ));

        let (_directory, path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        store
            .conn
            .execute(
                "UPDATE attachments SET provider_ref='tampered' WHERE attachment_id='disk-0'",
                [],
            )
            .unwrap();
        drop(store);
        assert!(matches!(
            CoreStore::open_existing(&path),
            Err(StoreError::Integrity(_))
        ));

        let (_directory, path, store) = new_store();
        store
            .conn
            .execute_batch(
                "DROP INDEX events_vm_id_idx; CREATE INDEX events_vm_id_idx ON events(kind);",
            )
            .unwrap();
        drop(store);
        assert!(matches!(
            CoreStore::open_existing(&path),
            Err(StoreError::Schema(_))
        ));
    }

    #[test]
    fn request_fingerprint_and_idempotency_tampering_fail_on_reopen() {
        fn accepted_store() -> (tempfile::TempDir, PathBuf, CoreStore) {
            let (directory, path, mut store) = new_store();
            store.create_vm(&vm("vm-1", 1)).unwrap();
            let request = serde_json::json!({"command":"start","expected_vm_version":1});
            let operation = operation("op-1", &canonical_request_fingerprint(&request).unwrap());
            let mut desired = vm("vm-1", 2);
            desired.requested_power_state = RequestedPowerState::Running;
            store
                .accept_operation(&AcceptOperation {
                    operation: &operation,
                    request: &request,
                    desired_vm: Some(&desired),
                    metadata: &test_metadata(),
                    idempotency_scope: "caller",
                    idempotency_key: &IdempotencyKey::new("key").unwrap(),
                    expected_vm_version: Some(version(1)),
                })
                .unwrap();
            (directory, path, store)
        }

        let (_directory, path, store) = accepted_store();
        store
            .conn
            .execute(
                "UPDATE operations SET request_fingerprint='tampered' WHERE operation_id='op-1'",
                [],
            )
            .unwrap();
        drop(store);
        assert!(matches!(
            CoreStore::open_existing(&path),
            Err(StoreError::Integrity(_))
        ));

        let (_directory, path, store) = accepted_store();
        store
            .conn
            .execute(
                "UPDATE idempotency_keys SET request_fingerprint='tampered' WHERE idempotency_key='key'",
                [],
            )
            .unwrap();
        drop(store);
        assert!(matches!(
            CoreStore::open_existing(&path),
            Err(StoreError::Integrity(_))
        ));
    }

    #[test]
    fn create_acceptance_atomically_persists_vm_request_and_journal() {
        let (_directory, path, mut store) = new_store();
        let definition = vm("vm-created", 1);
        let mut op = operation("op-create", "sha256:create");
        op.kind = OperationKind::CreateVm;
        op.subject = OperationSubject::Vm(definition.id.clone());
        let key = IdempotencyKey::new("create-1").unwrap();
        let request_json = serde_json::json!({"definition": definition});
        op.request_fingerprint = canonical_request_fingerprint(&request_json).unwrap();
        let accepted = store
            .accept_operation(&AcceptOperation {
                operation: &op,
                request: &request_json,
                desired_vm: Some(&definition),
                metadata: &test_metadata(),
                idempotency_scope: "caller",
                idempotency_key: &key,
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        assert_eq!(accepted.accepted_resource_version, version(1));
        assert_eq!(store.get_vm(&definition.id).unwrap(), definition);
        assert_eq!(store.operation_entry(&op.id).unwrap().request, request_json);
        drop(store);
        assert_eq!(
            CoreStore::open_existing(&path)
                .unwrap()
                .get_vm(&definition.id)
                .unwrap(),
            definition
        );
    }

    #[test]
    fn accepted_power_and_delete_desired_state_survive_restart() {
        let (_directory, path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        let mut desired = vm("vm-1", 2);
        desired.requested_power_state = RequestedPowerState::Running;
        let key = IdempotencyKey::new("start-1").unwrap();
        let request_json = serde_json::json!({"action":"start"});
        let start = operation(
            "op-start",
            &canonical_request_fingerprint(&request_json).unwrap(),
        );
        store
            .accept_operation(&AcceptOperation {
                operation: &start,
                request: &request_json,
                desired_vm: Some(&desired),
                metadata: &test_metadata(),
                idempotency_scope: "caller",
                idempotency_key: &key,
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        assert_eq!(store.get_vm(&desired.id).unwrap(), desired);

        let mut delete = operation("op-delete", "sha256:delete");
        delete.kind = OperationKind::DeleteVm;
        let delete_key = IdempotencyKey::new("delete-1").unwrap();
        let delete_json = serde_json::json!({"delete":true});
        delete.request_fingerprint = canonical_request_fingerprint(&delete_json).unwrap();
        store
            .accept_operation(&AcceptOperation {
                operation: &delete,
                request: &delete_json,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "caller",
                idempotency_key: &delete_key,
                expected_vm_version: Some(version(2)),
            })
            .unwrap();
        drop(store);
        let reopened = CoreStore::open_existing(&path).unwrap();
        assert!(matches!(
            reopened.get_vm(&desired.id),
            Err(StoreError::NotFound { .. })
        ));
        assert_eq!(
            reopened.operation(&delete.id).unwrap().kind,
            OperationKind::DeleteVm
        );
    }

    #[test]
    fn update_vm_acceptance_cas_replay_and_topology_preservation() {
        let (_directory, path, mut store) = new_store();
        let original = vm("vm-1", 1);
        store.create_vm(&original).unwrap();
        let storage_before = storage_attachment_rows(&store, "vm-1");
        let network_before: Vec<(String, String)> = {
            let mut statement = store
                .conn
                .prepare("SELECT attachment_id,provider_ref FROM attachments WHERE vm_id='vm-1' AND kind='network' ORDER BY attachment_id")
                .unwrap();
            statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .unwrap()
                .collect::<std::result::Result<Vec<_>, _>>()
                .unwrap()
        };

        let mut desired = vm("vm-1", 2);
        desired.compute = ComputeSpec::new(4, 2_147_483_648).unwrap();
        let request = serde_json::json!({
            "command": {"update_vm": {"definition": desired}},
            "expected_vm_version": 1,
        });
        let mut update = operation(
            "op-update",
            &canonical_request_fingerprint(&request).unwrap(),
        );
        update.kind = OperationKind::UpdateVm;
        update.subject = OperationSubject::Vm(desired.id.clone());
        let metadata = OperationRequestMetadata {
            legacy_generation: Some(5),
            ..test_metadata()
        };
        let key = IdempotencyKey::new("update-1").unwrap();
        let accepted = store
            .accept_operation(&AcceptOperation {
                operation: &update,
                request: &request,
                desired_vm: Some(&desired),
                metadata: &metadata,
                idempotency_scope: "caller",
                idempotency_key: &key,
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.accepted_resource_version, version(2));
        assert_eq!(store.get_vm(&desired.id).unwrap(), desired);
        assert_eq!(storage_attachment_rows(&store, "vm-1"), storage_before);
        assert_eq!(
            {
                let mut statement = store
                    .conn
                    .prepare("SELECT attachment_id,provider_ref FROM attachments WHERE vm_id='vm-1' AND kind='network' ORDER BY attachment_id")
                    .unwrap();
                statement
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })
                    .unwrap()
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap()
            },
            network_before
        );
        // UpdateVm does not modify attachment rows: their versions stay at
        // the create-time value while the VM desired definition advances.
        let storage_version: i64 = store
            .conn
            .query_row(
                "SELECT resource_version FROM attachments WHERE vm_id='vm-1' AND attachment_id='disk-0'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(storage_version, 1);

        // Exact idempotent replay returns the same accepted operation.
        let replay = store
            .accept_operation(&AcceptOperation {
                operation: &operation("ignored", &canonical_request_fingerprint(&request).unwrap()),
                request: &request,
                desired_vm: Some(&desired),
                metadata: &metadata,
                idempotency_scope: "caller",
                idempotency_key: &key,
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id.as_str(), "op-update");

        // A stale CAS for a new operation leaves desired state untouched.
        let mut stale_desired = vm("vm-1", 2);
        stale_desired.compute = ComputeSpec::new(1, 512).unwrap();
        let stale_request = serde_json::json!({
            "command": {"update_vm": {"definition": stale_desired}},
            "expected_vm_version": 1,
        });
        let stale_operation = operation(
            "op-update-stale",
            &canonical_request_fingerprint(&stale_request).unwrap(),
        );
        let stale_operation = Operation {
            kind: OperationKind::UpdateVm,
            subject: OperationSubject::Vm(stale_desired.id.clone()),
            ..stale_operation
        };
        let stale_error = store
            .accept_operation(&AcceptOperation {
                operation: &stale_operation,
                request: &stale_request,
                desired_vm: Some(&stale_desired),
                metadata: &metadata,
                idempotency_scope: "caller",
                idempotency_key: &IdempotencyKey::new("update-stale").unwrap(),
                expected_vm_version: Some(version(1)),
            })
            .unwrap_err();
        assert!(
            matches!(
                stale_error,
                StoreError::StaleVersion {
                    kind: "vm",
                    expected: 1,
                    actual: 2,
                    ..
                }
            ),
            "unexpected error: {stale_error:?}"
        );
        assert_eq!(store.get_vm(&desired.id).unwrap(), desired);
        assert!(store
            .operation(&OperationId::new("op-update-stale").unwrap())
            .is_err());

        // Older legacy generation is refused by the journal high-water fence.
        let mut late_desired = desired.clone();
        late_desired.resource_version = version(3);
        late_desired.compute = ComputeSpec::new(1, 512).unwrap();
        let late_request = serde_json::json!({
            "command": {"update_vm": {"definition": late_desired}},
            "expected_vm_version": 2,
        });
        let late_operation = Operation {
            kind: OperationKind::UpdateVm,
            subject: OperationSubject::Vm(late_desired.id.clone()),
            ..operation(
                "op-update-late",
                &canonical_request_fingerprint(&late_request).unwrap(),
            )
        };
        let late_metadata = OperationRequestMetadata {
            legacy_generation: Some(4),
            ..test_metadata()
        };
        let generation_error = store
            .accept_operation(&AcceptOperation {
                operation: &late_operation,
                request: &late_request,
                desired_vm: Some(&late_desired),
                metadata: &late_metadata,
                idempotency_scope: "caller",
                idempotency_key: &IdempotencyKey::new("update-late").unwrap(),
                expected_vm_version: Some(version(2)),
            })
            .unwrap_err();
        assert!(
            matches!(
                generation_error,
                StoreError::StaleGeneration {
                    kind: "vm",
                    offered: 4,
                    journaled: 5,
                    ..
                }
            ),
            "unexpected error: {generation_error:?}"
        );
        assert_eq!(store.get_vm(&desired.id).unwrap(), desired);

        // Accepted update survives reopen.
        drop(store);
        let reopened = CoreStore::open_existing(&path).unwrap();
        assert_eq!(reopened.get_vm(&desired.id).unwrap(), desired);
    }

    fn accept_update_vm(
        store: &mut CoreStore,
        desired: &VmDefinition,
        request: &serde_json::Value,
        operation_id: &str,
        key: &str,
        expected: u64,
    ) -> Result<AcceptedOperation> {
        let operation = Operation {
            kind: OperationKind::UpdateVm,
            subject: OperationSubject::Vm(desired.id.clone()),
            ..operation(
                operation_id,
                &canonical_request_fingerprint(request).unwrap(),
            )
        };
        store.accept_operation(&AcceptOperation {
            operation: &operation,
            request,
            desired_vm: Some(desired),
            metadata: &test_metadata(),
            idempotency_scope: "metadata-test",
            idempotency_key: &IdempotencyKey::new(key).unwrap(),
            expected_vm_version: Some(version(expected)),
        })
    }

    #[test]
    fn update_vm_metadata_effect_event_persists_and_replays_after_reopen() {
        let (directory, path, mut store) = new_store();
        let original = vm("vm-1", 1);
        store.create_vm(&original).unwrap();

        let mut metadata = vm("vm-1", 2);
        metadata.display_name = Some("Web 01".to_owned());
        metadata.description = Some("customer web tier".to_owned());
        metadata.labels.insert("env".to_owned(), "prod".to_owned());
        let request = serde_json::json!({
            "command": {"update_vm": {"definition": metadata}},
            "expected_vm_version": 1,
        });
        let accepted = accept_update_vm(
            &mut store,
            &metadata,
            &request,
            "op-metadata",
            "metadata-key",
            1,
        )
        .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        let entry = store
            .operation_entry(&OperationId::new("op-metadata").unwrap())
            .unwrap();
        assert_eq!(entry.update_vm_effect, Some(UpdateVmEffect::MetadataOnly));
        let event_payload: String = store
            .conn
            .query_row(
                "SELECT payload_json FROM events WHERE operation_id='op-metadata' AND kind='operation.update_vm_effect'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(event_payload, r#"{"effect":"metadata_only"}"#);

        let replay = accept_update_vm(
            &mut store,
            &metadata,
            &request,
            "op-metadata-replay",
            "metadata-key",
            1,
        )
        .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id.as_str(), "op-metadata");

        drop(store);
        let mut reopened = CoreStore::open_existing(&path).unwrap();
        let reopened_entry = reopened
            .operation_entry(&OperationId::new("op-metadata").unwrap())
            .unwrap();
        assert_eq!(
            reopened_entry.update_vm_effect,
            Some(UpdateVmEffect::MetadataOnly)
        );
        assert_eq!(reopened.get_vm(&metadata.id).unwrap(), metadata);
        let replay_after_reopen = accept_update_vm(
            &mut reopened,
            &metadata,
            &request,
            "op-metadata-replay-2",
            "metadata-key",
            1,
        )
        .unwrap();
        assert_eq!(replay_after_reopen.disposition, Acceptance::Replay);

        let mut compute = metadata.clone();
        compute.resource_version = version(3);
        compute.compute = ComputeSpec::new(4, 2_147_483_648).unwrap();
        let compute_request = serde_json::json!({
            "command": {"update_vm": {"definition": compute}},
            "expected_vm_version": 2,
        });
        accept_update_vm(
            &mut reopened,
            &compute,
            &compute_request,
            "op-compute",
            "compute-key",
            2,
        )
        .unwrap();
        assert_eq!(
            reopened
                .operation_entry(&OperationId::new("op-compute").unwrap())
                .unwrap()
                .update_vm_effect,
            Some(UpdateVmEffect::ComputeChanged)
        );
        drop(reopened);
        drop(directory);
    }

    #[test]
    fn update_vm_unchanged_metadata_and_compute_is_metadata_only() {
        let (_directory, _path, mut store) = new_store();
        let original = vm("vm-1", 1);
        store.create_vm(&original).unwrap();

        // Complete no-op: neither compute nor operator metadata differs from
        // the stored definition. It must still classify as metadata_only so
        // runtime convergence never touches the VMM/adapter.
        let mut unchanged = original.clone();
        unchanged.resource_version = version(2);
        let request = serde_json::json!({
            "command": {"update_vm": {"definition": unchanged}},
            "expected_vm_version": 1,
        });
        let accepted = accept_update_vm(
            &mut store,
            &unchanged,
            &request,
            "op-noop-update",
            "noop-update-key",
            1,
        )
        .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        let entry = store
            .operation_entry(&OperationId::new("op-noop-update").unwrap())
            .unwrap();
        assert_eq!(entry.update_vm_effect, Some(UpdateVmEffect::MetadataOnly));
        let event_payload: String = store
            .conn
            .query_row(
                "SELECT payload_json FROM events WHERE operation_id='op-noop-update' AND kind='operation.update_vm_effect'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(event_payload, r#"{"effect":"metadata_only"}"#);
        assert_eq!(store.get_vm(&original.id).unwrap(), unchanged);
    }

    #[test]
    fn pre_b2_update_vm_without_effect_event_falls_back_and_replays() {
        let (directory, path, mut store) = new_store();
        let original = vm("vm-1", 1);
        store.create_vm(&original).unwrap();
        let mut desired = vm("vm-1", 2);
        desired.compute = ComputeSpec::new(4, 2_147_483_648).unwrap();
        let definition_json = serde_json::to_value(&desired).unwrap();
        let definition_object = definition_json.as_object().unwrap();
        for key in ["display_name", "description", "labels"] {
            assert!(!definition_object.contains_key(key), "{key}");
        }
        let request = serde_json::json!({
            "command": {"update_vm": {"definition": definition_json}},
            "expected_vm_version": 1,
        });
        let stored_request = canonical_json(&request).unwrap();
        assert!(!stored_request.contains("display_name"));
        assert!(!stored_request.contains("description"));
        assert!(!stored_request.contains("labels"));
        assert!(!stored_request.contains("effect"));

        accept_update_vm(
            &mut store,
            &desired,
            &request,
            "op-legacy-update",
            "legacy-key",
            1,
        )
        .unwrap();
        // Simulate a pre-B2 journal row: no effect event exists at all.
        store
            .conn
            .execute(
                "DELETE FROM events WHERE operation_id='op-legacy-update' AND kind='operation.update_vm_effect'",
                [],
            )
            .unwrap();
        let entry = store
            .operation_entry(&OperationId::new("op-legacy-update").unwrap())
            .unwrap();
        assert_eq!(entry.update_vm_effect, None);
        let stored: String = store
            .conn
            .query_row(
                "SELECT request_json FROM operations WHERE operation_id='op-legacy-update'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored, stored_request);

        drop(store);
        let mut reopened = CoreStore::open_existing(&path).unwrap();
        assert_eq!(
            reopened
                .operation_entry(&OperationId::new("op-legacy-update").unwrap())
                .unwrap()
                .update_vm_effect,
            None
        );
        let replay = accept_update_vm(
            &mut reopened,
            &desired,
            &request,
            "op-legacy-replay",
            "legacy-key",
            1,
        )
        .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id.as_str(), "op-legacy-update");
        assert_eq!(
            reopened
                .operation_entry(&OperationId::new("op-legacy-update").unwrap())
                .unwrap()
                .update_vm_effect,
            None
        );
        drop(reopened);
        drop(directory);
    }

    #[test]
    fn malformed_or_inconsistent_update_vm_effect_classification_fails_closed() {
        for mutation in [
            "UPDATE events SET payload_json='{\"effect\":\"bogus\"}' WHERE kind='operation.update_vm_effect'",
            "UPDATE events SET payload_json='{\"effect\":\"metadata_only\",\"extra\":true}' WHERE kind='operation.update_vm_effect'",
            "UPDATE events SET vm_id='vm-2' WHERE kind='operation.update_vm_effect'",
            "UPDATE events SET vm_id=NULL WHERE kind='operation.update_vm_effect'",
            "UPDATE events SET kind='operation.accepted' WHERE kind='operation.update_vm_effect'",
        ] {
            let (_directory, _path, mut store) = new_store();
            let original = vm("vm-1", 1);
            store.create_vm(&original).unwrap();
            store.create_vm(&vm("vm-2", 1)).unwrap();
            let mut metadata = vm("vm-1", 2);
            metadata.display_name = Some("Web 01".to_owned());
            let request = serde_json::json!({
                "command": {"update_vm": {"definition": metadata}},
                "expected_vm_version": 1,
            });
            accept_update_vm(
                &mut store,
                &metadata,
                &request,
                "op-bad-effect",
                "bad-effect-key",
                1,
            )
            .unwrap();
            store.conn.execute_batch(mutation).unwrap();
            if mutation.contains("operation.accepted") {
                // Renaming the row to a different event kind means the
                // UpdateVm now has no classification: legacy fallback.
                assert_eq!(
                    store
                        .operation_entry(&OperationId::new("op-bad-effect").unwrap())
                        .unwrap()
                        .update_vm_effect,
                    None
                );
            } else {
                assert!(
                    matches!(
                        store.operation_entry(&OperationId::new("op-bad-effect").unwrap()),
                        Err(StoreError::Integrity(_))
                    ),
                    "mutation {mutation:?} must fail closed"
                );
            }
        }

        // A duplicate classification event is integrity corruption.
        let (_directory, _path, mut store) = new_store();
        let original = vm("vm-1", 1);
        store.create_vm(&original).unwrap();
        let mut metadata = vm("vm-1", 2);
        metadata.display_name = Some("Web 01".to_owned());
        let request = serde_json::json!({
            "command": {"update_vm": {"definition": metadata}},
            "expected_vm_version": 1,
        });
        accept_update_vm(
            &mut store,
            &metadata,
            &request,
            "op-dup-effect",
            "dup-effect-key",
            1,
        )
        .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) VALUES ('op-dup-effect:extra',999,'op-dup-effect','vm-1','operation.update_vm_effect','{\"effect\":\"metadata_only\"}')",
                [],
            )
            .unwrap();
        assert!(matches!(
            store.operation_entry(&OperationId::new("op-dup-effect").unwrap()),
            Err(StoreError::Integrity(_))
        ));

        // An effect event attached to a non-UpdateVm operation is corruption.
        let (_directory, _path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        let mut desired = vm("vm-1", 2);
        desired.requested_power_state = RequestedPowerState::Running;
        let start_request = serde_json::json!({"command":"start"});
        let mut start = operation(
            "op-start-effect",
            &canonical_request_fingerprint(&start_request).unwrap(),
        );
        start.kind = OperationKind::StartVm;
        store
            .accept_operation(&AcceptOperation {
                operation: &start,
                request: &start_request,
                desired_vm: Some(&desired),
                metadata: &test_metadata(),
                idempotency_scope: "metadata-test",
                idempotency_key: &IdempotencyKey::new("start-effect-key").unwrap(),
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) VALUES ('op-start-effect:bad-effect',999,'op-start-effect','vm-1','operation.update_vm_effect','{\"effect\":\"metadata_only\"}')",
                [],
            )
            .unwrap();
        assert!(matches!(
            store.operation_entry(&OperationId::new("op-start-effect").unwrap()),
            Err(StoreError::Integrity(_))
        ));
    }

    #[test]
    fn attach_and_detach_reconcile_the_attachment_projection() {
        let (_directory, _path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();

        let attachment = StorageAttachmentRef {
            attachment_id: "disk-1".to_owned(),
            storage_ref: "volume-2".to_owned(),
            read_only: false,
            size_bytes: None,
            seed_from: None,
            backend_class: None,
            nfs_mount_path: None,
            nfs_fsid: None,
            image_type: None,
            migratable: None,
            direct: None,
            locator: None,
        };

        // Attach: the accepted desired state carries the next topology.
        let mut attached = vm("vm-1", 2);
        attached.storage.push(attachment.clone());
        let attach_request = serde_json::json!({
            "command": {
                "command": "attach_volume",
                "vm_id": "vm-1",
                "attachment": attachment
            },
            "expected_vm_version": 1
        });
        let mut attach = operation(
            "op-attach",
            &canonical_request_fingerprint(&attach_request).unwrap(),
        );
        attach.kind = OperationKind::AttachVolume;
        let attach_key = IdempotencyKey::new("attach-1").unwrap();
        store
            .accept_operation(&AcceptOperation {
                operation: &attach,
                request: &attach_request,
                desired_vm: Some(&attached),
                metadata: &test_metadata(),
                idempotency_scope: "caller",
                idempotency_key: &attach_key,
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        assert_eq!(store.get_vm(&attached.id).unwrap(), attached);
        assert_eq!(
            storage_attachment_rows(&store, "vm-1"),
            vec![
                ("disk-0".to_owned(), "volume-1".to_owned()),
                ("disk-1".to_owned(), "volume-2".to_owned()),
            ],
            "attach must insert the new storage attachment row"
        );

        // Detach: the accepted desire drops the original disk.
        let mut detached = vm("vm-1", 3);
        detached.storage.clear();
        detached.storage.push(attachment);
        let detach_request = serde_json::json!({"command":"detach"});
        let mut detach = operation(
            "op-detach",
            &canonical_request_fingerprint(&detach_request).unwrap(),
        );
        detach.kind = OperationKind::DetachVolume;
        let detach_key = IdempotencyKey::new("detach-1").unwrap();
        store
            .accept_operation(&AcceptOperation {
                operation: &detach,
                request: &detach_request,
                desired_vm: Some(&detached),
                metadata: &test_metadata(),
                idempotency_scope: "caller",
                idempotency_key: &detach_key,
                expected_vm_version: Some(version(2)),
            })
            .unwrap();
        assert_eq!(store.get_vm(&detached.id).unwrap(), detached);
        assert_eq!(
            storage_attachment_rows(&store, "vm-1"),
            vec![("disk-1".to_owned(), "volume-2".to_owned())],
            "detach must delete the removed storage attachment row"
        );
    }

    fn storage_attachment_rows(store: &CoreStore, vm_id: &str) -> Vec<(String, String)> {
        let mut statement = store
            .conn
            .prepare(
                "SELECT attachment_id,provider_ref FROM attachments WHERE vm_id=?1 AND kind='storage' ORDER BY attachment_id",
            )
            .unwrap();
        statement
            .query_map([vm_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap()
    }

    #[test]
    fn attachment_ids_are_scoped_per_vm_and_duplicates_are_rejected() {
        let (_directory, _path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        store.create_vm(&vm("vm-2", 1)).unwrap();
        let mut duplicate = vm("vm-3", 1);
        duplicate.networks[0].attachment_id = duplicate.storage[0].attachment_id.clone();
        assert!(matches!(
            store.create_vm(&duplicate),
            Err(StoreError::InvalidDomain(_))
        ));
    }

    #[test]
    fn terminal_outcomes_are_canonical_typed_and_single_assignment() {
        let (_directory, path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        let mut desired = vm("vm-1", 2);
        desired.requested_power_state = RequestedPowerState::Running;
        let key = IdempotencyKey::new("start-1").unwrap();
        let request_json = serde_json::json!({"z":1,"a":{"y":2,"b":3}});
        let op = operation(
            "op-1",
            &canonical_request_fingerprint(&request_json).unwrap(),
        );
        store
            .accept_operation(&AcceptOperation {
                operation: &op,
                request: &request_json,
                desired_vm: Some(&desired),
                metadata: &test_metadata(),
                idempotency_scope: "caller",
                idempotency_key: &key,
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        store.claim_operation(&op.id, "attempt-1").unwrap();
        assert_eq!(
            store
                .claim_operation(&op.id, "attempt-1")
                .unwrap()
                .entry
                .operation
                .attempt_count,
            1
        );
        assert!(matches!(
            store.claim_operation(&op.id, "attempt-2"),
            Err(StoreError::Conflict { .. })
        ));
        let result = serde_json::json!({"z":true,"a":1});
        assert!(matches!(
            store.persist_terminal_operation(
                &op.id,
                "attempt-2",
                OperationStatus::Succeeded,
                Some(&result),
                None,
            ),
            Err(StoreError::Conflict { .. })
        ));
        let entry = store
            .persist_terminal_operation(
                &op.id,
                "attempt-1",
                OperationStatus::Succeeded,
                Some(&result),
                None,
            )
            .unwrap();
        assert_eq!(entry.disposition, CompletionDisposition::Applied);
        assert_eq!(entry.entry.result, Some(result));
        assert_eq!(
            store
                .persist_terminal_operation(
                    &op.id,
                    "attempt-1",
                    OperationStatus::Succeeded,
                    entry.entry.result.as_ref(),
                    None,
                )
                .unwrap()
                .disposition,
            CompletionDisposition::Replay
        );
        let event_kinds: String = store
            .conn
            .query_row(
                "SELECT group_concat(kind, ',') FROM events WHERE operation_id=?1 ORDER BY sequence",
                [op.id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            event_kinds,
            "operation.accepted,operation.running,operation.succeeded"
        );
        assert!(matches!(
            store.persist_terminal_operation(
                &op.id,
                "attempt-1",
                OperationStatus::Failed,
                None,
                Some(&serde_json::json!({"message":"late"})),
            ),
            Err(StoreError::Conflict { .. })
        ));
        drop(store);
        assert_eq!(
            CoreStore::open_existing(&path)
                .unwrap()
                .operation(&op.id)
                .unwrap()
                .status,
            OperationStatus::Succeeded
        );
    }

    #[test]
    fn recovery_assessment_cas_serializes_concurrent_writers_and_replays_canonical_json() {
        let (_directory, path, store, id) = running_recovery_store("op-recovery-cas");
        drop(store);
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let mut writers = Vec::new();
        for proof in ["first", "second"] {
            let path = path.clone();
            let id = id.clone();
            let barrier = barrier.clone();
            writers.push(std::thread::spawn(move || {
                let mut store = CoreStore::open_existing(&path).unwrap();
                barrier.wait();
                store.record_recovery_assessment(
                    &id,
                    "attempt-recovery",
                    0,
                    RecoveryClassification::AmbiguousPreserve,
                    RecoveryDisposition::Quarantined,
                    &serde_json::json!({"proof": proof}),
                )
            }));
        }
        barrier.wait();
        let outcomes = writers
            .into_iter()
            .map(|writer| writer.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            outcomes
                .iter()
                .filter(|outcome| matches!(outcome, Ok(record) if record.disposition == AssessmentDisposition::Applied))
                .count(),
            1
        );
        assert_eq!(
            outcomes
                .iter()
                .filter(|outcome| matches!(
                    outcome,
                    Err(StoreError::Conflict {
                        kind: "recovery assessment",
                        ..
                    })
                ))
                .count(),
            1
        );

        let mut store = CoreStore::open_existing(&path).unwrap();
        let applied = outcomes.into_iter().find_map(Result::ok).unwrap();
        let reordered = match applied.record.evidence["proof"].as_str().unwrap() {
            "first" => serde_json::json!({"z": 1, "proof": "first"}),
            _ => serde_json::json!({"z": 1, "proof": "second"}),
        };
        let appended = store
            .record_recovery_assessment(
                &id,
                "attempt-recovery",
                1,
                RecoveryClassification::AmbiguousPreserve,
                RecoveryDisposition::Quarantined,
                &reordered,
            )
            .unwrap();
        let replay = store
            .record_recovery_assessment(
                &id,
                "attempt-recovery",
                0,
                RecoveryClassification::AmbiguousPreserve,
                RecoveryDisposition::Quarantined,
                &serde_json::json!({"proof": reordered["proof"], "z": 1}),
            )
            .unwrap();
        assert_eq!(appended.disposition, AssessmentDisposition::Applied);
        assert_eq!(replay.disposition, AssessmentDisposition::Replay);
        assert_eq!(replay.record.revision, 2);
    }

    #[test]
    fn recovery_evidence_limit_counts_exact_utf8_bytes() {
        let (_directory, _path, mut store, id) = running_recovery_store("op-recovery-boundary");
        let exact = serde_json::json!({"x": "é".repeat((MAX_RECOVERY_EVIDENCE_BYTES - 8) / 2)});
        assert_eq!(canonical_json(&exact).unwrap().len(), 16 * 1024);
        assert!(store
            .record_recovery_assessment(
                &id,
                "attempt-recovery",
                0,
                RecoveryClassification::AmbiguousPreserve,
                RecoveryDisposition::Quarantined,
                &exact,
            )
            .is_ok());
        let oversized =
            serde_json::json!({"x": "é".repeat((MAX_RECOVERY_EVIDENCE_BYTES - 8) / 2 + 1)});
        assert!(matches!(
            store.record_recovery_assessment(
                &id,
                "attempt-recovery",
                1,
                RecoveryClassification::AmbiguousPreserve,
                RecoveryDisposition::Quarantined,
                &oversized,
            ),
            Err(StoreError::InvalidDomain(message)) if message.contains("16 KiB")
        ));
    }

    #[test]
    fn recovery_assessment_and_event_commit_atomically() {
        let (_directory, _path, mut store, id) = running_recovery_store("op-recovery-atomic");
        store
            .conn
            .execute_batch(
                "CREATE TEMP TRIGGER fail_recovery_event BEFORE INSERT ON events
             WHEN NEW.kind='operation.recovery_assessed'
             BEGIN SELECT RAISE(ABORT, 'injected recovery event failure'); END;",
            )
            .unwrap();
        assert!(store
            .record_recovery_assessment(
                &id,
                "attempt-recovery",
                0,
                RecoveryClassification::AmbiguousPreserve,
                RecoveryDisposition::Quarantined,
                &serde_json::json!({"proof":"rollback"}),
            )
            .is_err());
        let assessments: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM operation_recovery_assessments",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let events: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM events WHERE kind='operation.recovery_assessed'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!((assessments, events), (0, 0));
    }

    #[test]
    fn terminal_persistence_and_event_commit_atomically() {
        // Fault point 5 (store view): the terminal status UPDATE and the
        // terminal event INSERT commit as ONE transaction. A crash between
        // them is unrepresentable — an aborted event insert rolls the
        // status update back entirely, leaving the claim fence intact so
        // the identical finish retries to completion.
        let (_directory, _path, mut store, id) = running_recovery_store("op-terminal-atomic");
        store
            .conn
            .execute_batch(
                "CREATE TEMP TRIGGER fail_terminal_event BEFORE INSERT ON events
             WHEN NEW.kind='operation.succeeded'
             BEGIN SELECT RAISE(ABORT, 'injected terminal event failure'); END;",
            )
            .unwrap();
        assert!(store
            .persist_terminal_operation(
                &id,
                "attempt-recovery",
                OperationStatus::Succeeded,
                Some(&serde_json::json!({"ok":true})),
                None,
            )
            .is_err());
        let (status, token, completed): (String, Option<String>, Option<String>) = store
            .conn
            .query_row(
                "SELECT status, active_attempt_token, completed_attempt_token FROM operations WHERE operation_id=?1",
                params![id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            (status.as_str(), token.as_deref(), completed),
            ("running", Some("attempt-recovery"), None),
            "the aborted terminal event must roll the status update back completely"
        );
        let events: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM events WHERE kind='operation.succeeded'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(events, 0);
        // No partial state blocks the retry: the identical finish applies
        // once the injected fault is gone.
        store
            .conn
            .execute_batch("DROP TRIGGER fail_terminal_event")
            .unwrap();
        let completed = store
            .persist_terminal_operation(
                &id,
                "attempt-recovery",
                OperationStatus::Succeeded,
                Some(&serde_json::json!({"ok":true})),
                None,
            )
            .unwrap();
        assert_eq!(completed.disposition, CompletionDisposition::Applied);
        assert_eq!(completed.entry.operation.status, OperationStatus::Succeeded);
    }

    #[test]
    fn recovery_revision_beyond_sqlite_range_is_rejected_without_partial_write() {
        let (_directory, _path, mut store, id) = running_recovery_store("op-recovery-overflow");
        let evidence = canonical_json(&serde_json::json!({"seed":true})).unwrap();
        let fingerprint = hex::encode(Sha256::digest(evidence.as_bytes()));
        store.conn.execute(
            "INSERT INTO operation_recovery_assessments (operation_id,revision,active_attempt_token,classification,disposition,evidence_fingerprint,evidence_json) VALUES (?1,?2,'attempt-recovery','ambiguous_preserve','quarantined',?3,?4)",
            params![id.as_str(), i64::MAX, fingerprint, evidence],
        ).unwrap();
        assert!(matches!(
            store.record_recovery_assessment(
                &id,
                "attempt-recovery",
                i64::MAX as u64,
                RecoveryClassification::AmbiguousPreserve,
                RecoveryDisposition::Quarantined,
                &serde_json::json!({"next":true}),
            ),
            Err(StoreError::InvalidDomain(message)) if message.contains("SQLite range")
        ));
        let count: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM operation_recovery_assessments",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn resolution_writes_its_recovery_event_and_the_store_reopens() {
        // Run-10 regression: `resolve_interrupted_operation` wrote the
        // resolution assessment without its `operation.recovery_assessed`
        // event, so the one-to-one load-time check made every subsequent
        // open fail — an operator resolution bricked the node's agent
        // (crash loop at startup).
        let (_directory, path, mut store, id) = running_recovery_store("op-resolution-event");
        store
            .classify_running_operations_interrupted(
                &serde_json::json!({"source":"restart-classification"}),
            )
            .unwrap();
        store
            .resolve_interrupted_operation(
                &id,
                OperationStatus::Failed,
                Some(&serde_json::json!({"code":"OPERATOR_RESOLUTION","note":"stalled"})),
                &serde_json::json!({"source":"operator-resolution","note":"stalled"}),
            )
            .unwrap();
        // Assessment revisions: 1 = restart-interruption marker,
        // 2 = the operator resolution. Both must carry events.
        let (assessments, events): (i64, i64) = store
            .conn
            .query_row(
                "SELECT (SELECT count(*) FROM operation_recovery_assessments),
                        (SELECT count(*) FROM events WHERE kind='operation.recovery_assessed')",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((assessments, events), (2, 2));
        // The resolution event correlates with its assessment revision:
        // same id scheme, same canonical payload the other writers record.
        let (fingerprint, classification, disposition): (String, String, String) = store
            .conn
            .query_row(
                "SELECT evidence_fingerprint,classification,disposition
                 FROM operation_recovery_assessments WHERE revision=2",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        let payload: serde_json::Value = store
            .conn
            .query_row(
                "SELECT payload_json FROM events WHERE event_id=?1",
                params![format!("{}:recovery-assessed:2", id.as_str())],
                |row| {
                    let payload: String = row.get(0)?;
                    Ok(serde_json::from_str(&payload).unwrap())
                },
            )
            .unwrap();
        assert_eq!(
            payload,
            serde_json::json!({
                "revision": 2,
                "classification": classification,
                "disposition": disposition,
                "evidence_fingerprint": fingerprint,
            })
        );
        // THE regression: the resolved store must reopen cleanly (this is
        // the agent's startup path).
        drop(store);
        CoreStore::open_existing(&path).unwrap();
    }

    #[test]
    fn migration_backfills_missing_resolution_recovery_events() {
        // The pre-fix shape on a version-5 schema: an operation resolved by
        // `resolve_interrupted_operation` whose resolution assessment lacks
        // its `operation.recovery_assessed` event — the exact writes the
        // pre-fix code made (assessment + terminal status + terminal event,
        // no recovery event), so the event sequence stays contiguous and
        // only the one-to-one correspondence is broken. Migration 0006 must
        // deterministically restore the missing event and leave the store
        // openable.
        let (_directory, path, mut store, id) = running_recovery_store("op-backfill-repair");
        store
            .classify_running_operations_interrupted(
                &serde_json::json!({"source":"restart-classification"}),
            )
            .unwrap();
        drop(store);
        {
            let conn = Connection::open(&path).unwrap();
            // Replicate the PRE-FIX resolve_interrupted_operation writes.
            let evidence = canonical_json(
                &serde_json::json!({"source":"operator-resolution","note":"prefix"}),
            )
            .unwrap();
            let fingerprint = hex::encode(Sha256::digest(evidence.as_bytes()));
            conn.execute(
                "INSERT INTO operation_recovery_assessments (operation_id,revision,active_attempt_token,classification,disposition,evidence_fingerprint,evidence_json) VALUES (?1,2,'attempt-recovery','exited_owned','exited_pending_policy',?2,?3)",
                params![id.as_str(), fingerprint, evidence],
            )
            .unwrap();
            conn.execute(
                "UPDATE operations SET status='failed',result_json=NULL,error_json=?1,completed_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),active_attempt_token=NULL,completed_attempt_token='attempt-recovery' WHERE operation_id=?2 AND status='running' AND active_attempt_token='attempt-recovery'",
                params![
                    canonical_json(&serde_json::json!({"code":"OPERATOR_RESOLUTION","note":"prefix"})).unwrap(),
                    id.as_str()
                ],
            )
            .unwrap();
            // Self-enforcing replication: the fenced terminal transition
            // must have taken exactly the one row (same fence the real
            // resolve uses), or the fixture is not the pre-fix shape.
            let terminal_rows: i64 = conn
                .query_row(
                    "SELECT count(*) FROM operations WHERE operation_id=?1 AND status='failed' AND active_attempt_token IS NULL AND completed_attempt_token='attempt-recovery'",
                    params![id.as_str()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(
                terminal_rows, 1,
                "the fixture must terminal-persist the operation"
            );
            assert_eq!(
                conn.execute(
                    "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) VALUES (?1,(SELECT coalesce(max(sequence),0)+1 FROM events),?2,(SELECT vm_id FROM operations WHERE operation_id=?2),'operation.failed',?3)",
                    params![
                        format!("{}:terminal", id.as_str()),
                        id.as_str(),
                        canonical_json(&serde_json::json!({"status":"failed"})).unwrap(),
                    ],
                )
                .unwrap(),
                1
            );
            // The pre-fix corruption: one more assessment than events.
            let (assessments, events): (i64, i64) = conn
                .query_row(
                    "SELECT (SELECT count(*) FROM operation_recovery_assessments),
                            (SELECT count(*) FROM events WHERE kind='operation.recovery_assessed')",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!((assessments, events), (2, 1));
        }
        // Rewind the schema to version 5 so migrations 0006/0007 are pending.
        rewind_to_version_five(&path);
        let repaired = CoreStore::open_existing(&path)
            .expect("the backfill migration must repair the pre-fix store");
        // The backfilled event carries exactly the payload the writer
        // would have recorded — derived from the assessment row, not
        // guessed.
        let (event_id, payload): (String, String) = repaired
            .conn
            .query_row(
                "SELECT event_id,payload_json FROM events WHERE event_id=?1",
                params![format!("{}:recovery-assessed:2", id.as_str())],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(event_id, format!("{}:recovery-assessed:2", id.as_str()));
        let (fingerprint, classification, disposition): (String, String, String) = repaired
            .conn
            .query_row(
                "SELECT evidence_fingerprint,classification,disposition
                 FROM operation_recovery_assessments WHERE revision=2",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        let value: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "revision": 2,
                "classification": classification,
                "disposition": disposition,
                "evidence_fingerprint": fingerprint,
            })
        );
        // And the repaired store reopens cleanly (idempotent second open).
        drop(repaired);
        CoreStore::open_existing(&path).unwrap();
    }

    #[test]
    fn migration_backfill_is_a_no_op_for_healthy_stores() {
        // A version-5 store whose assessments all carry their events must
        // upgrade through migration 0006 without synthesizing anything.
        let (_directory, path, mut store, id) = running_recovery_store("op-backfill-noop");
        store
            .classify_running_operations_interrupted(
                &serde_json::json!({"source":"restart-classification"}),
            )
            .unwrap();
        drop(store);
        rewind_to_version_five(&path);
        let upgraded = CoreStore::open_existing(&path).unwrap();
        let (assessments, events): (i64, i64) = upgraded
            .conn
            .query_row(
                "SELECT (SELECT count(*) FROM operation_recovery_assessments),
                        (SELECT count(*) FROM events WHERE kind='operation.recovery_assessed')",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            (assessments, events),
            (1, 1),
            "no spurious events for a healthy store"
        );
        let id_count: i64 = upgraded
            .conn
            .query_row(
                "SELECT count(*) FROM events WHERE event_id=?1",
                params![format!("{}:recovery-assessed:1", id.as_str())],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(id_count, 1, "the original event is untouched");
    }

    #[test]
    fn recovery_reopen_rejects_event_correlation_gap_fingerprint_and_mapping_corruption() {
        fn assessed() -> (tempfile::TempDir, PathBuf) {
            let (directory, path, mut store, id) = running_recovery_store("op-recovery-integrity");
            store
                .record_recovery_assessment(
                    &id,
                    "attempt-recovery",
                    0,
                    RecoveryClassification::AmbiguousPreserve,
                    RecoveryDisposition::Quarantined,
                    &serde_json::json!({"proof":"integrity"}),
                )
                .unwrap();
            drop(store);
            (directory, path)
        }
        fn corrupt(path: &Path, sql: &str) {
            let connection = Connection::open(path).unwrap();
            connection.execute_batch(sql).unwrap();
        }
        fn rejected(path: &Path) {
            assert!(matches!(
                CoreStore::open_existing(path),
                Err(StoreError::Integrity(_))
            ));
        }

        let (_directory, path) = assessed();
        corrupt(
            &path,
            "DELETE FROM events WHERE kind='operation.recovery_assessed'",
        );
        rejected(&path);

        let (_directory, path) = assessed();
        corrupt(
            &path,
            "UPDATE events SET payload_json='{}' WHERE kind='operation.recovery_assessed'",
        );
        rejected(&path);

        let (_directory, path) = assessed();
        corrupt(
            &path,
            "UPDATE events SET sequence=sequence+10 WHERE kind='operation.recovery_assessed'",
        );
        rejected(&path);

        let (_directory, path) = assessed();
        corrupt(&path, "UPDATE operation_recovery_assessments SET evidence_fingerprint=lower(hex(randomblob(32)))");
        rejected(&path);

        let (_directory, path) = assessed();
        corrupt(
            &path,
            "UPDATE operation_recovery_assessments SET classification='ownership_matched'",
        );
        rejected(&path);

        let (_directory, path) = assessed();
        corrupt(
            &path,
            "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json)
             SELECT event_id || ':duplicate',(SELECT max(sequence)+1 FROM events),operation_id,vm_id,kind,payload_json
             FROM events WHERE kind='operation.recovery_assessed'",
        );
        rejected(&path);
    }

    #[test]
    fn recovery_assessment_reopen_requires_running_operation_and_matching_token() {
        fn assessed_store() -> (tempfile::TempDir, PathBuf) {
            let (directory, path, mut store) = new_store();
            store.create_vm(&vm("vm-1", 1)).unwrap();
            let mut desired = vm("vm-1", 2);
            desired.requested_power_state = RequestedPowerState::Running;
            let request = serde_json::json!({"command":"start"});
            let op = operation(
                "op-recovery-corrupt",
                &canonical_request_fingerprint(&request).unwrap(),
            );
            store
                .accept_operation(&AcceptOperation {
                    operation: &op,
                    request: &request,
                    desired_vm: Some(&desired),
                    metadata: &test_metadata(),
                    idempotency_scope: "recovery-corruption",
                    idempotency_key: &IdempotencyKey::new("start").unwrap(),
                    expected_vm_version: Some(version(1)),
                })
                .unwrap();
            store.claim_operation(&op.id, "attempt-original").unwrap();
            store
                .record_recovery_assessment(
                    &op.id,
                    "attempt-original",
                    0,
                    RecoveryClassification::AmbiguousPreserve,
                    RecoveryDisposition::Quarantined,
                    &serde_json::json!({"reason":"test"}),
                )
                .unwrap();
            drop(store);
            (directory, path)
        }

        let (_directory, path) = assessed_store();
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "UPDATE operation_recovery_assessments SET active_attempt_token='attempt-mismatch'",
            [],
        )
        .unwrap();
        drop(conn);
        assert!(matches!(
            CoreStore::open_existing(&path),
            Err(StoreError::Integrity(_))
        ));

        let (_directory, path) = assessed_store();
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "UPDATE operations SET status='accepted',active_attempt_token=NULL,retry_count=0 WHERE operation_id='op-recovery-corrupt'",
            [],
        )
        .unwrap();
        drop(conn);
        assert!(matches!(
            CoreStore::open_existing(&path),
            Err(StoreError::Integrity(_))
        ));

        let (_directory, path) = assessed_store();
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "UPDATE operations SET status='failed',active_attempt_token=NULL,completed_attempt_token='attempt-original',error_json='{}',completed_at='2026-07-21T00:00:00Z' WHERE operation_id='op-recovery-corrupt'",
            [],
        )
        .unwrap();
        drop(conn);
        CoreStore::open_existing(&path).unwrap();

        let (_directory, path) = assessed_store();
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "UPDATE operations SET status='failed',active_attempt_token=NULL,completed_attempt_token='attempt-other',error_json='{}',completed_at='2026-07-21T00:00:00Z' WHERE operation_id='op-recovery-corrupt'",
            [],
        )
        .unwrap();
        drop(conn);
        assert!(matches!(
            CoreStore::open_existing(&path),
            Err(StoreError::Integrity(_))
        ));
    }

    #[test]
    fn attempt_token_sql_constraints_and_cross_column_reopen_checks_fail_closed() {
        let (_directory, path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        let mut desired = vm("vm-1", 2);
        desired.requested_power_state = RequestedPowerState::Running;
        let request = serde_json::json!({"command":"start"});
        let op = operation(
            "op-token",
            &canonical_request_fingerprint(&request).unwrap(),
        );
        store
            .accept_operation(&AcceptOperation {
                operation: &op,
                request: &request,
                desired_vm: Some(&desired),
                metadata: &test_metadata(),
                idempotency_scope: "token-test",
                idempotency_key: &IdempotencyKey::new("token-test").unwrap(),
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        for invalid in ["", "has space", "line\nbreak"] {
            assert!(store
                .conn
                .execute(
                    "UPDATE operations SET active_attempt_token=?1 WHERE operation_id='op-token'",
                    [invalid],
                )
                .is_err());
        }
        assert!(store
            .conn
            .execute(
                "UPDATE operations SET active_attempt_token=?1 WHERE operation_id='op-token'",
                ["x".repeat(129)],
            )
            .is_err());
        store
            .conn
            .execute(
                "UPDATE operations SET active_attempt_token='valid-token' WHERE operation_id='op-token'",
                [],
            )
            .unwrap();
        drop(store);
        assert!(matches!(
            CoreStore::open_existing(&path),
            Err(StoreError::Integrity(_))
        ));
    }

    #[test]
    fn imported_and_cutover_migration_markers_survive_validation() {
        let (_directory, path, mut store) = new_store();
        let host = HostIdentity {
            id: HostId::new("legacy-host").unwrap(),
            resource_version: version(1),
        };
        let definitions = vec![vm("vm-b", 2), vm("vm-a", 3)];
        assert_eq!(
            store
                .import_legacy_snapshot(
                    "node-cache-v1",
                    "checksum",
                    &host,
                    &HostCapabilities::default(),
                    &definitions
                )
                .unwrap(),
            MigrationDisposition::Imported
        );
        drop(store);
        let mut reopened = CoreStore::open_existing(&path).unwrap();
        assert_eq!(
            reopened
                .cutover_legacy_snapshot("node-cache-v1", "checksum")
                .unwrap(),
            MigrationDisposition::Cutover
        );
        drop(reopened);
        CoreStore::open_existing(&path).unwrap();
    }

    #[test]
    fn migration_marker_semantic_tampering_fails_reopen() {
        let (_directory, path, mut store) = new_store();
        let host = HostIdentity {
            id: HostId::new("legacy-host").unwrap(),
            resource_version: version(1),
        };
        store
            .import_legacy_snapshot(
                "node-cache-v1",
                "checksum",
                &host,
                &HostCapabilities::default(),
                &[vm("vm-a", 1)],
            )
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE migration_state SET imported_vm_ids_json='[\"z\",\"a\"]'",
                [],
            )
            .unwrap();
        drop(store);
        assert!(matches!(
            CoreStore::open_existing(&path),
            Err(StoreError::Integrity(_))
        ));

        let (_directory, path, mut store) = new_store();
        let host = HostIdentity {
            id: HostId::new("legacy-host").unwrap(),
            resource_version: version(1),
        };
        store
            .import_legacy_snapshot(
                "node-cache-v1",
                "checksum",
                &host,
                &HostCapabilities::default(),
                &[vm("vm-a", 1)],
            )
            .unwrap();
        store
            .conn
            .execute("UPDATE migration_state SET imported_at='not-a-time'", [])
            .unwrap();
        drop(store);
        assert!(matches!(
            CoreStore::open_existing(&path),
            Err(StoreError::Integrity(_))
        ));
    }

    #[test]
    fn sqlite_sidecars_are_rejected_before_open() {
        for suffix in ["-wal", "-shm"] {
            let (_directory, path, store) = new_store();
            drop(store);
            let sidecar = PathBuf::from(format!("{}{suffix}", path.display()));
            let target = path.parent().unwrap().join(format!("target{suffix}"));
            std::fs::write(&target, b"external").unwrap();
            std::os::unix::fs::symlink(&target, &sidecar).unwrap();
            assert!(matches!(
                CoreStore::open_existing(&path),
                Err(StoreError::Integrity(_))
            ));

            std::fs::remove_file(&sidecar).unwrap();
            std::fs::create_dir(&sidecar).unwrap();
            assert!(matches!(
                CoreStore::open_existing(&path),
                Err(StoreError::Integrity(_))
            ));
        }
    }

    #[test]
    fn interrupted_bootstrap_scrap_is_replaced_not_bricked() {
        // A crash or power loss during a previous `create_new` bootstrap
        // leaves a file with no committed schema (the whole bootstrap is one
        // transaction). The next attempt must replace the scrap instead of
        // failing with AlreadyExists — the pre-fix behavior bricked startup
        // until an operator deleted the file by hand.
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("core.db");
        std::fs::write(&path, b"").unwrap();
        let store = CoreStore::create_new(&path).unwrap();
        drop(store);
        // The replaced authority is complete and opens normally afterwards.
        CoreStore::open_existing(&path).unwrap();
    }

    #[test]
    fn create_new_never_replaces_a_bootstrapped_authority() {
        // A file with committed tables is never a scrap: the never-clobber
        // guarantee is preserved for real (including foreign) databases.
        let (directory, path, store) = new_store();
        drop(store);
        assert!(matches!(
            CoreStore::create_new(&path),
            Err(StoreError::AlreadyExists(_))
        ));
        drop(directory);
    }

    #[test]
    fn create_new_never_replaces_a_foreign_views_only_database() {
        // A foreign SQLite file whose schema consists only of views (no
        // tables, user_version 0) must not be classified as a bootstrap
        // scrap and deleted: scrap detection fails closed on ANY user
        // schema object, not only tables.
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("foreign.db");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("CREATE VIEW v AS SELECT 1;").unwrap();
        drop(conn);
        assert!(matches!(
            CoreStore::create_new(&path),
            Err(StoreError::AlreadyExists(_))
        ));
        // The foreign file is intact.
        let conn = rusqlite::Connection::open(&path).unwrap();
        let count: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE type='view'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn list_operations_returns_the_newest_bounded_window() {
        let (_directory, _path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        for id in ["op-a", "op-b", "op-c"] {
            let request = serde_json::json!({"op": id});
            store
                .conn
                .execute(
                    "INSERT INTO operations (operation_id,kind,vm_id,request_fingerprint,request_json,status,retry_count,max_retries) VALUES (?1,'start_vm','vm-1',?2,?3,'accepted',0,3)",
                    params![id, canonical_request_fingerprint(&request).unwrap(), canonical_json(&request).unwrap()],
                )
                .unwrap();
        }
        // The bounded listing returns the NEWEST window in ascending order
        // (accepted_at, operation_id) — never unbounded history.
        let listed = store.list_operations(2).unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|entry| entry.operation.id.as_str())
                .collect::<Vec<_>>(),
            vec!["op-b", "op-c"]
        );
        assert_eq!(store.list_operations(1_000).unwrap().len(), 3);
    }

    // --- #368 C1: journaled-create requeue + claim-time tombstone fence ---

    fn create_request(definition: &VmDefinition) -> serde_json::Value {
        serde_json::json!({
            "command": {"create_vm": {"definition": definition}},
            "expected_vm_version": definition.resource_version.get(),
        })
    }

    fn create_operation_for(vm_id: &str, definition: &VmDefinition, id: &str) -> Operation {
        let request = create_request(definition);
        Operation {
            id: OperationId::new(id).unwrap(),
            kind: OperationKind::CreateVm,
            subject: OperationSubject::Vm(VmId::new(vm_id).unwrap()),
            status: OperationStatus::Accepted,
            request_fingerprint: canonical_request_fingerprint(&request).unwrap(),
            attempt_count: 0,
            max_attempts: 3,
        }
    }

    fn accept_create(store: &mut CoreStore, vm_id: &str, definition: &VmDefinition, id: &str) {
        let operation = create_operation_for(vm_id, definition, id);
        store
            .accept_operation(&AcceptOperation {
                operation: &operation,
                request: &create_request(definition),
                desired_vm: Some(definition),
                metadata: &test_metadata(),
                idempotency_scope: "requeue-tests",
                idempotency_key: &IdempotencyKey::new(id).unwrap(),
                expected_vm_version: Some(definition.resource_version),
            })
            .unwrap();
    }

    /// Real #368 shape: accept (inserts the live `vms` row), claim, then a
    /// terminal effector failure with a public-safe code.
    fn failed_create(store: &mut CoreStore, vm_id: &str, operation_id: &str) {
        accept_create(store, vm_id, &vm(vm_id, 1), operation_id);
        let id = OperationId::new(operation_id).unwrap();
        store.claim_operation(&id, "attempt-requeue-1").unwrap();
        store
            .persist_terminal_operation(
                &id,
                "attempt-requeue-1",
                OperationStatus::Failed,
                None,
                Some(&serde_json::json!({"code": "RUNTIME_UNAVAILABLE"})),
            )
            .unwrap();
    }

    fn requeue_request<'a>(
        vm_id: &'a VmId,
        expected_vm_version: u64,
        operation_id: &'a OperationId,
        key: &'a IdempotencyKey,
        metadata: &'a OperationRequestMetadata,
    ) -> RequeueCreateRequest<'a> {
        RequeueCreateRequest {
            vm_id,
            expected_vm_version: version(expected_vm_version),
            operation_id,
            max_attempts: 3,
            metadata,
            idempotency_scope: "requeue-tests",
            idempotency_key: key,
        }
    }

    #[test]
    fn requeue_re_drives_a_terminally_failed_create() {
        let (_directory, path, mut store) = new_store();
        failed_create(&mut store, "vm-1", "create-1");
        let vm_id = VmId::new("vm-1").unwrap();
        let metadata = test_metadata();
        let requeued_id = OperationId::new("requeue-1").unwrap();
        let accepted = store
            .requeue_failed_create(&requeue_request(
                &vm_id,
                1,
                &requeued_id,
                &IdempotencyKey::new("requeue-1").unwrap(),
                &metadata,
            ))
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.accepted_resource_version, version(1));
        assert_eq!(accepted.operation.kind, OperationKind::CreateVm);
        assert_eq!(accepted.operation.status, OperationStatus::Accepted);
        assert_eq!(accepted.operation.attempt_count, 0);
        // The failed original stays terminal: requeue inserts a NEW
        // operation and never mutates (resurrects) the old one.
        let original = store
            .operation_entry(&OperationId::new("create-1").unwrap())
            .unwrap();
        assert_eq!(original.operation.status, OperationStatus::Failed);
        assert_eq!(
            original.error.as_ref().and_then(|error| error.get("code")),
            Some(&serde_json::json!("RUNTIME_UNAVAILABLE"))
        );
        // The requeued request is the canonical create envelope derived
        // from the live row (observed state reset to unknown — journal
        // bookkeeping is never an effector input).
        let entry = store.operation_entry(&requeued_id).unwrap();
        assert_eq!(
            entry.request,
            serde_json::json!({
                "command": {"command": "create_vm", "definition": vm("vm-1", 1)},
                "expected_vm_version": 1,
            })
        );
        assert!(entry.request_metadata.is_some());
        // The requeued create is claimable and completes normally, and the
        // journal-derived latest-create state follows it.
        let claimed = store
            .claim_operation(&requeued_id, "attempt-requeue-2")
            .unwrap();
        assert_eq!(claimed.disposition, ClaimDisposition::Acquired);
        store
            .persist_terminal_operation(
                &requeued_id,
                "attempt-requeue-2",
                OperationStatus::Succeeded,
                Some(&serde_json::json!({"runtime": "created"})),
                None,
            )
            .unwrap();
        let latest = store.latest_create_state(&vm_id).unwrap().unwrap();
        assert_eq!(latest.status, OperationStatus::Succeeded);
        assert_eq!(latest.operation_id, requeued_id);
        // The requeue-inserted rows survive open-time journal validation.
        drop(store);
        let reopened = CoreStore::open_existing(&path).unwrap();
        assert_eq!(
            reopened
                .latest_create_state(&vm_id)
                .unwrap()
                .unwrap()
                .status,
            OperationStatus::Succeeded
        );
        let states = reopened.latest_create_states().unwrap();
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].0, vm_id);
        assert_eq!(
            states[0].1.as_ref().unwrap().status,
            OperationStatus::Succeeded
        );
    }

    #[test]
    fn requeue_envelope_resets_observed_state_to_unknown() {
        let (_directory, _path, mut store) = new_store();
        failed_create(&mut store, "vm-1", "create-1");
        let vm_id = VmId::new("vm-1").unwrap();
        // Observed state may have drifted (telemetry) — it must never leak
        // into the re-derived create envelope.
        store
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Failed)
            .unwrap();
        let metadata = test_metadata();
        let requeued_id = OperationId::new("requeue-1").unwrap();
        store
            .requeue_failed_create(&requeue_request(
                &vm_id,
                1,
                &requeued_id,
                &IdempotencyKey::new("requeue-1").unwrap(),
                &metadata,
            ))
            .unwrap();
        let entry = store.operation_entry(&requeued_id).unwrap();
        assert_eq!(
            entry.request,
            serde_json::json!({
                "command": {"command": "create_vm", "definition": vm("vm-1", 1)},
                "expected_vm_version": 1,
            })
        );
    }

    #[test]
    fn requeue_duplicate_submission_converges_on_one_operation() {
        let (_directory, _path, mut store) = new_store();
        failed_create(&mut store, "vm-1", "create-1");
        let vm_id = VmId::new("vm-1").unwrap();
        let metadata = test_metadata();
        let first_id = OperationId::new("requeue-1").unwrap();
        let first = store
            .requeue_failed_create(&requeue_request(
                &vm_id,
                1,
                &first_id,
                &IdempotencyKey::new("requeue-key").unwrap(),
                &metadata,
            ))
            .unwrap();
        // A dispatcher retry re-submits under the SAME idempotency key but
        // a fresh operation id: it must converge on the one requeued op.
        let second_id = OperationId::new("requeue-2").unwrap();
        let second = store
            .requeue_failed_create(&requeue_request(
                &vm_id,
                1,
                &second_id,
                &IdempotencyKey::new("requeue-key").unwrap(),
                &metadata,
            ))
            .unwrap();
        assert_eq!(first.disposition, Acceptance::Accepted);
        assert_eq!(second.disposition, Acceptance::Replay);
        assert_eq!(second.operation.id, first.operation.id);
        assert_eq!(store.list_operations(1_000).unwrap().len(), 2);
    }

    #[test]
    fn requeue_refuses_a_succeeded_create() {
        let (_directory, _path, mut store) = new_store();
        accept_create(&mut store, "vm-1", &vm("vm-1", 1), "create-1");
        let id = OperationId::new("create-1").unwrap();
        store.claim_operation(&id, "attempt-requeue-1").unwrap();
        store
            .persist_terminal_operation(
                &id,
                "attempt-requeue-1",
                OperationStatus::Succeeded,
                Some(&serde_json::json!({"runtime": "created"})),
                None,
            )
            .unwrap();
        let vm_id = VmId::new("vm-1").unwrap();
        let metadata = test_metadata();
        let requeued_id = OperationId::new("requeue-1").unwrap();
        assert!(matches!(
            store.requeue_failed_create(&requeue_request(
                &vm_id,
                1,
                &requeued_id,
                &IdempotencyKey::new("requeue-1").unwrap(),
                &metadata,
            )),
            Err(StoreError::Conflict {
                kind: "operation",
                ..
            })
        ));
    }

    #[test]
    fn requeue_refuses_a_tombstoned_vm() {
        let (_directory, _path, mut store) = new_store();
        failed_create(&mut store, "vm-1", "create-1");
        // A concurrent delete tombstones at accept: the id is permanently
        // occupied and must never be resurrected.
        let delete_request = serde_json::json!({
            "command": {"delete_vm": {"vm_id": "vm-1"}},
            "expected_vm_version": 1,
        });
        let delete = Operation {
            id: OperationId::new("delete-1").unwrap(),
            kind: OperationKind::DeleteVm,
            subject: OperationSubject::Vm(VmId::new("vm-1").unwrap()),
            status: OperationStatus::Accepted,
            request_fingerprint: canonical_request_fingerprint(&delete_request).unwrap(),
            attempt_count: 0,
            max_attempts: 3,
        };
        store
            .accept_operation(&AcceptOperation {
                operation: &delete,
                request: &delete_request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "requeue-tests",
                idempotency_key: &IdempotencyKey::new("delete-1").unwrap(),
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        let vm_id = VmId::new("vm-1").unwrap();
        let metadata = test_metadata();
        let requeued_id = OperationId::new("requeue-1").unwrap();
        assert!(matches!(
            store.requeue_failed_create(&requeue_request(
                &vm_id,
                2,
                &requeued_id,
                &IdempotencyKey::new("requeue-1").unwrap(),
                &metadata,
            )),
            Err(StoreError::NotFound { kind: "vm", .. })
        ));
    }

    #[test]
    fn requeue_refuses_an_incomplete_create() {
        let (_directory, _path, mut store) = new_store();
        // Accepted-but-unclaimed create: an in-flight create refuses the
        // requeue.
        accept_create(&mut store, "vm-1", &vm("vm-1", 1), "create-1");
        let vm_id = VmId::new("vm-1").unwrap();
        let metadata = test_metadata();
        let requeued_id = OperationId::new("requeue-1").unwrap();
        assert!(matches!(
            store.requeue_failed_create(&requeue_request(
                &vm_id,
                1,
                &requeued_id,
                &IdempotencyKey::new("requeue-1").unwrap(),
                &metadata,
            )),
            Err(StoreError::Conflict {
                kind: "operation",
                ..
            })
        ));
        // Running create (the InspectRequired crash shape): also refuses —
        // the operator must resolve the ambiguity first.
        let id = OperationId::new("create-1").unwrap();
        store.claim_operation(&id, "attempt-requeue-1").unwrap();
        assert!(matches!(
            store.requeue_failed_create(&requeue_request(
                &vm_id,
                1,
                &requeued_id,
                &IdempotencyKey::new("requeue-2").unwrap(),
                &metadata,
            )),
            Err(StoreError::Conflict {
                kind: "operation",
                ..
            })
        ));
    }

    #[test]
    fn requeue_refuses_a_superseded_spec_version() {
        let (_directory, _path, mut store) = new_store();
        failed_create(&mut store, "vm-1", "create-1");
        let vm_id = VmId::new("vm-1").unwrap();
        let metadata = test_metadata();
        let requeued_id = OperationId::new("requeue-1").unwrap();
        // Any spec or generation change bumps the resource version: a
        // requeue can never silently re-drive a superseded spec.
        assert!(matches!(
            store.requeue_failed_create(&requeue_request(
                &vm_id,
                2,
                &requeued_id,
                &IdempotencyKey::new("requeue-1").unwrap(),
                &metadata,
            )),
            Err(StoreError::StaleVersion { kind: "vm", .. })
        ));
    }

    #[test]
    fn requeue_refuses_a_vm_without_a_journaled_create() {
        let (_directory, _path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        let vm_id = VmId::new("vm-1").unwrap();
        let metadata = test_metadata();
        let requeued_id = OperationId::new("requeue-1").unwrap();
        assert!(matches!(
            store.requeue_failed_create(&requeue_request(
                &vm_id,
                1,
                &requeued_id,
                &IdempotencyKey::new("requeue-1").unwrap(),
                &metadata,
            )),
            Err(StoreError::InvalidDomain(_))
        ));
    }

    #[test]
    fn claim_fence_refuses_a_create_for_a_tombstoned_vm() {
        let (_directory, path, mut store) = new_store();
        // A claimable create for a tombstoned VM is exactly the window the
        // requeue primitive opens: the create is accepted (row live at
        // version 1), then a concurrent delete tombstones at accept.
        accept_create(&mut store, "vm-1", &vm("vm-1", 1), "create-1");
        let delete_request = serde_json::json!({
            "command": {"delete_vm": {"vm_id": "vm-1"}},
            "expected_vm_version": 1,
        });
        let delete = Operation {
            id: OperationId::new("delete-1").unwrap(),
            kind: OperationKind::DeleteVm,
            subject: OperationSubject::Vm(VmId::new("vm-1").unwrap()),
            status: OperationStatus::Accepted,
            request_fingerprint: canonical_request_fingerprint(&delete_request).unwrap(),
            attempt_count: 0,
            max_attempts: 3,
        };
        store
            .accept_operation(&AcceptOperation {
                operation: &delete,
                request: &delete_request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "requeue-tests",
                idempotency_key: &IdempotencyKey::new("delete-1").unwrap(),
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        // The claim is terminally REFUSED: no provider side effect can run.
        let id = OperationId::new("create-1").unwrap();
        let claimed = store.claim_operation(&id, "attempt-fence-1").unwrap();
        assert_eq!(claimed.disposition, ClaimDisposition::Refused);
        assert_eq!(claimed.entry.operation.status, OperationStatus::Failed);
        assert_eq!(
            claimed
                .entry
                .error
                .as_ref()
                .and_then(|error| error.get("code")),
            Some(&serde_json::json!("VM_TOMBSTONED"))
        );
        // The refusal is terminal and durable: a second claim conflicts,
        // and the fenced row survives open-time journal validation.
        assert!(matches!(
            store.claim_operation(&id, "attempt-fence-2"),
            Err(StoreError::Conflict {
                kind: "operation",
                ..
            })
        ));
        drop(store);
        let reopened = CoreStore::open_existing(&path).unwrap();
        let entry = reopened.operation_entry(&id).unwrap();
        assert_eq!(entry.operation.status, OperationStatus::Failed);
        assert_eq!(
            entry.error.as_ref().and_then(|error| error.get("code")),
            Some(&serde_json::json!("VM_TOMBSTONED"))
        );
    }

    fn volume_operation(
        id: &str,
        kind: OperationKind,
        volume_id: &str,
        request: &serde_json::Value,
    ) -> Operation {
        Operation {
            id: OperationId::new(id).unwrap(),
            kind,
            subject: OperationSubject::Volume(VolumeId::new(volume_id).unwrap()),
            status: OperationStatus::Accepted,
            request_fingerprint: canonical_request_fingerprint(request).unwrap(),
            attempt_count: 0,
            max_attempts: 3,
        }
    }

    #[test]
    fn accepted_volume_operation_does_not_advance_vm_version() {
        let (_directory, _path, mut store) = new_store();
        let original = vm("vm-1", 1);
        store.create_vm(&original).unwrap();

        let request = serde_json::json!({
            "command": {"snapshot_volume": {"volume_id": "vol-a", "snapshot_name": "snap-1"}},
            "expected_vm_version": null,
        });
        let operation = volume_operation(
            "op-volume-snapshot",
            OperationKind::SnapshotVolume,
            "vol-a",
            &request,
        );
        let accepted = store
            .accept_operation(&AcceptOperation {
                operation: &operation,
                request: &request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "volume-tests",
                idempotency_key: &IdempotencyKey::new("volume-snapshot").unwrap(),
                expected_vm_version: None,
            })
            .unwrap();

        // A volume operation is journal-only: the neutral journal version is
        // returned but no VM row is touched.
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.accepted_resource_version, version(1));
        assert_eq!(
            accepted.operation.subject,
            OperationSubject::Volume(VolumeId::new("vol-a").unwrap())
        );
        assert!(accepted.operation.vm_id().is_none());
        assert_eq!(store.get_vm(&original.id).unwrap(), original);
        let vm_rows: i64 = store
            .conn
            .query_row("SELECT count(*) FROM vms", [], |row| row.get(0))
            .unwrap();
        assert_eq!(vm_rows, 1);
    }

    #[test]
    fn volume_operation_survives_reopen() {
        let (directory, path, mut store) = new_store();
        let request = serde_json::json!({
            "command": {"clone_volume": {
                "source_volume_id": "vol-source",
                "target_volume_id": "vol-target",
                "snapshot_name": "snap-1",
            }},
            "expected_vm_version": null,
        });
        let operation = volume_operation(
            "op-volume-clone",
            OperationKind::CloneVolume,
            "vol-target",
            &request,
        );
        store
            .accept_operation(&AcceptOperation {
                operation: &operation,
                request: &request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "volume-tests",
                idempotency_key: &IdempotencyKey::new("volume-clone").unwrap(),
                expected_vm_version: None,
            })
            .unwrap();
        drop(store);

        let reopened = CoreStore::open_existing(&path).unwrap();
        let entry = reopened
            .operation_entry(&OperationId::new("op-volume-clone").unwrap())
            .unwrap();
        assert_eq!(entry.operation.kind, OperationKind::CloneVolume);
        assert_eq!(
            entry.operation.subject,
            OperationSubject::Volume(VolumeId::new("vol-target").unwrap())
        );
        assert_eq!(entry.request, request);
        assert_eq!(entry.operation.status, OperationStatus::Accepted);
        drop(directory);
    }

    #[test]
    fn volume_operation_rejects_expected_vm_version() {
        let (_directory, _path, mut store) = new_store();
        let request = serde_json::json!({
            "command": {"clone_volume": {
                "source_volume_id": "vol-source",
                "target_volume_id": "vol-target",
                "snapshot_name": "snap-1",
            }},
            "expected_vm_version": null,
        });
        let operation = volume_operation(
            "op-volume-version",
            OperationKind::CloneVolume,
            "vol-target",
            &request,
        );
        let error = store
            .accept_operation(&AcceptOperation {
                operation: &operation,
                request: &request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "volume-tests",
                idempotency_key: &IdempotencyKey::new("volume-version").unwrap(),
                expected_vm_version: Some(version(1)),
            })
            .expect_err("a volume subject must not carry a VM version");
        assert!(
            matches!(error, StoreError::InvalidDomain(_)),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn snapshot_vm_version_is_checked_at_acceptance() {
        let (_directory, _path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        let request = serde_json::json!({
            "command": {"snapshot_vm": {"vm_id": "vm-1", "snapshot_name": "snap-1"}},
            "expected_vm_version": 2,
        });
        let operation = Operation {
            id: OperationId::new("op-snapshot-vm").unwrap(),
            kind: OperationKind::SnapshotVm,
            subject: OperationSubject::Vm(VmId::new("vm-1").unwrap()),
            status: OperationStatus::Accepted,
            request_fingerprint: canonical_request_fingerprint(&request).unwrap(),
            attempt_count: 0,
            max_attempts: 3,
        };
        let error = store
            .accept_operation(&AcceptOperation {
                operation: &operation,
                request: &request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "snapshot-vm-tests",
                idempotency_key: &IdempotencyKey::new("snapshot-vm-stale").unwrap(),
                expected_vm_version: Some(version(2)),
            })
            .expect_err("a stale snapshot version must be refused");
        assert!(
            matches!(
                error,
                StoreError::StaleVersion {
                    kind: "vm",
                    expected: 2,
                    actual: 1,
                    ..
                }
            ),
            "unexpected error: {error:?}"
        );

        let operation = Operation {
            id: OperationId::new("op-snapshot-vm-none").unwrap(),
            ..operation
        };
        let error = store
            .accept_operation(&AcceptOperation {
                operation: &operation,
                request: &request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "snapshot-vm-tests",
                idempotency_key: &IdempotencyKey::new("snapshot-vm-missing").unwrap(),
                expected_vm_version: None,
            })
            .expect_err("a missing snapshot version must be refused");
        assert!(
            matches!(error, StoreError::InvalidDomain(_)),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn migration_0007_preserves_existing_vm_operations() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("core.db");
        create_v1_store(&path);
        let conn = Connection::open(&path).unwrap();
        configure(&conn).unwrap();
        let definition = vm("vm-legacy", 1);
        conn.execute(
            "INSERT INTO vms (vm_id,definition_json,requested_power_state,observed_power_state,resource_version) VALUES (?1,?2,'stopped','unknown',1)",
            params![definition.id.as_str(), serde_json::to_string(&definition).unwrap()],
        )
        .unwrap();
        insert_attachments(&conn, &definition).unwrap();
        let request = serde_json::json!({"command":"start","expected_vm_version":1});
        conn.execute(
            "INSERT INTO operations (operation_id,kind,vm_id,request_fingerprint,request_json,status,retry_count,max_retries) VALUES ('op-legacy','start_vm','vm-legacy',?1,?2,'accepted',0,3)",
            params![canonical_request_fingerprint(&request).unwrap(), canonical_json(&request).unwrap()],
        )
        .unwrap();
        // Child rows must survive the 0007 table rebuild with their foreign
        // keys intact (the rebuild live-migrates, it does not cascade).
        conn.execute(
            "INSERT INTO operation_steps (operation_id,step_index,name,status,attempt_count) \
             VALUES ('op-legacy',0,'start','pending',0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO idempotency_keys \
             (scope,idempotency_key,request_fingerprint,operation_id,accepted_resource_version) \
             VALUES ('legacy','legacy-key',?1,'op-legacy',1)",
            params![canonical_request_fingerprint(&request).unwrap()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) \
             VALUES ('ev-legacy',1,'op-legacy','vm-legacy','OperationStarted','{}')",
            [],
        )
        .unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(conn);

        let store = CoreStore::open_existing(&path).unwrap();
        let entry = store
            .operation_entry(&OperationId::new("op-legacy").unwrap())
            .unwrap();
        assert_eq!(entry.operation.kind, OperationKind::StartVm);
        assert_eq!(
            entry.operation.subject,
            OperationSubject::Vm(VmId::new("vm-legacy").unwrap())
        );
        assert_eq!(entry.operation.status, OperationStatus::Accepted);
        assert_eq!(entry.request, request);
        // The rebuilt table carries the new nullable volume column; the
        // preserved VM row must have no volume subject.
        let (vm_id, volume_id, kind): (Option<String>, Option<String>, String) = store
            .conn
            .query_row(
                "SELECT vm_id,volume_id,kind FROM operations WHERE operation_id='op-legacy'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(vm_id.as_deref(), Some("vm-legacy"));
        assert_eq!(volume_id, None);
        assert_eq!(kind, "start_vm");
        let user_version: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(user_version, MIGRATIONS.last().unwrap().version);
        // Every child table that exists in the v1 source schema followed the
        // rebuilt parent. (`operation_recovery_assessments` is created by
        // migration 0003, after this source row is written; the v5-path
        // migration tests cover its survival.)
        for table in ["operation_steps", "idempotency_keys", "events"] {
            let rows: i64 = store
                .conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(rows, 1, "{table} lost its row in the 0007 rebuild");
        }
        let violations: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(violations, 0, "the rebuild left a dangling foreign key");

        // The new subject CHECKs reject both/neither and a kind that does not
        // match the subject class.
        let insert_subject = |kind: &str, vm_id: Option<&str>, volume_id: Option<&str>| {
            store.conn.execute(
                "INSERT INTO operations \
                 (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,\
                  status,retry_count,max_retries) \
                 VALUES ('bad-subject',?1,?2,?3,'fp','{}','accepted',0,3)",
                params![kind, vm_id, volume_id],
            )
        };
        assert!(
            insert_subject("start_vm", None, None).is_err(),
            "neither subject must be rejected"
        );
        assert!(
            insert_subject("start_vm", Some("vm-legacy"), Some("vol-x")).is_err(),
            "both subjects must be rejected"
        );
        assert!(
            insert_subject("clone_volume", Some("vm-legacy"), None).is_err(),
            "a volume kind with a VM subject must be rejected"
        );
        assert!(
            insert_subject("start_vm", None, Some("vol-x")).is_err(),
            "a VM kind with a volume subject must be rejected"
        );
        drop(directory);
    }

    #[test]
    fn migration_0008_preserves_row_order_volume_rows_and_indexes_and_checks_delete_kind() {
        let (_directory, path, store) = new_store();
        drop(store);
        rewind_to_version_seven(&path);

        // Seed a real v7 database with mixed VM and volume rows in an
        // intentional rowid order that disagrees with accepted_at, plus
        // snapshot/clone volume subjects that 0008 must preserve verbatim.
        let conn = Connection::open(&path).unwrap();
        configure(&conn).unwrap();
        let definition = vm("vm-legacy", 1);
        conn.execute(
            "INSERT INTO vms (vm_id,definition_json,requested_power_state,observed_power_state,resource_version) VALUES (?1,?2,'stopped','unknown',1)",
            params![definition.id.as_str(), serde_json::to_string(&definition).unwrap()],
        )
        .unwrap();
        insert_attachments(&conn, &definition).unwrap();
        let insert_operation = |id: &str,
                                kind: &str,
                                vm_id: Option<&str>,
                                volume_id: Option<&str>,
                                accepted_at: &str,
                                sequence: u64| {
            let request = serde_json::json!({"sequence": sequence});
            let fingerprint = canonical_request_fingerprint(&request).unwrap();
            let request_json = canonical_json(&request).unwrap();
            conn.execute(
                "INSERT INTO operations \
                 (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,\
                  status,retry_count,max_retries,accepted_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,'accepted',0,3,?7)",
                params![
                    id,
                    kind,
                    vm_id,
                    volume_id,
                    fingerprint,
                    request_json,
                    accepted_at
                ],
            )
            .unwrap();
        };
        insert_operation(
            "op-create-older-rowid",
            "create_vm",
            Some("vm-legacy"),
            None,
            "2026-01-05T00:00:00Z",
            1,
        );
        insert_operation(
            "op-snap",
            "snapshot_volume",
            None,
            Some("vol-snap"),
            "2026-01-01T00:00:00Z",
            2,
        );
        insert_operation(
            "op-clone",
            "clone_volume",
            None,
            Some("vol-clone"),
            "2026-01-02T00:00:00Z",
            3,
        );
        insert_operation(
            "op-create-newer-rowid",
            "start_vm",
            Some("vm-legacy"),
            None,
            "2026-01-01T00:00:00Z",
            4,
        );
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(conn);

        let store = CoreStore::open_existing(&path).unwrap();
        let user_version: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(user_version, MIGRATIONS.last().unwrap().version);

        // Multi-row rowid acceptance order survives the rebuild in insertion
        // order even though accepted_at disagrees.
        let ordered: Vec<String> = store
            .conn
            .prepare("SELECT operation_id FROM operations ORDER BY rowid")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(
            ordered,
            vec![
                "op-create-older-rowid",
                "op-snap",
                "op-clone",
                "op-create-newer-rowid",
            ]
        );

        // Snapshot/clone volume_id rows survive with their subject and kind.
        for (id, kind, expected_volume) in [
            ("op-snap", "snapshot_volume", "vol-snap"),
            ("op-clone", "clone_volume", "vol-clone"),
        ] {
            let (stored_kind, vm_id, volume_id): (String, Option<String>, Option<String>) = store
                .conn
                .query_row(
                    "SELECT kind,vm_id,volume_id FROM operations WHERE operation_id=?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap();
            assert_eq!(stored_kind, kind);
            assert_eq!(vm_id, None);
            assert_eq!(volume_id.as_deref(), Some(expected_volume));
        }
        let vm_rows: Vec<(String, Option<String>, Option<String>)> = store
            .conn
            .prepare("SELECT operation_id,vm_id,volume_id FROM operations WHERE vm_id IS NOT NULL ORDER BY rowid")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(
            vm_rows,
            vec![
                (
                    "op-create-older-rowid".to_owned(),
                    Some("vm-legacy".to_owned()),
                    None
                ),
                (
                    "op-create-newer-rowid".to_owned(),
                    Some("vm-legacy".to_owned()),
                    None
                ),
            ]
        );

        // All five rebuilt indexes exist with their exact column order.
        let index_names: Vec<String> = store
            .conn
            .prepare("SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='operations' AND sql IS NOT NULL ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(
            index_names,
            vec![
                "operations_listing_idx",
                "operations_recovery_idx",
                "operations_vm_id_idx",
                "operations_volume_id_idx",
                "operations_volume_recovery_idx",
            ]
        );
        for (index, expected_columns) in [
            (
                "operations_listing_idx",
                vec!["accepted_at", "operation_id"],
            ),
            (
                "operations_recovery_idx",
                vec!["status", "accepted_at", "operation_id"],
            ),
            ("operations_vm_id_idx", vec!["vm_id"]),
            ("operations_volume_id_idx", vec!["volume_id"]),
            (
                "operations_volume_recovery_idx",
                vec!["volume_id", "status", "accepted_at", "operation_id"],
            ),
        ] {
            let columns: Vec<String> = store
                .conn
                .prepare(&format!("PRAGMA index_info({index})"))
                .unwrap()
                .query_map([], |row| row.get(2))
                .unwrap()
                .collect::<std::result::Result<_, _>>()
                .unwrap();
            assert_eq!(columns, expected_columns, "columns of {index}");
        }

        // The rebuilt subject/kind CHECKs accept delete_volume with a volume
        // subject and reject mismatched subjects (including delete_volume with
        // a VM subject, both, or neither).
        let empty_request = serde_json::json!({});
        let empty_fingerprint = canonical_request_fingerprint(&empty_request).unwrap();
        let empty_request_json = canonical_json(&empty_request).unwrap();
        let insert_subject =
            |op_id: &str, kind: &str, vm_id: Option<&str>, volume_id: Option<&str>| {
                store.conn.execute(
                    "INSERT INTO operations \
                 (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,\
                  status,retry_count,max_retries) \
                 VALUES (?1,?2,?3,?4,?5,?6,'accepted',0,3)",
                    params![
                        op_id,
                        kind,
                        vm_id,
                        volume_id,
                        empty_fingerprint,
                        empty_request_json
                    ],
                )
            };
        assert!(
            insert_subject("op-delete-ok", "delete_volume", None, Some("vol-delete")).is_ok(),
            "delete_volume with a volume subject must satisfy the 0008 CHECK"
        );
        assert!(
            insert_subject("op-delete-vm", "delete_volume", Some("vm-legacy"), None).is_err(),
            "delete_volume with a VM subject must be rejected"
        );
        assert!(
            insert_subject(
                "op-delete-both",
                "delete_volume",
                Some("vm-legacy"),
                Some("vol-delete")
            )
            .is_err(),
            "delete_volume with both subjects must be rejected"
        );
        assert!(
            insert_subject("op-delete-neither", "delete_volume", None, None).is_err(),
            "delete_volume with neither subject must be rejected"
        );
        assert!(
            insert_subject("op-snap-vm", "snapshot_volume", Some("vm-legacy"), None).is_err(),
            "snapshot_volume with a VM subject must still be rejected"
        );
        let stored_volume: Option<String> = store
            .conn
            .query_row(
                "SELECT volume_id FROM operations WHERE operation_id='op-delete-ok'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored_volume.as_deref(), Some("vol-delete"));
        drop(store);
        // A second open remains clean after the migration.
        CoreStore::open_existing(&path).unwrap();
    }

    #[test]
    fn migration_0009_preserves_v8_rows_order_indexes_and_checks_delete_snapshot_kind() {
        let (_directory, path, store) = new_store();
        drop(store);
        rewind_to_version_eight(&path);

        let conn = Connection::open(&path).unwrap();
        configure(&conn).unwrap();
        let insert_operation = |id: &str, kind: &str, volume_id: &str, accepted_at: &str| {
            let request = serde_json::json!({"operation": id});
            conn.execute(
                "INSERT INTO operations \
                 (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,\
                  status,retry_count,max_retries,accepted_at) \
                 VALUES (?1,?2,NULL,?3,?4,?5,'accepted',0,3,?6)",
                params![
                    id,
                    kind,
                    volume_id,
                    canonical_request_fingerprint(&request).unwrap(),
                    canonical_json(&request).unwrap(),
                    accepted_at
                ],
            )
            .unwrap();
        };
        insert_operation(
            "op-v8-delete",
            "delete_volume",
            "vol-delete",
            "2026-01-03T00:00:00Z",
        );
        insert_operation(
            "op-v8-snap",
            "snapshot_volume",
            "vol-snap",
            "2026-01-01T00:00:00Z",
        );
        insert_operation(
            "op-v8-clone",
            "clone_volume",
            "vol-clone",
            "2026-01-02T00:00:00Z",
        );
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(conn);

        let store = CoreStore::open_existing(&path).unwrap();
        let user_version: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(user_version, MIGRATIONS.last().unwrap().version);
        assert_eq!(user_version, MIGRATIONS.last().unwrap().version);

        let ordered: Vec<(String, String, Option<String>)> = store
            .conn
            .prepare("SELECT operation_id,kind,volume_id FROM operations ORDER BY rowid")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(
            ordered,
            vec![
                (
                    "op-v8-delete".to_owned(),
                    "delete_volume".to_owned(),
                    Some("vol-delete".to_owned())
                ),
                (
                    "op-v8-snap".to_owned(),
                    "snapshot_volume".to_owned(),
                    Some("vol-snap".to_owned())
                ),
                (
                    "op-v8-clone".to_owned(),
                    "clone_volume".to_owned(),
                    Some("vol-clone".to_owned())
                ),
            ]
        );

        let index_names: Vec<String> = store
            .conn
            .prepare("SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='operations' AND sql IS NOT NULL ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(
            index_names,
            vec![
                "operations_listing_idx",
                "operations_recovery_idx",
                "operations_vm_id_idx",
                "operations_volume_id_idx",
                "operations_volume_recovery_idx",
            ]
        );
        for (index, expected_columns) in [
            (
                "operations_listing_idx",
                vec!["accepted_at", "operation_id"],
            ),
            (
                "operations_recovery_idx",
                vec!["status", "accepted_at", "operation_id"],
            ),
            ("operations_vm_id_idx", vec!["vm_id"]),
            ("operations_volume_id_idx", vec!["volume_id"]),
            (
                "operations_volume_recovery_idx",
                vec!["volume_id", "status", "accepted_at", "operation_id"],
            ),
        ] {
            let columns: Vec<String> = store
                .conn
                .prepare(&format!("PRAGMA index_info({index})"))
                .unwrap()
                .query_map([], |row| row.get(2))
                .unwrap()
                .collect::<std::result::Result<_, _>>()
                .unwrap();
            assert_eq!(columns, expected_columns, "columns of {index}");
        }

        let empty_request = serde_json::json!({});
        let empty_fingerprint = canonical_request_fingerprint(&empty_request).unwrap();
        let empty_request_json = canonical_json(&empty_request).unwrap();
        let insert_subject =
            |op_id: &str, kind: &str, vm_id: Option<&str>, volume_id: Option<&str>| {
                store.conn.execute(
                    "INSERT INTO operations \
                 (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,\
                  status,retry_count,max_retries) \
                 VALUES (?1,?2,?3,?4,?5,?6,'accepted',0,3)",
                    params![
                        op_id,
                        kind,
                        vm_id,
                        volume_id,
                        empty_fingerprint,
                        empty_request_json
                    ],
                )
            };
        assert!(
            insert_subject(
                "op-delete-snapshot-ok",
                "delete_volume_snapshot",
                None,
                Some("vol-snap")
            )
            .is_ok(),
            "delete_volume_snapshot with a volume subject must satisfy the latest CHECK"
        );
        assert!(
            insert_subject(
                "op-delete-snapshot-vm",
                "delete_volume_snapshot",
                Some("vm-legacy"),
                None
            )
            .is_err(),
            "delete_volume_snapshot with a VM subject must be rejected"
        );
        assert!(
            insert_subject(
                "op-delete-snapshot-both",
                "delete_volume_snapshot",
                Some("vm-legacy"),
                Some("vol-snap")
            )
            .is_err(),
            "delete_volume_snapshot with both subjects must be rejected"
        );
        assert!(
            insert_subject(
                "op-delete-snapshot-neither",
                "delete_volume_snapshot",
                None,
                None
            )
            .is_err(),
            "delete_volume_snapshot with neither subject must be rejected"
        );
        assert!(
            insert_subject("op-delete-v8-vm", "delete_volume", Some("vm-legacy"), None).is_err(),
            "0008's delete_volume subject rules must survive later migrations"
        );
        let stored_volume: Option<String> = store
            .conn
            .query_row(
                "SELECT volume_id FROM operations \
                 WHERE operation_id='op-delete-snapshot-ok'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored_volume.as_deref(), Some("vol-snap"));
        drop(store);
        CoreStore::open_existing(&path).unwrap();
    }

    #[test]
    fn migration_0010_preserves_row_order_volume_rows_and_indexes_and_checks_create_kind() {
        let (_directory, path, store) = new_store();
        drop(store);
        rewind_to_version_eight(&path);

        // Seed a real v8 database with mixed VM and volume rows in an
        // intentional rowid order that disagrees with accepted_at, including
        // a delete_volume row and older snapshot/clone rows that 0009 and 0010
        // must preserve verbatim.
        let conn = Connection::open(&path).unwrap();
        configure(&conn).unwrap();
        let definition = vm("vm-legacy", 1);
        conn.execute(
            "INSERT INTO vms (vm_id,definition_json,requested_power_state,observed_power_state,resource_version) VALUES (?1,?2,'stopped','unknown',1)",
            params![definition.id.as_str(), serde_json::to_string(&definition).unwrap()],
        )
        .unwrap();
        insert_attachments(&conn, &definition).unwrap();
        let insert_operation = |id: &str,
                                kind: &str,
                                vm_id: Option<&str>,
                                volume_id: Option<&str>,
                                accepted_at: &str,
                                sequence: u64| {
            let request = serde_json::json!({"sequence": sequence});
            let fingerprint = canonical_request_fingerprint(&request).unwrap();
            let request_json = canonical_json(&request).unwrap();
            conn.execute(
                "INSERT INTO operations \
                 (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,\
                  status,retry_count,max_retries,accepted_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,'accepted',0,3,?7)",
                params![
                    id,
                    kind,
                    vm_id,
                    volume_id,
                    fingerprint,
                    request_json,
                    accepted_at
                ],
            )
            .unwrap();
        };
        insert_operation(
            "op-create-older-rowid",
            "create_vm",
            Some("vm-legacy"),
            None,
            "2026-01-05T00:00:00Z",
            1,
        );
        insert_operation(
            "op-delete",
            "delete_volume",
            None,
            Some("vol-delete"),
            "2026-01-01T00:00:00Z",
            2,
        );
        insert_operation(
            "op-snap",
            "snapshot_volume",
            None,
            Some("vol-snap"),
            "2026-01-02T00:00:00Z",
            3,
        );
        insert_operation(
            "op-clone",
            "clone_volume",
            None,
            Some("vol-clone"),
            "2026-01-03T00:00:00Z",
            4,
        );
        insert_operation(
            "op-create-newer-rowid",
            "start_vm",
            Some("vm-legacy"),
            None,
            "2026-01-01T00:00:00Z",
            5,
        );
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(conn);

        let store = CoreStore::open_existing(&path).unwrap();
        let user_version: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(user_version, MIGRATIONS.last().unwrap().version);

        // Multi-row rowid acceptance order survives the rebuild in insertion
        // order even though accepted_at disagrees.
        let ordered: Vec<String> = store
            .conn
            .prepare("SELECT operation_id FROM operations ORDER BY rowid")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(
            ordered,
            vec![
                "op-create-older-rowid",
                "op-delete",
                "op-snap",
                "op-clone",
                "op-create-newer-rowid",
            ]
        );

        // All prior volume rows survive with their subject and kind.
        for (id, kind, expected_volume) in [
            ("op-delete", "delete_volume", "vol-delete"),
            ("op-snap", "snapshot_volume", "vol-snap"),
            ("op-clone", "clone_volume", "vol-clone"),
        ] {
            let (stored_kind, vm_id, volume_id): (String, Option<String>, Option<String>) = store
                .conn
                .query_row(
                    "SELECT kind,vm_id,volume_id FROM operations WHERE operation_id=?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap();
            assert_eq!(stored_kind, kind);
            assert_eq!(vm_id, None);
            assert_eq!(volume_id.as_deref(), Some(expected_volume));
        }

        // All five rebuilt indexes exist with their exact column order.
        let index_names: Vec<String> = store
            .conn
            .prepare("SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='operations' AND sql IS NOT NULL ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(
            index_names,
            vec![
                "operations_listing_idx",
                "operations_recovery_idx",
                "operations_vm_id_idx",
                "operations_volume_id_idx",
                "operations_volume_recovery_idx",
            ]
        );
        for (index, expected_columns) in [
            (
                "operations_listing_idx",
                vec!["accepted_at", "operation_id"],
            ),
            (
                "operations_recovery_idx",
                vec!["status", "accepted_at", "operation_id"],
            ),
            ("operations_vm_id_idx", vec!["vm_id"]),
            ("operations_volume_id_idx", vec!["volume_id"]),
            (
                "operations_volume_recovery_idx",
                vec!["volume_id", "status", "accepted_at", "operation_id"],
            ),
        ] {
            let columns: Vec<String> = store
                .conn
                .prepare(&format!("PRAGMA index_info({index})"))
                .unwrap()
                .query_map([], |row| row.get(2))
                .unwrap()
                .collect::<std::result::Result<_, _>>()
                .unwrap();
            assert_eq!(columns, expected_columns, "columns of {index}");
        }

        // The rebuilt subject/kind CHECKs accept create_volume with a volume
        // subject and reject mismatched subjects and unknown kinds.
        let empty_request = serde_json::json!({});
        let empty_fingerprint = canonical_request_fingerprint(&empty_request).unwrap();
        let empty_request_json = canonical_json(&empty_request).unwrap();
        let insert_subject =
            |op_id: &str, kind: &str, vm_id: Option<&str>, volume_id: Option<&str>| {
                store.conn.execute(
                    "INSERT INTO operations \
                 (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,\
                  status,retry_count,max_retries) \
                 VALUES (?1,?2,?3,?4,?5,?6,'accepted',0,3)",
                    params![
                        op_id,
                        kind,
                        vm_id,
                        volume_id,
                        empty_fingerprint,
                        empty_request_json
                    ],
                )
            };
        assert!(
            insert_subject("op-create-ok", "create_volume", None, Some("vol-create")).is_ok(),
            "create_volume with a volume subject must satisfy the 0011 CHECK"
        );
        assert!(
            insert_subject("op-create-vm", "create_volume", Some("vm-legacy"), None).is_err(),
            "create_volume with a VM subject must be rejected"
        );
        assert!(
            insert_subject(
                "op-create-both",
                "create_volume",
                Some("vm-legacy"),
                Some("vol-create")
            )
            .is_err(),
            "create_volume with both subjects must be rejected"
        );
        assert!(
            insert_subject("op-create-neither", "create_volume", None, None).is_err(),
            "create_volume with neither subject must be rejected"
        );
        assert!(
            insert_subject("op-delete-vm", "delete_volume", Some("vm-legacy"), None).is_err(),
            "delete_volume with a VM subject must still be rejected"
        );
        assert!(
            insert_subject(
                "op-bogus",
                "bogus_volume_operation",
                None,
                Some("vol-create")
            )
            .is_err(),
            "an unrecognized operation kind must be rejected"
        );
        let stored_volume: Option<String> = store
            .conn
            .query_row(
                "SELECT volume_id FROM operations WHERE operation_id='op-create-ok'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored_volume.as_deref(), Some("vol-create"));
        drop(store);
        // A second open remains clean after the migration.
        CoreStore::open_existing(&path).unwrap();
    }

    #[test]
    fn create_volume_operation_roundtrips_claims_and_reopens() {
        let (_directory, path, mut store) = new_store();
        let request = serde_json::json!({
            "command": {
                "command": "create_volume",
                "volume_id": "vol-store-create",
                "source_generation": 1,
                "backend_class": "local",
                "size_bytes": 4096,
                "image_type": "raw",
                "migratable": true,
                "nfs_mount_path": null,
                "nfs_fsid": null,
                "owner_id": "u-operator",
                "volume_kind": "data"
            },
            "expected_vm_version": null
        });
        let operation = volume_operation(
            "op-create-store",
            OperationKind::CreateVolume,
            "vol-store-create",
            &request,
        );
        let accepted = store
            .accept_operation(&AcceptOperation {
                operation: &operation,
                request: &request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "volume-tests",
                idempotency_key: &IdempotencyKey::new("volume-create").unwrap(),
                expected_vm_version: None,
            })
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.operation.kind, OperationKind::CreateVolume);
        assert_eq!(
            accepted.operation.subject,
            OperationSubject::Volume(VolumeId::new("vol-store-create").unwrap())
        );
        assert_eq!(accepted.operation.vm_id(), None);
        store
            .claim_operation(&operation.id, "create-attempt")
            .unwrap();
        store
            .persist_terminal_operation(
                &operation.id,
                "create-attempt",
                OperationStatus::Succeeded,
                None,
                None,
            )
            .unwrap();
        drop(store);

        let reopened = CoreStore::open_existing(&path).unwrap();
        let entry = reopened
            .operation_entry(&OperationId::new("op-create-store").unwrap())
            .unwrap();
        assert_eq!(entry.operation.kind, OperationKind::CreateVolume);
        assert_eq!(
            entry.operation.subject,
            OperationSubject::Volume(VolumeId::new("vol-store-create").unwrap())
        );
        assert_eq!(entry.operation.status, OperationStatus::Succeeded);
        assert_eq!(entry.request, request);
    }

    #[test]
    fn migration_0011_preserves_rows_indexes_and_checks_resize_kind() {
        let (_directory, path, store) = new_store();
        drop(store);
        rewind_to_version_nine(&path);

        let conn = Connection::open(&path).unwrap();
        configure(&conn).unwrap();
        let definition = vm("vm-legacy", 1);
        conn.execute(
            "INSERT INTO vms (vm_id,definition_json,requested_power_state,observed_power_state,resource_version) VALUES (?1,?2,'stopped','unknown',1)",
            params![definition.id.as_str(), serde_json::to_string(&definition).unwrap()],
        )
        .unwrap();
        insert_attachments(&conn, &definition).unwrap();
        let insert_operation = |id: &str,
                                kind: &str,
                                vm_id: Option<&str>,
                                volume_id: Option<&str>,
                                accepted_at: &str,
                                sequence: u64| {
            let request = serde_json::json!({"sequence": sequence});
            let fingerprint = canonical_request_fingerprint(&request).unwrap();
            let request_json = canonical_json(&request).unwrap();
            conn.execute(
                "INSERT INTO operations \
                 (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,\
                  status,retry_count,max_retries,accepted_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,'accepted',0,3,?7)",
                params![
                    id,
                    kind,
                    vm_id,
                    volume_id,
                    fingerprint,
                    request_json,
                    accepted_at
                ],
            )
            .unwrap();
        };
        insert_operation(
            "op-create-older-rowid",
            "create_vm",
            Some("vm-legacy"),
            None,
            "2026-01-06T00:00:00Z",
            1,
        );
        insert_operation(
            "op-create-volume",
            "create_volume",
            None,
            Some("vol-create"),
            "2026-01-01T00:00:00Z",
            2,
        );
        insert_operation(
            "op-delete",
            "delete_volume",
            None,
            Some("vol-delete"),
            "2026-01-02T00:00:00Z",
            3,
        );
        insert_operation(
            "op-later-rowid",
            "start_vm",
            Some("vm-legacy"),
            None,
            "2026-01-01T00:00:00Z",
            4,
        );
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(conn);

        let store = CoreStore::open_existing(&path).unwrap();
        let user_version: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(user_version, MIGRATIONS.last().unwrap().version);

        let ordered: Vec<String> = store
            .conn
            .prepare("SELECT operation_id FROM operations ORDER BY rowid")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(
            ordered,
            vec![
                "op-create-older-rowid",
                "op-create-volume",
                "op-delete",
                "op-later-rowid",
            ]
        );

        let index_names: Vec<String> = store
            .conn
            .prepare("SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='operations' AND sql IS NOT NULL ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(
            index_names,
            vec![
                "operations_listing_idx",
                "operations_recovery_idx",
                "operations_vm_id_idx",
                "operations_volume_id_idx",
                "operations_volume_recovery_idx",
            ]
        );

        let empty_request = serde_json::json!({});
        let empty_fingerprint = canonical_request_fingerprint(&empty_request).unwrap();
        let empty_request_json = canonical_json(&empty_request).unwrap();
        let insert_subject =
            |op_id: &str, kind: &str, vm_id: Option<&str>, volume_id: Option<&str>| {
                store.conn.execute(
                    "INSERT INTO operations \
                 (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,\
                  status,retry_count,max_retries) \
                 VALUES (?1,?2,?3,?4,?5,?6,'accepted',0,3)",
                    params![
                        op_id,
                        kind,
                        vm_id,
                        volume_id,
                        empty_fingerprint,
                        empty_request_json
                    ],
                )
            };
        assert!(
            insert_subject("op-resize-ok", "resize_volume", None, Some("vol-resize")).is_ok(),
            "resize_volume with a volume subject must satisfy the 0011 CHECK"
        );
        assert!(
            insert_subject("op-resize-vm", "resize_volume", Some("vm-legacy"), None).is_err(),
            "resize_volume with a VM subject must be rejected"
        );
        assert!(
            insert_subject(
                "op-resize-both",
                "resize_volume",
                Some("vm-legacy"),
                Some("vol-resize")
            )
            .is_err(),
            "resize_volume with both subjects must be rejected"
        );
        assert!(
            insert_subject("op-resize-neither", "resize_volume", None, None).is_err(),
            "resize_volume with neither subject must be rejected"
        );
        assert!(
            insert_subject(
                "op-bogus",
                "bogus_volume_operation",
                None,
                Some("vol-resize")
            )
            .is_err(),
            "an unrecognized operation kind must be rejected"
        );
        assert!(
            insert_subject(
                "op-create-still-ok",
                "create_volume",
                None,
                Some("vol-create")
            )
            .is_ok(),
            "create_volume from 0010 must remain accepted"
        );
        drop(store);
        CoreStore::open_existing(&path).unwrap();
    }

    #[test]
    fn migration_0012_preserves_rows_indexes_and_checks_restore_kind() {
        let (_directory, path, store) = new_store();
        drop(store);
        rewind_to_version_eleven(&path);

        let conn = Connection::open(&path).unwrap();
        configure(&conn).unwrap();
        let definition = vm("vm-legacy", 1);
        conn.execute(
            "INSERT INTO vms (vm_id,definition_json,requested_power_state,observed_power_state,resource_version) VALUES (?1,?2,'stopped','unknown',1)",
            params![definition.id.as_str(), serde_json::to_string(&definition).unwrap()],
        )
        .unwrap();
        insert_attachments(&conn, &definition).unwrap();
        let insert_operation = |id: &str,
                                kind: &str,
                                vm_id: Option<&str>,
                                volume_id: Option<&str>,
                                accepted_at: &str| {
            let request = serde_json::json!({"operation": id});
            conn.execute(
                "INSERT INTO operations \
                 (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,\
                  status,retry_count,max_retries,accepted_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,'accepted',0,3,?7)",
                params![
                    id,
                    kind,
                    vm_id,
                    volume_id,
                    canonical_request_fingerprint(&request).unwrap(),
                    canonical_json(&request).unwrap(),
                    accepted_at
                ],
            )
            .unwrap();
        };
        insert_operation(
            "op-v11-vm",
            "create_vm",
            Some("vm-legacy"),
            None,
            "2026-01-02T00:00:00Z",
        );
        insert_operation(
            "op-v11-resize",
            "resize_volume",
            None,
            Some("vol-resize"),
            "2026-01-01T00:00:00Z",
        );
        insert_operation(
            "op-v11-delete",
            "delete_volume_snapshot",
            None,
            Some("vol-delete"),
            "2026-01-03T00:00:00Z",
        );
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(conn);

        let store = CoreStore::open_existing(&path).unwrap();
        let user_version: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(user_version, MIGRATIONS.last().unwrap().version);
        assert_eq!(user_version, MIGRATIONS.last().unwrap().version);

        let ordered: Vec<String> = store
            .conn
            .prepare("SELECT operation_id FROM operations ORDER BY rowid")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(ordered, vec!["op-v11-vm", "op-v11-resize", "op-v11-delete"]);

        let index_names: Vec<String> = store
            .conn
            .prepare("SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='operations' AND sql IS NOT NULL ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(
            index_names,
            vec![
                "operations_listing_idx",
                "operations_recovery_idx",
                "operations_vm_id_idx",
                "operations_volume_id_idx",
                "operations_volume_recovery_idx",
            ]
        );

        let empty_request = serde_json::json!({});
        let empty_fingerprint = canonical_request_fingerprint(&empty_request).unwrap();
        let empty_request_json = canonical_json(&empty_request).unwrap();
        let insert_subject =
            |op_id: &str, kind: &str, vm_id: Option<&str>, volume_id: Option<&str>| {
                store.conn.execute(
                    "INSERT INTO operations \
                 (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,\
                  status,retry_count,max_retries) \
                 VALUES (?1,?2,?3,?4,?5,?6,'accepted',0,3)",
                    params![
                        op_id,
                        kind,
                        vm_id,
                        volume_id,
                        empty_fingerprint,
                        empty_request_json
                    ],
                )
            };
        assert!(
            insert_subject("op-restore-ok", "restore_volume", None, Some("vol-restore")).is_ok(),
            "restore_volume with a volume subject must satisfy the 0012 CHECK"
        );
        assert!(
            insert_subject("op-restore-vm", "restore_volume", Some("vm-legacy"), None).is_err(),
            "restore_volume with a VM subject must be rejected"
        );
        assert!(
            insert_subject(
                "op-restore-both",
                "restore_volume",
                Some("vm-legacy"),
                Some("vol-restore")
            )
            .is_err(),
            "restore_volume with both subjects must be rejected"
        );
        assert!(
            insert_subject("op-restore-neither", "restore_volume", None, None).is_err(),
            "restore_volume with neither subject must be rejected"
        );
        assert!(
            insert_subject(
                "op-resize-still-ok",
                "resize_volume",
                None,
                Some("vol-resize")
            )
            .is_ok(),
            "resize_volume from 0011 must remain accepted"
        );
        assert!(
            insert_subject(
                "op-snap-delete-still-ok",
                "delete_volume_snapshot",
                None,
                Some("vol-delete")
            )
            .is_ok(),
            "delete_volume_snapshot from 0009 must remain accepted"
        );
        assert!(
            insert_subject("op-bogus", "bogus_volume_operation", None, Some("vol-bad")).is_err(),
            "an unrecognized operation kind must be rejected"
        );
        drop(store);
        CoreStore::open_existing(&path).unwrap();
    }

    #[test]
    fn restore_volume_operation_roundtrips_claims_and_reopens() {
        let (_directory, path, mut store) = new_store();
        // Vec<u8> serializes as a JSON array; build a plain object for the
        // canonical request and use the command validator separately.
        let request = serde_json::json!({
            "command": {
                "command": "restore_volume",
                "volume_id": "vol-store-restore",
                "snapshot_name": "snap-1",
                "source_generation": 4,
                "expected_generation": 3,
                "backend_class": "local",
                "volume_spec_json": vec![b'{', b'}'],
                "owner_id": "u-operator",
                "volume_kind": "data"
            },
            "expected_vm_version": null
        });
        let operation = volume_operation(
            "op-restore-store",
            OperationKind::RestoreVolume,
            "vol-store-restore",
            &request,
        );
        let accepted = store
            .accept_operation(&AcceptOperation {
                operation: &operation,
                request: &request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "volume-tests",
                idempotency_key: &IdempotencyKey::new("volume-restore").unwrap(),
                expected_vm_version: None,
            })
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.operation.kind, OperationKind::RestoreVolume);
        assert_eq!(
            accepted.operation.subject,
            OperationSubject::Volume(VolumeId::new("vol-store-restore").unwrap())
        );
        assert_eq!(accepted.operation.vm_id(), None);
        store
            .claim_operation(&operation.id, "restore-attempt")
            .unwrap();
        store
            .persist_terminal_operation(
                &operation.id,
                "restore-attempt",
                OperationStatus::Succeeded,
                None,
                None,
            )
            .unwrap();
        drop(store);

        let reopened = CoreStore::open_existing(&path).unwrap();
        let entry = reopened
            .operation_entry(&OperationId::new("op-restore-store").unwrap())
            .unwrap();
        assert_eq!(entry.operation.kind, OperationKind::RestoreVolume);
        assert_eq!(
            entry.operation.subject,
            OperationSubject::Volume(VolumeId::new("vol-store-restore").unwrap())
        );
        assert_eq!(entry.operation.status, OperationStatus::Succeeded);
        assert_eq!(entry.request, request);
    }

    #[test]
    fn migration_0013_preserves_rows_indexes_and_checks_restore_snapshot_kind() {
        let (_directory, path, store) = new_store();
        drop(store);
        rewind_to_version_twelve(&path);

        let conn = Connection::open(&path).unwrap();
        configure(&conn).unwrap();
        let definition = vm("vm-legacy", 1);
        conn.execute(
            "INSERT INTO vms (vm_id,definition_json,requested_power_state,observed_power_state,resource_version) VALUES (?1,?2,'stopped','unknown',1)",
            params![definition.id.as_str(), serde_json::to_string(&definition).unwrap()],
        )
        .unwrap();
        insert_attachments(&conn, &definition).unwrap();
        let insert_operation = |id: &str,
                                kind: &str,
                                vm_id: Option<&str>,
                                volume_id: Option<&str>,
                                accepted_at: &str| {
            let request = serde_json::json!({"operation": id});
            conn.execute(
                "INSERT INTO operations \
                 (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,\
                  status,retry_count,max_retries,accepted_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,'accepted',0,3,?7)",
                params![
                    id,
                    kind,
                    vm_id,
                    volume_id,
                    canonical_request_fingerprint(&request).unwrap(),
                    canonical_json(&request).unwrap(),
                    accepted_at
                ],
            )
            .unwrap();
        };
        insert_operation(
            "op-v12-vm",
            "create_vm",
            Some("vm-legacy"),
            None,
            "2026-01-02T00:00:00Z",
        );
        insert_operation(
            "op-v12-restore-volume",
            "restore_volume",
            None,
            Some("vol-restore"),
            "2026-01-01T00:00:00Z",
        );
        insert_operation(
            "op-v12-snapshot-vm",
            "snapshot_vm",
            Some("vm-legacy"),
            None,
            "2026-01-03T00:00:00Z",
        );
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(conn);

        let store = CoreStore::open_existing(&path).unwrap();
        let user_version: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(user_version, MIGRATIONS.last().unwrap().version);
        assert_eq!(user_version, MIGRATIONS.last().unwrap().version);

        let ordered: Vec<String> = store
            .conn
            .prepare("SELECT operation_id FROM operations ORDER BY rowid")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(
            ordered,
            vec!["op-v12-vm", "op-v12-restore-volume", "op-v12-snapshot-vm"]
        );

        let index_names: Vec<String> = store
            .conn
            .prepare("SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='operations' AND sql IS NOT NULL ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(
            index_names,
            vec![
                "operations_listing_idx",
                "operations_recovery_idx",
                "operations_vm_id_idx",
                "operations_volume_id_idx",
                "operations_volume_recovery_idx",
            ]
        );

        let empty_request = serde_json::json!({});
        let empty_fingerprint = canonical_request_fingerprint(&empty_request).unwrap();
        let empty_request_json = canonical_json(&empty_request).unwrap();
        let insert_subject =
            |op_id: &str, kind: &str, vm_id: Option<&str>, volume_id: Option<&str>| {
                store.conn.execute(
                    "INSERT INTO operations \
                 (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,\
                  status,retry_count,max_retries) \
                 VALUES (?1,?2,?3,?4,?5,?6,'accepted',0,3)",
                    params![
                        op_id,
                        kind,
                        vm_id,
                        volume_id,
                        empty_fingerprint,
                        empty_request_json
                    ],
                )
            };
        assert!(
            insert_subject(
                "op-restore-snapshot-ok",
                "restore_snapshot",
                Some("vm-legacy"),
                None
            )
            .is_ok(),
            "restore_snapshot with a VM subject must satisfy the 0013 CHECK"
        );
        assert!(
            insert_subject(
                "op-restore-snapshot-volume",
                "restore_snapshot",
                None,
                Some("vol-legacy")
            )
            .is_err(),
            "restore_snapshot with a volume subject must be rejected"
        );
        assert!(
            insert_subject(
                "op-restore-snapshot-both",
                "restore_snapshot",
                Some("vm-legacy"),
                Some("vol-legacy")
            )
            .is_err(),
            "restore_snapshot with both subjects must be rejected"
        );
        assert!(
            insert_subject(
                "op-restore-snapshot-neither",
                "restore_snapshot",
                None,
                None
            )
            .is_err(),
            "restore_snapshot with neither subject must be rejected"
        );
        assert!(
            insert_subject(
                "op-restore-volume-still-ok",
                "restore_volume",
                None,
                Some("vol-restore")
            )
            .is_ok(),
            "restore_volume from 0012 must remain accepted"
        );
        assert!(
            insert_subject(
                "op-snapshot-vm-still-ok",
                "snapshot_vm",
                Some("vm-legacy"),
                None
            )
            .is_ok(),
            "snapshot_vm from prior migrations must remain accepted"
        );
        assert!(
            insert_subject("op-bogus", "bogus_operation", Some("vm-legacy"), None).is_err(),
            "an unrecognized operation kind must be rejected"
        );
        drop(store);
        CoreStore::open_existing(&path).unwrap();
    }

    #[test]
    fn migration_0014_preserves_rows_children_indexes_and_checks_pause_resume_kind() {
        let (_directory, path, store) = new_store();
        drop(store);
        rewind_to_version_thirteen(&path);

        let conn = Connection::open(&path).unwrap();
        configure(&conn).unwrap();
        let legacy = vm("vm-legacy", 1);
        let mut second = vm("vm-second", 1);
        second.storage.clear();
        second.networks.clear();
        for definition in [&legacy, &second] {
            conn.execute(
                "INSERT INTO vms (vm_id,definition_json,requested_power_state,observed_power_state,resource_version) VALUES (?1,?2,'stopped','unknown',1)",
                params![
                    definition.id.as_str(),
                    serde_json::to_string(definition).unwrap()
                ],
            )
            .unwrap();
        }
        insert_attachments(&conn, &legacy).unwrap();
        let insert_operation = |id: &str,
                                kind: &str,
                                vm_id: Option<&str>,
                                volume_id: Option<&str>,
                                accepted_at: &str| {
            let request = serde_json::json!({"operation": id});
            conn.execute(
                "INSERT INTO operations \
                 (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,\
                  status,retry_count,max_retries,accepted_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,'accepted',0,3,?7)",
                params![
                    id,
                    kind,
                    vm_id,
                    volume_id,
                    canonical_request_fingerprint(&request).unwrap(),
                    canonical_json(&request).unwrap(),
                    accepted_at
                ],
            )
            .unwrap();
        };
        insert_operation(
            "op-v13-vm",
            "create_vm",
            Some("vm-legacy"),
            None,
            "2026-01-02T00:00:00Z",
        );
        insert_operation(
            "op-v13-restore-volume",
            "restore_volume",
            None,
            Some("vol-restore"),
            "2026-01-01T00:00:00Z",
        );
        insert_operation(
            "op-v13-restore-snapshot",
            "restore_snapshot",
            Some("vm-legacy"),
            None,
            "2026-01-03T00:00:00Z",
        );
        conn.execute(
            "INSERT INTO operation_steps (operation_id,step_index,name,status) \
             VALUES ('op-v13-vm',0,'step','pending')",
            [],
        )
        .unwrap();
        let vm_fingerprint: String = conn
            .query_row(
                "SELECT request_fingerprint FROM operations WHERE operation_id='op-v13-vm'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO idempotency_keys \
             (scope,idempotency_key,request_fingerprint,operation_id,accepted_resource_version) \
             VALUES ('scope','key',?1,'op-v13-vm',1)",
            params![vm_fingerprint],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO events (event_id,sequence,operation_id,vm_id,kind,payload_json) \
             VALUES ('evt-1',1,'op-v13-vm','vm-legacy','test','{}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ownership_markers (vm_id,owner_id,ownership,recovery,marker_version) \
             VALUES ('vm-legacy','owner-1','cell_hv','owned_recoverable',1)",
            [],
        )
        .unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(conn);

        let store = CoreStore::open_existing(&path).unwrap();
        let user_version: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(user_version, MIGRATIONS.last().unwrap().version);
        assert_eq!(user_version, MIGRATIONS.last().unwrap().version);

        let vm_order: Vec<String> = store
            .conn
            .prepare("SELECT vm_id FROM vms ORDER BY rowid")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(vm_order, vec!["vm-legacy", "vm-second"]);

        let ordered: Vec<String> = store
            .conn
            .prepare("SELECT operation_id FROM operations ORDER BY rowid")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(
            ordered,
            vec![
                "op-v13-vm",
                "op-v13-restore-volume",
                "op-v13-restore-snapshot"
            ]
        );
        assert_eq!(
            store
                .conn
                .query_row("SELECT count(*) FROM attachments", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            2
        );
        assert_eq!(
            store
                .conn
                .query_row("SELECT count(*) FROM operation_steps", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .conn
                .query_row("SELECT count(*) FROM idempotency_keys", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .conn
                .query_row("SELECT count(*) FROM events", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .conn
                .query_row("SELECT count(*) FROM ownership_markers", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap(),
            1
        );
        let fk_violations: i64 = store
            .conn
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(fk_violations, 0, "the rebuild must keep FK children valid");

        let index_names: Vec<String> = store
            .conn
            .prepare("SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='operations' AND sql IS NOT NULL ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(
            index_names,
            vec![
                "operations_listing_idx",
                "operations_recovery_idx",
                "operations_vm_id_idx",
                "operations_volume_id_idx",
                "operations_volume_recovery_idx",
            ]
        );

        let empty_request = serde_json::json!({});
        let empty_fingerprint = canonical_request_fingerprint(&empty_request).unwrap();
        let empty_request_json = canonical_json(&empty_request).unwrap();
        let insert_subject =
            |op_id: &str, kind: &str, vm_id: Option<&str>, volume_id: Option<&str>| {
                store.conn.execute(
                    "INSERT INTO operations \
                 (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,\
                  status,retry_count,max_retries) \
                 VALUES (?1,?2,?3,?4,?5,?6,'accepted',0,3)",
                    params![
                        op_id,
                        kind,
                        vm_id,
                        volume_id,
                        empty_fingerprint,
                        empty_request_json
                    ],
                )
            };
        for kind in ["pause_vm", "resume_vm"] {
            assert!(
                insert_subject(&format!("op-{kind}-ok"), kind, Some("vm-legacy"), None).is_ok(),
                "{kind} with a VM subject must satisfy the 0014 CHECK"
            );
            assert!(
                insert_subject(&format!("op-{kind}-volume"), kind, None, Some("vol-legacy"))
                    .is_err(),
                "{kind} with a volume subject must be rejected"
            );
            assert!(
                insert_subject(
                    &format!("op-{kind}-both"),
                    kind,
                    Some("vm-legacy"),
                    Some("vol-legacy")
                )
                .is_err(),
                "{kind} with both subjects must be rejected"
            );
            assert!(
                insert_subject(&format!("op-{kind}-neither"), kind, None, None).is_err(),
                "{kind} with neither subject must be rejected"
            );
        }
        assert!(
            insert_subject(
                "op-restore-snapshot-still-ok",
                "restore_snapshot",
                Some("vm-legacy"),
                None
            )
            .is_ok(),
            "restore_snapshot from 0013 must remain accepted"
        );
        assert!(
            insert_subject(
                "op-restore-snapshot-volume",
                "restore_snapshot",
                None,
                Some("vol-legacy")
            )
            .is_err(),
            "restore_snapshot with a volume subject must still be rejected"
        );
        assert!(
            insert_subject(
                "op-restore-volume-still-ok",
                "restore_volume",
                None,
                Some("vol-restore")
            )
            .is_ok(),
            "restore_volume from 0012 must remain accepted"
        );
        assert!(
            insert_subject("op-bogus", "bogus_operation", Some("vm-legacy"), None).is_err(),
            "an unrecognized operation kind must be rejected"
        );

        // 0014 extends `vms.requested_power_state` with `paused` while still
        // rejecting unrecognized values.
        let mut paused = vm("vm-paused", 1);
        paused.storage.clear();
        paused.networks.clear();
        let mut paused_json = serde_json::to_value(&paused).unwrap();
        paused_json["requested_power_state"] = serde_json::json!("paused");
        assert!(store
            .conn
            .execute(
                "INSERT INTO vms (vm_id,definition_json,requested_power_state,observed_power_state,resource_version) VALUES ('vm-paused',?1,'paused','unknown',1)",
                params![serde_json::to_string(&paused_json).unwrap()],
            )
            .is_ok());
        assert!(store
            .conn
            .execute(
                "INSERT INTO vms (vm_id,definition_json,requested_power_state,observed_power_state,resource_version) VALUES ('vm-bogus',?1,'bogus','unknown',1)",
                params![serde_json::to_string(&paused).unwrap()],
            )
            .is_err());
        drop(store);
        CoreStore::open_existing(&path).unwrap();
    }

    #[test]
    fn pause_resume_operations_roundtrip_claims_and_reopen() {
        let (_directory, path, mut store) = new_store();
        let original = vm("vm-pause", 1);
        store.create_vm(&original).unwrap();
        let pause_request = serde_json::json!({
            "command": {
                "command": "pause_vm",
                "vm_id": "vm-pause"
            },
            "expected_vm_version": 2
        });
        let pause_operation = Operation {
            id: OperationId::new("op-pause-store").unwrap(),
            kind: OperationKind::PauseVm,
            subject: OperationSubject::Vm(VmId::new("vm-pause").unwrap()),
            status: OperationStatus::Accepted,
            request_fingerprint: canonical_request_fingerprint(&pause_request).unwrap(),
            attempt_count: 0,
            max_attempts: 3,
        };
        let mut paused = vm("vm-pause", 2);
        paused.requested_power_state = RequestedPowerState::Paused;
        let accepted = store
            .accept_operation(&AcceptOperation {
                operation: &pause_operation,
                request: &pause_request,
                desired_vm: Some(&paused),
                metadata: &test_metadata(),
                idempotency_scope: "pause-tests",
                idempotency_key: &IdempotencyKey::new("pause").unwrap(),
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.operation.kind, OperationKind::PauseVm);
        assert_eq!(store.get_vm(&original.id).unwrap(), paused);
        store
            .claim_operation(&pause_operation.id, "pause-attempt")
            .unwrap();
        store
            .persist_terminal_operation(
                &pause_operation.id,
                "pause-attempt",
                OperationStatus::Succeeded,
                None,
                None,
            )
            .unwrap();

        let resume_request = serde_json::json!({
            "command": {
                "command": "resume_vm",
                "vm_id": "vm-pause"
            },
            "expected_vm_version": 3
        });
        let resume_operation = Operation {
            id: OperationId::new("op-resume-store").unwrap(),
            kind: OperationKind::ResumeVm,
            subject: OperationSubject::Vm(VmId::new("vm-pause").unwrap()),
            status: OperationStatus::Accepted,
            request_fingerprint: canonical_request_fingerprint(&resume_request).unwrap(),
            attempt_count: 0,
            max_attempts: 3,
        };
        let mut running = vm("vm-pause", 3);
        running.requested_power_state = RequestedPowerState::Running;
        let accepted = store
            .accept_operation(&AcceptOperation {
                operation: &resume_operation,
                request: &resume_request,
                desired_vm: Some(&running),
                metadata: &test_metadata(),
                idempotency_scope: "resume-tests",
                idempotency_key: &IdempotencyKey::new("resume").unwrap(),
                expected_vm_version: Some(version(2)),
            })
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.operation.kind, OperationKind::ResumeVm);
        assert_eq!(store.get_vm(&original.id).unwrap(), running);
        store
            .claim_operation(&resume_operation.id, "resume-attempt")
            .unwrap();
        store
            .persist_terminal_operation(
                &resume_operation.id,
                "resume-attempt",
                OperationStatus::Succeeded,
                None,
                None,
            )
            .unwrap();
        drop(store);

        let reopened = CoreStore::open_existing(&path).unwrap();
        assert_eq!(reopened.get_vm(&original.id).unwrap(), running);
        let pause_entry = reopened
            .operation_entry(&OperationId::new("op-pause-store").unwrap())
            .unwrap();
        assert_eq!(pause_entry.operation.kind, OperationKind::PauseVm);
        assert_eq!(pause_entry.operation.status, OperationStatus::Succeeded);
        let resume_entry = reopened
            .operation_entry(&OperationId::new("op-resume-store").unwrap())
            .unwrap();
        assert_eq!(resume_entry.operation.kind, OperationKind::ResumeVm);
        assert_eq!(resume_entry.operation.status, OperationStatus::Succeeded);
    }

    #[test]
    fn restore_snapshot_operation_roundtrips_claims_and_reopens() {
        let (_directory, path, mut store) = new_store();
        let original = vm("vm-restore", 1);
        store.create_vm(&original).unwrap();
        let request = serde_json::json!({
            "command": {
                "command": "restore_snapshot",
                "vm_id": "vm-restore",
                "snapshot_path": "/var/lib/chv/runtime/vms/vm-restore/snapshots/snap-1",
                "expected_generation": 1
            },
            "expected_vm_version": 1
        });
        let operation = Operation {
            id: OperationId::new("op-restore-snapshot-store").unwrap(),
            kind: OperationKind::RestoreSnapshot,
            subject: OperationSubject::Vm(VmId::new("vm-restore").unwrap()),
            status: OperationStatus::Accepted,
            request_fingerprint: canonical_request_fingerprint(&request).unwrap(),
            attempt_count: 0,
            max_attempts: 3,
        };
        let accepted = store
            .accept_operation(&AcceptOperation {
                operation: &operation,
                request: &request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "vm-restore-tests",
                idempotency_key: &IdempotencyKey::new("restore-snapshot").unwrap(),
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.operation.kind, OperationKind::RestoreSnapshot);
        assert_eq!(
            accepted.operation.subject,
            OperationSubject::Vm(VmId::new("vm-restore").unwrap())
        );
        assert_eq!(
            accepted.operation.vm_id(),
            Some(&VmId::new("vm-restore").unwrap())
        );
        // Journal-only: no desired VM state write or version bump.
        assert_eq!(store.get_vm(&original.id).unwrap(), original);
        store
            .claim_operation(&operation.id, "restore-snapshot-attempt")
            .unwrap();
        store
            .persist_terminal_operation(
                &operation.id,
                "restore-snapshot-attempt",
                OperationStatus::Succeeded,
                None,
                None,
            )
            .unwrap();
        drop(store);

        let reopened = CoreStore::open_existing(&path).unwrap();
        let entry = reopened
            .operation_entry(&OperationId::new("op-restore-snapshot-store").unwrap())
            .unwrap();
        assert_eq!(entry.operation.kind, OperationKind::RestoreSnapshot);
        assert_eq!(
            entry.operation.subject,
            OperationSubject::Vm(VmId::new("vm-restore").unwrap())
        );
        assert_eq!(entry.operation.status, OperationStatus::Succeeded);
        assert_eq!(entry.request, request);
    }

    #[test]
    fn restore_snapshot_version_is_checked_at_acceptance() {
        let (_directory, _path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        let request = serde_json::json!({
            "command": {
                "command": "restore_snapshot",
                "vm_id": "vm-1",
                "snapshot_path": "snap-1",
                "expected_generation": 2
            },
            "expected_vm_version": 2,
        });
        let operation = Operation {
            id: OperationId::new("op-restore-snapshot-stale").unwrap(),
            kind: OperationKind::RestoreSnapshot,
            subject: OperationSubject::Vm(VmId::new("vm-1").unwrap()),
            status: OperationStatus::Accepted,
            request_fingerprint: canonical_request_fingerprint(&request).unwrap(),
            attempt_count: 0,
            max_attempts: 3,
        };
        let error = store
            .accept_operation(&AcceptOperation {
                operation: &operation,
                request: &request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "restore-snapshot-tests",
                idempotency_key: &IdempotencyKey::new("restore-snapshot-stale").unwrap(),
                expected_vm_version: Some(version(2)),
            })
            .expect_err("a stale restore snapshot version must be refused");
        assert!(
            matches!(
                error,
                StoreError::StaleVersion {
                    kind: "vm",
                    expected: 2,
                    actual: 1,
                    ..
                }
            ),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn resize_volume_operation_roundtrips_claims_and_reopens() {
        let (_directory, path, mut store) = new_store();
        let request = serde_json::json!({
            "command": {
                "command": "resize_volume",
                "volume_id": "vol-store-resize",
                "source_generation": 3,
                "expected_generation": 2,
                "backend_class": "local",
                "size_bytes": 8192,
                "current_size_bytes": 4096,
                "image_type": "raw",
                "migratable": true,
                "nfs_mount_path": null,
                "nfs_fsid": null,
                "owner_id": "u-operator",
                "volume_kind": "data"
            },
            "expected_vm_version": null
        });
        let operation = volume_operation(
            "op-resize-store",
            OperationKind::ResizeVolume,
            "vol-store-resize",
            &request,
        );
        let accepted = store
            .accept_operation(&AcceptOperation {
                operation: &operation,
                request: &request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "volume-tests",
                idempotency_key: &IdempotencyKey::new("volume-resize").unwrap(),
                expected_vm_version: None,
            })
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.operation.kind, OperationKind::ResizeVolume);
        assert_eq!(
            accepted.operation.subject,
            OperationSubject::Volume(VolumeId::new("vol-store-resize").unwrap())
        );
        assert_eq!(accepted.operation.vm_id(), None);
        store
            .claim_operation(&operation.id, "resize-attempt")
            .unwrap();
        store
            .persist_terminal_operation(
                &operation.id,
                "resize-attempt",
                OperationStatus::Succeeded,
                None,
                None,
            )
            .unwrap();
        drop(store);

        let reopened = CoreStore::open_existing(&path).unwrap();
        let entry = reopened
            .operation_entry(&OperationId::new("op-resize-store").unwrap())
            .unwrap();
        assert_eq!(entry.operation.kind, OperationKind::ResizeVolume);
        assert_eq!(
            entry.operation.subject,
            OperationSubject::Volume(VolumeId::new("vol-store-resize").unwrap())
        );
        assert_eq!(entry.operation.status, OperationStatus::Succeeded);
        assert_eq!(entry.request, request);
    }

    #[test]
    fn resize_volume_attached_validation_fails_closed_for_missing_deleted_and_ambiguous_owners() {
        let (_directory, _path, mut store) = new_store();
        store.create_vm(&vm("vm-attached", 1)).unwrap();
        store.create_vm(&vm("vm-second", 1)).unwrap();
        store
            .conn
            .execute(
                "UPDATE vms SET requested_power_state='stopped', observed_power_state='stopped' WHERE vm_id='vm-attached'",
                [],
            )
            .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO attachments (attachment_id,vm_id,kind,provider_ref,requested_state,observed_state,resource_version) VALUES ('disk-a','vm-attached','storage','vol-attached','attached','unknown',1)",
                [],
            )
            .unwrap();

        // Direct store validation and accept both prove the single stopped owner.
        store
            .validate_volume_resize_attachment("vol-attached", Some("vm-attached"))
            .expect("stopped attached owner");
        let request = serde_json::json!({
            "command": {
                "command": "resize_volume",
                "volume_id": "vol-attached",
                "source_generation": 3,
                "expected_generation": 3,
                "backend_class": "local",
                "size_bytes": 8192,
                "current_size_bytes": 4096,
                "image_type": "raw",
                "migratable": true,
                "nfs_mount_path": null,
                "nfs_fsid": null,
                "owner_id": "u-operator",
                "volume_kind": "data",
                "attached_vm_id": "vm-attached"
            },
            "expected_vm_version": null
        });
        let operation = volume_operation(
            "op-resize-attached-store",
            OperationKind::ResizeVolume,
            "vol-attached",
            &request,
        );
        let accepted = store
            .accept_operation(&AcceptOperation {
                operation: &operation,
                request: &request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "volume-tests",
                idempotency_key: &IdempotencyKey::new("volume-resize-attached").unwrap(),
                expected_vm_version: None,
            })
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);

        let expect_code = |result: Result<()>, code: &str| {
            let error = result.expect_err(code);
            assert!(
                matches!(
                    &error,
                    StoreError::InvalidDomain(message) if message.starts_with(&format!("{code}:"))
                ),
                "expected {code}, got {error:?}"
            );
        };
        expect_code(
            store.validate_volume_resize_attachment("vol-attached", None),
            "RESIZE_ATTACHED_VM_REQUIRED",
        );
        expect_code(
            store.validate_volume_resize_attachment("vol-attached", Some("vm-second")),
            "RESIZE_ATTACHED_VM_MISMATCH",
        );
        expect_code(
            store.validate_volume_resize_attachment("vol-detached", Some("vm-attached")),
            "RESIZE_ATTACHED_VM_MISMATCH",
        );

        // Two durable storage owners for the same backing is ambiguous.
        store
            .conn
            .execute(
                "INSERT INTO attachments (attachment_id,vm_id,kind,provider_ref,requested_state,observed_state,resource_version) VALUES ('disk-b','vm-second','storage','vol-attached','attached','unknown',1)",
                [],
            )
            .unwrap();
        expect_code(
            store.validate_volume_resize_attachment("vol-attached", Some("vm-attached")),
            "RESIZE_ATTACHMENT_AMBIGUOUS",
        );
        // The transactional accept path repeats the same fail-closed check.
        let ambiguous_request = serde_json::json!({
            "command": {
                "command": "resize_volume",
                "volume_id": "vol-attached",
                "source_generation": 3,
                "expected_generation": 3,
                "backend_class": "local",
                "size_bytes": 8192,
                "current_size_bytes": 4096,
                "image_type": "raw",
                "migratable": true,
                "nfs_mount_path": null,
                "nfs_fsid": null,
                "owner_id": "u-operator",
                "volume_kind": "data",
                "attached_vm_id": "vm-attached"
            },
            "expected_vm_version": null
        });
        let ambiguous_operation = volume_operation(
            "op-resize-attached-ambiguous",
            OperationKind::ResizeVolume,
            "vol-attached",
            &ambiguous_request,
        );
        let error = store
            .accept_operation(&AcceptOperation {
                operation: &ambiguous_operation,
                request: &ambiguous_request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "volume-tests",
                idempotency_key: &IdempotencyKey::new("volume-resize-attached-ambiguous").unwrap(),
                expected_vm_version: None,
            })
            .expect_err("ambiguous accept must roll back");
        assert!(
            matches!(
                &error,
                StoreError::InvalidDomain(message)
                    if message.starts_with("RESIZE_ATTACHMENT_AMBIGUOUS:")
            ),
            "unexpected error: {error:?}"
        );

        // A tombstoned/deleted VM is refused as not found.
        store
            .conn
            .execute("DELETE FROM attachments WHERE vm_id='vm-second'", [])
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE vms SET deleted_at='2026-01-01T00:00:00Z' WHERE vm_id='vm-attached'",
                [],
            )
            .unwrap();
        expect_code(
            store.validate_volume_resize_attachment("vol-attached", Some("vm-attached")),
            "RESIZE_VM_NOT_FOUND",
        );
    }

    #[test]
    fn delete_volume_operation_roundtrips_claims_and_reopens() {
        let (_directory, path, mut store) = new_store();
        let request = serde_json::json!({
            "command": {
                "command": "delete_volume",
                "volume_id": "vol-store-delete",
                "source_generation": 8,
                "expected_generation": 7,
                "backend_class": "local",
                "nfs_mount_path": null,
                "nfs_fsid": null,
                "image_type": null,
                "migratable": null,
                "owner_id": "u-operator",
                "volume_kind": "data"
            },
            "expected_vm_version": null
        });
        let operation = volume_operation(
            "op-delete-store",
            OperationKind::DeleteVolume,
            "vol-store-delete",
            &request,
        );
        let accepted = store
            .accept_operation(&AcceptOperation {
                operation: &operation,
                request: &request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "volume-tests",
                idempotency_key: &IdempotencyKey::new("volume-delete").unwrap(),
                expected_vm_version: None,
            })
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.operation.kind, OperationKind::DeleteVolume);
        assert_eq!(
            accepted.operation.subject,
            OperationSubject::Volume(VolumeId::new("vol-store-delete").unwrap())
        );
        assert_eq!(accepted.operation.vm_id(), None);
        store
            .claim_operation(&operation.id, "delete-attempt")
            .unwrap();
        store
            .persist_terminal_operation(
                &operation.id,
                "delete-attempt",
                OperationStatus::Succeeded,
                None,
                None,
            )
            .unwrap();
        drop(store);

        let reopened = CoreStore::open_existing(&path).unwrap();
        let entry = reopened
            .operation_entry(&OperationId::new("op-delete-store").unwrap())
            .unwrap();
        assert_eq!(entry.operation.kind, OperationKind::DeleteVolume);
        assert_eq!(
            entry.operation.subject,
            OperationSubject::Volume(VolumeId::new("vol-store-delete").unwrap())
        );
        assert_eq!(entry.operation.status, OperationStatus::Succeeded);
        assert_eq!(entry.request, request);
    }

    // ---- P7-3 migration operation substrate -------------------------------

    fn migration_operation(
        id: &str,
        kind: OperationKind,
        vm_id: &str,
        request: &serde_json::Value,
    ) -> Operation {
        Operation {
            id: OperationId::new(id).unwrap(),
            kind,
            subject: OperationSubject::Vm(VmId::new(vm_id).unwrap()),
            status: OperationStatus::Accepted,
            request_fingerprint: canonical_request_fingerprint(request).unwrap(),
            attempt_count: 0,
            max_attempts: 3,
        }
    }

    fn migration_metadata(legacy_generation: Option<u64>) -> OperationRequestMetadata {
        OperationRequestMetadata {
            requested_by: "test-requester".to_owned(),
            external_operation_id: "external-migration".to_owned(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn accept_source_migration(
        store: &mut CoreStore,
        migration_id: &str,
        vm_id: &str,
        operation_id: &str,
        key: &str,
        request: &serde_json::Value,
        expected_vm_version: u64,
        metadata: &OperationRequestMetadata,
        placement_generation: u64,
        handoff_epoch: u64,
    ) -> Result<AcceptedOperation> {
        let operation = migration_operation(operation_id, OperationKind::MigrateVm, vm_id, request);
        let migration_id = MigrationId::new(migration_id).unwrap();
        let vm_id = VmId::new(vm_id).unwrap();
        let peer = HostId::new("peer-node-2").unwrap();
        let receiver_url = "tcp://10.0.0.2:49152";
        let idempotency_key = IdempotencyKey::new(key).unwrap();
        store.accept_migration_operation(&AcceptMigration {
            operation: &operation,
            request,
            metadata,
            idempotency_scope: "migration-tests",
            idempotency_key: &idempotency_key,
            expected_vm_version: Some(version(expected_vm_version)),
            migration: MigrationAccept::Migrate {
                migration_id: &migration_id,
                vm_id: &vm_id,
                role: MigrationRole::Source,
                peer_node_id: &peer,
                mode: MigrationMode::SharedStorageMemory,
                placement_generation: version(placement_generation),
                handoff_epoch: version(handoff_epoch),
                receiver_url,
                destination_definition: None,
            },
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn accept_destination_migration(
        store: &mut CoreStore,
        migration_id: &str,
        vm_id: &str,
        operation_id: &str,
        key: &str,
        request: &serde_json::Value,
        expected_vm_version: u64,
        metadata: &OperationRequestMetadata,
        placement_generation: u64,
        handoff_epoch: u64,
    ) -> Result<AcceptedOperation> {
        let operation = migration_operation(operation_id, OperationKind::MigrateVm, vm_id, request);
        let migration_id = MigrationId::new(migration_id).unwrap();
        let vm_id = VmId::new(vm_id).unwrap();
        let peer = HostId::new("peer-node-1").unwrap();
        let receiver_url = "tcp://10.0.0.1:49200";
        let idempotency_key = IdempotencyKey::new(key).unwrap();
        store.accept_migration_operation(&AcceptMigration {
            operation: &operation,
            request,
            metadata,
            idempotency_scope: "migration-tests",
            idempotency_key: &idempotency_key,
            expected_vm_version: Some(version(expected_vm_version)),
            migration: MigrationAccept::Migrate {
                migration_id: &migration_id,
                vm_id: &vm_id,
                role: MigrationRole::Destination,
                peer_node_id: &peer,
                mode: MigrationMode::SharedStorageMemory,
                placement_generation: version(placement_generation),
                handoff_epoch: version(handoff_epoch),
                receiver_url,
                destination_definition: None,
            },
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn accept_cancel_migration(
        store: &mut CoreStore,
        migration_id: &str,
        vm_id: &str,
        target_role: MigrationRole,
        key: &str,
        request: &serde_json::Value,
        expected_vm_version: u64,
        placement_generation: u64,
        handoff_epoch: u64,
    ) -> Result<AcceptedOperation> {
        let cancel_id =
            migration_cancel_operation_id(&MigrationId::new(migration_id).unwrap(), target_role)
                .unwrap();
        let target_id =
            migration_operation_id(&MigrationId::new(migration_id).unwrap(), target_role).unwrap();
        let operation = migration_operation(
            cancel_id.as_str(),
            OperationKind::CancelMigration,
            vm_id,
            request,
        );
        let migration_id = MigrationId::new(migration_id).unwrap();
        let vm_id = VmId::new(vm_id).unwrap();
        let idempotency_key = IdempotencyKey::new(key).unwrap();
        let metadata = migration_metadata(None);
        store.accept_migration_operation(&AcceptMigration {
            operation: &operation,
            request,
            metadata: &metadata,
            idempotency_scope: "migration-tests",
            idempotency_key: &idempotency_key,
            expected_vm_version: Some(version(expected_vm_version)),
            migration: MigrationAccept::Cancel {
                migration_id: &migration_id,
                vm_id: &vm_id,
                target_role,
                target_operation_id: &target_id,
                placement_generation: version(placement_generation),
                handoff_epoch: version(handoff_epoch),
            },
        })
    }

    #[test]
    fn migration_acceptance_replays_and_fences_conflicts() {
        let (_directory, _path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        let request = serde_json::json!({"migration": "m-1"});
        let metadata = migration_metadata(None);
        let source_op = "migration:m-1:source";
        let accepted = accept_source_migration(
            &mut store, "m-1", "vm-1", source_op, "key-m-1", &request, 1, &metadata, 3, 4,
        )
        .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.operation.kind, OperationKind::MigrateVm);
        let record = store
            .migration_record(&MigrationId::new("m-1").unwrap(), MigrationRole::Source)
            .unwrap()
            .expect("migration record");
        assert_eq!(record.operation_id.as_str(), source_op);
        assert_eq!(record.peer_node_id.as_str(), "peer-node-2");
        assert_eq!(record.placement_generation, version(3));
        assert_eq!(record.handoff_epoch, version(4));
        assert_eq!(record.receiver_url, "tcp://10.0.0.2:49152");
        assert_eq!(record.local_phase, MigrationPhase::Accepted);
        assert!(record.active);

        let replay = accept_source_migration(
            &mut store, "m-1", "vm-1", source_op, "key-m-1", &request, 1, &metadata, 3, 4,
        )
        .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation, accepted.operation);
        assert_eq!(store.list_migration_records().unwrap().len(), 1);
        assert_eq!(
            store
                .operation_entry(&OperationId::new(source_op).unwrap())
                .unwrap()
                .request,
            request
        );

        // Same idempotency key with a different request payload conflicts.
        let changed =
            serde_json::json!({"migration": "m-1", "receiver_url": "tcp://10.0.0.9:49152"});
        let changed_operation =
            migration_operation(source_op, OperationKind::MigrateVm, "vm-1", &changed);
        let changed_key = IdempotencyKey::new("key-m-1").unwrap();
        let migration_id = MigrationId::new("m-1").unwrap();
        let vm_id = VmId::new("vm-1").unwrap();
        let peer = HostId::new("peer-node-2").unwrap();
        let conflict = store
            .accept_migration_operation(&AcceptMigration {
                operation: &changed_operation,
                request: &changed,
                metadata: &metadata,
                idempotency_scope: "migration-tests",
                idempotency_key: &changed_key,
                expected_vm_version: Some(version(1)),
                migration: MigrationAccept::Migrate {
                    migration_id: &migration_id,
                    vm_id: &vm_id,
                    role: MigrationRole::Source,
                    peer_node_id: &peer,
                    mode: MigrationMode::SharedStorageMemory,
                    placement_generation: version(3),
                    handoff_epoch: version(4),
                    receiver_url: "tcp://10.0.0.2:49152",
                    destination_definition: None,
                },
            })
            .unwrap_err();
        assert!(matches!(conflict, StoreError::IdempotencyConflict { .. }));
        assert_eq!(store.list_migration_records().unwrap().len(), 1);

        // Expected VM resource version fence.
        let stale_request = serde_json::json!({"migration": "m-stale"});
        let stale = accept_source_migration(
            &mut store,
            "m-stale",
            "vm-1",
            "migration:m-stale:source",
            "key-stale",
            &stale_request,
            2,
            &metadata,
            3,
            4,
        )
        .unwrap_err();
        assert!(matches!(
            stale,
            StoreError::StaleVersion {
                kind: "vm",
                expected: 2,
                actual: 1,
                ..
            }
        ));
        assert!(store
            .migration_record(&MigrationId::new("m-stale").unwrap(), MigrationRole::Source)
            .unwrap()
            .is_none());

        // One active migration per VM is enforced across roles.
        let destination_request = serde_json::json!({"migration": "m-2"});
        let destination_operation = migration_operation(
            "migration:m-2:destination",
            OperationKind::MigrateVm,
            "vm-1",
            &destination_request,
        );
        let m2 = MigrationId::new("m-2").unwrap();
        let peer = HostId::new("peer-node-2").unwrap();
        let key = IdempotencyKey::new("key-m-2").unwrap();
        let active_conflict = store
            .accept_migration_operation(&AcceptMigration {
                operation: &destination_operation,
                request: &destination_request,
                metadata: &metadata,
                idempotency_scope: "migration-tests",
                idempotency_key: &key,
                expected_vm_version: Some(version(1)),
                migration: MigrationAccept::Migrate {
                    migration_id: &m2,
                    vm_id: &vm_id,
                    role: MigrationRole::Destination,
                    peer_node_id: &peer,
                    mode: MigrationMode::SharedStorageMemory,
                    placement_generation: version(3),
                    handoff_epoch: version(4),
                    receiver_url: "tcp://10.0.0.2:49152",
                    destination_definition: None,
                },
            })
            .unwrap_err();
        assert!(matches!(
            active_conflict,
            StoreError::Conflict {
                kind: "migration",
                ..
            }
        ));

        // Deterministic operation-id binding and receiver URL validation.
        let wrong_id = accept_source_migration(
            &mut store,
            "m-wrong-id",
            "vm-1",
            "migration:m-wrong-id:destination",
            "key-wrong-id",
            &serde_json::json!({"migration": "m-wrong-id"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap_err();
        assert!(matches!(wrong_id, StoreError::InvalidDomain(_)));
        for bad_url in [
            "tcp://127.0.0.1:49152",
            "tcp://255.255.255.255:49152",
            "tcp://169.254.1.2:49152",
            "tcp://10.0.0.2:+49152",
            "tcp://10.0.0.2:049152",
        ] {
            let invalid_url = store
                .accept_migration_operation(&AcceptMigration {
                    operation: &migration_operation(
                        "migration:m-url:source",
                        OperationKind::MigrateVm,
                        "vm-1",
                        &serde_json::json!({"migration": "m-url"}),
                    ),
                    request: &serde_json::json!({"migration": "m-url"}),
                    metadata: &metadata,
                    idempotency_scope: "migration-tests",
                    idempotency_key: &IdempotencyKey::new("key-url").unwrap(),
                    expected_vm_version: Some(version(1)),
                    migration: MigrationAccept::Migrate {
                        migration_id: &MigrationId::new("m-url").unwrap(),
                        vm_id: &vm_id,
                        role: MigrationRole::Source,
                        peer_node_id: &peer,
                        mode: MigrationMode::SharedStorageMemory,
                        placement_generation: version(3),
                        handoff_epoch: version(4),
                        receiver_url: bad_url,
                        destination_definition: None,
                    },
                })
                .unwrap_err();
            assert!(
                invalid_url
                    .to_string()
                    .contains("MIGRATION_NETWORK_UNISOLATED"),
                "{bad_url}: {invalid_url:?}"
            );
        }

        // A raw shared-storage request carrying pause_first=true is refused
        // with the exact contract code before journaling.
        let pause_request = serde_json::json!({
            "command": {
                "command": "migrate_vm",
                "migration_id": "m-pause",
                "vm_id": "vm-1",
                "role": "source",
                "peer_node_id": "peer-node-2",
                "mode": "shared_storage_memory",
                "expected_placement_generation": 3,
                "handoff_epoch": 4,
                "receiver_url": "tcp://10.0.0.2:49152",
                "pause_first": true
            },
            "expected_vm_version": 1
        });
        let pause_operation = migration_operation(
            "migration:m-pause:source",
            OperationKind::MigrateVm,
            "vm-1",
            &pause_request,
        );
        let pause_refusal = store
            .accept_migration_operation(&AcceptMigration {
                operation: &pause_operation,
                request: &pause_request,
                metadata: &metadata,
                idempotency_scope: "migration-tests",
                idempotency_key: &IdempotencyKey::new("key-pause").unwrap(),
                expected_vm_version: Some(version(1)),
                migration: MigrationAccept::Migrate {
                    migration_id: &MigrationId::new("m-pause").unwrap(),
                    vm_id: &vm_id,
                    role: MigrationRole::Source,
                    peer_node_id: &peer,
                    mode: MigrationMode::SharedStorageMemory,
                    placement_generation: version(3),
                    handoff_epoch: version(4),
                    receiver_url: "tcp://10.0.0.2:49152",
                    destination_definition: None,
                },
            })
            .unwrap_err();
        assert!(matches!(
            pause_refusal,
            StoreError::InvalidDomain(ref message)
                if message.contains("MIGRATION_PAUSE_FIRST_UNSUPPORTED")
        ));
        assert!(store
            .migration_record(&MigrationId::new("m-pause").unwrap(), MigrationRole::Source)
            .unwrap()
            .is_none());
        assert!(store
            .operation(&OperationId::new("migration:m-pause:source").unwrap())
            .is_err());

        // Legacy generation fence applies before journaling.
        store.create_vm(&vm("vm-legacy", 1)).unwrap();
        let legacy_request = serde_json::json!({"legacy_snapshot": true});
        let legacy_operation = migration_operation(
            "legacy:control-plane-node.v1:node:6:node-a:vm:4:vm-legacy:operation:5:snap-1",
            OperationKind::SnapshotVm,
            "vm-legacy",
            &legacy_request,
        );
        store
            .accept_operation(&AcceptOperation {
                operation: &legacy_operation,
                request: &legacy_request,
                desired_vm: None,
                metadata: &migration_metadata(Some(5)),
                idempotency_scope: "migration-tests",
                idempotency_key: &IdempotencyKey::new("legacy-key").unwrap(),
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        let stale_generation = accept_source_migration(
            &mut store,
            "m-legacy",
            "vm-legacy",
            "migration:m-legacy:source",
            "key-legacy-migration",
            &serde_json::json!({"migration": "m-legacy"}),
            1,
            &migration_metadata(Some(3)),
            3,
            4,
        )
        .unwrap_err();
        assert!(matches!(
            stale_generation,
            StoreError::StaleGeneration {
                kind: "vm",
                offered: 3,
                journaled: 5,
                ..
            }
        ));
        assert!(store
            .migration_record(
                &MigrationId::new("m-legacy").unwrap(),
                MigrationRole::Source
            )
            .unwrap()
            .is_none());
    }

    #[test]
    fn migration_source_intent_send_and_restart_fences_are_durable() {
        let (_directory, path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        let metadata = migration_metadata(None);
        let request = serde_json::json!({"migration": "m-source"});
        accept_source_migration(
            &mut store,
            "m-source",
            "vm-1",
            "migration:m-source:source",
            "key-source",
            &request,
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let migration_id = MigrationId::new("m-source").unwrap();
        let vm_id = VmId::new("vm-1").unwrap();
        let op_id = OperationId::new("migration:m-source:source").unwrap();

        // No transition/side effect before the operation is claimed.
        let unclaimed = store
            .record_migration_source_intent(&migration_id, &op_id, None)
            .unwrap_err();
        assert!(matches!(unclaimed, StoreError::Conflict { .. }));
        let record = store
            .migration_record(&migration_id, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert!(record.intent_recorded_at.is_none());
        assert_eq!(record.local_phase, MigrationPhase::Accepted);

        store.claim_operation(&op_id, "attempt-1").unwrap();
        let record = store
            .record_migration_source_intent(&migration_id, &op_id, None)
            .unwrap();
        assert!(record.intent_recorded_at.is_some());
        assert_eq!(record.local_phase, MigrationPhase::Prepared);
        assert!(store
            .source_migration_intent_for_vm(&vm_id)
            .unwrap()
            .is_some());
        assert!(store.unresolved_source_migration_intent(&vm_id).unwrap());
        let fence = store
            .migration_start_fence_for_vm(&vm_id)
            .unwrap()
            .expect("source intent fence");
        assert_eq!(fence.role, MigrationRole::Source);
        assert_eq!(fence.restart_class, MigrationRestartClass::PreSend);
        assert!(fence.reason.contains("unresolved"));

        let record = store
            .record_migration_send_invoked(&migration_id, &op_id, None)
            .unwrap();
        assert!(record.send_invoked_at.is_some());
        assert_eq!(record.local_phase, MigrationPhase::Transferring);
        assert_eq!(
            record.restart_class(),
            MigrationRestartClass::SendInvokedAmbiguous
        );
        let fence = store
            .migration_start_fence_for_vm(&vm_id)
            .unwrap()
            .expect("send-invoked source fence");
        assert_eq!(
            fence.restart_class,
            MigrationRestartClass::SendInvokedAmbiguous
        );
        assert!(fence.reason.contains("never resume"));

        // Every source resume/rollback path after send is refused.
        assert!(matches!(
            store.record_migration_rolled_back(
                &migration_id,
                MigrationRole::Source,
                &op_id,
                "must-not-roll-back",
            ),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.record_migration_refused(
                &migration_id,
                MigrationRole::Source,
                &op_id,
                "MIGRATION_CUTOVER_UNKNOWN",
                "post-send must not be refused/rolled back",
            ),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.clear_migration_source_intent_pre_send(&migration_id, &op_id, "pre-send-only"),
            Err(StoreError::Conflict { .. })
        ));

        // Durable send-invoked ambiguity survives reopen (restart).
        let record = store
            .record_migration_needs_attention(
                &migration_id,
                MigrationRole::Source,
                &op_id,
                Some("MIGRATION_CUTOVER_UNKNOWN"),
                "send outcome unknown",
            )
            .unwrap();
        assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
        assert!(record.has_unresolved_source_intent());
        assert_eq!(
            record.restart_class(),
            MigrationRestartClass::SendInvokedAmbiguous
        );
        drop(store);
        let mut store = CoreStore::open_existing(&path).unwrap();
        let reopened_fence = store
            .migration_start_fence_for_vm(&vm_id)
            .unwrap()
            .expect("fence survives store reopen");
        assert_eq!(
            reopened_fence.restart_class,
            MigrationRestartClass::SendInvokedAmbiguous
        );
        assert!(store.unresolved_source_migration_intent(&vm_id).unwrap());

        // Active NeedsAttention quarantine is never erased by progress
        // markers or terminal completion, even with send evidence present.
        assert!(matches!(
            store.record_migration_cutover_observed(&migration_id, &op_id, None),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.record_migration_source_completed(&migration_id, &op_id, None),
            Err(StoreError::Conflict { .. })
        ));
        let quarantined = store
            .migration_record(&migration_id, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(quarantined.local_phase, MigrationPhase::NeedsAttention);
        assert!(quarantined.active);
        assert!(quarantined.terminal_at.is_none());
        assert!(quarantined.cutover_observed_at.is_none());
        assert!(quarantined.has_unresolved_source_intent());

        // Normal cutover proof completes an active Transferring source while
        // retaining the intent: the source must never resume afterward.
        store.create_vm(&vm("vm-src-complete", 1)).unwrap();
        accept_source_migration(
            &mut store,
            "m-src-complete",
            "vm-src-complete",
            "migration:m-src-complete:source",
            "key-src-complete",
            &serde_json::json!({"migration": "m-src-complete"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let completed_migration = MigrationId::new("m-src-complete").unwrap();
        let completed_vm = VmId::new("vm-src-complete").unwrap();
        let completed_op = OperationId::new("migration:m-src-complete:source").unwrap();
        store
            .claim_operation(&completed_op, "attempt-src-complete")
            .unwrap();
        store
            .record_migration_source_intent(&completed_migration, &completed_op, None)
            .unwrap();
        store
            .record_migration_send_invoked(&completed_migration, &completed_op, None)
            .unwrap();
        let record = store
            .record_migration_cutover_observed(&completed_migration, &completed_op, None)
            .unwrap();
        assert!(record.cutover_observed_at.is_some());
        assert_eq!(record.restart_class(), MigrationRestartClass::PostCutover);
        let record = store
            .record_migration_source_completed(&completed_migration, &completed_op, None)
            .unwrap();
        assert_eq!(record.local_phase, MigrationPhase::Completed);
        assert!(!record.active);
        assert!(record.terminal_at.is_some());
        assert!(record.has_unresolved_source_intent());
        assert_eq!(
            store
                .migration_start_fence_for_vm(&completed_vm)
                .unwrap()
                .unwrap()
                .restart_class,
            MigrationRestartClass::PostCutover
        );

        // Typed MigrationSourceResumed proof is the only source-intent clear
        // after send; it retains the send marker as evidence.
        store.create_vm(&vm("vm-resumed", 1)).unwrap();
        let request = serde_json::json!({"migration": "m-resumed"});
        accept_source_migration(
            &mut store,
            "m-resumed",
            "vm-resumed",
            "migration:m-resumed:source",
            "key-resumed",
            &request,
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let resumed_migration = MigrationId::new("m-resumed").unwrap();
        let resumed_vm = VmId::new("vm-resumed").unwrap();
        let resumed_op = OperationId::new("migration:m-resumed:source").unwrap();
        store
            .claim_operation(&resumed_op, "attempt-resumed")
            .unwrap();
        store
            .record_migration_source_intent(&resumed_migration, &resumed_op, None)
            .unwrap();
        store
            .record_migration_send_invoked(&resumed_migration, &resumed_op, None)
            .unwrap();
        let record = store
            .record_migration_source_resumed(&resumed_migration, &resumed_op)
            .unwrap();
        assert_eq!(record.local_phase, MigrationPhase::RolledBack);
        assert_eq!(
            record.intent_clear_reason.as_deref(),
            Some("source_resumed")
        );
        assert!(record.intent_cleared_at.is_some());
        assert!(record.send_invoked_at.is_some());
        assert!(!record.active);
        assert!(store
            .migration_start_fence_for_vm(&resumed_vm)
            .unwrap()
            .is_none());

        // Pre-send cancellation/refusal clears the intent without any send.
        store.create_vm(&vm("vm-cancelled", 1)).unwrap();
        accept_source_migration(
            &mut store,
            "m-cancelled",
            "vm-cancelled",
            "migration:m-cancelled:source",
            "key-cancelled",
            &serde_json::json!({"migration": "m-cancelled"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let cancelled_migration = MigrationId::new("m-cancelled").unwrap();
        let cancelled_vm = VmId::new("vm-cancelled").unwrap();
        let cancelled_op = OperationId::new("migration:m-cancelled:source").unwrap();
        store
            .claim_operation(&cancelled_op, "attempt-cancelled")
            .unwrap();
        store
            .record_migration_source_intent(&cancelled_migration, &cancelled_op, None)
            .unwrap();
        let record = store
            .clear_migration_source_intent_pre_send(
                &cancelled_migration,
                &cancelled_op,
                "cancelled_pre_send",
            )
            .unwrap();
        assert_eq!(record.local_phase, MigrationPhase::RolledBack);
        assert_eq!(
            record.intent_clear_reason.as_deref(),
            Some("cancelled_pre_send")
        );
        assert!(record.send_invoked_at.is_none());
        assert!(!record.active);
        assert!(store
            .migration_start_fence_for_vm(&cancelled_vm)
            .unwrap()
            .is_none());
    }

    #[test]
    fn migration_destination_progress_and_cancellation_markers_are_fenced() {
        let (_directory, _path, mut store) = new_store();
        store.create_vm(&vm("vm-dst", 1)).unwrap();
        let metadata = migration_metadata(None);
        let request = serde_json::json!({"migration": "m-dst"});
        let operation = migration_operation(
            "migration:m-dst:destination",
            OperationKind::MigrateVm,
            "vm-dst",
            &request,
        );
        let migration_id = MigrationId::new("m-dst").unwrap();
        let vm_id = VmId::new("vm-dst").unwrap();
        let peer = HostId::new("peer-node-1").unwrap();
        let key = IdempotencyKey::new("key-dst").unwrap();
        store
            .accept_migration_operation(&AcceptMigration {
                operation: &operation,
                request: &request,
                metadata: &metadata,
                idempotency_scope: "migration-tests",
                idempotency_key: &key,
                expected_vm_version: Some(version(1)),
                migration: MigrationAccept::Migrate {
                    migration_id: &migration_id,
                    vm_id: &vm_id,
                    role: MigrationRole::Destination,
                    peer_node_id: &peer,
                    mode: MigrationMode::SharedStorageMemory,
                    placement_generation: version(3),
                    handoff_epoch: version(4),
                    receiver_url: "tcp://10.0.0.1:49200",
                    destination_definition: None,
                },
            })
            .unwrap();
        let op_id = operation.id.clone();
        store.claim_operation(&op_id, "attempt-dst-1").unwrap();

        // Activation observation cannot precede receive completion.
        assert!(matches!(
            store.record_migration_activation_observed(&migration_id, &op_id, None),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.record_migration_receive_started(&migration_id, &op_id, None),
            Err(StoreError::Conflict { .. })
        ));

        let record = store
            .record_migration_standby_preparing(&migration_id, &op_id, None)
            .unwrap();
        assert_eq!(record.local_phase, MigrationPhase::Prepared);
        assert!(record.holds_start_fence());
        let fence = store
            .migration_start_fence_for_vm(&vm_id)
            .unwrap()
            .expect("standby fence");
        assert_eq!(fence.role, MigrationRole::Destination);
        assert_eq!(fence.restart_class, MigrationRestartClass::PreCutover);
        assert_eq!(
            store
                .prepared_destination_migration_for_vm(&vm_id)
                .unwrap()
                .unwrap()
                .operation_id,
            op_id
        );

        store
            .record_migration_receiver_ready(&migration_id, &op_id, None)
            .unwrap();
        let record = store
            .record_migration_receive_started(&migration_id, &op_id, None)
            .unwrap();
        assert_eq!(record.local_phase, MigrationPhase::Transferring);
        let record = store
            .record_migration_receive_completed(&migration_id, &op_id, None)
            .unwrap();
        assert_eq!(record.local_phase, MigrationPhase::CutoverObserved);
        assert!(record.receive_completed_at.is_some());
        assert!(record.cutover_observed_at.is_some());
        assert_eq!(
            record.restart_class(),
            MigrationRestartClass::PostCutoverObserved
        );
        let record = store
            .record_migration_activation_observed(&migration_id, &op_id, None)
            .unwrap();
        assert_eq!(record.local_phase, MigrationPhase::Activated);
        assert!(record.holds_start_fence());
        let record = store
            .record_migration_activated(&migration_id, &op_id, None)
            .unwrap();
        assert_eq!(record.local_phase, MigrationPhase::Completed);
        assert!(record.activated_at.is_some());
        assert!(!record.active);
        assert!(!record.holds_start_fence());
        assert!(store
            .migration_start_fence_for_vm(&vm_id)
            .unwrap()
            .is_none());

        // Dispatch-scoped cancellation can be accepted even when the target
        // record does not exist yet, then binds to the target identity.
        store.create_vm(&vm("vm-absent", 1)).unwrap();
        let cancel_request = serde_json::json!({"cancel": "m-absent"});
        let cancel = accept_cancel_migration(
            &mut store,
            "m-absent",
            "vm-absent",
            MigrationRole::Source,
            "key-cancel-absent",
            &cancel_request,
            1,
            5,
            6,
        )
        .unwrap();
        assert_eq!(cancel.disposition, Acceptance::Accepted);
        let cancel_op = OperationId::new("migration:m-absent:cancel:source").unwrap();
        let marker = store.migration_cancellation(&cancel_op).unwrap().unwrap();
        assert_eq!(marker.migration_id, MigrationId::new("m-absent").unwrap());
        assert_eq!(marker.target_role, MigrationRole::Source);
        assert_eq!(
            marker.target_operation_id,
            OperationId::new("migration:m-absent:source").unwrap()
        );
        assert_eq!(marker.placement_generation, version(5));
        assert_eq!(marker.handoff_epoch, version(6));
        assert!(marker.consumed_at.is_none());
        assert!(store
            .pending_migration_cancellation(&marker.target_operation_id)
            .unwrap()
            .is_some());

        // Cancel replay is idempotent and a changed payload conflicts.
        let replay = accept_cancel_migration(
            &mut store,
            "m-absent",
            "vm-absent",
            MigrationRole::Source,
            "key-cancel-absent",
            &cancel_request,
            1,
            5,
            6,
        )
        .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        let changed_cancel = serde_json::json!({"cancel": "changed"});
        let conflict = accept_cancel_migration(
            &mut store,
            "m-absent",
            "vm-absent",
            MigrationRole::Source,
            "key-cancel-absent",
            &changed_cancel,
            1,
            5,
            6,
        )
        .unwrap_err();
        assert!(matches!(conflict, StoreError::IdempotencyConflict { .. }));

        // Consume marker records outcome exactly once; exact replay is stable,
        // conflicting outcome is refused.
        let consumed = store
            .consume_migration_cancellation(
                &cancel_op,
                &OperationId::new("migration:m-absent:source").unwrap(),
                MigrationCancellationOutcome::PreSendRollback,
            )
            .unwrap();
        assert!(consumed.consumed_at.is_some());
        assert_eq!(
            consumed.outcome,
            Some(MigrationCancellationOutcome::PreSendRollback)
        );
        assert!(store
            .pending_migration_cancellation(&marker.target_operation_id)
            .unwrap()
            .is_none());
        let replay_consumed = store
            .consume_migration_cancellation(
                &cancel_op,
                &OperationId::new("migration:m-absent:source").unwrap(),
                MigrationCancellationOutcome::PreSendRollback,
            )
            .unwrap();
        assert_eq!(replay_consumed, consumed);
        let conflicting_outcome = store
            .consume_migration_cancellation(
                &cancel_op,
                &OperationId::new("migration:m-absent:source").unwrap(),
                MigrationCancellationOutcome::NeedsAttention,
            )
            .unwrap_err();
        assert!(matches!(conflicting_outcome, StoreError::Conflict { .. }));
        // Accepted target identity must match the durable migration record.
        assert!(matches!(
            accept_cancel_migration(
                &mut store,
                "m-dst",
                "vm-dst",
                MigrationRole::Destination,
                "key-cancel-mismatch",
                &serde_json::json!({"cancel": "m-dst"}),
                1,
                9,
                4,
            ),
            Err(StoreError::InvalidDomain(message))
                if message.contains("MIGRATION_PRECONDITION_FAILED")
        ));
        accept_cancel_migration(
            &mut store,
            "m-dst",
            "vm-dst",
            MigrationRole::Destination,
            "key-cancel-match",
            &serde_json::json!({"cancel": "m-dst"}),
            1,
            3,
            4,
        )
        .unwrap();
        let cancel_dst_op = migration_cancel_operation_id(
            &MigrationId::new("m-dst").unwrap(),
            MigrationRole::Destination,
        )
        .unwrap();
        assert!(matches!(
            store.consume_migration_cancellation(
                &cancel_dst_op,
                &OperationId::new("migration:m-dst:source").unwrap(),
                MigrationCancellationOutcome::NeedsAttention,
            ),
            Err(StoreError::InvalidDomain(message))
                if message.contains("MIGRATION_PRECONDITION_FAILED")
        ));
        assert!(store
            .pending_migration_cancellation(
                &OperationId::new("migration:m-dst:destination").unwrap()
            )
            .unwrap()
            .is_some());
    }

    #[test]
    fn migration_cleanup_pending_requires_pre_send_and_blocks_new_migration() {
        let (_directory, path, mut store) = new_store();
        let metadata = migration_metadata(None);
        store.create_vm(&vm("vm-clean", 1)).unwrap();
        let request = serde_json::json!({"migration": "m-clean"});
        accept_destination_migration(
            &mut store,
            "m-clean",
            "vm-clean",
            "migration:m-clean:destination",
            "key-clean",
            &request,
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let migration_id = MigrationId::new("m-clean").unwrap();
        let operation_id = OperationId::new("migration:m-clean:destination").unwrap();
        store
            .claim_operation(&operation_id, "attempt-clean")
            .unwrap();
        store
            .record_migration_standby_preparing(&migration_id, &operation_id, None)
            .unwrap();

        assert!(matches!(
            store.record_migration_cleanup_pending(
                &migration_id,
                MigrationRole::Destination,
                &operation_id,
                "MIGRATION_PRECONDITION_FAILED",
                " ",
            ),
            Err(StoreError::InvalidDomain(_))
        ));
        assert!(matches!(
            store.record_migration_cleanup_pending(
                &migration_id,
                MigrationRole::Destination,
                &operation_id,
                " ",
                "standby cleanup pending",
            ),
            Err(StoreError::InvalidDomain(_))
        ));

        let pending = store
            .record_migration_cleanup_pending(
                &migration_id,
                MigrationRole::Destination,
                &operation_id,
                "MIGRATION_PRECONDITION_FAILED",
                "standby cleanup pending",
            )
            .unwrap();
        assert_eq!(pending.local_phase, MigrationPhase::CleanupPending);
        assert!(pending.active);
        assert!(pending.terminal_at.is_none());
        assert_eq!(
            pending.refusal_code.as_deref(),
            Some("MIGRATION_PRECONDITION_FAILED")
        );
        assert_eq!(
            pending.refusal_reason.as_deref(),
            Some("standby cleanup pending")
        );
        assert!(pending.intent_recorded_at.is_none());
        assert!(pending.send_invoked_at.is_none());
        assert!(pending.receiver_ready_at.is_none());
        assert!(pending.receive_started_at.is_none());
        assert!(pending.receive_completed_at.is_none());
        assert!(pending.cutover_observed_at.is_none());
        assert!(pending.activation_observed_at.is_none());
        assert!(pending.activated_at.is_none());
        assert!(pending.holds_start_fence());
        assert_eq!(pending.restart_class(), MigrationRestartClass::PreCutover);
        assert_eq!(
            store
                .prepared_destination_migration_for_vm(&VmId::new("vm-clean").unwrap())
                .unwrap()
                .expect("cleanup-pending destination remains visible to cleanup")
                .migration_id,
            migration_id
        );
        assert!(store
            .migration_start_fence_for_vm(&VmId::new("vm-clean").unwrap())
            .unwrap()
            .is_some());

        // Idempotent refresh returns the same active non-terminal state and
        // may update refusal evidence without clearing the record.
        let same = store
            .record_migration_cleanup_pending(
                &migration_id,
                MigrationRole::Destination,
                &operation_id,
                "MIGRATION_PRECONDITION_FAILED",
                "standby cleanup pending",
            )
            .unwrap();
        assert_eq!(same, pending);
        let refreshed = store
            .record_migration_cleanup_pending(
                &migration_id,
                MigrationRole::Destination,
                &operation_id,
                "MIGRATION_PRECONDITION_FAILED",
                "standby cleanup still pending",
            )
            .unwrap();
        assert_eq!(refreshed.local_phase, MigrationPhase::CleanupPending);
        assert!(refreshed.active);
        assert!(refreshed.terminal_at.is_none());
        assert_eq!(
            refreshed.refusal_reason.as_deref(),
            Some("standby cleanup still pending")
        );

        // Reopen integrity validation accepts active cleanup_pending with
        // paired refusal evidence.
        drop(store);
        let mut store = CoreStore::open_existing(&path).unwrap();
        let reopened = store
            .migration_record(&migration_id, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(reopened.local_phase, MigrationPhase::CleanupPending);
        assert!(reopened.active);
        assert!(reopened.terminal_at.is_none());
        assert_eq!(
            reopened.refusal_code.as_deref(),
            Some("MIGRATION_PRECONDITION_FAILED")
        );
        assert_eq!(
            reopened.refusal_reason.as_deref(),
            Some("standby cleanup still pending")
        );

        // Active cleanup_pending keeps the per-VM active migration slot
        // occupied, so a new migration cannot start while standby cleanup is
        // unresolved.
        let second = accept_source_migration(
            &mut store,
            "m-clean-second",
            "vm-clean",
            "migration:m-clean-second:source",
            "key-clean-second",
            &serde_json::json!({"migration": "m-clean-second"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap_err();
        assert!(matches!(
            second,
            StoreError::Conflict {
                kind: "migration",
                ..
            }
        ));

        // Destination receiver-ready is post-pre-send boundary: cleanup
        // pending must be refused and leave the record unchanged.
        store.create_vm(&vm("vm-clean-ready", 1)).unwrap();
        accept_destination_migration(
            &mut store,
            "m-clean-ready",
            "vm-clean-ready",
            "migration:m-clean-ready:destination",
            "key-clean-ready",
            &serde_json::json!({"migration": "m-clean-ready"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let ready_migration = MigrationId::new("m-clean-ready").unwrap();
        let ready_op = OperationId::new("migration:m-clean-ready:destination").unwrap();
        store
            .claim_operation(&ready_op, "attempt-clean-ready")
            .unwrap();
        store
            .record_migration_standby_preparing(&ready_migration, &ready_op, None)
            .unwrap();
        store
            .record_migration_receiver_ready(&ready_migration, &ready_op, None)
            .unwrap();
        assert!(matches!(
            store.record_migration_cleanup_pending(
                &ready_migration,
                MigrationRole::Destination,
                &ready_op,
                "MIGRATION_PRECONDITION_FAILED",
                "must not enter cleanup pending after receiver ready",
            ),
            Err(StoreError::Conflict { .. })
        ));
        let ready = store
            .migration_record(&ready_migration, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(ready.local_phase, MigrationPhase::Prepared);
        assert!(ready.receiver_ready_at.is_some());

        // Source send-invoked is post-pre-send boundary: cleanup pending must
        // be refused and must not clear the send marker or intent.
        store.create_vm(&vm("vm-clean-send", 1)).unwrap();
        accept_source_migration(
            &mut store,
            "m-clean-send",
            "vm-clean-send",
            "migration:m-clean-send:source",
            "key-clean-send",
            &serde_json::json!({"migration": "m-clean-send"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let send_migration = MigrationId::new("m-clean-send").unwrap();
        let send_op = OperationId::new("migration:m-clean-send:source").unwrap();
        store
            .claim_operation(&send_op, "attempt-clean-send")
            .unwrap();
        store
            .record_migration_source_intent(&send_migration, &send_op, None)
            .unwrap();
        store
            .record_migration_send_invoked(&send_migration, &send_op, None)
            .unwrap();
        assert!(matches!(
            store.record_migration_cleanup_pending(
                &send_migration,
                MigrationRole::Source,
                &send_op,
                "MIGRATION_CUTOVER_UNKNOWN",
                "must not enter cleanup pending after send",
            ),
            Err(StoreError::Conflict { .. })
        ));
        let sent = store
            .migration_record(&send_migration, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(sent.local_phase, MigrationPhase::Transferring);
        assert!(sent.send_invoked_at.is_some());
        assert!(sent.has_unresolved_source_intent());

        // A missing or whitespace-only code is rejected before any transition;
        // cleanup_pending always carries paired refusal code/reason evidence.
        store.create_vm(&vm("vm-clean-empty", 1)).unwrap();
        accept_destination_migration(
            &mut store,
            "m-clean-empty",
            "vm-clean-empty",
            "migration:m-clean-empty:destination",
            "key-clean-empty",
            &serde_json::json!({"migration": "m-clean-empty"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let empty_migration = MigrationId::new("m-clean-empty").unwrap();
        let empty_op = OperationId::new("migration:m-clean-empty:destination").unwrap();
        store
            .claim_operation(&empty_op, "attempt-clean-empty")
            .unwrap();
        assert!(matches!(
            store.record_migration_cleanup_pending(
                &empty_migration,
                MigrationRole::Destination,
                &empty_op,
                "  ",
                "cleanup pending without a code",
            ),
            Err(StoreError::InvalidDomain(_))
        ));
        let unchanged = store
            .migration_record(&empty_migration, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.local_phase, MigrationPhase::Accepted);
        assert!(unchanged.refusal_code.is_none());
        assert!(unchanged.refusal_reason.is_none());
    }

    #[test]
    fn migration_source_cleanup_pending_stays_pre_send_and_blocks_send() {
        let (_directory, path, mut store) = new_store();
        let metadata = migration_metadata(None);
        store.create_vm(&vm("vm-clean-source", 1)).unwrap();
        accept_source_migration(
            &mut store,
            "m-clean-source",
            "vm-clean-source",
            "migration:m-clean-source:source",
            "key-clean-source",
            &serde_json::json!({"migration": "m-clean-source"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let migration_id = MigrationId::new("m-clean-source").unwrap();
        let operation_id = OperationId::new("migration:m-clean-source:source").unwrap();
        store
            .claim_operation(&operation_id, "attempt-clean-source")
            .unwrap();
        store
            .record_migration_source_intent(&migration_id, &operation_id, None)
            .unwrap();
        let pending = store
            .record_migration_cleanup_pending(
                &migration_id,
                MigrationRole::Source,
                &operation_id,
                "MIGRATION_PRECONDITION_FAILED",
                "source cleanup pending",
            )
            .unwrap();
        assert_eq!(pending.local_phase, MigrationPhase::CleanupPending);
        assert!(pending.active);
        assert!(pending.terminal_at.is_none());
        assert!(pending.intent_recorded_at.is_some());
        assert!(pending.send_invoked_at.is_none());
        assert!(pending.holds_start_fence());
        assert_eq!(pending.restart_class(), MigrationRestartClass::PreSend);
        let fence = store
            .migration_start_fence_for_vm(&VmId::new("vm-clean-source").unwrap())
            .unwrap()
            .expect("source cleanup pending retains unresolved intent fence");
        assert_eq!(fence.phase, MigrationPhase::CleanupPending);
        assert_eq!(fence.restart_class, MigrationRestartClass::PreSend);
        assert!(matches!(
            store.record_migration_send_invoked(&migration_id, &operation_id, None),
            Err(StoreError::Conflict { .. })
        ));
        let finalized = store
            .record_migration_rolled_back(
                &migration_id,
                MigrationRole::Source,
                &operation_id,
                "source cleanup complete",
            )
            .unwrap();
        assert_eq!(finalized.local_phase, MigrationPhase::RolledBack);
        assert!(!finalized.active);
        assert!(finalized.terminal_at.is_some());
        assert!(finalized.intent_cleared_at.is_some());
        assert_eq!(
            finalized.refusal_code.as_deref(),
            Some("MIGRATION_PRECONDITION_FAILED")
        );
        assert_eq!(
            finalized.refusal_reason.as_deref(),
            Some("source cleanup pending")
        );
        assert!(!finalized.has_unresolved_source_intent());
        assert!(!finalized.holds_start_fence());
        drop(store);
        let reopened = CoreStore::open_existing(&path).unwrap();
        assert_eq!(
            reopened
                .migration_record(&migration_id, MigrationRole::Source)
                .unwrap()
                .unwrap()
                .local_phase,
            MigrationPhase::RolledBack
        );
    }

    #[test]
    fn migration_cleanup_pending_finalizes_or_resolves_cleanup_failure() {
        let (_directory, path, mut store) = new_store();
        let metadata = migration_metadata(None);

        // Cleanup succeeded before a terminal pre-send refusal.
        store.create_vm(&vm("vm-clean-refused", 1)).unwrap();
        accept_destination_migration(
            &mut store,
            "m-clean-refused",
            "vm-clean-refused",
            "migration:m-clean-refused:destination",
            "key-clean-refused",
            &serde_json::json!({"migration": "m-clean-refused"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let refused_migration = MigrationId::new("m-clean-refused").unwrap();
        let refused_op = OperationId::new("migration:m-clean-refused:destination").unwrap();
        store
            .claim_operation(&refused_op, "attempt-clean-refused")
            .unwrap();
        store
            .record_migration_cleanup_pending(
                &refused_migration,
                MigrationRole::Destination,
                &refused_op,
                "MIGRATION_PRECONDITION_FAILED",
                "standby cleanup pending",
            )
            .unwrap();
        let refused = store
            .record_migration_refused(
                &refused_migration,
                MigrationRole::Destination,
                &refused_op,
                "MIGRATION_PRECONDITION_FAILED",
                "standby cleanup complete; destination refused",
            )
            .unwrap();
        assert_eq!(refused.local_phase, MigrationPhase::Refused);
        assert!(!refused.active);
        assert!(refused.terminal_at.is_some());
        assert_eq!(
            refused.refusal_code.as_deref(),
            Some("MIGRATION_PRECONDITION_FAILED")
        );
        assert!(!refused.holds_start_fence());
        assert!(store
            .active_migration_for_vm(&VmId::new("vm-clean-refused").unwrap())
            .unwrap()
            .is_none());
        assert!(matches!(
            store.record_migration_cleanup_pending(
                &refused_migration,
                MigrationRole::Destination,
                &refused_op,
                "MIGRATION_PRECONDITION_FAILED",
                "terminal record must not re-enter cleanup",
            ),
            Err(StoreError::Conflict { .. })
        ));

        // Cleanup succeeded before a terminal pre-send rollback; paired
        // cleanup refusal evidence remains integrity-valid.
        store.create_vm(&vm("vm-clean-rolled", 1)).unwrap();
        accept_destination_migration(
            &mut store,
            "m-clean-rolled",
            "vm-clean-rolled",
            "migration:m-clean-rolled:destination",
            "key-clean-rolled",
            &serde_json::json!({"migration": "m-clean-rolled"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let rolled_migration = MigrationId::new("m-clean-rolled").unwrap();
        let rolled_op = OperationId::new("migration:m-clean-rolled:destination").unwrap();
        store
            .claim_operation(&rolled_op, "attempt-clean-rolled")
            .unwrap();
        store
            .record_migration_cleanup_pending(
                &rolled_migration,
                MigrationRole::Destination,
                &rolled_op,
                "MIGRATION_PRECONDITION_FAILED",
                "standby cleanup pending",
            )
            .unwrap();
        let rolled = store
            .record_migration_rolled_back(
                &rolled_migration,
                MigrationRole::Destination,
                &rolled_op,
                "standby cleanup complete; destination rolled back",
            )
            .unwrap();
        assert_eq!(rolled.local_phase, MigrationPhase::RolledBack);
        assert!(!rolled.active);
        assert!(rolled.terminal_at.is_some());
        assert_eq!(
            rolled.refusal_code.as_deref(),
            Some("MIGRATION_PRECONDITION_FAILED")
        );
        assert_eq!(
            rolled.refusal_reason.as_deref(),
            Some("standby cleanup pending")
        );
        assert!(!rolled.holds_start_fence());
        assert!(matches!(
            store.record_migration_cleanup_pending(
                &rolled_migration,
                MigrationRole::Destination,
                &rolled_op,
                "MIGRATION_PRECONDITION_FAILED",
                "terminal record must not re-enter cleanup",
            ),
            Err(StoreError::Conflict { .. })
        ));

        // Cleanup failed after entering cleanup_pending: NeedsAttention remains
        // active and non-terminal, cannot complete without activation proof,
        // and can be resolved for operator inspection.
        store.create_vm(&vm("vm-clean-failed", 1)).unwrap();
        accept_destination_migration(
            &mut store,
            "m-clean-failed",
            "vm-clean-failed",
            "migration:m-clean-failed:destination",
            "key-clean-failed",
            &serde_json::json!({"migration": "m-clean-failed"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let failed_migration = MigrationId::new("m-clean-failed").unwrap();
        let failed_op = OperationId::new("migration:m-clean-failed:destination").unwrap();
        store
            .claim_operation(&failed_op, "attempt-clean-failed")
            .unwrap();
        store
            .record_migration_cleanup_pending(
                &failed_migration,
                MigrationRole::Destination,
                &failed_op,
                "MIGRATION_PRECONDITION_FAILED",
                "standby cleanup pending",
            )
            .unwrap();
        let attention = store
            .record_migration_needs_attention(
                &failed_migration,
                MigrationRole::Destination,
                &failed_op,
                Some("MIGRATION_PRECONDITION_FAILED"),
                "standby cleanup failed",
            )
            .unwrap();
        assert_eq!(attention.local_phase, MigrationPhase::NeedsAttention);
        assert!(attention.active);
        assert!(attention.terminal_at.is_none());
        assert!(attention.holds_start_fence());
        assert!(store
            .migration_start_fence_for_vm(&VmId::new("vm-clean-failed").unwrap())
            .unwrap()
            .is_some());
        assert!(matches!(
            store.resolve_migration_needs_attention(
                &failed_migration,
                MigrationRole::Destination,
                &failed_op,
                true,
                "must not mark completed without activation proof",
            ),
            Err(StoreError::Conflict { .. })
        ));
        let resolved = store
            .resolve_migration_needs_attention(
                &failed_migration,
                MigrationRole::Destination,
                &failed_op,
                false,
                "operator inspected failed standby cleanup",
            )
            .unwrap();
        assert_eq!(resolved.local_phase, MigrationPhase::NeedsAttention);
        assert!(resolved.active);
        assert!(resolved.terminal_at.is_none());
        assert_eq!(resolved.resolution_completed, Some(false));
        let blocked = accept_source_migration(
            &mut store,
            "m-clean-failed-second",
            "vm-clean-failed",
            "migration:m-clean-failed-second:source",
            "key-clean-failed-second",
            &serde_json::json!({"migration": "m-clean-failed-second"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap_err();
        assert!(matches!(
            blocked,
            StoreError::Conflict {
                kind: "migration",
                ..
            }
        ));

        // A pre-send cleanup-failure NeedsAttention can explicitly retry the
        // cleanup window. The retry clears the superseded inspection note and
        // keeps the record active/non-terminal.
        let retried = store
            .record_migration_cleanup_pending(
                &failed_migration,
                MigrationRole::Destination,
                &failed_op,
                "MIGRATION_PRECONDITION_FAILED",
                "standby cleanup retry pending",
            )
            .unwrap();
        assert_eq!(retried.local_phase, MigrationPhase::CleanupPending);
        assert!(retried.active);
        assert!(retried.terminal_at.is_none());
        assert!(retried.resolution_note.is_none());
        assert_eq!(
            retried.refusal_reason.as_deref(),
            Some("standby cleanup retry pending")
        );
        // A second cleanup failure parks NeedsAttention again; the explicit
        // pre-send finalize path then closes it as RolledBack with an operator
        // evidence note while preserving refusal evidence and freeing the VM.
        let second_attention = store
            .record_migration_needs_attention(
                &failed_migration,
                MigrationRole::Destination,
                &failed_op,
                Some("MIGRATION_PRECONDITION_FAILED"),
                "standby cleanup retry failed",
            )
            .unwrap();
        assert_eq!(second_attention.local_phase, MigrationPhase::NeedsAttention);
        let final_note = "operator confirmed pre-send standby cleanup failure";
        let finalized = store
            .finalize_migration_needs_attention_pre_send(
                &failed_migration,
                MigrationRole::Destination,
                &failed_op,
                MigrationPhase::RolledBack,
                final_note,
            )
            .unwrap();
        assert_eq!(finalized.local_phase, MigrationPhase::RolledBack);
        assert!(!finalized.active);
        assert!(finalized.terminal_at.is_some());
        assert_eq!(finalized.resolution_note.as_deref(), Some(final_note));
        assert_eq!(finalized.resolution_completed, Some(false));
        assert_eq!(
            finalized.refusal_code.as_deref(),
            Some("MIGRATION_PRECONDITION_FAILED")
        );
        assert_eq!(
            finalized.refusal_reason.as_deref(),
            Some("standby cleanup retry failed")
        );
        assert!(!finalized.holds_start_fence());
        assert!(store
            .active_migration_for_vm(&VmId::new("vm-clean-failed").unwrap())
            .unwrap()
            .is_none());

        drop(store);
        let reopened = CoreStore::open_existing(&path).unwrap();
        let reopened_failed = reopened
            .migration_record(&failed_migration, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(reopened_failed.local_phase, MigrationPhase::RolledBack);
        assert_eq!(reopened_failed.resolution_note.as_deref(), Some(final_note));
        assert_eq!(
            reopened
                .migration_record(&rolled_migration, MigrationRole::Destination)
                .unwrap()
                .unwrap()
                .local_phase,
            MigrationPhase::RolledBack
        );
    }

    #[test]
    fn migration_pre_send_needs_attention_finalize_clears_source_intent_and_frees_vm() {
        let (_directory, path, mut store) = new_store();
        let metadata = migration_metadata(None);
        store.create_vm(&vm("vm-resolve-src", 1)).unwrap();
        accept_source_migration(
            &mut store,
            "m-resolve-src",
            "vm-resolve-src",
            "migration:m-resolve-src:source",
            "key-resolve-src",
            &serde_json::json!({"migration": "m-resolve-src"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let migration_id = MigrationId::new("m-resolve-src").unwrap();
        let operation_id = OperationId::new("migration:m-resolve-src:source").unwrap();
        store
            .claim_operation(&operation_id, "attempt-resolve-src")
            .unwrap();
        store
            .record_migration_source_intent(&migration_id, &operation_id, None)
            .unwrap();
        store
            .record_migration_cleanup_pending(
                &migration_id,
                MigrationRole::Source,
                &operation_id,
                "MIGRATION_PRECONDITION_FAILED",
                "source cleanup pending",
            )
            .unwrap();
        let attention = store
            .record_migration_needs_attention(
                &migration_id,
                MigrationRole::Source,
                &operation_id,
                Some("MIGRATION_PRECONDITION_FAILED"),
                "source cleanup failed",
            )
            .unwrap();
        assert_eq!(attention.local_phase, MigrationPhase::NeedsAttention);
        assert!(attention.active);
        assert!(attention.terminal_at.is_none());
        assert!(attention.has_unresolved_source_intent());
        assert!(attention.holds_start_fence());
        assert!(matches!(
            store.record_migration_send_invoked(&migration_id, &operation_id, None),
            Err(StoreError::Conflict { .. })
        ));
        let inspected = store
            .resolve_migration_needs_attention(
                &migration_id,
                MigrationRole::Source,
                &operation_id,
                false,
                "operator inspected pre-send cleanup failure",
            )
            .unwrap();
        assert_eq!(inspected.local_phase, MigrationPhase::NeedsAttention);
        assert_eq!(inspected.resolution_completed, Some(false));
        assert!(inspected.has_unresolved_source_intent());

        for invalid_phase in [
            MigrationPhase::Completed,
            MigrationPhase::NeedsAttention,
            MigrationPhase::CleanupPending,
        ] {
            assert!(matches!(
                store.finalize_migration_needs_attention_pre_send(
                    &migration_id,
                    MigrationRole::Source,
                    &operation_id,
                    invalid_phase,
                    "must only finalize to refused or rolled_back",
                ),
                Err(StoreError::InvalidDomain(_))
            ));
        }
        assert!(matches!(
            store.finalize_migration_needs_attention_pre_send(
                &migration_id,
                MigrationRole::Source,
                &operation_id,
                MigrationPhase::Refused,
                " ",
            ),
            Err(StoreError::InvalidDomain(_))
        ));

        let note = "operator confirmed pre-send source cleanup complete";
        let finalized = store
            .finalize_migration_needs_attention_pre_send(
                &migration_id,
                MigrationRole::Source,
                &operation_id,
                MigrationPhase::Refused,
                note,
            )
            .unwrap();
        assert_eq!(finalized.local_phase, MigrationPhase::Refused);
        assert!(!finalized.active);
        assert!(finalized.terminal_at.is_some());
        assert_eq!(finalized.resolution_note.as_deref(), Some(note));
        assert_eq!(finalized.resolution_completed, Some(false));
        assert_eq!(
            finalized.refusal_code.as_deref(),
            Some("MIGRATION_PRECONDITION_FAILED")
        );
        assert_eq!(
            finalized.refusal_reason.as_deref(),
            Some("source cleanup failed")
        );
        assert_eq!(
            finalized.intent_clear_reason.as_deref(),
            Some("refused_pre_send")
        );
        assert!(finalized.intent_cleared_at.is_some());
        assert!(!finalized.has_unresolved_source_intent());
        assert!(!finalized.holds_start_fence());
        assert!(store
            .migration_start_fence_for_vm(&VmId::new("vm-resolve-src").unwrap())
            .unwrap()
            .is_none());
        assert!(matches!(
            store.finalize_migration_needs_attention_pre_send(
                &migration_id,
                MigrationRole::Source,
                &operation_id,
                MigrationPhase::RolledBack,
                "second finalization must fail closed",
            ),
            Err(StoreError::Conflict { .. })
        ));
        let payload_json: String = store
            .conn
            .query_row(
                "SELECT payload_json FROM events WHERE kind='migration.needs_attention_resolved' AND operation_id=?1 ORDER BY sequence DESC LIMIT 1",
                [operation_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        let payload: serde_json::Value = serde_json::from_str(&payload_json).unwrap();
        assert_eq!(payload["completed"], serde_json::json!(false));
        assert_eq!(payload["terminal_phase"], serde_json::json!("refused"));
        assert_eq!(payload["note"], serde_json::json!(note));
        assert_eq!(
            payload["refusal_code"],
            serde_json::json!("MIGRATION_PRECONDITION_FAILED")
        );

        // Terminal pre-send refusal cleared the source intent and active slot,
        // so a new migration for the same VM is accepted.
        accept_source_migration(
            &mut store,
            "m-resolve-src-next",
            "vm-resolve-src",
            "migration:m-resolve-src-next:source",
            "key-resolve-src-next",
            &serde_json::json!({"migration": "m-resolve-src-next"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();

        drop(store);
        let reopened = CoreStore::open_existing(&path).unwrap();
        let persisted = reopened
            .migration_record(&migration_id, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(persisted.local_phase, MigrationPhase::Refused);
        assert!(!persisted.active);
        assert_eq!(persisted.resolution_note.as_deref(), Some(note));
        assert_eq!(persisted.resolution_completed, Some(false));
        assert!(!persisted.has_unresolved_source_intent());
    }

    #[test]
    fn migration_post_send_needs_attention_stays_quarantined() {
        let (_directory, path, mut store) = new_store();
        let metadata = migration_metadata(None);

        // Source post-send ambiguity: no cleanup retry, refusal, rollback,
        // source resume, or pre-send finalization is permitted.
        store.create_vm(&vm("vm-post-src", 1)).unwrap();
        accept_source_migration(
            &mut store,
            "m-post-src",
            "vm-post-src",
            "migration:m-post-src:source",
            "key-post-src",
            &serde_json::json!({"migration": "m-post-src"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let src_migration = MigrationId::new("m-post-src").unwrap();
        let src_op = OperationId::new("migration:m-post-src:source").unwrap();
        store.claim_operation(&src_op, "attempt-post-src").unwrap();
        store
            .record_migration_source_intent(&src_migration, &src_op, None)
            .unwrap();
        store
            .record_migration_send_invoked(&src_migration, &src_op, None)
            .unwrap();
        let src_attention = store
            .record_migration_needs_attention(
                &src_migration,
                MigrationRole::Source,
                &src_op,
                Some("MIGRATION_CUTOVER_UNKNOWN"),
                "post-send outcome ambiguous",
            )
            .unwrap();
        assert_eq!(src_attention.local_phase, MigrationPhase::NeedsAttention);
        assert!(src_attention.send_invoked_at.is_some());
        assert!(src_attention.has_unresolved_source_intent());
        assert!(matches!(
            store.record_migration_cleanup_pending(
                &src_migration,
                MigrationRole::Source,
                &src_op,
                "MIGRATION_CUTOVER_UNKNOWN",
                "post-send must not enter cleanup pending",
            ),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.record_migration_refused(
                &src_migration,
                MigrationRole::Source,
                &src_op,
                "MIGRATION_CUTOVER_UNKNOWN",
                "post-send needs_attention is not refused",
            ),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.record_migration_rolled_back(
                &src_migration,
                MigrationRole::Source,
                &src_op,
                "post-send needs_attention is not rolled back",
            ),
            Err(StoreError::Conflict { .. })
        ));
        for terminal_phase in [MigrationPhase::Refused, MigrationPhase::RolledBack] {
            assert!(matches!(
                store.finalize_migration_needs_attention_pre_send(
                    &src_migration,
                    MigrationRole::Source,
                    &src_op,
                    terminal_phase,
                    "post-send ambiguity cannot be finalized pre-send",
                ),
                Err(StoreError::Conflict { .. })
            ));
        }
        assert!(matches!(
            store.resolve_migration_needs_attention(
                &src_migration,
                MigrationRole::Source,
                &src_op,
                true,
                "send without cutover cannot complete",
            ),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.clear_migration_source_intent_pre_send(&src_migration, &src_op, "not pre-send"),
            Err(StoreError::Conflict { .. })
        ));
        let inspected = store
            .resolve_migration_needs_attention(
                &src_migration,
                MigrationRole::Source,
                &src_op,
                false,
                "inspection preserves post-send quarantine",
            )
            .unwrap();
        assert_eq!(inspected.local_phase, MigrationPhase::NeedsAttention);
        assert!(inspected.active);
        assert!(inspected.has_unresolved_source_intent());
        assert!(matches!(
            accept_source_migration(
                &mut store,
                "m-post-src-next",
                "vm-post-src",
                "migration:m-post-src-next:source",
                "key-post-src-next",
                &serde_json::json!({"migration": "m-post-src-next"}),
                1,
                &metadata,
                3,
                4,
            ),
            Err(StoreError::Conflict {
                kind: "migration",
                ..
            })
        ));

        // Destination post-receive NeesAttention: receiver_ready and receive
        // markers quarantine every rollback/refusal/cleanup-finalization path.
        store.create_vm(&vm("vm-post-dst", 1)).unwrap();
        accept_destination_migration(
            &mut store,
            "m-post-dst",
            "vm-post-dst",
            "migration:m-post-dst:destination",
            "key-post-dst",
            &serde_json::json!({"migration": "m-post-dst"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let dst_migration = MigrationId::new("m-post-dst").unwrap();
        let dst_op = OperationId::new("migration:m-post-dst:destination").unwrap();
        store.claim_operation(&dst_op, "attempt-post-dst").unwrap();
        store
            .record_migration_standby_preparing(&dst_migration, &dst_op, None)
            .unwrap();
        store
            .record_migration_receiver_ready(&dst_migration, &dst_op, None)
            .unwrap();
        store
            .record_migration_receive_started(&dst_migration, &dst_op, None)
            .unwrap();
        let dst_attention = store
            .record_migration_needs_attention(
                &dst_migration,
                MigrationRole::Destination,
                &dst_op,
                Some("MIGRATION_CUTOVER_UNKNOWN"),
                "post-receive outcome ambiguous",
            )
            .unwrap();
        assert_eq!(dst_attention.local_phase, MigrationPhase::NeedsAttention);
        assert!(dst_attention.receiver_ready_at.is_some());
        assert!(dst_attention.receive_started_at.is_some());
        assert!(matches!(
            store.record_migration_cleanup_pending(
                &dst_migration,
                MigrationRole::Destination,
                &dst_op,
                "MIGRATION_CUTOVER_UNKNOWN",
                "post-receive must not enter cleanup pending",
            ),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.record_migration_refused(
                &dst_migration,
                MigrationRole::Destination,
                &dst_op,
                "MIGRATION_CUTOVER_UNKNOWN",
                "post-receive needs_attention is not refused",
            ),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.record_migration_rolled_back(
                &dst_migration,
                MigrationRole::Destination,
                &dst_op,
                "post-receive needs_attention is not rolled back",
            ),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.finalize_migration_needs_attention_pre_send(
                &dst_migration,
                MigrationRole::Destination,
                &dst_op,
                MigrationPhase::Refused,
                "post-receive ambiguity cannot be finalized pre-send",
            ),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.resolve_migration_needs_attention(
                &dst_migration,
                MigrationRole::Destination,
                &dst_op,
                true,
                "no activation proof",
            ),
            Err(StoreError::Conflict { .. })
        ));

        drop(store);
        let reopened = CoreStore::open_existing(&path).unwrap();
        assert_eq!(
            reopened
                .migration_record(&src_migration, MigrationRole::Source)
                .unwrap()
                .unwrap()
                .local_phase,
            MigrationPhase::NeedsAttention
        );
        assert!(reopened
            .unresolved_source_migration_intent(&VmId::new("vm-post-src").unwrap())
            .unwrap());
        assert_eq!(
            reopened
                .migration_record(&dst_migration, MigrationRole::Destination)
                .unwrap()
                .unwrap()
                .local_phase,
            MigrationPhase::NeedsAttention
        );
    }

    #[test]
    fn migration_needs_attention_requires_active_record_and_stores_paired_refusal() {
        let (_directory, _path, mut store) = new_store();
        let metadata = migration_metadata(None);
        store.create_vm(&vm("vm-attn", 1)).unwrap();
        accept_destination_migration(
            &mut store,
            "m-attn",
            "vm-attn",
            "migration:m-attn:destination",
            "key-attn",
            &serde_json::json!({"migration": "m-attn"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let migration_id = MigrationId::new("m-attn").unwrap();
        let op_id = OperationId::new("migration:m-attn:destination").unwrap();
        store.claim_operation(&op_id, "attempt-attn").unwrap();

        // Missing/blank code or reason is a typed InvalidDomain, never a raw
        // SQLite paired-column constraint failure.
        for (code, reason) in [
            (None, "reason with missing code"),
            (Some(" "), "reason with blank code"),
            (Some("MIGRATION_PRECONDITION_FAILED"), " "),
        ] {
            assert!(matches!(
                store.record_migration_needs_attention(
                    &migration_id,
                    MigrationRole::Destination,
                    &op_id,
                    code,
                    reason,
                ),
                Err(StoreError::InvalidDomain(_))
            ));
        }
        let unchanged = store
            .migration_record(&migration_id, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.local_phase, MigrationPhase::Accepted);
        assert!(unchanged.refusal_code.is_none());
        assert!(unchanged.refusal_reason.is_none());

        let first = store
            .record_migration_needs_attention(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                Some("MIGRATION_PRECONDITION_FAILED"),
                "first failure",
            )
            .unwrap();
        assert!(
            store
                .record_migration_needs_attention(
                    &migration_id,
                    MigrationRole::Destination,
                    &op_id,
                    Some("MIGRATION_PRECONDITION_FAILED"),
                    "first failure",
                )
                .unwrap()
                == first
        );
        let resolved = store
            .resolve_migration_needs_attention(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                false,
                "operator inspected",
            )
            .unwrap();
        let same_after_resolution = store
            .record_migration_needs_attention(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                Some("MIGRATION_PRECONDITION_FAILED"),
                "first failure",
            )
            .unwrap();
        assert_eq!(
            same_after_resolution.resolution_note.as_deref(),
            resolved.resolution_note.as_deref()
        );
        let changed = store
            .record_migration_needs_attention(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                Some("MIGRATION_CUTOVER_UNKNOWN"),
                "second failure",
            )
            .unwrap();
        assert_eq!(changed.local_phase, MigrationPhase::NeedsAttention);
        assert!(changed.active);
        assert!(changed.terminal_at.is_none());
        assert!(changed.resolution_note.is_none());
        assert_eq!(
            changed.refusal_code.as_deref(),
            Some("MIGRATION_CUTOVER_UNKNOWN")
        );
        assert_eq!(changed.refusal_reason.as_deref(), Some("second failure"));

        // Pre-send refusal terminalizes from NeedsAttention; a terminal record
        // can never be overwritten back to NeedsAttention.
        let refused = store
            .record_migration_refused(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                "MIGRATION_PRECONDITION_FAILED",
                "refused after inspection",
            )
            .unwrap();
        assert_eq!(refused.local_phase, MigrationPhase::Refused);
        assert!(!refused.active);
        assert!(refused.terminal_at.is_some());
        assert!(matches!(
            store.record_migration_needs_attention(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                Some("MIGRATION_CUTOVER_UNKNOWN"),
                "must not overwrite terminal record",
            ),
            Err(StoreError::Conflict { .. })
        ));
        let persisted = store
            .migration_record(&migration_id, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(persisted.local_phase, MigrationPhase::Refused);
        assert!(!persisted.active);
        assert_eq!(
            persisted.refusal_code.as_deref(),
            Some("MIGRATION_PRECONDITION_FAILED")
        );
        assert_eq!(
            persisted.refusal_reason.as_deref(),
            Some("refused after inspection")
        );
    }

    #[test]
    fn migration_source_markers_reject_terminal_or_inactive_records() {
        let (_directory, _path, mut store) = new_store();
        let metadata = migration_metadata(None);

        // Terminal source after typed resume: both marker writes fail closed
        // instead of silently zero-row updating.
        store.create_vm(&vm("vm-src-terminal", 1)).unwrap();
        accept_source_migration(
            &mut store,
            "m-src-terminal",
            "vm-src-terminal",
            "migration:m-src-terminal:source",
            "key-src-terminal",
            &serde_json::json!({"migration": "m-src-terminal"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let terminal_migration = MigrationId::new("m-src-terminal").unwrap();
        let terminal_op = OperationId::new("migration:m-src-terminal:source").unwrap();
        store
            .claim_operation(&terminal_op, "attempt-src-terminal")
            .unwrap();
        store
            .record_migration_source_intent(&terminal_migration, &terminal_op, None)
            .unwrap();
        store
            .record_migration_send_invoked(&terminal_migration, &terminal_op, None)
            .unwrap();
        let resumed = store
            .record_migration_source_resumed(&terminal_migration, &terminal_op)
            .unwrap();
        assert_eq!(resumed.local_phase, MigrationPhase::RolledBack);
        assert!(!resumed.active);
        assert!(matches!(
            store.record_migration_source_intent(&terminal_migration, &terminal_op, None),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.record_migration_send_invoked(&terminal_migration, &terminal_op, None),
            Err(StoreError::Conflict { .. })
        ));
        let unchanged = store
            .migration_record(&terminal_migration, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.local_phase, MigrationPhase::RolledBack);
        assert!(!unchanged.active);

        // Terminal pre-send source refusal: intent write cannot resurrect it.
        store.create_vm(&vm("vm-src-refused", 1)).unwrap();
        accept_source_migration(
            &mut store,
            "m-src-refused",
            "vm-src-refused",
            "migration:m-src-refused:source",
            "key-src-refused",
            &serde_json::json!({"migration": "m-src-refused"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let refused_migration = MigrationId::new("m-src-refused").unwrap();
        let refused_op = OperationId::new("migration:m-src-refused:source").unwrap();
        store
            .claim_operation(&refused_op, "attempt-src-refused")
            .unwrap();
        store
            .record_migration_source_intent(&refused_migration, &refused_op, None)
            .unwrap();
        store
            .record_migration_refused(
                &refused_migration,
                MigrationRole::Source,
                &refused_op,
                "MIGRATION_PRECONDITION_FAILED",
                "pre-send source refused",
            )
            .unwrap();
        assert!(matches!(
            store.record_migration_source_intent(&refused_migration, &refused_op, None),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.record_migration_send_invoked(&refused_migration, &refused_op, None),
            Err(StoreError::Conflict { .. })
        ));
        let unchanged = store
            .migration_record(&refused_migration, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.local_phase, MigrationPhase::Refused);
        assert!(!unchanged.active);

        // Terminal refusal with no recorded intent: source_intent must not
        // silently succeed with a zero-row update.
        store.create_vm(&vm("vm-src-no-intent", 1)).unwrap();
        accept_source_migration(
            &mut store,
            "m-src-no-intent",
            "vm-src-no-intent",
            "migration:m-src-no-intent:source",
            "key-src-no-intent",
            &serde_json::json!({"migration": "m-src-no-intent"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let no_intent_migration = MigrationId::new("m-src-no-intent").unwrap();
        let no_intent_op = OperationId::new("migration:m-src-no-intent:source").unwrap();
        store
            .claim_operation(&no_intent_op, "attempt-src-no-intent")
            .unwrap();
        store
            .record_migration_refused(
                &no_intent_migration,
                MigrationRole::Source,
                &no_intent_op,
                "MIGRATION_PRECONDITION_FAILED",
                "refused before intent",
            )
            .unwrap();
        assert!(matches!(
            store.record_migration_source_intent(&no_intent_migration, &no_intent_op, None),
            Err(StoreError::Conflict { .. })
        ));
        let unchanged = store
            .migration_record(&no_intent_migration, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.local_phase, MigrationPhase::Refused);
        assert!(unchanged.intent_recorded_at.is_none());
    }

    #[test]
    fn migration_reopen_integrity_rejects_corrupt_attention_and_cleanup_phases() {
        let metadata = migration_metadata(None);
        let needs_attention_corruptions = [
            (
                "terminal needs_attention",
                "UPDATE migration_records SET active=0,terminal_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id='m-corrupt' AND role='destination'",
            ),
            (
                "missing refusal evidence",
                "UPDATE migration_records SET refusal_code=NULL,refusal_reason=NULL WHERE migration_id='m-corrupt' AND role='destination'",
            ),
            (
                "empty refusal evidence",
                "UPDATE migration_records SET refusal_code=' ',refusal_reason=' ' WHERE migration_id='m-corrupt' AND role='destination'",
            ),
        ];
        for (label, corruption) in needs_attention_corruptions {
            let (_directory, path, mut store) = new_store();
            store.create_vm(&vm("vm-corrupt", 1)).unwrap();
            accept_destination_migration(
                &mut store,
                "m-corrupt",
                "vm-corrupt",
                "migration:m-corrupt:destination",
                "key-corrupt",
                &serde_json::json!({"migration": "m-corrupt"}),
                1,
                &metadata,
                3,
                4,
            )
            .unwrap();
            let migration_id = MigrationId::new("m-corrupt").unwrap();
            let op_id = OperationId::new("migration:m-corrupt:destination").unwrap();
            store.claim_operation(&op_id, "attempt-corrupt").unwrap();
            store
                .record_migration_needs_attention(
                    &migration_id,
                    MigrationRole::Destination,
                    &op_id,
                    Some("MIGRATION_PRECONDITION_FAILED"),
                    "valid attention before corruption",
                )
                .unwrap();
            store
                .conn
                .pragma_update(None, "ignore_check_constraints", true)
                .unwrap();
            store.conn.execute_batch(corruption).unwrap();
            drop(store);
            let error = CoreStore::open_existing(&path)
                .err()
                .expect("corrupt needs_attention store must fail reopen");
            assert!(
                matches!(error, StoreError::Integrity(_)),
                "{label}: expected Integrity, got {error:?}"
            );
        }

        let cleanup_corruptions = [
            (
                "terminal cleanup_pending",
                "UPDATE migration_records SET active=0,terminal_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id='m-corrupt' AND role='destination'",
            ),
            (
                "cleanup_pending without refusal evidence",
                "UPDATE migration_records SET refusal_code=NULL,refusal_reason=NULL WHERE migration_id='m-corrupt' AND role='destination'",
            ),
            (
                "cleanup_pending with empty refusal evidence",
                "UPDATE migration_records SET refusal_code=' ',refusal_reason=' ' WHERE migration_id='m-corrupt' AND role='destination'",
            ),
        ];
        for (label, corruption) in cleanup_corruptions {
            let (_directory, path, mut store) = new_store();
            store.create_vm(&vm("vm-corrupt", 1)).unwrap();
            accept_destination_migration(
                &mut store,
                "m-corrupt",
                "vm-corrupt",
                "migration:m-corrupt:destination",
                "key-corrupt",
                &serde_json::json!({"migration": "m-corrupt"}),
                1,
                &metadata,
                3,
                4,
            )
            .unwrap();
            let migration_id = MigrationId::new("m-corrupt").unwrap();
            let op_id = OperationId::new("migration:m-corrupt:destination").unwrap();
            store.claim_operation(&op_id, "attempt-corrupt").unwrap();
            store
                .record_migration_cleanup_pending(
                    &migration_id,
                    MigrationRole::Destination,
                    &op_id,
                    "MIGRATION_PRECONDITION_FAILED",
                    "valid cleanup pending before corruption",
                )
                .unwrap();
            store
                .conn
                .pragma_update(None, "ignore_check_constraints", true)
                .unwrap();
            store.conn.execute_batch(corruption).unwrap();
            drop(store);
            let error = CoreStore::open_existing(&path)
                .err()
                .expect("corrupt cleanup_pending store must fail reopen");
            assert!(
                matches!(error, StoreError::Integrity(_)),
                "{label}: expected Integrity, got {error:?}"
            );
        }
    }

    #[test]
    fn migration_source_resumed_requires_active_transferring_pre_cutover_record() {
        let (_directory, _path, mut store) = new_store();
        let metadata = migration_metadata(None);

        fn prepare_source(
            store: &mut CoreStore,
            suffix: &str,
            metadata: &OperationRequestMetadata,
        ) -> (MigrationId, OperationId) {
            let vm_id = format!("vm-{suffix}");
            let migration_id = format!("m-{suffix}");
            let operation_id = format!("migration:{migration_id}:source");
            store.create_vm(&vm(&vm_id, 1)).unwrap();
            accept_source_migration(
                store,
                &migration_id,
                &vm_id,
                &operation_id,
                &format!("key-{suffix}"),
                &serde_json::json!({"migration": migration_id}),
                1,
                metadata,
                3,
                4,
            )
            .unwrap();
            let migration_id = MigrationId::new(&migration_id).unwrap();
            let operation_id = OperationId::new(&operation_id).unwrap();
            store
                .claim_operation(&operation_id, &format!("attempt-{suffix}"))
                .unwrap();
            (migration_id, operation_id)
        }

        let (migration_id, op_id) = prepare_source(&mut store, "src-resume-cutover", &metadata);
        store
            .record_migration_source_intent(&migration_id, &op_id, None)
            .unwrap();
        store
            .record_migration_send_invoked(&migration_id, &op_id, None)
            .unwrap();
        store
            .record_migration_cutover_observed(&migration_id, &op_id, None)
            .unwrap();
        assert!(matches!(
            store.record_migration_source_resumed(&migration_id, &op_id),
            Err(StoreError::Conflict { .. })
        ));
        let unchanged = store
            .migration_record(&migration_id, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.local_phase, MigrationPhase::CutoverObserved);
        assert!(unchanged.active);
        assert!(unchanged.terminal_at.is_none());
        assert!(unchanged.cutover_observed_at.is_some());
        assert!(unchanged.has_unresolved_source_intent());

        let completed = store
            .record_migration_source_completed(&migration_id, &op_id, None)
            .unwrap();
        assert_eq!(completed.local_phase, MigrationPhase::Completed);
        assert!(matches!(
            store.record_migration_source_resumed(&migration_id, &op_id),
            Err(StoreError::Conflict { .. })
        ));
        let terminal = store
            .migration_record(&migration_id, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(terminal.local_phase, MigrationPhase::Completed);
        assert!(!terminal.active);
        assert!(terminal.terminal_at.is_some());
        assert!(terminal.intent_cleared_at.is_none());
        assert!(terminal.has_unresolved_source_intent());

        // A stale proof on a terminal pre-send rollback must not overwrite
        // the already-cleared intent or terminal phase either.
        let (pre_send_migration, pre_send_op) =
            prepare_source(&mut store, "src-resume-pre-send", &metadata);
        store
            .record_migration_source_intent(&pre_send_migration, &pre_send_op, None)
            .unwrap();
        let pre_send_cleared = store
            .clear_migration_source_intent_pre_send(
                &pre_send_migration,
                &pre_send_op,
                "rolled_back_pre_send",
            )
            .unwrap();
        assert!(matches!(
            store.record_migration_source_resumed(&pre_send_migration, &pre_send_op),
            Err(StoreError::Conflict { .. })
        ));
        let pre_send_terminal = store
            .migration_record(&pre_send_migration, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(pre_send_terminal, pre_send_cleared);
        assert_eq!(pre_send_terminal.local_phase, MigrationPhase::RolledBack);
        assert!(!pre_send_terminal.active);
        assert!(pre_send_terminal.terminal_at.is_some());
        assert_eq!(
            pre_send_terminal.intent_clear_reason.as_deref(),
            Some("rolled_back_pre_send")
        );
        assert!(!pre_send_terminal.has_unresolved_source_intent());

        let (attention_migration, attention_op) =
            prepare_source(&mut store, "src-resume-attention", &metadata);
        store
            .record_migration_source_intent(&attention_migration, &attention_op, None)
            .unwrap();
        store
            .record_migration_send_invoked(&attention_migration, &attention_op, None)
            .unwrap();
        store
            .record_migration_needs_attention(
                &attention_migration,
                MigrationRole::Source,
                &attention_op,
                Some("MIGRATION_CUTOVER_UNKNOWN"),
                "send outcome unknown",
            )
            .unwrap();
        assert!(matches!(
            store.record_migration_source_resumed(&attention_migration, &attention_op),
            Err(StoreError::Conflict { .. })
        ));
        let quarantined = store
            .migration_record(&attention_migration, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(quarantined.local_phase, MigrationPhase::NeedsAttention);
        assert!(quarantined.active);
        assert!(quarantined.terminal_at.is_none());
        assert!(quarantined.send_invoked_at.is_some());
        assert!(quarantined.cutover_observed_at.is_none());
        assert!(quarantined.has_unresolved_source_intent());

        let (cleanup_migration, cleanup_op) =
            prepare_source(&mut store, "src-resume-cleanup", &metadata);
        store
            .record_migration_source_intent(&cleanup_migration, &cleanup_op, None)
            .unwrap();
        store
            .record_migration_cleanup_pending(
                &cleanup_migration,
                MigrationRole::Source,
                &cleanup_op,
                "MIGRATION_PRECONDITION_FAILED",
                "source cleanup pending",
            )
            .unwrap();
        assert!(matches!(
            store.record_migration_source_resumed(&cleanup_migration, &cleanup_op),
            Err(StoreError::Conflict { .. })
        ));
        let cleanup = store
            .migration_record(&cleanup_migration, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(cleanup.local_phase, MigrationPhase::CleanupPending);
        assert!(cleanup.active);
        assert!(cleanup.has_unresolved_source_intent());

        let (resumed_migration, resumed_op) =
            prepare_source(&mut store, "src-resume-valid", &metadata);
        store
            .record_migration_source_intent(&resumed_migration, &resumed_op, None)
            .unwrap();
        store
            .record_migration_send_invoked(&resumed_migration, &resumed_op, None)
            .unwrap();
        let resumed = store
            .record_migration_source_resumed(&resumed_migration, &resumed_op)
            .unwrap();
        assert_eq!(resumed.local_phase, MigrationPhase::RolledBack);
        assert!(!resumed.active);
        assert!(resumed.terminal_at.is_some());
        assert!(resumed.send_invoked_at.is_some());
        assert_eq!(
            resumed.intent_clear_reason.as_deref(),
            Some("source_resumed")
        );
        assert!(matches!(
            store.record_migration_source_resumed(&resumed_migration, &resumed_op),
            Err(StoreError::Conflict { .. })
        ));
        let terminal = store
            .migration_record(&resumed_migration, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(terminal, resumed);
    }

    #[test]
    fn migration_clear_source_intent_pre_send_rejects_quarantine_and_noop() {
        let (_directory, _path, mut store) = new_store();
        let metadata = migration_metadata(None);

        fn prepare_source(
            store: &mut CoreStore,
            suffix: &str,
            metadata: &OperationRequestMetadata,
        ) -> (MigrationId, OperationId) {
            let vm_id = format!("vm-{suffix}");
            let migration_id = format!("m-{suffix}");
            let operation_id = format!("migration:{migration_id}:source");
            store.create_vm(&vm(&vm_id, 1)).unwrap();
            accept_source_migration(
                store,
                &migration_id,
                &vm_id,
                &operation_id,
                &format!("key-{suffix}"),
                &serde_json::json!({"migration": migration_id}),
                1,
                metadata,
                3,
                4,
            )
            .unwrap();
            let migration_id = MigrationId::new(&migration_id).unwrap();
            let operation_id = OperationId::new(&operation_id).unwrap();
            store
                .claim_operation(&operation_id, &format!("attempt-{suffix}"))
                .unwrap();
            (migration_id, operation_id)
        }

        // Accepted with no recorded intent is a no-op, never success.
        let (accepted_migration, accepted_op) =
            prepare_source(&mut store, "clear-no-intent", &metadata);
        assert!(matches!(
            store.clear_migration_source_intent_pre_send(
                &accepted_migration,
                &accepted_op,
                "must-not-clear",
            ),
            Err(StoreError::Conflict { .. })
        ));
        let accepted = store
            .migration_record(&accepted_migration, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(accepted.local_phase, MigrationPhase::Accepted);
        assert!(accepted.active);
        assert!(accepted.intent_recorded_at.is_none());
        assert!(accepted.intent_cleared_at.is_none());

        // Blank reason is rejected as InvalidDomain.
        let (blank_migration, blank_op) = prepare_source(&mut store, "clear-blank", &metadata);
        store
            .record_migration_source_intent(&blank_migration, &blank_op, None)
            .unwrap();
        assert!(matches!(
            store.clear_migration_source_intent_pre_send(&blank_migration, &blank_op, " "),
            Err(StoreError::InvalidDomain(_))
        ));
        assert!(store
            .migration_record(&blank_migration, MigrationRole::Source)
            .unwrap()
            .unwrap()
            .has_unresolved_source_intent());

        // Active pre-send cleanup_pending cannot be bypassed.
        let (cleanup_migration, cleanup_op) =
            prepare_source(&mut store, "clear-cleanup", &metadata);
        store
            .record_migration_source_intent(&cleanup_migration, &cleanup_op, None)
            .unwrap();
        store
            .record_migration_cleanup_pending(
                &cleanup_migration,
                MigrationRole::Source,
                &cleanup_op,
                "MIGRATION_PRECONDITION_FAILED",
                "source cleanup pending",
            )
            .unwrap();
        assert!(matches!(
            store.clear_migration_source_intent_pre_send(
                &cleanup_migration,
                &cleanup_op,
                "must-not-bypass-cleanup",
            ),
            Err(StoreError::Conflict { .. })
        ));
        let cleanup = store
            .migration_record(&cleanup_migration, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(cleanup.local_phase, MigrationPhase::CleanupPending);
        assert!(cleanup.active);
        assert!(cleanup.has_unresolved_source_intent());

        // Active pre-send NeedsAttention cannot be bypassed.
        let (attention_migration, attention_op) =
            prepare_source(&mut store, "clear-attention", &metadata);
        store
            .record_migration_source_intent(&attention_migration, &attention_op, None)
            .unwrap();
        store
            .record_migration_needs_attention(
                &attention_migration,
                MigrationRole::Source,
                &attention_op,
                Some("MIGRATION_PRECONDITION_FAILED"),
                "pre-send cleanup failed",
            )
            .unwrap();
        assert!(matches!(
            store.clear_migration_source_intent_pre_send(
                &attention_migration,
                &attention_op,
                "must-not-bypass-needs-attention",
            ),
            Err(StoreError::Conflict { .. })
        ));
        let attention = store
            .migration_record(&attention_migration, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(attention.local_phase, MigrationPhase::NeedsAttention);
        assert!(attention.active);
        assert!(attention.has_unresolved_source_intent());
        assert_eq!(
            attention.refusal_code.as_deref(),
            Some("MIGRATION_PRECONDITION_FAILED")
        );

        // Active post-send NeedsAttention keeps its quarantine as well.
        let (post_send_migration, post_send_op) =
            prepare_source(&mut store, "clear-post-send", &metadata);
        store
            .record_migration_source_intent(&post_send_migration, &post_send_op, None)
            .unwrap();
        store
            .record_migration_send_invoked(&post_send_migration, &post_send_op, None)
            .unwrap();
        store
            .record_migration_needs_attention(
                &post_send_migration,
                MigrationRole::Source,
                &post_send_op,
                Some("MIGRATION_CUTOVER_UNKNOWN"),
                "post-send ambiguity",
            )
            .unwrap();
        assert!(matches!(
            store.clear_migration_source_intent_pre_send(
                &post_send_migration,
                &post_send_op,
                "must-not-bypass-post-send",
            ),
            Err(StoreError::Conflict { .. })
        ));
        let post_send = store
            .migration_record(&post_send_migration, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(post_send.local_phase, MigrationPhase::NeedsAttention);
        assert!(post_send.active);
        assert!(post_send.has_unresolved_source_intent());

        // Valid pre-send clear succeeds once, then terminal replay conflicts
        // instead of no-op succeeding.
        let (clear_migration, clear_op) = prepare_source(&mut store, "clear-valid", &metadata);
        store
            .record_migration_source_intent(&clear_migration, &clear_op, None)
            .unwrap();
        let cleared = store
            .clear_migration_source_intent_pre_send(
                &clear_migration,
                &clear_op,
                "cancelled_pre_send",
            )
            .unwrap();
        assert_eq!(cleared.local_phase, MigrationPhase::RolledBack);
        assert!(!cleared.active);
        assert!(cleared.terminal_at.is_some());
        assert_eq!(
            cleared.intent_clear_reason.as_deref(),
            Some("cancelled_pre_send")
        );
        assert!(matches!(
            store.clear_migration_source_intent_pre_send(&clear_migration, &clear_op, "again"),
            Err(StoreError::Conflict { .. })
        ));
        let terminal = store
            .migration_record(&clear_migration, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(terminal, cleared);
        assert_eq!(terminal.local_phase, MigrationPhase::RolledBack);
    }

    #[test]
    fn migration_destination_progress_rejects_quarantine_terminal_and_noop() {
        let (_directory, _path, mut store) = new_store();
        let metadata = migration_metadata(None);

        fn prepare_destination(
            store: &mut CoreStore,
            suffix: &str,
            metadata: &OperationRequestMetadata,
        ) -> (MigrationId, OperationId) {
            let vm_id = format!("vm-{suffix}");
            let migration_id = format!("m-{suffix}");
            let operation_id = format!("migration:{migration_id}:destination");
            store.create_vm(&vm(&vm_id, 1)).unwrap();
            accept_destination_migration(
                store,
                &migration_id,
                &vm_id,
                &operation_id,
                &format!("key-{suffix}"),
                &serde_json::json!({"migration": migration_id}),
                1,
                metadata,
                3,
                4,
            )
            .unwrap();
            let migration_id = MigrationId::new(&migration_id).unwrap();
            let operation_id = OperationId::new(&operation_id).unwrap();
            store
                .claim_operation(&operation_id, &format!("attempt-{suffix}"))
                .unwrap();
            (migration_id, operation_id)
        }

        let (happy_migration, happy_op) =
            prepare_destination(&mut store, "dst-progress-happy", &metadata);
        store
            .record_migration_standby_preparing(&happy_migration, &happy_op, None)
            .unwrap();
        store
            .record_migration_receiver_ready(&happy_migration, &happy_op, None)
            .unwrap();
        store
            .record_migration_receive_started(&happy_migration, &happy_op, None)
            .unwrap();
        let received = store
            .record_migration_receive_completed(&happy_migration, &happy_op, None)
            .unwrap();
        assert_eq!(received.local_phase, MigrationPhase::CutoverObserved);
        assert!(matches!(
            store.record_migration_receive_completed(&happy_migration, &happy_op, None),
            Err(StoreError::Conflict { .. })
        ));
        let observed = store
            .record_migration_activation_observed(&happy_migration, &happy_op, None)
            .unwrap();
        assert_eq!(observed.local_phase, MigrationPhase::Activated);
        assert!(matches!(
            store.record_migration_activation_observed(&happy_migration, &happy_op, None),
            Err(StoreError::Conflict { .. })
        ));
        let activated = store
            .record_migration_activated(&happy_migration, &happy_op, None)
            .unwrap();
        assert_eq!(activated.local_phase, MigrationPhase::Completed);
        assert!(!activated.active);
        assert!(matches!(
            store.record_migration_activated(&happy_migration, &happy_op, None),
            Err(StoreError::Conflict { .. })
        ));
        let terminal = store
            .migration_record(&happy_migration, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(terminal.local_phase, MigrationPhase::Completed);
        assert!(!terminal.active);
        assert!(terminal.terminal_at.is_some());

        // Active NeedsAttention after receive start blocks receive completion.
        let (receive_attention_migration, receive_attention_op) =
            prepare_destination(&mut store, "dst-receive-attention", &metadata);
        store
            .record_migration_standby_preparing(
                &receive_attention_migration,
                &receive_attention_op,
                None,
            )
            .unwrap();
        store
            .record_migration_receiver_ready(
                &receive_attention_migration,
                &receive_attention_op,
                None,
            )
            .unwrap();
        store
            .record_migration_receive_started(
                &receive_attention_migration,
                &receive_attention_op,
                None,
            )
            .unwrap();
        store
            .record_migration_needs_attention(
                &receive_attention_migration,
                MigrationRole::Destination,
                &receive_attention_op,
                Some("MIGRATION_CUTOVER_UNKNOWN"),
                "receive error after start",
            )
            .unwrap();
        assert!(matches!(
            store.record_migration_receive_completed(
                &receive_attention_migration,
                &receive_attention_op,
                None,
            ),
            Err(StoreError::Conflict { .. })
        ));
        let quarantined = store
            .migration_record(&receive_attention_migration, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(quarantined.local_phase, MigrationPhase::NeedsAttention);
        assert!(quarantined.active);
        assert!(quarantined.receive_completed_at.is_none());
        assert!(quarantined.cutover_observed_at.is_none());

        // Active NeedsAttention after receive completion blocks activation
        // observation and terminal activation.
        let (cutover_attention_migration, cutover_attention_op) =
            prepare_destination(&mut store, "dst-cutover-attention", &metadata);
        store
            .record_migration_standby_preparing(
                &cutover_attention_migration,
                &cutover_attention_op,
                None,
            )
            .unwrap();
        store
            .record_migration_receiver_ready(
                &cutover_attention_migration,
                &cutover_attention_op,
                None,
            )
            .unwrap();
        store
            .record_migration_receive_started(
                &cutover_attention_migration,
                &cutover_attention_op,
                None,
            )
            .unwrap();
        store
            .record_migration_receive_completed(
                &cutover_attention_migration,
                &cutover_attention_op,
                None,
            )
            .unwrap();
        store
            .record_migration_needs_attention(
                &cutover_attention_migration,
                MigrationRole::Destination,
                &cutover_attention_op,
                Some("MIGRATION_ACTIVATION_FAILED"),
                "activation not yet observable",
            )
            .unwrap();
        assert!(matches!(
            store.record_migration_activation_observed(
                &cutover_attention_migration,
                &cutover_attention_op,
                None,
            ),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.record_migration_activated(
                &cutover_attention_migration,
                &cutover_attention_op,
                None,
            ),
            Err(StoreError::Conflict { .. })
        ));
        let quarantined = store
            .migration_record(&cutover_attention_migration, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(quarantined.local_phase, MigrationPhase::NeedsAttention);
        assert!(quarantined.active);
        assert!(quarantined.receive_completed_at.is_some());
        assert!(quarantined.activation_observed_at.is_none());
        assert!(quarantined.activated_at.is_none());

        // Active NeedsAttention in Activated phase blocks activation terminal
        // even when both proof markers are already durable.
        let (activated_attention_migration, activated_attention_op) =
            prepare_destination(&mut store, "dst-activated-attention", &metadata);
        store
            .record_migration_standby_preparing(
                &activated_attention_migration,
                &activated_attention_op,
                None,
            )
            .unwrap();
        store
            .record_migration_receiver_ready(
                &activated_attention_migration,
                &activated_attention_op,
                None,
            )
            .unwrap();
        store
            .record_migration_receive_started(
                &activated_attention_migration,
                &activated_attention_op,
                None,
            )
            .unwrap();
        store
            .record_migration_receive_completed(
                &activated_attention_migration,
                &activated_attention_op,
                None,
            )
            .unwrap();
        store
            .record_migration_activation_observed(
                &activated_attention_migration,
                &activated_attention_op,
                None,
            )
            .unwrap();
        store
            .record_migration_needs_attention(
                &activated_attention_migration,
                MigrationRole::Destination,
                &activated_attention_op,
                Some("MIGRATION_ACTIVATION_FAILED"),
                "running-state proof failed",
            )
            .unwrap();
        assert!(matches!(
            store.record_migration_activated(
                &activated_attention_migration,
                &activated_attention_op,
                None,
            ),
            Err(StoreError::Conflict { .. })
        ));
        let quarantined = store
            .migration_record(&activated_attention_migration, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(quarantined.local_phase, MigrationPhase::NeedsAttention);
        assert!(quarantined.active);
        assert!(quarantined.activation_observed_at.is_some());
        assert!(quarantined.activated_at.is_none());

        // Active cleanup_pending destination rejects every progress marker.
        let (cleanup_migration, cleanup_op) =
            prepare_destination(&mut store, "dst-cleanup", &metadata);
        store
            .record_migration_cleanup_pending(
                &cleanup_migration,
                MigrationRole::Destination,
                &cleanup_op,
                "MIGRATION_PRECONDITION_FAILED",
                "standby cleanup pending",
            )
            .unwrap();
        assert!(matches!(
            store.record_migration_receive_completed(&cleanup_migration, &cleanup_op, None),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.record_migration_activation_observed(&cleanup_migration, &cleanup_op, None),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.record_migration_activated(&cleanup_migration, &cleanup_op, None),
            Err(StoreError::Conflict { .. })
        ));
        let cleanup = store
            .migration_record(&cleanup_migration, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(cleanup.local_phase, MigrationPhase::CleanupPending);
        assert!(cleanup.active);
        assert!(cleanup.receive_completed_at.is_none());
    }

    #[test]
    fn migration_source_progress_rejects_quarantine_terminal_and_noop() {
        let (_directory, _path, mut store) = new_store();
        let metadata = migration_metadata(None);

        fn prepare_source(
            store: &mut CoreStore,
            suffix: &str,
            metadata: &OperationRequestMetadata,
        ) -> (MigrationId, OperationId) {
            let vm_id = format!("vm-{suffix}");
            let migration_id = format!("m-{suffix}");
            let operation_id = format!("migration:{migration_id}:source");
            store.create_vm(&vm(&vm_id, 1)).unwrap();
            accept_source_migration(
                store,
                &migration_id,
                &vm_id,
                &operation_id,
                &format!("key-{suffix}"),
                &serde_json::json!({"migration": migration_id}),
                1,
                metadata,
                3,
                4,
            )
            .unwrap();
            let migration_id = MigrationId::new(&migration_id).unwrap();
            let operation_id = OperationId::new(&operation_id).unwrap();
            store
                .claim_operation(&operation_id, &format!("attempt-{suffix}"))
                .unwrap();
            (migration_id, operation_id)
        }

        let (no_cutover_migration, no_cutover_op) =
            prepare_source(&mut store, "src-progress-attention", &metadata);
        store
            .record_migration_source_intent(&no_cutover_migration, &no_cutover_op, None)
            .unwrap();
        store
            .record_migration_send_invoked(&no_cutover_migration, &no_cutover_op, None)
            .unwrap();
        store
            .record_migration_needs_attention(
                &no_cutover_migration,
                MigrationRole::Source,
                &no_cutover_op,
                Some("MIGRATION_CUTOVER_UNKNOWN"),
                "post-send ambiguity",
            )
            .unwrap();
        assert!(matches!(
            store.record_migration_cutover_observed(&no_cutover_migration, &no_cutover_op, None),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.record_migration_source_completed(&no_cutover_migration, &no_cutover_op, None),
            Err(StoreError::Conflict { .. })
        ));
        let quarantined = store
            .migration_record(&no_cutover_migration, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(quarantined.local_phase, MigrationPhase::NeedsAttention);
        assert!(quarantined.active);
        assert!(quarantined.cutover_observed_at.is_none());

        let (cutover_migration, cutover_op) =
            prepare_source(&mut store, "src-progress-cutover", &metadata);
        store
            .record_migration_source_intent(&cutover_migration, &cutover_op, None)
            .unwrap();
        store
            .record_migration_send_invoked(&cutover_migration, &cutover_op, None)
            .unwrap();
        let cutover = store
            .record_migration_cutover_observed(&cutover_migration, &cutover_op, None)
            .unwrap();
        assert_eq!(cutover.local_phase, MigrationPhase::CutoverObserved);
        assert!(matches!(
            store.record_migration_cutover_observed(&cutover_migration, &cutover_op, None),
            Err(StoreError::Conflict { .. })
        ));
        store
            .record_migration_needs_attention(
                &cutover_migration,
                MigrationRole::Source,
                &cutover_op,
                Some("MIGRATION_CUTOVER_UNKNOWN"),
                "terminal completion failed",
            )
            .unwrap();
        assert!(matches!(
            store.record_migration_source_completed(&cutover_migration, &cutover_op, None),
            Err(StoreError::Conflict { .. })
        ));
        let quarantined = store
            .migration_record(&cutover_migration, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(quarantined.local_phase, MigrationPhase::NeedsAttention);
        assert!(quarantined.active);
        assert!(quarantined.cutover_observed_at.is_some());
        assert!(quarantined.terminal_at.is_none());
        assert!(quarantined.has_unresolved_source_intent());

        let (cleanup_migration, cleanup_op) =
            prepare_source(&mut store, "src-progress-cleanup", &metadata);
        store
            .record_migration_source_intent(&cleanup_migration, &cleanup_op, None)
            .unwrap();
        store
            .record_migration_cleanup_pending(
                &cleanup_migration,
                MigrationRole::Source,
                &cleanup_op,
                "MIGRATION_PRECONDITION_FAILED",
                "source cleanup pending",
            )
            .unwrap();
        assert!(matches!(
            store.record_migration_cutover_observed(&cleanup_migration, &cleanup_op, None),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.record_migration_source_completed(&cleanup_migration, &cleanup_op, None),
            Err(StoreError::Conflict { .. })
        ));
        let cleanup = store
            .migration_record(&cleanup_migration, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(cleanup.local_phase, MigrationPhase::CleanupPending);
        assert!(cleanup.active);
        assert!(cleanup.cutover_observed_at.is_none());

        let (happy_migration, happy_op) =
            prepare_source(&mut store, "src-progress-happy", &metadata);
        store
            .record_migration_source_intent(&happy_migration, &happy_op, None)
            .unwrap();
        store
            .record_migration_send_invoked(&happy_migration, &happy_op, None)
            .unwrap();
        store
            .record_migration_cutover_observed(&happy_migration, &happy_op, None)
            .unwrap();
        let completed = store
            .record_migration_source_completed(&happy_migration, &happy_op, None)
            .unwrap();
        assert_eq!(completed.local_phase, MigrationPhase::Completed);
        assert!(!completed.active);
        assert!(matches!(
            store.record_migration_source_completed(&happy_migration, &happy_op, None),
            Err(StoreError::Conflict { .. })
        ));
        let terminal = store
            .migration_record(&happy_migration, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(terminal.local_phase, MigrationPhase::Completed);
        assert!(!terminal.active);
        assert!(terminal.terminal_at.is_some());
        assert!(terminal.has_unresolved_source_intent());
    }

    #[test]
    fn migration_0016_upgrades_valid_legacy_attention_and_refuses_terminal_attention_clearly() {
        let metadata = migration_metadata(None);

        // A valid active pre-send NeedsAttention legacy row upgrades cleanly.
        let (_valid_directory, valid_path, mut valid_store) = new_store();
        valid_store.create_vm(&vm("vm-legacy-valid", 1)).unwrap();
        accept_destination_migration(
            &mut valid_store,
            "m-legacy-valid",
            "vm-legacy-valid",
            "migration:m-legacy-valid:destination",
            "key-legacy-valid",
            &serde_json::json!({"migration": "m-legacy-valid"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let valid_migration = MigrationId::new("m-legacy-valid").unwrap();
        let valid_op = OperationId::new("migration:m-legacy-valid:destination").unwrap();
        valid_store
            .claim_operation(&valid_op, "attempt-legacy-valid")
            .unwrap();
        valid_store
            .record_migration_needs_attention(
                &valid_migration,
                MigrationRole::Destination,
                &valid_op,
                Some("MIGRATION_PRECONDITION_FAILED"),
                "legacy active attention",
            )
            .unwrap();
        drop(valid_store);
        rewind_to_version_fifteen(&valid_path);
        let upgraded = CoreStore::open_existing(&valid_path)
            .expect("valid legacy active needs_attention must upgrade to 0016");
        let user_version: i64 = upgraded
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(user_version, MIGRATIONS.last().unwrap().version);
        let record = upgraded
            .migration_record(&valid_migration, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
        assert!(record.active);
        assert!(record.terminal_at.is_none());
        assert_eq!(
            record.refusal_code.as_deref(),
            Some("MIGRATION_PRECONDITION_FAILED")
        );
        drop(upgraded);

        // A legacy terminal NeedsAttention row (written by the old 0015
        // overwrite bug) is refused with an explicit compatibility error
        // instead of an opaque 0016 DDL CHECK failure, and repair is possible.
        let (_terminal_directory, terminal_path, mut terminal_store) = new_store();
        terminal_store
            .create_vm(&vm("vm-legacy-terminal", 1))
            .unwrap();
        accept_destination_migration(
            &mut terminal_store,
            "m-legacy-terminal",
            "vm-legacy-terminal",
            "migration:m-legacy-terminal:destination",
            "key-legacy-terminal",
            &serde_json::json!({"migration": "m-legacy-terminal"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let terminal_migration = MigrationId::new("m-legacy-terminal").unwrap();
        let terminal_op = OperationId::new("migration:m-legacy-terminal:destination").unwrap();
        terminal_store
            .claim_operation(&terminal_op, "attempt-legacy-terminal")
            .unwrap();
        terminal_store
            .record_migration_needs_attention(
                &terminal_migration,
                MigrationRole::Destination,
                &terminal_op,
                Some("MIGRATION_PRECONDITION_FAILED"),
                "legacy attention",
            )
            .unwrap();
        drop(terminal_store);
        rewind_to_version_fifteen(&terminal_path);
        let conn = Connection::open(&terminal_path).unwrap();
        configure(&conn).unwrap();
        conn.execute(
            "UPDATE migration_records SET active=0,terminal_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?1 AND role='destination'",
            [terminal_migration.as_str()],
        )
        .unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(conn);

        let error = CoreStore::open_existing(&terminal_path)
            .err()
            .expect("terminal legacy needs_attention must refuse upgrade clearly");
        match error {
            StoreError::Integrity(message) => {
                assert!(
                    message.contains("migration 0016"),
                    "error must name migration 0016: {message}"
                );
                assert!(
                    message.contains("m-legacy-terminal"),
                    "error must identify the incompatible record: {message}"
                );
                assert!(
                    message.contains("terminal/inactive needs_attention"),
                    "error must explain compatibility failure: {message}"
                );
                assert!(
                    !message.contains("CHECK constraint"),
                    "error must not be an opaque SQLite CHECK failure: {message}"
                );
            }
            other => panic!("expected Integrity compatibility refusal, got {other:?}"),
        }
        let conn = Connection::open(&terminal_path).unwrap();
        configure(&conn).unwrap();
        let user_version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            user_version, 15,
            "failed compatibility refusal must roll back"
        );
        let ledger_16: i64 = conn
            .query_row(
                "SELECT count(*) FROM schema_migrations WHERE version=16",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(ledger_16, 0);
        conn.execute(
            "UPDATE migration_records SET active=1,terminal_at=NULL WHERE migration_id=?1 AND role='destination'",
            [terminal_migration.as_str()],
        )
        .unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(conn);

        let repaired = CoreStore::open_existing(&terminal_path)
            .expect("repaired legacy record must upgrade past compatibility refusal");
        let record = repaired
            .migration_record(&terminal_migration, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
        assert!(record.active);
        assert!(record.terminal_at.is_none());
    }

    #[test]
    fn migration_0017_upgrades_populated_0016_schema_preserving_rows_and_network_uniqueness() {
        let (_dir, path, mut store, recovery_id) = running_recovery_store("op-recovery-0017");
        store
            .record_recovery_assessment(
                &recovery_id,
                "attempt-recovery",
                0,
                RecoveryClassification::AmbiguousPreserve,
                RecoveryDisposition::Quarantined,
                &serde_json::json!({"proof": "0017-upgrade"}),
            )
            .unwrap();
        let metadata = migration_metadata(None);
        let migration_request = serde_json::json!({"migration": "m-0017"});
        accept_source_migration(
            &mut store,
            "m-0017",
            "vm-1",
            "migration:m-0017:source",
            "key-0017",
            &migration_request,
            2,
            &metadata,
            3,
            4,
        )
        .unwrap();
        accept_cancel_migration(
            &mut store,
            "m-0017",
            "vm-1",
            MigrationRole::Source,
            "key-0017-cancel",
            &serde_json::json!({"cancel": "m-0017"}),
            2,
            3,
            4,
        )
        .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO operation_steps (operation_id,step_index,name,status,attempt_count) \
                 VALUES ('migration:m-0017:source',0,'prepare','pending',0)",
                [],
            )
            .unwrap();

        let snapshot = |conn: &Connection| -> Vec<(String, Vec<Vec<String>>)> {
            let mut tables = Vec::new();
            for (label, sql) in [
                (
                    "attachments",
                    "SELECT attachment_id || '|' || vm_id || '|' || kind || '|' || provider_ref || '|' || requested_state || '|' || observed_state || '|' || resource_version FROM attachments ORDER BY vm_id, attachment_id",
                ),
                (
                    "operations",
                    "SELECT operation_id || '|' || kind || '|' || coalesce(vm_id,'') || '|' || coalesce(volume_id,'') || '|' || request_fingerprint || '|' || request_json || '|' || status || '|' || retry_count || '|' || max_retries FROM operations ORDER BY rowid",
                ),
                (
                    "operation_steps",
                    "SELECT operation_id || '|' || step_index || '|' || name || '|' || status FROM operation_steps ORDER BY operation_id, step_index",
                ),
                (
                    "idempotency_keys",
                    "SELECT scope || '|' || idempotency_key || '|' || operation_id FROM idempotency_keys ORDER BY scope, idempotency_key",
                ),
                (
                    "operation_recovery_assessments",
                    "SELECT operation_id || '|' || revision || '|' || active_attempt_token || '|' || classification || '|' || disposition || '|' || evidence_fingerprint FROM operation_recovery_assessments ORDER BY operation_id, revision",
                ),
                (
                    "migration_records",
                    "SELECT migration_id || '|' || role || '|' || operation_id || '|' || local_phase FROM migration_records ORDER BY migration_id, role",
                ),
                (
                    "migration_cancellations",
                    "SELECT operation_id || '|' || migration_id || '|' || target_role || '|' || target_operation_id FROM migration_cancellations ORDER BY operation_id",
                ),
                (
                    "events",
                    "SELECT sequence || '|' || coalesce(operation_id,'') || '|' || coalesce(vm_id,'') || '|' || kind FROM events ORDER BY sequence",
                ),
            ] {
                let mut statement = conn.prepare(sql).unwrap();
                let rows = statement
                    .query_map([], |row| row.get::<_, String>(0))
                    .unwrap()
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap();
                tables.push((label.to_string(), rows.into_iter().map(|value| vec![value]).collect()));
            }
            tables
        };
        let before = snapshot(&store.conn);
        assert_eq!(
            before[0].1.len(),
            2,
            "network + storage attachment rows exist"
        );
        assert_eq!(
            before[1].1.len(),
            3,
            "recovery + migrate + cancel operations exist"
        );
        assert_eq!(before[2].1.len(), 1, "operation step exists");
        assert!(before[3].1.len() >= 3, "idempotency mappings exist");
        assert_eq!(before[4].1.len(), 1, "recovery assessment exists");
        assert_eq!(before[5].1.len(), 1, "migration record exists");
        assert_eq!(before[6].1.len(), 1, "migration cancellation exists");
        assert!(
            before[7]
                .1
                .iter()
                .any(|row| row[0].contains("migration:m-0017:source")),
            "events reference preserved operations"
        );
        drop(store);
        rewind_to_version_sixteen(&path);

        // The rewind really restores the 0016 uniqueness rule.
        {
            let conn = Connection::open(&path).unwrap();
            configure(&conn).unwrap();
            let rejected = conn.execute(
                "INSERT INTO attachments (attachment_id,vm_id,kind,provider_ref,requested_state,observed_state,resource_version) VALUES ('nic-dup-0016','vm-1','network','network-1','attached','unknown',2)",
                [],
            );
            assert!(
                rejected.is_err(),
                "0016 predecessor must reject duplicate network provider_ref"
            );
        }

        let upgraded = CoreStore::open_existing(&path)
            .expect("populated 0016 store must upgrade to migration 0017");
        let user_version: i64 = upgraded
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(user_version, MIGRATIONS.last().unwrap().version);
        let ledger_17: i64 = upgraded
            .conn
            .query_row(
                "SELECT count(*) FROM schema_migrations WHERE version=17",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(ledger_17, 1);
        assert_eq!(
            snapshot(&upgraded.conn),
            before,
            "migration 0017 must preserve attachments, operations, children, events, and row order"
        );

        for index in [
            "attachments_vm_kind_idx",
            "attachments_storage_provider_ref_idx",
            "operations_vm_id_idx",
            "operations_volume_id_idx",
            "operations_recovery_idx",
            "operations_listing_idx",
            "operations_volume_recovery_idx",
        ] {
            let found: i64 = upgraded
                .conn
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type='index' AND name=?1",
                    [index],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(found, 1, "index {index} must exist after 0017");
        }

        // Multiple network attachments on one network are now allowed.
        upgraded
            .conn
            .execute(
                "INSERT INTO attachments (attachment_id,vm_id,kind,provider_ref,requested_state,observed_state,resource_version) VALUES ('nic-dup-0017','vm-1','network','network-1','attached','unknown',2)",
                [],
            )
            .expect("0017 must remove the network provider_ref uniqueness constraint");
        // Storage provider_ref uniqueness remains enforced by the partial index.
        let duplicate_storage = upgraded.conn.execute(
            "INSERT INTO attachments (attachment_id,vm_id,kind,provider_ref,requested_state,observed_state,resource_version) VALUES ('disk-dup-0017','vm-1','storage','volume-1','attached','unknown',2)",
            [],
        );
        assert!(
            duplicate_storage.is_err(),
            "storage provider_ref partial unique index must reject duplicates"
        );
        upgraded
            .conn
            .execute(
                "DELETE FROM attachments WHERE vm_id='vm-1' AND attachment_id='nic-dup-0017'",
                [],
            )
            .unwrap();

        // Operation kind CHECK accepts every network kind and rejects unknown
        // or volume-subject misuse.
        for (op_id, kind) in [
            ("op-0017-attach-network", "attach_network"),
            ("op-0017-detach-network", "detach_network"),
            ("op-0017-replace-network", "replace_network_attachment"),
        ] {
            upgraded
                .conn
                .execute(
                    "INSERT INTO operations (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,status,retry_count,max_retries) VALUES (?1,?2,'vm-1',NULL,'fp','{}','accepted',0,0)",
                    params![op_id, kind],
                )
                .unwrap_or_else(|error| panic!("0017 must accept kind {kind}: {error}"));
            upgraded
                .conn
                .execute("DELETE FROM operations WHERE operation_id=?1", [op_id])
                .unwrap();
        }
        assert!(
            upgraded
                .conn
                .execute(
                    "INSERT INTO operations (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,status,retry_count,max_retries) VALUES ('op-0017-unknown','not_a_kind','vm-1',NULL,'fp','{}','accepted',0,0)",
                    [],
                )
                .is_err(),
            "unknown operation kind must remain rejected"
        );
        assert!(
            upgraded
                .conn
                .execute(
                    "INSERT INTO operations (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,status,retry_count,max_retries) VALUES ('op-0017-replace-volume','replace_network_attachment',NULL,'vol-1','fp','{}','accepted',0,0)",
                    [],
                )
                .is_err(),
            "replace_network_attachment remains a VM-subject operation"
        );
        let fk_violations: i64 = upgraded
            .conn
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(fk_violations, 0, "0017 upgrade must preserve foreign keys");
        drop(upgraded);
        CoreStore::open_existing(&path).expect("upgraded authority must validate and reopen");
    }

    #[test]
    fn migration_0015_schema_enforces_uniqueness_and_marker_checks() {
        let (_directory, _path, mut store) = new_store();
        store.create_vm(&vm("vm-1", 1)).unwrap();
        let metadata = migration_metadata(None);
        let accepted = accept_source_migration(
            &mut store,
            "m-schema",
            "vm-1",
            "migration:m-schema:source",
            "key-schema",
            &serde_json::json!({"migration": "m-schema"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        let source_op = "migration:m-schema:source";

        // Primary key uniqueness on (migration_id, role).
        assert!(store
            .conn
            .execute(
                "INSERT INTO migration_records (migration_id,role,operation_id,vm_id,peer_node_id,mode,placement_generation,handoff_epoch,receiver_url,local_phase) VALUES ('m-schema','source','other-op','vm-1','peer-node-2','shared_storage_memory',3,4,'tcp://10.0.0.2:49152','accepted')",
                [],
            )
            .is_err());

        // Unique active migration per VM across roles, while an inactive
        // record does not block a new active one.
        let request = serde_json::json!({"migration": "m-other"});
        let other_op = migration_operation("other-op", OperationKind::MigrateVm, "vm-1", &request);
        store
            .conn
            .execute(
                "INSERT INTO operations (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,status,retry_count,max_retries) VALUES (?1,'migrate_vm','vm-1',NULL,?2,?3,'accepted',0,3)",
                params![
                    other_op.id.as_str(),
                    other_op.request_fingerprint,
                    canonical_json(&request).unwrap()
                ],
            )
            .unwrap();
        assert!(store
            .conn
            .execute(
                "INSERT INTO migration_records (migration_id,role,operation_id,vm_id,peer_node_id,mode,placement_generation,handoff_epoch,receiver_url,local_phase,active) VALUES ('m-other','destination','other-op','vm-1','peer-node-2','shared_storage_memory',3,4,'tcp://10.0.0.2:49152','accepted',1)",
                [],
            )
            .is_err());
        store
            .conn
            .execute(
                "INSERT INTO migration_records (migration_id,role,operation_id,vm_id,peer_node_id,mode,placement_generation,handoff_epoch,receiver_url,local_phase,active) VALUES ('m-other','destination','other-op','vm-1','peer-node-2','shared_storage_memory',3,4,'tcp://10.0.0.2:49152','completed',0)",
                [],
            )
            .unwrap();
        // A second inactive destination row with the same unique active-free
        // key is still refused by the primary key.
        assert!(store
            .conn
            .execute(
                "UPDATE migration_records SET active=1 WHERE migration_id='m-other' AND role='destination'",
                [],
            )
            .is_err());

        // Role/marker and refusal/clearance paired CHECKs.
        assert!(store
            .conn
            .execute(
                "UPDATE migration_records SET intent_recorded_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id='m-other' AND role='destination'",
                [],
            )
            .is_err());
        assert!(store
            .conn
            .execute(
                "UPDATE migration_records SET intent_cleared_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id='m-schema' AND role='source'",
                [],
            )
            .is_err());
        assert!(store
            .conn
            .execute(
                "UPDATE migration_records SET refusal_code='MIGRATION_DEST_CONFLICT' WHERE migration_id='m-schema' AND role='source'",
                [],
            )
            .is_err());

        // Operation kind/subject checks accept the additive kinds and still
        // reject unknown kinds or a volume subject for a VM-only kind.
        let insert_raw_operation = |id: &str,
                                    kind: &str,
                                    vm: Option<&str>,
                                    volume: Option<&str>| {
            let request = serde_json::json!({"raw": id});
            store.conn.execute(
                "INSERT INTO operations (operation_id,kind,vm_id,volume_id,request_fingerprint,request_json,status,retry_count,max_retries) VALUES (?1,?2,?3,?4,?5,?6,'accepted',0,3)",
                params![
                    id,
                    kind,
                    vm,
                    volume,
                    canonical_request_fingerprint(&request).unwrap(),
                    canonical_json(&request).unwrap()
                ],
            )
        };
        assert!(
            insert_raw_operation("op-cancel-raw", "cancel_migration", Some("vm-1"), None).is_ok()
        );
        assert!(insert_raw_operation("op-pause-raw", "pause_vm", Some("vm-1"), None).is_ok());
        assert!(
            insert_raw_operation("op-migrate-bad-subject", "migrate_vm", None, Some("vol-1"))
                .is_err()
        );
        assert!(insert_raw_operation(
            "op-cancel-bad-subject",
            "cancel_migration",
            None,
            Some("vol-1")
        )
        .is_err());
        assert!(insert_raw_operation("op-unknown-kind", "not_a_kind", Some("vm-1"), None).is_err());

        // Cancellation marker uniqueness and consumed/outcome pairing.
        let cancel = accept_cancel_migration(
            &mut store,
            "m-schema",
            "vm-1",
            MigrationRole::Source,
            "key-schema-cancel",
            &serde_json::json!({"cancel": "m-schema"}),
            1,
            3,
            4,
        )
        .unwrap();
        assert_eq!(cancel.disposition, Acceptance::Accepted);
        assert!(store
            .conn
            .execute(
                "UPDATE migration_cancellations SET consumed_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE operation_id='migration:m-schema:cancel:source'",
                [],
            )
            .is_err());
        assert!(store
            .conn
            .execute(
                "UPDATE migration_cancellations SET outcome='needs_attention' WHERE operation_id='migration:m-schema:cancel:source'",
                [],
            )
            .is_err());
        assert!(store
            .conn
            .execute(
                "INSERT INTO migration_cancellations (operation_id,migration_id,target_role,target_operation_id,vm_id,placement_generation,handoff_epoch) VALUES ('op-cancel-raw','m-schema','source','migration:m-schema:source','vm-1',3,4)",
                [],
            )
            .is_err());
        let fk_violations: i64 = store
            .conn
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(fk_violations, 0);
        assert!(store
            .migration_record_by_operation(&OperationId::new(source_op).unwrap())
            .unwrap()
            .is_some());
    }

    #[test]
    fn migration_resolution_requires_needs_attention_and_destination_activation_proof() {
        let (_directory, path, mut store) = new_store();
        store.create_vm(&vm("vm-dest-res", 1)).unwrap();
        let metadata = migration_metadata(None);
        let request = serde_json::json!({"migration": "m-dest-res"});
        accept_destination_migration(
            &mut store,
            "m-dest-res",
            "vm-dest-res",
            "migration:m-dest-res:destination",
            "key-dest-res",
            &request,
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let migration_id = MigrationId::new("m-dest-res").unwrap();
        let op_id = OperationId::new("migration:m-dest-res:destination").unwrap();
        store.claim_operation(&op_id, "attempt-dest-res").unwrap();

        // Accepted/transitional records are not resolvable.
        for completed in [true, false] {
            assert!(matches!(
                store.resolve_migration_needs_attention(
                    &migration_id,
                    MigrationRole::Destination,
                    &op_id,
                    completed,
                    "must not resolve accepted",
                ),
                Err(StoreError::Conflict { .. })
            ));
        }
        store
            .record_migration_standby_preparing(&migration_id, &op_id, None)
            .unwrap();
        store
            .record_migration_receiver_ready(&migration_id, &op_id, None)
            .unwrap();
        store
            .record_migration_receive_started(&migration_id, &op_id, None)
            .unwrap();
        for completed in [true, false] {
            assert!(matches!(
                store.resolve_migration_needs_attention(
                    &migration_id,
                    MigrationRole::Destination,
                    &op_id,
                    completed,
                    "must not resolve in-flight transfer",
                ),
                Err(StoreError::Conflict { .. })
            ));
        }
        store
            .record_migration_receive_completed(&migration_id, &op_id, None)
            .unwrap();
        store
            .record_migration_activation_observed(&migration_id, &op_id, None)
            .unwrap();
        assert!(matches!(
            store.resolve_migration_needs_attention(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                true,
                "must not resolve activated phase",
            ),
            Err(StoreError::Conflict { .. })
        ));

        let attention = store
            .record_migration_needs_attention(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                Some("MIGRATION_CUTOVER_UNKNOWN"),
                "destination activation proof was not committed",
            )
            .unwrap();
        assert_eq!(attention.local_phase, MigrationPhase::NeedsAttention);
        assert!(attention.active);
        assert!(attention.activated_at.is_none());

        // Destination forward completion requires durable activation proof.
        let rejected = store
            .resolve_migration_needs_attention(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                true,
                "premature destination completion",
            )
            .unwrap_err();
        assert!(matches!(rejected, StoreError::Conflict { .. }));
        let unchanged = store
            .migration_record(&migration_id, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.local_phase, MigrationPhase::NeedsAttention);
        assert!(unchanged.active);
        assert!(unchanged.resolution_note.is_none());
        assert_eq!(
            unchanged.refusal_code.as_deref(),
            Some("MIGRATION_CUTOVER_UNKNOWN")
        );

        // A failed/inspected resolution records operator evidence while
        // preserving the active NeedsAttention refusal fields.
        let note = "inspected: CP activation not yet proven";
        let resolved = store
            .resolve_migration_needs_attention(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                false,
                note,
            )
            .unwrap();
        assert_eq!(resolved.local_phase, MigrationPhase::NeedsAttention);
        assert!(resolved.active);
        assert!(resolved.terminal_at.is_none());
        assert_eq!(resolved.resolution_note.as_deref(), Some(note));
        assert_eq!(resolved.resolution_completed, Some(false));
        assert!(resolved.resolution_recorded_at.is_some());
        assert_eq!(
            resolved.refusal_code.as_deref(),
            Some("MIGRATION_CUTOVER_UNKNOWN")
        );
        assert_eq!(
            resolved.refusal_reason.as_deref(),
            Some("destination activation proof was not committed")
        );
        let payload_json: String = store
            .conn
            .query_row(
                "SELECT payload_json FROM events WHERE kind='migration.needs_attention_resolved' AND operation_id=?1 ORDER BY sequence DESC LIMIT 1",
                [op_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        let payload: serde_json::Value = serde_json::from_str(&payload_json).unwrap();
        assert_eq!(payload["completed"], serde_json::json!(false));
        assert_eq!(payload["note"], serde_json::json!(note));
        assert_eq!(
            payload["refusal_code"],
            serde_json::json!("MIGRATION_CUTOVER_UNKNOWN")
        );
        assert_eq!(
            payload["previous_local_phase"],
            serde_json::json!("needs_attention")
        );
        assert!(payload["receive_started_at"].is_string());
        assert!(payload["activated_at"].is_null());

        // Failed resolution state survives strict integrity validation on reopen.
        drop(store);
        let mut store = CoreStore::open_existing(&path).unwrap();
        let reopened = store
            .migration_record(&migration_id, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(reopened.resolution_note.as_deref(), Some(note));
        assert_eq!(reopened.resolution_completed, Some(false));

        // With durable activation proof present, forward completion resolves.
        store
            .conn
            .execute(
                "UPDATE migration_records SET activated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE migration_id=?1 AND role='destination'",
                [migration_id.as_str()],
            )
            .unwrap();
        let completion_note = "operator confirmed destination activation";
        let completed = store
            .resolve_migration_needs_attention(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                true,
                completion_note,
            )
            .unwrap();
        assert_eq!(completed.local_phase, MigrationPhase::Completed);
        assert!(!completed.active);
        assert!(completed.terminal_at.is_some());
        assert_eq!(completed.resolution_note.as_deref(), Some(completion_note));
        assert_eq!(completed.resolution_completed, Some(true));
        assert_eq!(
            completed.refusal_code.as_deref(),
            Some("MIGRATION_CUTOVER_UNKNOWN")
        );
        assert_eq!(
            completed.refusal_reason.as_deref(),
            Some("destination activation proof was not committed")
        );
        let event_count: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM events WHERE kind='migration.needs_attention_resolved' AND operation_id=?1",
                [op_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(event_count, 2);
        assert!(matches!(
            store.resolve_migration_needs_attention(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                true,
                "second completion must fail closed",
            ),
            Err(StoreError::Conflict { .. })
        ));
        drop(store);
        let store = CoreStore::open_existing(&path).unwrap();
        let persisted = store
            .migration_record(&migration_id, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(persisted.local_phase, MigrationPhase::Completed);
        assert_eq!(persisted.resolution_note.as_deref(), Some(completion_note));
        assert_eq!(persisted.resolution_completed, Some(true));
    }

    #[test]
    fn migration_resolution_source_completion_requires_send_and_cutover_evidence() {
        let (_directory, path, mut store) = new_store();
        let metadata = migration_metadata(None);

        // Source in NeedsAttention with no send/cutover proof cannot complete.
        store.create_vm(&vm("vm-src-pre", 1)).unwrap();
        accept_source_migration(
            &mut store,
            "m-src-pre",
            "vm-src-pre",
            "migration:m-src-pre:source",
            "key-src-pre",
            &serde_json::json!({"migration": "m-src-pre"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let pre_migration = MigrationId::new("m-src-pre").unwrap();
        let pre_op = OperationId::new("migration:m-src-pre:source").unwrap();
        store.claim_operation(&pre_op, "attempt-src-pre").unwrap();
        store
            .record_migration_source_intent(&pre_migration, &pre_op, None)
            .unwrap();
        store
            .record_migration_needs_attention(
                &pre_migration,
                MigrationRole::Source,
                &pre_op,
                Some("MIGRATION_PRECONDITION_FAILED"),
                "pre-send inspection",
            )
            .unwrap();
        assert!(matches!(
            store.resolve_migration_needs_attention(
                &pre_migration,
                MigrationRole::Source,
                &pre_op,
                true,
                "pre-send source cannot complete as migrated",
            ),
            Err(StoreError::Conflict { .. })
        ));

        // Send invoked without cutover proof also cannot complete.
        store.create_vm(&vm("vm-src-no-cut", 1)).unwrap();
        accept_source_migration(
            &mut store,
            "m-src-no-cut",
            "vm-src-no-cut",
            "migration:m-src-no-cut:source",
            "key-src-no-cut",
            &serde_json::json!({"migration": "m-src-no-cut"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let no_cut_migration = MigrationId::new("m-src-no-cut").unwrap();
        let no_cut_op = OperationId::new("migration:m-src-no-cut:source").unwrap();
        store
            .claim_operation(&no_cut_op, "attempt-src-no-cut")
            .unwrap();
        store
            .record_migration_source_intent(&no_cut_migration, &no_cut_op, None)
            .unwrap();
        store
            .record_migration_send_invoked(&no_cut_migration, &no_cut_op, None)
            .unwrap();
        store
            .record_migration_needs_attention(
                &no_cut_migration,
                MigrationRole::Source,
                &no_cut_op,
                Some("MIGRATION_CUTOVER_UNKNOWN"),
                "send outcome ambiguous",
            )
            .unwrap();
        assert!(matches!(
            store.resolve_migration_needs_attention(
                &no_cut_migration,
                MigrationRole::Source,
                &no_cut_op,
                true,
                "send alone is not cutover proof",
            ),
            Err(StoreError::Conflict { .. })
        ));
        let inspected = store
            .resolve_migration_needs_attention(
                &no_cut_migration,
                MigrationRole::Source,
                &no_cut_op,
                false,
                "inspected: source must stay fenced",
            )
            .unwrap();
        assert_eq!(inspected.local_phase, MigrationPhase::NeedsAttention);
        assert!(inspected.active);
        assert_eq!(inspected.resolution_completed, Some(false));
        assert_eq!(
            inspected.refusal_code.as_deref(),
            Some("MIGRATION_CUTOVER_UNKNOWN")
        );

        // With send + cutover evidence, source completion resolves durably
        // while retaining the fenced source intent and original refusal.
        store.create_vm(&vm("vm-src-done", 1)).unwrap();
        let vm_id = VmId::new("vm-src-done").unwrap();
        accept_source_migration(
            &mut store,
            "m-src-done",
            "vm-src-done",
            "migration:m-src-done:source",
            "key-src-done",
            &serde_json::json!({"migration": "m-src-done"}),
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let done_migration = MigrationId::new("m-src-done").unwrap();
        let done_op = OperationId::new("migration:m-src-done:source").unwrap();
        store.claim_operation(&done_op, "attempt-src-done").unwrap();
        store
            .record_migration_source_intent(&done_migration, &done_op, None)
            .unwrap();
        store
            .record_migration_send_invoked(&done_migration, &done_op, None)
            .unwrap();
        store
            .record_migration_cutover_observed(&done_migration, &done_op, None)
            .unwrap();
        store
            .record_migration_needs_attention(
                &done_migration,
                MigrationRole::Source,
                &done_op,
                Some("MIGRATION_CUTOVER_UNKNOWN"),
                "cutover observed but terminal completion was not recorded",
            )
            .unwrap();
        let note = "inspection confirmed cutover; completing source record";
        let completed = store
            .resolve_migration_needs_attention(
                &done_migration,
                MigrationRole::Source,
                &done_op,
                true,
                note,
            )
            .unwrap();
        assert_eq!(completed.local_phase, MigrationPhase::Completed);
        assert!(!completed.active);
        assert!(completed.terminal_at.is_some());
        assert!(completed.send_invoked_at.is_some());
        assert!(completed.cutover_observed_at.is_some());
        assert!(completed.has_unresolved_source_intent());
        assert_eq!(completed.resolution_note.as_deref(), Some(note));
        assert_eq!(completed.resolution_completed, Some(true));
        assert_eq!(
            completed.refusal_code.as_deref(),
            Some("MIGRATION_CUTOVER_UNKNOWN")
        );
        assert_eq!(
            completed.refusal_reason.as_deref(),
            Some("cutover observed but terminal completion was not recorded")
        );
        let fence = store
            .migration_start_fence_for_vm(&vm_id)
            .unwrap()
            .expect("completed source remains fenced against local start");
        assert_eq!(fence.restart_class, MigrationRestartClass::PostCutover);
        let payload_json: String = store
            .conn
            .query_row(
                "SELECT payload_json FROM events WHERE kind='migration.needs_attention_resolved' AND operation_id=?1 ORDER BY sequence DESC LIMIT 1",
                [done_op.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        let payload: serde_json::Value = serde_json::from_str(&payload_json).unwrap();
        assert_eq!(payload["completed"], serde_json::json!(true));
        assert_eq!(payload["note"], serde_json::json!(note));
        assert!(payload["cutover_observed_at"].is_string());
        assert_eq!(
            payload["refusal_reason"],
            serde_json::json!("cutover observed but terminal completion was not recorded")
        );
        drop(store);
        let store = CoreStore::open_existing(&path).unwrap();
        let persisted = store
            .migration_record(&done_migration, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(persisted.local_phase, MigrationPhase::Completed);
        assert_eq!(persisted.resolution_note.as_deref(), Some(note));
        assert!(persisted.has_unresolved_source_intent());
        assert!(store
            .migration_start_fence_for_vm(&vm_id)
            .unwrap()
            .is_some());
    }

    #[test]
    fn migration_forward_completion_destination_requires_attention_and_proofs() {
        let (_directory, path, mut store) = new_store();
        let metadata = migration_metadata(None);

        fn prepare_destination(
            store: &mut CoreStore,
            suffix: &str,
            metadata: &OperationRequestMetadata,
        ) -> (MigrationId, OperationId) {
            let vm_id = format!("vm-{suffix}");
            let migration_id = format!("m-{suffix}");
            let operation_id = format!("migration:{migration_id}:destination");
            store.create_vm(&vm(&vm_id, 1)).unwrap();
            accept_destination_migration(
                store,
                &migration_id,
                &vm_id,
                &operation_id,
                &format!("key-{suffix}"),
                &serde_json::json!({"migration": migration_id}),
                1,
                metadata,
                3,
                4,
            )
            .unwrap();
            let migration_id = MigrationId::new(&migration_id).unwrap();
            let operation_id = OperationId::new(&operation_id).unwrap();
            store
                .claim_operation(&operation_id, &format!("attempt-{suffix}"))
                .unwrap();
            (migration_id, operation_id)
        }

        let note = "runtime re-verified destination activation";

        // Non-needs-attention and blank-note calls fail closed.
        let (accepted_migration, accepted_op) =
            prepare_destination(&mut store, "fwd-dst-accepted", &metadata);
        assert!(matches!(
            store.resolve_migration_needs_attention_forward_complete(
                &accepted_migration,
                MigrationRole::Destination,
                &accepted_op,
                note,
            ),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.resolve_migration_needs_attention_forward_complete(
                &accepted_migration,
                MigrationRole::Destination,
                &accepted_op,
                " ",
            ),
            Err(StoreError::InvalidDomain(_))
        ));
        assert_eq!(
            store
                .migration_record(&accepted_migration, MigrationRole::Destination)
                .unwrap()
                .unwrap()
                .local_phase,
            MigrationPhase::Accepted
        );

        // Active NeedsAttention without receive/activation proofs is rejected
        // without recording a resolution.
        store
            .record_migration_needs_attention(
                &accepted_migration,
                MigrationRole::Destination,
                &accepted_op,
                Some("MIGRATION_PRECONDITION_FAILED"),
                "no durable activation proof",
            )
            .unwrap();
        assert!(matches!(
            store.resolve_migration_needs_attention_forward_complete(
                &accepted_migration,
                MigrationRole::Destination,
                &accepted_op,
                note,
            ),
            Err(StoreError::Conflict { .. })
        ));
        let missing = store
            .migration_record(&accepted_migration, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(missing.local_phase, MigrationPhase::NeedsAttention);
        assert!(missing.active);
        assert!(missing.terminal_at.is_none());
        assert!(missing.resolution_note.is_none());
        assert!(missing.resolution_completed.is_none());
        assert!(missing.receive_completed_at.is_none());
        assert!(missing.activation_observed_at.is_none());

        // Active cleanup_pending is not forward-completable even when later
        // proof fields are absent/present; it must use cleanup handling.
        let (cleanup_migration, cleanup_op) =
            prepare_destination(&mut store, "fwd-dst-cleanup", &metadata);
        store
            .record_migration_cleanup_pending(
                &cleanup_migration,
                MigrationRole::Destination,
                &cleanup_op,
                "MIGRATION_PRECONDITION_FAILED",
                "standby cleanup pending",
            )
            .unwrap();
        assert!(matches!(
            store.resolve_migration_needs_attention_forward_complete(
                &cleanup_migration,
                MigrationRole::Destination,
                &cleanup_op,
                note,
            ),
            Err(StoreError::Conflict { .. })
        ));
        assert_eq!(
            store
                .migration_record(&cleanup_migration, MigrationRole::Destination)
                .unwrap()
                .unwrap()
                .local_phase,
            MigrationPhase::CleanupPending
        );

        // Receive completion alone (no activation observation) is not enough.
        let (partial_migration, partial_op) =
            prepare_destination(&mut store, "fwd-dst-partial", &metadata);
        store
            .record_migration_standby_preparing(&partial_migration, &partial_op, None)
            .unwrap();
        store
            .record_migration_receiver_ready(&partial_migration, &partial_op, None)
            .unwrap();
        store
            .record_migration_receive_started(&partial_migration, &partial_op, None)
            .unwrap();
        store
            .record_migration_receive_completed(&partial_migration, &partial_op, None)
            .unwrap();
        store
            .record_migration_needs_attention(
                &partial_migration,
                MigrationRole::Destination,
                &partial_op,
                Some("MIGRATION_ACTIVATION_FAILED"),
                "activation not observed",
            )
            .unwrap();
        assert!(matches!(
            store.resolve_migration_needs_attention_forward_complete(
                &partial_migration,
                MigrationRole::Destination,
                &partial_op,
                note,
            ),
            Err(StoreError::Conflict { .. })
        ));
        let partial = store
            .migration_record(&partial_migration, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(partial.local_phase, MigrationPhase::NeedsAttention);
        assert!(partial.receive_completed_at.is_some());
        assert!(partial.activation_observed_at.is_none());
        assert!(partial.resolution_note.is_none());

        // Full durable proofs in active NeedsAttention resolve to Completed,
        // set activated_at if absent, preserve refusal evidence, and emit the
        // monotonic resolution event.
        let (migration_id, op_id) = prepare_destination(&mut store, "fwd-dst-complete", &metadata);
        store
            .record_migration_standby_preparing(&migration_id, &op_id, None)
            .unwrap();
        store
            .record_migration_receiver_ready(&migration_id, &op_id, None)
            .unwrap();
        store
            .record_migration_receive_started(&migration_id, &op_id, None)
            .unwrap();
        store
            .record_migration_receive_completed(&migration_id, &op_id, None)
            .unwrap();
        store
            .record_migration_activation_observed(&migration_id, &op_id, None)
            .unwrap();
        let attention = store
            .record_migration_needs_attention(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                Some("MIGRATION_ACTIVATION_FAILED"),
                "running-state observation failed before forward completion",
            )
            .unwrap();
        assert_eq!(attention.local_phase, MigrationPhase::NeedsAttention);
        assert!(attention.activated_at.is_none());
        assert!(attention.receive_completed_at.is_some());
        assert!(attention.activation_observed_at.is_some());

        let wrong_op = OperationId::new("migration:m-other:destination").unwrap();
        assert!(matches!(
            store.resolve_migration_needs_attention_forward_complete(
                &migration_id,
                MigrationRole::Destination,
                &wrong_op,
                note,
            ),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.resolve_migration_needs_attention_forward_complete(
                &migration_id,
                MigrationRole::Source,
                &op_id,
                note,
            ),
            Err(StoreError::NotFound {
                kind: "migration",
                ..
            })
        ));
        let unchanged = store
            .migration_record(&migration_id, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.local_phase, MigrationPhase::NeedsAttention);
        assert!(unchanged.active);
        assert!(unchanged.resolution_note.is_none());

        let completed = store
            .resolve_migration_needs_attention_forward_complete(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                note,
            )
            .unwrap();
        assert_eq!(completed.local_phase, MigrationPhase::Completed);
        assert!(!completed.active);
        assert!(completed.terminal_at.is_some());
        assert!(completed.activated_at.is_some());
        assert!(completed.receive_completed_at.is_some());
        assert!(completed.activation_observed_at.is_some());
        assert_eq!(completed.resolution_note.as_deref(), Some(note));
        assert_eq!(completed.resolution_completed, Some(true));
        assert!(completed.resolution_recorded_at.is_some());
        assert_eq!(
            completed.refusal_code.as_deref(),
            Some("MIGRATION_ACTIVATION_FAILED")
        );
        assert_eq!(
            completed.refusal_reason.as_deref(),
            Some("running-state observation failed before forward completion")
        );
        assert!(!completed.holds_start_fence());
        assert!(store
            .active_migration_for_vm(&VmId::new("vm-fwd-dst-complete").unwrap())
            .unwrap()
            .is_none());

        let (event_id, payload_json): (String, String) = store
            .conn
            .query_row(
                "SELECT event_id,payload_json FROM events WHERE kind='migration.needs_attention_resolved' AND operation_id=?1 ORDER BY sequence DESC LIMIT 1",
                [op_id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            event_id,
            format!("{}:migration-resolution:1", op_id.as_str())
        );
        let payload: serde_json::Value = serde_json::from_str(&payload_json).unwrap();
        assert_eq!(payload["completed"], serde_json::json!(true));
        assert_eq!(payload["role"], serde_json::json!("destination"));
        assert_eq!(payload["note"], serde_json::json!(note));
        assert_eq!(
            payload["previous_local_phase"],
            serde_json::json!("needs_attention")
        );
        assert_eq!(
            payload["refusal_code"],
            serde_json::json!("MIGRATION_ACTIVATION_FAILED")
        );
        assert!(payload["receive_started_at"].is_string());
        assert!(payload["receive_completed_at"].is_string());
        assert!(payload["activation_observed_at"].is_string());
        assert!(payload["cutover_observed_at"].is_string());
        assert!(payload["activated_at"].is_string());
        assert_eq!(
            payload["activated_at"].as_str(),
            completed.activated_at.as_deref()
        );

        // Replay/terminal completion conflicts and never mutates the record.
        assert!(matches!(
            store.resolve_migration_needs_attention_forward_complete(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                "second forward completion must fail closed",
            ),
            Err(StoreError::Conflict { .. })
        ));
        let terminal = store
            .migration_record(&migration_id, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(terminal, completed);

        drop(store);
        let reopened = CoreStore::open_existing(&path).unwrap();
        let persisted = reopened
            .migration_record(&migration_id, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(persisted.local_phase, MigrationPhase::Completed);
        assert_eq!(persisted.resolution_completed, Some(true));
    }

    #[test]
    fn migration_forward_completion_source_requires_attention_and_proofs() {
        let (_directory, path, mut store) = new_store();
        let metadata = migration_metadata(None);

        fn prepare_source(
            store: &mut CoreStore,
            suffix: &str,
            metadata: &OperationRequestMetadata,
        ) -> (MigrationId, OperationId) {
            let vm_id = format!("vm-{suffix}");
            let migration_id = format!("m-{suffix}");
            let operation_id = format!("migration:{migration_id}:source");
            store.create_vm(&vm(&vm_id, 1)).unwrap();
            accept_source_migration(
                store,
                &migration_id,
                &vm_id,
                &operation_id,
                &format!("key-{suffix}"),
                &serde_json::json!({"migration": migration_id}),
                1,
                metadata,
                3,
                4,
            )
            .unwrap();
            let migration_id = MigrationId::new(&migration_id).unwrap();
            let operation_id = OperationId::new(&operation_id).unwrap();
            store
                .claim_operation(&operation_id, &format!("attempt-{suffix}"))
                .unwrap();
            (migration_id, operation_id)
        }

        let note = "runtime re-verified cutover and source completion";

        // Pre-send NeedsAttention lacks send/cutover proofs.
        let (pre_migration, pre_op) = prepare_source(&mut store, "fwd-src-pre", &metadata);
        store
            .record_migration_source_intent(&pre_migration, &pre_op, None)
            .unwrap();
        store
            .record_migration_needs_attention(
                &pre_migration,
                MigrationRole::Source,
                &pre_op,
                Some("MIGRATION_PRECONDITION_FAILED"),
                "pre-send quarantine",
            )
            .unwrap();
        assert!(matches!(
            store.resolve_migration_needs_attention_forward_complete(
                &pre_migration,
                MigrationRole::Source,
                &pre_op,
                note,
            ),
            Err(StoreError::Conflict { .. })
        ));
        let pre = store
            .migration_record(&pre_migration, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(pre.local_phase, MigrationPhase::NeedsAttention);
        assert!(pre.active);
        assert!(pre.send_invoked_at.is_none());
        assert!(pre.cutover_observed_at.is_none());
        assert!(pre.resolution_note.is_none());
        assert!(pre.has_unresolved_source_intent());

        // Send-invoked alone (without cutover proof) is not enough.
        let (no_cut_migration, no_cut_op) = prepare_source(&mut store, "fwd-src-nocut", &metadata);
        store
            .record_migration_source_intent(&no_cut_migration, &no_cut_op, None)
            .unwrap();
        store
            .record_migration_send_invoked(&no_cut_migration, &no_cut_op, None)
            .unwrap();
        store
            .record_migration_needs_attention(
                &no_cut_migration,
                MigrationRole::Source,
                &no_cut_op,
                Some("MIGRATION_CUTOVER_UNKNOWN"),
                "send outcome ambiguous",
            )
            .unwrap();
        assert!(matches!(
            store.resolve_migration_needs_attention_forward_complete(
                &no_cut_migration,
                MigrationRole::Source,
                &no_cut_op,
                note,
            ),
            Err(StoreError::Conflict { .. })
        ));
        let no_cut = store
            .migration_record(&no_cut_migration, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(no_cut.local_phase, MigrationPhase::NeedsAttention);
        assert!(no_cut.send_invoked_at.is_some());
        assert!(no_cut.cutover_observed_at.is_none());
        assert!(no_cut.resolution_note.is_none());
        assert!(no_cut.has_unresolved_source_intent());

        // Active cleanup_pending source is rejected.
        let (cleanup_migration, cleanup_op) =
            prepare_source(&mut store, "fwd-src-cleanup", &metadata);
        store
            .record_migration_source_intent(&cleanup_migration, &cleanup_op, None)
            .unwrap();
        store
            .record_migration_cleanup_pending(
                &cleanup_migration,
                MigrationRole::Source,
                &cleanup_op,
                "MIGRATION_PRECONDITION_FAILED",
                "source cleanup pending",
            )
            .unwrap();
        assert!(matches!(
            store.resolve_migration_needs_attention_forward_complete(
                &cleanup_migration,
                MigrationRole::Source,
                &cleanup_op,
                note,
            ),
            Err(StoreError::Conflict { .. })
        ));
        assert_eq!(
            store
                .migration_record(&cleanup_migration, MigrationRole::Source)
                .unwrap()
                .unwrap()
                .local_phase,
            MigrationPhase::CleanupPending
        );

        // A source NeedsAttention record with send/cutover proof but a cleared
        // intent is not forward-completable: the unresolved source intent is a
        // required proof and must never be recreated or overwritten.
        let (cleared_migration, cleared_op) =
            prepare_source(&mut store, "fwd-src-cleared-intent", &metadata);
        store
            .record_migration_source_intent(&cleared_migration, &cleared_op, None)
            .unwrap();
        store
            .record_migration_send_invoked(&cleared_migration, &cleared_op, None)
            .unwrap();
        store
            .record_migration_cutover_observed(&cleared_migration, &cleared_op, None)
            .unwrap();
        store
            .record_migration_needs_attention(
                &cleared_migration,
                MigrationRole::Source,
                &cleared_op,
                Some("MIGRATION_CUTOVER_UNKNOWN"),
                "source needs attention after proof",
            )
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE migration_records SET intent_cleared_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),intent_clear_reason='test_cleared_intent' WHERE migration_id=?1 AND role='source'",
                [cleared_migration.as_str()],
            )
            .unwrap();
        assert!(matches!(
            store.resolve_migration_needs_attention_forward_complete(
                &cleared_migration,
                MigrationRole::Source,
                &cleared_op,
                note,
            ),
            Err(StoreError::Conflict { .. })
        ));
        let cleared = store
            .migration_record(&cleared_migration, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(cleared.local_phase, MigrationPhase::NeedsAttention);
        assert!(cleared.active);
        assert!(cleared.terminal_at.is_none());
        assert!(cleared.send_invoked_at.is_some());
        assert!(cleared.cutover_observed_at.is_some());
        assert!(cleared.intent_cleared_at.is_some());
        assert_eq!(
            cleared.intent_clear_reason.as_deref(),
            Some("test_cleared_intent")
        );
        assert!(cleared.resolution_note.is_none());
        assert!(!cleared.has_unresolved_source_intent());

        // Full send + cutover proofs in active NeedsAttention complete while
        // retaining the unresolved source intent and post-cutover fence.
        let (migration_id, op_id) = prepare_source(&mut store, "fwd-src-complete", &metadata);
        let vm_id = VmId::new("vm-fwd-src-complete").unwrap();
        store
            .record_migration_source_intent(&migration_id, &op_id, None)
            .unwrap();
        store
            .record_migration_send_invoked(&migration_id, &op_id, None)
            .unwrap();
        store
            .record_migration_cutover_observed(&migration_id, &op_id, None)
            .unwrap();
        store
            .record_migration_needs_attention(
                &migration_id,
                MigrationRole::Source,
                &op_id,
                Some("MIGRATION_CUTOVER_UNKNOWN"),
                "cutover observed but source terminal transition failed",
            )
            .unwrap();
        let wrong_op = OperationId::new("migration:m-other:source").unwrap();
        assert!(matches!(
            store.resolve_migration_needs_attention_forward_complete(
                &migration_id,
                MigrationRole::Source,
                &wrong_op,
                note,
            ),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.resolve_migration_needs_attention_forward_complete(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                note,
            ),
            Err(StoreError::NotFound {
                kind: "migration",
                ..
            })
        ));
        assert!(matches!(
            store.resolve_migration_needs_attention_forward_complete(
                &migration_id,
                MigrationRole::Source,
                &op_id,
                " ",
            ),
            Err(StoreError::InvalidDomain(_))
        ));
        let unchanged = store
            .migration_record(&migration_id, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.local_phase, MigrationPhase::NeedsAttention);
        assert!(unchanged.active);
        assert!(unchanged.resolution_note.is_none());

        let completed = store
            .resolve_migration_needs_attention_forward_complete(
                &migration_id,
                MigrationRole::Source,
                &op_id,
                note,
            )
            .unwrap();
        assert_eq!(completed.local_phase, MigrationPhase::Completed);
        assert!(!completed.active);
        assert!(completed.terminal_at.is_some());
        assert!(completed.send_invoked_at.is_some());
        assert!(completed.cutover_observed_at.is_some());
        assert!(completed.activation_observed_at.is_none());
        assert!(completed.activated_at.is_none());
        assert_eq!(completed.resolution_note.as_deref(), Some(note));
        assert_eq!(completed.resolution_completed, Some(true));
        assert!(completed.resolution_recorded_at.is_some());
        assert_eq!(
            completed.refusal_code.as_deref(),
            Some("MIGRATION_CUTOVER_UNKNOWN")
        );
        assert_eq!(
            completed.refusal_reason.as_deref(),
            Some("cutover observed but source terminal transition failed")
        );
        assert!(completed.intent_recorded_at.is_some());
        assert!(completed.intent_cleared_at.is_none());
        assert!(completed.intent_clear_reason.is_none());
        assert!(completed.has_unresolved_source_intent());
        let fence = store
            .migration_start_fence_for_vm(&vm_id)
            .unwrap()
            .expect("completed source retains post-cutover fence");
        assert_eq!(fence.restart_class, MigrationRestartClass::PostCutover);

        let (event_id, payload_json): (String, String) = store
            .conn
            .query_row(
                "SELECT event_id,payload_json FROM events WHERE kind='migration.needs_attention_resolved' AND operation_id=?1 ORDER BY sequence DESC LIMIT 1",
                [op_id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            event_id,
            format!("{}:migration-resolution:1", op_id.as_str())
        );
        let payload: serde_json::Value = serde_json::from_str(&payload_json).unwrap();
        assert_eq!(payload["completed"], serde_json::json!(true));
        assert_eq!(payload["role"], serde_json::json!("source"));
        assert_eq!(payload["note"], serde_json::json!(note));
        assert_eq!(
            payload["previous_local_phase"],
            serde_json::json!("needs_attention")
        );
        assert!(payload["send_invoked_at"].is_string());
        assert!(payload["cutover_observed_at"].is_string());
        assert_eq!(
            payload["refusal_reason"],
            serde_json::json!("cutover observed but source terminal transition failed")
        );

        // Replay/terminal completion conflicts and preserves the record.
        assert!(matches!(
            store.resolve_migration_needs_attention_forward_complete(
                &migration_id,
                MigrationRole::Source,
                &op_id,
                "second forward completion must fail closed",
            ),
            Err(StoreError::Conflict { .. })
        ));
        let terminal = store
            .migration_record(&migration_id, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(terminal, completed);
        assert!(terminal.has_unresolved_source_intent());

        drop(store);
        let reopened = CoreStore::open_existing(&path).unwrap();
        let persisted = reopened
            .migration_record(&migration_id, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(persisted.local_phase, MigrationPhase::Completed);
        assert_eq!(persisted.resolution_completed, Some(true));
        assert!(persisted.has_unresolved_source_intent());
        assert!(reopened
            .migration_start_fence_for_vm(&vm_id)
            .unwrap()
            .is_some());
    }

    #[test]
    fn migration_destination_receiver_ready_blocks_refusal_rollback_and_pre_send_cancel() {
        let (_directory, _path, mut store) = new_store();
        store.create_vm(&vm("vm-ready-guard", 1)).unwrap();
        let metadata = migration_metadata(None);
        let request = serde_json::json!({"migration": "m-ready-guard"});
        accept_destination_migration(
            &mut store,
            "m-ready-guard",
            "vm-ready-guard",
            "migration:m-ready-guard:destination",
            "key-ready-guard",
            &request,
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let migration_id = MigrationId::new("m-ready-guard").unwrap();
        let op_id = OperationId::new("migration:m-ready-guard:destination").unwrap();
        store
            .claim_operation(&op_id, "attempt-ready-guard")
            .unwrap();
        let cancel = accept_cancel_migration(
            &mut store,
            "m-ready-guard",
            "vm-ready-guard",
            MigrationRole::Destination,
            "key-ready-guard-cancel",
            &serde_json::json!({"cancel": "m-ready-guard"}),
            1,
            3,
            4,
        )
        .unwrap();
        assert_eq!(cancel.disposition, Acceptance::Accepted);
        let cancel_op =
            migration_cancel_operation_id(&migration_id, MigrationRole::Destination).unwrap();

        store
            .record_migration_standby_preparing(&migration_id, &op_id, None)
            .unwrap();
        let ready = store
            .record_migration_receiver_ready(&migration_id, &op_id, None)
            .unwrap();
        assert_eq!(ready.local_phase, MigrationPhase::Prepared);
        assert!(ready.receiver_ready_at.is_some());
        assert!(ready.receive_started_at.is_none());
        assert_eq!(ready.restart_class(), MigrationRestartClass::PreCutover);

        // Durable receiver readiness already authorized source dispatch, so
        // rollback/refusal and PreSendRollback consumption are forbidden even
        // though receive_started_at is not durable yet.
        assert!(matches!(
            store.record_migration_refused(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                "MIGRATION_PRECONDITION_FAILED",
                "refusal after durable receiver readiness",
            ),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.record_migration_rolled_back(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                "rollback after durable receiver readiness",
            ),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.consume_migration_cancellation(
                &cancel_op,
                &op_id,
                MigrationCancellationOutcome::PreSendRollback,
            ),
            Err(StoreError::Conflict { .. })
        ));
        assert!(store
            .pending_migration_cancellation(&op_id)
            .unwrap()
            .is_some());

        let attention = store
            .record_migration_needs_attention(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                Some("MIGRATION_CUTOVER_UNKNOWN"),
                "cancelled after destination receiver readiness",
            )
            .unwrap();
        assert_eq!(attention.local_phase, MigrationPhase::NeedsAttention);
        assert!(attention.receiver_ready_at.is_some());
        assert!(attention.receive_started_at.is_none());
        assert!(attention.active);
        assert!(attention.terminal_at.is_none());

        // Progressed transitions remain fenced and only NeedsAttention
        // cancellation consumption is accepted.
        assert!(matches!(
            store.record_migration_receiver_ready(&migration_id, &op_id, None),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.record_migration_receive_started(&migration_id, &op_id, None),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.record_migration_refused(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                "MIGRATION_CUTOVER_UNKNOWN",
                "needs_attention is not refused",
            ),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.record_migration_rolled_back(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                "needs_attention is not rolled back",
            ),
            Err(StoreError::Conflict { .. })
        ));
        let consumed = store
            .consume_migration_cancellation(
                &cancel_op,
                &op_id,
                MigrationCancellationOutcome::NeedsAttention,
            )
            .unwrap();
        assert_eq!(
            consumed.outcome,
            Some(MigrationCancellationOutcome::NeedsAttention)
        );
        assert!(store
            .pending_migration_cancellation(&op_id)
            .unwrap()
            .is_none());
    }

    #[test]
    fn migration_destination_refusal_and_rollback_are_blocked_after_receive_start() {
        let (_directory, _path, mut store) = new_store();
        store.create_vm(&vm("vm-guard", 1)).unwrap();
        let metadata = migration_metadata(None);
        let request = serde_json::json!({"migration": "m-guard-pre"});
        accept_destination_migration(
            &mut store,
            "m-guard-pre",
            "vm-guard",
            "migration:m-guard-pre:destination",
            "key-guard-pre",
            &request,
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let pre_migration = MigrationId::new("m-guard-pre").unwrap();
        let pre_op = OperationId::new("migration:m-guard-pre:destination").unwrap();
        store.claim_operation(&pre_op, "attempt-guard-pre").unwrap();
        store
            .record_migration_standby_preparing(&pre_migration, &pre_op, None)
            .unwrap();
        // Before receive_started_at, rollback/refusal remain permitted.
        let rolled_back = store
            .record_migration_rolled_back(
                &pre_migration,
                MigrationRole::Destination,
                &pre_op,
                "cancelled_pre_send",
            )
            .unwrap();
        assert_eq!(rolled_back.local_phase, MigrationPhase::RolledBack);
        assert!(!rolled_back.active);

        let request = serde_json::json!({"migration": "m-guard-post"});
        accept_destination_migration(
            &mut store,
            "m-guard-post",
            "vm-guard",
            "migration:m-guard-post:destination",
            "key-guard-post",
            &request,
            1,
            &metadata,
            3,
            4,
        )
        .unwrap();
        let migration_id = MigrationId::new("m-guard-post").unwrap();
        let op_id = OperationId::new("migration:m-guard-post:destination").unwrap();
        store.claim_operation(&op_id, "attempt-guard-post").unwrap();
        store
            .record_migration_standby_preparing(&migration_id, &op_id, None)
            .unwrap();
        store
            .record_migration_receiver_ready(&migration_id, &op_id, None)
            .unwrap();
        let started = store
            .record_migration_receive_started(&migration_id, &op_id, None)
            .unwrap();
        assert_eq!(started.local_phase, MigrationPhase::Transferring);
        assert!(started.receive_started_at.is_some());

        let refusal = store
            .record_migration_refused(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                "MIGRATION_PRECONDITION_FAILED",
                "definitive receive error is post-receive-start",
            )
            .unwrap_err();
        assert!(matches!(refusal, StoreError::Conflict { .. }));
        let rollback = store
            .record_migration_rolled_back(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                "must not roll back after receive started",
            )
            .unwrap_err();
        assert!(matches!(rollback, StoreError::Conflict { .. }));
        let attention = store
            .record_migration_needs_attention(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                Some("MIGRATION_CUTOVER_UNKNOWN"),
                "receive error after receive started",
            )
            .unwrap();
        assert_eq!(attention.local_phase, MigrationPhase::NeedsAttention);
        assert!(attention.active);
        assert!(attention.receive_started_at.is_some());
        assert!(attention.terminal_at.is_none());
        assert!(matches!(
            store.record_migration_refused(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                "MIGRATION_CUTOVER_UNKNOWN",
                "needs_attention is not refused",
            ),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.record_migration_rolled_back(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                "needs_attention is not rolled back",
            ),
            Err(StoreError::Conflict { .. })
        ));
        let unchanged = store
            .migration_record(&migration_id, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.local_phase, MigrationPhase::NeedsAttention);
        assert_eq!(
            unchanged.refusal_code.as_deref(),
            Some("MIGRATION_CUTOVER_UNKNOWN")
        );
    }

    // ---- ADR-053 O2a online volume resize store contracts ---------------

    fn online_resize_request(
        volume_id: &str,
        online: bool,
        attached_vm_id: Option<&str>,
        attachment_id: Option<&str>,
    ) -> serde_json::Value {
        let mut command = serde_json::json!({
            "command": "resize_volume",
            "volume_id": volume_id,
            "source_generation": 3,
            "expected_generation": 3,
            "backend_class": "local",
            "size_bytes": 8192,
            "current_size_bytes": 4096,
            "image_type": "raw",
            "migratable": true,
            "nfs_mount_path": null,
            "nfs_fsid": null,
            "owner_id": "u-operator",
            "volume_kind": "data"
        });
        if let Some(vm_id) = attached_vm_id {
            command["attached_vm_id"] = serde_json::json!(vm_id);
        }
        if online {
            command["online"] = serde_json::json!(true);
        }
        if let Some(attachment_id) = attachment_id {
            command["attachment_id"] = serde_json::json!(attachment_id);
        }
        serde_json::json!({"command": command, "expected_vm_version": null})
    }

    fn seed_online_resize_vm(store: &mut CoreStore) {
        let mut definition = vm("vm-online", 1);
        definition.requested_power_state = RequestedPowerState::Running;
        definition.observed_power_state = ObservedPowerState::Running;
        definition.storage = vec![StorageAttachmentRef {
            attachment_id: "disk-online".to_owned(),
            storage_ref: "vol-online".to_owned(),
            read_only: false,
            size_bytes: None,
            seed_from: None,
            backend_class: None,
            nfs_mount_path: None,
            nfs_fsid: None,
            image_type: None,
            migratable: None,
            direct: None,
            locator: None,
        }];
        definition.networks.clear();
        store.create_vm(&definition).unwrap();
    }

    fn expect_resize_code(result: Result<()>, code: &str) {
        let error = result.expect_err(code);
        assert!(
            matches!(
                &error,
                StoreError::InvalidDomain(message) if message.starts_with(&format!("{code}:"))
            ),
            "expected {code}, got {error:?}"
        );
    }

    #[test]
    fn online_resize_validation_requires_exact_durable_attachment_and_running_vm() {
        let (_directory, _path, mut store) = new_store();
        seed_online_resize_vm(&mut store);

        store
            .validate_volume_resize_attachment_binding(
                "vol-online",
                Some("vm-online"),
                Some("disk-online"),
                true,
            )
            .expect("exact online binding");
        // Offline B3 behavior is unchanged on the same volume: it still
        // requires strict desired+observed Stopped.
        expect_resize_code(
            store.validate_volume_resize_attachment("vol-online", Some("vm-online")),
            "RESIZE_VM_NOT_STOPPED",
        );
        expect_resize_code(
            store.validate_volume_resize_attachment_binding(
                "vol-online",
                Some("vm-online"),
                None,
                false,
            ),
            "RESIZE_VM_NOT_STOPPED",
        );

        expect_resize_code(
            store.validate_volume_resize_attachment_binding(
                "vol-online",
                Some("vm-online"),
                Some("disk-online"),
                false,
            ),
            "RESIZE_ONLINE_FIELDS_INVALID",
        );
        expect_resize_code(
            store.validate_volume_resize_attachment_binding("vol-online", None, Some("a"), true),
            "RESIZE_ATTACHED_VM_REQUIRED",
        );
        expect_resize_code(
            store.validate_volume_resize_attachment_binding(
                "vol-online",
                Some("vm-online"),
                None,
                true,
            ),
            "RESIZE_ATTACHMENT_ID_REQUIRED",
        );
        expect_resize_code(
            store.validate_volume_resize_attachment_binding(
                "vol-online",
                Some("vm-online"),
                Some(""),
                true,
            ),
            "RESIZE_ATTACHMENT_ID_REQUIRED",
        );
        let unsafe_error = store
            .validate_volume_resize_attachment_binding(
                "vol-online",
                Some("vm-online"),
                Some("../bad"),
                true,
            )
            .expect_err("unsafe attachment id must be refused");
        assert!(
            matches!(&unsafe_error, StoreError::InvalidDomain(message) if message.contains("attachment_id")),
            "unexpected unsafe attachment error: {unsafe_error:?}"
        );
        expect_resize_code(
            store.validate_volume_resize_attachment_binding(
                "vol-online",
                Some("vm-other"),
                Some("disk-online"),
                true,
            ),
            "RESIZE_ATTACHED_VM_MISMATCH",
        );
        expect_resize_code(
            store.validate_volume_resize_attachment_binding(
                "vol-online",
                Some("vm-online"),
                Some("disk-other"),
                true,
            ),
            "RESIZE_ATTACHMENT_ID_MISMATCH",
        );
        expect_resize_code(
            store.validate_volume_resize_attachment_binding(
                "vol-detached",
                Some("vm-online"),
                Some("disk-online"),
                true,
            ),
            "RESIZE_ATTACHED_VM_MISMATCH",
        );

        store
            .conn
            .execute(
                "UPDATE vms SET requested_power_state='stopped' WHERE vm_id='vm-online'",
                [],
            )
            .unwrap();
        expect_resize_code(
            store.validate_volume_resize_attachment_binding(
                "vol-online",
                Some("vm-online"),
                Some("disk-online"),
                true,
            ),
            "RESIZE_VM_NOT_RUNNING",
        );
        store
            .conn
            .execute(
                "UPDATE vms SET requested_power_state='running', observed_power_state='unknown' \
                 WHERE vm_id='vm-online'",
                [],
            )
            .unwrap();
        expect_resize_code(
            store.validate_volume_resize_attachment_binding(
                "vol-online",
                Some("vm-online"),
                Some("disk-online"),
                true,
            ),
            "RESIZE_VM_STATE_UNOBSERVED",
        );
        store
            .conn
            .execute(
                "UPDATE vms SET observed_power_state='paused' WHERE vm_id='vm-online'",
                [],
            )
            .unwrap();
        expect_resize_code(
            store.validate_volume_resize_attachment_binding(
                "vol-online",
                Some("vm-online"),
                Some("disk-online"),
                true,
            ),
            "RESIZE_VM_NOT_RUNNING",
        );
    }

    #[test]
    fn online_resize_accept_refuses_partial_and_malformed_requests_atomically() {
        let (_directory, _path, mut store) = new_store();
        seed_online_resize_vm(&mut store);
        let cases = [
            (
                "online string",
                serde_json::json!({
                    "command": {
                        "command": "resize_volume",
                        "volume_id": "vol-online",
                        "source_generation": 3,
                        "expected_generation": 3,
                        "backend_class": "local",
                        "size_bytes": 8192,
                        "current_size_bytes": 4096,
                        "image_type": "raw",
                        "migratable": true,
                        "nfs_mount_path": null,
                        "nfs_fsid": null,
                        "owner_id": "u-operator",
                        "volume_kind": "data",
                        "attached_vm_id": "vm-online",
                        "online": "true",
                        "attachment_id": "disk-online"
                    },
                    "expected_vm_version": null
                }),
                "RESIZE_ONLINE_FIELDS_INVALID",
            ),
            (
                "attachment id number",
                serde_json::json!({
                    "command": {
                        "command": "resize_volume",
                        "volume_id": "vol-online",
                        "source_generation": 3,
                        "expected_generation": 3,
                        "backend_class": "local",
                        "size_bytes": 8192,
                        "current_size_bytes": 4096,
                        "image_type": "raw",
                        "migratable": true,
                        "nfs_mount_path": null,
                        "nfs_fsid": null,
                        "owner_id": "u-operator",
                        "volume_kind": "data",
                        "attached_vm_id": "vm-online",
                        "online": true,
                        "attachment_id": 7
                    },
                    "expected_vm_version": null
                }),
                "RESIZE_ONLINE_FIELDS_INVALID",
            ),
            (
                "online missing attachment",
                online_resize_request("vol-online", true, Some("vm-online"), None),
                "RESIZE_ATTACHMENT_ID_REQUIRED",
            ),
            (
                "online empty attachment",
                online_resize_request("vol-online", true, Some("vm-online"), Some("")),
                "RESIZE_ATTACHMENT_ID_REQUIRED",
            ),
            (
                "online missing attached vm",
                online_resize_request("vol-online", true, None, Some("disk-online")),
                "RESIZE_ATTACHED_VM_REQUIRED",
            ),
            (
                "offline with attachment id",
                online_resize_request("vol-online", false, Some("vm-online"), Some("disk-online")),
                "RESIZE_ONLINE_FIELDS_INVALID",
            ),
        ];
        for (index, (label, request, code)) in cases.into_iter().enumerate() {
            let operation = volume_operation(
                &format!("op-online-invalid-{index}"),
                OperationKind::ResizeVolume,
                "vol-online",
                &request,
            );
            let result = store.accept_operation(&AcceptOperation {
                operation: &operation,
                request: &request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "resize-online-tests",
                idempotency_key: &IdempotencyKey::new(format!("invalid-{index}")).unwrap(),
                expected_vm_version: None,
            });
            let error = result.expect_err(label);
            assert!(
                matches!(
                    &error,
                    StoreError::InvalidDomain(message) if message.contains(code)
                ),
                "{label}: expected {code}, got {error:?}"
            );
            let count: i64 = store
                .conn
                .query_row(
                    "SELECT count(*) FROM operations WHERE operation_id=?1",
                    [operation.id.as_str()],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(count, 0, "{label}: refused accept must roll back journal");
        }
    }

    #[test]
    fn operation_events_are_idempotent_ordered_and_conflict_fail_closed() {
        let (_directory, _path, mut store) = new_store();
        seed_online_resize_vm(&mut store);
        let request =
            online_resize_request("vol-online", true, Some("vm-online"), Some("disk-online"));
        let operation = volume_operation(
            "op-online-events",
            OperationKind::ResizeVolume,
            "vol-online",
            &request,
        );
        store
            .accept_operation(&AcceptOperation {
                operation: &operation,
                request: &request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "resize-online-tests",
                idempotency_key: &IdempotencyKey::new("events-key").unwrap(),
                expected_vm_version: None,
            })
            .unwrap();
        store
            .claim_operation(&operation.id, "attempt-events")
            .unwrap();

        let grown_payload =
            serde_json::json!({"new_size_bytes": 8192, "attachment_id": "disk-online"});
        let first = store
            .append_operation_event(
                &operation.id,
                "op-online-events:online-resize:storage-grown",
                "resize.storage_grown",
                grown_payload.clone(),
            )
            .unwrap();
        let replay = store
            .append_operation_event(
                &operation.id,
                "op-online-events:online-resize:storage-grown",
                "resize.storage_grown",
                grown_payload.clone(),
            )
            .unwrap();
        assert_eq!(first.id.as_str(), replay.id.as_str());
        assert_eq!(first.sequence, replay.sequence);
        assert!(matches!(
            store.append_operation_event(
                &operation.id,
                "op-online-events:online-resize:storage-grown",
                "resize.storage_grown",
                serde_json::json!({"new_size_bytes": 16384}),
            ),
            Err(StoreError::Integrity(_))
        ));
        assert!(matches!(
            store.append_operation_event(
                &operation.id,
                "op-online-events:online-resize:storage-grown",
                "resize.other",
                grown_payload.clone(),
            ),
            Err(StoreError::Integrity(_))
        ));
        assert!(matches!(
            store.append_operation_event(
                &OperationId::new("missing-op").unwrap(),
                "missing:event",
                "resize.storage_grown",
                grown_payload,
            ),
            Err(StoreError::NotFound { .. })
        ));
        assert!(matches!(
            store.append_operation_event(
                &operation.id,
                "bad event id",
                "resize.storage_grown",
                serde_json::json!({}),
            ),
            Err(StoreError::InvalidDomain(_))
        ));
        assert!(matches!(
            store.append_operation_event(
                &operation.id,
                "op-online-events:empty-kind",
                " ",
                serde_json::json!({}),
            ),
            Err(StoreError::InvalidDomain(_))
        ));
        store
            .append_operation_event(
                &operation.id,
                "op-online-events:online-resize:device-resized",
                "resize.device_resized",
                serde_json::json!({"new_size_bytes": 8192}),
            )
            .unwrap();
        let events = store.list_operation_events(&operation.id).unwrap();
        let kinds: Vec<&str> = events.iter().map(|event| event.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec![
                "operation.accepted",
                "operation.running",
                "resize.storage_grown",
                "resize.device_resized",
            ]
        );
        assert!(events
            .windows(2)
            .all(|pair| pair[0].sequence < pair[1].sequence));
        let payload = store
            .persist_terminal_operation(
                &operation.id,
                "attempt-events",
                OperationStatus::Succeeded,
                Some(&serde_json::json!({"capacity_exposed": true, "guest_grown": false})),
                None,
            )
            .unwrap();
        assert_eq!(payload.disposition, CompletionDisposition::Applied);
        let events = store.list_operation_events(&operation.id).unwrap();
        assert_eq!(events.len(), 5);
        assert_eq!(events[4].kind, "operation.succeeded");
        assert_eq!(
            events[4].id.as_str(),
            "op-online-events:terminal",
            "first terminal event id stays byte-compatible"
        );
    }

    #[test]
    fn partial_online_resize_rearms_same_operation_and_blocks_competing_resize() {
        let (_directory, _path, mut store) = new_store();
        seed_online_resize_vm(&mut store);
        let request =
            online_resize_request("vol-online", true, Some("vm-online"), Some("disk-online"));
        let operation = volume_operation(
            "op-online-partial",
            OperationKind::ResizeVolume,
            "vol-online",
            &request,
        );
        let accept = AcceptOperation {
            operation: &operation,
            request: &request,
            desired_vm: None,
            metadata: &test_metadata(),
            idempotency_scope: "resize-online-tests",
            idempotency_key: &IdempotencyKey::new("partial-key").unwrap(),
            expected_vm_version: None,
        };
        store.accept_operation(&accept).unwrap();
        store.claim_operation(&operation.id, "attempt-1").unwrap();
        store
            .append_operation_event(
                &operation.id,
                "op-online-partial:online-resize:storage-grown",
                "resize.storage_grown",
                serde_json::json!({"new_size_bytes": 8192}),
            )
            .unwrap();
        let partial_error = serde_json::json!({
            "code": "RESIZE_STORAGE_GROWN_DEVICE_PENDING",
            "message": "storage grown; device resize pending"
        });
        store
            .persist_terminal_operation(
                &operation.id,
                "attempt-1",
                OperationStatus::Failed,
                None,
                Some(&partial_error),
            )
            .unwrap();

        // A new different-size online operation for the same volume is
        // refused while the partial claim waits for same-op retry/inspection.
        let different =
            online_resize_request("vol-online", true, Some("vm-online"), Some("disk-online"));
        let mut different = different;
        different["command"]["size_bytes"] = serde_json::json!(16384);
        let different_op = volume_operation(
            "op-online-different",
            OperationKind::ResizeVolume,
            "vol-online",
            &different,
        );
        let error = store
            .accept_operation(&AcceptOperation {
                operation: &different_op,
                request: &different,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "resize-online-tests",
                idempotency_key: &IdempotencyKey::new("different-key").unwrap(),
                expected_vm_version: None,
            })
            .expect_err("partial claim must block competing resize");
        assert!(
            matches!(&error, StoreError::InvalidDomain(message) if message.starts_with("RESIZE_OPERATION_CONFLICT:")),
            "unexpected error: {error:?}"
        );

        let fingerprint = canonical_request_fingerprint(&request).unwrap();
        // Wrong key / wrong fingerprint fail closed without mutating.
        assert!(matches!(
            store.rearm_partial_resize_operation(
                &operation.id,
                "resize-online-tests",
                &IdempotencyKey::new("wrong-key").unwrap(),
                &fingerprint,
            ),
            Err(StoreError::Integrity(_))
        ));
        assert!(matches!(
            store.rearm_partial_resize_operation(
                &operation.id,
                "resize-online-tests",
                &IdempotencyKey::new("partial-key").unwrap(),
                "wrong-fingerprint",
            ),
            Err(StoreError::Integrity(_))
        ));
        assert_eq!(
            store.operation(&operation.id).unwrap().status,
            OperationStatus::Failed
        );

        let rearmed = store
            .rearm_partial_resize_operation(
                &operation.id,
                "resize-online-tests",
                &IdempotencyKey::new("partial-key").unwrap(),
                &fingerprint,
            )
            .unwrap()
            .expect("partial operation rearmed");
        assert_eq!(rearmed.disposition, Acceptance::Replay);
        assert_eq!(rearmed.operation.id, operation.id);
        assert_eq!(rearmed.operation.status, OperationStatus::Accepted);
        assert_eq!(rearmed.operation.attempt_count, 0);
        let events = store.list_operation_events(&operation.id).unwrap();
        assert_eq!(
            events.last().map(|event| event.kind.as_str()),
            Some("operation.rearmed")
        );
        assert!(
            events
                .iter()
                .any(|event| event.kind == "resize.storage_grown"),
            "rearm must preserve durable step evidence"
        );
        let entry = store.operation_entry(&operation.id).unwrap();
        assert_eq!(entry.operation.status, OperationStatus::Accepted);
        assert!(entry.error.is_none());
        assert!(entry.result.is_none());

        // Re-arming a non-partial operation is a no-op None.
        store.claim_operation(&operation.id, "attempt-2").unwrap();
        store
            .persist_terminal_operation(
                &operation.id,
                "attempt-2",
                OperationStatus::Succeeded,
                Some(&serde_json::json!({"capacity_exposed": true})),
                None,
            )
            .unwrap();
        assert!(store
            .rearm_partial_resize_operation(
                &operation.id,
                "resize-online-tests",
                &IdempotencyKey::new("partial-key").unwrap(),
                &fingerprint,
            )
            .unwrap()
            .is_none());
        // Once resolved, a new resize may be accepted.
        let accepted = store
            .accept_operation(&AcceptOperation {
                operation: &different_op,
                request: &different,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "resize-online-tests",
                idempotency_key: &IdempotencyKey::new("different-key").unwrap(),
                expected_vm_version: None,
            })
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
    }

    #[test]
    fn online_resize_terminal_failure_after_storage_growth_rewrites_to_typed_partial() {
        let (_directory, _path, mut store) = new_store();
        seed_online_resize_vm(&mut store);
        let request =
            online_resize_request("vol-online", true, Some("vm-online"), Some("disk-online"));
        let operation = volume_operation(
            "op-online-rewrite",
            OperationKind::ResizeVolume,
            "vol-online",
            &request,
        );
        store
            .accept_operation(&AcceptOperation {
                operation: &operation,
                request: &request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "resize-online-tests",
                idempotency_key: &IdempotencyKey::new("rewrite-key").unwrap(),
                expected_vm_version: None,
            })
            .unwrap();
        store
            .claim_operation(&operation.id, "attempt-rewrite")
            .unwrap();
        store
            .append_operation_event(
                &operation.id,
                "op-online-rewrite:online-resize:storage-grown",
                "resize.storage_grown",
                serde_json::json!({"new_size_bytes": 8192}),
            )
            .unwrap();
        let generic_error = serde_json::json!({
            "code": "DEVICE_RESIZE_BACKEND_FAILED",
            "message": "hypervisor device resize failed",
            "detail": {"retryable": true}
        });
        let completed = store
            .persist_terminal_operation(
                &operation.id,
                "attempt-rewrite",
                OperationStatus::Failed,
                None,
                Some(&generic_error),
            )
            .unwrap();
        assert_eq!(completed.disposition, CompletionDisposition::Applied);
        let entry = store.operation_entry(&operation.id).unwrap();
        assert_eq!(entry.operation.status, OperationStatus::Failed);
        let error = entry.error.as_ref().expect("typed partial error");
        assert_eq!(error["code"], "RESIZE_STORAGE_GROWN_DEVICE_PENDING");
        assert_eq!(error["partial"], true);
        assert_eq!(error["storage_grown"], true);
        assert_eq!(error["device_pending"], true);
        assert_eq!(error["cause_code"], "DEVICE_RESIZE_BACKEND_FAILED");
        assert_eq!(error["cause"], generic_error);
        assert!(
            error["reason"]
                .as_str()
                .unwrap()
                .contains("DEVICE_RESIZE_BACKEND_FAILED"),
            "reason must retain the original failure code: {error}"
        );
        let events = store.list_operation_events(&operation.id).unwrap();
        let terminals: Vec<&str> = events
            .iter()
            .filter(|event| event.kind.starts_with("operation."))
            .map(|event| event.kind.as_str())
            .collect();
        assert_eq!(
            terminals,
            vec![
                "operation.accepted",
                "operation.running",
                "operation.failed"
            ],
            "rewrite must keep a single deterministic Failed terminal event"
        );
        // Exact replay of the same attempt is deterministic and idempotent.
        let replay = store
            .persist_terminal_operation(
                &operation.id,
                "attempt-rewrite",
                OperationStatus::Failed,
                None,
                Some(&generic_error),
            )
            .unwrap();
        assert_eq!(replay.disposition, CompletionDisposition::Replay);
        assert_eq!(replay.entry.error.as_ref(), Some(error));
        assert_eq!(
            store.list_operation_events(&operation.id).unwrap().len(),
            events.len()
        );
        // The derived partial claim can be re-armed for same-operation retry.
        let fingerprint = canonical_request_fingerprint(&request).unwrap();
        assert!(store
            .rearm_partial_resize_operation(
                &operation.id,
                "resize-online-tests",
                &IdempotencyKey::new("rewrite-key").unwrap(),
                &fingerprint,
            )
            .unwrap()
            .is_some());
    }

    #[test]
    fn online_resize_terminal_rewrite_skips_typed_partial_resolved_and_non_online() {
        // Unsupported generic failure after storage growth becomes Failed
        // typed partial as well.
        let (_directory, _path, mut store) = new_store();
        seed_online_resize_vm(&mut store);
        let request =
            online_resize_request("vol-online", true, Some("vm-online"), Some("disk-online"));
        let unsupported_op = volume_operation(
            "op-online-rewrite-unsupported",
            OperationKind::ResizeVolume,
            "vol-online",
            &request,
        );
        store
            .accept_operation(&AcceptOperation {
                operation: &unsupported_op,
                request: &request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "resize-online-tests",
                idempotency_key: &IdempotencyKey::new("unsupported-key").unwrap(),
                expected_vm_version: None,
            })
            .unwrap();
        store
            .claim_operation(&unsupported_op.id, "attempt-unsupported")
            .unwrap();
        store
            .append_operation_event(
                &unsupported_op.id,
                "op-online-rewrite-unsupported:online-resize:storage-grown",
                "resize.storage_grown",
                serde_json::json!({"new_size_bytes": 8192}),
            )
            .unwrap();
        store
            .persist_terminal_operation(
                &unsupported_op.id,
                "attempt-unsupported",
                OperationStatus::Unsupported,
                None,
                Some(&serde_json::json!({"code": "UNSUPPORTED_DEVICE"})),
            )
            .unwrap();
        let unsupported_entry = store.operation_entry(&unsupported_op.id).unwrap();
        assert_eq!(unsupported_entry.operation.status, OperationStatus::Failed);
        assert_eq!(
            unsupported_entry.error.as_ref().unwrap()["code"],
            "RESIZE_STORAGE_GROWN_DEVICE_PENDING"
        );
        let events = store.list_operation_events(&unsupported_op.id).unwrap();
        assert_eq!(
            events.last().map(|event| event.kind.as_str()),
            Some("operation.failed")
        );

        // Already typed partial stays byte-for-byte as supplied (including
        // both Failed and Unsupported status normalization) and is not
        // rewritten again.
        for (suffix, status) in [
            ("failed", OperationStatus::Failed),
            ("unsupported", OperationStatus::Unsupported),
        ] {
            let (_directory, _path, mut store) = new_store();
            seed_online_resize_vm(&mut store);
            let request =
                online_resize_request("vol-online", true, Some("vm-online"), Some("disk-online"));
            let op_id = format!("op-online-already-partial-{suffix}");
            let op = volume_operation(&op_id, OperationKind::ResizeVolume, "vol-online", &request);
            store
                .accept_operation(&AcceptOperation {
                    operation: &op,
                    request: &request,
                    desired_vm: None,
                    metadata: &test_metadata(),
                    idempotency_scope: "resize-online-tests",
                    idempotency_key: &IdempotencyKey::new(format!("already-{suffix}")).unwrap(),
                    expected_vm_version: None,
                })
                .unwrap();
            store
                .claim_operation(&op.id, &format!("attempt-{suffix}"))
                .unwrap();
            store
                .append_operation_event(
                    &op.id,
                    &format!("{op_id}:online-resize:storage-grown"),
                    "resize.storage_grown",
                    serde_json::json!({"new_size_bytes": 8192}),
                )
                .unwrap();
            let typed = serde_json::json!({
                "code": "RESIZE_STORAGE_GROWN_DEVICE_PENDING",
                "reason": "already typed",
                "partial": true,
                "storage_grown": true,
                "device_pending": true
            });
            store
                .persist_terminal_operation(
                    &op.id,
                    &format!("attempt-{suffix}"),
                    status,
                    None,
                    Some(&typed),
                )
                .unwrap();
            let entry = store.operation_entry(&op.id).unwrap();
            assert_eq!(entry.operation.status, OperationStatus::Failed);
            assert_eq!(entry.error.as_ref(), Some(&typed));
        }

        // A completed device step prevents partial rewrite even when the
        // operation later fails.
        let (_directory, _path, mut store) = new_store();
        seed_online_resize_vm(&mut store);
        let request =
            online_resize_request("vol-online", true, Some("vm-online"), Some("disk-online"));
        let resolved_op = volume_operation(
            "op-online-rewrite-resolved",
            OperationKind::ResizeVolume,
            "vol-online",
            &request,
        );
        store
            .accept_operation(&AcceptOperation {
                operation: &resolved_op,
                request: &request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "resize-online-tests",
                idempotency_key: &IdempotencyKey::new("resolved-key").unwrap(),
                expected_vm_version: None,
            })
            .unwrap();
        store
            .claim_operation(&resolved_op.id, "attempt-resolved")
            .unwrap();
        store
            .append_operation_event(
                &resolved_op.id,
                "op-online-rewrite-resolved:online-resize:storage-grown",
                "resize.storage_grown",
                serde_json::json!({"new_size_bytes": 8192}),
            )
            .unwrap();
        store
            .append_operation_event(
                &resolved_op.id,
                "op-online-rewrite-resolved:online-resize:device-resized",
                "resize.device_resized",
                serde_json::json!({"new_size_bytes": 8192}),
            )
            .unwrap();
        let late_error = serde_json::json!({"code": "LATE_BOOKKEEPING_FAILURE"});
        store
            .persist_terminal_operation(
                &resolved_op.id,
                "attempt-resolved",
                OperationStatus::Failed,
                None,
                Some(&late_error),
            )
            .unwrap();
        let resolved_entry = store.operation_entry(&resolved_op.id).unwrap();
        assert_eq!(
            resolved_entry.error.as_ref(),
            Some(&late_error),
            "a completed device step must not be rewritten as device-pending"
        );

        // Offline resize terminal failure is never rewritten even if a stray
        // storage-growth event exists.
        let (_directory, _path, mut store) = new_store();
        seed_online_resize_vm(&mut store);
        store
            .conn
            .execute(
                "UPDATE vms SET requested_power_state='stopped', observed_power_state='stopped' WHERE vm_id='vm-online'",
                [],
            )
            .unwrap();
        let offline_request = online_resize_request("vol-online", false, Some("vm-online"), None);
        let offline_op = volume_operation(
            "op-offline-no-rewrite",
            OperationKind::ResizeVolume,
            "vol-online",
            &offline_request,
        );
        store
            .accept_operation(&AcceptOperation {
                operation: &offline_op,
                request: &offline_request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "resize-online-tests",
                idempotency_key: &IdempotencyKey::new("offline-key").unwrap(),
                expected_vm_version: None,
            })
            .unwrap();
        store
            .claim_operation(&offline_op.id, "attempt-offline")
            .unwrap();
        store
            .append_operation_event(
                &offline_op.id,
                "op-offline-no-rewrite:online-resize:storage-grown",
                "resize.storage_grown",
                serde_json::json!({"new_size_bytes": 8192}),
            )
            .unwrap();
        let offline_error = serde_json::json!({"code": "OFFLINE_RESIZE_FAILED"});
        store
            .persist_terminal_operation(
                &offline_op.id,
                "attempt-offline",
                OperationStatus::Failed,
                None,
                Some(&offline_error),
            )
            .unwrap();
        assert_eq!(
            store
                .operation_entry(&offline_op.id)
                .unwrap()
                .error
                .as_ref(),
            Some(&offline_error)
        );
    }

    #[test]
    fn offline_resize_is_refused_while_online_resize_is_active_or_partial() {
        let (_directory, _path, mut store) = new_store();
        seed_online_resize_vm(&mut store);
        let online_request =
            online_resize_request("vol-online", true, Some("vm-online"), Some("disk-online"));
        let online_op = volume_operation(
            "op-online-active",
            OperationKind::ResizeVolume,
            "vol-online",
            &online_request,
        );
        store
            .accept_operation(&AcceptOperation {
                operation: &online_op,
                request: &online_request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "resize-online-tests",
                idempotency_key: &IdempotencyKey::new("online-active-key").unwrap(),
                expected_vm_version: None,
            })
            .unwrap();
        // Make the offline B3 validation pass so the conflict gate itself is
        // what refuses the competing offline operation.
        store
            .conn
            .execute(
                "UPDATE vms SET requested_power_state='stopped', observed_power_state='stopped' WHERE vm_id='vm-online'",
                [],
            )
            .unwrap();
        let offline_request = online_resize_request("vol-online", false, Some("vm-online"), None);
        let offline_op = volume_operation(
            "op-offline-competing-active",
            OperationKind::ResizeVolume,
            "vol-online",
            &offline_request,
        );
        let error = store
            .accept_operation(&AcceptOperation {
                operation: &offline_op,
                request: &offline_request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "resize-online-tests",
                idempotency_key: &IdempotencyKey::new("offline-active-key").unwrap(),
                expected_vm_version: None,
            })
            .expect_err("active online resize must block a competing offline resize");
        assert!(
            matches!(&error, StoreError::InvalidDomain(message) if message.starts_with("RESIZE_OPERATION_CONFLICT:")),
            "unexpected error: {error:?}"
        );

        // Also prove the terminal typed partial blocks a new offline
        // operation until the existing operation is resolved/inspected.
        store.claim_operation(&online_op.id, "attempt-1").unwrap();
        store
            .persist_terminal_operation(
                &online_op.id,
                "attempt-1",
                OperationStatus::Failed,
                None,
                Some(&serde_json::json!({
                    "code": "RESIZE_STORAGE_GROWN_DEVICE_PENDING",
                    "message": "storage grown; device resize pending"
                })),
            )
            .unwrap();
        let offline_op_partial = volume_operation(
            "op-offline-competing-partial",
            OperationKind::ResizeVolume,
            "vol-online",
            &offline_request,
        );
        let error = store
            .accept_operation(&AcceptOperation {
                operation: &offline_op_partial,
                request: &offline_request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "resize-online-tests",
                idempotency_key: &IdempotencyKey::new("offline-partial-key").unwrap(),
                expected_vm_version: None,
            })
            .expect_err("partial online resize must block a competing offline resize");
        assert!(
            matches!(&error, StoreError::InvalidDomain(message) if message.starts_with("RESIZE_OPERATION_CONFLICT:")),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn rearmed_operation_attempt_events_avoid_id_collisions() {
        let (_directory, _path, mut store) = new_store();
        seed_online_resize_vm(&mut store);
        let request =
            online_resize_request("vol-online", true, Some("vm-online"), Some("disk-online"));
        let operation = volume_operation(
            "op-online-rearm-events",
            OperationKind::ResizeVolume,
            "vol-online",
            &request,
        );
        store
            .accept_operation(&AcceptOperation {
                operation: &operation,
                request: &request,
                desired_vm: None,
                metadata: &test_metadata(),
                idempotency_scope: "resize-online-tests",
                idempotency_key: &IdempotencyKey::new("rearm-events-key").unwrap(),
                expected_vm_version: None,
            })
            .unwrap();
        store.claim_operation(&operation.id, "attempt-a").unwrap();
        store
            .persist_terminal_operation(
                &operation.id,
                "attempt-a",
                OperationStatus::Failed,
                None,
                Some(&serde_json::json!({
                    "code": "RESIZE_STORAGE_GROWN_DEVICE_PENDING",
                    "message": "pending"
                })),
            )
            .unwrap();
        let fingerprint = canonical_request_fingerprint(&request).unwrap();
        store
            .rearm_partial_resize_operation(
                &operation.id,
                "resize-online-tests",
                &IdempotencyKey::new("rearm-events-key").unwrap(),
                &fingerprint,
            )
            .unwrap()
            .expect("rearmed");
        store.claim_operation(&operation.id, "attempt-b").unwrap();
        let events = store.list_operation_events(&operation.id).unwrap();
        let running_ids: Vec<&str> = events
            .iter()
            .filter(|event| event.kind == "operation.running")
            .map(|event| event.id.as_str())
            .collect();
        assert_eq!(
            running_ids,
            vec![
                "op-online-rearm-events:running:1",
                "op-online-rearm-events:running:2"
            ],
            "second claim after rearm must not collide with first running event"
        );
        store
            .persist_terminal_operation(
                &operation.id,
                "attempt-b",
                OperationStatus::Failed,
                None,
                Some(&serde_json::json!({
                    "code": "RESIZE_STORAGE_GROWN_DEVICE_PENDING",
                    "message": "still pending"
                })),
            )
            .unwrap();
        let events = store.list_operation_events(&operation.id).unwrap();
        let terminal_ids: Vec<&str> = events
            .iter()
            .filter(|event| event.kind == "operation.failed")
            .map(|event| event.id.as_str())
            .collect();
        assert_eq!(
            terminal_ids,
            vec![
                "op-online-rearm-events:terminal",
                "op-online-rearm-events:terminal:2"
            ],
            "terminal event after rearm must use a non-colliding id"
        );
        // Reopen validates all persisted event rows and reassessments.
        let path = _path;
        drop(store);
        let reopened = CoreStore::open_existing(&path).unwrap();
        assert_eq!(
            reopened.operation(&operation.id).unwrap().status,
            OperationStatus::Failed
        );
    }
    // ---- ADR-053 O2b online disk attach store contracts ----------------

    fn online_attach_request(
        vm_id: &str,
        volume_id: &str,
        attachment_id: &str,
        online: bool,
        expected_vm_version: u64,
    ) -> serde_json::Value {
        let mut command = serde_json::json!({
            "command": "attach_volume",
            "vm_id": vm_id,
            "attachment": {
                "attachment_id": attachment_id,
                "storage_ref": volume_id,
                "read_only": false,
                "size_bytes": null,
                "seed_from": null,
                "backend_class": "local",
                "image_type": "raw",
                "locator": format!("{volume_id}.img")
            }
        });
        if online {
            command["online"] = serde_json::json!(true);
        }
        serde_json::json!({
            "command": command,
            "expected_vm_version": expected_vm_version
        })
    }

    fn online_attach_attachment(volume_id: &str, attachment_id: &str) -> StorageAttachmentRef {
        StorageAttachmentRef {
            attachment_id: attachment_id.to_owned(),
            storage_ref: volume_id.to_owned(),
            read_only: false,
            size_bytes: None,
            seed_from: None,
            backend_class: Some("local".to_owned()),
            nfs_mount_path: None,
            nfs_fsid: None,
            image_type: Some("raw".to_owned()),
            migratable: None,
            direct: None,
            locator: Some(format!("{volume_id}.img")),
        }
    }

    fn seed_online_attach_vm(store: &mut CoreStore) {
        let mut definition = vm("vm-online", 1);
        definition.requested_power_state = RequestedPowerState::Running;
        definition.observed_power_state = ObservedPowerState::Running;
        definition.storage.clear();
        store.create_vm(&definition).unwrap();
    }

    fn attach_accept_operation(
        vm_id: &str,
        operation_id: &str,
        request: &serde_json::Value,
    ) -> Operation {
        let mut op = operation(
            operation_id,
            &canonical_request_fingerprint(request).unwrap(),
        );
        op.kind = OperationKind::AttachVolume;
        op.subject = OperationSubject::Vm(VmId::new(vm_id).unwrap());
        op
    }

    fn expect_attach_store_code(result: Result<AcceptedOperation>, code: &str) {
        let error = result.expect_err(code);
        assert!(
            matches!(
                &error,
                StoreError::InvalidDomain(message) if message.contains(code)
            ),
            "expected {code}, got {error:?}"
        );
    }

    #[test]
    fn online_attach_accept_refuses_malformed_partial_and_unqualified_atomically() {
        let (_directory, _path, mut store) = new_store();
        seed_online_attach_vm(&mut store);
        let base = online_attach_request("vm-online", "vol-online", "disk-online", true, 1);
        let mut cases: Vec<(String, serde_json::Value, &str)> = vec![
            (
                "online string".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["online"] = serde_json::json!("true");
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "missing attachment_id".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]
                        .as_object_mut()
                        .unwrap()
                        .remove("attachment_id");
                    r
                },
                "attachment_id",
            ),
            (
                "legacy derived id".to_owned(),
                online_attach_request("vm-online", "vol-online", "vol-online", true, 1),
                "ATTACH_LEGACY_ID_FORBIDDEN",
            ),
            (
                "unknown attachment field".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]["extra"] = serde_json::json!(1);
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "read-only".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]["read_only"] = serde_json::json!(true);
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "missing read_only".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]
                        .as_object_mut()
                        .unwrap()
                        .remove("read_only");
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "non-local class".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]["backend_class"] = serde_json::json!("nfs");
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "nfs identity".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]["nfs_mount_path"] = serde_json::json!("/mnt/x");
                    r["command"]["attachment"]["nfs_fsid"] = serde_json::json!("1");
                    r["command"]["attachment"]["migratable"] = serde_json::json!(false);
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "qcow2 image".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]["image_type"] = serde_json::json!("qcow2");
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "direct hint".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]["direct"] = serde_json::json!(true);
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "size hint".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]["size_bytes"] = serde_json::json!(1024);
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "seed hint".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]["seed_from"] = serde_json::json!("/seed.raw");
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "wrong locator".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]["locator"] = serde_json::json!("other.img");
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "missing locator".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]
                        .as_object_mut()
                        .unwrap()
                        .remove("locator");
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
        ];
        // Attachment id owned by another VM/volume is a conflict, checked in a
        // separate store below; here every case must roll back the journal.
        let attachment = online_attach_attachment("vol-online", "disk-online");
        for (index, (label, request, code)) in cases.drain(..).enumerate() {
            let mut desired = vm("vm-online", 2);
            desired.requested_power_state = RequestedPowerState::Running;
            desired.observed_power_state = ObservedPowerState::Running;
            desired.storage.clear();
            desired.storage.push(attachment.clone());
            let op = attach_accept_operation(
                "vm-online",
                &format!("op-online-invalid-{index}"),
                &request,
            );
            let result = store.accept_operation(&AcceptOperation {
                operation: &op,
                request: &request,
                desired_vm: Some(&desired),
                metadata: &test_metadata(),
                idempotency_scope: "online-attach-tests",
                idempotency_key: &IdempotencyKey::new(format!("online-invalid-{index}")).unwrap(),
                expected_vm_version: Some(version(1)),
            });
            expect_attach_store_code(result, code);
            let ops: i64 = store
                .conn
                .query_row("SELECT count(*) FROM operations", [], |row| row.get(0))
                .unwrap();
            assert_eq!(ops, 0, "{label}: refused accept must journal nothing");
            let current = store.get_vm(&VmId::new("vm-online").unwrap()).unwrap();
            assert_eq!(
                current.resource_version,
                version(1),
                "{label}: VM unchanged"
            );
        }
    }

    #[test]
    fn online_attach_accept_requires_running_vm_and_clean_attachment_ownership() {
        // VM state and ownership refusal cases each use a fresh store.
        type Seed = fn(&mut CoreStore);
        fn noop(_: &mut CoreStore) {}
        fn desired_stopped(store: &mut CoreStore) {
            store
                .conn
                .execute(
                    "UPDATE vms SET requested_power_state='stopped' WHERE vm_id='vm-online'",
                    [],
                )
                .unwrap();
        }
        fn observed_unknown(store: &mut CoreStore) {
            store
                .conn
                .execute(
                    "UPDATE vms SET observed_power_state='unknown' WHERE vm_id='vm-online'",
                    [],
                )
                .unwrap();
        }
        fn observed_paused(store: &mut CoreStore) {
            store
                .conn
                .execute(
                    "UPDATE vms SET observed_power_state='paused' WHERE vm_id='vm-online'",
                    [],
                )
                .unwrap();
        }
        fn missing_vm(store: &mut CoreStore) {
            store
                .conn
                .execute("DELETE FROM vms WHERE vm_id='vm-online'", [])
                .unwrap();
        }
        fn already_attached_other_vm(store: &mut CoreStore) {
            let mut other = vm("vm-other", 1);
            other.storage = vec![online_attach_attachment("vol-online", "disk-other")];
            store.create_vm(&other).unwrap();
        }
        fn same_vm_other_attachment(store: &mut CoreStore) {
            store
                .conn
                .execute(
                    "INSERT INTO attachments (attachment_id,vm_id,kind,provider_ref,requested_state,observed_state,resource_version) VALUES ('disk-existing','vm-online','storage','vol-online','attached','unknown',1)",
                    [],
                )
                .unwrap();
        }
        fn attachment_id_owned_elsewhere(store: &mut CoreStore) {
            let mut other = vm("vm-other", 1);
            other.storage = vec![online_attach_attachment("vol-other", "disk-online")];
            store.create_vm(&other).unwrap();
        }
        let cases: [(&str, Seed, &str); 7] = [
            ("desired stopped", desired_stopped, "ATTACH_VM_NOT_RUNNING"),
            (
                "observed unknown",
                observed_unknown,
                "ATTACH_VM_STATE_UNOBSERVED",
            ),
            ("observed paused", observed_paused, "ATTACH_VM_NOT_RUNNING"),
            ("missing vm", missing_vm, "ATTACH_VM_NOT_FOUND"),
            (
                "volume attached to other vm",
                already_attached_other_vm,
                "ATTACH_VOLUME_ATTACHED",
            ),
            (
                "same vm different attachment id",
                same_vm_other_attachment,
                "ATTACH_ATTACHMENT_CONFLICT",
            ),
            (
                "attachment id owned elsewhere",
                attachment_id_owned_elsewhere,
                "ATTACH_ATTACHMENT_CONFLICT",
            ),
        ];
        for (index, (label, seed, code)) in cases.into_iter().enumerate() {
            let (_directory, _path, mut store) = new_store();
            seed_online_attach_vm(&mut store);
            seed(&mut store);
            let request = online_attach_request("vm-online", "vol-online", "disk-online", true, 1);
            let mut desired = vm("vm-online", 2);
            desired.requested_power_state = RequestedPowerState::Running;
            desired.observed_power_state = ObservedPowerState::Running;
            desired.storage.clear();
            desired
                .storage
                .push(online_attach_attachment("vol-online", "disk-online"));
            let op =
                attach_accept_operation("vm-online", &format!("op-online-state-{index}"), &request);
            let result = store.accept_operation(&AcceptOperation {
                operation: &op,
                request: &request,
                desired_vm: Some(&desired),
                metadata: &test_metadata(),
                idempotency_scope: "online-attach-tests",
                idempotency_key: &IdempotencyKey::new(format!("online-state-{index}")).unwrap(),
                expected_vm_version: Some(version(1)),
            });
            expect_attach_store_code(result, code);
            let ops: i64 = store
                .conn
                .query_row("SELECT count(*) FROM operations", [], |row| row.get(0))
                .unwrap();
            assert_eq!(ops, 0, "{label}: refused accept must journal nothing");
        }
        let _ = noop;

        // Valid qualified case accepts, converges on exact replay, and keeps
        // offline absent-online byte behavior unchanged.
        let (_directory, _path, mut store) = new_store();
        seed_online_attach_vm(&mut store);
        let request = online_attach_request("vm-online", "vol-online", "disk-online", true, 1);
        let mut desired = vm("vm-online", 2);
        desired.requested_power_state = RequestedPowerState::Running;
        desired.observed_power_state = ObservedPowerState::Running;
        desired.storage.clear();
        desired
            .storage
            .push(online_attach_attachment("vol-online", "disk-online"));
        let op = attach_accept_operation("vm-online", "op-online-ok", &request);
        let key = IdempotencyKey::new("online-ok-key").unwrap();
        let accepted = store
            .accept_operation(&AcceptOperation {
                operation: &op,
                request: &request,
                desired_vm: Some(&desired),
                metadata: &test_metadata(),
                idempotency_scope: "online-attach-tests",
                idempotency_key: &key,
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        let stored = store.get_vm(&desired.id).unwrap();
        assert_eq!(stored, desired, "desired attachment reconciled");
        let replay = store
            .accept_operation(&AcceptOperation {
                operation: &op,
                request: &request,
                desired_vm: Some(&desired),
                metadata: &test_metadata(),
                idempotency_scope: "online-attach-tests",
                idempotency_key: &key,
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        let ops: i64 = store
            .conn
            .query_row("SELECT count(*) FROM operations", [], |row| row.get(0))
            .unwrap();
        assert_eq!(ops, 1, "exact online replay must not journal a second row");

        // Control-plane/read path sees desired attachment only; observed truth
        // is not fabricated by acceptance.
        let observed: String = store
            .conn
            .query_row(
                "SELECT observed_state FROM attachments WHERE attachment_id='disk-online'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(observed, "unknown");

        // Offline attach request without the additive online field still works
        // on a non-running VM and does not gain online validation.
        let (_directory, _path, mut store) = new_store();
        let offline_vm = vm("vm-offline", 1);
        store.create_vm(&offline_vm).unwrap();
        let offline = online_attach_request("vm-offline", "vol-offline", "disk-offline", false, 1);
        assert!(offline["command"].get("online").is_none());
        let mut offline_desired = vm("vm-offline", 2);
        offline_desired
            .storage
            .push(online_attach_attachment("vol-offline", "disk-offline"));
        let offline_op = attach_accept_operation("vm-offline", "op-offline-ok", &offline);
        let accepted = store
            .accept_operation(&AcceptOperation {
                operation: &offline_op,
                request: &offline,
                desired_vm: Some(&offline_desired),
                metadata: &test_metadata(),
                idempotency_scope: "offline-attach-tests",
                idempotency_key: &IdempotencyKey::new("offline-ok-key").unwrap(),
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(store.get_vm(&offline_desired.id).unwrap(), offline_desired);
    }

    // ---- ADR-053 O2c online NIC attach acceptance contracts ----

    fn online_network_attachment(network_ref: &str, attachment_id: &str) -> NetworkAttachmentRef {
        NetworkAttachmentRef {
            attachment_id: attachment_id.to_owned(),
            network_ref: network_ref.to_owned(),
            mac_address: Some("02:00:00:00:00:51".to_owned()),
            addressing: Some(cellhv_core_types::NicAddressing {
                ip_address: "10.61.0.11".to_owned(),
                cidr: "10.61.0.0/24".to_owned(),
                gateway: "10.61.0.1".to_owned(),
            }),
            firewall_policy_json: None,
            l2: Some(cellhv_core_types::NetworkAttachmentL2 {
                vlan_id: Some(200),
                uplink_iface: Some("eth0".to_owned()),
                l2_segment_id: None,
                mtu: None,
                dhcp_mode: Some("external".to_owned()),
                migratable: false,
                role: None,
            }),
        }
    }

    fn online_attach_network_request(
        vm_id: &str,
        network_ref: &str,
        attachment_id: &str,
        online: bool,
        expected_vm_version: u64,
    ) -> serde_json::Value {
        let mut command = serde_json::json!({
            "command": "attach_network",
            "vm_id": vm_id,
            "attachment": {
                "attachment_id": attachment_id,
                "network_ref": network_ref,
                "mac_address": "02:00:00:00:00:51",
                "addressing": {
                    "ip_address": "10.61.0.11",
                    "cidr": "10.61.0.0/24",
                    "gateway": "10.61.0.1"
                },
                "l2": {
                    "vlan_id": 200,
                    "uplink_iface": "eth0",
                    "dhcp_mode": "external"
                }
            }
        });
        if online {
            command["online"] = serde_json::json!(true);
        }
        serde_json::json!({
            "command": command,
            "expected_vm_version": expected_vm_version
        })
    }

    fn seed_online_network_vm(store: &mut CoreStore) {
        let mut definition = vm("vm-online-net", 1);
        definition.requested_power_state = RequestedPowerState::Running;
        definition.observed_power_state = ObservedPowerState::Running;
        definition.networks.clear();
        store.create_vm(&definition).unwrap();
    }

    fn attach_network_accept_operation(
        vm_id: &str,
        operation_id: &str,
        request: &serde_json::Value,
    ) -> Operation {
        let mut op = operation(
            operation_id,
            &canonical_request_fingerprint(request).unwrap(),
        );
        op.kind = OperationKind::AttachNetwork;
        op.subject = OperationSubject::Vm(VmId::new(vm_id).unwrap());
        op
    }

    #[test]
    fn online_network_attach_accept_refuses_malformed_partial_and_unqualified_atomically() {
        let (_directory, _path, mut store) = new_store();
        seed_online_network_vm(&mut store);
        let base =
            online_attach_network_request("vm-online-net", "net-online", "nic-online", true, 1);
        let legacy_id = online_attach_network_request(
            "vm-online-net",
            "net-online",
            "vm-online-net-net-online",
            true,
            1,
        );
        let same_id =
            online_attach_network_request("vm-online-net", "net-online", "net-online", true, 1);
        let mut cases: Vec<(String, serde_json::Value, &str)> = vec![
            (
                "online string".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["online"] = serde_json::json!("true");
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "unknown command field".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["extra"] = serde_json::json!(true);
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "missing attachment_id".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]
                        .as_object_mut()
                        .unwrap()
                        .remove("attachment_id");
                    r
                },
                "attachment_id",
            ),
            (
                "missing network_ref".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]
                        .as_object_mut()
                        .unwrap()
                        .remove("network_ref");
                    r
                },
                "network_ref",
            ),
            (
                "legacy derived id".to_owned(),
                legacy_id,
                "ATTACH_LEGACY_ID_FORBIDDEN",
            ),
            (
                "attachment equals network".to_owned(),
                same_id,
                "ATTACH_LEGACY_ID_FORBIDDEN",
            ),
            (
                "unknown attachment field".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]["extra"] = serde_json::json!(1);
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "unknown l2 field".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]["l2"]["extra"] = serde_json::json!(1);
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "missing MAC".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]
                        .as_object_mut()
                        .unwrap()
                        .remove("mac_address");
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "malformed MAC".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]["mac_address"] =
                        serde_json::json!("02:00:00:00:00:5a:ff");
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "missing addressing".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]
                        .as_object_mut()
                        .unwrap()
                        .remove("addressing");
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "malformed addressing".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]["addressing"]["ip_address"] =
                        serde_json::json!("not-an-ip");
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "missing access mode L2".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]
                        .as_object_mut()
                        .unwrap()
                        .remove("l2");
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "mtu-only non-access L2".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]["l2"] = serde_json::json!({"mtu": 1400});
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "tenant-only L2".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]["l2"] = serde_json::json!({"role": "tenant"});
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "partial access L2 without uplink".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]["l2"] = serde_json::json!({"vlan_id": 200});
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
            (
                "invalid vlan".to_owned(),
                {
                    let mut r = base.clone();
                    r["command"]["attachment"]["l2"]["vlan_id"] = serde_json::json!(5000);
                    r
                },
                "ATTACH_ONLINE_FIELDS_INVALID",
            ),
        ];
        let attachment = online_network_attachment("net-online", "nic-online");
        for (index, (label, request, code)) in cases.drain(..).enumerate() {
            let mut desired = vm("vm-online-net", 2);
            desired.requested_power_state = RequestedPowerState::Running;
            desired.observed_power_state = ObservedPowerState::Running;
            desired.networks = vec![attachment.clone()];
            let op = attach_network_accept_operation(
                "vm-online-net",
                &format!("op-online-net-invalid-{index}"),
                &request,
            );
            let result = store.accept_operation(&AcceptOperation {
                operation: &op,
                request: &request,
                desired_vm: Some(&desired),
                metadata: &test_metadata(),
                idempotency_scope: "online-net-attach-tests",
                idempotency_key: &IdempotencyKey::new(format!("online-net-invalid-{index}"))
                    .unwrap(),
                expected_vm_version: Some(version(1)),
            });
            expect_attach_store_code(result, code);
            let ops: i64 = store
                .conn
                .query_row("SELECT count(*) FROM operations", [], |row| row.get(0))
                .unwrap();
            assert_eq!(ops, 0, "{label}: refused accept must journal nothing");
            let current = store.get_vm(&VmId::new("vm-online-net").unwrap()).unwrap();
            assert_eq!(
                current.resource_version,
                version(1),
                "{label}: VM unchanged"
            );
        }
    }

    #[test]
    fn online_network_attach_accept_requires_running_vm_and_unique_attachment_ownership() {
        type Seed = fn(&mut CoreStore);
        fn desired_stopped(store: &mut CoreStore) {
            store
                .conn
                .execute(
                    "UPDATE vms SET requested_power_state='stopped' WHERE vm_id='vm-online-net'",
                    [],
                )
                .unwrap();
        }
        fn observed_unknown(store: &mut CoreStore) {
            store
                .conn
                .execute(
                    "UPDATE vms SET observed_power_state='unknown' WHERE vm_id='vm-online-net'",
                    [],
                )
                .unwrap();
        }
        fn observed_paused(store: &mut CoreStore) {
            store
                .conn
                .execute(
                    "UPDATE vms SET observed_power_state='paused' WHERE vm_id='vm-online-net'",
                    [],
                )
                .unwrap();
        }
        fn missing_vm(store: &mut CoreStore) {
            store
                .conn
                .execute("DELETE FROM vms WHERE vm_id='vm-online-net'", [])
                .unwrap();
        }
        fn deleted_vm(store: &mut CoreStore) {
            store
                .conn
                .execute(
                    "UPDATE vms SET deleted_at='2026-01-01T00:00:00.000Z' WHERE vm_id='vm-online-net'",
                    [],
                )
                .unwrap();
        }
        fn same_vm_other_network(store: &mut CoreStore) {
            store
                .conn
                .execute(
                    "INSERT INTO attachments (attachment_id,vm_id,kind,provider_ref,requested_state,observed_state,resource_version) VALUES ('nic-online','vm-online-net','network','net-other','attached','unknown',1)",
                    [],
                )
                .unwrap();
        }
        fn attachment_id_owned_elsewhere(store: &mut CoreStore) {
            let mut other = vm("vm-other", 1);
            other.networks = vec![online_network_attachment("net-other", "nic-online")];
            store.create_vm(&other).unwrap();
        }
        let cases: [(&str, Seed, &str); 7] = [
            ("desired stopped", desired_stopped, "ATTACH_VM_NOT_RUNNING"),
            (
                "observed unknown",
                observed_unknown,
                "ATTACH_VM_STATE_UNOBSERVED",
            ),
            ("observed paused", observed_paused, "ATTACH_VM_NOT_RUNNING"),
            ("missing vm", missing_vm, "ATTACH_VM_NOT_FOUND"),
            ("deleted vm", deleted_vm, "ATTACH_VM_NOT_FOUND"),
            (
                "same vm attachment different network",
                same_vm_other_network,
                "ATTACH_ATTACHMENT_CONFLICT",
            ),
            (
                "attachment id owned elsewhere",
                attachment_id_owned_elsewhere,
                "ATTACH_ATTACHMENT_CONFLICT",
            ),
        ];
        for (index, (label, seed, code)) in cases.into_iter().enumerate() {
            let (_directory, _path, mut store) = new_store();
            seed_online_network_vm(&mut store);
            seed(&mut store);
            let request =
                online_attach_network_request("vm-online-net", "net-online", "nic-online", true, 1);
            let mut desired = vm("vm-online-net", 2);
            desired.requested_power_state = RequestedPowerState::Running;
            desired.observed_power_state = ObservedPowerState::Running;
            desired.networks = vec![online_network_attachment("net-online", "nic-online")];
            let op = attach_network_accept_operation(
                "vm-online-net",
                &format!("op-online-net-state-{index}"),
                &request,
            );
            let result = store.accept_operation(&AcceptOperation {
                operation: &op,
                request: &request,
                desired_vm: Some(&desired),
                metadata: &test_metadata(),
                idempotency_scope: "online-net-attach-tests",
                idempotency_key: &IdempotencyKey::new(format!("online-net-state-{index}")).unwrap(),
                expected_vm_version: Some(version(1)),
            });
            expect_attach_store_code(result, code);
            let ops: i64 = store
                .conn
                .query_row("SELECT count(*) FROM operations", [], |row| row.get(0))
                .unwrap();
            assert_eq!(ops, 0, "{label}: refused accept must journal nothing");
        }

        // Valid qualified case accepts, converges on exact replay, and keeps
        // offline absent-online byte behavior unchanged.
        let (_directory, _path, mut store) = new_store();
        seed_online_network_vm(&mut store);
        let request =
            online_attach_network_request("vm-online-net", "net-online", "nic-online", true, 1);
        let mut desired = vm("vm-online-net", 2);
        desired.requested_power_state = RequestedPowerState::Running;
        desired.observed_power_state = ObservedPowerState::Running;
        desired.networks = vec![online_network_attachment("net-online", "nic-online")];
        let op = attach_network_accept_operation("vm-online-net", "op-online-net-ok", &request);
        let key = IdempotencyKey::new("online-net-ok-key").unwrap();
        let accepted = store
            .accept_operation(&AcceptOperation {
                operation: &op,
                request: &request,
                desired_vm: Some(&desired),
                metadata: &test_metadata(),
                idempotency_scope: "online-net-attach-tests",
                idempotency_key: &key,
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        let stored = store.get_vm(&desired.id).unwrap();
        assert_eq!(stored, desired, "desired network attachment reconciled");
        let replay = store
            .accept_operation(&AcceptOperation {
                operation: &op,
                request: &request,
                desired_vm: Some(&desired),
                metadata: &test_metadata(),
                idempotency_scope: "online-net-attach-tests",
                idempotency_key: &key,
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        let ops: i64 = store
            .conn
            .query_row("SELECT count(*) FROM operations", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            ops, 1,
            "exact online network replay must not journal a second row"
        );
        let observed: String = store
            .conn
            .query_row(
                "SELECT observed_state FROM attachments WHERE kind='network' AND attachment_id='nic-online'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(observed, "unknown");

        // Offline attach request without the additive online field still works
        // on a non-running VM and does not gain online validation.
        let (_directory, _path, mut store) = new_store();
        let offline_vm = vm("vm-offline-net", 1);
        store.create_vm(&offline_vm).unwrap();
        let offline =
            online_attach_network_request("vm-offline-net", "net-offline", "nic-offline", false, 1);
        assert!(offline["command"].get("online").is_none());
        let mut offline_desired = vm("vm-offline-net", 2);
        offline_desired
            .networks
            .push(online_network_attachment("net-offline", "nic-offline"));
        let offline_op =
            attach_network_accept_operation("vm-offline-net", "op-offline-net-ok", &offline);
        let accepted = store
            .accept_operation(&AcceptOperation {
                operation: &offline_op,
                request: &offline,
                desired_vm: Some(&offline_desired),
                metadata: &test_metadata(),
                idempotency_scope: "offline-net-attach-tests",
                idempotency_key: &IdempotencyKey::new("offline-net-ok-key").unwrap(),
                expected_vm_version: Some(version(1)),
            })
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(store.get_vm(&offline_desired.id).unwrap(), offline_desired);
    }
    fn migration_vm(id: &str) -> VmDefinition {
        use cellhv_core_types::{HypervisorTuning, ObservedPowerState, RequestedPowerState};
        VmDefinition {
            id: VmId::new(id).unwrap(),
            display_name: None,
            description: None,
            labels: std::collections::BTreeMap::new(),
            name: format!("{id}-guest"),
            boot: BootSpec::new("/kernel").unwrap(),
            compute: ComputeSpec::new(2, 1024).unwrap(),
            storage: vec![StorageAttachmentRef {
                attachment_id: "vol-0".to_owned(),
                storage_ref: "vol-0".to_owned(),
                read_only: false,
                size_bytes: None,
                seed_from: None,
                backend_class: Some("nfs".to_owned()),
                nfs_mount_path: Some("/mnt/chv-shared".to_owned()),
                nfs_fsid: Some("0x5f3a1c2b0000000a".to_owned()),
                image_type: Some("raw".to_owned()),
                migratable: Some(true),
                direct: Some(true),
                locator: None,
            }],
            networks: vec![],
            requested_power_state: RequestedPowerState::Stopped,
            observed_power_state: ObservedPowerState::Unknown,
            resource_version: ResourceVersion::ONE,
            cloud_init_userdata: None,
            hypervisor_tuning: Some(HypervisorTuning {
                memory_shared: Some(true),
                ..HypervisorTuning::default()
            }),
            vsock: None,
            platform: None,
        }
    }

    fn staged_destination_request(
        migration_id: &str,
        vm_id: &str,
        definition: &VmDefinition,
        expected_vm_version: u64,
    ) -> serde_json::Value {
        serde_json::json!({
            "command": {
                "command": "migrate_vm",
                "migration_id": migration_id,
                "vm_id": vm_id,
                "role": "destination",
                "peer_node_id": "peer-node-1",
                "mode": "shared_storage_memory",
                "expected_placement_generation": 3,
                "handoff_epoch": 4,
                "receiver_url": "tcp://10.0.0.1:49200",
                "destination_vm_definition": serde_json::to_value(definition).unwrap(),
            },
            "expected_vm_version": expected_vm_version,
        })
    }

    fn accept_staged_destination_migration(
        store: &mut CoreStore,
        migration_id: &str,
        vm_id: &str,
        definition: &VmDefinition,
        expected_vm_version: u64,
        metadata: &OperationRequestMetadata,
    ) -> Result<AcceptedOperation> {
        let operation_id = format!("migration:{migration_id}:destination");
        let request =
            staged_destination_request(migration_id, vm_id, definition, expected_vm_version);
        let operation =
            migration_operation(&operation_id, OperationKind::MigrateVm, vm_id, &request);
        let migration_id_typed = MigrationId::new(migration_id).unwrap();
        let vm_id_typed = VmId::new(vm_id).unwrap();
        let peer = HostId::new("peer-node-1").unwrap();
        let key = IdempotencyKey::new(format!("key-{migration_id}")).unwrap();
        store.accept_migration_operation(&AcceptMigration {
            operation: &operation,
            request: &request,
            metadata,
            idempotency_scope: "migration-tests",
            idempotency_key: &key,
            expected_vm_version: Some(version(expected_vm_version)),
            migration: MigrationAccept::Migrate {
                migration_id: &migration_id_typed,
                vm_id: &vm_id_typed,
                role: MigrationRole::Destination,
                peer_node_id: &peer,
                mode: MigrationMode::SharedStorageMemory,
                placement_generation: version(3),
                handoff_epoch: version(4),
                receiver_url: "tcp://10.0.0.1:49200",
                destination_definition: Some(definition),
            },
        })
    }

    #[test]
    fn migration_destination_staging_acceptance_obs_and_canonicalization() {
        let (_directory, _path, mut store) = new_store();
        let metadata = migration_metadata(None);
        let vm_id = VmId::new("vm-staged-observe").unwrap();
        let absent = store.observe_vm_core_state(&vm_id).unwrap();
        assert_eq!(absent.status, VmCoreStateStatus::Absent);
        assert_eq!(absent.resource_version, None);
        assert_eq!(absent.requested_power_state, None);
        assert_eq!(absent.observed_power_state, None);

        let mut definition = migration_vm("vm-staged-observe");
        definition.cloud_init_userdata = Some("TOP-SECRET-CLOUD-INIT".to_owned());
        let accepted = accept_staged_destination_migration(
            &mut store,
            "m-staged-observe",
            "vm-staged-observe",
            &definition,
            1,
            &metadata,
        )
        .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.accepted_resource_version, version(1));

        let migration_id = MigrationId::new("m-staged-observe").unwrap();
        let staging = store
            .migration_destination_staging(&migration_id, &vm_id)
            .unwrap()
            .expect("durable staging provenance");
        assert_eq!(staging.migration_id, migration_id);
        assert_eq!(staging.vm_id, vm_id);
        assert_eq!(
            staging.operation_id,
            OperationId::new("migration:m-staged-observe:destination").unwrap()
        );
        assert_eq!(staging.state, "staged");
        assert_eq!(staging.staged_vm_version, version(1));
        assert!(staging.cleaned_vm_version.is_none());
        assert!(staging.activated_vm_version.is_none());
        assert!(staging.cleaned_at.is_none());
        assert!(staging.activated_at.is_none());
        let mut canonical = definition.clone();
        canonical.resource_version = version(1);
        canonical.requested_power_state = cellhv_core_types::RequestedPowerState::Stopped;
        canonical.observed_power_state = cellhv_core_types::ObservedPowerState::Unknown;
        assert_eq!(
            staging.definition_fingerprint,
            canonical_request_fingerprint(&serde_json::to_value(&canonical).unwrap()).unwrap()
        );
        let stored_definition: VmDefinition =
            serde_json::from_str(&staging.definition_json).unwrap();
        assert_eq!(stored_definition, canonical);
        assert_eq!(store.get_vm(&vm_id).unwrap(), canonical);

        let attachment_count: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM attachments WHERE vm_id=?1 AND kind='storage' AND attachment_id='vol-0' AND provider_ref='vol-0'",
                [vm_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(attachment_count, 1);

        let observed = store.observe_vm_core_state(&vm_id).unwrap();
        assert_eq!(observed.status, VmCoreStateStatus::Found);
        assert_eq!(observed.resource_version, Some(version(1)));
        assert_eq!(
            observed.requested_power_state,
            Some(cellhv_core_types::RequestedPowerState::Stopped)
        );
        assert_eq!(
            observed.observed_power_state,
            Some(cellhv_core_types::ObservedPowerState::Unknown)
        );
        // Observation carries no definition payload or secrets.
        let debug = format!("{observed:?}");
        assert!(!debug.contains("TOP-SECRET"));
        assert!(!debug.contains("definition_json"));
        assert!(!debug.contains("vm-staged-observe-guest"));

        // Observation is strictly read-only: repeated reads do not bump the
        // version, create rows, or touch attachments.
        let observed_again = store.observe_vm_core_state(&vm_id).unwrap();
        assert_eq!(observed_again, observed);
        let version_now: i64 = store
            .conn
            .query_row(
                "SELECT resource_version FROM vms WHERE vm_id=?1",
                [vm_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(version_now, 1);

        // A live destination row is never overwritten by staging acceptance.
        let conflict = accept_staged_destination_migration(
            &mut store,
            "m-staged-live-conflict",
            "vm-staged-observe",
            &definition,
            1,
            &metadata,
        )
        .unwrap_err();
        assert!(
            matches!(conflict, StoreError::InvalidDomain(ref message) if message.contains("MIGRATION_DEST_CONFLICT")),
            "{conflict:?}"
        );
        assert_eq!(store.get_vm(&vm_id).unwrap(), canonical);
        assert!(store
            .migration_record(
                &MigrationId::new("m-staged-live-conflict").unwrap(),
                MigrationRole::Destination
            )
            .unwrap()
            .is_none());
    }

    #[test]
    fn migration_destination_staging_cleanup_tombstone_and_exact_revival() {
        let (_directory, _path, mut store) = new_store();
        let metadata = migration_metadata(None);
        let vm_id = VmId::new("vm-staged-cleanup").unwrap();
        let definition = migration_vm("vm-staged-cleanup");
        accept_staged_destination_migration(
            &mut store,
            "m-staged-cleanup",
            "vm-staged-cleanup",
            &definition,
            1,
            &metadata,
        )
        .unwrap();
        let migration_id = MigrationId::new("m-staged-cleanup").unwrap();
        let op_id = OperationId::new("migration:m-staged-cleanup:destination").unwrap();

        // Cleanup requires a running bound operation.
        let unclaimed = store
            .cleanup_migration_destination_staging(&migration_id, &op_id)
            .unwrap_err();
        assert!(matches!(unclaimed, StoreError::Conflict { .. }));
        store.claim_operation(&op_id, "attempt-cleanup").unwrap();

        // Legitimate observed power updates do not advance the version and do
        // not break exact staged ownership verification.
        store
            .persist_observed_vm_state(&vm_id, cellhv_core_types::ObservedPowerState::Running)
            .unwrap();
        assert_eq!(
            store
                .observe_vm_core_state(&vm_id)
                .unwrap()
                .resource_version,
            Some(version(1))
        );

        let record = store
            .cleanup_migration_destination_staging(&migration_id, &op_id)
            .unwrap();
        assert_eq!(record.local_phase, MigrationPhase::Accepted);
        assert!(record.active);
        assert!(record.receiver_ready_at.is_none());

        let staging = store
            .migration_destination_staging(&migration_id, &vm_id)
            .unwrap()
            .expect("cleaned staging provenance");
        assert_eq!(staging.state, "cleaned");
        assert_eq!(staging.cleaned_vm_version, Some(version(2)));
        assert!(staging.cleaned_at.is_some());
        assert!(staging.activated_vm_version.is_none());
        assert!(staging.activated_at.is_none());
        let cleaned_at = staging.cleaned_at.clone();

        let (tombstone_version, tombstone_json): (i64, String) = store
            .conn
            .query_row(
                "SELECT resource_version,definition_json FROM vms WHERE vm_id=?1 AND deleted_at IS NOT NULL",
                [vm_id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(tombstone_version, 2);
        let tombstone: VmDefinition = serde_json::from_str(&tombstone_json).unwrap();
        assert_eq!(tombstone.resource_version, version(2));
        assert_eq!(tombstone.id, vm_id);
        let attachments: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM attachments WHERE vm_id=?1",
                [vm_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(attachments, 0);
        assert!(matches!(
            store.get_vm(&vm_id),
            Err(StoreError::NotFound { kind: "vm", .. })
        ));

        let observed = store.observe_vm_core_state(&vm_id).unwrap();
        assert_eq!(observed.status, VmCoreStateStatus::CleanStagingTombstone);
        assert_eq!(observed.resource_version, Some(version(2)));
        assert_eq!(
            observed.requested_power_state,
            Some(cellhv_core_types::RequestedPowerState::Stopped)
        );
        assert_eq!(
            observed.observed_power_state,
            Some(cellhv_core_types::ObservedPowerState::Running)
        );

        // Cleanup is idempotent and never creates a second version bump.
        let again = store
            .cleanup_migration_destination_staging(&migration_id, &op_id)
            .unwrap();
        assert_eq!(again.local_phase, MigrationPhase::Accepted);
        let staging_again = store
            .migration_destination_staging(&migration_id, &vm_id)
            .unwrap()
            .unwrap();
        assert_eq!(staging_again.cleaned_vm_version, Some(version(2)));
        assert_eq!(staging_again.cleaned_at, cleaned_at);
        assert_eq!(
            store
                .observe_vm_core_state(&vm_id)
                .unwrap()
                .resource_version,
            Some(version(2))
        );

        // While the old record is active, a new destination acceptance for the
        // same tombstoned VM is fenced by the active migration.
        let active_conflict = accept_staged_destination_migration(
            &mut store,
            "m-staged-revival-blocked",
            "vm-staged-cleanup",
            &definition,
            2,
            &metadata,
        )
        .unwrap_err();
        assert!(matches!(
            active_conflict,
            StoreError::Conflict {
                kind: "migration",
                ..
            }
        ));
        assert_eq!(
            store.observe_vm_core_state(&vm_id).unwrap().status,
            VmCoreStateStatus::CleanStagingTombstone
        );

        let refused = store
            .record_migration_refused(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                "MIGRATION_DEST_CONFLICT",
                "pre-send cleanup completed",
            )
            .unwrap();
        assert_eq!(refused.local_phase, MigrationPhase::Refused);
        assert!(!refused.active);
        assert!(refused.terminal_at.is_some());

        // Exact staging-owned revival advances the tombstoned version.
        accept_staged_destination_migration(
            &mut store,
            "m-staged-revival",
            "vm-staged-cleanup",
            &definition,
            2,
            &metadata,
        )
        .unwrap();
        let revived_id = MigrationId::new("m-staged-revival").unwrap();
        let revived_staging = store
            .migration_destination_staging(&revived_id, &vm_id)
            .unwrap()
            .expect("revived staging provenance");
        assert_eq!(revived_staging.state, "staged");
        assert_eq!(revived_staging.staged_vm_version, version(3));
        let revived = store.get_vm(&vm_id).unwrap();
        assert_eq!(revived.resource_version, version(3));
        assert_eq!(
            store.observe_vm_core_state(&vm_id).unwrap().status,
            VmCoreStateStatus::Found
        );
        assert_eq!(
            store
                .observe_vm_core_state(&vm_id)
                .unwrap()
                .resource_version,
            Some(version(3))
        );
        let attachments: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM attachments WHERE vm_id=?1",
                [vm_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(attachments, 1);
        // The historical cleaned provenance remains unchanged.
        let old_staging = store
            .migration_destination_staging(&migration_id, &vm_id)
            .unwrap()
            .unwrap();
        assert_eq!(old_staging.state, "cleaned");
        assert_eq!(old_staging.cleaned_vm_version, Some(version(2)));
    }

    #[test]
    fn migration_destination_staging_refuses_unrelated_or_corrupt_tombstones() {
        let (_directory, _path, mut store) = new_store();
        let metadata = migration_metadata(None);

        // A normal non-staging delete tombstone is never observed as clean and
        // is never revived as a staged destination.
        let unrelated_id = VmId::new("vm-unrelated-tombstone").unwrap();
        store.create_vm(&vm("vm-unrelated-tombstone", 1)).unwrap();
        store.delete_vm(&unrelated_id, version(1)).unwrap();
        let unrelated = store.observe_vm_core_state(&unrelated_id).unwrap();
        assert_eq!(unrelated.status, VmCoreStateStatus::Found);
        assert_eq!(unrelated.resource_version, Some(version(2)));
        let error = accept_staged_destination_migration(
            &mut store,
            "m-unrelated-tombstone",
            "vm-unrelated-tombstone",
            &migration_vm("vm-unrelated-tombstone"),
            2,
            &metadata,
        )
        .unwrap_err();
        assert!(
            matches!(error, StoreError::InvalidDomain(ref message) if message.contains("MIGRATION_DEST_CONFLICT")),
            "{error:?}"
        );
        assert!(store
            .migration_record(
                &MigrationId::new("m-unrelated-tombstone").unwrap(),
                MigrationRole::Destination
            )
            .unwrap()
            .is_none());

        // A corrupted staging tombstone fails closed to FOUND and is neither
        // revived nor accepted as a clean staging tombstone.
        let corrupt_vm = "vm-corrupt-tombstone";
        let corrupt_id = VmId::new(corrupt_vm).unwrap();
        accept_staged_destination_migration(
            &mut store,
            "m-corrupt-tombstone",
            corrupt_vm,
            &migration_vm(corrupt_vm),
            1,
            &metadata,
        )
        .unwrap();
        let migration_id = MigrationId::new("m-corrupt-tombstone").unwrap();
        let op_id = OperationId::new("migration:m-corrupt-tombstone:destination").unwrap();
        store.claim_operation(&op_id, "attempt-corrupt").unwrap();
        store
            .cleanup_migration_destination_staging(&migration_id, &op_id)
            .unwrap();
        assert_eq!(
            store.observe_vm_core_state(&corrupt_id).unwrap().status,
            VmCoreStateStatus::CleanStagingTombstone
        );
        store
            .conn
            .execute(
                "UPDATE vms SET definition_json=json_set(definition_json,'$.name','tampered') WHERE vm_id=?1",
                [corrupt_vm],
            )
            .unwrap();
        let observed = store.observe_vm_core_state(&corrupt_id).unwrap();
        assert_eq!(observed.status, VmCoreStateStatus::Found);
        assert_eq!(observed.resource_version, Some(version(2)));
        let refused_cleanup = store
            .cleanup_migration_destination_staging(&migration_id, &op_id)
            .unwrap_err();
        assert!(matches!(refused_cleanup, StoreError::Conflict { .. }));

        store
            .record_migration_refused(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                "MIGRATION_DEST_CONFLICT",
                "corrupt staging tombstone",
            )
            .unwrap();
        let revival = accept_staged_destination_migration(
            &mut store,
            "m-corrupt-revival",
            corrupt_vm,
            &migration_vm(corrupt_vm),
            2,
            &metadata,
        )
        .unwrap_err();
        assert!(
            matches!(revival, StoreError::InvalidDomain(ref message) if message.contains("MIGRATION_DEST_CONFLICT")),
            "{revival:?}"
        );
    }

    #[test]
    fn migration_destination_staging_refuses_cleanup_after_receiver_ready_and_activation() {
        let (_directory, _path, mut store) = new_store();
        let metadata = migration_metadata(None);
        let vm_id = VmId::new("vm-staged-post-boundary").unwrap();
        accept_staged_destination_migration(
            &mut store,
            "m-staged-post-boundary",
            "vm-staged-post-boundary",
            &migration_vm("vm-staged-post-boundary"),
            1,
            &metadata,
        )
        .unwrap();
        let migration_id = MigrationId::new("m-staged-post-boundary").unwrap();
        let op_id = OperationId::new("migration:m-staged-post-boundary:destination").unwrap();
        store
            .claim_operation(&op_id, "attempt-post-boundary")
            .unwrap();
        store
            .record_migration_standby_preparing(&migration_id, &op_id, None)
            .unwrap();
        store
            .record_migration_receiver_ready(&migration_id, &op_id, None)
            .unwrap();

        assert!(matches!(
            store.cleanup_migration_destination_staging(&migration_id, &op_id),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.record_migration_cleanup_pending(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                "MIGRATION_PRECONDITION_FAILED",
                "cleanup after receiver ready must be refused",
            ),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            store.record_migration_refused(
                &migration_id,
                MigrationRole::Destination,
                &op_id,
                "MIGRATION_PRECONDITION_FAILED",
                "post-receiver-ready refusal must be refused",
            ),
            Err(StoreError::Conflict { .. })
        ));
        let staging = store
            .migration_destination_staging(&migration_id, &vm_id)
            .unwrap()
            .unwrap();
        assert_eq!(staging.state, "staged");
        let observed = store.observe_vm_core_state(&vm_id).unwrap();
        assert_eq!(observed.status, VmCoreStateStatus::Found);
        assert_eq!(observed.resource_version, Some(version(1)));

        store
            .record_migration_receive_started(&migration_id, &op_id, None)
            .unwrap();
        store
            .record_migration_receive_completed(&migration_id, &op_id, None)
            .unwrap();
        let record = store
            .record_migration_activation_observed(&migration_id, &op_id, None)
            .unwrap();
        assert_eq!(record.local_phase, MigrationPhase::Activated);
        assert!(matches!(
            store.cleanup_migration_destination_staging(&migration_id, &op_id),
            Err(StoreError::Conflict { .. })
        ));
    }

    #[test]
    fn migration_destination_staging_activation_promotes_only_exact_staged_row() {
        let (_directory, _path, mut store) = new_store();
        let metadata = migration_metadata(None);

        let vm_id = VmId::new("vm-staged-activated").unwrap();
        accept_staged_destination_migration(
            &mut store,
            "m-staged-activated",
            "vm-staged-activated",
            &migration_vm("vm-staged-activated"),
            1,
            &metadata,
        )
        .unwrap();
        let migration_id = MigrationId::new("m-staged-activated").unwrap();
        let op_id = OperationId::new("migration:m-staged-activated:destination").unwrap();
        store.claim_operation(&op_id, "attempt-activated").unwrap();
        store
            .record_migration_standby_preparing(&migration_id, &op_id, None)
            .unwrap();
        store
            .record_migration_receiver_ready(&migration_id, &op_id, None)
            .unwrap();
        store
            .record_migration_receive_started(&migration_id, &op_id, None)
            .unwrap();
        store
            .record_migration_receive_completed(&migration_id, &op_id, None)
            .unwrap();
        store
            .record_migration_activation_observed(&migration_id, &op_id, None)
            .unwrap();
        let completed = store
            .record_migration_activated(&migration_id, &op_id, None)
            .unwrap();
        assert_eq!(completed.local_phase, MigrationPhase::Completed);
        assert!(!completed.active);
        assert!(completed.terminal_at.is_some());
        assert!(completed.activated_at.is_some());
        let staging = store
            .migration_destination_staging(&migration_id, &vm_id)
            .unwrap()
            .unwrap();
        assert_eq!(staging.state, "activated");
        assert_eq!(staging.activated_vm_version, Some(version(1)));
        assert!(staging.activated_at.is_some());
        assert!(staging.cleaned_vm_version.is_none());
        assert!(staging.cleaned_at.is_none());
        let observed = store.observe_vm_core_state(&vm_id).unwrap();
        assert_eq!(observed.status, VmCoreStateStatus::Found);
        assert_eq!(observed.resource_version, Some(version(1)));
        // Replay of activation on the terminal record is refused.
        assert!(matches!(
            store.record_migration_activated(&migration_id, &op_id, None),
            Err(StoreError::Conflict { .. })
        ));

        // Forward completion from durable NeedsAttention also promotes only the
        // exact staged row.
        let fwd_vm = VmId::new("vm-staged-forward").unwrap();
        accept_staged_destination_migration(
            &mut store,
            "m-staged-forward",
            "vm-staged-forward",
            &migration_vm("vm-staged-forward"),
            1,
            &metadata,
        )
        .unwrap();
        let fwd_migration = MigrationId::new("m-staged-forward").unwrap();
        let fwd_op = OperationId::new("migration:m-staged-forward:destination").unwrap();
        store.claim_operation(&fwd_op, "attempt-forward").unwrap();
        store
            .record_migration_standby_preparing(&fwd_migration, &fwd_op, None)
            .unwrap();
        store
            .record_migration_receiver_ready(&fwd_migration, &fwd_op, None)
            .unwrap();
        store
            .record_migration_receive_started(&fwd_migration, &fwd_op, None)
            .unwrap();
        store
            .record_migration_receive_completed(&fwd_migration, &fwd_op, None)
            .unwrap();
        store
            .record_migration_activation_observed(&fwd_migration, &fwd_op, None)
            .unwrap();
        store
            .record_migration_needs_attention(
                &fwd_migration,
                MigrationRole::Destination,
                &fwd_op,
                Some("MIGRATION_ACTIVATION_FAILED"),
                "needs operator forward completion",
            )
            .unwrap();
        let resolved = store
            .resolve_migration_needs_attention_forward_complete(
                &fwd_migration,
                MigrationRole::Destination,
                &fwd_op,
                "runtime re-verified staged activation",
            )
            .unwrap();
        assert_eq!(resolved.local_phase, MigrationPhase::Completed);
        assert!(!resolved.active);
        assert!(resolved.terminal_at.is_some());
        assert!(resolved.activated_at.is_some());
        assert_eq!(
            resolved.resolution_note.as_deref(),
            Some("runtime re-verified staged activation")
        );
        let fwd_staging = store
            .migration_destination_staging(&fwd_migration, &fwd_vm)
            .unwrap()
            .unwrap();
        assert_eq!(fwd_staging.state, "activated");
        assert_eq!(fwd_staging.activated_vm_version, Some(version(1)));

        // A tampered live definition blocks activation promotion atomically.
        let tamper_vm = VmId::new("vm-staged-tampered-activation").unwrap();
        accept_staged_destination_migration(
            &mut store,
            "m-staged-tampered-activation",
            "vm-staged-tampered-activation",
            &migration_vm("vm-staged-tampered-activation"),
            1,
            &metadata,
        )
        .unwrap();
        let tamper_migration = MigrationId::new("m-staged-tampered-activation").unwrap();
        let tamper_op =
            OperationId::new("migration:m-staged-tampered-activation:destination").unwrap();
        store
            .claim_operation(&tamper_op, "attempt-tampered-activation")
            .unwrap();
        store
            .record_migration_standby_preparing(&tamper_migration, &tamper_op, None)
            .unwrap();
        store
            .record_migration_receiver_ready(&tamper_migration, &tamper_op, None)
            .unwrap();
        store
            .record_migration_receive_started(&tamper_migration, &tamper_op, None)
            .unwrap();
        store
            .record_migration_receive_completed(&tamper_migration, &tamper_op, None)
            .unwrap();
        store
            .record_migration_activation_observed(&tamper_migration, &tamper_op, None)
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE vms SET definition_json=json_set(definition_json,'$.name','tampered') WHERE vm_id=?1",
                [tamper_vm.as_str()],
            )
            .unwrap();
        let error = store
            .record_migration_activated(&tamper_migration, &tamper_op, None)
            .unwrap_err();
        assert!(matches!(error, StoreError::Conflict { .. }));
        let record = store
            .migration_record(&tamper_migration, MigrationRole::Destination)
            .unwrap()
            .unwrap();
        assert_eq!(record.local_phase, MigrationPhase::Activated);
        assert!(record.active);
        assert!(record.activated_at.is_none());
        let staging = store
            .migration_destination_staging(&tamper_migration, &tamper_vm)
            .unwrap()
            .unwrap();
        assert_eq!(staging.state, "staged");
        assert!(staging.activated_vm_version.is_none());
    }

    #[test]
    fn migration_destination_staging_acceptance_validates_role_id_and_shared_rules() {
        let (_directory, _path, mut store) = new_store();
        let metadata = migration_metadata(None);

        // Source role carrying the destination-only field is refused atomically.
        store.create_vm(&vm("vm-src-field", 1)).unwrap();
        let src_definition = migration_vm("vm-src-field");
        let source_request =
            staged_destination_request("m-src-field", "vm-src-field", &src_definition, 1);
        let source_operation = migration_operation(
            "migration:m-src-field:source",
            OperationKind::MigrateVm,
            "vm-src-field",
            &source_request,
        );
        let source_migration = MigrationId::new("m-src-field").unwrap();
        let source_vm = VmId::new("vm-src-field").unwrap();
        let peer = HostId::new("peer-node-2").unwrap();
        let key = IdempotencyKey::new("key-src-field").unwrap();
        let source_error = store
            .accept_migration_operation(&AcceptMigration {
                operation: &source_operation,
                request: &source_request,
                metadata: &metadata,
                idempotency_scope: "migration-tests",
                idempotency_key: &key,
                expected_vm_version: Some(version(1)),
                migration: MigrationAccept::Migrate {
                    migration_id: &source_migration,
                    vm_id: &source_vm,
                    role: MigrationRole::Source,
                    peer_node_id: &peer,
                    mode: MigrationMode::SharedStorageMemory,
                    placement_generation: version(3),
                    handoff_epoch: version(4),
                    receiver_url: "tcp://10.0.0.2:49152",
                    destination_definition: Some(&src_definition),
                },
            })
            .unwrap_err();
        assert!(
            matches!(source_error, StoreError::InvalidDomain(ref message) if message.contains("destination_vm_definition_json is valid only for Core role=destination")),
            "{source_error:?}"
        );
        assert!(store
            .migration_record(&source_migration, MigrationRole::Source)
            .unwrap()
            .is_none());
        assert!(store.operation(&source_operation.id).is_err());

        // Definition vm id must equal the migration vm_id.
        let mismatch = accept_staged_destination_migration(
            &mut store,
            "m-id-mismatch",
            "vm-id-mismatch-request",
            &migration_vm("vm-id-mismatch-definition"),
            1,
            &metadata,
        )
        .unwrap_err();
        assert!(
            matches!(mismatch, StoreError::InvalidDomain(ref message) if message.contains("MIGRATION_PRECONDITION_FAILED")),
            "{mismatch:?}"
        );
        assert!(
            store
                .observe_vm_core_state(&VmId::new("vm-id-mismatch-request").unwrap())
                .unwrap()
                .status
                == VmCoreStateStatus::Absent
        );

        // Absent destination staging requires expected_vm_version=1.
        let wrong_expected = accept_staged_destination_migration(
            &mut store,
            "m-wrong-expected",
            "vm-wrong-expected",
            &migration_vm("vm-wrong-expected"),
            2,
            &metadata,
        )
        .unwrap_err();
        assert!(
            matches!(wrong_expected, StoreError::InvalidDomain(ref message) if message.contains("destination staging requires expected_vm_version=1")),
            "{wrong_expected:?}"
        );
        assert_eq!(
            store
                .observe_vm_core_state(&VmId::new("vm-wrong-expected").unwrap())
                .unwrap()
                .status,
            VmCoreStateStatus::Absent
        );

        // Shared migration validator refusals surface before any staging write.
        let mut local = migration_vm("vm-invalid-local");
        local.storage[0].backend_class = Some("local".to_owned());
        let local_error = accept_staged_destination_migration(
            &mut store,
            "m-invalid-local",
            "vm-invalid-local",
            &local,
            1,
            &metadata,
        )
        .unwrap_err();
        assert!(
            matches!(local_error, StoreError::InvalidDomain(ref message) if message.contains("MIGRATION_UNSUPPORTED_LOCAL_STORAGE")),
            "{local_error:?}"
        );
        let mut qcow2 = migration_vm("vm-invalid-qcow2");
        qcow2.storage[0].image_type = Some("qcow2".to_owned());
        let qcow2_error = accept_staged_destination_migration(
            &mut store,
            "m-invalid-qcow2",
            "vm-invalid-qcow2",
            &qcow2,
            1,
            &metadata,
        )
        .unwrap_err();
        assert!(
            matches!(qcow2_error, StoreError::InvalidDomain(ref message) if message.contains("MIGRATION_UNSUPPORTED_QCOW2")),
            "{qcow2_error:?}"
        );
        let mut read_only = migration_vm("vm-invalid-ro");
        read_only.storage[0].read_only = true;
        let ro_error = accept_staged_destination_migration(
            &mut store,
            "m-invalid-ro",
            "vm-invalid-ro",
            &read_only,
            1,
            &metadata,
        )
        .unwrap_err();
        assert!(
            matches!(ro_error, StoreError::InvalidDomain(ref message) if message.contains("MIGRATION_VOLUME_READ_ONLY")),
            "{ro_error:?}"
        );
        let mut buffered = migration_vm("vm-invalid-buffered");
        buffered.storage[0].direct = Some(false);
        let buffered_error = accept_staged_destination_migration(
            &mut store,
            "m-invalid-buffered",
            "vm-invalid-buffered",
            &buffered,
            1,
            &metadata,
        )
        .unwrap_err();
        assert!(
            matches!(buffered_error, StoreError::InvalidDomain(ref message) if message.contains("MIGRATION_DISK_BUFFERED_IO")),
            "{buffered_error:?}"
        );
        assert_eq!(
            store
                .observe_vm_core_state(&VmId::new("vm-invalid-local").unwrap())
                .unwrap()
                .status,
            VmCoreStateStatus::Absent
        );
        assert!(store
            .operation(&OperationId::new("migration:m-invalid-local:destination").unwrap())
            .is_err());
        assert!(store
            .migration_record(
                &MigrationId::new("m-invalid-local").unwrap(),
                MigrationRole::Destination
            )
            .unwrap()
            .is_none());
    }
}
