/// Canonical SQL expression for an operation's effective dispatch node.
///
/// This is shared by the orchestrator's claim/retry queries and the store's
/// node-removal guards/capture queries so their operation pins and placement
/// fallbacks cannot drift. `$alias` is the SQL alias (or table name) of the
/// `operations` table in the enclosing query.
///
/// Operations whose acceptance pins a durable `dispatch_node_id` prefer it;
/// legacy rows with a NULL pin fall back through VM desired placement, the
/// `RestoreSnapshot` live-VM placement, volume home, network home, and finally
/// the physical VM row.
#[macro_export]
macro_rules! effective_operation_node_sql {
    ($alias:literal) => {
        concat!(
            "COALESCE(",
            "CASE WHEN ",
            $alias,
            ".operation_type IN (",
            "'AttachVolume', 'DetachVolume', 'DeleteVolumeSnapshot', 'RestoreVolume', ",
            "'RestoreSnapshot', 'InjectNmiVm', 'AttachNetwork', 'DetachNetwork', ",
            "'ReplaceNetworkAttachment', 'AttachIsoMedia', 'DetachIsoMedia', ",
            "'UpdateBootOrder'",
            ") THEN ",
            $alias,
            ".dispatch_node_id END, ",
            "(SELECT target_node_id FROM vm_desired_state WHERE vm_id = ",
            $alias,
            ".resource_id), ",
            "CASE WHEN ",
            $alias,
            ".operation_type = 'RestoreSnapshot' ",
            "THEN (SELECT node_id FROM live_vms WHERE vm_id = ",
            $alias,
            ".resource_id) END, ",
            "(SELECT node_id FROM volumes WHERE volume_id = ",
            $alias,
            ".resource_id), ",
            "(SELECT node_id FROM networks WHERE network_id = ",
            $alias,
            ".resource_id), ",
            "(SELECT node_id FROM vms WHERE vm_id = ",
            $alias,
            ".resource_id)",
            ")"
        )
    };
}

mod alert_rules;
mod alerts;
mod architectures;
mod attach_payload;
mod audit_log;
pub mod audit_outbox;
mod backups;
mod boot_artifacts;
mod bootstrap_tokens;
mod certificate_revocations;
mod cpu_inventory;
mod cpu_placement;
mod credential_crypto;

pub use credential_crypto::{
    CredentialEncryption, CredentialKeyFileError, CredentialKeySource, EncryptError,
};
mod db;
mod desired_state;
mod enrollment;
mod events;
mod generation;
mod hugepage_inventory;
mod hypervisor_settings;
mod images;
mod migration_endpoints;
mod migration_tls_metadata;
mod migrations;
mod monitoring_agents;
mod network_exposures;
mod networks;
mod nfs_mounts;
mod node_agent_credentials;
mod node_enrollment;
mod nodes;
mod notification_outbox;
mod observed_state;
mod operations;
mod placement;
mod rehome;
mod storage_exports;
mod users;
mod volume_lease;
mod vtep;

pub use alert_rules::{
    AlertRule, AlertRuleRepository, AlertRuleRow, AlertRuleSpec, CheckStatusMatch, DimensionMatch,
    GroupOp, MissingDataPolicy, RuleCreateInput, RuleUpdateInput, ThresholdOperator,
    MAX_FOR_SECONDS, MAX_GROUP_CONDITIONS, MAX_ID_BYTES, MAX_NAME_BYTES, MAX_RATE_WINDOW_SECONDS,
    MIN_RATE_WINDOW_SECONDS,
};
pub use alerts::{
    dedup_key, AlertCreateInput, AlertRepository, IncidentListFilter, IncidentOpenInput,
    IncidentRow, IncidentTransitionRow, ALERT_SOURCE_MONITORING, ALERT_TYPE_MONITORING_RULE,
    INCIDENT_STATUS_FIRING, INCIDENT_STATUS_PENDING, INCIDENT_STATUS_RESOLVED,
};
pub use architectures::{
    is_active_run_conflict, ApplyRunCreateInput, ApplyRunRepository, ApplyRunUpdateInput,
    DriftReportCreateInput, DriftReportRepository, InventorySnapshotCreateInput,
    InventorySnapshotRepository, NetboxProjectionConfigRepository,
    NetboxProjectionConfigUpsertInput, NetboxProjectionRunCreateInput,
    NetboxProjectionRunRepository, PlanCreateInput, PlanRepository, PlanStatusUpdateInput,
    TopologyCreateInput, TopologyListFilter, TopologyRepository, TopologyUpdateInput,
    VersionCreateInput, VersionRepository, ACTIVE_RUN_CONFLICT_MARKER, MAX_ATTEMPTS,
};
pub use attach_payload::{
    attach_dispatch_payload, resolve_attached_storage_attachment_id,
    resolve_attached_storage_attachment_ids, AttachDispatchPayload,
};
pub use audit_log::{
    AuditLogFilter, AuditLogInsert, AuditLogRepository, AuditLogRow, AUDIT_ANONYMOUS_ACTOR_ID,
    AUDIT_ANONYMOUS_ROLE, AUDIT_ANONYMOUS_USERNAME, AUDIT_OUTCOME_DENIED, AUDIT_OUTCOME_FAILED,
    AUDIT_OUTCOME_SUCCESS,
};
pub use audit_outbox::{
    AuditOutboxInsert, AuditOutboxRepository, AuditOutboxRow, AUDIT_OUTBOX_DISPATCHED,
    AUDIT_OUTBOX_PENDING,
};
pub use backups::{
    BackupJobCreateInput, BackupJobRow, BackupJobStatusUpdateInput, BackupJobUpdateInput,
    BackupRepository, BackupRestoreCreateInput, BackupRestoreRow, BackupScheduleCreateInput,
    BackupScheduleRow, BackupScheduleUpdateInput,
};
pub use boot_artifacts::{BootFirmwareArtifact, BootFirmwareArtifactRepository};
pub use bootstrap_tokens::{BootstrapTokenRepository, BootstrapTokenValidation};
pub use certificate_revocations::{
    normalize_chv_certificate_serial, CertificateRevocationRepository, NodeCertificateRevocation,
    RevokeCertificateInput, RevokeCertificateOutcome, RevokedNodeIdentities,
    CHV_CERTIFICATE_SERIAL_HEX_LEN,
};
pub use cpu_inventory::{
    validate_node_cpu_inventory_input, CpuInventoryRepository, CpuTopologyProbeStatus,
    NodeCpuInventoryInput, NodeCpuInventoryRecord, NodeCpuTopologyCpuInput, NodeCpuTopologyRecord,
    UnknownCpuTopologyProbeStatus, CPU_INVENTORY_FUTURE_SKEW_MS, CPU_INVENTORY_STALE_AFTER_MS,
};
pub use cpu_placement::{
    validate_cpu_placement_input, CpuAffinityMapping, CpuAllocationMode, CpuPlacementInput,
    CpuPlacementRecord, CpuPlacementRepository, UnknownCpuAllocationMode,
    CPU_PLACEMENT_AFFINITY_MAX_BYTES, CPU_PLACEMENT_TOPOLOGY_MAX_BYTES,
};
pub use db::{
    connect_pool, migrations_path, migrator, run_migrations, ControlPlaneStoreConfig, StoreError,
    StorePool,
};
pub use desired_state::{
    CloneTargetMaterialization, CloneTargetSpec, DesiredStateRepository, NetworkDesiredStateInput,
    NetworkL2Input, NetworkStatusPatchInput, VmBalloonTargetPatchInput, VmBootDesiredState,
    VmBootDesiredStateMode, VmDesiredStateInput, VmMediaDesiredStateRow, VmMetadataPatchInput,
    VmNicDesiredStateRow, VmPowerStatePatchInput, VmResourcesPatchInput,
    VolumeAttachmentPatchInput, VolumeAttachmentStateRow, VolumeDesiredStateInput,
    VolumeResizePatchInput, VolumeSnapshotPatchInput, VolumeSummaryRow,
};
pub use enrollment::{
    commit_enrollment, EnrollmentCommit, EnrollmentCommitOutcome, FabricIdentityCommit,
};
pub use events::{EventAppendInput, EventRepository};
pub use generation::{allocate_generation, DESIRED_GENERATION_AUTO};
pub use hugepage_inventory::{
    HugepageInventoryInput, HugepageInventoryRecord, HugepageInventoryRepository,
    HugepagePoolInput, HugepagePoolRecord, HugepageProbeStatus, HUGEPAGE_INVENTORY_FUTURE_SKEW_MS,
    HUGEPAGE_INVENTORY_STALE_AFTER_MS,
};
pub use hypervisor_settings::{HypervisorSettingsRepository, HypervisorSettingsRow};
pub use images::{ImageRepository, ImageRow};
pub use migration_endpoints::{
    MigrationEndpointInput, MigrationEndpointRecord, MigrationEndpointRepository,
    MIGRATION_ENDPOINT_FUTURE_SKEW_MS, MIGRATION_ENDPOINT_STALE_AFTER_MS,
};
pub use migration_tls_metadata::{
    migration_tls_issued_metadata_key, migration_tls_metadata_key,
    validate_issued_migration_tls_metadata, IssuedMigrationTlsMetadata, MigrationTlsMetadataRecord,
    MigrationTlsMetadataRepository, MIGRATION_TLS_ISSUED_KEY_PREFIX,
    MIGRATION_TLS_METADATA_KEY_PREFIX,
};
pub use migrations::{
    is_terminal_phase, terminal_migration_phases_sql, CoreDispatchParkOutcome,
    CoreMigrationRecoveryOutcome, InterruptedMigrationOutcome, InterruptedMigrationUpdate,
    MigrationRecord, MigrationRepository, NewCoreMigration, PendingAgentCancel, SendInvocation,
    ALL_MIGRATION_PHASES,
};
pub use monitoring_agents::{
    AgentAuthError, AgentCredential, AgentOsMetadata, ClaimConsumeError, ConsumedClaim,
    IssuedClaim, MonitoringAgentRepository, MonitoringAgentRow, RecordBatchOutcome,
};
pub use network_exposures::NetworkExposureInput;
pub use networks::{NetworkRepository, NetworkRow};
pub use nfs_mounts::{
    NfsMountInput, NfsMountRecord, NfsMountRepository, NfsMountStatus, UnknownNfsMountStatus,
    NFS_MOUNT_FUTURE_SKEW_MS, NFS_MOUNT_STALE_AFTER_MS,
};
pub use node_agent_credentials::{
    IssuedNodeAgentCredential, NodeAgentCredentialRepository, NodeAgentCredentialRow,
    PreparedNodeAgentCredential,
};
pub use node_enrollment::{
    CancelInvitationOutcome, CreateInvitationInput, CreateInvitationOutcome, CreateJoinTokenInput,
    CreateJoinTokenOutcome, EnrollmentInvitation, EnrollmentInvitationView, EnrollmentNodeState,
    JoinTokenValidation, NodeEnrollmentRepository, NodeJoinToken, NodeJoinTokenView,
    INTENT_KIND_NEW, INTENT_KIND_REENROLL, INVITATION_STATUS_CANCELLED, INVITATION_STATUS_CONSUMED,
    INVITATION_STATUS_EXPIRED, INVITATION_STATUS_PENDING, MAX_PENDING_INVITATIONS,
};
pub use nodes::{
    inject_nmi_authority_from_key, inject_nmi_key_with_authority, volume_copy_authority_from_key,
    volume_copy_key_with_authority, IssuedNodeCertificateSerial, NodeBootstrapResultInput,
    NodeCertificateSerials, NodeCredentialRotationOutcome, NodeDrainIntentInput,
    NodeIdentityRevocationState, NodeInventoryInput, NodeLifecycleRow, NodeRemovalInput,
    NodeRemovalOutcome, NodeRepository, NodeSchedulingPatchInput, NodeStatePatchInput,
    NodeTransportRecord, NodeUpsertInput, NodeVersionInput, NodeWorkloadRow,
    AUTHORITY_MODE_CORE_MANAGED, AUTHORITY_MODE_CORE_NATIVE, AUTHORITY_MODE_LEGACY,
    BOOT_ORDER_ORDERING_CAPABILITY, INJECT_NMI_AUTHORITY_PREFIX, ISO_MEDIA_ATTACH_CAPABILITY,
    ONLINE_NIC_ATTACH_CAPABILITY, ONLINE_VOLUME_ATTACH_CAPABILITY, ONLINE_VOLUME_RESIZE_CAPABILITY,
    PREVIOUS_CERTIFICATE_PROOF_WINDOW_SECS, VOLUME_COPY_AUTHORITY_PREFIX,
    VOLUME_CREATE_AUTHORITY_PREFIX, VOLUME_RESIZE_AUTHORITY_PREFIX,
};
pub use notification_outbox::{
    enqueue_on_tx, NotificationEventInput, NotificationOutboxRepository, OutboxEventRow,
    CHANNEL_SLACK, CHANNEL_WEBHOOK, EVENT_TYPE_ACKNOWLEDGED, EVENT_TYPE_DELIVERY_FAILED,
    EVENT_TYPE_FIRING, EVENT_TYPE_RESOLVED, EVENT_TYPE_TEST,
};
pub use observed_state::{
    NetworkObservedStateInput, NodeObservedStateInput, ObservedStateRepository, VmMetricsInput,
    VmObservedStateInput, VolumeObservedStateInput,
};
pub use operations::{
    create_reclaim_correlation, create_reclaim_idempotency_key,
    media_boot_expected_generation_from_correlation, media_boot_revert_from_correlation,
    network_attachment_revert_from_correlation, parse_create_reclaim_correlation,
    revert_volume_attachment_in, snapshot_name_from_correlation, snapshot_op_for_operation_type,
    volume_attachment_established, volume_attachment_established_in, volume_topology_revert_target,
    AdoptedAcceptance, AttachPlacementGuard, AttachVolumeReplayRecord, AutoOperationCreateInput,
    AutoOperationKey, BootOrderDesiredRevert, CloneRefusalCompletion, CloneRetentionReason,
    CloneTargetDiscard, CoreMigrationAcceptance, CoreMigrationAdmission,
    CoreMigrationOperationInput, CreateReclaimOutcome, CreateReclaimRetentionReason,
    CreateVmFailureCompletion, MediaBootRevert, MediaDesiredRevert, NetworkAttachmentReplayRecord,
    NetworkAttachmentRevert, NodeControlFailureReconciliation, OperationCreateInput,
    OperationRepository, OperationStatusUpdateInput, ReclaimCloneTarget,
    ReclaimCloneTargetCandidate, ReclaimCloneTargetOutcome, RecordedControlPlaneOperation,
    ResizeVolumeReplayRecord, RestoreSnapshotReplayRecord, RestoreVolumeReplayRecord,
    SnapshotDeleteReplayRecord, SnapshotIntentClear, TerminalCompletion, TerminalStatusGuard,
    VmTeardownOperation, VolumePlacementGuard, VolumeTopologyRevert,
    BOOT_DID_NOT_EXECUTE_ERROR_CODE, CREATE_RECLAIM_CORRELATION_PREFIX,
    CREATE_RECLAIM_CREATE_FAMILY_OPERATION_TYPES, CREATE_RECLAIM_REQUESTED_BY,
};
pub use placement::{
    PlacementCandidate, PlacementDecision, PlacementError, PlacementPolicy, PlacementRefusal,
    PlacementRepository, PlacementRequest, POLICY_EXPLICIT, POLICY_IMPLICIT,
    POLICY_LEAST_ALLOCATED,
};
pub use rehome::{
    AddNodeRehomePlanEntryInput, BindNodeRehomeMigrationInput, BlockNodeRehomeEntryInput,
    CancelNodeRehomeEntryInput, CancelNodeRehomePlanInput, CompleteNodeRehomePlanInput,
    ConvergeNodeRehomeEntryInput, CreateNodeRehomePlanInput,
    MarkNodeRehomeEntryNeedsAttentionInput, MarkNodeRehomePlanBlockedInput,
    MarkNodeRehomePlanNeedsAttentionInput, NodeEmptyProofInput, NodeRehomeConvergenceCandidate,
    NodeRehomeConvergenceCursor, NodeRehomeConvergenceOutcome, NodeRehomeEntryAttentionOutcome,
    NodeRehomeEntryCreateOutcome, NodeRehomeEntryState, NodeRehomeNodeActivity,
    NodeRehomeNodeSummary, NodeRehomePlanCreateOutcome, NodeRehomePlanEntryCursor,
    NodeRehomePlanEntryRow, NodeRehomePlanListCursor, NodeRehomePlanRow, NodeRehomePlanState,
    NodeRehomeRepository, ResolveNodeRehomeEntryAttentionInput, ResolveNodeRehomePlanInput,
    ResumeNodeRehomePlanInput, StartNodeRehomeEntryPreflightInput,
    NODE_REHOME_PROOF_FUTURE_SKEW_MS, NODE_REHOME_PROOF_MAX_AGE_MS,
};
pub use storage_exports::{
    ExportIdentity, ExportResolveError, ExportResolveMode, ExportUnavailableCode,
    ResolvedExportMount, StorageExportInput, StorageExportRecord, StorageExportRepository,
};
pub use users::UserRepository;
pub use volume_lease::{
    destroy_lease_gate, DestroyLeaseClearance, DestroyLeaseRefusal, DestroyLeaseRow, Lease,
    LeasePurpose, LeaseState, UnknownLeasePurpose, UnknownLeaseState, VolumeLeaseError,
    VolumeLeaseRepository, VOLUME_LEASE_TTL_MS,
};
pub use vtep::{FabricPeerRecord, VtepEntry, VtepRepository};

#[cfg(any(test, feature = "test-util"))]
pub mod test_util;

#[cfg(test)]
mod tests;
