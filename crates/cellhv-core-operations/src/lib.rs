//! Transport-neutral mutation application service for the `chv-agent` authority.
//!
//! This crate accepts and journals desired-state mutations. It deliberately has
//! no runtime or provider dependencies and performs no external side effects.

mod authority_actor;

pub use authority_actor::{
    AuthorityActor, AuthorityActorError, AuthorityActorJoin, AuthorityHandle, ExecutionHandle,
};

use cellhv_core_store::{AcceptOperation, CoreStore, RecoveryAssessmentRecord};
pub use cellhv_core_store::{
    Acceptance, AcceptedOperation, AssessmentDisposition, HostRecord, HugePageHostSnapshot,
    HugePageMaterializationEvidence, HugePagePoolSnapshot, HugePageProbeStatus,
    HugePageReservationOwner, HugePageReservationProjection, LatestCreateState,
    MigrationCancellation, MigrationCancellationOutcome, MigrationDestinationStaging,
    MigrationDisposition, MigrationRecord, MigrationStartFence, OperationJournalEntry,
    RecoveryClassification, RecoveryDisposition, HUGEPAGE_INVENTORY_FUTURE_SKEW_MS,
    HUGEPAGE_INVENTORY_STALE_AFTER_MS, HUGEPAGE_INVENTORY_STALE_AFTER_SECONDS,
};
pub type HugePageProbeProvider = std::sync::Arc<dyn Fn() -> HugePageHostSnapshot + Send + Sync>;
use cellhv_core_types::{
    canonical_request_fingerprint, parse_migration_receiver_url, HostId, IdempotencyKey,
    ObservedPowerState, Operation, OperationEvent, OperationId, OperationKind,
    OperationRequestMetadata, OperationStatus, OperationSubject, RequestedPowerState,
    ResourceVersion, RestoreOptions, VmDefinition, VmId, VolumeId, LEGACY_OPERATION_ID_PREFIX,
};
pub use cellhv_core_types::{
    MigrationId, MigrationMode, MigrationPhase, MigrationRestartClass, MigrationRole,
};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path};
use std::sync::{Arc, Mutex};
use thiserror::Error;

const DEFAULT_MAX_ATTEMPTS: u32 = 3;
/// Mirror of the shared volume-capacity bound in
/// `chv-hypervisor-api::resources::MAX_VOLUME_BYTES` (64 TiB). The Core
/// operations crate is deliberately dependency-isolated from hypervisor API
/// types, so the literal is mirrored here and kept byte-identical by tests.
const MAX_VOLUME_BYTES: i64 = 64 * 1024 * 1024 * 1024 * 1024;
/// Cap for journal listing replies (the listing returns the NEWEST
/// operations, not all history): bounded memory and latency on long-lived
/// nodes that retain terminal operations. Mirrors the /v1/events cap.
pub const MAX_LISTED_OPERATIONS: u32 = 1_000;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AttemptToken(String);

impl AttemptToken {
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        if value.is_empty()
            || value.len() > 128
            || !value
                .as_bytes()
                .iter()
                .all(|byte| (b'!'..=b'~').contains(byte))
        {
            return Err(OperationServiceError::Invalid(
                "attempt token must be 1..=128 visible ASCII bytes".to_owned(),
            ));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn is_zero_i32(value: &i32) -> bool {
    *value == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum MutationCommand {
    CreateVm {
        definition: VmDefinition,
    },
    UpdateVm {
        definition: VmDefinition,
    },
    DeleteVm {
        vm_id: VmId,
    },
    StartVm {
        vm_id: VmId,
    },
    StopVm {
        vm_id: VmId,
    },
    RebootVm {
        vm_id: VmId,
    },
    PauseVm {
        vm_id: VmId,
    },
    ResumeVm {
        vm_id: VmId,
    },
    AttachVolume {
        vm_id: VmId,
        attachment: cellhv_core_types::StorageAttachmentRef,
        /// ADR-053 O2b: explicit online attach intent. Absent/false preserves
        /// the historical stopped/next-boot attach canonical request and
        /// fingerprint byte-for-byte. When true admission requires strict
        /// desired+observed Running, a qualified local raw detached `data`
        /// volume, and an explicit safe `attachment_id` distinct from the
        /// legacy volume-id-derived id; execution never stages stopped config
        /// or falls back to a stopped/legacy path.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        online: bool,
    },
    DetachVolume {
        vm_id: VmId,
        /// The attachment being removed (the CH disk / device id).
        attachment_id: String,
        /// The backing volume id (stord session identity). Carried so the
        /// effector can detach+close without deriving it from the attachment
        /// id, whose equality is only a legacy convention.
        storage_ref: String,
    },
    AttachNetwork {
        vm_id: VmId,
        attachment: cellhv_core_types::NetworkAttachmentRef,
        /// ADR-053 O2c: explicit online NIC attach intent. Absent/false
        /// preserves the historical stopped B1 canonical request and
        /// fingerprint byte-for-byte. When true admission requires a strictly
        /// desired+observed Running VM and a qualified access-mode attachment;
        /// execution uses the distinct live VMM/nwd path and never the
        /// stopped seam or legacy AddNet handler.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        online: bool,
    },
    DetachNetwork {
        vm_id: VmId,
        attachment_id: String,
    },
    ReplaceNetworkAttachment {
        vm_id: VmId,
        /// The existing attachment id being replaced in place.
        attachment_id: String,
        /// Complete replacement attachment; its `attachment_id` must equal
        /// `attachment_id` so replace cannot alias a different NIC.
        attachment: cellhv_core_types::NetworkAttachmentRef,
    },
    /// #1213: stopped-VM ISO media attach (read-only raw disk).
    AttachIsoMedia {
        vm_id: VmId,
        attachment: cellhv_core_types::IsoMediaAttachmentRef,
    },
    /// #1213: stopped-VM ISO media detach (next-boot config only; never
    /// deletes the host ISO file).
    DetachIsoMedia {
        vm_id: VmId,
        attachment_id: String,
    },
    /// #1213: stopped-VM firmware boot-order hint (storage/media attachment
    /// ids only).
    UpdateBootOrder {
        vm_id: VmId,
        ordered_attachment_ids: Vec<String>,
    },
    SnapshotVolume {
        volume_id: VolumeId,
        snapshot_name: String,
        source_generation: ResourceVersion,
    },
    CloneVolume {
        source_volume_id: VolumeId,
        target_volume_id: VolumeId,
        snapshot_name: String,
        source_generation: ResourceVersion,
    },
    DeleteVolume {
        volume_id: VolumeId,
        /// Dispatch/journal target generation (`meta.desired_state_version`
        /// derived by the legacy adapter; the operation's desired generation).
        source_generation: ResourceVersion,
        /// #1080 F1: the caller's explicit pre-delete generation. Carried
        /// separately from `source_generation` so the runtime can require
        /// equality with the node's authoritative last-observed generation
        /// before any close/lease/destroy side effect.
        expected_generation: ResourceVersion,
        backend_class: String,
        nfs_mount_path: Option<String>,
        nfs_fsid: Option<String>,
        image_type: Option<String>,
        migratable: Option<bool>,
        /// Durable `volumes.owner_id` provenance (#1080). Core-managed delete
        /// fails closed unless this is a non-empty safe identifier.
        owner_id: String,
        /// Durable `volumes.volume_kind` provenance (#1080). Core-managed
        /// deletion is delete-only for standalone `data` volumes unless the
        /// narrow #974 create-reclaim identity pair is present.
        volume_kind: String,
        /// #974: optional safe creating-operation id for the deterministic
        /// never-materialised boot-volume create-reclaim DeleteVolume. Present
        /// together with `create_reclaim_vm_id`; absent preserves historical
        /// data-only delete behavior and serialized bytes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        create_reclaim_operation_id: Option<String>,
        /// #974: optional safe creating-VM id paired with
        /// `create_reclaim_operation_id`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        create_reclaim_vm_id: Option<String>,
    },
    /// Delete one named snapshot of a detached standalone volume.
    ///
    /// The operation subject is the owning volume. The snapshot name is the
    /// canonical dispatch payload and the source generation binds the
    /// request to the volume state the caller observed.
    DeleteVolumeSnapshot {
        volume_id: VolumeId,
        snapshot_name: String,
        /// Auto-reserved dispatch/journal generation (`meta.desired_state_version`).
        source_generation: ResourceVersion,
        /// Caller-observed generation the destructive precondition is fenced on.
        expected_generation: ResourceVersion,
        /// Durable `volumes.storage_class` provenance. Core execution is
        /// deliberately limited to the local carrier family.
        backend_class: String,
        /// Durable export identity from the control plane. Local snapshot
        /// deletion requires this to be empty; it exists so the agent can
        /// reject a forged/non-local provenance block before journaling.
        volume_spec_json: Vec<u8>,
        /// Durable `volumes.owner_id` provenance.
        owner_id: String,
        /// Durable `volumes.volume_kind` provenance; Core supports `data` only.
        volume_kind: String,
    },
    CreateVolume {
        volume_id: VolumeId,
        /// Dispatch/journal target generation (`meta.desired_state_version`).
        /// Creation reserves generation 1; the operation is bound to this
        /// positive generation as well as its operation-id idempotency scope.
        source_generation: ResourceVersion,
        /// #1080-row-1 qualification: Core-managed standalone create is
        /// local-only. Every other class remains legacy-only and is refused
        /// before journaling/desired-state/artifact mutation.
        backend_class: String,
        /// Requested capacity in bytes (positive, bounded by
        /// `MAX_VOLUME_BYTES` and i64).
        size_bytes: u64,
        image_type: Option<String>,
        migratable: Option<bool>,
        /// NFS export identity is rejected for the local-qualified Core
        /// create. Carried so a malformed/hand-crafted journal command fails
        /// closed in the runtime rather than silently dropping fields.
        nfs_mount_path: Option<String>,
        nfs_fsid: Option<String>,
        /// Durable `volumes.owner_id` provenance.
        owner_id: String,
        /// Durable `volumes.volume_kind` provenance. Core-managed create is
        /// create-only for standalone `data` volumes.
        volume_kind: String,
    },
    ResizeVolume {
        volume_id: VolumeId,
        /// Dispatch/journal target generation (`meta.desired_state_version`).
        source_generation: ResourceVersion,
        /// Caller-observed pre-resize generation (`operations.expected_generation`).
        /// Must be positive and match the durable/node observed generation.
        expected_generation: ResourceVersion,
        /// Core-managed standalone resize is local-only. Other classes remain
        /// legacy-only and are refused before journaling.
        backend_class: String,
        /// Requested new capacity in bytes (growth-only, positive, bounded).
        size_bytes: u64,
        /// Durable `volumes.capacity_bytes` at accept time. The resize must
        /// strictly grow beyond this size and the backend probes this exact
        /// old size before mutating.
        current_size_bytes: u64,
        image_type: Option<String>,
        migratable: Option<bool>,
        /// NFS export identity is rejected for the local-qualified Core
        /// resize; carried so malformed journals fail closed in the runtime.
        nfs_mount_path: Option<String>,
        nfs_fsid: Option<String>,
        /// Durable `volumes.owner_id` provenance.
        owner_id: String,
        /// Durable `volumes.volume_kind` provenance. Core-managed resize is
        /// for standalone `data` volumes only.
        volume_kind: String,
        /// Additive (B3): explicit durable attached VM identity for an
        /// attached-volume resize. Absent for the historical detached path and
        /// omitted from canonical JSON when absent so pre-B3 fingerprints and
        /// replays stay byte-compatible.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attached_vm_id: Option<VmId>,
        /// Additive (ADR-053 O2a): explicit online resize intent. Absent/false
        /// preserves the existing detached/offline-attached canonical request
        /// and idempotency fingerprint byte-for-byte.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        online: bool,
        /// Additive (ADR-053 O2a): Cloud Hypervisor disk / stord attachment
        /// handle for online attached resize. Required non-empty safe id only
        /// when `online` is true and omitted when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attachment_id: Option<String>,
    },
    /// Restore one named snapshot onto a detached standalone volume.
    ///
    /// The operation subject is the owning volume. Every provenance field is
    /// validated before journaling and re-validated by the agent/runtime.
    RestoreVolume {
        volume_id: VolumeId,
        snapshot_name: String,
        /// Auto-reserved dispatch/journal generation (`meta.desired_state_version`).
        source_generation: ResourceVersion,
        /// Caller-observed generation the restore is fenced on. Must be positive
        /// and match the current desired generation before journaling.
        expected_generation: ResourceVersion,
        /// Durable `volumes.storage_class` provenance. Core restore is qualified
        /// for the local backend class only.
        backend_class: String,
        /// Durable volume facts (`image_type`, `migratable`, export identity).
        /// Local restore requires no NFS export linkage and raw artifacts.
        volume_spec_json: Vec<u8>,
        /// Durable `volumes.owner_id` provenance.
        owner_id: String,
        /// Durable `volumes.volume_kind` provenance; Core supports `data` only.
        volume_kind: String,
    },
    SnapshotVm {
        vm_id: VmId,
        snapshot_name: String,
    },
    /// Restore one VM snapshot onto the VM.
    ///
    /// The operation subject is the VM. Journal-only: it never writes the VM
    /// desired-state row or bumps its resource version. `snapshot_path` is
    /// validated structurally here; the runtime confines its canonical parent
    /// to `{runtime_dir}/vms/{vm_id}/snapshots`. `expected_generation` is the
    /// caller-observed control-plane VM desired generation the restore is
    /// fenced on; it is part of the canonical request fingerprint so a retry
    /// with a different positive generation conflicts instead of replaying.
    /// It is a distinct namespace from the Core VM CAS counter carried in
    /// `SubmitMutation.expected_vm_version` and must not be equated to it.
    RestoreSnapshot {
        vm_id: VmId,
        snapshot_path: String,
        /// Caller-observed control-plane VM desired generation the restore is
        /// fenced on. Must be positive and fit the signed journal column; it
        /// is fingerprint-bound while the Core CAS target is
        /// `SubmitMutation.expected_vm_version`.
        expected_generation: ResourceVersion,
        /// Optional Cloud Hypervisor v53 restore overrides. Omitted preserves
        /// the pre-#1259 request shape and behavior.
        #[serde(default, skip_serializing_if = "RestoreOptions::is_none")]
        restore_options: RestoreOptions,
    },
    /// Core-managed shared-storage memory live migration, one node-local role.
    ///
    /// Journal-only VM-subject command: it never changes VM desired state or
    /// its resource version. The durable migration record (keyed by
    /// `(migration_id, role)`) carries node-local intent/send/activation
    /// markers and a single active migration per VM is enforced by the store.
    MigrateVm {
        migration_id: MigrationId,
        vm_id: VmId,
        role: MigrationRole,
        peer_node_id: HostId,
        mode: MigrationMode,
        expected_placement_generation: ResourceVersion,
        /// CP-committed activation handoff epoch (E+1).
        handoff_epoch: ResourceVersion,
        receiver_url: String,
        /// P7-5 destination-only canonical staged definition; absent preserves
        /// the existing pre-existing-VM P7-4 destination behavior.
        destination_vm_definition: Option<VmDefinition>,
        /// Issue #1247: explicit Cloud Hypervisor v53 migration tuning. Absent
        /// fields default to CHV-owned v53 values and are omitted from the
        /// canonical request JSON so pre-#1247 records/fingerprints remain
        /// byte-compatible; explicit values are frozen into the journal.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        downtime_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_s: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_strategy: Option<cellhv_core_types::MigrationTimeoutStrategy>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connections: Option<u32>,
        /// ADR-056: raw `MigrationStreamSecurity` value. Zero/omitted keeps
        /// historical canonical request JSON byte-compatible; the runtime
        /// requires TLS_REQUIRED (1) for every `tcp:` migration and refuses
        /// plaintext.
        #[serde(default, skip_serializing_if = "is_zero_i32")]
        stream_security: i32,
        /// ADR-056: public SHA-256 fingerprint of the expected migration CA.
        /// Empty/omitted keeps historical request JSON byte-compatible.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        migration_tls_ca_sha256: String,
    },
    /// Idempotent journal-only migration cancellation control. It performs no
    /// hypervisor effect itself: acceptance writes a dispatch-scoped durable
    /// cancellation marker consumed by the matching `MigrateVm` role.
    CancelMigration {
        migration_id: MigrationId,
        vm_id: VmId,
        target_role: MigrationRole,
        target_operation_id: OperationId,
        expected_placement_generation: ResourceVersion,
        handoff_epoch: ResourceVersion,
    },
    /// Journal-only diagnostic interrupt to a running guest.
    ///
    /// The operation subject is the VM. It never writes the VM desired-state
    /// row or bumps its resource version, and requires strict desired+observed
    /// Running evidence before acceptance.
    InjectNmiVm {
        vm_id: VmId,
    },
}

impl MutationCommand {
    /// The journal subject for this command.
    ///
    /// A clone is journaled against its **target** volume: the target is the
    /// object the operation creates and idempotency scope must key on. The
    /// source is still bound by the canonical fingerprint.
    pub fn subject(&self) -> OperationSubject {
        match self {
            Self::CreateVm { definition } | Self::UpdateVm { definition } => {
                OperationSubject::Vm(definition.id.clone())
            }
            Self::DeleteVm { vm_id }
            | Self::StartVm { vm_id }
            | Self::StopVm { vm_id }
            | Self::RebootVm { vm_id }
            | Self::PauseVm { vm_id }
            | Self::ResumeVm { vm_id }
            | Self::AttachVolume { vm_id, .. }
            | Self::DetachVolume { vm_id, .. }
            | Self::AttachNetwork { vm_id, .. }
            | Self::DetachNetwork { vm_id, .. }
            | Self::ReplaceNetworkAttachment { vm_id, .. }
            | Self::AttachIsoMedia { vm_id, .. }
            | Self::DetachIsoMedia { vm_id, .. }
            | Self::UpdateBootOrder { vm_id, .. }
            | Self::SnapshotVm { vm_id, .. }
            | Self::RestoreSnapshot { vm_id, .. }
            | Self::MigrateVm { vm_id, .. }
            | Self::CancelMigration { vm_id, .. }
            | Self::InjectNmiVm { vm_id } => OperationSubject::Vm(vm_id.clone()),
            Self::SnapshotVolume { volume_id, .. }
            | Self::DeleteVolume { volume_id, .. }
            | Self::DeleteVolumeSnapshot { volume_id, .. }
            | Self::CreateVolume { volume_id, .. }
            | Self::ResizeVolume { volume_id, .. }
            | Self::RestoreVolume { volume_id, .. } => OperationSubject::Volume(volume_id.clone()),
            Self::CloneVolume {
                target_volume_id, ..
            } => OperationSubject::Volume(target_volume_id.clone()),
        }
    }

    /// VM identity when the command has a VM subject. Volume-only commands
    /// return `None`; callers must not assume every command targets a VM.
    pub fn vm_id(&self) -> Option<&VmId> {
        match self {
            Self::CreateVm { definition } | Self::UpdateVm { definition } => Some(&definition.id),
            Self::DeleteVm { vm_id }
            | Self::StartVm { vm_id }
            | Self::StopVm { vm_id }
            | Self::RebootVm { vm_id }
            | Self::PauseVm { vm_id }
            | Self::ResumeVm { vm_id }
            | Self::AttachVolume { vm_id, .. }
            | Self::DetachVolume { vm_id, .. }
            | Self::AttachNetwork { vm_id, .. }
            | Self::DetachNetwork { vm_id, .. }
            | Self::ReplaceNetworkAttachment { vm_id, .. }
            | Self::AttachIsoMedia { vm_id, .. }
            | Self::DetachIsoMedia { vm_id, .. }
            | Self::UpdateBootOrder { vm_id, .. }
            | Self::SnapshotVm { vm_id, .. }
            | Self::RestoreSnapshot { vm_id, .. }
            | Self::MigrateVm { vm_id, .. }
            | Self::CancelMigration { vm_id, .. }
            | Self::InjectNmiVm { vm_id } => Some(vm_id),
            Self::SnapshotVolume { .. }
            | Self::CloneVolume { .. }
            | Self::DeleteVolume { .. }
            | Self::DeleteVolumeSnapshot { .. }
            | Self::CreateVolume { .. }
            | Self::ResizeVolume { .. }
            | Self::RestoreVolume { .. } => None,
        }
    }

    /// Volume generation the command was authored against, when applicable.
    pub fn source_generation(&self) -> Option<ResourceVersion> {
        match self {
            Self::SnapshotVolume {
                source_generation, ..
            }
            | Self::CloneVolume {
                source_generation, ..
            }
            | Self::DeleteVolume {
                source_generation, ..
            }
            | Self::DeleteVolumeSnapshot {
                source_generation, ..
            }
            | Self::CreateVolume {
                source_generation, ..
            }
            | Self::ResizeVolume {
                source_generation, ..
            }
            | Self::RestoreVolume {
                source_generation, ..
            } => Some(*source_generation),
            _ => None,
        }
    }

    /// Every subject whose single-writer lock this command needs.
    ///
    /// [`Self::subject`] is the idempotency/journal key (the clone target).
    /// Execution additionally needs the **source** volume lock for a clone
    /// (it reads the source read-only while another operation could mutate
    /// it), the volume lock for a snapshot/delete, and for attach/detach both
    /// the VM and the backing volume (so an attach/detach serializes with a
    /// same-volume delete). The executor serializes and quarantine-keys on
    /// this set, never on the journal subject alone.
    ///
    /// The returned set is canonicalized (sorted by `OperationSubject` and
    /// deduplicated) so every caller acquires multi-subject locks in the same
    /// global order and cannot deadlock against another operation holding an
    /// overlapping set.
    pub fn lock_subjects(&self) -> Vec<OperationSubject> {
        let mut subjects = match self {
            Self::CloneVolume {
                source_volume_id,
                target_volume_id,
                ..
            } => vec![
                OperationSubject::Volume(target_volume_id.clone()),
                OperationSubject::Volume(source_volume_id.clone()),
            ],
            Self::SnapshotVolume { volume_id, .. }
            | Self::DeleteVolume { volume_id, .. }
            | Self::DeleteVolumeSnapshot { volume_id, .. }
            | Self::CreateVolume { volume_id, .. }
            | Self::RestoreVolume { volume_id, .. } => {
                vec![OperationSubject::Volume(volume_id.clone())]
            }
            Self::ResizeVolume {
                volume_id,
                attached_vm_id,
                ..
            } => {
                let mut subjects = vec![OperationSubject::Volume(volume_id.clone())];
                if let Some(vm_id) = attached_vm_id {
                    subjects.push(OperationSubject::Vm(vm_id.clone()));
                }
                subjects
            }
            Self::AttachVolume {
                vm_id, attachment, ..
            } => {
                let mut subjects = vec![OperationSubject::Vm(vm_id.clone())];
                if let Ok(volume_id) = VolumeId::new(attachment.storage_ref.clone()) {
                    subjects.push(OperationSubject::Volume(volume_id));
                }
                subjects
            }
            Self::DetachVolume {
                vm_id, storage_ref, ..
            } => {
                let mut subjects = vec![OperationSubject::Vm(vm_id.clone())];
                if let Ok(volume_id) = VolumeId::new(storage_ref.clone()) {
                    subjects.push(OperationSubject::Volume(volume_id));
                }
                subjects
            }
            // Cancellation is an effect-free durable control: it must be
            // executable while the migration role holds the VM single-writer
            // lock, so it takes no exclusive subject lock itself.
            Self::CancelMigration { .. } => Vec::new(),
            _ => vec![self.subject()],
        };
        subjects.sort();
        subjects.dedup();
        subjects
    }

    pub fn kind(&self) -> OperationKind {
        match self {
            Self::CreateVm { .. } => OperationKind::CreateVm,
            Self::UpdateVm { .. } => OperationKind::UpdateVm,
            Self::DeleteVm { .. } => OperationKind::DeleteVm,
            Self::StartVm { .. } => OperationKind::StartVm,
            Self::StopVm { .. } => OperationKind::StopVm,
            Self::RebootVm { .. } => OperationKind::RebootVm,
            Self::PauseVm { .. } => OperationKind::PauseVm,
            Self::ResumeVm { .. } => OperationKind::ResumeVm,
            Self::AttachVolume { .. } => OperationKind::AttachVolume,
            Self::DetachVolume { .. } => OperationKind::DetachVolume,
            Self::AttachNetwork { .. } => OperationKind::AttachNetwork,
            Self::DetachNetwork { .. } => OperationKind::DetachNetwork,
            Self::ReplaceNetworkAttachment { .. } => OperationKind::ReplaceNetworkAttachment,
            Self::AttachIsoMedia { .. } => OperationKind::AttachIsoMedia,
            Self::DetachIsoMedia { .. } => OperationKind::DetachIsoMedia,
            Self::UpdateBootOrder { .. } => OperationKind::UpdateBootOrder,
            Self::SnapshotVolume { .. } => OperationKind::SnapshotVolume,
            Self::CloneVolume { .. } => OperationKind::CloneVolume,
            Self::DeleteVolume { .. } => OperationKind::DeleteVolume,
            Self::DeleteVolumeSnapshot { .. } => OperationKind::DeleteVolumeSnapshot,
            Self::CreateVolume { .. } => OperationKind::CreateVolume,
            Self::ResizeVolume { .. } => OperationKind::ResizeVolume,
            Self::RestoreVolume { .. } => OperationKind::RestoreVolume,
            Self::SnapshotVm { .. } => OperationKind::SnapshotVm,
            Self::RestoreSnapshot { .. } => OperationKind::RestoreSnapshot,
            Self::MigrateVm { .. } => OperationKind::MigrateVm,
            Self::CancelMigration { .. } => OperationKind::CancelMigration,
            Self::InjectNmiVm { .. } => OperationKind::InjectNmiVm,
        }
    }
}

/// Canonical journal envelope: `{"command": {...}, "expected_vm_version": N}`.
///
/// This is the envelope `OperationService::submit` journals as
/// `operation.request` (`canonical_request`), and the de-envelope boundary that
/// runtime/projection consumers share — no consumer deserializes the request
/// straight into `VmDefinition` (which denies unknown fields).
///
/// `expected_vm_version` is deliberately left an untyped [`serde_json::Value`]:
/// the executor/authority already gated version checks before execution, and
/// projection consumers perform no generation checks on the request itself.
/// Typing it deeper here would only couple consumers to evolved version
/// encodings.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanonicalRequest {
    pub command: MutationCommand,
    pub expected_vm_version: serde_json::Value,
}

impl CanonicalRequest {
    /// Parse a journaled `operation.request` into the canonical envelope.
    ///
    /// Returns `Ok(None)` when `value` is not an object, and `Err(_)` when it
    /// is an object but not a parseable canonical envelope (unknown field,
    /// missing `command`/`expected_vm_version`, or a command that does not
    /// deserialize into [`MutationCommand`]). Projection consumers treat both
    /// `Ok(None)` and `Err(_)` as "not a recognizable canonical request" and
    /// skip — a projection decision must never change an executor outcome.
    pub fn try_from_value(
        value: &serde_json::Value,
    ) -> std::result::Result<Option<Self>, serde_json::Error> {
        if !value.is_object() {
            return Ok(None);
        }
        serde_json::from_value::<CanonicalRequest>(value.clone()).map(Some)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitMutation {
    pub operation_id: OperationId,
    pub idempotency_scope: String,
    pub idempotency_key: IdempotencyKey,
    /// Expected VM version for VM-subject commands. Volume-subject commands
    /// must carry `None` and bind their source generation in the command
    /// itself (`source_generation`).
    pub expected_vm_version: Option<ResourceVersion>,
    pub metadata: OperationRequestMetadata,
    pub command: MutationCommand,
}

/// #368 C1 requeue submission: re-drive the create of a VM whose latest
/// journaled create operation terminally failed. Owned form of the store's
/// `RequeueCreateRequest` (crosses the authority actor's thread boundary).
///
/// Unlike [`SubmitMutation`] this carries no command and no desired state:
/// the create request envelope is re-derived inside the store transaction
/// from the live `vms` row (CAS'd at `expected_vm_version`), so the
/// existing create effector re-executes it residue-idempotently. The
/// failed original stays terminal — the requeue inserts a NEW CreateVm
/// operation under a fresh idempotency key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequeueCreateSubmission {
    pub vm_id: VmId,
    pub expected_vm_version: ResourceVersion,
    pub operation_id: OperationId,
    pub idempotency_scope: String,
    pub idempotency_key: IdempotencyKey,
    pub metadata: OperationRequestMetadata,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartDisposition {
    Ready,
    InspectRequired,
    Terminal,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RestartOperation {
    pub entry: OperationJournalEntry,
    pub disposition: RestartDisposition,
    pub recovery_assessment: Option<RecoveryAssessmentRecord>,
    pub rearmed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MigrationStatus {
    pub record: MigrationRecord,
    pub entry: OperationJournalEntry,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MigrationInspection {
    pub status: MigrationStatus,
    pub cancellations: Vec<MigrationCancellation>,
    pub start_fence: Option<MigrationStartFence>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RecoveryAssessment {
    pub expected_assessment_revision: u64,
    pub classification: RecoveryClassification,
    pub disposition: RecoveryDisposition,
    pub evidence: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClaimResult {
    Acquired(OperationJournalEntry),
    Replay(OperationJournalEntry),
    /// Terminally refused by a claim-time fence: the operation is ALREADY
    /// terminal (Failed) in the journal when this is returned and MUST NOT
    /// be executed against any provider (#368 C1 create-vs-tombstone
    /// fence). Not ambiguous, not quarantine-worthy.
    Refused(OperationJournalEntry),
}

impl ClaimResult {
    pub fn entry(&self) -> &OperationJournalEntry {
        match self {
            Self::Acquired(entry) | Self::Replay(entry) | Self::Refused(entry) => entry,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionDisposition {
    Applied,
    Replay,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompletionResult {
    pub disposition: CompletionDisposition,
    pub entry: OperationJournalEntry,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TerminalOutcome {
    Succeeded(Option<serde_json::Value>),
    Failed(serde_json::Value),
    Unsupported(serde_json::Value),
}

#[derive(Debug, Error)]
pub enum OperationServiceError {
    #[error("invalid mutation: {0}")]
    Invalid(String),
    #[error("unsupported mutation feature: {0}")]
    Unsupported(&'static str),
    #[error(transparent)]
    Store(#[from] cellhv_core_store::StoreError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("migration refused: {code} — {reason}")]
    Refused { code: String, reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    Invalid,
    Unsupported,
    NotFound,
    Conflict,
    Precondition,
    Internal,
}

impl OperationServiceError {
    /// True when the refusal is the journal's generation fence (#801):
    /// the offered intent is older than the highest generation already
    /// accepted for the same resource. Deterministic for that intent, so
    /// the agent tags the RPC status with
    /// `chv_common::STALE_GENERATION_REFUSAL` and the control plane
    /// terminalises it instead of retrying.
    pub fn is_stale_generation(&self) -> bool {
        matches!(
            self,
            Self::Store(cellhv_core_store::StoreError::StaleGeneration { .. })
        )
    }

    pub fn class(&self) -> ErrorClass {
        match self {
            Self::Invalid(_) => ErrorClass::Invalid,
            Self::Unsupported(_) => ErrorClass::Unsupported,
            Self::Store(cellhv_core_store::StoreError::NotFound { .. }) => ErrorClass::NotFound,
            Self::Store(
                cellhv_core_store::StoreError::Conflict { .. }
                | cellhv_core_store::StoreError::IdempotencyConflict { .. },
            ) => ErrorClass::Conflict,
            Self::Store(
                cellhv_core_store::StoreError::StaleVersion { .. }
                | cellhv_core_store::StoreError::StaleGeneration { .. },
            ) => ErrorClass::Precondition,
            Self::Refused { .. } => ErrorClass::Precondition,
            Self::Store(_) | Self::Json(_) => ErrorClass::Internal,
        }
    }
}

pub type Result<T> = std::result::Result<T, OperationServiceError>;

/// Preserve a typed migration refusal code carried in a store domain error.
///
/// The store remains independently callable and reports deterministic
/// migration refusals as `InvalidDomain("<CODE>: <reason>")`; the operations
/// facade restores the structured `Refused` contract shape so callers never
/// have to parse free-form error text.
const STORE_MIGRATION_REFUSAL_CODES: &[&str] = &[
    "MIGRATION_PAUSE_FIRST_UNSUPPORTED",
    "MIGRATION_NETWORK_UNISOLATED",
    "MIGRATION_PRECONDITION_FAILED",
    "RESIZE_ATTACHED_VM_REQUIRED",
    "RESIZE_ATTACHED_VM_MISMATCH",
    "RESIZE_ATTACHMENT_AMBIGUOUS",
    "RESIZE_VM_NOT_FOUND",
    "RESIZE_VM_NOT_STOPPED",
    "RESIZE_VM_NOT_RUNNING",
    "RESIZE_ATTACHMENT_ID_REQUIRED",
    "RESIZE_ATTACHMENT_ID_MISMATCH",
    "RESIZE_ONLINE_FIELDS_INVALID",
    "RESIZE_VM_STATE_UNOBSERVED",
    "RESIZE_OPERATION_CONFLICT",
    "ATTACH_ONLINE_FIELDS_INVALID",
    "ATTACH_VOLUME_ATTACHED",
    "ATTACH_VM_NOT_FOUND",
    "ATTACH_VM_NOT_RUNNING",
    "ATTACH_VM_STATE_UNOBSERVED",
    "ATTACH_ATTACHMENT_CONFLICT",
    "ATTACH_LEGACY_ID_FORBIDDEN",
    "INJECT_NMI_VM_NOT_FOUND",
    "INJECT_NMI_VM_STATE_UNOBSERVED",
    "INJECT_NMI_VM_NOT_RUNNING",
    "ISO_MEDIA_VM_NOT_STOPPED",
    "ISO_MEDIA_VM_STATE_UNOBSERVED",
    "ISO_MEDIA_DETACH_REFERENCED_BY_BOOT_ORDER",
    "STORAGE_DETACH_REFERENCED_BY_BOOT_ORDER",
    "BOOT_ORDER_VM_NOT_STOPPED",
    "BOOT_ORDER_VM_STATE_UNOBSERVED",
    "BOOT_ORDER_DIRECT_KERNEL_UNSUPPORTED",
    "MIGRATION_UNSUPPORTED_LOCAL_STORAGE",
    "MIGRATION_UNSUPPORTED_QCOW2",
    "MIGRATION_VOLUME_READ_ONLY",
    "MIGRATION_DISK_BUFFERED_IO",
    "MIGRATION_DEST_PATH_MISMATCH",
    "MIGRATION_SEED_LOCAL",
    "MIGRATION_MEMORY_NOT_SHARED",
    "MIGRATION_UNSUPPORTED_NETWORK",
    "MIGRATION_DEST_CONFLICT",
    "MIGRATION_IN_PROGRESS",
    "MIGRATION_VM_UNHEALTHY",
    "MIGRATION_TLS_UNSUPPORTED",
    "MIGRATION_TLS_MATERIAL_MISSING",
    "MIGRATION_TLS_MATERIAL_INVALID",
    "MIGRATION_TLS_MATERIAL_EXPIRED",
    "MIGRATION_TLS_TRUST_MISMATCH",
    "HUGE_PAGE_INVENTORY_UNAVAILABLE",
    "HUGE_PAGE_SIZE_UNSUPPORTED",
    "HUGE_PAGE_CAPACITY_EXHAUSTED",
    "HUGE_PAGE_UPDATE_REQUIRES_STOPPED",
    "MIGRATION_HUGE_PAGE_UNSUPPORTED",
    "MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE",
    "MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED",
    "MIGRATION_HUGE_PAGE_POLICY_MISMATCH",
    "LIVE_COMPUTE_UPDATE_UNRESOLVED_PROGRESS",
    "LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN",
];

fn map_migration_store_error(error: cellhv_core_store::StoreError) -> OperationServiceError {
    match error {
        cellhv_core_store::StoreError::InvalidDomain(message) => {
            if let Some((code, reason)) = message.split_once(':') {
                let code = code.trim();
                let reason = reason.trim_start();
                if STORE_MIGRATION_REFUSAL_CODES.contains(&code) {
                    return OperationServiceError::Refused {
                        code: code.to_owned(),
                        reason: reason.to_owned(),
                    };
                }
            }
            OperationServiceError::Store(cellhv_core_store::StoreError::InvalidDomain(message))
        }
        other => OperationServiceError::Store(other),
    }
}

fn map_migration_definition_error(error: cellhv_core_types::ChvError) -> OperationServiceError {
    match error {
        cellhv_core_types::ChvError::Precondition { code, reason } => {
            OperationServiceError::Refused { code, reason }
        }
        other => OperationServiceError::Invalid(other.to_string()),
    }
}

fn map_definition_error(error: cellhv_core_types::ChvError) -> OperationServiceError {
    match error {
        cellhv_core_types::ChvError::Precondition { code, reason } => {
            OperationServiceError::Refused { code, reason }
        }
        other => OperationServiceError::Invalid(other.to_string()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyMigrationState {
    pub source: String,
    pub checksum: String,
    pub cutover: bool,
}

pub use cellhv_core_store::MigrationAcceptance as CancelMigrationAcceptance;
pub use cellhv_core_store::{
    VmCoreStateObservation, VmCoreStateStagingProvenance, VmCoreStateStatus,
};

pub struct OperationService {
    store: CoreStore,
    hugepage_probe: Option<HugePageProbeProvider>,
    hugepage_admission_lock: Arc<Mutex<()>>,
    /// #1204 B4.1 internal process-local support report. Default false so
    /// tests/fakes fail closed; production composition that carries
    /// reservation-aware spec/adapter/runtime/CH payload opts in explicitly.
    /// Never serialized into `HostCapabilities` or native API responses.
    compute_reservation_support: bool,
    /// #1204 B4.2 internal default-false live-compute gate and support proof
    /// at Core admission. Never serialized into `HostCapabilities` or API
    /// responses and never advertised as a capability token.
    live_compute_update_support: bool,
}

impl OperationService {
    pub fn has_any_migration_state(&self) -> Result<bool> {
        Ok(self.store.has_any_migration_state()?)
    }

    /// Whether migration state exists from any source other than `source`
    /// (see [`CoreStore::has_migration_state_other_than`]).
    pub fn has_migration_state_other_than(&self, source: &str) -> Result<bool> {
        Ok(self.store.has_migration_state_other_than(source)?)
    }

    /// Creates an empty authority exclusively for a validated legacy import.
    /// Staged and published atomically (`create_new_staged`): a crash during
    /// bootstrap must leave the final path absent, not a scrap the next boot
    /// cannot open (the R2 review caught that the previous in-place
    /// `create_new` made the interrupted-bootstrap state unrecoverable from
    /// `StartupTransaction::activate`, which routes existing files to
    /// `open_existing`).
    pub fn create_migration_target(path: &Path) -> Result<Self> {
        Ok(Self::new(CoreStore::create_new_staged(path)?))
    }

    pub fn create_new(path: &Path, host: &cellhv_core_types::HostIdentity) -> Result<Self> {
        let store = CoreStore::create_new_with_host(
            path,
            host,
            &cellhv_core_types::HostCapabilities::default(),
        )?;
        Ok(Self::new(store))
    }

    pub fn open_existing(path: &Path) -> Result<Self> {
        Ok(Self::new(CoreStore::open_existing(path)?))
    }

    /// Open a READ-ONLY service handle onto an existing store (#356 N5).
    ///
    /// For durable observers of a store another process owns and writes
    /// (the agent's last-detach network-usage lookup): same validation as
    /// [`CoreStore::open_read_only`] — the retained connection stays
    /// read-only, never initializes a foreign file, and never migrates.
    /// The facade stays the single legal surface onto the store (the
    /// architecture guard allows only this crate to depend on it).
    pub fn open_read_only(path: &Path) -> Result<Self> {
        Ok(Self::new(CoreStore::open_read_only(path)?))
    }

    pub fn new(store: CoreStore) -> Self {
        Self {
            store,
            hugepage_probe: None,
            hugepage_admission_lock: Arc::new(Mutex::new(())),
            compute_reservation_support: false,
            live_compute_update_support: false,
        }
    }

    /// Install the node's live host hugepage probe provider (#1256 slice 2).
    /// Must be called before the authority actor starts accepting mutations.
    pub fn set_hugepage_probe_provider(&mut self, provider: HugePageProbeProvider) {
        self.hugepage_probe = Some(provider);
    }

    pub fn has_hugepage_probe_provider(&self) -> bool {
        self.hugepage_probe.is_some()
    }

    /// Install the #1204 B4.1 internal process-local compute-reservation
    /// support report. Must be called before the authority starts accepting
    /// mutations; default false fails closed.
    pub fn set_compute_reservation_support(&mut self, supported: bool) {
        self.compute_reservation_support = supported;
    }

    pub fn compute_reservation_support(&self) -> bool {
        self.compute_reservation_support
    }

    /// Install the #1204 B4.2 internal process-local live-compute gate/support
    /// proof. Default false fails closed; production/support advertisement is
    /// never changed by this setter.
    pub fn set_live_compute_update_support(&mut self, supported: bool) {
        self.live_compute_update_support = supported;
    }

    pub fn live_compute_update_support(&self) -> bool {
        self.live_compute_update_support
    }

    fn ensure_live_compute_support(&self) -> Result<()> {
        if !self.live_compute_update_support {
            return Err(OperationServiceError::Refused {
                code: cellhv_core_types::LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN.to_owned(),
                reason: "live compute update requires the default-off internal live-execution gate and proven runtime support"
                    .to_owned(),
            });
        }
        Ok(())
    }

    fn ensure_reservation_support(&self, definition: &VmDefinition) -> Result<()> {
        if definition.compute.has_reservation() && !self.compute_reservation_support {
            return Err(OperationServiceError::Refused {
                code: cellhv_core_types::COMPUTE_RESERVATION_SUPPORT_UNPROVEN.to_owned(),
                reason: "create-time compute reservation requires a proven reservation-capable agent/runtime composition"
                    .to_owned(),
            });
        }
        Ok(())
    }

    fn command_requires_hugepage_probe(
        &self,
        command: &MutationCommand,
        desired: Option<&VmDefinition>,
    ) -> bool {
        let definition_effective = |definition: &VmDefinition| {
            definition
                .hypervisor_tuning
                .as_ref()
                .is_some_and(|tuning| tuning.memory_hugepages == Some(true))
        };
        match command {
            MutationCommand::CreateVm { definition } => definition_effective(definition),
            MutationCommand::UpdateVm { definition } => definition_effective(definition),
            MutationCommand::StartVm { .. }
            | MutationCommand::RebootVm { .. }
            | MutationCommand::ResumeVm { .. } => desired.is_some_and(definition_effective),
            MutationCommand::RestoreSnapshot { vm_id, .. } => self
                .store
                .get_vm(vm_id)
                .map(|definition| definition_effective(&definition))
                .unwrap_or(false),
            MutationCommand::MigrateVm {
                vm_id,
                destination_vm_definition,
                ..
            } => match destination_vm_definition {
                Some(definition) => definition_effective(definition),
                None => self
                    .store
                    .get_vm(vm_id)
                    .map(|definition| definition_effective(&definition))
                    .unwrap_or(false),
            },
            _ => false,
        }
    }

    pub fn submit(&mut self, submission: SubmitMutation) -> Result<AcceptedOperation> {
        let vm_id = submission.command.vm_id().cloned();
        match self.submit_inner(submission)? {
            CancelMigrationAcceptance::Accepted(accepted) => Ok(accepted),
            CancelMigrationAcceptance::NotTracked => Err(OperationServiceError::Store(
                cellhv_core_store::StoreError::NotFound {
                    kind: "vm",
                    id: vm_id.map(|id| id.to_string()).unwrap_or_default(),
                },
            )),
        }
    }

    /// Submit a Core `CancelMigration` control while preserving the truthful
    /// no-side-effect `NotTracked` outcome for an absent destination target.
    pub fn submit_cancel_migration(
        &mut self,
        submission: SubmitMutation,
    ) -> Result<CancelMigrationAcceptance> {
        if !matches!(submission.command, MutationCommand::CancelMigration { .. }) {
            return Err(OperationServiceError::Invalid(
                "submit_cancel_migration requires a cancel_migration command".to_owned(),
            ));
        }
        self.submit_inner(submission)
    }

    fn submit_inner(&mut self, submission: SubmitMutation) -> Result<CancelMigrationAcceptance> {
        if submission.idempotency_scope.trim().is_empty() {
            return Err(OperationServiceError::Invalid(
                "idempotency scope must not be empty".to_owned(),
            ));
        }
        submission
            .metadata
            .validate()
            .map_err(OperationServiceError::Invalid)?;
        if submission
            .operation_id
            .as_str()
            .starts_with(LEGACY_OPERATION_ID_PREFIX)
            && submission.metadata.legacy_generation.is_none()
        {
            return Err(OperationServiceError::Invalid(
                "legacy-provenance operation requires a legacy generation".to_owned(),
            ));
        }
        let request = canonical_request(&submission.command, submission.expected_vm_version);
        let fingerprint = canonical_request_fingerprint(&request)?;
        // Exact replays are resolved before any command/live-state/fence
        // validation: the original acceptance is already durable and a
        // changed payload under the same key remains an idempotency conflict
        // even when the changed payload would otherwise be invalid.
        if let Some(replay) = self.store.resolve_idempotency(
            &submission.idempotency_scope,
            &submission.idempotency_key,
            &fingerprint,
            &request,
        )? {
            // ADR-053 O2a: a typed partial online resize is retried by the
            // same operation id only after the carrier/claim are revalidated.
            // Re-arm it to `accepted` so the executor runs the same journal
            // row again (the runtime retries just the device step).
            if replay.operation.kind == cellhv_core_types::OperationKind::ResizeVolume {
                if let Some(rearmed) = self.store.rearm_partial_resize_operation(
                    &replay.operation.id,
                    &submission.idempotency_scope,
                    &submission.idempotency_key,
                    &fingerprint,
                )? {
                    return Ok(CancelMigrationAcceptance::Accepted(rearmed));
                }
            }
            if replay.operation.kind == cellhv_core_types::OperationKind::UpdateVm {
                if let Some(rearmed) = self
                    .store
                    .rearm_partial_live_compute_update_operation_with_support(
                        &replay.operation.id,
                        &submission.idempotency_scope,
                        &submission.idempotency_key,
                        &fingerprint,
                        self.live_compute_update_support,
                    )
                    .map_err(map_migration_store_error)?
                {
                    return Ok(CancelMigrationAcceptance::Accepted(rearmed));
                }
            }
            return Ok(CancelMigrationAcceptance::Accepted(replay));
        }
        validate_submission_subject(&submission)?;
        validate_migration_operation_binding(&submission)?;
        let subject = submission.command.subject();
        let desired = self.desired_state(&submission)?;
        let _admission_guard = self
            .hugepage_admission_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let probe_snapshot =
            if self.command_requires_hugepage_probe(&submission.command, desired.as_ref()) {
                self.hugepage_probe.as_ref().map(|provider| provider())
            } else {
                None
            };
        let operation = Operation {
            id: submission.operation_id,
            kind: submission.command.kind(),
            subject,
            status: OperationStatus::Accepted,
            request_fingerprint: fingerprint,
            attempt_count: 0,
            max_attempts: DEFAULT_MAX_ATTEMPTS,
        };
        if let Some(migration) = migration_accept_for_command(&submission.command) {
            let active_vm_id = submission.command.vm_id().cloned();
            return self
                .store
                .accept_migration_operation_outcome_with_hugepage_admission(
                    &cellhv_core_store::AcceptMigration {
                        operation: &operation,
                        request: &request,
                        metadata: &submission.metadata,
                        idempotency_scope: &submission.idempotency_scope,
                        idempotency_key: &submission.idempotency_key,
                        expected_vm_version: submission.expected_vm_version,
                        migration,
                    },
                    probe_snapshot.as_ref(),
                )
                .map_err(|error| match error {
                    cellhv_core_store::StoreError::Conflict {
                        kind: "migration",
                        id,
                    } => OperationServiceError::Refused {
                        code: "MIGRATION_IN_PROGRESS".to_owned(),
                        reason: format!(
                            "vm {} already has active migration {id}",
                            active_vm_id
                                .as_ref()
                                .map(VmId::as_str)
                                .unwrap_or("<unknown>")
                        ),
                    },
                    other => map_migration_store_error(other),
                });
        }
        let accepted = self
            .store
            .accept_operation_with_hugepage_admission(
                &AcceptOperation {
                    operation: &operation,
                    request: &request,
                    desired_vm: desired.as_ref(),
                    metadata: &submission.metadata,
                    idempotency_scope: &submission.idempotency_scope,
                    idempotency_key: &submission.idempotency_key,
                    expected_vm_version: submission.expected_vm_version,
                },
                probe_snapshot.as_ref(),
            )
            .map_err(map_migration_store_error)?;
        Ok(CancelMigrationAcceptance::Accepted(accepted))
    }

    /// #1256 slice 2: materialization-time hugepage admission revalidation.
    /// The runtime holds the node-local materialization lock across this call
    /// and the VMM materialization effect; this method takes a fresh host
    /// probe and checks durable reservation/free-page invariants inside the
    /// Core store's `BEGIN IMMEDIATE` transaction.
    pub fn revalidate_hugepage_materialization(
        &mut self,
        vm_id: &VmId,
        operation_kind: OperationKind,
        evidence: HugePageMaterializationEvidence,
    ) -> Result<()> {
        let snapshot = self.hugepage_probe.as_ref().map(|provider| provider());
        self.store
            .revalidate_hugepage_materialization(vm_id, operation_kind, evidence, snapshot.as_ref())
            .map_err(map_migration_store_error)
    }

    /// Migration-specific status view: durable role record plus its bound
    /// operation journal entry. `None` when no record exists for the key.
    pub fn migration_status(
        &self,
        migration_id: &MigrationId,
        role: MigrationRole,
    ) -> Result<Option<MigrationStatus>> {
        let Some(record) = self.store.migration_record(migration_id, role)? else {
            return Ok(None);
        };
        let entry = self.store.operation_entry(&record.operation_id)?;
        Ok(Some(MigrationStatus { record, entry }))
    }

    /// Read-only Core VM state observation for CP migration preflight.
    pub fn observe_vm_core_state(
        &self,
        vm_id: &VmId,
    ) -> Result<cellhv_core_store::VmCoreStateObservation> {
        Ok(self.store.observe_vm_core_state(vm_id)?)
    }

    /// Read-only Core VM state observation scoped to one exact migration
    /// destination operation for clean staging tombstone provenance.
    pub fn observe_vm_core_state_for_migration(
        &self,
        vm_id: &VmId,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        role: MigrationRole,
    ) -> Result<cellhv_core_store::VmCoreStateObservation> {
        Ok(self.store.observe_vm_core_state_for_migration(
            vm_id,
            migration_id,
            operation_id,
            role,
        )?)
    }

    /// Read-only lookup of durable destination staging provenance for a
    /// Core-managed migration.
    pub fn migration_destination_staging(
        &self,
        migration_id: &MigrationId,
        vm_id: &VmId,
    ) -> Result<Option<MigrationDestinationStaging>> {
        Ok(self
            .store
            .migration_destination_staging(migration_id, vm_id)?)
    }

    /// Controlled pre-send tombstone cleanup of a staging-owned destination VM.
    pub(crate) fn cleanup_migration_destination_staging(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
    ) -> Result<MigrationRecord> {
        self.store
            .cleanup_migration_destination_staging(migration_id, operation_id)
            .map_err(map_migration_store_error)
    }

    pub fn migration_record(
        &self,
        migration_id: &MigrationId,
        role: MigrationRole,
    ) -> Result<Option<MigrationRecord>> {
        Ok(self.store.migration_record(migration_id, role)?)
    }

    pub fn migration_record_by_operation(
        &self,
        operation_id: &OperationId,
    ) -> Result<Option<MigrationRecord>> {
        Ok(self.store.migration_record_by_operation(operation_id)?)
    }

    pub fn active_migration_for_vm(&self, vm_id: &VmId) -> Result<Option<MigrationRecord>> {
        Ok(self.store.active_migration_for_vm(vm_id)?)
    }

    pub fn migration_records(&self) -> Result<Vec<MigrationRecord>> {
        Ok(self.store.list_migration_records()?)
    }

    pub fn source_migration_intent_for_vm(&self, vm_id: &VmId) -> Result<Option<MigrationRecord>> {
        Ok(self.store.source_migration_intent_for_vm(vm_id)?)
    }

    pub fn unresolved_source_migration_intent(&self, vm_id: &VmId) -> Result<bool> {
        Ok(self.store.unresolved_source_migration_intent(vm_id)?)
    }

    pub fn prepared_destination_migration_for_vm(
        &self,
        vm_id: &VmId,
    ) -> Result<Option<MigrationRecord>> {
        Ok(self.store.prepared_destination_migration_for_vm(vm_id)?)
    }

    pub fn migration_start_fence_for_vm(
        &self,
        vm_id: &VmId,
    ) -> Result<Option<MigrationStartFence>> {
        Ok(self.store.migration_start_fence_for_vm(vm_id)?)
    }

    pub fn migration_cancellation(
        &self,
        operation_id: &OperationId,
    ) -> Result<Option<MigrationCancellation>> {
        Ok(self.store.migration_cancellation(operation_id)?)
    }

    pub fn migration_cancellations_for_target(
        &self,
        target_operation_id: &OperationId,
    ) -> Result<Vec<MigrationCancellation>> {
        Ok(self
            .store
            .migration_cancellations_for_target(target_operation_id)?)
    }

    pub fn pending_migration_cancellation(
        &self,
        target_operation_id: &OperationId,
    ) -> Result<Option<MigrationCancellation>> {
        Ok(self
            .store
            .pending_migration_cancellation(target_operation_id)?)
    }

    pub fn migration_restart_classification(
        &self,
        migration_id: &MigrationId,
        role: MigrationRole,
    ) -> Result<Option<MigrationRestartClass>> {
        Ok(self
            .store
            .migration_record(migration_id, role)?
            .map(|record| record.restart_class()))
    }

    /// Operator inspection evidence: durable record, journal entry, pending
    /// cancellation markers, and the current start fence without assuming any
    /// source resume authority.
    pub fn inspect_migration(
        &self,
        migration_id: &MigrationId,
        role: MigrationRole,
    ) -> Result<Option<MigrationInspection>> {
        let Some(status) = self.migration_status(migration_id, role)? else {
            return Ok(None);
        };
        let cancellations = self
            .store
            .migration_cancellations_for_target(&status.record.operation_id)?;
        let start_fence = status.record.start_fence();
        Ok(Some(MigrationInspection {
            status,
            cancellations,
            start_fence,
        }))
    }

    pub fn consume_migration_cancellation(
        &mut self,
        operation_id: &OperationId,
        target_operation_id: &OperationId,
        outcome: MigrationCancellationOutcome,
    ) -> Result<MigrationCancellation> {
        self.store
            .consume_migration_cancellation(operation_id, target_operation_id, outcome)
            .map_err(map_migration_store_error)
    }

    pub(crate) fn record_migration_source_intent(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        attempt_token: Option<&AttemptToken>,
    ) -> Result<MigrationRecord> {
        Ok(self.store.record_migration_source_intent(
            migration_id,
            operation_id,
            attempt_token.map(AttemptToken::as_str),
        )?)
    }

    pub(crate) fn record_migration_send_invoked(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        attempt_token: Option<&AttemptToken>,
    ) -> Result<MigrationRecord> {
        Ok(self.store.record_migration_send_invoked(
            migration_id,
            operation_id,
            attempt_token.map(AttemptToken::as_str),
        )?)
    }

    pub(crate) fn record_migration_source_resumed(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
    ) -> Result<MigrationRecord> {
        Ok(self
            .store
            .record_migration_source_resumed(migration_id, operation_id)?)
    }

    pub(crate) fn record_migration_timeout_canceled(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
    ) -> Result<MigrationRecord> {
        Ok(self
            .store
            .record_migration_timeout_canceled(migration_id, operation_id)?)
    }

    pub(crate) fn record_migration_tls_handshake_failed(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
    ) -> Result<MigrationRecord> {
        Ok(self
            .store
            .record_migration_tls_handshake_failed(migration_id, operation_id)?)
    }

    pub(crate) fn clear_migration_source_intent_pre_send(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        reason: &str,
    ) -> Result<MigrationRecord> {
        Ok(self
            .store
            .clear_migration_source_intent_pre_send(migration_id, operation_id, reason)?)
    }

    pub(crate) fn record_migration_standby_preparing(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        attempt_token: Option<&AttemptToken>,
    ) -> Result<MigrationRecord> {
        Ok(self.store.record_migration_standby_preparing(
            migration_id,
            operation_id,
            attempt_token.map(AttemptToken::as_str),
        )?)
    }

    pub(crate) fn record_migration_receiver_ready(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        attempt_token: Option<&AttemptToken>,
    ) -> Result<MigrationRecord> {
        Ok(self.store.record_migration_receiver_ready(
            migration_id,
            operation_id,
            attempt_token.map(AttemptToken::as_str),
        )?)
    }

    pub(crate) fn record_migration_receive_started(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        attempt_token: Option<&AttemptToken>,
    ) -> Result<MigrationRecord> {
        Ok(self.store.record_migration_receive_started(
            migration_id,
            operation_id,
            attempt_token.map(AttemptToken::as_str),
        )?)
    }

    pub(crate) fn record_migration_receive_completed(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        attempt_token: Option<&AttemptToken>,
    ) -> Result<MigrationRecord> {
        Ok(self.store.record_migration_receive_completed(
            migration_id,
            operation_id,
            attempt_token.map(AttemptToken::as_str),
        )?)
    }

    pub(crate) fn record_migration_cutover_observed(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        attempt_token: Option<&AttemptToken>,
    ) -> Result<MigrationRecord> {
        Ok(self.store.record_migration_cutover_observed(
            migration_id,
            operation_id,
            attempt_token.map(AttemptToken::as_str),
        )?)
    }

    pub(crate) fn record_migration_activation_observed(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        attempt_token: Option<&AttemptToken>,
    ) -> Result<MigrationRecord> {
        Ok(self.store.record_migration_activation_observed(
            migration_id,
            operation_id,
            attempt_token.map(AttemptToken::as_str),
        )?)
    }

    pub(crate) fn record_migration_activated(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        attempt_token: Option<&AttemptToken>,
    ) -> Result<MigrationRecord> {
        Ok(self.store.record_migration_activated(
            migration_id,
            operation_id,
            attempt_token.map(AttemptToken::as_str),
        )?)
    }

    pub(crate) fn record_migration_source_completed(
        &mut self,
        migration_id: &MigrationId,
        operation_id: &OperationId,
        attempt_token: Option<&AttemptToken>,
    ) -> Result<MigrationRecord> {
        Ok(self.store.record_migration_source_completed(
            migration_id,
            operation_id,
            attempt_token.map(AttemptToken::as_str),
        )?)
    }

    pub(crate) fn record_migration_refused(
        &mut self,
        migration_id: &MigrationId,
        role: MigrationRole,
        operation_id: &OperationId,
        code: &str,
        reason: &str,
    ) -> Result<MigrationRecord> {
        Ok(self
            .store
            .record_migration_refused(migration_id, role, operation_id, code, reason)?)
    }

    pub(crate) fn record_migration_rolled_back(
        &mut self,
        migration_id: &MigrationId,
        role: MigrationRole,
        operation_id: &OperationId,
        reason: &str,
    ) -> Result<MigrationRecord> {
        Ok(self
            .store
            .record_migration_rolled_back(migration_id, role, operation_id, reason)?)
    }

    pub(crate) fn record_migration_cleanup_pending(
        &mut self,
        migration_id: &MigrationId,
        role: MigrationRole,
        operation_id: &OperationId,
        code: &str,
        reason: &str,
    ) -> Result<MigrationRecord> {
        Ok(self.store.record_migration_cleanup_pending(
            migration_id,
            role,
            operation_id,
            code,
            reason,
        )?)
    }

    pub(crate) fn record_migration_needs_attention(
        &mut self,
        migration_id: &MigrationId,
        role: MigrationRole,
        operation_id: &OperationId,
        code: Option<&str>,
        reason: &str,
    ) -> Result<MigrationRecord> {
        Ok(self.store.record_migration_needs_attention(
            migration_id,
            role,
            operation_id,
            code,
            reason,
        )?)
    }

    pub(crate) fn resolve_migration_needs_attention(
        &mut self,
        migration_id: &MigrationId,
        role: MigrationRole,
        operation_id: &OperationId,
        completed: bool,
        note: &str,
    ) -> Result<MigrationRecord> {
        Ok(self.store.resolve_migration_needs_attention(
            migration_id,
            role,
            operation_id,
            completed,
            note,
        )?)
    }

    pub(crate) fn resolve_migration_needs_attention_forward_complete(
        &mut self,
        migration_id: &MigrationId,
        role: MigrationRole,
        operation_id: &OperationId,
        note: &str,
    ) -> Result<MigrationRecord> {
        Ok(self
            .store
            .resolve_migration_needs_attention_forward_complete(
                migration_id,
                role,
                operation_id,
                note,
            )?)
    }

    pub(crate) fn finalize_migration_needs_attention_pre_send(
        &mut self,
        migration_id: &MigrationId,
        role: MigrationRole,
        operation_id: &OperationId,
        terminal_phase: MigrationPhase,
        note: &str,
    ) -> Result<MigrationRecord> {
        Ok(self.store.finalize_migration_needs_attention_pre_send(
            migration_id,
            role,
            operation_id,
            terminal_phase,
            note,
        )?)
    }

    pub fn operation(&self, id: &OperationId) -> Result<OperationJournalEntry> {
        Ok(self.store.operation_entry(id)?)
    }

    /// #368 C1: re-drive a terminally failed create (see
    /// [`RequeueCreateSubmission`]). All refusal checks (live row, version
    /// CAS, no incomplete create, latest create terminally failed) run
    /// inside the store transaction; the attempt bound is the same
    /// `DEFAULT_MAX_ATTEMPTS` every submitted mutation uses.
    pub fn requeue_failed_create(
        &mut self,
        submission: RequeueCreateSubmission,
    ) -> Result<AcceptedOperation> {
        if submission.idempotency_scope.trim().is_empty() {
            return Err(OperationServiceError::Invalid(
                "idempotency scope must not be empty".to_owned(),
            ));
        }
        Ok(self
            .store
            .requeue_failed_create(&cellhv_core_store::RequeueCreateRequest {
                vm_id: &submission.vm_id,
                expected_vm_version: submission.expected_vm_version,
                operation_id: &submission.operation_id,
                max_attempts: DEFAULT_MAX_ATTEMPTS,
                metadata: &submission.metadata,
                idempotency_scope: &submission.idempotency_scope,
                idempotency_key: &submission.idempotency_key,
            })?)
    }

    /// Latest CreateVm operation state for one VM (journal-derived; `None`
    /// when the VM has no journaled create). Read-only; backs the agent's
    /// create-vs-redrive dispatch routing and P1 failed-create reporting.
    pub fn latest_create_state(&self, vm_id: &VmId) -> Result<Option<LatestCreateState>> {
        Ok(self.store.latest_create_state(vm_id)?)
    }

    /// Latest CreateVm operation state for every live VM, ordered by vm id.
    pub fn latest_create_states(&self) -> Result<Vec<(VmId, Option<LatestCreateState>)>> {
        Ok(self.store.latest_create_states()?)
    }

    pub fn persist_observed_vm_state(
        &mut self,
        vm_id: &VmId,
        observed: cellhv_core_types::ObservedPowerState,
    ) -> Result<()> {
        self.store
            .persist_observed_vm_state(vm_id, observed)
            .map_err(OperationServiceError::Store)
    }

    pub fn host(&self) -> Result<HostRecord> {
        Ok(self.store.host()?)
    }

    /// [`Self::host`] for authorities that may legitimately not have a host
    /// row yet: a pristine migration target (a crash between the staged
    /// publish and the import transaction) has schema but no identity, and
    /// its recovery path re-imports. Returns `Ok(None)` only for a missing
    /// host row; every other store error propagates.
    pub fn host_optional(&self) -> Result<Option<HostRecord>> {
        match self.store.host() {
            Ok(record) => Ok(Some(record)),
            Err(cellhv_core_store::StoreError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub fn vms(&self) -> Result<Vec<VmDefinition>> {
        Ok(self.store.list_vms()?)
    }

    /// Live VMs to project into the compatibility NodeCache at startup. Omits
    /// VMs durably completed as migration sources at their exact current row
    /// version; [`Self::vms`] remains the full authority-known set.
    pub fn vms_for_projection(&self) -> Result<Vec<VmDefinition>> {
        Ok(self.store.list_vms_for_projection()?)
    }

    /// Durable per-VM lifecycle generations from the operation journal.
    pub fn projection_generations(&self) -> Result<std::collections::BTreeMap<String, u64>> {
        Ok(self.store.list_projection_generations()?)
    }

    /// Ids of VM rows retained as delete tombstones (#792/#974). Their runtime
    /// directories and volume backing are retained by design and must not be
    /// treated as projection-less startup orphans (#1070).
    pub fn retained_deleted_vm_ids(&self) -> Result<Vec<String>> {
        Ok(self.store.list_retained_deleted_vm_ids()?)
    }

    pub fn operations(&self) -> Result<Vec<OperationJournalEntry>> {
        Ok(self.store.list_operations(MAX_LISTED_OPERATIONS)?)
    }

    /// Whether any non-terminal (`accepted`/`running`) journal operation
    /// targets this VM (#1070). Unlike [`Self::operations`], not limited to the
    /// newest listing window, so startup retirement cannot miss an old
    /// in-flight create.
    pub fn has_non_terminal_vm_operation(&self, vm_id: &str) -> Result<bool> {
        Ok(self.store.has_non_terminal_vm_operation(vm_id)?)
    }

    pub fn events_after(&self, sequence: u64, limit: u32) -> Result<Vec<OperationEvent>> {
        Ok(self.store.list_events_after(sequence, limit)?)
    }

    /// Durably append one operation-scoped event (idempotent by event id).
    pub fn append_operation_event(
        &mut self,
        operation_id: &OperationId,
        event_id: &str,
        kind: &str,
        payload: serde_json::Value,
    ) -> Result<OperationEvent> {
        Ok(self
            .store
            .append_operation_event(operation_id, event_id, kind, payload)?)
    }

    /// List durable events for one operation in sequence order.
    pub fn list_operation_events(&self, operation_id: &OperationId) -> Result<Vec<OperationEvent>> {
        Ok(self.store.list_operation_events(operation_id)?)
    }

    /// Durably claims the next bounded attempt before any external side effect.
    pub(crate) fn claim_attempt(
        &mut self,
        id: &OperationId,
        attempt_token: &AttemptToken,
    ) -> Result<ClaimResult> {
        let claimed = self.store.claim_operation(id, attempt_token.as_str())?;
        Ok(match claimed.disposition {
            cellhv_core_store::ClaimDisposition::Acquired => ClaimResult::Acquired(claimed.entry),
            cellhv_core_store::ClaimDisposition::Replay => ClaimResult::Replay(claimed.entry),
            cellhv_core_store::ClaimDisposition::Refused => ClaimResult::Refused(claimed.entry),
        })
    }

    /// Durably records one terminal outcome and its correlated event.
    pub(crate) fn finish(
        &mut self,
        id: &OperationId,
        attempt_token: &AttemptToken,
        outcome: TerminalOutcome,
    ) -> Result<CompletionResult> {
        let (status, result, error) = match &outcome {
            TerminalOutcome::Succeeded(result) => {
                (OperationStatus::Succeeded, result.as_ref(), None)
            }
            TerminalOutcome::Failed(error) => (OperationStatus::Failed, None, Some(error)),
            TerminalOutcome::Unsupported(error) => {
                (OperationStatus::Unsupported, None, Some(error))
            }
        };
        let completed = self.store.persist_terminal_operation(
            id,
            attempt_token.as_str(),
            status,
            result,
            error,
        )?;
        Ok(CompletionResult {
            disposition: match completed.disposition {
                cellhv_core_store::CompletionDisposition::Applied => CompletionDisposition::Applied,
                cellhv_core_store::CompletionDisposition::Replay => CompletionDisposition::Replay,
            },
            entry: completed.entry,
        })
    }

    pub(crate) fn restart_operations(&self) -> Result<Vec<RestartOperation>> {
        let mut operations = Vec::new();
        for record in self.store.list_incomplete_execution_operations()? {
            let operation_id = record.entry.operation.id.clone();
            let recovery_assessment = self.store.latest_recovery_assessment(&operation_id)?;
            let rearmed = self.store.operation_has_rearm_event(&operation_id)?;
            // E04 defines the subject/kind-aware restart policy. Volume
            // snapshot/clone execute in the runtime, but there is still no
            // durable "paused for snapshot" marker producer; a running
            // operation after a crash remains in-doubt and is never retried
            // blindly. A future executor passes the paused marker here to
            // select the best-effort resume-then-inspect arm (deferred with
            // the E04 M4 tracking item).
            let disposition = match record
                .entry
                .operation
                .restart_policy(recovery_assessment.is_some(), false)
            {
                cellhv_core_types::OperationRestartPolicy::Ready => RestartDisposition::Ready,
                cellhv_core_types::OperationRestartPolicy::InFlight => continue,
                cellhv_core_types::OperationRestartPolicy::InspectRequired
                | cellhv_core_types::OperationRestartPolicy::ResumePausedVmSnapshotThenInspect => {
                    RestartDisposition::InspectRequired
                }
                cellhv_core_types::OperationRestartPolicy::Terminal => RestartDisposition::Terminal,
            };
            operations.push(RestartOperation {
                disposition,
                entry: record.entry,
                recovery_assessment,
                rearmed,
            });
        }
        Ok(operations)
    }

    /// Durably marks every operation still `running` at process start as
    /// restart-interrupted — the `InspectRequired` marker.
    ///
    /// Composition must call this exactly once, before the executor starts
    /// claiming: afterwards, `running` + marker means stuck
    /// (`InspectRequired`), `running` without marker means in flight in this
    /// process. Idempotent across crash-loop restarts.
    pub fn classify_restart_interrupted_operations(&mut self) -> Result<Vec<OperationId>> {
        let evidence = serde_json::json!({"source": "restart-classification"});
        Ok(self
            .store
            .classify_running_operations_interrupted(&evidence)?)
    }

    /// Durably marks one operation abandoned by this process's executor
    /// (claimed, execution failed ambiguously, deliberately left `running`).
    /// Makes the operation `InspectRequired` immediately; no-op when the
    /// operation is no longer `running`.
    pub fn mark_operation_abandoned(&mut self, id: &OperationId, code: &str) -> Result<bool> {
        Ok(self.store.mark_operation_abandoned(id, code)?)
    }

    /// Resolves one restart-interrupted (`InspectRequired`) operation after
    /// explicit operator inspection: terminal-persists the operation and
    /// records the resolution as recovery evidence.
    ///
    /// Destructive-recovery capability: the store fails closed unless the
    /// operation still carries the restart-interruption marker and its stored
    /// attempt token fences the transition. `succeeded` selects the terminal
    /// outcome (`Succeeded` when the operator verified the provider effect
    /// happened or is acceptable; `Failed` otherwise); `note` is recorded as
    /// resolution evidence.
    pub fn resolve_inspect_required(
        &mut self,
        id: &OperationId,
        succeeded: bool,
        note: &str,
    ) -> Result<CompletionResult> {
        let evidence = serde_json::json!({"source": "operator-resolution", "note": note});
        let status = if succeeded {
            OperationStatus::Succeeded
        } else {
            OperationStatus::Failed
        };
        let payload = if succeeded {
            None
        } else {
            Some(serde_json::json!({"code": "OPERATOR_RESOLUTION", "note": note}))
        };
        let completed = self
            .store
            .resolve_interrupted_operation(id, status, payload.as_ref(), &evidence)
            .map_err(map_migration_store_error)?;
        Ok(CompletionResult {
            disposition: match completed.disposition {
                cellhv_core_store::CompletionDisposition::Applied => CompletionDisposition::Applied,
                cellhv_core_store::CompletionDisposition::Replay => CompletionDisposition::Replay,
            },
            entry: completed.entry,
        })
    }

    #[allow(dead_code)] // Compiler-inaccessible outside this production-unwired crate.
    pub(crate) fn record_recovery_assessment(
        &mut self,
        id: &OperationId,
        attempt_token: &AttemptToken,
        assessment: RecoveryAssessment,
    ) -> Result<cellhv_core_store::RecordedRecoveryAssessment> {
        Ok(self.store.record_recovery_assessment(
            id,
            attempt_token.as_str(),
            assessment.expected_assessment_revision,
            assessment.classification,
            assessment.disposition,
            &assessment.evidence,
        )?)
    }

    pub fn vm(&self, id: &VmId) -> Result<VmDefinition> {
        Ok(self.store.get_vm(id)?)
    }

    pub fn import_legacy_snapshot(
        &mut self,
        source: &str,
        source_checksum: &str,
        host: &cellhv_core_types::HostIdentity,
        definitions: &[VmDefinition],
    ) -> Result<MigrationDisposition> {
        Ok(self.store.import_legacy_snapshot(
            source,
            source_checksum,
            host,
            &cellhv_core_types::HostCapabilities::default(),
            definitions,
        )?)
    }

    pub fn cutover_legacy_snapshot(
        &mut self,
        source: &str,
        checksum: &str,
    ) -> Result<MigrationDisposition> {
        Ok(self.store.cutover_legacy_snapshot(source, checksum)?)
    }

    pub fn legacy_migration_state(&self, source: &str) -> Result<Option<LegacyMigrationState>> {
        Ok(self
            .store
            .legacy_migration_state(source)?
            .map(|state| LegacyMigrationState {
                source: state.source,
                checksum: state.checksum,
                cutover: state.cutover,
            }))
    }

    pub fn is_pristine_migration_target(&self) -> Result<bool> {
        Ok(self.store.is_pristine_migration_target()?)
    }

    fn desired_state(&self, submission: &SubmitMutation) -> Result<Option<VmDefinition>> {
        if matches!(submission.command.subject(), OperationSubject::Volume(_)) {
            validate_volume_command(&submission.command, submission.operation_id.as_str())?;
            if let MutationCommand::ResizeVolume {
                volume_id,
                attached_vm_id,
                attachment_id,
                online,
                ..
            } = &submission.command
            {
                self.store
                    .validate_volume_resize_attachment_binding(
                        volume_id.as_str(),
                        attached_vm_id.as_ref().map(VmId::as_str),
                        attachment_id.as_deref(),
                        *online,
                    )
                    .map_err(map_migration_store_error)?;
            }
            return Ok(None);
        }
        let expected = submission.expected_vm_version.ok_or_else(|| {
            OperationServiceError::Invalid(
                "VM operations require an expected VM resource version".to_owned(),
            )
        })?;
        match &submission.command {
            MutationCommand::CreateVm { definition } => {
                definition.validate().map_err(map_definition_error)?;
                self.ensure_reservation_support(definition)?;
                if expected.get() != 1 || definition.resource_version != expected {
                    return Err(OperationServiceError::Invalid(
                        "create definition and expected resource version must both be one"
                            .to_owned(),
                    ));
                }
                if definition.observed_power_state != ObservedPowerState::Unknown {
                    return Err(OperationServiceError::Invalid(
                        "create definition observed power state must be unknown".to_owned(),
                    ));
                }
                Ok(Some(definition.clone()))
            }
            MutationCommand::UpdateVm { definition } => {
                let current = self.store.get_vm(&definition.id)?;
                if definition.resource_version != expected_next(expected)? {
                    return Err(OperationServiceError::Invalid(
                        "update definition must carry expected resource version + 1".to_owned(),
                    ));
                }
                if definition.observed_power_state != current.observed_power_state {
                    return Err(OperationServiceError::Invalid(
                        "mutations cannot set observed power state".to_owned(),
                    ));
                }
                if definition.requested_power_state != current.requested_power_state {
                    return Err(OperationServiceError::Invalid(
                        "use a power action to change requested power state".to_owned(),
                    ));
                }
                // Fail closed before journaling on a stale expected version.
                // The store CAS remains authoritative under its transaction,
                // but checking here keeps the failure class stable and stops
                // a stale update from being compared against a newer
                // definition's immutable fields.
                if current.resource_version != expected {
                    return Err(OperationServiceError::Store(
                        cellhv_core_store::StoreError::StaleVersion {
                            kind: "vm",
                            id: definition.id.to_string(),
                            expected: expected.get(),
                            actual: current.resource_version.get(),
                        },
                    ));
                }
                let compute_changed = definition.compute != current.compute;
                // Same-desired/no-op or conflicting updates cannot bypass
                // unresolved durable live-compute progress. Refuse typed,
                // naming the unresolved operation id, before journaling.
                if let Some(unresolved_operation) = self
                    .store
                    .unresolved_live_compute_update_operation_for_vm(definition.id.as_str())?
                {
                    return Err(OperationServiceError::Refused {
                        code: cellhv_core_types::LIVE_COMPUTE_UPDATE_UNRESOLVED_PROGRESS
                            .to_owned(),
                        reason: format!(
                            "vm {} has unresolved update/live-compute progress from operation {}; inspect or resolve that operation before a new update{}",
                            definition.id,
                            unresolved_operation,
                            if compute_changed { "" } else { " (same-desired no-op cannot report convergence)" }
                        ),
                    });
                }
                // A running/paused VM needing an actual compute change takes
                // the default-off gated live path. Default production policy
                // refuses typed before journaling/side effects.
                let complete_same_desired =
                    cellhv_core_types::vm_update_is_complete_same_desired(&current, definition);
                let live_compute_change = matches!(
                    current.observed_power_state,
                    ObservedPowerState::Running | ObservedPowerState::Paused
                ) && (compute_changed
                    || (complete_same_desired && definition.compute.has_reservation()));
                if live_compute_change {
                    self.ensure_live_compute_support()?;
                    cellhv_core_types::validate_live_compute_transition(
                        &current.compute,
                        &definition.compute,
                    )
                    .map_err(map_definition_error)?;
                    definition.validate().map_err(map_definition_error)?;
                } else {
                    definition.validate().map_err(map_definition_error)?;
                    if !definition.compute.same_reservation(&current.compute) {
                        return Err(OperationServiceError::Invalid(
                            "update definitions cannot change immutable compute reservation fields (max_vcpus, max_memory_bytes, memory_hotplug_method); recreate the VM to change a reservation"
                                .to_owned(),
                        ));
                    }
                    if let Some(max_vcpus) = current.compute.max_vcpus {
                        if definition.compute.vcpus > max_vcpus {
                            return Err(OperationServiceError::Invalid(format!(
                                "compute.vcpus must not exceed the immutable reservation max_vcpus ({max_vcpus})"
                            )));
                        }
                    }
                    if let Some(max_memory_bytes) = current.compute.max_memory_bytes {
                        if definition.compute.memory_bytes > max_memory_bytes {
                            return Err(OperationServiceError::Invalid(format!(
                                "compute.memory_bytes must not exceed the immutable reservation max_memory_bytes ({max_memory_bytes})"
                            )));
                        }
                    }
                }
                self.ensure_reservation_support(definition)?;
                // `UpdateVm` may change compute and/or operator metadata.
                // Every other definition field is immutable here and must
                // be rejected before journaling or persistence rather than
                // silently ignored by the executor.
                if definition.id != current.id {
                    return Err(OperationServiceError::Invalid(
                        "update definition cannot change VM identity".to_owned(),
                    ));
                }
                if definition.name != current.name {
                    return Err(OperationServiceError::Invalid(
                        "update definitions cannot change VM name".to_owned(),
                    ));
                }
                if definition.boot != current.boot {
                    return Err(OperationServiceError::Invalid(
                        "update definitions cannot change boot configuration".to_owned(),
                    ));
                }
                if definition.storage != current.storage || definition.networks != current.networks
                {
                    return Err(OperationServiceError::Invalid(
                        "update definitions cannot modify attachment topology".to_owned(),
                    ));
                }
                if definition.media != current.media || definition.boot_order != current.boot_order
                {
                    return Err(OperationServiceError::Invalid(
                        "update definitions cannot modify ISO media or boot order; use the dedicated AttachIsoMedia/DetachIsoMedia/UpdateBootOrder operations".to_owned(),
                    ));
                }
                if definition.cloud_init_userdata != current.cloud_init_userdata {
                    return Err(OperationServiceError::Invalid(
                        "update definitions cannot change cloud-init userdata".to_owned(),
                    ));
                }
                // #1256 slice 2: `UpdateVm` may change only the coherent
                // hugepage policy pair and only on a non-live VM with no
                // in-flight lifecycle/migration/restore/snapshot operation.
                // Every other hypervisor tuning field stays immutable.
                let hugepage_pair_changed =
                    hugepage_policy_pair(definition.hypervisor_tuning.as_ref())
                        != hugepage_policy_pair(current.hypervisor_tuning.as_ref());
                if definition.hypervisor_tuning != current.hypervisor_tuning {
                    if !hugepage_pair_changed
                        || tuning_without_hugepages(definition.hypervisor_tuning.as_ref())
                            != tuning_without_hugepages(current.hypervisor_tuning.as_ref())
                    {
                        return Err(OperationServiceError::Invalid(
                            "update definitions cannot change hypervisor tuning; only the coherent hugepage policy pair (memory_hugepages and memory_hugepage_size_bytes) is mutable".to_owned(),
                        ));
                    }
                    if definition.compute != current.compute
                        || definition.balloon != current.balloon
                    {
                        return Err(OperationServiceError::Invalid(
                            "update definitions cannot change hugepage policy together with compute or balloon target".to_owned(),
                        ));
                    }
                    let live = !matches!(
                        current.observed_power_state,
                        ObservedPowerState::Created
                            | ObservedPowerState::Stopped
                            | ObservedPowerState::Failed
                    );
                    let in_flight_operation = self
                        .store
                        .has_non_terminal_vm_operation(definition.id.as_str())?;
                    let active_migration = self
                        .store
                        .active_migration_for_vm(&definition.id)?
                        .is_some();
                    if live || in_flight_operation || active_migration {
                        return Err(OperationServiceError::Refused {
                            code: "HUGE_PAGE_UPDATE_REQUIRES_STOPPED".to_owned(),
                            reason: format!(
                                "hugepage policy update requires a non-live VM with no in-flight lifecycle, migration, restore, or snapshot operation (observed state {:?})",
                                current.observed_power_state
                            ),
                        });
                    }
                }
                if definition.vsock != current.vsock {
                    return Err(OperationServiceError::Invalid(
                        "update definitions cannot change vsock configuration".to_owned(),
                    ));
                }
                // #1254: balloon presence and device features are create-time
                // immutable; only the balloon target size may be retargeted.
                match (&current.balloon, &definition.balloon) {
                    (None, None) => {}
                    (Some(current_balloon), Some(next_balloon))
                        if current_balloon.enabled == next_balloon.enabled
                            && current_balloon.deflate_on_oom == next_balloon.deflate_on_oom
                            && current_balloon.free_page_reporting
                                == next_balloon.free_page_reporting => {}
                    _ => {
                        return Err(OperationServiceError::Invalid(
                            "update definitions cannot attach, detach, or change the features of virtio-balloon; only the balloon target size is mutable".to_owned(),
                        ));
                    }
                }
                if definition.compute != current.compute && definition.balloon != current.balloon {
                    return Err(OperationServiceError::Invalid(
                        "update definitions cannot change compute and balloon target in one operation".to_owned(),
                    ));
                }
                // #1250: a pre-identity VM may receive its stable platform
                // identity exactly once (`None -> Some`). Any later change or
                // removal is refused; Core classifies this as metadata-only.
                cellhv_core_types::validate_platform_identity_transition(
                    current.platform.as_ref(),
                    definition.platform.as_ref(),
                )
                .map_err(|reason| {
                    OperationServiceError::Invalid(format!(
                        "update definitions cannot change platform identity: {reason}"
                    ))
                })?;

                Ok(Some(definition.clone()))
            }
            MutationCommand::DeleteVm { vm_id } => {
                // The store performs the conditional tombstone write after its
                // atomic idempotency replay check.
                let _ = vm_id;
                Ok(None)
            }
            MutationCommand::StartVm { vm_id } => Ok(Some(power_desired(
                &self.store,
                vm_id,
                expected,
                RequestedPowerState::Running,
            )?)),
            MutationCommand::StopVm { vm_id } => Ok(Some(power_desired(
                &self.store,
                vm_id,
                expected,
                RequestedPowerState::Stopped,
            )?)),
            MutationCommand::PauseVm { vm_id } => Ok(Some(power_desired(
                &self.store,
                vm_id,
                expected,
                RequestedPowerState::Paused,
            )?)),
            MutationCommand::ResumeVm { vm_id } => Ok(Some(power_desired(
                &self.store,
                vm_id,
                expected,
                RequestedPowerState::Running,
            )?)),
            MutationCommand::AttachVolume {
                vm_id,
                attachment,
                online,
            } => {
                // E07: dynamic attach is a dedicated attachment operation.
                // The command carries the validated storage attachment; the
                // authority builds the next VM definition by appending it so
                // the durable desired topology changes through the journal,
                // never through an inline side effect.
                attachment
                    .validate()
                    .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
                let mut current = self.store.get_vm(vm_id)?;
                if *online {
                    validate_online_attach_attachment(vm_id, attachment)?;
                    if current.requested_power_state != RequestedPowerState::Running
                        || current.observed_power_state != ObservedPowerState::Running
                    {
                        return Err(OperationServiceError::Invalid(
                            "online AttachVolume requires the target VM to be desired+observed Running"
                                .to_owned(),
                        ));
                    }
                }
                if let Some(existing) = current
                    .storage
                    .iter()
                    .find(|item| item.attachment_id == attachment.attachment_id)
                {
                    if existing == attachment {
                        // Idempotent convergence (review major 3): a prior
                        // attempt may have advanced the accepted desired
                        // topology and then failed in the executor. A fresh
                        // retry (new operation id) must converge, not be
                        // refused as "already attached": advance the version
                        // and re-execute — the runtime hot-plug is itself
                        // idempotent. A genuinely different attachment under
                        // the same id still conflicts below.
                        current.resource_version = expected_next(expected)?;
                        return Ok(Some(current));
                    }
                    return Err(OperationServiceError::Invalid(format!(
                        "attachment {} is already attached to vm {}",
                        attachment.attachment_id, vm_id
                    )));
                }
                // One volume is one writable backing: a second attachment
                // row for the same `storage_ref` would open the same file
                // twice. Refuse at the authority so it never reaches stord.
                if current
                    .storage
                    .iter()
                    .any(|item| item.storage_ref == attachment.storage_ref)
                {
                    return Err(OperationServiceError::Invalid(format!(
                        "volume {} is already attached to vm {}",
                        attachment.storage_ref, vm_id
                    )));
                }
                current.storage.push(attachment.clone());
                current.resource_version = expected_next(expected)?;
                current
                    .validate()
                    .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
                Ok(Some(current))
            }
            MutationCommand::DetachVolume {
                vm_id,
                attachment_id,
                storage_ref,
            } => {
                // E07: a detach is the dedicated removal operation. A missing
                // attachment converges idempotently (review major 3): a prior
                // attempt may have advanced the accepted desired topology and
                // then failed in the executor, so a fresh retry must not be
                // refused as "not attached". Advancing the version and
                // re-executing lets the runtime's own NotFound arm finish the
                // removal/close.
                let mut current = self.store.get_vm(vm_id)?;
                // #1213: refuse detaching a storage disk still referenced by
                // firmware boot_order before any topology/version mutation.
                // Resolve both the explicit command attachment id and any
                // current attachment bound to the requested storage_ref so an
                // online explicit attachment id cannot be bypassed.
                let matched_ids: Vec<&str> = current
                    .storage
                    .iter()
                    .filter(|item| {
                        item.attachment_id == *attachment_id || item.storage_ref == *storage_ref
                    })
                    .map(|item| item.attachment_id.as_str())
                    .collect();
                if let Some(referenced) = current.boot_order.iter().find(|id| {
                    id.as_str() == attachment_id.as_str() || matched_ids.contains(&id.as_str())
                }) {
                    return Err(OperationServiceError::Refused {
                        code: "STORAGE_DETACH_REFERENCED_BY_BOOT_ORDER".to_owned(),
                        reason: format!(
                            "storage attachment {referenced} is referenced by vm {vm_id} boot_order; update boot_order before detaching it"
                        ),
                    });
                }
                let before = current.storage.len();
                current
                    .storage
                    .retain(|item| item.attachment_id != *attachment_id);
                if current.storage.len() == before {
                    current.resource_version = expected_next(expected)?;
                    return Ok(Some(current));
                }
                current.resource_version = expected_next(expected)?;
                Ok(Some(current))
            }
            MutationCommand::AttachNetwork {
                vm_id,
                attachment,
                online,
            } => {
                // B1: attach is a dedicated attachment operation. Validate the
                // attachment and append it to the durable desired topology.
                // NICs are unique by `attachment_id` only: a VM may carry
                // multiple NICs on the same network.
                attachment
                    .validate()
                    .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
                let mut current = self.store.get_vm(vm_id)?;
                if *online {
                    validate_online_network_attach_attachment(vm_id, attachment)?;
                    if current.requested_power_state != RequestedPowerState::Running
                        || current.observed_power_state != ObservedPowerState::Running
                    {
                        return Err(OperationServiceError::Invalid(
                            "online AttachNetwork requires the target VM to be desired+observed Running"
                                .to_owned(),
                        ));
                    }
                }
                if let Some(existing) = current
                    .networks
                    .iter()
                    .find(|item| item.attachment_id == attachment.attachment_id)
                {
                    if existing == attachment {
                        // Idempotent convergence: a prior attempt may have
                        // advanced the accepted desired topology and then
                        // failed in the executor. Advance the version so the
                        // retry re-executes and converges.
                        current.resource_version = expected_next(expected)?;
                        return Ok(Some(current));
                    }
                    return Err(OperationServiceError::Invalid(format!(
                        "network attachment {} is already attached to vm {}",
                        attachment.attachment_id, vm_id
                    )));
                }
                current.networks.push(attachment.clone());
                current.resource_version = expected_next(expected)?;
                current
                    .validate()
                    .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
                Ok(Some(current))
            }
            MutationCommand::DetachNetwork {
                vm_id,
                attachment_id,
            } => {
                cellhv_core_types::require_safe_network_attachment_id(
                    attachment_id,
                    "network.attachment_id",
                )
                .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
                // A missing attachment converges idempotently: a prior attempt
                // may have advanced the accepted desired topology and then
                // failed in the executor, so a fresh retry must not be refused
                // as "not attached". Advance the version and let the runtime's
                // NotFound arm finish the removal.
                let mut current = self.store.get_vm(vm_id)?;
                let before = current.networks.len();
                current
                    .networks
                    .retain(|item| item.attachment_id != *attachment_id);
                current.resource_version = expected_next(expected)?;
                if current.networks.len() != before {
                    current
                        .validate()
                        .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
                }
                Ok(Some(current))
            }
            MutationCommand::ReplaceNetworkAttachment {
                vm_id,
                attachment_id,
                attachment,
            } => {
                attachment
                    .validate()
                    .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
                if attachment.attachment_id != *attachment_id {
                    return Err(OperationServiceError::Invalid(format!(
                        "replacement attachment_id '{}' must equal replaced attachment_id '{}'",
                        attachment.attachment_id, attachment_id
                    )));
                }
                let mut current = self.store.get_vm(vm_id)?;
                let Some(index) = current
                    .networks
                    .iter()
                    .position(|item| item.attachment_id == *attachment_id)
                else {
                    return Err(OperationServiceError::Invalid(format!(
                        "network attachment {} is not attached to vm {}",
                        attachment_id, vm_id
                    )));
                };
                if current.networks[index] == *attachment {
                    // Same-attachment replay converges idempotently.
                    current.resource_version = expected_next(expected)?;
                    return Ok(Some(current));
                }
                // Replace atomically in the next definition: there is no
                // intermediate no-NIC definition for this attachment id.
                current.networks[index] = attachment.clone();
                current.resource_version = expected_next(expected)?;
                current
                    .validate()
                    .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
                Ok(Some(current))
            }
            MutationCommand::AttachIsoMedia { vm_id, attachment } => {
                attachment
                    .validate()
                    .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
                let mut current = self.store.get_vm(vm_id)?;
                ensure_iso_media_or_boot_order_stopped(&current, "ISO_MEDIA_VM_NOT_STOPPED")?;
                if current
                    .storage
                    .iter()
                    .any(|item| item.attachment_id == attachment.attachment_id)
                    || current
                        .networks
                        .iter()
                        .any(|item| item.attachment_id == attachment.attachment_id)
                {
                    return Err(OperationServiceError::Invalid(format!(
                        "attachment_id {} is already used by another attachment on vm {}",
                        attachment.attachment_id, vm_id
                    )));
                }
                if let Some(existing) = current
                    .media
                    .iter()
                    .find(|item| item.attachment_id == attachment.attachment_id)
                {
                    if existing == attachment {
                        current.resource_version = expected_next(expected)?;
                        current
                            .validate()
                            .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
                        return Ok(Some(current));
                    }
                    return Err(OperationServiceError::Invalid(format!(
                        "ISO media attachment {} is already attached to vm {} with a different source_path",
                        attachment.attachment_id, vm_id
                    )));
                }
                current.media.push(attachment.clone());
                current.resource_version = expected_next(expected)?;
                current
                    .validate()
                    .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
                Ok(Some(current))
            }
            MutationCommand::DetachIsoMedia {
                vm_id,
                attachment_id,
            } => {
                cellhv_core_types::require_safe_network_attachment_id(
                    attachment_id,
                    "media.attachment_id",
                )
                .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
                let mut current = self.store.get_vm(vm_id)?;
                ensure_iso_media_or_boot_order_stopped(&current, "ISO_MEDIA_VM_NOT_STOPPED")?;
                if current.boot_order.iter().any(|id| id == attachment_id) {
                    return Err(OperationServiceError::Refused {
                        code: "ISO_MEDIA_DETACH_REFERENCED_BY_BOOT_ORDER".to_owned(),
                        reason: format!(
                            "ISO media attachment {attachment_id} is referenced by vm {vm_id} boot_order; update boot_order before detaching it"
                        ),
                    });
                }
                if !current
                    .media
                    .iter()
                    .any(|item| item.attachment_id == *attachment_id)
                {
                    return Err(OperationServiceError::Invalid(format!(
                        "ISO media attachment {attachment_id} is not attached to vm {vm_id}"
                    )));
                }
                current
                    .media
                    .retain(|item| item.attachment_id != *attachment_id);
                current.resource_version = expected_next(expected)?;
                current
                    .validate()
                    .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
                Ok(Some(current))
            }
            MutationCommand::UpdateBootOrder {
                vm_id,
                ordered_attachment_ids,
            } => {
                validate_boot_order_input(ordered_attachment_ids)?;
                let mut current = self.store.get_vm(vm_id)?;
                ensure_iso_media_or_boot_order_stopped(&current, "BOOT_ORDER_VM_NOT_STOPPED")?;
                if !ordered_attachment_ids.is_empty()
                    && current.boot.mode() != cellhv_core_types::BootMode::Firmware
                {
                    return Err(OperationServiceError::Refused {
                        code: "BOOT_ORDER_DIRECT_KERNEL_UNSUPPORTED".to_owned(),
                        reason: format!(
                            "vm {vm_id} uses direct-kernel boot; non-empty boot-order updates are permitted only for firmware boot"
                        ),
                    });
                }
                let eligible: std::collections::HashSet<&str> = current
                    .storage
                    .iter()
                    .map(|item| item.attachment_id.as_str())
                    .chain(current.media.iter().map(|item| item.attachment_id.as_str()))
                    .collect();
                for id in ordered_attachment_ids {
                    if !eligible.contains(id.as_str()) {
                        return Err(OperationServiceError::Invalid(format!(
                            "boot_order attachment_id {id} does not reference an existing storage or media attachment on vm {vm_id}"
                        )));
                    }
                }
                current.boot_order = ordered_attachment_ids.clone();
                current.resource_version = expected_next(expected)?;
                current
                    .validate()
                    .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
                Ok(Some(current))
            }
            MutationCommand::RebootVm { vm_id } => {
                let current =
                    power_desired(&self.store, vm_id, expected, RequestedPowerState::Running)?;
                Ok(Some(current))
            }
            MutationCommand::SnapshotVm {
                vm_id,
                snapshot_name,
            } => {
                validate_snapshot_name(snapshot_name)?;
                validate_restore_snapshot_path(snapshot_name)?;
                // Snapshotting does not change desired state or the VM
                // resource version, but the journal must not accept a stale
                // or missing generation: the store re-checks the same
                // predicate while holding its write lock.
                let current = self.store.get_vm(vm_id)?;
                if current.resource_version != expected {
                    return Err(cellhv_core_store::StoreError::StaleVersion {
                        kind: "vm",
                        id: vm_id.to_string(),
                        expected: expected.get(),
                        actual: current.resource_version.get(),
                    }
                    .into());
                }
                Ok(None)
            }
            MutationCommand::RestoreSnapshot {
                vm_id,
                snapshot_path,
                expected_generation,
                restore_options,
            } => {
                require_strict_safe_id(vm_id.as_str(), "vm_id")?;
                validate_restore_snapshot_path(snapshot_path)?;
                restore_options.validate().map_err(|error| {
                    OperationServiceError::Invalid(format!(
                        "invalid restore_options: {}: {}",
                        error.field, error.reason
                    ))
                })?;
                if expected_generation.get() == 0 {
                    return Err(OperationServiceError::Invalid(
                        "expected_generation must be greater than zero".to_owned(),
                    ));
                }
                if i64::try_from(expected_generation.get()).is_err() {
                    return Err(OperationServiceError::Invalid(format!(
                        "expected_generation must fit the signed journal column (1..={})",
                        i64::MAX
                    )));
                }
                // `expected_generation` is the caller-observed control-plane
                // desired generation (fingerprint-bound in the command); the
                // Core VM CAS target is the submission's `expected_vm_version`
                // (`expected` here). They are separate namespaces and must not
                // be compared for equality.
                // Restoring a snapshot does not change desired state or the
                // VM resource version, but the journal must not accept a
                // stale or missing Core version: the store re-checks the same
                // predicate while holding its write lock.
                let current = self.store.get_vm(vm_id)?;
                if current.resource_version != expected {
                    return Err(cellhv_core_store::StoreError::StaleVersion {
                        kind: "vm",
                        id: vm_id.to_string(),
                        expected: expected.get(),
                        actual: current.resource_version.get(),
                    }
                    .into());
                }
                Ok(None)
            }
            MutationCommand::InjectNmiVm { vm_id } => {
                require_strict_safe_id(vm_id.as_str(), "vm_id")?;
                // The journal must not accept a stale or missing generation:
                // the store re-checks the same predicate while holding its
                // write lock. A missing VM is a typed NMI admission refusal
                // (not a generic store error) so the agent can mark it and
                // the control plane can terminalise it without retry.
                let current = self.store.get_vm(vm_id).map_err(|error| match error {
                    cellhv_core_store::StoreError::NotFound { kind: "vm", .. } => {
                        OperationServiceError::Refused {
                            code: "INJECT_NMI_VM_NOT_FOUND".to_owned(),
                            reason: format!("vm {vm_id} was not found"),
                        }
                    }
                    other => map_migration_store_error(other),
                })?;
                if current.resource_version != expected {
                    return Err(cellhv_core_store::StoreError::StaleVersion {
                        kind: "vm",
                        id: vm_id.to_string(),
                        expected: expected.get(),
                        actual: current.resource_version.get(),
                    }
                    .into());
                }
                if current.observed_power_state == ObservedPowerState::Unknown {
                    return Err(OperationServiceError::Refused {
                        code: "INJECT_NMI_VM_STATE_UNOBSERVED".to_owned(),
                        reason: format!("vm {vm_id} has no observed power state"),
                    });
                }
                if current.requested_power_state != RequestedPowerState::Running
                    || current.observed_power_state != ObservedPowerState::Running
                {
                    return Err(OperationServiceError::Refused {
                        code: "INJECT_NMI_VM_NOT_RUNNING".to_owned(),
                        reason: format!(
                            "vm {vm_id} must have desired and observed power state running (desired={:?}, observed={:?})",
                            current.requested_power_state,
                            current.observed_power_state
                        ),
                    });
                }
                Ok(None)
            }
            MutationCommand::MigrateVm {
                migration_id,
                vm_id,
                role,
                peer_node_id,
                mode,
                expected_placement_generation,
                handoff_epoch,
                receiver_url,
                destination_vm_definition,
                downtime_ms,
                timeout_s,
                timeout_strategy,
                connections,
                ..
            } => {
                validate_migration_role(*role)?;
                validate_migration_mode(*mode)?;
                validate_migration_fields(
                    migration_id,
                    vm_id,
                    peer_node_id,
                    expected_placement_generation,
                    handoff_epoch,
                    receiver_url,
                )?;
                validate_migration_tuning(
                    *downtime_ms,
                    *timeout_s,
                    *timeout_strategy,
                    *connections,
                    receiver_url,
                )?;
                if self
                    .store
                    .has_pending_resize_or_live_compute_progress(vm_id.as_str())?
                {
                    return Err(OperationServiceError::Refused {
                        code: cellhv_core_types::COMPUTE_RESERVATION_MIGRATION_UNSUPPORTED
                            .to_owned(),
                        reason: format!(
                            "vm {vm_id} has durable pending-resize or incomplete live-compute progress; cross-host migration is refused in B4.1"
                        ),
                    });
                }
                if destination_vm_definition
                    .as_ref()
                    .is_some_and(|definition| definition.compute.has_reservation())
                {
                    return Err(OperationServiceError::Refused {
                        code: cellhv_core_types::COMPUTE_RESERVATION_MIGRATION_UNSUPPORTED
                            .to_owned(),
                        reason: format!(
                            "destination definition for vm {vm_id} carries create-time compute reservation fields; cross-host migration is refused in B4.1"
                        ),
                    });
                }
                if let Some(definition) = destination_vm_definition {
                    if *role != MigrationRole::Destination {
                        return Err(OperationServiceError::Invalid(
                            "destination_vm_definition_json is valid only for Core role=destination shared-storage migration".to_owned(),
                        ));
                    }
                    if definition.id != *vm_id {
                        return Err(OperationServiceError::Refused {
                            code: "MIGRATION_PRECONDITION_FAILED".to_owned(),
                            reason:
                                "destination_vm_definition_json vm id differs from migration vm_id"
                                    .to_owned(),
                        });
                    }
                    cellhv_core_types::validate_migration_definition(definition, "local")
                        .map_err(map_migration_definition_error)?;
                    if let Some(active) = self.store.active_migration_for_vm(vm_id)? {
                        return Err(OperationServiceError::Refused {
                            code: "MIGRATION_IN_PROGRESS".to_owned(),
                            reason: format!(
                                "vm {vm_id} already has active migration {} ({})",
                                active.migration_id, active.role
                            ),
                        });
                    }
                    let observed = self.store.observe_vm_core_state(vm_id)?;
                    match observed.status {
                        cellhv_core_store::VmCoreStateStatus::Absent => {
                            if expected.get() != 1 {
                                return Err(OperationServiceError::Refused {
                                    code: "MIGRATION_DEST_CONFLICT".to_owned(),
                                    reason: format!(
                                        "absent destination {vm_id} requires expected_vm_version=1, got {}",
                                        expected.get()
                                    ),
                                });
                            }
                        }
                        cellhv_core_store::VmCoreStateStatus::CleanStagingTombstone
                            if observed.staging_provenance.is_some() =>
                        {
                            if observed.resource_version != Some(expected) {
                                return Err(OperationServiceError::Refused {
                                    code: "MIGRATION_DEST_CONFLICT".to_owned(),
                                    reason: format!(
                                        "staging-owned destination tombstone {vm_id} version mismatch"
                                    ),
                                });
                            }
                        }
                        cellhv_core_store::VmCoreStateStatus::ReclaimableCleanStagingTombstone
                            if observed
                                .staging_provenance
                                .as_ref()
                                .is_some_and(|provenance| {
                                    provenance.migration_id != *migration_id
                                }) =>
                        {
                            if observed.resource_version != Some(expected) {
                                return Err(OperationServiceError::Refused {
                                    code: "MIGRATION_DEST_CONFLICT".to_owned(),
                                    reason: format!(
                                        "reclaimable cleaned destination tombstone {vm_id} version mismatch"
                                    ),
                                });
                            }
                        }
                        cellhv_core_store::VmCoreStateStatus::CompletedSource
                            if observed
                                .source_provenance
                                .as_ref()
                                .is_some_and(|provenance| {
                                    provenance.migration_id != *migration_id
                                }) =>
                        {
                            if observed.resource_version != Some(expected) {
                                return Err(OperationServiceError::Refused {
                                    code: "MIGRATION_DEST_CONFLICT".to_owned(),
                                    reason: format!(
                                        "completed-source destination {vm_id} version mismatch"
                                    ),
                                });
                            }
                        }
                        cellhv_core_store::VmCoreStateStatus::Found
                        | cellhv_core_store::VmCoreStateStatus::CleanStagingTombstone
                        | cellhv_core_store::VmCoreStateStatus::ReclaimableCleanStagingTombstone
                        | cellhv_core_store::VmCoreStateStatus::CompletedSource => {
                            return Err(OperationServiceError::Refused {
                                code: "MIGRATION_DEST_CONFLICT".to_owned(),
                                reason: format!(
                                    "destination vm {vm_id} already exists or is not a clean staging tombstone"
                                ),
                            });
                        }
                    }
                    return Ok(None);
                }
                let current = self.store.get_vm(vm_id)?;
                if current.compute.has_reservation() {
                    return Err(OperationServiceError::Refused {
                        code: cellhv_core_types::COMPUTE_RESERVATION_MIGRATION_UNSUPPORTED
                            .to_owned(),
                        reason: format!(
                            "vm {vm_id} carries create-time compute reservation fields; cross-host migration is refused in B4.1"
                        ),
                    });
                }
                if current.resource_version != expected {
                    return Err(cellhv_core_store::StoreError::StaleVersion {
                        kind: "vm",
                        id: vm_id.to_string(),
                        expected: expected.get(),
                        actual: current.resource_version.get(),
                    }
                    .into());
                }
                if let Some(active) = self.store.active_migration_for_vm(vm_id)? {
                    return Err(OperationServiceError::Refused {
                        code: "MIGRATION_IN_PROGRESS".to_owned(),
                        reason: format!(
                            "vm {vm_id} already has active migration {} ({})",
                            active.migration_id, active.role
                        ),
                    });
                }
                match role {
                    MigrationRole::Source => {
                        if current.observed_power_state != ObservedPowerState::Running
                            || current.requested_power_state != RequestedPowerState::Running
                        {
                            return Err(OperationServiceError::Refused {
                                code: "MIGRATION_VM_UNHEALTHY".to_owned(),
                                reason: format!(
                                    "source vm {vm_id} must be running for a live migration"
                                ),
                            });
                        }
                        if self
                            .store
                            .list_incomplete_operations()?
                            .iter()
                            .any(|entry| {
                                entry.operation.vm_id() == Some(vm_id)
                                    && matches!(
                                        entry.operation.kind,
                                        OperationKind::SnapshotVm | OperationKind::RestoreSnapshot
                                    )
                            })
                        {
                            return Err(OperationServiceError::Refused {
                                code: "MIGRATION_VM_UNHEALTHY".to_owned(),
                                reason: format!(
                                    "source vm {vm_id} has an in-flight snapshot or restore operation"
                                ),
                            });
                        }
                    }
                    MigrationRole::Destination => {
                        if matches!(
                            current.observed_power_state,
                            ObservedPowerState::Running
                                | ObservedPowerState::Created
                                | ObservedPowerState::Paused
                        ) {
                            return Err(OperationServiceError::Refused {
                                code: "MIGRATION_DEST_CONFLICT".to_owned(),
                                reason: format!(
                                    "destination vm {vm_id} is already live ({:?})",
                                    current.observed_power_state
                                ),
                            });
                        }
                    }
                }
                Ok(None)
            }
            MutationCommand::CancelMigration {
                migration_id,
                vm_id,
                target_role,
                target_operation_id,
                expected_placement_generation,
                handoff_epoch,
            } => {
                require_strict_safe_id(migration_id.as_str(), "migration_id")?;
                require_strict_safe_id(vm_id.as_str(), "vm_id")?;
                require_positive_generation(
                    *expected_placement_generation,
                    "expected_placement_generation",
                )?;
                require_positive_generation(*handoff_epoch, "handoff_epoch")?;
                let existing_record = self.store.migration_record(migration_id, *target_role)?;
                if let Some(record) = &existing_record {
                    if record.migration_id != *migration_id
                        || record.role != *target_role
                        || record.operation_id != *target_operation_id
                        || record.placement_generation != *expected_placement_generation
                        || record.handoff_epoch != *handoff_epoch
                        || record.vm_id != *vm_id
                    {
                        return Err(OperationServiceError::Refused {
                            code: "MIGRATION_PRECONDITION_FAILED".to_owned(),
                            reason: "cancel migration target identity or authority fence differs from the durable migration record".to_owned(),
                        });
                    }
                }
                match self.store.get_vm(vm_id) {
                    Ok(current) => {
                        if current.resource_version != expected {
                            // Exact live destination staging legitimately
                            // advanced the on-disk row by one version during
                            // acceptance; cancellation replays the persisted
                            // pre-staging expected version. Accept that only
                            // with exact live staging provenance, otherwise
                            // preserve the strict StaleVersion refusal.
                            let exact_live_staging = *target_role == MigrationRole::Destination
                                && matches!(
                                    self.store
                                        .destination_cancel_expected_version_is_exact_live_staging(
                                            migration_id,
                                            target_operation_id,
                                            vm_id,
                                            expected,
                                            current.resource_version,
                                        ),
                                    Ok(true)
                                );
                            if !exact_live_staging {
                                return Err(cellhv_core_store::StoreError::StaleVersion {
                                    kind: "vm",
                                    id: vm_id.to_string(),
                                    expected: expected.get(),
                                    actual: current.resource_version.get(),
                                }
                                .into());
                            }
                        }
                        Ok(None)
                    }
                    Err(cellhv_core_store::StoreError::NotFound { .. }) => {
                        // `get_vm` returns NotFound for both a truly absent
                        // row and a delete tombstone. Observation tells them
                        // apart without ever accepting an ordinary tombstone.
                        let observed = self.store.observe_vm_core_state(vm_id)?;
                        match observed.status {
                            VmCoreStateStatus::Absent => {
                                if *target_role != MigrationRole::Destination {
                                    return Err(cellhv_core_store::StoreError::NotFound {
                                        kind: "vm",
                                        id: vm_id.to_string(),
                                    }
                                    .into());
                                }
                                if expected.get() != 1 {
                                    return Err(OperationServiceError::Refused {
                                        code: "MIGRATION_PRECONDITION_FAILED".to_owned(),
                                        reason: "absent destination cancellation requires expected_vm_version=1".to_owned(),
                                    });
                                }
                                // No VM and no conflicting target record is a
                                // no-side-effect not_tracked cancellation (the
                                // store returns that outcome atomically). A
                                // matching durable record falls through to the
                                // marker path without creating a VM.
                                Ok(None)
                            }
                            VmCoreStateStatus::Found
                            | VmCoreStateStatus::CleanStagingTombstone
                            | VmCoreStateStatus::ReclaimableCleanStagingTombstone => {
                                if *target_role != MigrationRole::Destination {
                                    return Err(cellhv_core_store::StoreError::NotFound {
                                        kind: "vm",
                                        id: vm_id.to_string(),
                                    }
                                    .into());
                                }
                                let version = observed.resource_version.ok_or_else(|| {
                                    OperationServiceError::Refused {
                                        code: "MIGRATION_PRECONDITION_FAILED".to_owned(),
                                        reason:
                                            "cancellation target tombstone has no resource version"
                                                .to_owned(),
                                    }
                                })?;
                                let exact = self
                                    .store
                                    .exact_cleaned_destination_staging_tombstone_version(
                                        migration_id,
                                        target_operation_id,
                                        vm_id,
                                    )?;
                                if existing_record.is_none() || exact != Some(version) {
                                    return Err(OperationServiceError::Refused {
                                        code: "MIGRATION_PRECONDITION_FAILED".to_owned(),
                                        reason: "cancellation target tombstone is not the exact cleaned destination staging tombstone for this migration".to_owned(),
                                    });
                                }
                                if expected > version {
                                    return Err(OperationServiceError::Refused {
                                        code: "MIGRATION_PRECONDITION_FAILED".to_owned(),
                                        reason: "cancellation expected_vm_version exceeds the cleaned destination staging tombstone version".to_owned(),
                                    });
                                }
                                Ok(None)
                            }
                            VmCoreStateStatus::CompletedSource => {
                                Err(OperationServiceError::Refused {
                                    code: "MIGRATION_PRECONDITION_FAILED".to_owned(),
                                    reason: "cancellation target is not a clean destination staging tombstone".to_owned(),
                                })
                            }
                        }
                    }
                    Err(error) => Err(error.into()),
                }
            }
            MutationCommand::SnapshotVolume { .. }
            | MutationCommand::CloneVolume { .. }
            | MutationCommand::DeleteVolume { .. }
            | MutationCommand::DeleteVolumeSnapshot { .. }
            | MutationCommand::CreateVolume { .. }
            | MutationCommand::ResizeVolume { .. }
            | MutationCommand::RestoreVolume { .. } => {
                // Volume commands are validated and accepted without any
                // desired VM (see the early subject branch above).
                Ok(None)
            }
        }
    }
}

fn require_positive_generation(value: ResourceVersion, field: &str) -> Result<()> {
    if value.get() == 0 {
        return Err(OperationServiceError::Invalid(format!(
            "{field} must be greater than zero"
        )));
    }
    if i64::try_from(value.get()).is_err() {
        return Err(OperationServiceError::Invalid(format!(
            "{field} must fit the signed journal column (1..={})",
            i64::MAX
        )));
    }
    Ok(())
}

/// Fail closed on any migration mode other than the single contract live
/// mode. The match is exhaustive over [`MigrationMode`] so a future non-shared
/// variant cannot enter this path silently.
fn validate_migration_mode(mode: MigrationMode) -> Result<()> {
    match mode {
        MigrationMode::SharedStorageMemory => Ok(()),
    }
}

fn validate_migration_role(role: MigrationRole) -> Result<()> {
    match role {
        MigrationRole::Source | MigrationRole::Destination => Ok(()),
    }
}

fn validate_migration_fields(
    migration_id: &MigrationId,
    vm_id: &VmId,
    peer_node_id: &HostId,
    expected_placement_generation: &ResourceVersion,
    handoff_epoch: &ResourceVersion,
    receiver_url: &str,
) -> Result<()> {
    require_strict_safe_id(migration_id.as_str(), "migration_id")?;
    require_strict_safe_id(vm_id.as_str(), "vm_id")?;
    require_strict_safe_id(peer_node_id.as_str(), "peer_node_id")?;
    require_positive_generation(
        *expected_placement_generation,
        "expected_placement_generation",
    )?;
    require_positive_generation(*handoff_epoch, "handoff_epoch")?;
    parse_migration_receiver_url(receiver_url).map_err(|reason| {
        OperationServiceError::Refused {
            code: "MIGRATION_NETWORK_UNISOLATED".to_owned(),
            reason,
        }
    })?;
    Ok(())
}

fn validate_migration_tuning(
    downtime_ms: Option<u64>,
    timeout_s: Option<u64>,
    timeout_strategy: Option<cellhv_core_types::MigrationTimeoutStrategy>,
    connections: Option<u32>,
    receiver_url: &str,
) -> Result<()> {
    let options = cellhv_core_types::MigrationSendOptions::resolve_optional(
        downtime_ms,
        timeout_s,
        timeout_strategy,
        connections,
    )
    .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
    options
        .validate_for_destination_url(receiver_url)
        .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
    Ok(())
}

fn migration_accept_for_command(
    command: &MutationCommand,
) -> Option<cellhv_core_store::MigrationAccept<'_>> {
    match command {
        MutationCommand::MigrateVm {
            migration_id,
            vm_id,
            role,
            peer_node_id,
            mode,
            expected_placement_generation,
            handoff_epoch,
            receiver_url,
            destination_vm_definition,
            ..
        } => Some(cellhv_core_store::MigrationAccept::Migrate {
            migration_id,
            vm_id,
            role: *role,
            peer_node_id,
            mode: *mode,
            placement_generation: *expected_placement_generation,
            handoff_epoch: *handoff_epoch,
            receiver_url,
            destination_definition: destination_vm_definition.as_ref(),
        }),
        MutationCommand::CancelMigration {
            migration_id,
            vm_id,
            target_role,
            target_operation_id,
            expected_placement_generation,
            handoff_epoch,
        } => Some(cellhv_core_store::MigrationAccept::Cancel {
            migration_id,
            vm_id,
            target_role: *target_role,
            target_operation_id,
            placement_generation: *expected_placement_generation,
            handoff_epoch: *handoff_epoch,
        }),
        _ => None,
    }
}

fn validate_snapshot_name(snapshot_name: &str) -> Result<()> {
    if snapshot_name.trim().is_empty() {
        return Err(OperationServiceError::Invalid(
            "snapshot_name must not be empty".to_owned(),
        ));
    }
    if snapshot_name.len() > 255 {
        return Err(OperationServiceError::Invalid(
            "snapshot_name must be at most 255 bytes".to_owned(),
        ));
    }
    Ok(())
}

/// Strict path-safe identifier using the canonical shared `chv-common`
/// validator. Keeps the Core operations/journal boundary byte-identical to
/// Core types, control plane, agent runtime, BFF, and stord gates.
fn require_strict_safe_id(value: &str, field: &str) -> Result<()> {
    cellhv_core_types::require_safe_id(value, field).map_err(|error| {
        OperationServiceError::Invalid(format!(
            "{field} must be a safe ASCII identifier (letters, digits, '.', '_', '-'; max 128 characters; no '.', '..', or ':'): {error}"
        ))
    })
}

/// Validate a Core-managed VM snapshot restore path before journaling.
///
/// The final filename must be a strict safe identifier. A relative path must
/// be exactly one normal component (no directories); an absolute path is
/// structurally allowed because the runtime confines its canonical parent to
/// `{runtime_dir}/vms/{vm_id}/snapshots`. Parent traversal, prefixes, dot
/// segments, NUL bytes, trailing slashes, and malformed separators are refused.
fn validate_restore_snapshot_path(snapshot_path: &str) -> Result<()> {
    if snapshot_path.is_empty() {
        return Err(OperationServiceError::Invalid(
            "snapshot_path must not be empty".to_owned(),
        ));
    }
    if snapshot_path.len() > 4096 {
        return Err(OperationServiceError::Invalid(
            "snapshot_path must be at most 4096 bytes".to_owned(),
        ));
    }
    if snapshot_path.contains('\0') {
        return Err(OperationServiceError::Invalid(
            "snapshot_path must not contain NUL bytes".to_owned(),
        ));
    }
    if snapshot_path.contains('\\') {
        return Err(OperationServiceError::Invalid(
            "snapshot_path must not contain backslash separators".to_owned(),
        ));
    }
    if snapshot_path.ends_with('/') {
        return Err(OperationServiceError::Invalid(
            "snapshot_path must not end with a slash".to_owned(),
        ));
    }
    let path = Path::new(snapshot_path);
    let absolute = path.is_absolute();
    // Reject raw dot segments and malformed separators that `Components`
    // would otherwise normalize away (for example `/a/./b` or `/a//b`).
    for (index, segment) in snapshot_path.split('/').enumerate() {
        if absolute && index == 0 && segment.is_empty() {
            continue;
        }
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(OperationServiceError::Invalid(
                "snapshot_path must contain only non-empty non-dot path components".to_owned(),
            ));
        }
    }
    let mut normal_components = 0usize;
    for component in path.components() {
        match component {
            Component::Prefix(_) => {
                return Err(OperationServiceError::Invalid(
                    "snapshot_path must not contain a path prefix".to_owned(),
                ));
            }
            Component::ParentDir => {
                return Err(OperationServiceError::Invalid(
                    "snapshot_path must not contain '..'".to_owned(),
                ));
            }
            Component::CurDir => {
                return Err(OperationServiceError::Invalid(
                    "snapshot_path must not contain '.' components".to_owned(),
                ));
            }
            Component::RootDir => {
                if !absolute {
                    return Err(OperationServiceError::Invalid(
                        "snapshot_path root component is inconsistent".to_owned(),
                    ));
                }
            }
            Component::Normal(part) => {
                let Some(part) = part.to_str() else {
                    return Err(OperationServiceError::Invalid(
                        "snapshot_path must be valid UTF-8".to_owned(),
                    ));
                };
                if part.is_empty() || part == "." || part == ".." {
                    return Err(OperationServiceError::Invalid(
                        "snapshot_path must contain only normal components".to_owned(),
                    ));
                }
                normal_components += 1;
            }
        }
    }
    if normal_components == 0 {
        return Err(OperationServiceError::Invalid(
            "snapshot_path must name a snapshot file".to_owned(),
        ));
    }
    if !absolute && normal_components != 1 {
        return Err(OperationServiceError::Invalid(
            "relative snapshot_path must be a single file name".to_owned(),
        ));
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            OperationServiceError::Invalid("snapshot_path must end in a file name".to_owned())
        })?;
    if file_name.is_empty() || file_name == "." || file_name == ".." {
        return Err(OperationServiceError::Invalid(
            "snapshot_path final filename must be a safe ASCII identifier".to_owned(),
        ));
    }
    require_strict_safe_id(file_name, "snapshot_path")?;
    Ok(())
}

fn validate_volume_command(command: &MutationCommand, operation_id: &str) -> Result<()> {
    match command {
        MutationCommand::SnapshotVolume {
            snapshot_name,
            source_generation,
            ..
        } => {
            validate_snapshot_name(snapshot_name)?;
            if source_generation.get() == 0 {
                return Err(OperationServiceError::Invalid(
                    "source_generation must be greater than zero".to_owned(),
                ));
            }
            Ok(())
        }
        MutationCommand::CloneVolume {
            source_volume_id,
            target_volume_id,
            snapshot_name,
            source_generation,
        } => {
            validate_snapshot_name(snapshot_name)?;
            if source_volume_id == target_volume_id {
                return Err(OperationServiceError::Invalid(
                    "clone source and target volume must differ".to_owned(),
                ));
            }
            if source_generation.get() == 0 {
                return Err(OperationServiceError::Invalid(
                    "source_generation must be greater than zero".to_owned(),
                ));
            }
            Ok(())
        }
        MutationCommand::DeleteVolumeSnapshot {
            volume_id,
            snapshot_name,
            source_generation,
            expected_generation,
            backend_class,
            volume_spec_json,
            owner_id,
            volume_kind,
        } => {
            cellhv_core_types::require_safe_id(volume_id.as_str(), "volume_id")
                .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
            cellhv_core_types::require_safe_id(owner_id, "owner_id")
                .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
            validate_snapshot_name(snapshot_name)?;
            if snapshot_name.trim() != snapshot_name || snapshot_name.starts_with("snapshot_name=")
            {
                return Err(OperationServiceError::Invalid(
                    "snapshot_name must be canonical (no surrounding whitespace and no \
                     'snapshot_name=' prefix)"
                        .to_owned(),
                ));
            }
            if source_generation.get() == 0 {
                return Err(OperationServiceError::Invalid(
                    "source_generation must be greater than zero".to_owned(),
                ));
            }
            if expected_generation.get() == 0 {
                return Err(OperationServiceError::Invalid(
                    "expected_generation must be greater than zero".to_owned(),
                ));
            }
            if !DELETE_SNAPSHOT_BACKEND_CLASSES.contains(&backend_class.as_str()) {
                return Err(OperationServiceError::Invalid(format!(
                    "backend_class must be one of {}, got '{backend_class}'",
                    DELETE_SNAPSHOT_BACKEND_CLASSES.join(", ")
                )));
            }
            if volume_kind != "data" {
                return Err(OperationServiceError::Invalid(format!(
                    "volume_kind must be 'data' for core-managed delete_volume_snapshot, got '{volume_kind}'"
                )));
            }
            let spec: serde_json::Value = if volume_spec_json.is_empty() {
                serde_json::json!({})
            } else {
                serde_json::from_slice(volume_spec_json).map_err(|error| {
                    OperationServiceError::Invalid(format!(
                        "volume_spec_json is not valid JSON: {error}"
                    ))
                })?
            };
            if spec.get("nfs").is_some() {
                return Err(OperationServiceError::Invalid(
                    "local snapshot deletion must not carry an nfs export identity".to_owned(),
                ));
            }
            Ok(())
        }
        MutationCommand::DeleteVolume {
            volume_id,
            source_generation,
            expected_generation,
            backend_class,
            nfs_mount_path,
            nfs_fsid,
            image_type,
            migratable,
            owner_id,
            volume_kind,
            create_reclaim_operation_id,
            create_reclaim_vm_id,
        } => {
            cellhv_core_types::require_safe_id(volume_id.as_str(), "volume_id")
                .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
            cellhv_core_types::require_safe_id(owner_id, "owner_id")
                .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
            let create_reclaim = match (
                create_reclaim_operation_id.as_deref(),
                create_reclaim_vm_id.as_deref(),
            ) {
                (None, None) => false,
                (Some(create_operation_id), Some(create_vm_id)) => {
                    cellhv_core_types::require_safe_id(
                        create_operation_id,
                        "create_reclaim_operation_id",
                    )
                    .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
                    cellhv_core_types::require_safe_id(create_vm_id, "create_reclaim_vm_id")
                        .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
                    if create_operation_id == operation_id {
                        return Err(OperationServiceError::Invalid(
                            "create_reclaim_operation_id must not equal the delete operation_id"
                                .to_owned(),
                        ));
                    }
                    true
                }
                _ => {
                    return Err(OperationServiceError::Invalid(
                        "create_reclaim_operation_id and create_reclaim_vm_id must be provided together"
                            .to_owned(),
                    ))
                }
            };
            if create_reclaim {
                if !matches!(volume_kind.as_str(), "" | "boot") {
                    return Err(OperationServiceError::Invalid(format!(
                        "volume_kind must be boot/NULL for core-managed create-reclaim delete_volume, got '{volume_kind}'"
                    )));
                }
                if !matches!(backend_class.as_str(), "local" | "lvm" | "nfs") {
                    return Err(OperationServiceError::Invalid(format!(
                        "backend_class must be one of local, lvm, nfs for core-managed create-reclaim delete_volume, got '{backend_class}'"
                    )));
                }
            } else if volume_kind != "data" {
                return Err(OperationServiceError::Invalid(format!(
                    "volume_kind must be 'data' for core-managed delete_volume, got '{volume_kind}'"
                )));
            }
            if source_generation.get() == 0 {
                return Err(OperationServiceError::Invalid(
                    "source_generation must be greater than zero".to_owned(),
                ));
            }
            if expected_generation.get() == 0 {
                return Err(OperationServiceError::Invalid(
                    "expected_generation must be greater than zero".to_owned(),
                ));
            }
            if !DELETE_VOLUME_BACKEND_CLASSES.contains(&backend_class.as_str()) {
                return Err(OperationServiceError::Invalid(format!(
                    "backend_class must be one of {}, got '{backend_class}'",
                    DELETE_VOLUME_BACKEND_CLASSES.join(", ")
                )));
            }
            if create_reclaim && source_generation.get() <= expected_generation.get() {
                return Err(OperationServiceError::Invalid(format!(
                    "create-reclaim source_generation {} must be a fresh generation greater than expected_generation {}",
                    source_generation.get(),
                    expected_generation.get()
                )));
            }
            let nfs = backend_class == "nfs";
            let block_present = [
                nfs_mount_path.is_some(),
                nfs_fsid.is_some(),
                image_type.is_some(),
                migratable.is_some(),
            ];
            if nfs {
                if block_present.iter().any(|present| !present) {
                    return Err(OperationServiceError::Invalid(
                        "nfs volume delete requires nfs_mount_path, nfs_fsid, image_type, and migratable"
                            .to_owned(),
                    ));
                }
            } else if nfs_mount_path.is_some() || nfs_fsid.is_some() || migratable.is_some() {
                return Err(OperationServiceError::Invalid(
                    "non-nfs volume delete must not carry nfs export identity fields".to_owned(),
                ));
            }
            if let Some(mount_path) = nfs_mount_path {
                if mount_path.trim().is_empty() || !std::path::Path::new(mount_path).is_absolute() {
                    return Err(OperationServiceError::Invalid(
                        "nfs_mount_path must be a non-empty absolute path".to_owned(),
                    ));
                }
            }
            if let Some(fsid) = nfs_fsid {
                if fsid.trim().is_empty() {
                    return Err(OperationServiceError::Invalid(
                        "nfs_fsid must not be empty".to_owned(),
                    ));
                }
            }
            if let Some(image_type) = image_type {
                if !matches!(image_type.as_str(), "raw" | "qcow2") {
                    return Err(OperationServiceError::Invalid(format!(
                        "image_type must be raw or qcow2, got '{image_type}'"
                    )));
                }
            }
            Ok(())
        }
        MutationCommand::CreateVolume {
            volume_id,
            source_generation,
            backend_class,
            size_bytes,
            image_type,
            migratable,
            nfs_mount_path,
            nfs_fsid,
            owner_id,
            volume_kind,
        } => {
            cellhv_core_types::require_safe_id(volume_id.as_str(), "volume_id")
                .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
            cellhv_core_types::require_safe_id(owner_id, "owner_id")
                .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
            if volume_kind != "data" {
                return Err(OperationServiceError::Invalid(format!(
                    "volume_kind must be 'data' for core-managed create_volume, got '{volume_kind}'"
                )));
            }
            if source_generation.get() == 0 {
                return Err(OperationServiceError::Invalid(
                    "source_generation must be greater than zero".to_owned(),
                ));
            }
            if !CREATE_VOLUME_BACKEND_CLASSES.contains(&backend_class.as_str()) {
                return Err(OperationServiceError::Invalid(format!(
                    "core-managed create_volume only qualifies backend_class local, got '{backend_class}'"
                )));
            }
            if *size_bytes == 0 {
                return Err(OperationServiceError::Invalid(
                    "size_bytes must be greater than zero".to_owned(),
                ));
            }
            if *size_bytes > MAX_VOLUME_BYTES as u64 || i64::try_from(*size_bytes).is_err() {
                return Err(OperationServiceError::Invalid(format!(
                    "size_bytes must be at most {} bytes",
                    MAX_VOLUME_BYTES
                )));
            }
            if nfs_mount_path.is_some() || nfs_fsid.is_some() {
                return Err(OperationServiceError::Invalid(
                    "local create_volume must not carry nfs export identity fields".to_owned(),
                ));
            }
            if let Some(image_type) = image_type {
                if image_type != "raw" {
                    return Err(OperationServiceError::Invalid(format!(
                        "core-managed local create_volume only provisions raw artifacts, got image_type '{image_type}'"
                    )));
                }
            }
            let _ = migratable;
            Ok(())
        }
        MutationCommand::ResizeVolume {
            volume_id,
            source_generation,
            expected_generation,
            backend_class,
            size_bytes,
            current_size_bytes,
            image_type,
            migratable,
            nfs_mount_path,
            nfs_fsid,
            owner_id,
            volume_kind,
            attached_vm_id,
            online,
            attachment_id,
        } => {
            cellhv_core_types::require_safe_id(volume_id.as_str(), "volume_id")
                .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
            cellhv_core_types::require_safe_id(owner_id, "owner_id")
                .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
            if volume_kind != "data" {
                return Err(OperationServiceError::Invalid(format!(
                    "volume_kind must be 'data' for core-managed resize_volume, got '{volume_kind}'"
                )));
            }
            if source_generation.get() == 0 {
                return Err(OperationServiceError::Invalid(
                    "source_generation must be greater than zero".to_owned(),
                ));
            }
            if expected_generation.get() == 0 {
                return Err(OperationServiceError::Invalid(
                    "expected_generation must be greater than zero".to_owned(),
                ));
            }
            if !RESIZE_VOLUME_BACKEND_CLASSES.contains(&backend_class.as_str()) {
                return Err(OperationServiceError::Invalid(format!(
                    "core-managed resize_volume only qualifies backend_class local, got '{backend_class}'"
                )));
            }
            if nfs_mount_path.is_some() || nfs_fsid.is_some() {
                return Err(OperationServiceError::Invalid(
                    "local resize_volume must not carry nfs export identity fields".to_owned(),
                ));
            }
            if *current_size_bytes == 0 {
                return Err(OperationServiceError::Invalid(
                    "current_size_bytes must be greater than zero".to_owned(),
                ));
            }
            if *size_bytes == 0 {
                return Err(OperationServiceError::Invalid(
                    "size_bytes must be greater than zero".to_owned(),
                ));
            }
            for (field, value) in [
                ("current_size_bytes", *current_size_bytes),
                ("size_bytes", *size_bytes),
            ] {
                if value > MAX_VOLUME_BYTES as u64 || i64::try_from(value).is_err() {
                    return Err(OperationServiceError::Invalid(format!(
                        "{field} must be at most {MAX_VOLUME_BYTES} bytes"
                    )));
                }
            }
            if *size_bytes <= *current_size_bytes {
                return Err(OperationServiceError::Invalid(
                    "core-managed resize_volume is growth-only: size_bytes must be greater than current_size_bytes"
                        .to_owned(),
                ));
            }
            if let Some(image_type) = image_type {
                if image_type != "raw" {
                    return Err(OperationServiceError::Invalid(format!(
                        "core-managed local resize_volume only qualifies raw artifacts, got image_type '{image_type}'"
                    )));
                }
            }
            if let Some(vm_id) = attached_vm_id {
                cellhv_core_types::require_safe_id(vm_id.as_str(), "attached_vm_id")
                    .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
            }
            match (*online, attachment_id.as_deref()) {
                (true, Some(attachment_id)) => {
                    if attached_vm_id.is_none() {
                        return Err(OperationServiceError::Invalid(
                            "online resize_volume requires attached_vm_id".to_owned(),
                        ));
                    }
                    cellhv_core_types::require_safe_id(attachment_id, "attachment_id")
                        .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
                }
                (true, None) => {
                    return Err(OperationServiceError::Invalid(
                        "online resize_volume requires a non-empty safe attachment_id".to_owned(),
                    ));
                }
                (false, Some(_)) => {
                    return Err(OperationServiceError::Invalid(
                        "attachment_id is only valid with explicit online=true resize intent"
                            .to_owned(),
                    ));
                }
                (false, None) => {}
            }
            let _ = migratable;
            Ok(())
        }
        MutationCommand::RestoreVolume {
            volume_id,
            snapshot_name,
            source_generation,
            expected_generation,
            backend_class,
            volume_spec_json,
            owner_id,
            volume_kind,
        } => {
            require_strict_safe_id(volume_id.as_str(), "volume_id")?;
            require_strict_safe_id(owner_id, "owner_id")?;
            validate_snapshot_name(snapshot_name)?;
            require_strict_safe_id(snapshot_name, "snapshot_name")?;
            if snapshot_name.trim() != snapshot_name || snapshot_name.starts_with("snapshot_name=")
            {
                return Err(OperationServiceError::Invalid(
                    "snapshot_name must be canonical (no surrounding whitespace and no \
                     'snapshot_name=' prefix)"
                        .to_owned(),
                ));
            }
            if source_generation.get() == 0 {
                return Err(OperationServiceError::Invalid(
                    "source_generation must be greater than zero".to_owned(),
                ));
            }
            if expected_generation.get() == 0 {
                return Err(OperationServiceError::Invalid(
                    "expected_generation must be greater than zero".to_owned(),
                ));
            }
            if i64::try_from(expected_generation.get()).is_err() {
                return Err(OperationServiceError::Invalid(format!(
                    "expected_generation must fit the signed journal column (1..={})",
                    i64::MAX
                )));
            }
            if !RESTORE_VOLUME_BACKEND_CLASSES.contains(&backend_class.as_str()) {
                return Err(OperationServiceError::Invalid(format!(
                    "core-managed restore_volume only qualifies backend_class local, got '{backend_class}'"
                )));
            }
            if volume_kind != "data" {
                return Err(OperationServiceError::Invalid(format!(
                    "volume_kind must be 'data' for core-managed restore_volume, got '{volume_kind}'"
                )));
            }
            let spec: serde_json::Value = if volume_spec_json.is_empty() {
                serde_json::json!({})
            } else {
                serde_json::from_slice(volume_spec_json).map_err(|error| {
                    OperationServiceError::Invalid(format!(
                        "volume_spec_json is not valid JSON: {error}"
                    ))
                })?
            };
            let object = spec.as_object().ok_or_else(|| {
                OperationServiceError::Invalid("volume_spec_json must be a JSON object".to_owned())
            })?;
            for key in object.keys() {
                if key == "nfs"
                    || key.contains("nfs")
                    || matches!(key.as_str(), "mount_path" | "fsid" | "export_ref")
                {
                    return Err(OperationServiceError::Invalid(
                        "core-managed local restore_volume must not carry an nfs/export identity"
                            .to_owned(),
                    ));
                }
                if !matches!(key.as_str(), "image_type" | "migratable") {
                    return Err(OperationServiceError::Invalid(format!(
                        "local volume restore does not accept spec field '{key}' (only image_type and migratable)"
                    )));
                }
            }
            match object.get("image_type") {
                None | Some(serde_json::Value::Null) => {
                    // Legacy/normalized rows may omit or null image_type; local
                    // raw is the qualified default.
                }
                Some(serde_json::Value::String(raw)) => {
                    if raw.trim() != "raw" {
                        return Err(OperationServiceError::Invalid(format!(
                            "core-managed local restore_volume only qualifies raw artifacts, got image_type '{raw}'"
                        )));
                    }
                }
                Some(_) => {
                    return Err(OperationServiceError::Invalid(
                        "image_type must be a string or null".to_owned(),
                    ));
                }
            }
            match object.get("migratable") {
                None | Some(serde_json::Value::Null) | Some(serde_json::Value::Bool(_)) => {}
                Some(_) => {
                    return Err(OperationServiceError::Invalid(
                        "migratable must be a boolean or null".to_owned(),
                    ));
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// ADR-053 O2b: static qualification for an explicit online disk attach.
///
/// Online attach is limited to a clean detached local raw `data` volume with
/// an explicit safe `attachment_id` that is never derived from the volume id.
/// NFS/copy/lease/recovery hints, qcow2/unknown formats, non-local classes,
/// read-only attaches and malformed partial fields fail closed before
/// journaling. Durable VM/volume state (strict desired+observed Running and
/// clean detached ownership) is enforced by the store at acceptance time.
fn validate_online_attach_attachment(
    vm_id: &VmId,
    attachment: &cellhv_core_types::StorageAttachmentRef,
) -> Result<()> {
    cellhv_core_types::require_safe_id(vm_id.as_str(), "vm_id")
        .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
    cellhv_core_types::require_safe_id(&attachment.attachment_id, "storage.attachment_id")
        .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
    cellhv_core_types::require_safe_id(&attachment.storage_ref, "storage.storage_ref")
        .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
    if attachment.attachment_id == attachment.storage_ref {
        return Err(OperationServiceError::Invalid(
            "online AttachVolume requires an explicit attachment_id distinct from volume_id; \
             the legacy volume-id-derived attachment id is forbidden"
                .to_owned(),
        ));
    }
    if attachment.read_only {
        return Err(OperationServiceError::Invalid(
            "online AttachVolume only qualifies writable local raw data volumes".to_owned(),
        ));
    }
    if attachment.size_bytes.is_some() || attachment.seed_from.is_some() {
        return Err(OperationServiceError::Invalid(
            "online AttachVolume requires a clean existing volume; size_bytes/seed_from \
             provisioning and copy hints are not qualified"
                .to_owned(),
        ));
    }
    if !matches!(attachment.backend_class.as_deref(), None | Some("local")) {
        return Err(OperationServiceError::Invalid(
            "online AttachVolume only qualifies backend_class local".to_owned(),
        ));
    }
    if attachment.nfs_mount_path.is_some()
        || attachment.nfs_fsid.is_some()
        || attachment.migratable.is_some()
    {
        return Err(OperationServiceError::Invalid(
            "online AttachVolume must not carry an nfs/export/migration identity".to_owned(),
        ));
    }
    if let Some(image_type) = &attachment.image_type {
        if image_type != "raw" {
            return Err(OperationServiceError::Invalid(format!(
                "online AttachVolume only qualifies raw images, got image_type '{image_type}'"
            )));
        }
    }
    if attachment.direct.is_some() {
        return Err(OperationServiceError::Invalid(
            "online AttachVolume does not qualify direct/O_DIRECT attached hints".to_owned(),
        ));
    }
    let expected_locator = format!("{}.img", attachment.storage_ref);
    match attachment.locator.as_deref() {
        Some(locator) if locator == expected_locator => {}
        Some(locator) => {
            return Err(OperationServiceError::Invalid(format!(
                "online AttachVolume locator must be the canonical '{expected_locator}', got '{locator}'"
            )));
        }
        None => {
            return Err(OperationServiceError::Invalid(format!(
                "online AttachVolume requires the canonical locator '{expected_locator}'"
            )));
        }
    }
    Ok(())
}

/// ADR-053 O2c: static qualification for an explicit online NIC attach.
///
/// Online NIC attach is limited to a new access-mode attachment with canonical
/// safe colon-free ids, an explicit MAC/addressing, and an attachment id that
/// is not the legacy VM/network-derived identity. Unsupported network
/// modes/classes and durable VM/network state are enforced by the CP and store
/// at admission time.
fn validate_online_network_attach_attachment(
    vm_id: &VmId,
    attachment: &cellhv_core_types::NetworkAttachmentRef,
) -> Result<()> {
    cellhv_core_types::require_safe_id(vm_id.as_str(), "vm_id")
        .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
    let legacy_id = format!("{}-{}", vm_id.as_str(), attachment.network_ref);
    if attachment.attachment_id == attachment.network_ref
        || attachment.attachment_id == legacy_id
        || attachment.attachment_id == vm_id.as_str()
    {
        return Err(OperationServiceError::Invalid(
            "online AttachNetwork requires an explicit attachment_id not derived from vm/network \
             identity; the legacy derived attachment id is forbidden"
                .to_owned(),
        ));
    }
    if attachment.mac_address.is_none() {
        return Err(OperationServiceError::Invalid(
            "online AttachNetwork requires an explicit canonical MAC address".to_owned(),
        ));
    }
    let Some(addressing) = attachment.addressing.as_ref() else {
        return Err(OperationServiceError::Invalid(
            "online AttachNetwork requires explicit IPv4 addressing".to_owned(),
        ));
    };
    if addressing.cidr.trim().is_empty() || addressing.gateway.trim().is_empty() {
        return Err(OperationServiceError::Invalid(
            "online AttachNetwork requires complete explicit IPv4 addressing \
             (ip_address, cidr, gateway)"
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
        return Err(OperationServiceError::Invalid(
            "online AttachNetwork only qualifies access-mode network attachments".to_owned(),
        ));
    }
    Ok(())
}

const DELETE_VOLUME_BACKEND_CLASSES: &[&str] = &["local", "iscsi", "ceph", "lvm", "nfs"];
/// Core-managed detached snapshot deletion is qualified only for the local
/// carrier family. Non-local deletion remains available only through the
/// explicitly legacy path, whose behavior is unchanged.
const DELETE_SNAPSHOT_BACKEND_CLASSES: &[&str] = &["local", "local-file", "localdisk"];
const CREATE_VOLUME_BACKEND_CLASSES: &[&str] = &["local"];
const RESIZE_VOLUME_BACKEND_CLASSES: &[&str] = &["local"];
const RESTORE_VOLUME_BACKEND_CLASSES: &[&str] = &["local"];

fn validate_migration_operation_binding(submission: &SubmitMutation) -> Result<()> {
    match &submission.command {
        MutationCommand::MigrateVm {
            migration_id, role, ..
        } => {
            let expected = cellhv_core_types::migration_operation_id(migration_id, *role)
                .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
            if submission.operation_id != expected {
                return Err(OperationServiceError::Invalid(
                    "migration role operation id must equal migration:{id}:{role}".to_owned(),
                ));
            }
        }
        MutationCommand::CancelMigration {
            migration_id,
            target_role,
            target_operation_id,
            ..
        } => {
            let expected =
                cellhv_core_types::migration_cancel_operation_id(migration_id, *target_role)
                    .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
            if submission.operation_id != expected {
                return Err(OperationServiceError::Invalid(
                    "cancel migration operation id must equal migration:{id}:cancel:{role}"
                        .to_owned(),
                ));
            }
            let expected_target =
                cellhv_core_types::migration_operation_id(migration_id, *target_role)
                    .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
            if *target_operation_id != expected_target {
                return Err(OperationServiceError::Invalid(
                    "cancel target_operation_id must equal migration:{id}:{role}".to_owned(),
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

fn ensure_iso_media_or_boot_order_stopped(
    current: &VmDefinition,
    code: &'static str,
) -> Result<()> {
    if current.observed_power_state == ObservedPowerState::Unknown {
        let unobserved_code = if code.starts_with("BOOT_ORDER") {
            "BOOT_ORDER_VM_STATE_UNOBSERVED"
        } else {
            "ISO_MEDIA_VM_STATE_UNOBSERVED"
        };
        return Err(OperationServiceError::Refused {
            code: unobserved_code.to_owned(),
            reason: format!(
                "vm {} has no observed power state for stopped-only media/boot-order mutation",
                current.id
            ),
        });
    }
    let observed_stopped = matches!(
        current.observed_power_state,
        ObservedPowerState::Created | ObservedPowerState::Stopped
    );
    if current.requested_power_state != RequestedPowerState::Stopped || !observed_stopped {
        return Err(OperationServiceError::Refused {
            code: code.to_owned(),
            reason: format!(
                "vm {} must be durably stopped (desired Stopped and observed Created/Stopped; desired={:?}, observed={:?})",
                current.id, current.requested_power_state, current.observed_power_state
            ),
        });
    }
    Ok(())
}

fn validate_boot_order_input(ids: &[String]) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    for id in ids {
        cellhv_core_types::require_safe_id(id, "boot_order.attachment_id")
            .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
        if !seen.insert(id.as_str()) {
            return Err(OperationServiceError::Invalid(format!(
                "duplicate boot_order attachment_id {id}"
            )));
        }
    }
    Ok(())
}

/// Extract the coherent hugepage policy pair from optional Core tuning.
fn hugepage_policy_pair(
    tuning: Option<&cellhv_core_types::HypervisorTuning>,
) -> (Option<bool>, Option<u64>) {
    tuning
        .map(|tuning| (tuning.memory_hugepages, tuning.memory_hugepage_size_bytes))
        .unwrap_or((None, None))
}

/// Normalize optional tuning for the immutable-field comparison by clearing
/// the one mutable hugepage policy pair and treating absent tuning as the
/// default shape.
fn tuning_without_hugepages(
    tuning: Option<&cellhv_core_types::HypervisorTuning>,
) -> cellhv_core_types::HypervisorTuning {
    let mut normalized = tuning.cloned().unwrap_or_default();
    normalized.memory_hugepages = None;
    normalized.memory_hugepage_size_bytes = None;
    normalized
}

fn validate_submission_subject(submission: &SubmitMutation) -> Result<()> {
    match submission.command.subject() {
        OperationSubject::Vm(_) => {
            if submission.expected_vm_version.is_none() {
                return Err(OperationServiceError::Invalid(
                    "VM operations require an expected VM resource version".to_owned(),
                ));
            }
            match &submission.command {
                MutationCommand::AttachVolume {
                    vm_id,
                    attachment,
                    online,
                } => {
                    attachment
                        .validate()
                        .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
                    if *online {
                        validate_online_attach_attachment(vm_id, attachment)?;
                    }
                }
                MutationCommand::AttachNetwork {
                    vm_id,
                    attachment,
                    online,
                } => {
                    attachment
                        .validate()
                        .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
                    if *online {
                        validate_online_network_attach_attachment(vm_id, attachment)?;
                    }
                }
                MutationCommand::AttachIsoMedia { attachment, .. } => {
                    attachment
                        .validate()
                        .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
                }
                MutationCommand::DetachIsoMedia { attachment_id, .. } => {
                    cellhv_core_types::require_safe_network_attachment_id(
                        attachment_id,
                        "media.attachment_id",
                    )
                    .map_err(|error| OperationServiceError::Invalid(error.to_string()))?;
                }
                MutationCommand::UpdateBootOrder {
                    ordered_attachment_ids,
                    ..
                } => {
                    validate_boot_order_input(ordered_attachment_ids)?;
                }
                MutationCommand::MigrateVm {
                    migration_id,
                    vm_id,
                    role,
                    peer_node_id,
                    mode,
                    expected_placement_generation,
                    handoff_epoch,
                    receiver_url,
                    destination_vm_definition,
                    downtime_ms,
                    timeout_s,
                    timeout_strategy,
                    connections,
                    ..
                } => {
                    validate_migration_role(*role)?;
                    validate_migration_mode(*mode)?;
                    validate_migration_fields(
                        migration_id,
                        vm_id,
                        peer_node_id,
                        expected_placement_generation,
                        handoff_epoch,
                        receiver_url,
                    )?;
                    validate_migration_tuning(
                        *downtime_ms,
                        *timeout_s,
                        *timeout_strategy,
                        *connections,
                        receiver_url,
                    )?;
                    if let Some(version) = submission.expected_vm_version {
                        if i64::try_from(version.get()).is_err() {
                            return Err(OperationServiceError::Invalid(
                                "expected_vm_version must fit the signed journal column".to_owned(),
                            ));
                        }
                    }
                    if let Some(definition) = destination_vm_definition {
                        if *role != MigrationRole::Destination {
                            return Err(OperationServiceError::Invalid(
                                "destination_vm_definition_json is valid only for Core role=destination shared-storage migration".to_owned(),
                            ));
                        }
                        if definition.id != *vm_id {
                            return Err(OperationServiceError::Refused {
                                code: "MIGRATION_PRECONDITION_FAILED".to_owned(),
                                reason: "destination_vm_definition_json vm id differs from migration vm_id".to_owned(),
                            });
                        }
                        cellhv_core_types::validate_migration_definition(definition, "local")
                            .map_err(map_migration_definition_error)?;
                    }
                }
                MutationCommand::InjectNmiVm { vm_id } => {
                    require_strict_safe_id(vm_id.as_str(), "vm_id")?;
                }
                MutationCommand::CancelMigration {
                    migration_id,
                    vm_id,
                    target_operation_id,
                    expected_placement_generation,
                    handoff_epoch,
                    ..
                } => {
                    require_strict_safe_id(migration_id.as_str(), "migration_id")?;
                    require_strict_safe_id(vm_id.as_str(), "vm_id")?;
                    // `target_operation_id` is the deterministic role
                    // operation id (`migration:{id}:{role}`), validated by
                    // `validate_migration_operation_binding` above.
                    let _ = target_operation_id;
                    require_positive_generation(
                        *expected_placement_generation,
                        "expected_placement_generation",
                    )?;
                    require_positive_generation(*handoff_epoch, "handoff_epoch")?;
                }
                _ => {}
            }
            if let MutationCommand::RestoreSnapshot {
                vm_id,
                snapshot_path,
                expected_generation,
                restore_options,
            } = &submission.command
            {
                require_strict_safe_id(vm_id.as_str(), "vm_id")?;
                validate_restore_snapshot_path(snapshot_path)?;
                restore_options.validate().map_err(|error| {
                    OperationServiceError::Invalid(format!(
                        "invalid restore_options: {}: {}",
                        error.field, error.reason
                    ))
                })?;
                if expected_generation.get() == 0 {
                    return Err(OperationServiceError::Invalid(
                        "expected_generation must be greater than zero".to_owned(),
                    ));
                }
                if i64::try_from(expected_generation.get()).is_err() {
                    return Err(OperationServiceError::Invalid(format!(
                        "expected_generation must fit the signed journal column (1..={})",
                        i64::MAX
                    )));
                }
                // `expected_generation` is the caller-observed control-plane
                // desired generation fingerprint-bound in the command; it is
                // intentionally not compared to the Core CAS target in
                // `submission.expected_vm_version`. The generic VM-subject
                // check above still requires that CAS target to be present.
            }
        }
        OperationSubject::Volume(_) => {
            if submission.expected_vm_version.is_some() {
                return Err(OperationServiceError::Invalid(
                    "volume operations must not carry an expected VM resource version".to_owned(),
                ));
            }
            validate_volume_command(&submission.command, submission.operation_id.as_str())?;
        }
    }
    Ok(())
}

fn canonical_request(
    command: &MutationCommand,
    expected_vm_version: Option<ResourceVersion>,
) -> serde_json::Value {
    serde_json::json!({
        "command": command,
        "expected_vm_version": expected_vm_version,
    })
}

fn expected_next(version: ResourceVersion) -> Result<ResourceVersion> {
    version
        .next()
        .map_err(|error| OperationServiceError::Invalid(error.to_string()))
}

fn power_desired(
    store: &CoreStore,
    vm_id: &VmId,
    expected: ResourceVersion,
    requested: RequestedPowerState,
) -> Result<VmDefinition> {
    let mut current = store.get_vm(vm_id)?;
    current.requested_power_state = requested;
    current.resource_version = expected_next(expected)?;
    Ok(current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cellhv_core_store::{Acceptance, StoreError};
    use cellhv_core_types::{BootSpec, ComputeSpec, ObservedPowerState};
    use tempfile::TempDir;

    fn version(value: u64) -> ResourceVersion {
        ResourceVersion::new(value).unwrap()
    }

    #[test]
    fn canonical_request_round_trips_through_try_from_value() {
        let command = MutationCommand::CreateVm {
            definition: vm("roundtrip"),
        };
        let request = canonical_request(&command, Some(version(7)));
        let parsed = CanonicalRequest::try_from_value(&request).unwrap().unwrap();
        assert_eq!(parsed.command, command);
        assert_eq!(parsed.expected_vm_version, serde_json::json!(7));
    }

    #[tokio::test]
    async fn disconnected_authority_handle_fails_promptly_without_blocking() {
        // The test-support handle is never connected (receiver dropped), so
        // every call must fail immediately with Unavailable — never block or
        // panic. Routing branches that only inspect `is_some()` (the M2.2b
        // core-managed fail-closed gates) rely on this in dependent crates.
        let handle = AuthorityHandle::disconnected();
        let err = handle.vms().await.unwrap_err();
        assert!(
            matches!(err, AuthorityActorError::Unavailable),
            "got: {err:?}"
        );
        let id = cellhv_core_types::OperationId::new("op-disconnected").unwrap();
        let err2 = handle.operation(id).await.unwrap_err();
        assert!(
            matches!(err2, AuthorityActorError::Unavailable),
            "got: {err2:?}"
        );
    }

    #[test]
    fn canonical_request_rejects_non_envelope_shapes_without_panicking() {
        // Non-object values are not a canonical envelope at all.
        assert!(matches!(
            CanonicalRequest::try_from_value(&serde_json::json!("not-an-object")),
            Ok(None)
        ));
        assert!(matches!(
            CanonicalRequest::try_from_value(&serde_json::json!(null)),
            Ok(None)
        ));
        assert!(matches!(
            CanonicalRequest::try_from_value(&serde_json::json!([1, 2, 3])),
            Ok(None)
        ));
        // Object but not an envelope: an unknown field trips deny_unknown_fields.
        assert!(CanonicalRequest::try_from_value(&serde_json::json!({"bogus": 1})).is_err());
        // Envelope with a command that is not a parseable MutationCommand.
        assert!(CanonicalRequest::try_from_value(&serde_json::json!({
            "command": {"not_a_command": {}},
            "expected_vm_version": 1,
        }))
        .is_err());
        // Envelope missing expected_vm_version (required, no default).
        assert!(CanonicalRequest::try_from_value(&serde_json::json!({
            "command": {"create_vm": {"definition": {}}},
        }))
        .is_err());
    }

    #[test]
    fn attempt_tokens_have_one_canonical_visible_ascii_form() {
        assert_eq!(
            AttemptToken::new("token-._:~").unwrap().as_str(),
            "token-._:~"
        );
        for invalid in ["", " leading", "trailing ", "line\nbreak"] {
            assert!(AttemptToken::new(invalid).is_err(), "accepted {invalid:?}");
        }
        assert!(AttemptToken::new("x".repeat(128)).is_ok());
        assert!(AttemptToken::new("x".repeat(129)).is_err());
        assert!(AttemptToken::new("café").is_err());
    }

    fn vm(id: &str) -> VmDefinition {
        VmDefinition {
            balloon: None,
            id: VmId::new(id).unwrap(),

            display_name: None,
            description: None,
            labels: std::collections::BTreeMap::new(),
            name: format!("vm-{id}"),
            boot: BootSpec::new("/kernel").unwrap(),
            compute: ComputeSpec::new(2, 1024).unwrap(),
            storage: vec![],
            networks: vec![],
            requested_power_state: RequestedPowerState::Stopped,
            observed_power_state: ObservedPowerState::Unknown,
            resource_version: version(1),
            cloud_init_userdata: None,
            hypervisor_tuning: None,
            vsock: None,
            platform: None,
            media: Vec::new(),
            boot_order: Vec::new(),
        }
    }

    fn submission(
        command: MutationCommand,
        operation: &str,
        key: &str,
        expected: u64,
    ) -> SubmitMutation {
        SubmitMutation {
            operation_id: OperationId::new(operation).unwrap(),
            idempotency_scope: "local-api".to_owned(),
            idempotency_key: IdempotencyKey::new(key).unwrap(),
            expected_vm_version: Some(version(expected)),
            metadata: OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "external-test".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            },
            command,
        }
    }

    fn service() -> (TempDir, std::path::PathBuf, OperationService) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("core.db");
        let store = CoreStore::create_new(&path).unwrap();
        (dir, path, OperationService::new(store))
    }

    #[test]
    fn migration_store_error_mapping_uses_exact_contract_allowlist() {
        for (code, reason) in [
            (
                "MIGRATION_PAUSE_FIRST_UNSUPPORTED",
                "pause_first=true is not supported with mode=shared_storage_memory",
            ),
            (
                "MIGRATION_NETWORK_UNISOLATED",
                "receiver_url \"tcp://127.0.0.1:49152\" must name a routable migration address",
            ),
            (
                "MIGRATION_PRECONDITION_FAILED",
                "cancellation target operation differs from the durable marker",
            ),
            (
                "MIGRATION_TLS_UNSUPPORTED",
                "node agent does not advertise live-migration.memory-stream-tls",
            ),
            (
                "MIGRATION_TLS_MATERIAL_MISSING",
                "migration TLS material is absent",
            ),
            (
                "MIGRATION_TLS_MATERIAL_INVALID",
                "migration TLS material is malformed",
            ),
            (
                "MIGRATION_TLS_MATERIAL_EXPIRED",
                "migration TLS material is expired",
            ),
            (
                "MIGRATION_TLS_TRUST_MISMATCH",
                "migration TLS trust mismatch",
            ),
            ("INJECT_NMI_VM_NOT_FOUND", "vm vm-missing was not found"),
            (
                "INJECT_NMI_VM_STATE_UNOBSERVED",
                "vm vm-unknown has no observed power state",
            ),
            (
                "INJECT_NMI_VM_NOT_RUNNING",
                "vm vm-stopped must have desired and observed power state running",
            ),
        ] {
            let mapped =
                map_migration_store_error(StoreError::InvalidDomain(format!("{code}: {reason}")));
            assert!(matches!(
                mapped,
                OperationServiceError::Refused { code: mapped_code, reason: mapped_reason }
                    if mapped_code == code && mapped_reason == reason
            ));
        }
        for message in [
            "MIGRATION_UNKNOWN_PREFIX: unknown store code must stay a store error",
            "MIGRATION_CUTOVER_UNKNOWN: runtime-only code must stay a store error",
            "MIGRATION_: empty code must stay a store error",
            "not a coded migration refusal",
        ] {
            let mapped = map_migration_store_error(StoreError::InvalidDomain(message.to_owned()));
            match mapped {
                OperationServiceError::Store(StoreError::InvalidDomain(inner)) => {
                    assert_eq!(inner, message);
                }
                other => panic!("expected Store(InvalidDomain) for {message:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn create_is_durable_before_returning() {
        let (_dir, path, mut service) = service();
        let accepted = service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op-1",
                "key-1",
                1,
            ))
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        drop(service);
        let reopened = CoreStore::open_existing(&path).unwrap();
        assert_eq!(reopened.get_vm(&VmId::new("a").unwrap()).unwrap(), vm("a"));
        let entry = reopened
            .operation_entry(&OperationId::new("op-1").unwrap())
            .unwrap();
        assert_eq!(entry.operation.status, OperationStatus::Accepted);
        assert_eq!(
            entry.request_metadata,
            Some(OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "external-test".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            })
        );
    }

    /// #1070: the startup retirement guard must see an accepted create even
    /// when it has fallen outside the bounded `operations()` listing window,
    /// and must not confuse another VM's operation with this VM's.
    #[test]
    fn has_non_terminal_vm_operation_is_not_bounded_by_the_listing_window() {
        let (_dir, _path, mut service) = service();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op-0000-target",
                "key-target",
                1,
            ))
            .unwrap();

        // Push the target out of `operations()`' newest-N window. The target
        // was inserted first (oldest accepted_at) and its id sorts below every
        // filler id, so the boundary is unambiguous even on a timestamp tie.
        for index in 0..=MAX_LISTED_OPERATIONS {
            let id = format!("filler-{index}");
            service
                .submit(submission(
                    MutationCommand::CreateVm {
                        definition: vm(&id),
                    },
                    &format!("op-1-{index:04}"),
                    &format!("key-1-{index}"),
                    1,
                ))
                .unwrap();
        }

        let listed = service.operations().unwrap();
        assert_eq!(listed.len(), MAX_LISTED_OPERATIONS as usize);
        assert!(
            !listed
                .iter()
                .any(|entry| entry.operation.id.as_str() == "op-0000-target"),
            "the target operation must be outside the bounded listing window"
        );
        assert!(
            service.has_non_terminal_vm_operation("a").unwrap(),
            "the purpose-built query must see the in-flight create outside the window"
        );
        assert!(!service.has_non_terminal_vm_operation("b").unwrap());
    }

    /// #706/E04 review: `SnapshotVm` does not change desired state, but the
    /// journal must still refuse a stale or missing generation at the service
    /// boundary (the store re-checks under its write lock). Neither rejection
    /// may journal an operation.
    #[test]
    fn snapshot_vm_rejects_stale_or_missing_vm_before_journaling() {
        let (_dir, _path, mut service) = service();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "create-1",
                "create-key",
                1,
            ))
            .unwrap();

        let stale = service
            .submit(submission(
                MutationCommand::SnapshotVm {
                    vm_id: VmId::new("a").unwrap(),
                    snapshot_name: "snap-1".to_owned(),
                },
                "snap-stale",
                "snap-stale-key",
                2,
            ))
            .unwrap_err();
        assert!(
            matches!(
                stale,
                OperationServiceError::Store(StoreError::StaleVersion {
                    kind: "vm",
                    expected: 2,
                    actual: 1,
                    ..
                })
            ),
            "expected stale-version rejection, got {stale:?}"
        );

        let missing = service
            .submit(submission(
                MutationCommand::SnapshotVm {
                    vm_id: VmId::new("missing").unwrap(),
                    snapshot_name: "snap-1".to_owned(),
                },
                "snap-missing",
                "snap-missing-key",
                1,
            ))
            .unwrap_err();
        assert!(
            matches!(
                missing,
                OperationServiceError::Store(StoreError::NotFound { kind: "vm", .. })
            ),
            "expected missing-VM rejection, got {missing:?}"
        );

        for operation in ["snap-stale", "snap-missing"] {
            assert!(
                service
                    .operation(&OperationId::new(operation).unwrap())
                    .is_err(),
                "{operation} must not be journaled after a subject check failure"
            );
        }
    }

    /// E04 P5-C3: structural destination validation happens at the journal
    /// boundary, before any row is written. Traversal, empty, malformed, and
    /// unsafe leaf values are refused; a safe relative name or an absolute
    /// path with a safe leaf still journals.
    #[test]
    fn snapshot_vm_rejects_invalid_destination_before_journaling() {
        let (_dir, _path, mut service) = service();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "create-1",
                "create-key",
                1,
            ))
            .unwrap();

        for (index, destination) in [
            "",
            "../escape",
            "a/b",
            ".",
            "..",
            "bad\\name",
            "/var//snap",
            "/var/./snap",
            "/var/snap/",
            "bad name",
            "/tmp/bad name",
        ]
        .into_iter()
        .enumerate()
        {
            let operation = format!("snap-invalid-{index}");
            let key = format!("snap-invalid-key-{index}");
            let error = service
                .submit(submission(
                    MutationCommand::SnapshotVm {
                        vm_id: VmId::new("a").unwrap(),
                        snapshot_name: destination.to_owned(),
                    },
                    &operation,
                    &key,
                    1,
                ))
                .unwrap_err();
            assert!(
                matches!(error, OperationServiceError::Invalid(_)),
                "{destination:?} must be refused as Invalid, got {error:?}"
            );
            assert!(
                service
                    .operation(&OperationId::new(operation.clone()).unwrap())
                    .is_err(),
                "{operation} must not be journaled after destination refusal"
            );
        }

        for (index, destination) in [
            "snap-valid-relative",
            "/var/lib/chv/vms/a/snapshots/snap-valid-absolute",
        ]
        .into_iter()
        .enumerate()
        {
            let operation = format!("snap-valid-{index}");
            let key = format!("snap-valid-key-{index}");
            let accepted = service
                .submit(submission(
                    MutationCommand::SnapshotVm {
                        vm_id: VmId::new("a").unwrap(),
                        snapshot_name: destination.to_owned(),
                    },
                    &operation,
                    &key,
                    1,
                ))
                .expect("a safe relative or absolute destination must journal");
            assert_eq!(accepted.disposition, Acceptance::Accepted);
            let entry = service
                .operation(&OperationId::new(operation).unwrap())
                .unwrap();
            assert_eq!(entry.operation.kind, OperationKind::SnapshotVm);
            assert_eq!(entry.operation.status, OperationStatus::Accepted);
        }
    }

    /// E04 P5-C3: a running SnapshotVm at restart is in doubt. No durable
    /// paused marker exists yet, so restart classification must surface it as
    /// InspectRequired (never Ready and never an automatic retry), keep it
    /// Running until an explicit operator resolution, and then terminalize it
    /// out of the restart set.
    #[test]
    fn snapshot_vm_restart_requires_inspection_then_operator_resolution() {
        let (_dir, _path, mut service) = service();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "create-1",
                "create-key",
                1,
            ))
            .unwrap();
        service
            .submit(submission(
                MutationCommand::SnapshotVm {
                    vm_id: VmId::new("a").unwrap(),
                    snapshot_name: "snap-restart".to_owned(),
                },
                "snap-restart",
                "snap-restart-key",
                1,
            ))
            .unwrap();
        let id = OperationId::new("snap-restart").unwrap();
        let token = AttemptToken::new("snap-attempt").unwrap();
        service.claim_attempt(&id, &token).unwrap();

        let in_flight = service.restart_operations().unwrap();
        assert!(
            in_flight
                .iter()
                .all(|operation| operation.entry.operation.id != id),
            "unmarked running snapshot is in flight in this process"
        );

        let classified = service.classify_restart_interrupted_operations().unwrap();
        assert_eq!(classified, vec![id.clone()]);
        let pending = service.restart_operations().unwrap();
        let snapshot = pending
            .iter()
            .find(|operation| operation.entry.operation.id == id)
            .expect("snapshot must be reported by restart classification");
        assert_eq!(
            snapshot.disposition,
            RestartDisposition::InspectRequired,
            "a crashed running snapshot must be inspected, not retried or auto-resumed"
        );
        assert!(snapshot.recovery_assessment.is_some());

        let entry = service.operation(&id).unwrap();
        assert_eq!(entry.operation.kind, OperationKind::SnapshotVm);
        assert_eq!(entry.operation.status, OperationStatus::Running);
        assert!(entry.recovery_assessment.is_some());

        let resolved = service
            .resolve_inspect_required(&id, false, "operator verified snapshot status")
            .unwrap();
        assert_eq!(resolved.disposition, CompletionDisposition::Applied);
        assert_eq!(resolved.entry.operation.status, OperationStatus::Failed);
        assert_eq!(
            resolved
                .entry
                .error
                .as_ref()
                .and_then(|error| error.get("code"))
                .and_then(serde_json::Value::as_str),
            Some("OPERATOR_RESOLUTION")
        );
        let pending = service.restart_operations().unwrap();
        assert!(
            pending
                .iter()
                .all(|operation| operation.entry.operation.id != id),
            "resolved snapshot must be terminal and leave the restart set"
        );
    }

    #[test]
    fn inject_nmi_vm_rejects_unsafe_vm_id_before_journaling() {
        let (_dir, _path, mut service) = service();
        for (index, raw) in ["bad/vm", "../vm", "vm:bad", "bad vm"]
            .into_iter()
            .enumerate()
        {
            let operation = format!("nmi-bad-id-{index}");
            let key = format!("nmi-bad-id-key-{index}");
            let error = service
                .submit(submission(
                    MutationCommand::InjectNmiVm {
                        vm_id: VmId::new(raw).unwrap(),
                    },
                    &operation,
                    &key,
                    1,
                ))
                .unwrap_err();
            assert!(
                matches!(error, OperationServiceError::Invalid(_)),
                "{raw:?} must be refused as Invalid, got {error:?}"
            );
            assert!(
                service
                    .operation(&OperationId::new(operation).unwrap())
                    .is_err(),
                "unsafe vm_id must not journal an operation"
            );
        }
    }

    #[test]
    fn inject_nmi_vm_accepts_journal_only_replays_and_preserves_vm_version() {
        let (_dir, _path, mut service) = service();
        let (vm_id, vm_version, _) = running_vm(&mut service, "nmi-running");
        let command = MutationCommand::InjectNmiVm {
            vm_id: vm_id.clone(),
        };
        let before = service.vm(&vm_id).unwrap();
        let canonical = canonical_request(&command, Some(version(vm_version)));

        let accepted = service
            .submit(submission(
                command.clone(),
                "nmi-1",
                "nmi-key-1",
                vm_version,
            ))
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.operation.kind, OperationKind::InjectNmiVm);
        assert_eq!(
            accepted.operation.subject,
            OperationSubject::Vm(vm_id.clone())
        );
        assert_eq!(accepted.operation.vm_id(), Some(&vm_id));
        assert_eq!(accepted.operation.status, OperationStatus::Accepted);
        assert_eq!(accepted.accepted_resource_version, version(vm_version));

        // Journal-only: no desired-state write and no VM version bump.
        assert_eq!(
            service.vm(&vm_id).unwrap(),
            before,
            "NMI acceptance must not mutate the VM desired state"
        );
        let entry = service
            .operation(&OperationId::new("nmi-1").unwrap())
            .unwrap();
        assert_eq!(entry.request, canonical);
        assert_eq!(
            entry.request["command"]["command"],
            serde_json::json!("inject_nmi_vm")
        );
        assert_eq!(
            entry.request["command"]["vm_id"],
            serde_json::json!(vm_id.as_str())
        );
        assert_eq!(
            entry.request["expected_vm_version"],
            serde_json::json!(vm_version)
        );

        // Exact replay converges on the same operation and version.
        let replay = service
            .submit(submission(
                command.clone(),
                "nmi-1-replay",
                "nmi-key-1",
                vm_version,
            ))
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id, accepted.operation.id);
        assert_eq!(replay.accepted_resource_version, version(vm_version));
        assert_eq!(service.vm(&vm_id).unwrap(), before);

        // Reusing the idempotency key for a different NMI target conflicts.
        let (other_id, other_version, _) = running_vm(&mut service, "nmi-other");
        let conflict = service
            .submit(submission(
                MutationCommand::InjectNmiVm { vm_id: other_id },
                "nmi-conflict",
                "nmi-key-1",
                other_version,
            ))
            .unwrap_err();
        assert!(
            matches!(
                conflict,
                OperationServiceError::Store(StoreError::IdempotencyConflict { .. })
            ),
            "expected idempotency conflict, got {conflict:?}"
        );
    }

    #[test]
    fn inject_nmi_vm_requires_running_observed_vm_and_strict_generation() {
        let (_dir, _path, mut service) = service();
        let refuse = |service: &mut OperationService,
                      label: &str,
                      command: MutationCommand,
                      expected: u64,
                      code: &str| {
            let operation = format!("nmi-{label}");
            let error = service
                .submit(submission(
                    command,
                    &operation,
                    &format!("{operation}-key"),
                    expected,
                ))
                .expect_err(label);
            assert!(
                matches!(&error, OperationServiceError::Refused { code: actual, .. } if actual == code),
                "{label} must refuse with {code}, got {error:?}"
            );
            assert!(
                service
                    .operation(&OperationId::new(operation).unwrap())
                    .is_err(),
                "{label} refusal must not journal an operation"
            );
        };
        let refuse_missing =
            |service: &mut OperationService, label: &str, vm_id: &VmId, expected: u64| {
                let operation = format!("nmi-{label}");
                let error = service
                    .submit(submission(
                        MutationCommand::InjectNmiVm {
                            vm_id: vm_id.clone(),
                        },
                        &operation,
                        &format!("{operation}-key"),
                        expected,
                    ))
                    .expect_err(label);
                assert!(
                    matches!(
                        &error,
                        OperationServiceError::Refused { code, .. }
                            if code == "INJECT_NMI_VM_NOT_FOUND"
                    ),
                    "{label} must refuse with typed missing VM, got {error:?}"
                );
                assert!(
                    service
                        .operation(&OperationId::new(operation).unwrap())
                        .is_err(),
                    "{label} refusal must not journal an operation"
                );
            };

        // Missing target VM.
        refuse_missing(
            &mut service,
            "missing",
            &VmId::new("vm-missing").unwrap(),
            1,
        );

        // Stale expected version against a genuinely running VM.
        let (running_id, running_version, _) = running_vm(&mut service, "nmi-stale");
        let stale = service
            .submit(submission(
                MutationCommand::InjectNmiVm {
                    vm_id: running_id.clone(),
                },
                "nmi-stale",
                "nmi-stale-key",
                running_version + 1,
            ))
            .unwrap_err();
        assert!(
            matches!(
                stale,
                OperationServiceError::Store(StoreError::StaleVersion {
                    kind: "vm",
                    expected,
                    actual,
                    ..
                }) if expected == running_version + 1 && actual == running_version
            ),
            "expected stale-version rejection, got {stale:?}"
        );
        assert!(
            service
                .operation(&OperationId::new("nmi-stale").unwrap())
                .is_err(),
            "stale NMI refusal must not journal an operation"
        );

        // Unknown observed state fails closed, even before checking desired
        // power state.
        let unknown_id = VmId::new("vm-nmi-unknown").unwrap();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("vm-nmi-unknown"),
                },
                "create-nmi-unknown",
                "create-nmi-unknown-key",
                1,
            ))
            .unwrap();
        refuse(
            &mut service,
            "unknown",
            MutationCommand::InjectNmiVm { vm_id: unknown_id },
            1,
            "INJECT_NMI_VM_STATE_UNOBSERVED",
        );

        // Desired Stopped but observed Running is still refused.
        let desired_stopped = VmId::new("vm-nmi-desired-stopped").unwrap();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("vm-nmi-desired-stopped"),
                },
                "create-nmi-desired-stopped",
                "create-nmi-desired-stopped-key",
                1,
            ))
            .unwrap();
        service
            .persist_observed_vm_state(&desired_stopped, ObservedPowerState::Running)
            .unwrap();
        refuse(
            &mut service,
            "desired-stopped",
            MutationCommand::InjectNmiVm {
                vm_id: desired_stopped,
            },
            1,
            "INJECT_NMI_VM_NOT_RUNNING",
        );

        // Desired Running with every non-Running observed state is refused;
        // Unknown keeps its distinct unobserved code.
        for (label, observed, code) in [
            (
                "stopped",
                ObservedPowerState::Stopped,
                "INJECT_NMI_VM_NOT_RUNNING",
            ),
            (
                "paused",
                ObservedPowerState::Paused,
                "INJECT_NMI_VM_NOT_RUNNING",
            ),
            (
                "created",
                ObservedPowerState::Created,
                "INJECT_NMI_VM_NOT_RUNNING",
            ),
            (
                "failed",
                ObservedPowerState::Failed,
                "INJECT_NMI_VM_NOT_RUNNING",
            ),
            (
                "unknown-running",
                ObservedPowerState::Unknown,
                "INJECT_NMI_VM_STATE_UNOBSERVED",
            ),
        ] {
            let id = format!("vm-nmi-obs-{label}");
            let vm_id = VmId::new(&id).unwrap();
            service
                .submit(submission(
                    MutationCommand::CreateVm {
                        definition: vm(&id),
                    },
                    &format!("create-nmi-obs-{label}"),
                    &format!("create-nmi-obs-{label}-key"),
                    1,
                ))
                .unwrap();
            service
                .persist_observed_vm_state(&vm_id, ObservedPowerState::Running)
                .unwrap();
            service
                .submit(submission(
                    MutationCommand::StartVm {
                        vm_id: vm_id.clone(),
                    },
                    &format!("start-nmi-obs-{label}"),
                    &format!("start-nmi-obs-{label}-key"),
                    1,
                ))
                .unwrap();
            service.persist_observed_vm_state(&vm_id, observed).unwrap();
            refuse(
                &mut service,
                &format!("obs-{label}"),
                MutationCommand::InjectNmiVm { vm_id },
                2,
                code,
            );
        }

        // Desired Paused while observed Running is refused.
        let paused_id = VmId::new("vm-nmi-desired-paused").unwrap();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("vm-nmi-desired-paused"),
                },
                "create-nmi-desired-paused",
                "create-nmi-desired-paused-key",
                1,
            ))
            .unwrap();
        service
            .persist_observed_vm_state(&paused_id, ObservedPowerState::Running)
            .unwrap();
        service
            .submit(submission(
                MutationCommand::StartVm {
                    vm_id: paused_id.clone(),
                },
                "start-nmi-desired-paused",
                "start-nmi-desired-paused-key",
                1,
            ))
            .unwrap();
        service
            .submit(submission(
                MutationCommand::PauseVm {
                    vm_id: paused_id.clone(),
                },
                "pause-nmi-desired-paused",
                "pause-nmi-desired-paused-key",
                2,
            ))
            .unwrap();
        refuse(
            &mut service,
            "desired-paused",
            MutationCommand::InjectNmiVm { vm_id: paused_id },
            3,
            "INJECT_NMI_VM_NOT_RUNNING",
        );
    }

    #[test]
    fn inject_nmi_vm_restart_requires_inspection_and_never_replays() {
        let (_dir, _path, mut service) = service();
        let (vm_id, vm_version, _) = running_vm(&mut service, "nmi-restart");
        let before = service.vm(&vm_id).unwrap();
        let accepted = service
            .submit(submission(
                MutationCommand::InjectNmiVm {
                    vm_id: vm_id.clone(),
                },
                "nmi-restart",
                "nmi-restart-key",
                vm_version,
            ))
            .unwrap();
        let id = accepted.operation.id;
        let token = AttemptToken::new("nmi-attempt").unwrap();
        assert!(matches!(
            service.claim_attempt(&id, &token).unwrap(),
            ClaimResult::Acquired(_)
        ));

        let in_flight = service.restart_operations().unwrap();
        assert!(
            in_flight
                .iter()
                .all(|operation| operation.entry.operation.id != id),
            "unmarked running NMI is in flight in this process"
        );

        let classified = service.classify_restart_interrupted_operations().unwrap();
        assert_eq!(classified, vec![id.clone()]);
        let pending = service.restart_operations().unwrap();
        let snapshot = pending
            .iter()
            .find(|operation| operation.entry.operation.id == id)
            .expect("NMI must be reported by restart classification");
        assert_eq!(
            snapshot.disposition,
            RestartDisposition::InspectRequired,
            "a crashed running NMI must be inspected and never replayed"
        );
        assert!(snapshot.recovery_assessment.is_some());

        let entry = service.operation(&id).unwrap();
        assert_eq!(entry.operation.kind, OperationKind::InjectNmiVm);
        assert_eq!(entry.operation.status, OperationStatus::Running);
        assert!(entry.recovery_assessment.is_some());
        assert_eq!(
            service.vm(&vm_id).unwrap(),
            before,
            "restart classification must not mutate the VM"
        );

        // No automatic re-claim/replay is possible while InspectRequired.
        let replay = service
            .claim_attempt(&id, &AttemptToken::new("nmi-replay-attempt").unwrap())
            .unwrap_err();
        assert!(
            matches!(
                replay,
                OperationServiceError::Store(StoreError::Conflict {
                    kind: "operation",
                    ..
                })
            ),
            "Inspected NMI must not be re-claimed, got {replay:?}"
        );
    }

    #[test]
    fn legacy_submit_requires_a_legacy_generation() {
        let (_dir, _path, mut service) = service();
        let without_generation = SubmitMutation {
            operation_id: OperationId::new(
                "legacy:control-plane-node.v1:node:6:node-a:vm:4:vm-a:operation:5:op-42",
            )
            .unwrap(),
            metadata: OperationRequestMetadata {
                requested_by: "legacy-requester".to_owned(),
                external_operation_id: "op-42".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            },
            ..submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "legacy:ignore",
                "legacy-no-generation",
                1,
            )
        };
        let error = service.submit(without_generation).unwrap_err();
        assert!(matches!(error, OperationServiceError::Invalid(_)));

        let with_generation = SubmitMutation {
            operation_id: OperationId::new(
                "legacy:control-plane-node.v1:node:6:node-a:vm:4:vm-a:operation:5:op-42",
            )
            .unwrap(),
            metadata: OperationRequestMetadata {
                requested_by: "legacy-requester".to_owned(),
                external_operation_id: "op-42".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: Some(1),
            },
            ..submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "legacy:overwritten",
                "legacy-with-generation",
                1,
            )
        };
        let accepted = service.submit(with_generation).unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(
            accepted.operation.id.as_str(),
            "legacy:control-plane-node.v1:node:6:node-a:vm:4:vm-a:operation:5:op-42"
        );
    }

    /// #801: a lifecycle submission whose control-plane generation is below
    /// the VM's journaled high-water mark is a late older RPC that a newer
    /// accepted mutation already superseded. Its arrival-time version probe
    /// reads the POST-newer version, so the version CAS alone would accept
    /// it and regress the desired state; the generation fence must refuse it
    /// with a precondition and leave the newer intent intact.
    #[test]
    fn superseded_legacy_generation_is_refused_without_touching_desired_state() {
        let (_dir, _path, mut service) = service();
        let vm_id = VmId::new("a").unwrap();
        let legacy =
            |command, operation: &str, key: &str, expected: u64, generation: u64| SubmitMutation {
                operation_id: OperationId::new(operation).unwrap(),
                metadata: OperationRequestMetadata {
                    requested_by: "legacy-requester".to_owned(),
                    external_operation_id: operation.to_owned(),
                    request_unix_ms: 1_700_000_000_000,
                    legacy_generation: Some(generation),
                },
                ..submission(command, operation, key, expected)
            };

        // gen 5 create, then the newer gen 9 stop (version 1 -> 2).
        service
            .submit(legacy(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op-create",
                "key-create",
                1,
                5,
            ))
            .unwrap();
        service
            .submit(legacy(
                MutationCommand::StopVm {
                    vm_id: vm_id.clone(),
                },
                "op-stop",
                "key-stop",
                1,
                9,
            ))
            .unwrap();

        // The late older start (gen 7) probes the post-stop version (2), so
        // its CAS would pass; only the generation fence stops it.
        let error = service
            .submit(legacy(
                MutationCommand::StartVm {
                    vm_id: vm_id.clone(),
                },
                "op-stale-start",
                "key-stale-start",
                2,
                7,
            ))
            .unwrap_err();
        assert!(
            matches!(
                error,
                OperationServiceError::Store(StoreError::StaleGeneration {
                    offered: 7,
                    journaled: 9,
                    ..
                })
            ),
            "unexpected: {error:?}"
        );
        assert_eq!(error.class(), ErrorClass::Precondition);
        assert_eq!(
            service.vm(&vm_id).unwrap().requested_power_state,
            RequestedPowerState::Stopped,
            "the superseded start must not regress the newer stop"
        );
    }

    #[test]
    fn replay_returns_original_and_changed_request_conflicts() {
        let (_dir, _path, mut service) = service();
        let first = submission(
            MutationCommand::CreateVm {
                definition: vm("a"),
            },
            "op-1",
            "key",
            1,
        );
        service.submit(first).unwrap();
        // A retry of the same scope/key with DIFFERENT metadata must replay the
        // original operation and must not overwrite its journaled metadata.
        let replay = service
            .submit(SubmitMutation {
                metadata: OperationRequestMetadata {
                    requested_by: "changed-requester".to_owned(),
                    external_operation_id: "changed-external".to_owned(),
                    request_unix_ms: 1_800_000_000_000,
                    legacy_generation: None,
                },
                ..submission(
                    MutationCommand::CreateVm {
                        definition: vm("a"),
                    },
                    "op-2",
                    "key",
                    1,
                )
            })
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id.as_str(), "op-1");
        let original = service
            .operation(&OperationId::new("op-1").unwrap())
            .unwrap();
        assert_eq!(
            original.request_metadata,
            Some(OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "external-test".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            })
        );
        let replayed = service.operation(&replay.operation.id).unwrap();
        assert_eq!(replayed.request_metadata, original.request_metadata);
        let error = service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("b"),
                },
                "op-3",
                "key",
                1,
            ))
            .unwrap_err();
        assert!(matches!(
            error,
            OperationServiceError::Store(StoreError::IdempotencyConflict { .. })
        ));
        let precondition_conflict = service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op-4",
                "key",
                2,
            ))
            .unwrap_err();
        assert!(matches!(
            precondition_conflict,
            OperationServiceError::Store(StoreError::IdempotencyConflict { .. })
        ));
    }

    #[test]
    fn stale_power_request_does_not_reserve_state_or_journal() {
        let (_dir, _path, mut service) = service();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op-1",
                "create",
                1,
            ))
            .unwrap();
        let error = service
            .submit(submission(
                MutationCommand::StartVm {
                    vm_id: VmId::new("a").unwrap(),
                },
                "op-2",
                "start",
                2,
            ))
            .unwrap_err();
        assert!(matches!(
            error,
            OperationServiceError::Store(StoreError::StaleVersion { .. })
        ));
        assert!(matches!(
            service.operation(&OperationId::new("op-2").unwrap()),
            Err(OperationServiceError::Store(StoreError::NotFound { .. }))
        ));
        assert_eq!(
            service
                .vm(&VmId::new("a").unwrap())
                .unwrap()
                .resource_version,
            version(1)
        );
    }

    #[test]
    fn power_actions_update_only_requested_state_and_version() {
        let (_dir, _path, mut service) = service();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op-1",
                "create",
                1,
            ))
            .unwrap();
        service
            .submit(submission(
                MutationCommand::StartVm {
                    vm_id: VmId::new("a").unwrap(),
                },
                "op-2",
                "start",
                1,
            ))
            .unwrap();
        let current = service.vm(&VmId::new("a").unwrap()).unwrap();
        assert_eq!(current.requested_power_state, RequestedPowerState::Running);
        assert_eq!(current.observed_power_state, ObservedPowerState::Unknown);
        assert_eq!(current.resource_version, version(2));
    }

    #[test]
    fn power_replay_survives_the_version_reserved_by_first_acceptance() {
        let (_dir, _path, mut service) = service();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op-1",
                "create",
                1,
            ))
            .unwrap();
        let command = MutationCommand::StartVm {
            vm_id: VmId::new("a").unwrap(),
        };
        service
            .submit(submission(command.clone(), "op-2", "start", 1))
            .unwrap();
        let replay = service
            .submit(submission(command, "op-3", "start", 1))
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id.as_str(), "op-2");
    }

    #[test]
    fn exact_replay_resolves_after_vm_is_tombstoned() {
        let (_dir, _path, mut service) = service();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op-1",
                "create",
                1,
            ))
            .unwrap();
        let start = MutationCommand::StartVm {
            vm_id: VmId::new("a").unwrap(),
        };
        service
            .submit(submission(start.clone(), "op-2", "start", 1))
            .unwrap();
        service
            .submit(submission(
                MutationCommand::DeleteVm {
                    vm_id: VmId::new("a").unwrap(),
                },
                "op-3",
                "delete",
                2,
            ))
            .unwrap();
        let replay = service
            .submit(submission(start, "ignored", "start", 1))
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id.as_str(), "op-2");
    }

    /// #1070 residual: accept-time tombstones are the authority evidence
    /// that a runtime directory plus its volume backing belong to a normal
    /// Core-managed delete. Expose them as retained ids, while keeping them
    /// out of the live VM listing. A failed/in-flight delete is intentionally
    /// protected too: reclamation is the explicit #974 path, never startup
    /// guessing from directory shape.
    #[test]
    fn delete_tombstones_are_retained_runtime_owners() {
        let (_dir, _path, mut service) = service();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("deleted"),
                },
                "op-create-deleted",
                "create-deleted",
                1,
            ))
            .unwrap();
        service
            .submit(submission(
                MutationCommand::DeleteVm {
                    vm_id: VmId::new("deleted").unwrap(),
                },
                "op-delete-deleted",
                "delete-deleted",
                1,
            ))
            .unwrap();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("live"),
                },
                "op-create-live",
                "create-live",
                1,
            ))
            .unwrap();

        assert_eq!(
            service
                .vms()
                .unwrap()
                .into_iter()
                .map(|definition| definition.id.to_string())
                .collect::<Vec<_>>(),
            vec!["live".to_string()]
        );
        assert_eq!(
            service.retained_deleted_vm_ids().unwrap(),
            vec!["deleted".to_string()]
        );
    }

    #[test]
    fn observed_state_is_never_client_controlled() {
        let (_dir, _path, mut service) = service();
        let mut invalid_create = vm("a");
        invalid_create.observed_power_state = ObservedPowerState::Running;
        assert!(matches!(
            service.submit(submission(
                MutationCommand::CreateVm {
                    definition: invalid_create,
                },
                "op-1",
                "create-invalid",
                1,
            )),
            Err(OperationServiceError::Invalid(_))
        ));
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op-2",
                "create",
                1,
            ))
            .unwrap();
        let mut stale_update = vm("a");
        stale_update.resource_version = version(3);
        stale_update.observed_power_state = ObservedPowerState::Running;
        assert!(matches!(
            service.submit(submission(
                MutationCommand::UpdateVm {
                    definition: stale_update,
                },
                "op-3",
                "stale-update",
                2,
            )),
            Err(OperationServiceError::Invalid(_))
        ));
    }

    #[test]
    fn update_vm_is_compute_only_and_rejects_every_immutable_field() {
        let (_dir, _path, mut service) = service();
        let mut initial = vm("a");
        initial.cloud_init_userdata = Some("#cloud-config\n".to_owned());
        initial.hypervisor_tuning = Some(cellhv_core_types::HypervisorTuning {
            memory_mergeable: Some(true),
            ..cellhv_core_types::HypervisorTuning::default()
        });
        initial.vsock = Some(cellhv_core_types::VsockDeviceSpec { enabled: true });
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: initial,
                },
                "create-a",
                "create-a",
                1,
            ))
            .unwrap();
        let current = service.vm(&VmId::new("a").unwrap()).unwrap();

        let mut valid = current.clone();
        valid.resource_version = version(2);
        valid.compute = ComputeSpec::new(4, 4096).unwrap();
        let accepted = service
            .submit(submission(
                MutationCommand::UpdateVm {
                    definition: valid.clone(),
                },
                "update-valid",
                "update-valid",
                1,
            ))
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        let after = service.vm(&VmId::new("a").unwrap()).unwrap();
        assert_eq!(after.compute, ComputeSpec::new(4, 4096).unwrap());
        assert_eq!(after.resource_version, version(2));

        // A compute-only update with the same compute still advances through
        // normal CAS semantics (the runtime treats it as a convergent no-op).
        let mut same_compute = after.clone();
        same_compute.resource_version = version(3);
        let accepted = service
            .submit(submission(
                MutationCommand::UpdateVm {
                    definition: same_compute,
                },
                "update-same",
                "update-same",
                2,
            ))
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(
            service.vm(&VmId::new("a").unwrap()).unwrap().compute,
            ComputeSpec::new(4, 4096).unwrap()
        );

        let current = service.vm(&VmId::new("a").unwrap()).unwrap();
        let next_version = current.resource_version.next().unwrap();
        type DefinitionMutation = Box<dyn Fn(&mut VmDefinition)>;
        let mut mutations: Vec<(&str, DefinitionMutation)> = Vec::new();
        mutations.push(("name", Box::new(|d| d.name = "renamed".to_owned())));
        mutations.push((
            "boot",
            Box::new(|d| d.boot = BootSpec::new("/other-kernel").unwrap()),
        ));
        mutations.push((
            "storage",
            Box::new(|d| {
                d.storage = vec![cellhv_core_types::StorageAttachmentRef {
                    attachment_id: "disk-1".to_owned(),
                    storage_ref: "vol-1".to_owned(),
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
                    qos: None,
                }]
            }),
        ));
        mutations.push((
            "networks",
            Box::new(|d| {
                d.networks = vec![cellhv_core_types::NetworkAttachmentRef {
                    attachment_id: "nic-1".to_owned(),
                    network_ref: "net-1".to_owned(),
                    mac_address: None,
                    addressing: None,
                    firewall_policy_json: None,
                    l2: None,
                }]
            }),
        ));
        mutations.push((
            "cloud_init_userdata",
            Box::new(|d| d.cloud_init_userdata = Some("changed".to_owned())),
        ));
        mutations.push((
            "hypervisor_tuning",
            Box::new(|d| {
                d.hypervisor_tuning = Some(cellhv_core_types::HypervisorTuning {
                    memory_mergeable: Some(false),
                    ..cellhv_core_types::HypervisorTuning::default()
                })
            }),
        ));
        mutations.push(("vsock", Box::new(|d| d.vsock = None)));
        mutations.push((
            "requested_power_state",
            Box::new(|d| d.requested_power_state = RequestedPowerState::Running),
        ));
        mutations.push((
            "observed_power_state",
            Box::new(|d| d.observed_power_state = ObservedPowerState::Running),
        ));
        for (index, (field, mutate)) in mutations.iter().enumerate() {
            let mut candidate = current.clone();
            candidate.resource_version = next_version;
            mutate(&mut candidate);
            let error = service
                .submit(submission(
                    MutationCommand::UpdateVm {
                        definition: candidate,
                    },
                    &format!("update-bad-{index}"),
                    &format!("update-bad-{index}"),
                    current.resource_version.get(),
                ))
                .unwrap_err();
            assert!(
                matches!(error, OperationServiceError::Invalid(_)),
                "{field} change must be rejected as invalid, got {error:?}"
            );
            assert!(
                service
                    .operation(&OperationId::new(format!("update-bad-{index}")).unwrap())
                    .is_err(),
                "{field} rejection must not journal an operation"
            );
        }
        assert_eq!(
            service.vm(&VmId::new("a").unwrap()).unwrap(),
            current,
            "rejected updates must not modify desired state"
        );

        // Stale expected version is rejected before journaling.
        let mut stale = current.clone();
        stale.compute = ComputeSpec::new(1, 2048).unwrap();
        stale.resource_version = version(2);
        let stale_error = service
            .submit(submission(
                MutationCommand::UpdateVm { definition: stale },
                "update-stale",
                "update-stale",
                1,
            ))
            .unwrap_err();
        assert!(
            matches!(
                stale_error,
                OperationServiceError::Store(StoreError::StaleVersion {
                    kind: "vm",
                    expected: 1,
                    actual: 3,
                    ..
                })
            ),
            "expected stale-version rejection, got {stale_error:?}"
        );
        assert!(service
            .operation(&OperationId::new("update-stale").unwrap())
            .is_err());

        // Missing VM fails before journaling.
        let mut missing = vm("missing");
        missing.resource_version = version(2);
        let missing_error = service
            .submit(submission(
                MutationCommand::UpdateVm {
                    definition: missing,
                },
                "update-missing",
                "update-missing",
                1,
            ))
            .unwrap_err();
        assert!(matches!(
            missing_error,
            OperationServiceError::Store(StoreError::NotFound { kind: "vm", .. })
        ));
        assert!(service
            .operation(&OperationId::new("update-missing").unwrap())
            .is_err());
    }

    #[test]
    fn update_vm_platform_identity_is_one_time_and_metadata_only() {
        let (_dir, _path, mut service) = service();
        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        let other = "6ba7b810-9dad-41d1-80b4-00c04fd430c8";

        let mut invalid_create = vm("platform-invalid");
        invalid_create.platform = Some(cellhv_core_types::PlatformIdentity::new(
            "550E8400-E29B-41D4-A716-446655440000",
        ));
        assert!(matches!(
            service.submit(submission(
                MutationCommand::CreateVm {
                    definition: invalid_create,
                },
                "create-platform-invalid",
                "create-platform-invalid",
                1,
            )),
            Err(OperationServiceError::Invalid(_))
        ));

        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "create-a",
                "create-a",
                1,
            ))
            .unwrap();
        let initial = service.vm(&VmId::new("a").unwrap()).unwrap();
        assert_eq!(initial.platform, None);

        // Existing VMs may receive their identity exactly once; the change is
        // metadata-only so a live VMM is not touched until the next cold boot.
        let mut assign = initial.clone();
        assign.resource_version = version(2);
        assign.platform = Some(cellhv_core_types::PlatformIdentity::new(uuid));
        let accepted = service
            .submit(submission(
                MutationCommand::UpdateVm { definition: assign },
                "update-platform-assign",
                "update-platform-assign",
                initial.resource_version.get(),
            ))
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        let assigned = service.vm(&VmId::new("a").unwrap()).unwrap();
        assert_eq!(
            assigned.platform,
            Some(cellhv_core_types::PlatformIdentity::new(uuid))
        );
        let entry = service
            .operation(&OperationId::new("update-platform-assign").unwrap())
            .unwrap();
        assert_eq!(
            entry.update_vm_effect,
            Some(cellhv_core_types::UpdateVmEffect::MetadataOnly)
        );
        assert_eq!(entry.update_vm_platform_assigned, Some(true));

        // Keeping the exact assigned identity remains a valid metadata-only
        // update.
        let mut same = assigned.clone();
        same.resource_version = assigned.resource_version.next().unwrap();
        service
            .submit(submission(
                MutationCommand::UpdateVm { definition: same },
                "update-platform-same",
                "update-platform-same",
                assigned.resource_version.get(),
            ))
            .unwrap();
        let same_entry = service
            .operation(&OperationId::new("update-platform-same").unwrap())
            .unwrap();
        assert_eq!(
            same_entry.update_vm_effect,
            Some(cellhv_core_types::UpdateVmEffect::MetadataOnly)
        );
        assert_eq!(same_entry.update_vm_platform_assigned, Some(false));
        let current = service.vm(&VmId::new("a").unwrap()).unwrap();
        assert_eq!(
            current.platform,
            Some(cellhv_core_types::PlatformIdentity::new(uuid))
        );

        for (label, next) in [
            (
                "change",
                Some(cellhv_core_types::PlatformIdentity::new(other)),
            ),
            ("removal", None),
        ] {
            let mut candidate = current.clone();
            candidate.resource_version = current.resource_version.next().unwrap();
            candidate.platform = next;
            let operation_id = format!("update-platform-{label}");
            let error = service
                .submit(submission(
                    MutationCommand::UpdateVm {
                        definition: candidate,
                    },
                    &operation_id,
                    &operation_id,
                    current.resource_version.get(),
                ))
                .unwrap_err();
            assert!(
                matches!(error, OperationServiceError::Invalid(_)),
                "{label} must be rejected as invalid, got {error:?}"
            );
            assert!(service
                .operation(&OperationId::new(operation_id).unwrap())
                .is_err());
        }
        assert_eq!(
            service.vm(&VmId::new("a").unwrap()).unwrap(),
            current,
            "refused platform identity drift/removal must leave desired state unchanged"
        );
    }

    #[test]
    fn update_vm_metadata_only_and_compute_changes_derive_authoritative_effect() {
        let (_dir, _path, mut service) = service();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "create-a",
                "create-a",
                1,
            ))
            .unwrap();
        let initial = service.vm(&VmId::new("a").unwrap()).unwrap();
        let initial_compute = initial.compute.clone();

        let mut metadata_only = initial.clone();
        metadata_only.resource_version = version(2);
        metadata_only.display_name = Some("Web 01".to_owned());
        metadata_only.description = Some("customer web tier".to_owned());
        metadata_only
            .labels
            .insert("env".to_owned(), "prod".to_owned());
        let command = MutationCommand::UpdateVm {
            definition: metadata_only.clone(),
        };
        let accepted = service
            .submit(submission(
                command.clone(),
                "update-metadata",
                "update-metadata",
                1,
            ))
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        let entry = service
            .operation(&OperationId::new("update-metadata").unwrap())
            .unwrap();
        assert_eq!(entry.operation.kind, OperationKind::UpdateVm);
        assert_eq!(
            entry.update_vm_effect,
            Some(cellhv_core_types::UpdateVmEffect::MetadataOnly)
        );
        assert_eq!(entry.update_vm_platform_assigned, Some(false));
        assert!(entry.request.get("effect").is_none());
        assert!(entry.request["command"]["update_vm"]
            .get("effect")
            .is_none());
        let stored = service.vm(&VmId::new("a").unwrap()).unwrap();
        assert_eq!(stored.compute, initial_compute);
        assert_eq!(stored.display_name.as_deref(), Some("Web 01"));
        assert_eq!(stored.description.as_deref(), Some("customer web tier"));
        assert_eq!(stored.labels.get("env").map(String::as_str), Some("prod"));
        assert_eq!(stored.id, initial.id);
        assert_eq!(stored.name, initial.name);
        assert_eq!(stored.boot, initial.boot);
        assert_eq!(stored.storage, initial.storage);
        assert_eq!(stored.networks, initial.networks);

        // Exact idempotent replay returns the original operation and
        // classification without a second acceptance.
        let replay = service
            .submit(submission(
                command,
                "update-metadata-replay-id",
                "update-metadata",
                1,
            ))
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(
            replay.operation.id,
            OperationId::new("update-metadata").unwrap()
        );
        assert_eq!(
            service
                .operation(&OperationId::new("update-metadata").unwrap())
                .unwrap()
                .update_vm_effect,
            Some(cellhv_core_types::UpdateVmEffect::MetadataOnly)
        );

        // CAS conflict stays truthful and does not journal a new operation.
        let mut stale = stored.clone();
        stale.resource_version = version(2);
        stale.description = Some("stale".to_owned());
        let error = service
            .submit(submission(
                MutationCommand::UpdateVm { definition: stale },
                "update-stale-metadata",
                "update-stale-metadata",
                1,
            ))
            .unwrap_err();
        assert!(matches!(
            error,
            OperationServiceError::Store(StoreError::StaleVersion { .. })
        ));
        assert!(service
            .operation(&OperationId::new("update-stale-metadata").unwrap())
            .is_err());

        // Clearing metadata while leaving compute unchanged is still
        // metadata-only.
        let mut cleared = stored.clone();
        cleared.resource_version = version(3);
        cleared.display_name = None;
        cleared.description = None;
        cleared.labels.clear();
        service
            .submit(submission(
                MutationCommand::UpdateVm {
                    definition: cleared.clone(),
                },
                "update-clear",
                "update-clear",
                2,
            ))
            .unwrap();
        assert_eq!(
            service
                .operation(&OperationId::new("update-clear").unwrap())
                .unwrap()
                .update_vm_effect,
            Some(cellhv_core_types::UpdateVmEffect::MetadataOnly)
        );

        // A combined compute+metadata update uses the compute path.
        let mut combined = cleared;
        combined.resource_version = version(4);
        combined.compute = ComputeSpec::new(4, 4096).unwrap();
        combined.display_name = Some("Web 02".to_owned());
        service
            .submit(submission(
                MutationCommand::UpdateVm {
                    definition: combined,
                },
                "update-combined",
                "update-combined",
                3,
            ))
            .unwrap();
        let combined_entry = service
            .operation(&OperationId::new("update-combined").unwrap())
            .unwrap();
        assert_eq!(
            combined_entry.update_vm_effect,
            Some(cellhv_core_types::UpdateVmEffect::ComputeChanged)
        );
        assert_eq!(combined_entry.update_vm_platform_assigned, Some(false));

        // A complete no-op (compute and metadata both unchanged) is also
        // metadata-only: runtime convergence must not touch the VMM/adapter.
        let current = service.vm(&VmId::new("a").unwrap()).unwrap();
        let mut noop = current.clone();
        noop.resource_version = version(5);
        service
            .submit(submission(
                MutationCommand::UpdateVm { definition: noop },
                "update-noop",
                "update-noop",
                4,
            ))
            .unwrap();
        assert_eq!(
            service
                .operation(&OperationId::new("update-noop").unwrap())
                .unwrap()
                .update_vm_effect,
            Some(cellhv_core_types::UpdateVmEffect::MetadataOnly)
        );

        // A compute-only update remains on the existing compute path.
        let current = service.vm(&VmId::new("a").unwrap()).unwrap();
        let mut compute_only = current.clone();
        compute_only.resource_version = version(6);
        compute_only.compute = ComputeSpec::new(2, 2048).unwrap();
        service
            .submit(submission(
                MutationCommand::UpdateVm {
                    definition: compute_only,
                },
                "update-compute",
                "update-compute",
                5,
            ))
            .unwrap();
        let compute_entry = service
            .operation(&OperationId::new("update-compute").unwrap())
            .unwrap();
        assert_eq!(
            compute_entry.update_vm_effect,
            Some(cellhv_core_types::UpdateVmEffect::ComputeChanged)
        );
        assert_eq!(compute_entry.update_vm_platform_assigned, Some(false));
    }

    #[test]
    fn update_vm_rejects_invalid_metadata_and_caller_supplied_classification() {
        let (_dir, _path, mut service) = service();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "create-a",
                "create-a",
                1,
            ))
            .unwrap();
        let current = service.vm(&VmId::new("a").unwrap()).unwrap();
        type MetadataMutation = Box<dyn Fn(&mut VmDefinition)>;
        let mutations: Vec<(&str, MetadataMutation)> = vec![
            (
                "display_name",
                Box::new(|d| d.display_name = Some("bad/name".to_owned())),
            ),
            (
                "description",
                Box::new(|d| d.description = Some("bad\ncontrol".to_owned())),
            ),
            (
                "labels",
                Box::new(|d| {
                    d.labels.insert("bad key".to_owned(), "value".to_owned());
                }),
            ),
        ];
        for (index, (field, mutate)) in mutations.iter().enumerate() {
            let mut candidate = current.clone();
            candidate.resource_version = version(2);
            mutate(&mut candidate);
            let error = service
                .submit(submission(
                    MutationCommand::UpdateVm {
                        definition: candidate,
                    },
                    &format!("update-invalid-{index}"),
                    &format!("update-invalid-{index}"),
                    1,
                ))
                .unwrap_err();
            assert!(
                matches!(error, OperationServiceError::Invalid(_)),
                "{field} validation error: {error:?}"
            );
            assert!(service
                .operation(&OperationId::new(format!("update-invalid-{index}")).unwrap())
                .is_err());
        }

        // A caller cannot smuggle an effect classification into the request
        // envelope; strict deserialization rejects it fail-closed.
        let definition = serde_json::to_value(current).unwrap();
        assert!(CanonicalRequest::try_from_value(&serde_json::json!({
            "command": {"update_vm": {"definition": definition, "effect": "metadata_only"}},
            "expected_vm_version": 1,
        }))
        .is_err());
        assert!(CanonicalRequest::try_from_value(&serde_json::json!({
            "command": {"update_vm": {"definition": definition}},
            "expected_vm_version": 1,
            "effect": "metadata_only",
        }))
        .is_err());
    }

    #[test]
    fn pre_b2_update_vm_request_canonicalizes_without_metadata_fields() {
        let definition = vm("a");
        let value = serde_json::to_value(&definition).unwrap();
        let value_object = value.as_object().unwrap();
        assert!(!value_object.contains_key("display_name"));
        assert!(!value_object.contains_key("description"));
        assert!(!value_object.contains_key("labels"));
        let request =
            canonical_request(&MutationCommand::UpdateVm { definition }, Some(version(1)));
        let serialized = cellhv_core_types::canonical_json(&request).unwrap();
        for key in ["display_name", "description", "labels", "effect"] {
            assert!(!serialized.contains(&format!("\"{key}\"")), "{serialized}");
        }
    }

    #[test]
    fn network_attach_rejects_duplicate_mac_and_same_network_ip_before_journaling() {
        let (_dir, _path, mut service) = service();
        let vm_id = VmId::new("a").unwrap();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op-1",
                "dup-create",
                1,
            ))
            .unwrap();

        let attach = |service: &mut OperationService,
                      id: &str,
                      attachment: cellhv_core_types::NetworkAttachmentRef,
                      expected: u64,
                      key: &str| {
            service.submit(submission(
                MutationCommand::AttachNetwork {
                    vm_id: VmId::new("a").unwrap(),
                    attachment,
                    online: false,
                },
                id,
                key,
                expected,
            ))
        };
        let with_addressing = |id: &str, mac: &str, ip: &str, network: &str| {
            cellhv_core_types::NetworkAttachmentRef {
                attachment_id: id.to_owned(),
                network_ref: network.to_owned(),
                mac_address: Some(mac.to_owned()),
                addressing: Some(cellhv_core_types::NicAddressing {
                    ip_address: ip.to_owned(),
                    cidr: "10.50.0.0/24".to_owned(),
                    gateway: "10.50.0.1".to_owned(),
                }),
                firewall_policy_json: None,
                l2: None,
            }
        };
        attach(
            &mut service,
            "op-2",
            with_addressing("nic-1", "02:00:00:00:01:01", "10.50.0.11", "net-a"),
            1,
            "dup-first",
        )
        .unwrap();

        let duplicate_mac = attach(
            &mut service,
            "op-3",
            with_addressing("nic-2", "02:00:00:00:01:01", "10.50.0.12", "net-b"),
            2,
            "dup-mac",
        )
        .expect_err("duplicate MAC across networks must be rejected");
        assert!(
            matches!(duplicate_mac, OperationServiceError::Invalid(ref message) if message.contains("duplicate MAC")),
            "{duplicate_mac:?}"
        );

        let duplicate_ip = attach(
            &mut service,
            "op-4",
            with_addressing("nic-3", "02:00:00:00:01:03", "10.50.0.11", "net-a"),
            2,
            "dup-ip",
        )
        .expect_err("duplicate IP on the same network must be rejected");
        assert!(
            matches!(duplicate_ip, OperationServiceError::Invalid(ref message) if message.contains("duplicate IP")),
            "{duplicate_ip:?}"
        );

        // Refusals happened before journaling: only the create and first
        // attach operations exist and the VM topology is unchanged.
        assert_eq!(service.store.list_operations(10).unwrap().len(), 2);
        let current = service.vm(&vm_id).unwrap();
        assert_eq!(current.networks.len(), 1);
        assert_eq!(current.networks[0].attachment_id, "nic-1");
        assert_eq!(current.resource_version.get(), 2);
    }

    #[test]
    fn network_attach_detach_and_replace_build_the_next_topology_through_the_journal() {
        let (_dir, _path, mut service) = service();
        let vm_id = VmId::new("a").unwrap();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op-1",
                "create",
                1,
            ))
            .unwrap();

        let nic =
            |attachment_id: &str, network_ref: &str| cellhv_core_types::NetworkAttachmentRef {
                attachment_id: attachment_id.to_owned(),
                network_ref: network_ref.to_owned(),
                mac_address: None,
                addressing: None,
                firewall_policy_json: None,
                l2: None,
            };
        let first = nic("nic-1", "network-1");
        let second_same_network = nic("nic-2", "network-1");

        // Attach succeeds and advances the version.
        let accepted = service
            .submit(submission(
                MutationCommand::AttachNetwork {
                    vm_id: vm_id.clone(),
                    attachment: first.clone(),
                    online: false,
                },
                "op-2",
                "attach",
                1,
            ))
            .unwrap();
        assert_eq!(accepted.operation.kind, OperationKind::AttachNetwork);
        let after_attach = service.vm(&vm_id).unwrap();
        assert_eq!(after_attach.networks, vec![first.clone()]);
        assert_eq!(after_attach.resource_version.get(), 2);

        // Multiple NICs on the same network are allowed: uniqueness is by
        // attachment_id only.
        service
            .submit(submission(
                MutationCommand::AttachNetwork {
                    vm_id: vm_id.clone(),
                    attachment: second_same_network.clone(),
                    online: false,
                },
                "op-2b",
                "attach-second-same-network",
                2,
            ))
            .unwrap();
        let after_second = service.vm(&vm_id).unwrap();
        assert_eq!(
            after_second.networks,
            vec![first.clone(), second_same_network]
        );
        assert_eq!(after_second.resource_version.get(), 3);

        // Idempotent replay of the same attachment advances the version.
        service
            .submit(submission(
                MutationCommand::AttachNetwork {
                    vm_id: vm_id.clone(),
                    attachment: first.clone(),
                    online: false,
                },
                "op-3",
                "attach-again",
                3,
            ))
            .unwrap();
        let after_retry = service.vm(&vm_id).unwrap();
        assert_eq!(after_retry.networks.len(), 2);
        assert_eq!(after_retry.resource_version.get(), 4);

        // A conflicting attachment under the same id is refused.
        let err = service
            .submit(submission(
                MutationCommand::AttachNetwork {
                    vm_id: vm_id.clone(),
                    attachment: nic("nic-1", "network-other"),
                    online: false,
                },
                "op-3b",
                "attach-conflicting-spec",
                4,
            ))
            .unwrap_err();
        assert!(matches!(err, OperationServiceError::Invalid(_)), "{err:?}");
        assert!(err.to_string().contains("is already attached"), "{err}");

        // Invalid attachment and stale CAS conflict are rejected before
        // journaling.
        let err = service
            .submit(submission(
                MutationCommand::AttachNetwork {
                    vm_id: vm_id.clone(),
                    attachment: nic("nic-invalid", "../network"),
                    online: false,
                },
                "op-3c",
                "attach-invalid",
                4,
            ))
            .unwrap_err();
        assert!(matches!(err, OperationServiceError::Invalid(_)), "{err:?}");
        let err = service
            .submit(submission(
                MutationCommand::AttachNetwork {
                    vm_id: vm_id.clone(),
                    attachment: nic("nic-cas", "network-1"),
                    online: false,
                },
                "op-3d",
                "attach-stale-cas",
                2,
            ))
            .unwrap_err();
        assert!(
            matches!(
                err,
                OperationServiceError::Store(StoreError::StaleVersion { .. })
            ),
            "{err:?}"
        );

        // Replace changes only the target NIC and keeps other NICs intact.
        let replacement = cellhv_core_types::NetworkAttachmentRef {
            mac_address: Some("02:00:00:00:00:01".to_owned()),
            ..nic("nic-1", "network-2")
        };
        let accepted = service
            .submit(submission(
                MutationCommand::ReplaceNetworkAttachment {
                    vm_id: vm_id.clone(),
                    attachment_id: "nic-1".to_owned(),
                    attachment: replacement.clone(),
                },
                "op-4",
                "replace",
                4,
            ))
            .unwrap();
        assert_eq!(
            accepted.operation.kind,
            OperationKind::ReplaceNetworkAttachment
        );
        let after_replace = service.vm(&vm_id).unwrap();
        assert_eq!(after_replace.networks.len(), 2);
        assert!(after_replace.networks.contains(&replacement));
        assert_eq!(
            after_replace
                .networks
                .iter()
                .find(|item| item.attachment_id == "nic-2")
                .map(|item| item.network_ref.as_str()),
            Some("network-1")
        );
        assert_eq!(after_replace.resource_version.get(), 5);

        // Same-attachment replace replay is idempotent and advances version.
        service
            .submit(submission(
                MutationCommand::ReplaceNetworkAttachment {
                    vm_id: vm_id.clone(),
                    attachment_id: "nic-1".to_owned(),
                    attachment: replacement.clone(),
                },
                "op-4b",
                "replace-again",
                5,
            ))
            .unwrap();
        assert_eq!(service.vm(&vm_id).unwrap().resource_version.get(), 6);

        // Missing target replace is invalid.
        let err = service
            .submit(submission(
                MutationCommand::ReplaceNetworkAttachment {
                    vm_id: vm_id.clone(),
                    attachment_id: "nic-missing".to_owned(),
                    attachment: nic("nic-missing", "network-2"),
                },
                "op-4c",
                "replace-missing",
                6,
            ))
            .unwrap_err();
        assert!(matches!(err, OperationServiceError::Invalid(_)), "{err:?}");

        // Mismatched attachment id is explicitly rejected.
        let err = service
            .submit(submission(
                MutationCommand::ReplaceNetworkAttachment {
                    vm_id: vm_id.clone(),
                    attachment_id: "nic-1".to_owned(),
                    attachment: nic("nic-other", "network-2"),
                },
                "op-4d",
                "replace-mismatched-id",
                6,
            ))
            .unwrap_err();
        assert!(matches!(err, OperationServiceError::Invalid(_)), "{err:?}");

        // Detach validates attachment_id at the Core boundary: empty,
        // path-unsafe, and colon-containing ids are rejected before
        // journaling or changing desired state.
        for (operation_id, attachment_id) in [
            ("op-4e", ""),
            ("op-4f", "../escape"),
            ("op-4g", "nic:colon"),
        ] {
            let err = service
                .submit(submission(
                    MutationCommand::DetachNetwork {
                        vm_id: vm_id.clone(),
                        attachment_id: attachment_id.to_owned(),
                    },
                    operation_id,
                    "detach-invalid-id",
                    6,
                ))
                .unwrap_err();
            assert!(
                matches!(err, OperationServiceError::Invalid(_)),
                "detach {attachment_id:?} must fail typed Invalid, got {err:?}"
            );
            assert_eq!(
                service.vm(&vm_id).unwrap().resource_version.get(),
                6,
                "refused detach {attachment_id:?} must not advance the version"
            );
        }

        // Detach of a missing attachment converges idempotently.
        service
            .submit(submission(
                MutationCommand::DetachNetwork {
                    vm_id: vm_id.clone(),
                    attachment_id: "nic-missing".to_owned(),
                },
                "op-5",
                "detach-missing",
                6,
            ))
            .unwrap();
        assert_eq!(service.vm(&vm_id).unwrap().resource_version.get(), 7);

        // Detach removes the target attachment.
        service
            .submit(submission(
                MutationCommand::DetachNetwork {
                    vm_id: vm_id.clone(),
                    attachment_id: "nic-2".to_owned(),
                },
                "op-6",
                "detach",
                7,
            ))
            .unwrap();
        let after_detach = service.vm(&vm_id).unwrap();
        assert_eq!(after_detach.networks, vec![replacement]);
        assert_eq!(after_detach.resource_version.get(), 8);
    }

    #[test]
    fn volume_attach_detach_build_the_next_topology_through_the_journal() {
        let (_dir, _path, mut service) = service();
        let vm_id = VmId::new("a").unwrap();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op-1",
                "create",
                1,
            ))
            .unwrap();

        let attachment = cellhv_core_types::StorageAttachmentRef {
            attachment_id: "disk-1".to_owned(),
            storage_ref: "vol-1".to_owned(),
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
            qos: None,
        };
        service
            .submit(submission(
                MutationCommand::AttachVolume {
                    vm_id: vm_id.clone(),
                    attachment: attachment.clone(),
                    online: false,
                },
                "op-2",
                "attach",
                1,
            ))
            .unwrap();
        let after_attach = service.vm(&vm_id).unwrap();
        assert_eq!(after_attach.storage, vec![attachment.clone()]);
        assert_eq!(after_attach.resource_version.get(), 2);

        // Review major 3: a fresh retry after a prior accepted attempt
        // advanced the topology must converge, not be refused as "already
        // attached". The same attachment is accepted and the version moves.
        service
            .submit(submission(
                MutationCommand::AttachVolume {
                    vm_id: vm_id.clone(),
                    attachment: attachment.clone(),
                    online: false,
                },
                "op-3",
                "attach-again",
                2,
            ))
            .unwrap();
        let after_retry = service.vm(&vm_id).unwrap();
        assert_eq!(after_retry.storage, vec![attachment.clone()]);
        assert_eq!(after_retry.resource_version.get(), 3);

        // A *different* attachment under the same device id is still refused.
        let err = service
            .submit(submission(
                MutationCommand::AttachVolume {
                    vm_id: vm_id.clone(),
                    attachment: cellhv_core_types::StorageAttachmentRef {
                        read_only: true,
                        ..attachment.clone()
                    },
                    online: false,
                },
                "op-3b",
                "attach-conflicting-spec",
                3,
            ))
            .unwrap_err();
        assert!(err.to_string().contains("is already attached"), "{err}");

        // The same backing volume under a different device id is the same
        // writable file; it is refused too.
        let err = service
            .submit(submission(
                MutationCommand::AttachVolume {
                    vm_id: vm_id.clone(),
                    attachment: cellhv_core_types::StorageAttachmentRef {
                        attachment_id: "disk-2".to_owned(),
                        ..attachment.clone()
                    },
                    online: false,
                },
                "op-3c",
                "attach-second-id",
                3,
            ))
            .unwrap_err();
        assert!(
            err.to_string().contains("volume vol-1 is already attached"),
            "{err}"
        );

        // A fresh detach of an attachment the VM no longer carries converges
        // (a prior attempt may have removed it from the journal and then
        // failed in the executor). The runtime's own NotFound arm finishes.
        service
            .submit(submission(
                MutationCommand::DetachVolume {
                    vm_id: vm_id.clone(),
                    attachment_id: "disk-missing".to_owned(),
                    storage_ref: "vol-missing".to_owned(),
                },
                "op-4",
                "detach-missing",
                3,
            ))
            .unwrap();
        let after_noop_detach = service.vm(&vm_id).unwrap();
        assert_eq!(after_noop_detach.storage, vec![attachment.clone()]);
        assert_eq!(after_noop_detach.resource_version.get(), 4);

        service
            .submit(submission(
                MutationCommand::DetachVolume {
                    vm_id: vm_id.clone(),
                    attachment_id: "disk-1".to_owned(),
                    storage_ref: "vol-1".to_owned(),
                },
                "op-5",
                "detach",
                4,
            ))
            .unwrap();
        assert!(service.vm(&vm_id).unwrap().storage.is_empty());
    }

    /// Review major 3: the accept path advances the durable desired topology
    /// before the executor runs. A terminal executor failure leaves that
    /// topology advanced, so a fresh retry (new operation id/key) must
    /// converge instead of being refused as "already attached" / "not
    /// attached".
    #[test]
    fn terminal_attach_or_detach_failure_then_retry_converges() {
        let (_dir, _path, mut service) = service();
        let vm_id = VmId::new("a").unwrap();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op-create",
                "create",
                1,
            ))
            .unwrap();

        let attachment = cellhv_core_types::StorageAttachmentRef {
            attachment_id: "disk-1".to_owned(),
            storage_ref: "vol-1".to_owned(),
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
            qos: None,
        };

        // Accept the attach, then terminally fail it in the executor.
        service
            .submit(submission(
                MutationCommand::AttachVolume {
                    vm_id: vm_id.clone(),
                    attachment: attachment.clone(),
                    online: false,
                },
                "op-attach-fail",
                "attach-fail",
                1,
            ))
            .unwrap();
        let attach_id = OperationId::new("op-attach-fail").unwrap();
        let token = AttemptToken::new("attempt-attach").unwrap();
        service.claim_attempt(&attach_id, &token).unwrap();
        service
            .finish(
                &attach_id,
                &token,
                TerminalOutcome::Failed(serde_json::json!({"code": "RUNTIME_UNAVAILABLE"})),
            )
            .unwrap();
        assert_eq!(service.vm(&vm_id).unwrap().storage.len(), 1);
        assert_eq!(service.vm(&vm_id).unwrap().resource_version.get(), 2);

        // Fresh retry: same attachment, new operation id/key, live version.
        service
            .submit(submission(
                MutationCommand::AttachVolume {
                    vm_id: vm_id.clone(),
                    attachment: attachment.clone(),
                    online: false,
                },
                "op-attach-retry",
                "attach-retry",
                2,
            ))
            .expect("a retry after a terminal attach failure must converge, not conflict");
        assert_eq!(
            service.vm(&vm_id).unwrap().storage,
            vec![attachment.clone()]
        );
        assert_eq!(service.vm(&vm_id).unwrap().resource_version.get(), 3);

        // Same shape for detach: accept, terminally fail, then retry.
        service
            .submit(submission(
                MutationCommand::DetachVolume {
                    vm_id: vm_id.clone(),
                    attachment_id: attachment.attachment_id.clone(),
                    storage_ref: attachment.storage_ref.clone(),
                },
                "op-detach-fail",
                "detach-fail",
                3,
            ))
            .unwrap();
        let detach_id = OperationId::new("op-detach-fail").unwrap();
        let token = AttemptToken::new("attempt-detach").unwrap();
        service.claim_attempt(&detach_id, &token).unwrap();
        service
            .finish(
                &detach_id,
                &token,
                TerminalOutcome::Failed(serde_json::json!({"code": "RUNTIME_UNAVAILABLE"})),
            )
            .unwrap();
        assert!(service.vm(&vm_id).unwrap().storage.is_empty());
        assert_eq!(service.vm(&vm_id).unwrap().resource_version.get(), 4);

        service
            .submit(submission(
                MutationCommand::DetachVolume {
                    vm_id: vm_id.clone(),
                    attachment_id: attachment.attachment_id.clone(),
                    storage_ref: attachment.storage_ref.clone(),
                },
                "op-detach-retry",
                "detach-retry",
                4,
            ))
            .expect("a retry after a terminal detach failure must converge, not conflict");
        assert!(service.vm(&vm_id).unwrap().storage.is_empty());
        assert_eq!(service.vm(&vm_id).unwrap().resource_version.get(), 5);
    }

    #[test]
    fn restart_reconstructs_incomplete_journal_in_stable_order() {
        let (_dir, path, mut service) = service();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op-1",
                "create",
                1,
            ))
            .unwrap();
        drop(service);
        let service = OperationService::new(CoreStore::open_existing(&path).unwrap());
        let pending = service.restart_operations().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].entry.operation.id.as_str(), "op-1");
        assert_eq!(pending[0].disposition, RestartDisposition::Ready);
    }

    #[test]
    fn restart_operations_requires_marker_for_running_inspect() {
        // Contract pin for the restart-marker semantics: a `running`
        // operation WITHOUT the durable marker is in flight in the live
        // process and must be excluded from the restart snapshot (its VM
        // must not be quarantined by the executor scan); WITH the marker —
        // written once by startup classification before the executor can
        // claim — it is InspectRequired and carries its recovery
        // assessment for operator resolution.
        let (_dir, _path, mut service) = service();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op-1",
                "create",
                1,
            ))
            .unwrap();
        let id = OperationId::new("op-1").unwrap();
        let token = AttemptToken::new("attempt-1").unwrap();
        service.claim_attempt(&id, &token).unwrap();
        let pending = service.restart_operations().unwrap();
        assert!(
            pending.is_empty(),
            "unmarked running operation is in flight in this process and must be excluded"
        );
        // Operator-discovery surface (Core API /v1/operations is served from
        // these entries): an in-flight operation is `Running` with NO
        // recovery assessment — byte-distinct from a stuck one.
        let in_flight = service.operations().unwrap();
        let entry = in_flight
            .iter()
            .find(|e| e.operation.id.as_str() == "op-1")
            .unwrap();
        assert_eq!(entry.operation.status, OperationStatus::Running);
        assert!(
            entry.recovery_assessment.is_none(),
            "in-flight operations carry no recovery marker"
        );
        let classified = service.classify_restart_interrupted_operations().unwrap();
        assert_eq!(classified.len(), 1);
        let pending = service.restart_operations().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].disposition, RestartDisposition::InspectRequired);
        assert!(pending[0].recovery_assessment.is_some());
        // After classification the entry surface flips: `Running` +
        // recovery assessment = InspectRequired (stuck, resolvable).
        let stuck = service.operations().unwrap();
        let entry = stuck
            .iter()
            .find(|e| e.operation.id.as_str() == "op-1")
            .unwrap();
        let assessment = entry
            .recovery_assessment
            .as_ref()
            .expect("classified operation must carry its recovery marker");
        assert!(!assessment.evidence_fingerprint.is_empty());
    }

    #[test]
    fn execution_transitions_are_token_fenced_and_terminal_is_immutable() {
        let (_dir, _path, mut service) = service();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op-1",
                "create",
                1,
            ))
            .unwrap();
        let id = OperationId::new("op-1").unwrap();
        let token = AttemptToken::new("attempt-1").unwrap();
        let other = AttemptToken::new("attempt-2").unwrap();
        assert!(matches!(
            service.finish(&id, &token, TerminalOutcome::Succeeded(None)),
            Err(OperationServiceError::Store(StoreError::Conflict { .. }))
        ));
        let entry = service.claim_attempt(&id, &token).unwrap();
        assert!(matches!(entry, ClaimResult::Acquired(_)));
        assert_eq!(entry.entry().operation.status, OperationStatus::Running);
        assert_eq!(entry.entry().operation.attempt_count, 1);
        let replay = service.claim_attempt(&id, &token).unwrap();
        assert!(matches!(replay, ClaimResult::Replay(_)));
        assert_eq!(replay.entry().operation.attempt_count, 1);
        assert!(matches!(
            service.claim_attempt(&id, &other),
            Err(OperationServiceError::Store(StoreError::Conflict { .. }))
        ));
        assert!(matches!(
            service.finish(
                &id,
                &other,
                TerminalOutcome::Failed(serde_json::json!({"code":"stale"})),
            ),
            Err(OperationServiceError::Store(StoreError::Conflict { .. }))
        ));
        let terminal = service
            .finish(
                &id,
                &token,
                TerminalOutcome::Failed(serde_json::json!({"code":"exhausted"})),
            )
            .unwrap();
        assert_eq!(terminal.disposition, CompletionDisposition::Applied);
        assert_eq!(terminal.entry.operation.status, OperationStatus::Failed);
        assert_eq!(
            service
                .finish(
                    &id,
                    &token,
                    TerminalOutcome::Failed(serde_json::json!({"code":"exhausted"})),
                )
                .unwrap()
                .disposition,
            CompletionDisposition::Replay
        );
        assert!(matches!(
            service.claim_attempt(&id, &token),
            Err(OperationServiceError::Store(StoreError::Conflict { .. }))
        ));
        assert!(matches!(
            service.finish(&id, &token, TerminalOutcome::Succeeded(None)),
            Err(OperationServiceError::Store(StoreError::Conflict { .. }))
        ));
    }

    #[test]
    fn recovery_assessments_append_replay_and_never_resolve_running() {
        let (_dir, _path, mut service) = service();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("recovery"),
                },
                "op-recovery",
                "create-recovery",
                1,
            ))
            .unwrap();
        let id = OperationId::new("op-recovery").unwrap();
        let token = AttemptToken::new("attempt-recovery").unwrap();
        service.claim_attempt(&id, &token).unwrap();
        let first = RecoveryAssessment {
            expected_assessment_revision: 0,
            classification: RecoveryClassification::AmbiguousPreserve,
            disposition: RecoveryDisposition::Quarantined,
            evidence: serde_json::json!({"reason":"duplicate proof unavailable"}),
        };
        let applied = service
            .record_recovery_assessment(&id, &token, first.clone())
            .unwrap();
        assert_eq!(applied.disposition, AssessmentDisposition::Applied);
        assert_eq!(applied.record.revision, 1);
        let replay = service
            .record_recovery_assessment(&id, &token, first)
            .unwrap();
        assert_eq!(replay.disposition, AssessmentDisposition::Replay);

        let second = RecoveryAssessment {
            expected_assessment_revision: 1,
            classification: RecoveryClassification::ExitedOwned,
            disposition: RecoveryDisposition::ExitedPendingPolicy,
            evidence: serde_json::json!({"process":"absent","pidfd_alive":false}),
        };
        let appended = service
            .record_recovery_assessment(&id, &token, second)
            .unwrap();
        assert_eq!(appended.record.revision, 2);
        let restart = service.restart_operations().unwrap();
        assert_eq!(restart[0].disposition, RestartDisposition::InspectRequired);
        assert_eq!(restart[0].recovery_assessment.as_ref().unwrap().revision, 2);
        assert_eq!(
            service.operation(&id).unwrap().operation.status,
            OperationStatus::Running
        );
        let recovery_events = service
            .events_after(0, 100)
            .unwrap()
            .into_iter()
            .filter(|event| event.kind == "operation.recovery_assessed")
            .collect::<Vec<_>>();
        assert_eq!(recovery_events.len(), 2);
        for event in recovery_events {
            let serialized = serde_json::to_string(&event.payload).unwrap();
            assert!(!serialized.contains(token.as_str()));
            assert!(!serialized.contains("attempt_token"));
        }
    }

    #[test]
    fn recovery_assessment_rejects_wrong_token_stale_revision_and_invalid_mapping() {
        let (_dir, _path, mut service) = service();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("fenced"),
                },
                "op-fenced",
                "create-fenced",
                1,
            ))
            .unwrap();
        let id = OperationId::new("op-fenced").unwrap();
        let token = AttemptToken::new("attempt-fenced").unwrap();
        service.claim_attempt(&id, &token).unwrap();
        let assessment = RecoveryAssessment {
            expected_assessment_revision: 0,
            classification: RecoveryClassification::ForeignConflict,
            disposition: RecoveryDisposition::Quarantined,
            evidence: serde_json::json!({"host":"different"}),
        };
        assert!(matches!(
            service.record_recovery_assessment(
                &id,
                &AttemptToken::new("wrong").unwrap(),
                assessment.clone()
            ),
            Err(OperationServiceError::Store(StoreError::Conflict { .. }))
        ));
        service
            .record_recovery_assessment(&id, &token, assessment)
            .unwrap();
        let stale = RecoveryAssessment {
            expected_assessment_revision: 0,
            classification: RecoveryClassification::ExitedOwned,
            disposition: RecoveryDisposition::ExitedPendingPolicy,
            evidence: serde_json::json!({"process":"absent"}),
        };
        assert!(matches!(
            service.record_recovery_assessment(&id, &token, stale),
            Err(OperationServiceError::Store(StoreError::Conflict { .. }))
        ));
        let invalid = RecoveryAssessment {
            expected_assessment_revision: 1,
            classification: RecoveryClassification::OwnershipMatched,
            disposition: RecoveryDisposition::Quarantined,
            evidence: serde_json::json!({}),
        };
        assert!(matches!(
            service.record_recovery_assessment(&id, &token, invalid),
            Err(OperationServiceError::Store(StoreError::InvalidDomain(_)))
        ));
        let oversized = RecoveryAssessment {
            expected_assessment_revision: 1,
            classification: RecoveryClassification::AmbiguousPreserve,
            disposition: RecoveryDisposition::Quarantined,
            evidence: serde_json::json!({"detail":"x".repeat(17 * 1024)}),
        };
        assert!(matches!(
            service.record_recovery_assessment(&id, &token, oversized),
            Err(OperationServiceError::Store(StoreError::InvalidDomain(_)))
        ));
        let scalar = RecoveryAssessment {
            expected_assessment_revision: 1,
            classification: RecoveryClassification::AmbiguousPreserve,
            disposition: RecoveryDisposition::Quarantined,
            evidence: serde_json::json!("not-structured"),
        };
        assert!(matches!(
            service.record_recovery_assessment(&id, &token, scalar),
            Err(OperationServiceError::Store(StoreError::InvalidDomain(_)))
        ));
    }

    #[test]
    fn stale_version_is_rejected_across_journal_restart() {
        // M2.4 concurrency/replay matrix: a restarted control plane
        // re-sending an older compatibility generation (resource version)
        // cannot override newer accepted state — the fence is durable in
        // the journal, not in process memory.
        let (_dir, path, mut service) = service();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op-1",
                "create",
                1,
            ))
            .unwrap();
        drop(service);
        let mut service = OperationService::open_existing(&path).unwrap();
        // The current generation (version 1) is accepted and bumps the VM
        // to version 2.
        service
            .submit(submission(
                MutationCommand::StartVm {
                    vm_id: VmId::new("a").unwrap(),
                },
                "op-2",
                "start",
                1,
            ))
            .unwrap();
        // The restarted sender's stale view (version 1 again) is rejected
        // without journaling or state changes.
        let error = service
            .submit(submission(
                MutationCommand::StopVm {
                    vm_id: VmId::new("a").unwrap(),
                },
                "op-3",
                "stop",
                1,
            ))
            .unwrap_err();
        assert!(matches!(
            error,
            OperationServiceError::Store(StoreError::StaleVersion { .. })
        ));
        assert!(matches!(
            service.operation(&OperationId::new("op-3").unwrap()),
            Err(OperationServiceError::Store(StoreError::NotFound { .. }))
        ));
        assert_eq!(
            service
                .vm(&VmId::new("a").unwrap())
                .unwrap()
                .resource_version,
            version(2)
        );
    }

    // --- #368 C1: requeue through the service facade and the actor ---

    fn requeue_submission(
        vm_id: &str,
        expected: u64,
        operation: &str,
        key: &str,
    ) -> RequeueCreateSubmission {
        RequeueCreateSubmission {
            vm_id: VmId::new(vm_id).unwrap(),
            expected_vm_version: version(expected),
            operation_id: OperationId::new(operation).unwrap(),
            idempotency_scope: "local-api".to_owned(),
            idempotency_key: IdempotencyKey::new(key).unwrap(),
            metadata: OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "external-test".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            },
        }
    }

    /// The real #368 shape through the service facade: submit a create,
    /// claim it, terminally fail it with a public-safe effector code.
    fn terminally_fail_create(service: &mut OperationService, vm_id: &str, operation: &str) {
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm(vm_id),
                },
                operation,
                operation,
                1,
            ))
            .unwrap();
        let id = OperationId::new(operation).unwrap();
        let token = AttemptToken::new("attempt-requeue-1").unwrap();
        assert!(matches!(
            service.claim_attempt(&id, &token).unwrap(),
            ClaimResult::Acquired(_)
        ));
        service
            .finish(
                &id,
                &token,
                TerminalOutcome::Failed(serde_json::json!({"code": "RUNTIME_UNAVAILABLE"})),
            )
            .unwrap();
    }

    #[test]
    fn requeue_derives_a_canonical_create_envelope() {
        // Cross-crate shape pin: the store derives the requeued operation's
        // request WITHOUT depending on this crate, so the envelope it
        // produces must parse back through the canonical de-envelope
        // boundary the runtime/projection consumers share.
        let (_dir, _path, mut service) = service();
        terminally_fail_create(&mut service, "a", "op-1");
        let requeued = service
            .requeue_failed_create(requeue_submission("a", 1, "requeue-1", "requeue-1"))
            .unwrap();
        assert_eq!(requeued.disposition, Acceptance::Accepted);
        assert_eq!(requeued.operation.kind, OperationKind::CreateVm);
        let entry = service.operation(&requeued.operation.id).unwrap();
        let parsed = CanonicalRequest::try_from_value(&entry.request)
            .expect("requeued request must be a canonical envelope")
            .expect("requeued request must be an object");
        assert_eq!(
            parsed.command,
            MutationCommand::CreateVm {
                definition: vm("a")
            }
        );
        assert_eq!(parsed.expected_vm_version, serde_json::json!(1));
        // The requeued create executes end-to-end through the service.
        let token = AttemptToken::new("attempt-requeue-2").unwrap();
        assert!(matches!(
            service
                .claim_attempt(&requeued.operation.id, &token)
                .unwrap(),
            ClaimResult::Acquired(_)
        ));
        service
            .finish(
                &requeued.operation.id,
                &token,
                TerminalOutcome::Succeeded(Some(serde_json::json!({"runtime": "created"}))),
            )
            .unwrap();
        let latest = service
            .latest_create_state(&VmId::new("a").unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(latest.status, OperationStatus::Succeeded);
        assert_eq!(latest.operation_id, requeued.operation.id);
    }

    #[test]
    fn requeue_refusals_surface_the_store_error_class() {
        let (_dir, _path, mut service) = service();
        terminally_fail_create(&mut service, "a", "op-1");
        // A superseded spec is a precondition failure.
        let stale = service
            .requeue_failed_create(requeue_submission("a", 2, "requeue-1", "requeue-1"))
            .unwrap_err();
        assert_eq!(stale.class(), ErrorClass::Precondition);
        // A VM whose latest create succeeded is a conflict.
        let requeued = service
            .requeue_failed_create(requeue_submission("a", 1, "requeue-2", "requeue-2"))
            .unwrap();
        let token = AttemptToken::new("attempt-requeue-3").unwrap();
        service
            .claim_attempt(&requeued.operation.id, &token)
            .unwrap();
        service
            .finish(
                &requeued.operation.id,
                &token,
                TerminalOutcome::Succeeded(Some(serde_json::json!({"runtime": "created"}))),
            )
            .unwrap();
        let succeeded = service
            .requeue_failed_create(requeue_submission("a", 1, "requeue-3", "requeue-3"))
            .unwrap_err();
        assert_eq!(succeeded.class(), ErrorClass::Conflict);
    }

    #[tokio::test]
    async fn requeue_through_the_actor_is_durable_and_readable() {
        let (_dir, path, service) = service();
        let (handle, execution, join) = AuthorityActor::spawn_with_execution(service, 2).unwrap();
        handle
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op-1",
                "op-1",
                1,
            ))
            .await
            .unwrap();
        let token = AttemptToken::new("attempt-requeue-1").unwrap();
        assert!(matches!(
            execution
                .claim_attempt(OperationId::new("op-1").unwrap(), token.clone())
                .await
                .unwrap(),
            ClaimResult::Acquired(_)
        ));
        execution
            .finish(
                OperationId::new("op-1").unwrap(),
                token,
                TerminalOutcome::Failed(serde_json::json!({"code": "RUNTIME_UNAVAILABLE"})),
            )
            .await
            .unwrap();
        // P1 read surface: the terminally failed create is visible with its
        // public-safe code.
        let latest = handle
            .latest_create_state(VmId::new("a").unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(latest.status, OperationStatus::Failed);
        assert_eq!(latest.error_code.as_deref(), Some("RUNTIME_UNAVAILABLE"));
        // The re-drive through the actor.
        let requeued = handle
            .requeue_failed_create(requeue_submission("a", 1, "requeue-1", "requeue-1"))
            .await
            .unwrap();
        assert_eq!(requeued.disposition, Acceptance::Accepted);
        // A dispatcher retry under the same idempotency key converges.
        let replay = handle
            .requeue_failed_create(requeue_submission("a", 1, "requeue-2", "requeue-1"))
            .await
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id, requeued.operation.id);
        let states = handle.latest_create_states().await.unwrap();
        assert_eq!(states.len(), 1);
        assert_eq!(
            states[0].1.as_ref().unwrap().operation_id,
            requeued.operation.id
        );
        handle.shutdown().await.unwrap();
        join.join().await.unwrap();
        // Durable across restart.
        let (handle, _execution, join) = AuthorityActor::spawn_with_execution(
            OperationService::open_existing(&path).unwrap(),
            2,
        )
        .unwrap();
        let states = handle.latest_create_states().await.unwrap();
        assert_eq!(
            states[0].1.as_ref().unwrap().status,
            OperationStatus::Accepted
        );
        handle.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[test]
    fn crash_during_redrive_preserves_the_requeued_create_as_inspect_required() {
        // #368 design §7 "crash-during-re-drive": the requeued create is
        // an ordinary journaled operation, so a crash between claim and
        // finish must surface through the EXISTING restart
        // classification as InspectRequired — never silently dropped,
        // never auto-resurrected (M2.4 terminality semantics unchanged).
        let (_dir, path, mut service) = service();
        terminally_fail_create(&mut service, "a", "op-1");
        let requeued = service
            .requeue_failed_create(requeue_submission("a", 1, "requeue-1", "requeue-1"))
            .unwrap();
        assert_eq!(requeued.disposition, Acceptance::Accepted);
        // The agent claims the re-drive, then the process dies mid-run.
        let token = AttemptToken::new("attempt-crash").unwrap();
        assert!(matches!(
            service
                .claim_attempt(&requeued.operation.id, &token)
                .unwrap(),
            ClaimResult::Acquired(_)
        ));
        drop(service);

        // Restart: the journal reopens and startup classification marks
        // the interrupted re-drive InspectRequired (the unmarked Running
        // op is excluded from the live snapshot until classified).
        let mut service = OperationService::new(CoreStore::open_existing(&path).unwrap());
        assert!(service.restart_operations().unwrap().is_empty());
        let classified = service.classify_restart_interrupted_operations().unwrap();
        assert_eq!(classified, vec![requeued.operation.id.clone()]);
        let pending = service.restart_operations().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].entry.operation.id, requeued.operation.id);
        assert_eq!(pending[0].disposition, RestartDisposition::InspectRequired);
        assert!(pending[0].recovery_assessment.is_some());
        // The interrupted re-drive stays Running-with-marker for operator
        // resolution — it is not auto-reclaimed.
        let requeued_entry = service.operation(&requeued.operation.id).unwrap();
        assert_eq!(requeued_entry.operation.status, OperationStatus::Running);
        assert!(requeued_entry.recovery_assessment.is_some());
        // The ORIGINAL failed create stays terminal across the restart.
        let original = service
            .operation(&OperationId::new("op-1").unwrap())
            .unwrap();
        assert_eq!(original.operation.status, OperationStatus::Failed);
    }

    fn volume_submission(command: MutationCommand, operation: &str, key: &str) -> SubmitMutation {
        SubmitMutation {
            operation_id: OperationId::new(operation).unwrap(),
            idempotency_scope: "local-api".to_owned(),
            idempotency_key: IdempotencyKey::new(key).unwrap(),
            expected_vm_version: None,
            metadata: OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "external-test".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            },
            command,
        }
    }

    #[test]
    fn volume_operation_idempotency_scope_uses_target() {
        let (_dir, _path, mut service) = service();
        let source = VolumeId::new("vol-source").unwrap();
        let target = VolumeId::new("vol-target").unwrap();
        let command = MutationCommand::CloneVolume {
            source_volume_id: source.clone(),
            target_volume_id: target.clone(),
            snapshot_name: "snap-1".to_owned(),
            source_generation: version(3),
        };
        assert_eq!(
            command.subject(),
            OperationSubject::Volume(target.clone()),
            "a clone is journaled against its target volume"
        );

        let accepted = service
            .submit(volume_submission(command.clone(), "clone-1", "clone-key"))
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(
            accepted.operation.subject,
            OperationSubject::Volume(target.clone())
        );
        assert!(accepted.operation.vm_id().is_none());
        assert_eq!(accepted.accepted_resource_version, version(1));

        // Same target + identical request is an idempotent replay.
        let replay = service
            .submit(volume_submission(command, "clone-2", "clone-key"))
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id, accepted.operation.id);
    }

    #[test]
    fn clone_replay_with_different_source_conflicts() {
        let (_dir, _path, mut service) = service();
        let target = VolumeId::new("vol-target").unwrap();
        let first = MutationCommand::CloneVolume {
            source_volume_id: VolumeId::new("vol-source-a").unwrap(),
            target_volume_id: target.clone(),
            snapshot_name: "snap-1".to_owned(),
            source_generation: version(3),
        };
        service
            .submit(volume_submission(first, "clone-1", "clone-key"))
            .unwrap();
        // Same idempotency key/target, different source: the canonical
        // fingerprint binds the source, so this can never replay the first.
        let conflicting = MutationCommand::CloneVolume {
            source_volume_id: VolumeId::new("vol-source-b").unwrap(),
            target_volume_id: target,
            snapshot_name: "snap-1".to_owned(),
            source_generation: version(3),
        };
        let error = service
            .submit(volume_submission(conflicting, "clone-2", "clone-key"))
            .unwrap_err();
        assert!(
            matches!(
                error,
                OperationServiceError::Store(StoreError::IdempotencyConflict { .. })
            ),
            "expected idempotency conflict, got {error:?}"
        );
    }

    #[test]
    fn volume_submission_below_journaled_generation_is_refused() {
        let (_dir, _path, mut service) = service();
        let volume = VolumeId::new("vol-fenced").unwrap();
        let command = MutationCommand::SnapshotVolume {
            volume_id: volume.clone(),
            snapshot_name: "snap-1".to_owned(),
            source_generation: version(5),
        };

        let mut newer = volume_submission(command.clone(), "snap-new", "snap-key-new");
        newer.metadata.legacy_generation = Some(5);
        service
            .submit(newer)
            .expect("the first volume snapshot generation is accepted");

        // m7: a delayed older volume RPC must not be journaled after a
        // newer accepted generation for the same volume. Volume-subject
        // operations carry no vm_id, so this fence is separate from #801.
        let mut stale = volume_submission(command, "snap-old", "snap-key-old");
        stale.metadata.legacy_generation = Some(4);
        let error = service.submit(stale).expect_err("stale volume generation");
        match error {
            OperationServiceError::Store(StoreError::StaleGeneration {
                kind,
                id,
                offered,
                journaled,
            }) => {
                assert_eq!(kind, "volume");
                assert_eq!(id, volume.as_str());
                assert_eq!(offered, 4);
                assert_eq!(journaled, 5);
            }
            other => panic!("expected StaleGeneration for the volume, got {other:?}"),
        }
    }

    #[test]
    fn volume_command_has_no_vm_subject() {
        let source = VolumeId::new("vol-source").unwrap();
        let target = VolumeId::new("vol-target").unwrap();
        let snapshot = MutationCommand::SnapshotVolume {
            volume_id: source.clone(),
            snapshot_name: "snap-1".to_owned(),
            source_generation: version(2),
        };
        assert_eq!(snapshot.subject(), OperationSubject::Volume(source));
        assert!(snapshot.vm_id().is_none());

        let clone = MutationCommand::CloneVolume {
            source_volume_id: VolumeId::new("vol-source").unwrap(),
            target_volume_id: target.clone(),
            snapshot_name: "snap-1".to_owned(),
            source_generation: version(2),
        };
        assert_eq!(clone.subject(), OperationSubject::Volume(target));
        assert!(clone.vm_id().is_none());

        let snapshot_vm = MutationCommand::SnapshotVm {
            vm_id: VmId::new("vm-a").unwrap(),
            snapshot_name: "snap-1".to_owned(),
        };
        assert_eq!(
            snapshot_vm.subject(),
            OperationSubject::Vm(VmId::new("vm-a").unwrap())
        );
        assert_eq!(snapshot_vm.vm_id(), Some(&VmId::new("vm-a").unwrap()));
    }

    fn delete_volume_command(
        volume_id: &str,
        owner_id: &str,
        volume_kind: &str,
        backend_class: &str,
        source_generation: u64,
        expected_generation: u64,
    ) -> MutationCommand {
        MutationCommand::DeleteVolume {
            volume_id: VolumeId::new(volume_id).unwrap(),
            source_generation: version(source_generation),
            expected_generation: version(expected_generation),
            backend_class: backend_class.to_owned(),
            nfs_mount_path: None,
            nfs_fsid: None,
            image_type: None,
            migratable: None,
            owner_id: owner_id.to_owned(),
            volume_kind: volume_kind.to_owned(),
            create_reclaim_operation_id: None,
            create_reclaim_vm_id: None,
        }
    }

    #[test]
    fn lock_subjects_canonicalize_attach_detach_and_volume_operations() {
        let volume_a = VolumeId::new("vol-a").unwrap();
        let volume_z = VolumeId::new("vol-z").unwrap();
        let vm_b = VmId::new("vm-b").unwrap();

        let snapshot = MutationCommand::SnapshotVolume {
            volume_id: volume_a.clone(),
            snapshot_name: "snap-1".to_owned(),
            source_generation: version(2),
        };
        assert_eq!(
            snapshot.lock_subjects(),
            vec![OperationSubject::Volume(volume_a.clone())]
        );

        let delete = delete_volume_command("vol-a", "u-operator", "data", "local", 5, 4);
        assert_eq!(
            delete.lock_subjects(),
            vec![OperationSubject::Volume(volume_a.clone())]
        );

        // Clone source/target come out in canonical VolumeId order even when
        // the source sorts after the target. Equal ids collapse to one lock
        // (validation rejects a same-volume clone; this is defense in depth).
        let clone = MutationCommand::CloneVolume {
            source_volume_id: volume_z.clone(),
            target_volume_id: volume_a.clone(),
            snapshot_name: "snap-1".to_owned(),
            source_generation: version(2),
        };
        assert_eq!(
            clone.lock_subjects(),
            vec![
                OperationSubject::Volume(volume_a.clone()),
                OperationSubject::Volume(volume_z.clone()),
            ]
        );
        let degenerate_clone = MutationCommand::CloneVolume {
            source_volume_id: volume_a.clone(),
            target_volume_id: volume_a.clone(),
            snapshot_name: "snap-1".to_owned(),
            source_generation: version(2),
        };
        assert_eq!(
            degenerate_clone.lock_subjects(),
            vec![OperationSubject::Volume(volume_a.clone())]
        );

        let attachment: cellhv_core_types::StorageAttachmentRef =
            serde_json::from_value(serde_json::json!({
                "attachment_id": "disk-a",
                "storage_ref": "vol-a",
                "read_only": false,
            }))
            .unwrap();
        let attach = MutationCommand::AttachVolume {
            vm_id: vm_b.clone(),
            attachment,
            online: false,
        };
        assert_eq!(
            attach.lock_subjects(),
            vec![
                OperationSubject::Vm(vm_b.clone()),
                OperationSubject::Volume(volume_a.clone()),
            ]
        );
        let detach = MutationCommand::DetachVolume {
            vm_id: vm_b.clone(),
            attachment_id: "disk-a".to_owned(),
            storage_ref: "vol-a".to_owned(),
        };
        assert_eq!(detach.lock_subjects(), attach.lock_subjects());

        // A malformed/empty storage_ref never panics and still locks the VM.
        let malformed_attach = MutationCommand::AttachVolume {
            vm_id: vm_b.clone(),
            attachment: cellhv_core_types::StorageAttachmentRef {
                storage_ref: String::new(),
                ..serde_json::from_value(serde_json::json!({
                    "attachment_id": "disk-a",
                    "storage_ref": "vol-a",
                    "read_only": false,
                }))
                .unwrap()
            },
            online: false,
        };
        assert_eq!(
            malformed_attach.lock_subjects(),
            vec![OperationSubject::Vm(vm_b)]
        );
    }

    #[test]
    fn delete_volume_command_carries_distinct_generations_and_validates_provenance() {
        let (_dir, _path, mut service) = service();
        let command = delete_volume_command("vol-del", "u-operator", "data", "local", 5, 4);
        let accepted = service
            .submit(volume_submission(command.clone(), "del-1", "del-key"))
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(
            accepted.operation.subject,
            OperationSubject::Volume(VolumeId::new("vol-del").unwrap())
        );
        let entry = service
            .operation(&OperationId::new("del-1").unwrap())
            .unwrap();
        let envelope = CanonicalRequest::try_from_value(&entry.request)
            .unwrap()
            .expect("canonical delete envelope");
        assert_eq!(
            envelope.command,
            delete_volume_command("vol-del", "u-operator", "data", "local", 5, 4),
            "dispatch target (source_generation) and caller expected_generation stay distinct"
        );
        assert_eq!(envelope.expected_vm_version, serde_json::json!(null));

        let replay = service
            .submit(volume_submission(command, "del-2", "del-key"))
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id.as_str(), "del-1");

        // A changed caller expected generation is a different request and
        // must conflict with the recorded idempotency key rather than replay.
        let changed_expected =
            delete_volume_command("vol-del", "u-operator", "data", "local", 5, 3);
        let error = service
            .submit(volume_submission(changed_expected, "del-3", "del-key"))
            .unwrap_err();
        assert!(
            matches!(
                error,
                OperationServiceError::Store(StoreError::IdempotencyConflict { .. })
            ),
            "expected idempotency conflict from expected_generation change, got {error:?}"
        );

        // Zero generations are rejected at the domain boundary (ResourceVersion
        // deserialization), including a hand-written zero expected_generation.
        for field in ["source_generation", "expected_generation"] {
            let mut value = serde_json::to_value(delete_volume_command(
                "vol-del",
                "u-operator",
                "data",
                "local",
                5,
                4,
            ))
            .unwrap();
            value[field] = serde_json::json!(0);
            assert!(
                serde_json::from_value::<MutationCommand>(value).is_err(),
                "zero {field} must be rejected"
            );
        }

        let nfs_spec = serde_json::json!({
            "image_type": "raw",
            "nfs": {
                "mount_path": "/mnt/chv-shared",
                "fsid": "0x1",
                "image_type": "raw",
                "migratable": true
            }
        });
        let nfs_intent = adapt_nfs_delete_command(&nfs_spec);
        service
            .submit(volume_submission(nfs_intent, "del-nfs", "del-nfs-key"))
            .expect("valid nfs delete must be accepted");
        let nfs_entry = service
            .operation(&OperationId::new("del-nfs").unwrap())
            .unwrap();
        let nfs_envelope = CanonicalRequest::try_from_value(&nfs_entry.request)
            .unwrap()
            .expect("nfs envelope");
        assert!(matches!(
            nfs_envelope.command,
            MutationCommand::DeleteVolume {
                nfs_mount_path: Some(ref mount),
                nfs_fsid: Some(ref fsid),
                image_type: Some(ref image),
                migratable: Some(true),
                ..
            } if mount == "/mnt/chv-shared" && fsid == "0x1" && image == "raw"
        ));

        let invalid = [
            (
                "unsafe owner",
                delete_volume_command("vol-bad", "../u", "data", "local", 5, 4),
            ),
            (
                "empty owner",
                delete_volume_command("vol-bad", "", "data", "local", 5, 4),
            ),
            (
                "non-data kind",
                delete_volume_command("vol-bad", "u", "root", "local", 5, 4),
            ),
            (
                "unknown class",
                delete_volume_command("vol-bad", "u", "data", "bogus", 5, 4),
            ),
            (
                "unsafe volume id",
                delete_volume_command("../vol", "u", "data", "local", 5, 4),
            ),
            (
                "local with nfs identity",
                MutationCommand::DeleteVolume {
                    volume_id: VolumeId::new("vol-bad").unwrap(),
                    source_generation: version(5),
                    expected_generation: version(4),
                    backend_class: "local".to_owned(),
                    nfs_mount_path: Some("/mnt/chv-shared".to_owned()),
                    nfs_fsid: Some("0x1".to_owned()),
                    image_type: Some("raw".to_owned()),
                    migratable: Some(true),
                    owner_id: "u".to_owned(),
                    volume_kind: "data".to_owned(),
                    create_reclaim_operation_id: None,
                    create_reclaim_vm_id: None,
                },
            ),
            (
                "nfs missing identity",
                delete_volume_command("vol-bad", "u", "data", "nfs", 5, 4),
            ),
            (
                "nfs relative mount",
                MutationCommand::DeleteVolume {
                    volume_id: VolumeId::new("vol-bad").unwrap(),
                    source_generation: version(5),
                    expected_generation: version(4),
                    backend_class: "nfs".to_owned(),
                    nfs_mount_path: Some("relative".to_owned()),
                    nfs_fsid: Some("0x1".to_owned()),
                    image_type: Some("raw".to_owned()),
                    migratable: Some(true),
                    owner_id: "u".to_owned(),
                    volume_kind: "data".to_owned(),
                    create_reclaim_operation_id: None,
                    create_reclaim_vm_id: None,
                },
            ),
            (
                "nfs empty fsid",
                MutationCommand::DeleteVolume {
                    volume_id: VolumeId::new("vol-bad").unwrap(),
                    source_generation: version(5),
                    expected_generation: version(4),
                    backend_class: "nfs".to_owned(),
                    nfs_mount_path: Some("/mnt/chv-shared".to_owned()),
                    nfs_fsid: Some("  ".to_owned()),
                    image_type: Some("raw".to_owned()),
                    migratable: Some(true),
                    owner_id: "u".to_owned(),
                    volume_kind: "data".to_owned(),
                    create_reclaim_operation_id: None,
                    create_reclaim_vm_id: None,
                },
            ),
            (
                "nfs unsupported image type",
                MutationCommand::DeleteVolume {
                    volume_id: VolumeId::new("vol-bad").unwrap(),
                    source_generation: version(5),
                    expected_generation: version(4),
                    backend_class: "nfs".to_owned(),
                    nfs_mount_path: Some("/mnt/chv-shared".to_owned()),
                    nfs_fsid: Some("0x1".to_owned()),
                    image_type: Some("vmdk".to_owned()),
                    migratable: Some(true),
                    owner_id: "u".to_owned(),
                    volume_kind: "data".to_owned(),
                    create_reclaim_operation_id: None,
                    create_reclaim_vm_id: None,
                },
            ),
        ];
        for (index, (label, command)) in invalid.into_iter().enumerate() {
            let key = format!("del-invalid-{index}");
            let error = service
                .submit(volume_submission(command, &format!("op-{key}"), &key))
                .expect_err(label);
            assert!(
                matches!(error, OperationServiceError::Invalid(_)),
                "{label} must fail validation, got {error:?}"
            );
        }
    }

    fn create_reclaim_delete_command(
        volume_kind: &str,
        backend_class: &str,
        source_generation: u64,
        expected_generation: u64,
        create_operation_id: Option<&str>,
        create_vm_id: Option<&str>,
    ) -> MutationCommand {
        let (nfs_mount_path, nfs_fsid, image_type, migratable) = if backend_class == "nfs" {
            (
                Some("/mnt/chv-shared".to_owned()),
                Some("0x1".to_owned()),
                Some("raw".to_owned()),
                Some(true),
            )
        } else {
            (None, None, None, None)
        };
        MutationCommand::DeleteVolume {
            volume_id: VolumeId::new("vol-boot-974").unwrap(),
            source_generation: version(source_generation),
            expected_generation: version(expected_generation),
            backend_class: backend_class.to_owned(),
            nfs_mount_path,
            nfs_fsid,
            image_type,
            migratable,
            owner_id: "u-operator".to_owned(),
            volume_kind: volume_kind.to_owned(),
            create_reclaim_operation_id: create_operation_id.map(str::to_owned),
            create_reclaim_vm_id: create_vm_id.map(str::to_owned),
        }
    }

    #[test]
    fn delete_volume_create_reclaim_identity_is_narrow_and_safe() {
        let (_dir, _path, mut service) = service();
        // Accepted: boot/NULL lineage with safe matching identity, fresh
        // tombstone generation, and a supported class.
        for (index, (kind, class)) in [("boot", "local"), ("", "lvm"), ("boot", "nfs")]
            .into_iter()
            .enumerate()
        {
            let command = create_reclaim_delete_command(
                kind,
                class,
                5,
                4,
                Some("op-create-974"),
                Some("vm-974"),
            );
            service
                .submit(volume_submission(
                    command,
                    &format!("op-del-reclaim-{index}"),
                    &format!("del-reclaim-key-{index}"),
                ))
                .unwrap_or_else(|error| {
                    panic!("valid create-reclaim delete for {class} must accept: {error:?}")
                });
        }

        let invalid = [
            (
                "unmarked boot delete",
                create_reclaim_delete_command("boot", "local", 5, 4, None, None),
            ),
            (
                "half identity pair",
                create_reclaim_delete_command("boot", "local", 5, 4, Some("op-create"), None),
            ),
            (
                "unsafe create operation id",
                create_reclaim_delete_command(
                    "boot",
                    "local",
                    5,
                    4,
                    Some("../op-create"),
                    Some("vm-974"),
                ),
            ),
            (
                "unsafe create vm id",
                create_reclaim_delete_command(
                    "boot",
                    "local",
                    5,
                    4,
                    Some("op-create"),
                    Some("../vm-974"),
                ),
            ),
            (
                "identity on data kind",
                create_reclaim_delete_command(
                    "data",
                    "local",
                    5,
                    4,
                    Some("op-create"),
                    Some("vm-974"),
                ),
            ),
            (
                "unsupported class",
                create_reclaim_delete_command(
                    "boot",
                    "iscsi",
                    5,
                    4,
                    Some("op-create"),
                    Some("vm-974"),
                ),
            ),
            (
                "stale equal generation",
                create_reclaim_delete_command(
                    "boot",
                    "local",
                    4,
                    4,
                    Some("op-create"),
                    Some("vm-974"),
                ),
            ),
            (
                "older source generation",
                create_reclaim_delete_command(
                    "boot",
                    "local",
                    3,
                    4,
                    Some("op-create"),
                    Some("vm-974"),
                ),
            ),
            ("unsafe owner", {
                let mut command = create_reclaim_delete_command(
                    "boot",
                    "local",
                    5,
                    4,
                    Some("op-create"),
                    Some("vm-974"),
                );
                if let MutationCommand::DeleteVolume { owner_id, .. } = &mut command {
                    *owner_id = "../owner".to_owned();
                }
                command
            }),
        ];
        for (index, (label, command)) in invalid.into_iter().enumerate() {
            let error = service
                .submit(volume_submission(
                    command,
                    &format!("op-del-invalid-{index}"),
                    &format!("del-invalid-key-{index}"),
                ))
                .expect_err(label);
            assert!(
                matches!(error, OperationServiceError::Invalid(_)),
                "{label} must fail validation, got {error:?}"
            );
        }

        // Self-referential identity is rejected against the journal operation
        // id, not only against the creating operation's own record.
        let error = service
            .submit(volume_submission(
                create_reclaim_delete_command(
                    "boot",
                    "local",
                    5,
                    4,
                    Some("op-self-reclaim"),
                    Some("vm-974"),
                ),
                "op-self-reclaim",
                "del-self-reclaim-key",
            ))
            .expect_err("self-referential create-reclaim identity");
        assert!(
            matches!(error, OperationServiceError::Invalid(_)),
            "self-referential identity must fail validation, got {error:?}"
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn create_volume_command(
        volume_id: &str,
        owner_id: &str,
        volume_kind: &str,
        backend_class: &str,
        source_generation: u64,
        size_bytes: u64,
        image_type: Option<&str>,
        migratable: Option<bool>,
    ) -> MutationCommand {
        MutationCommand::CreateVolume {
            volume_id: VolumeId::new(volume_id).unwrap(),
            source_generation: version(source_generation),
            backend_class: backend_class.to_owned(),
            size_bytes,
            image_type: image_type.map(str::to_owned),
            migratable,
            nfs_mount_path: None,
            nfs_fsid: None,
            owner_id: owner_id.to_owned(),
            volume_kind: volume_kind.to_owned(),
        }
    }

    #[test]
    fn create_volume_command_is_volume_subject_and_validates_provenance() {
        let (_dir, _path, mut service) = service();
        let command = create_volume_command(
            "vol-create",
            "u-operator",
            "data",
            "local",
            1,
            4096,
            Some("raw"),
            Some(true),
        );
        assert_eq!(
            command.subject(),
            OperationSubject::Volume(VolumeId::new("vol-create").unwrap())
        );
        assert!(command.vm_id().is_none());
        assert_eq!(command.kind(), OperationKind::CreateVolume);
        assert_eq!(command.source_generation(), Some(version(1)));
        assert_eq!(
            command.lock_subjects(),
            vec![OperationSubject::Volume(
                VolumeId::new("vol-create").unwrap()
            )]
        );

        let accepted = service
            .submit(volume_submission(command.clone(), "create-1", "create-key"))
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.operation.kind, OperationKind::CreateVolume);
        assert_eq!(
            accepted.operation.subject,
            OperationSubject::Volume(VolumeId::new("vol-create").unwrap())
        );
        assert!(accepted.operation.vm_id().is_none());
        let entry = service
            .operation(&OperationId::new("create-1").unwrap())
            .unwrap();
        let envelope = CanonicalRequest::try_from_value(&entry.request)
            .unwrap()
            .expect("canonical create envelope");
        assert_eq!(envelope.command, command);
        assert_eq!(envelope.expected_vm_version, serde_json::json!(null));

        let replay = service
            .submit(volume_submission(command.clone(), "create-2", "create-key"))
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id.as_str(), "create-1");

        let changed_size = create_volume_command(
            "vol-create",
            "u-operator",
            "data",
            "local",
            1,
            8192,
            Some("raw"),
            Some(true),
        );
        assert!(matches!(
            service.submit(volume_submission(changed_size, "create-3", "create-key")),
            Err(OperationServiceError::Store(
                StoreError::IdempotencyConflict { .. }
            ))
        ));

        // Volume operations reject an expected VM version.
        let mut with_vm_version = volume_submission(
            command.clone(),
            "create-vm-version",
            "create-vm-version-key",
        );
        with_vm_version.expected_vm_version = Some(version(1));
        assert!(matches!(
            service.submit(with_vm_version),
            Err(OperationServiceError::Invalid(_))
        ));

        // A zero source generation cannot deserialize as a ResourceVersion.
        let mut zero_generation = serde_json::to_value(&command).unwrap();
        zero_generation["source_generation"] = serde_json::json!(0);
        assert!(serde_json::from_value::<MutationCommand>(zero_generation).is_err());

        // Maximum bounded size is accepted; one byte over is refused.
        let max_size = create_volume_command(
            "vol-max",
            "u-operator",
            "data",
            "local",
            1,
            MAX_VOLUME_BYTES as u64,
            None,
            None,
        );
        service
            .submit(volume_submission(max_size, "create-max", "create-max-key"))
            .expect("MAX_VOLUME_BYTES must be a valid create size");

        let mut with_nfs = create_volume_command(
            "vol-nfs-field",
            "u-operator",
            "data",
            "local",
            1,
            4096,
            None,
            None,
        );
        if let MutationCommand::CreateVolume {
            nfs_mount_path,
            nfs_fsid,
            ..
        } = &mut with_nfs
        {
            *nfs_mount_path = Some("/mnt/chv-shared".to_owned());
            *nfs_fsid = Some("0x1".to_owned());
        }

        let invalid = [
            (
                "unsafe owner",
                create_volume_command("vol-bad", "../u", "data", "local", 1, 4096, None, None),
            ),
            (
                "empty owner",
                create_volume_command("vol-bad", "", "data", "local", 1, 4096, None, None),
            ),
            (
                "unsafe volume id",
                create_volume_command("../vol", "u", "data", "local", 1, 4096, None, None),
            ),
            (
                "non-data kind",
                create_volume_command("vol-bad", "u", "root", "local", 1, 4096, None, None),
            ),
            (
                "lvm class",
                create_volume_command("vol-bad", "u", "data", "lvm", 1, 4096, None, None),
            ),
            (
                "nfs class",
                create_volume_command("vol-bad", "u", "data", "nfs", 1, 4096, None, None),
            ),
            (
                "ceph class",
                create_volume_command("vol-bad", "u", "data", "ceph", 1, 4096, None, None),
            ),
            (
                "iscsi class",
                create_volume_command("vol-bad", "u", "data", "iscsi", 1, 4096, None, None),
            ),
            (
                "unknown class",
                create_volume_command("vol-bad", "u", "data", "bogus", 1, 4096, None, None),
            ),
            (
                "zero size",
                create_volume_command("vol-bad", "u", "data", "local", 1, 0, None, None),
            ),
            (
                "oversized",
                create_volume_command(
                    "vol-bad",
                    "u",
                    "data",
                    "local",
                    1,
                    MAX_VOLUME_BYTES as u64 + 1,
                    None,
                    None,
                ),
            ),
            ("nfs fields on local", with_nfs),
            (
                "qcow2 image",
                create_volume_command(
                    "vol-bad",
                    "u",
                    "data",
                    "local",
                    1,
                    4096,
                    Some("qcow2"),
                    None,
                ),
            ),
            (
                "unknown image",
                create_volume_command("vol-bad", "u", "data", "local", 1, 4096, Some("vmdk"), None),
            ),
        ];
        for (index, (label, command)) in invalid.into_iter().enumerate() {
            let key = format!("create-invalid-{index}");
            let error = service
                .submit(volume_submission(command, &format!("op-{key}"), &key))
                .expect_err(label);
            assert!(
                matches!(error, OperationServiceError::Invalid(_)),
                "{label} must fail validation, got {error:?}"
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn resize_volume_command(
        volume_id: &str,
        owner_id: &str,
        volume_kind: &str,
        backend_class: &str,
        source_generation: u64,
        expected_generation: u64,
        current_size_bytes: u64,
        size_bytes: u64,
        image_type: Option<&str>,
        migratable: Option<bool>,
    ) -> MutationCommand {
        MutationCommand::ResizeVolume {
            volume_id: VolumeId::new(volume_id).unwrap(),
            source_generation: version(source_generation),
            expected_generation: version(expected_generation),
            backend_class: backend_class.to_owned(),
            size_bytes,
            current_size_bytes,
            image_type: image_type.map(str::to_owned),
            migratable,
            nfs_mount_path: None,
            nfs_fsid: None,
            owner_id: owner_id.to_owned(),
            volume_kind: volume_kind.to_owned(),
            attached_vm_id: None,
            online: false,
            attachment_id: None,
        }
    }

    #[test]
    fn resize_volume_command_is_volume_subject_and_validates_qualification() {
        let (_dir, _path, mut service) = service();
        let command = resize_volume_command(
            "vol-resize",
            "u-operator",
            "data",
            "local",
            3,
            2,
            4096,
            8192,
            Some("raw"),
            Some(true),
        );
        assert_eq!(
            command.subject(),
            OperationSubject::Volume(VolumeId::new("vol-resize").unwrap())
        );
        assert!(command.vm_id().is_none());
        assert_eq!(command.kind(), OperationKind::ResizeVolume);
        assert_eq!(command.source_generation(), Some(version(3)));
        assert_eq!(
            command.lock_subjects(),
            vec![OperationSubject::Volume(
                VolumeId::new("vol-resize").unwrap()
            )]
        );

        let accepted = service
            .submit(volume_submission(command.clone(), "resize-1", "resize-key"))
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.operation.kind, OperationKind::ResizeVolume);
        assert_eq!(
            accepted.operation.subject,
            OperationSubject::Volume(VolumeId::new("vol-resize").unwrap())
        );
        let entry = service
            .operation(&OperationId::new("resize-1").unwrap())
            .unwrap();
        let envelope = CanonicalRequest::try_from_value(&entry.request)
            .unwrap()
            .expect("canonical resize envelope");
        assert_eq!(envelope.command, command);
        assert_eq!(envelope.expected_vm_version, serde_json::json!(null));

        let replay = service
            .submit(volume_submission(command.clone(), "resize-2", "resize-key"))
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id.as_str(), "resize-1");

        let changed_size = resize_volume_command(
            "vol-resize",
            "u-operator",
            "data",
            "local",
            3,
            2,
            4096,
            12288,
            Some("raw"),
            Some(true),
        );
        assert!(matches!(
            service.submit(volume_submission(changed_size, "resize-3", "resize-key")),
            Err(OperationServiceError::Store(
                StoreError::IdempotencyConflict { .. }
            ))
        ));

        let mut with_vm_version =
            volume_submission(command.clone(), "resize-vm-version", "resize-vm-key");
        with_vm_version.expected_vm_version = Some(version(1));
        assert!(matches!(
            service.submit(with_vm_version),
            Err(OperationServiceError::Invalid(_))
        ));

        for field in ["source_generation", "expected_generation"] {
            let mut zero = serde_json::to_value(&command).unwrap();
            zero[field] = serde_json::json!(0);
            assert!(
                serde_json::from_value::<MutationCommand>(zero).is_err(),
                "zero {field} cannot deserialize as a ResourceVersion"
            );
        }

        let max_size = resize_volume_command(
            "vol-max",
            "u-operator",
            "data",
            "local",
            3,
            2,
            MAX_VOLUME_BYTES as u64 - 1,
            MAX_VOLUME_BYTES as u64,
            None,
            None,
        );
        service
            .submit(volume_submission(max_size, "resize-max", "resize-max-key"))
            .expect("MAX_VOLUME_BYTES must be a valid resize size");

        let mut with_nfs = resize_volume_command(
            "vol-nfs-field",
            "u-operator",
            "data",
            "local",
            3,
            2,
            4096,
            8192,
            None,
            None,
        );
        if let MutationCommand::ResizeVolume {
            nfs_mount_path,
            nfs_fsid,
            ..
        } = &mut with_nfs
        {
            *nfs_mount_path = Some("/mnt/chv-shared".to_owned());
            *nfs_fsid = Some("0x1".to_owned());
        }

        let invalid = [
            (
                "unsafe owner",
                resize_volume_command(
                    "vol-bad", "../u", "data", "local", 3, 2, 4096, 8192, None, None,
                ),
            ),
            (
                "empty owner",
                resize_volume_command("vol-bad", "", "data", "local", 3, 2, 4096, 8192, None, None),
            ),
            (
                "unsafe volume id",
                resize_volume_command("../vol", "u", "data", "local", 3, 2, 4096, 8192, None, None),
            ),
            (
                "non-data kind",
                resize_volume_command(
                    "vol-bad", "u", "root", "local", 3, 2, 4096, 8192, None, None,
                ),
            ),
            (
                "lvm class",
                resize_volume_command("vol-bad", "u", "data", "lvm", 3, 2, 4096, 8192, None, None),
            ),
            (
                "nfs class",
                resize_volume_command("vol-bad", "u", "data", "nfs", 3, 2, 4096, 8192, None, None),
            ),
            (
                "ceph class",
                resize_volume_command("vol-bad", "u", "data", "ceph", 3, 2, 4096, 8192, None, None),
            ),
            (
                "iscsi class",
                resize_volume_command(
                    "vol-bad", "u", "data", "iscsi", 3, 2, 4096, 8192, None, None,
                ),
            ),
            (
                "unknown class",
                resize_volume_command(
                    "vol-bad", "u", "data", "bogus", 3, 2, 4096, 8192, None, None,
                ),
            ),
            (
                "zero current size",
                resize_volume_command("vol-bad", "u", "data", "local", 3, 2, 0, 8192, None, None),
            ),
            (
                "zero new size",
                resize_volume_command("vol-bad", "u", "data", "local", 3, 2, 4096, 0, None, None),
            ),
            (
                "shrink",
                resize_volume_command(
                    "vol-bad", "u", "data", "local", 3, 2, 8192, 4096, None, None,
                ),
            ),
            (
                "equal size",
                resize_volume_command(
                    "vol-bad", "u", "data", "local", 3, 2, 4096, 4096, None, None,
                ),
            ),
            (
                "oversized",
                resize_volume_command(
                    "vol-bad",
                    "u",
                    "data",
                    "local",
                    3,
                    2,
                    4096,
                    MAX_VOLUME_BYTES as u64 + 1,
                    None,
                    None,
                ),
            ),
            (
                "oversized current",
                resize_volume_command(
                    "vol-bad",
                    "u",
                    "data",
                    "local",
                    3,
                    2,
                    MAX_VOLUME_BYTES as u64 + 1,
                    MAX_VOLUME_BYTES as u64 + 2,
                    None,
                    None,
                ),
            ),
            ("nfs fields on local", with_nfs),
            (
                "qcow2 image",
                resize_volume_command(
                    "vol-bad",
                    "u",
                    "data",
                    "local",
                    3,
                    2,
                    4096,
                    8192,
                    Some("qcow2"),
                    None,
                ),
            ),
            (
                "unknown image",
                resize_volume_command(
                    "vol-bad",
                    "u",
                    "data",
                    "local",
                    3,
                    2,
                    4096,
                    8192,
                    Some("vmdk"),
                    None,
                ),
            ),
        ];
        for (index, (label, command)) in invalid.into_iter().enumerate() {
            let key = format!("resize-invalid-{index}");
            let error = service
                .submit(volume_submission(command, &format!("op-{key}"), &key))
                .expect_err(label);
            assert!(
                matches!(error, OperationServiceError::Invalid(_)),
                "{label} must fail validation, got {error:?}"
            );
        }
    }

    fn resize_volume_command_with_attached(
        volume_id: &str,
        attached_vm_id: Option<&str>,
    ) -> MutationCommand {
        let mut command = resize_volume_command(
            volume_id,
            "u-operator",
            "data",
            "local",
            3,
            2,
            4096,
            8192,
            Some("raw"),
            Some(true),
        );
        if let MutationCommand::ResizeVolume {
            attached_vm_id: slot,
            ..
        } = &mut command
        {
            *slot = attached_vm_id.map(|vm| VmId::new(vm).unwrap());
        }
        command
    }

    fn attach_storage(service: &mut OperationService, vm_id: &VmId, volume_id: &str) -> u64 {
        let expected = service.vm(vm_id).unwrap().resource_version.get();
        service
            .submit(submission(
                MutationCommand::AttachVolume {
                    vm_id: vm_id.clone(),
                    attachment: cellhv_core_types::StorageAttachmentRef {
                        attachment_id: "disk-b3".to_owned(),
                        storage_ref: volume_id.to_owned(),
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
                        qos: None,
                    },
                    online: false,
                },
                &format!("attach-b3-{volume_id}"),
                &format!("attach-b3-{volume_id}-key"),
                expected,
            ))
            .unwrap();
        expected + 1
    }

    #[test]
    fn resize_volume_attached_stopped_accepts_replays_and_locks_vm() {
        let (_dir, _path, mut service) = service();
        let vm_id = VmId::new("vm-b3-stopped").unwrap();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("vm-b3-stopped"),
                },
                "create-b3-stopped",
                "create-b3-stopped-key",
                1,
            ))
            .unwrap();
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Stopped)
            .unwrap();
        attach_storage(&mut service, &vm_id, "vol-b3-stopped");

        let command = resize_volume_command_with_attached("vol-b3-stopped", Some("vm-b3-stopped"));
        assert_eq!(
            command.lock_subjects(),
            vec![
                OperationSubject::Vm(vm_id.clone()),
                OperationSubject::Volume(VolumeId::new("vol-b3-stopped").unwrap()),
            ],
            "attached resize must lock both the volume and its durable VM so it cannot race StartVm"
        );
        let accepted = service
            .submit(volume_submission(
                command.clone(),
                "resize-b3-stopped",
                "resize-b3-stopped-key",
            ))
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(
            accepted.operation.subject,
            OperationSubject::Volume(VolumeId::new("vol-b3-stopped").unwrap())
        );
        let entry = service
            .operation(&OperationId::new("resize-b3-stopped").unwrap())
            .unwrap();
        let envelope = CanonicalRequest::try_from_value(&entry.request)
            .unwrap()
            .expect("canonical attached resize envelope");
        assert_eq!(envelope.command, command);
        assert_eq!(
            entry.request["command"]["attached_vm_id"],
            serde_json::json!("vm-b3-stopped")
        );

        let replay = service
            .submit(volume_submission(
                command,
                "resize-b3-stopped-replay",
                "resize-b3-stopped-key",
            ))
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id.as_str(), "resize-b3-stopped");

        // Pre-B3 detached canonical JSON stays byte-compatible: no
        // attached_vm_id key at all when the field is absent.
        let detached = resize_volume_command_with_attached("vol-b3-detached", None);
        let detached_json = serde_json::to_value(&detached).unwrap();
        assert!(
            detached_json.get("attached_vm_id").is_none(),
            "absent attached_vm_id must serialize omit for pre-B3 fingerprints: {detached_json}"
        );
    }

    #[test]
    fn resize_volume_attached_refuses_missing_mismatched_and_non_stopped_vm() {
        let (_dir, _path, mut service) = service();
        let vm_id = VmId::new("vm-b3-state").unwrap();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("vm-b3-state"),
                },
                "create-b3-state",
                "create-b3-state-key",
                1,
            ))
            .unwrap();
        let version_after_attach = attach_storage(&mut service, &vm_id, "vol-b3-state");
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Stopped)
            .unwrap();

        let refuse = |service: &mut OperationService,
                      label: &str,
                      command: MutationCommand,
                      code: &str| {
            let error = service
                .submit(volume_submission(
                    command,
                    &format!("resize-b3-{label}"),
                    &format!("resize-b3-{label}-key"),
                ))
                .expect_err(label);
            assert!(
                matches!(&error, OperationServiceError::Refused { code: actual, .. } if actual == code),
                "{label} must refuse with {code}, got {error:?}"
            );
        };

        refuse(
            &mut service,
            "required",
            resize_volume_command_with_attached("vol-b3-state", None),
            "RESIZE_ATTACHED_VM_REQUIRED",
        );
        refuse(
            &mut service,
            "mismatch",
            resize_volume_command_with_attached("vol-b3-state", Some("vm-other")),
            "RESIZE_ATTACHED_VM_MISMATCH",
        );
        // Supplied attached_vm_id for a detached volume.
        refuse(
            &mut service,
            "supplied-without-attachment",
            resize_volume_command_with_attached("vol-b3-detached", Some("vm-b3-state")),
            "RESIZE_ATTACHED_VM_MISMATCH",
        );

        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Unknown)
            .unwrap();
        refuse(
            &mut service,
            "unobserved",
            resize_volume_command_with_attached("vol-b3-state", Some("vm-b3-state")),
            "RESIZE_VM_STATE_UNOBSERVED",
        );

        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Running)
            .unwrap();
        service
            .submit(submission(
                MutationCommand::StartVm {
                    vm_id: vm_id.clone(),
                },
                "start-b3-state",
                "start-b3-state-key",
                version_after_attach,
            ))
            .unwrap();
        refuse(
            &mut service,
            "desired-running",
            resize_volume_command_with_attached("vol-b3-state", Some("vm-b3-state")),
            "RESIZE_VM_NOT_STOPPED",
        );
        service
            .submit(submission(
                MutationCommand::PauseVm {
                    vm_id: vm_id.clone(),
                },
                "pause-b3-state",
                "pause-b3-state-key",
                version_after_attach + 1,
            ))
            .unwrap();
        refuse(
            &mut service,
            "paused",
            resize_volume_command_with_attached("vol-b3-state", Some("vm-b3-state")),
            "RESIZE_VM_NOT_STOPPED",
        );
        // Desired stopped but observed still Running must fail closed.
        service
            .submit(submission(
                MutationCommand::StopVm {
                    vm_id: vm_id.clone(),
                },
                "stop-b3-state",
                "stop-b3-state-key",
                version_after_attach + 2,
            ))
            .unwrap();
        refuse(
            &mut service,
            "observed-running",
            resize_volume_command_with_attached("vol-b3-state", Some("vm-b3-state")),
            "RESIZE_VM_NOT_STOPPED",
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn restore_volume_command(
        volume_id: &str,
        snapshot_name: &str,
        owner_id: &str,
        volume_kind: &str,
        backend_class: &str,
        source_generation: u64,
        expected_generation: u64,
        volume_spec_json: &[u8],
    ) -> MutationCommand {
        MutationCommand::RestoreVolume {
            volume_id: VolumeId::new(volume_id).unwrap(),
            snapshot_name: snapshot_name.to_owned(),
            source_generation: version(source_generation),
            expected_generation: version(expected_generation),
            backend_class: backend_class.to_owned(),
            volume_spec_json: volume_spec_json.to_vec(),
            owner_id: owner_id.to_owned(),
            volume_kind: volume_kind.to_owned(),
        }
    }

    #[test]
    fn restore_volume_command_is_volume_subject_and_validates_qualification() {
        let (_dir, _path, mut service) = service();
        let command = restore_volume_command(
            "vol-restore",
            "snap-1",
            "u-operator",
            "data",
            "local",
            4,
            3,
            br#"{"image_type":"raw","migratable":true}"#,
        );
        assert_eq!(
            command.subject(),
            OperationSubject::Volume(VolumeId::new("vol-restore").unwrap())
        );
        assert!(command.vm_id().is_none());
        assert_eq!(command.kind(), OperationKind::RestoreVolume);
        assert_eq!(command.source_generation(), Some(version(4)));
        assert_eq!(
            command.lock_subjects(),
            vec![OperationSubject::Volume(
                VolumeId::new("vol-restore").unwrap()
            )]
        );

        let accepted = service
            .submit(volume_submission(
                command.clone(),
                "restore-1",
                "restore-key",
            ))
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.operation.kind, OperationKind::RestoreVolume);
        assert_eq!(
            accepted.operation.subject,
            OperationSubject::Volume(VolumeId::new("vol-restore").unwrap())
        );
        assert_eq!(accepted.operation.status, OperationStatus::Accepted);

        let mut null_spec = command.clone();
        if let MutationCommand::RestoreVolume {
            volume_spec_json, ..
        } = &mut null_spec
        {
            *volume_spec_json = br#"{"image_type":null,"migratable":null}"#.to_vec();
        }
        let accepted_null = service
            .submit(volume_submission(
                null_spec,
                "restore-null",
                "restore-null-key",
            ))
            .unwrap();
        assert_eq!(accepted_null.disposition, Acceptance::Accepted);

        let mut empty_spec = command.clone();
        if let MutationCommand::RestoreVolume {
            volume_spec_json, ..
        } = &mut empty_spec
        {
            *volume_spec_json = Vec::new();
        }
        let accepted_empty = service
            .submit(volume_submission(
                empty_spec,
                "restore-empty",
                "restore-empty-key",
            ))
            .unwrap();
        assert_eq!(accepted_empty.disposition, Acceptance::Accepted);

        let mut nfs_spec = command.clone();
        if let MutationCommand::RestoreVolume {
            volume_spec_json, ..
        } = &mut nfs_spec
        {
            *volume_spec_json = br#"{"nfs":{"mount_path":"/mnt"}}"#.to_vec();
        }
        let invalid = vec![
            (
                "empty snapshot",
                restore_volume_command("vol-bad", "", "u", "data", "local", 4, 3, b"{}"),
            ),
            (
                "whitespace snapshot",
                restore_volume_command("vol-bad", " snap-1", "u", "data", "local", 4, 3, b"{}"),
            ),
            (
                "prefixed snapshot",
                restore_volume_command(
                    "vol-bad",
                    "snapshot_name=snap-1",
                    "u",
                    "data",
                    "local",
                    4,
                    3,
                    b"{}",
                ),
            ),
            (
                "long snapshot",
                restore_volume_command(
                    "vol-bad",
                    &"a".repeat(256),
                    "u",
                    "data",
                    "local",
                    4,
                    3,
                    b"{}",
                ),
            ),
            (
                "unsafe volume id",
                restore_volume_command("../vol", "snap-1", "u", "data", "local", 4, 3, b"{}"),
            ),
            (
                "unsafe owner id",
                restore_volume_command("vol-bad", "snap-1", "../u", "data", "local", 4, 3, b"{}"),
            ),
            (
                "non-ascii volume id",
                restore_volume_command("vol-é", "snap-1", "u", "data", "local", 4, 3, b"{}"),
            ),
            (
                "unsafe snapshot name",
                restore_volume_command("vol-bad", "snap/escape", "u", "data", "local", 4, 3, b"{}"),
            ),
            (
                "non-object spec",
                restore_volume_command(
                    "vol-bad",
                    "snap-1",
                    "u",
                    "data",
                    "local",
                    4,
                    3,
                    br#"["raw"]"#,
                ),
            ),
            (
                "unknown spec key",
                restore_volume_command(
                    "vol-bad",
                    "snap-1",
                    "u",
                    "data",
                    "local",
                    4,
                    3,
                    br#"{"size_bytes":4096}"#,
                ),
            ),
            (
                "non-bool migratable",
                restore_volume_command(
                    "vol-bad",
                    "snap-1",
                    "u",
                    "data",
                    "local",
                    4,
                    3,
                    br#"{"migratable":"yes"}"#,
                ),
            ),
            (
                "arbitrary nfs key",
                restore_volume_command(
                    "vol-bad",
                    "snap-1",
                    "u",
                    "data",
                    "local",
                    4,
                    3,
                    br#"{"nfs_extra":"x"}"#,
                ),
            ),
            (
                "mount_path key",
                restore_volume_command(
                    "vol-bad",
                    "snap-1",
                    "u",
                    "data",
                    "local",
                    4,
                    3,
                    br#"{"mount_path":"/mnt"}"#,
                ),
            ),
            (
                "non-local backend",
                restore_volume_command("vol-bad", "snap-1", "u", "data", "ceph", 4, 3, b"{}"),
            ),
            (
                "nfs backend",
                restore_volume_command("vol-bad", "snap-1", "u", "data", "nfs", 4, 3, b"{}"),
            ),
            (
                "non-data kind",
                restore_volume_command("vol-bad", "snap-1", "u", "iso", "local", 4, 3, b"{}"),
            ),
            (
                "invalid spec json",
                restore_volume_command("vol-bad", "snap-1", "u", "data", "local", 4, 3, b"{"),
            ),
            (
                "qcow2 spec",
                restore_volume_command(
                    "vol-bad",
                    "snap-1",
                    "u",
                    "data",
                    "local",
                    4,
                    3,
                    br#"{"image_type":"qcow2"}"#,
                ),
            ),
            (
                "unknown image type",
                restore_volume_command(
                    "vol-bad",
                    "snap-1",
                    "u",
                    "data",
                    "local",
                    4,
                    3,
                    br#"{"image_type":"vmdk"}"#,
                ),
            ),
            (
                "export_ref spec",
                restore_volume_command(
                    "vol-bad",
                    "snap-1",
                    "u",
                    "data",
                    "local",
                    4,
                    3,
                    br#"{"export_ref":"exp-1"}"#,
                ),
            ),
            (
                "nfs_mount_path spec",
                restore_volume_command(
                    "vol-bad",
                    "snap-1",
                    "u",
                    "data",
                    "local",
                    4,
                    3,
                    br#"{"nfs_mount_path":"/mnt"}"#,
                ),
            ),
        ];
        for (index, (label, command)) in invalid.into_iter().enumerate() {
            let key = format!("restore-invalid-{index}");
            let error = service
                .submit(volume_submission(command, &format!("op-{key}"), &key))
                .expect_err(label);
            assert!(
                matches!(error, OperationServiceError::Invalid(_)),
                "{label} must fail validation, got {error:?}"
            );
        }
        // The NFS-shaped spec from the mutated fixture must also be refused.
        let error = service
            .submit(volume_submission(
                nfs_spec,
                "op-restore-nfs-spec",
                "restore-nfs-spec",
            ))
            .expect_err("nfs spec");
        assert!(matches!(error, OperationServiceError::Invalid(_)));
    }

    fn restore_snapshot_command(
        vm_id: &str,
        snapshot_path: &str,
        expected_generation: ResourceVersion,
    ) -> MutationCommand {
        MutationCommand::RestoreSnapshot {
            vm_id: VmId::new(vm_id).unwrap(),
            snapshot_path: snapshot_path.to_owned(),
            expected_generation,
            restore_options: Default::default(),
        }
    }

    const RESTORE_TIMESTAMP_E: u64 = 1_798_454_372_505;

    #[test]
    fn restore_snapshot_command_is_vm_subject_and_validates_paths() {
        let (_dir, _path, mut service) = service();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("vm-restore"),
                },
                "create-vm-restore",
                "create-vm-restore-key",
                1,
            ))
            .unwrap();
        let timestamp_e = version(RESTORE_TIMESTAMP_E);
        assert_ne!(
            timestamp_e,
            version(1),
            "the CP desired generation E must be distinct from the Core CAS version V"
        );
        let command = restore_snapshot_command("vm-restore", "snap-1", timestamp_e);
        assert_eq!(
            command.subject(),
            OperationSubject::Vm(VmId::new("vm-restore").unwrap())
        );
        assert_eq!(command.vm_id(), Some(&VmId::new("vm-restore").unwrap()));
        assert_eq!(command.kind(), OperationKind::RestoreSnapshot);
        assert_eq!(command.source_generation(), None);
        assert_eq!(
            command.lock_subjects(),
            vec![OperationSubject::Vm(VmId::new("vm-restore").unwrap())]
        );

        // A timestamp-shaped caller-observed E that differs from the Core VM
        // CAS version V is accepted: E is only fingerprint-bound, while the
        // submission's expected_vm_version remains the Core CAS target.
        let accepted = service
            .submit(submission(
                command.clone(),
                "restore-snapshot-1",
                "restore-snapshot-key",
                1,
            ))
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.operation.kind, OperationKind::RestoreSnapshot);
        assert_eq!(
            accepted.operation.subject,
            OperationSubject::Vm(VmId::new("vm-restore").unwrap())
        );
        assert_eq!(accepted.operation.status, OperationStatus::Accepted);
        // Journal-only: desired VM state and resource version are untouched.
        let current = service.vm(&VmId::new("vm-restore").unwrap()).unwrap();
        assert_eq!(current.resource_version, version(1));
        assert_eq!(current, vm("vm-restore"));

        let replay = service
            .submit(submission(
                command.clone(),
                "restore-snapshot-retry",
                "restore-snapshot-key",
                1,
            ))
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id, accepted.operation.id);

        let entry = service.operation(&accepted.operation.id).unwrap();
        let parsed = CanonicalRequest::try_from_value(&entry.request)
            .unwrap()
            .expect("restore snapshot request must be a canonical envelope");
        assert_eq!(parsed.command, command);
        assert_eq!(
            parsed.expected_vm_version,
            serde_json::json!(1),
            "the canonical envelope keeps the Core CAS version V"
        );
        let MutationCommand::RestoreSnapshot {
            expected_generation,
            ..
        } = parsed.command
        else {
            panic!("expected RestoreSnapshot command");
        };
        assert_eq!(
            expected_generation, timestamp_e,
            "the journaled command keeps the CP desired generation E"
        );

        // The expected generation is bound into both the persisted command and
        // the canonical fingerprint: retrying the same idempotency key with a
        // different positive generation (even with the same Core CAS V)
        // conflicts instead of replaying.
        let changed =
            restore_snapshot_command("vm-restore", "snap-1", version(RESTORE_TIMESTAMP_E + 1));
        let error = service
            .submit(submission(
                changed,
                "restore-snapshot-changed-e",
                "restore-snapshot-key",
                1,
            ))
            .unwrap_err();
        assert!(
            matches!(
                error,
                OperationServiceError::Store(StoreError::IdempotencyConflict { .. })
            ),
            "expected idempotency conflict from expected_generation change, got {error:?}"
        );
        assert_eq!(
            service
                .operations()
                .unwrap()
                .into_iter()
                .filter(|entry| entry.operation.kind == OperationKind::RestoreSnapshot)
                .count(),
            1,
            "changed E must not journal a second row"
        );

        // The command's E is intentionally independent of expected_vm_version;
        // the same E/V pairing is accepted for a different command identity.
        let accepted_same_shape = service
            .submit(submission(
                restore_snapshot_command("vm-restore", "snap-2", timestamp_e),
                "restore-snapshot-2",
                "restore-snapshot-key-2",
                1,
            ))
            .unwrap();
        assert_eq!(accepted_same_shape.disposition, Acceptance::Accepted);
        assert_eq!(
            service.vm(&VmId::new("vm-restore").unwrap()).unwrap(),
            vm("vm-restore"),
            "journal-only restore must not bump the VM version"
        );

        // Zero is rejected at the domain deserialization boundary.
        let mut zero = serde_json::to_value(restore_snapshot_command(
            "vm-restore",
            "snap-1",
            timestamp_e,
        ))
        .unwrap();
        zero["expected_generation"] = serde_json::json!(0);
        assert!(
            serde_json::from_value::<MutationCommand>(zero).is_err(),
            "zero expected_generation must be rejected"
        );

        // The signed journal column rejects values above i64::MAX before any
        // write even though ResourceVersion can represent them.
        let overflow = ResourceVersion::new((i64::MAX as u64) + 1).unwrap();
        let error = service
            .submit(submission(
                restore_snapshot_command("vm-restore", "snap-1", overflow),
                "restore-snapshot-overflow-e",
                "restore-snapshot-overflow-e-key",
                1,
            ))
            .unwrap_err();
        assert!(
            matches!(error, OperationServiceError::Invalid(_)),
            "overflow expected_generation must be refused, got {error:?}"
        );
        assert!(
            service
                .operation(&OperationId::new("restore-snapshot-overflow-e").unwrap())
                .is_err(),
            "overflow expected_generation must not be journaled"
        );

        // Invalid restore options fail closed before journaling even when E is
        // a valid timestamp distinct from the Core CAS version.
        let invalid_options = RestoreOptions {
            prefault: Some(true),
            memory_restore_mode: Some(cellhv_core_types::MemoryRestoreMode::OnDemand),
        };
        let mut options_command = restore_snapshot_command("vm-restore", "snap-1", timestamp_e);
        let MutationCommand::RestoreSnapshot {
            restore_options, ..
        } = &mut options_command
        else {
            panic!("expected RestoreSnapshot command");
        };
        *restore_options = invalid_options;
        let error = service
            .submit(submission(
                options_command,
                "restore-snapshot-invalid-options",
                "restore-snapshot-invalid-options-key",
                1,
            ))
            .unwrap_err();
        assert!(
            matches!(error, OperationServiceError::Invalid(_)),
            "invalid restore options must be refused, got {error:?}"
        );
        assert!(
            service
                .operation(&OperationId::new("restore-snapshot-invalid-options").unwrap())
                .is_err(),
            "invalid restore options must not be journaled"
        );

        // A single normal relative filename and a structurally valid absolute
        // path are both accepted; runtime later confines the absolute parent.
        let valid_paths = [
            "snap_1.raw",
            "/var/lib/chv/runtime/vms/vm-restore/snapshots/snap-1",
        ];
        for (index, path) in valid_paths.into_iter().enumerate() {
            let op = format!("restore-snapshot-valid-{index}");
            let key = format!("restore-snapshot-valid-key-{index}");
            let accepted = service
                .submit(submission(
                    restore_snapshot_command("vm-restore", path, timestamp_e),
                    &op,
                    &key,
                    1,
                ))
                .unwrap();
            assert_eq!(accepted.operation.kind, OperationKind::RestoreSnapshot);
        }

        let boundary_path = format!("/{}/b", "a".repeat(4093));
        assert_eq!(boundary_path.len(), 4096);
        let accepted = service
            .submit(submission(
                restore_snapshot_command("vm-restore", &boundary_path, timestamp_e),
                "restore-snapshot-boundary",
                "restore-snapshot-boundary-key",
                1,
            ))
            .unwrap();
        assert_eq!(accepted.operation.kind, OperationKind::RestoreSnapshot);

        let over_boundary_path = format!("/{}/b", "a".repeat(4094));
        assert_eq!(over_boundary_path.len(), 4097);
        let long_path = format!("/{}/snap", "a".repeat(4095));
        let invalid_paths = [
            ("empty", String::new()),
            ("nul", "snap\0-1".to_owned()),
            ("backslash separator", "dir\\snap".to_owned()),
            ("absolute backslash separator", "/var\\snap".to_owned()),
            ("over boundary", over_boundary_path),
            ("too long", long_path),
            ("parent", "../snap".to_owned()),
            ("nested parent", "dir/../snap".to_owned()),
            ("absolute parent", "/var/lib/../snap".to_owned()),
            ("relative multi-component", "dir/snap".to_owned()),
            ("leading dot", "./snap".to_owned()),
            ("interior dot", "/var/./snap".to_owned()),
            ("trailing slash", "snap/".to_owned()),
            ("absolute trailing slash", "/var/snap/".to_owned()),
            ("double slash", "/var//snap".to_owned()),
            ("root only", "/".to_owned()),
            ("dot filename", ".".to_owned()),
            ("dotdot filename", "..".to_owned()),
            ("unsafe filename space", "snap name".to_owned()),
            ("unsafe filename slash", "snap/escape".to_owned()),
            ("unsafe filename semicolon", "snap;1".to_owned()),
            ("unsafe filename non-ascii", "snap-é".to_owned()),
            ("unsafe filename double dot", "snap..1".to_owned()),
            ("unsafe absolute filename", "/var/snap name".to_owned()),
        ];
        for (index, (label, path)) in invalid_paths.into_iter().enumerate() {
            let op = format!("restore-snapshot-invalid-{index}");
            let key = format!("restore-snapshot-invalid-key-{index}");
            let error = service
                .submit(submission(
                    restore_snapshot_command("vm-restore", &path, timestamp_e),
                    &op,
                    &key,
                    1,
                ))
                .expect_err(label);
            assert!(
                matches!(error, OperationServiceError::Invalid(_)),
                "{label} must fail validation, got {error:?}"
            );
            assert!(
                service.operation(&OperationId::new(&op).unwrap()).is_err(),
                "{label} must not be journaled"
            );
        }

        for (index, vm_id) in ["../vm", "vm/a", "vm-é"].into_iter().enumerate() {
            let op = format!("restore-snapshot-bad-vm-{index}");
            let key = format!("restore-snapshot-bad-vm-key-{index}");
            let error = service
                .submit(submission(
                    restore_snapshot_command(vm_id, "snap-1", timestamp_e),
                    &op,
                    &key,
                    1,
                ))
                .expect_err(vm_id);
            assert!(
                matches!(error, OperationServiceError::Invalid(_)),
                "unsafe vm_id {vm_id:?} must fail validation, got {error:?}"
            );
            assert!(
                service.operation(&OperationId::new(&op).unwrap()).is_err(),
                "unsafe vm_id {vm_id:?} must not be journaled"
            );
        }
    }

    #[test]
    fn restore_snapshot_rejects_stale_or_missing_vm_before_journaling() {
        let (_dir, _path, mut service) = service();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "create-1",
                "create-key",
                1,
            ))
            .unwrap();
        let timestamp_e = version(RESTORE_TIMESTAMP_E);

        // A timestamp-shaped E never weakens the Core CAS check on V: a stale
        // expected_vm_version is still refused before journaling.
        let stale = service
            .submit(submission(
                restore_snapshot_command("a", "snap-1", timestamp_e),
                "restore-stale",
                "restore-stale-key",
                2,
            ))
            .unwrap_err();
        assert!(
            matches!(
                stale,
                OperationServiceError::Store(StoreError::StaleVersion {
                    kind: "vm",
                    expected: 2,
                    actual: 1,
                    ..
                })
            ),
            "expected stale-version rejection, got {stale:?}"
        );

        let missing = service
            .submit(submission(
                restore_snapshot_command("missing", "snap-1", timestamp_e),
                "restore-missing",
                "restore-missing-key",
                1,
            ))
            .unwrap_err();
        assert!(
            matches!(
                missing,
                OperationServiceError::Store(StoreError::NotFound { kind: "vm", .. })
            ),
            "expected missing-VM rejection, got {missing:?}"
        );

        for operation in ["restore-stale", "restore-missing"] {
            assert!(
                service
                    .operation(&OperationId::new(operation).unwrap())
                    .is_err(),
                "{operation} must not be journaled after a subject check failure"
            );
        }
    }

    #[test]
    fn restore_snapshot_replays_same_e_after_core_vm_version_advances() {
        let (_dir, _path, mut service) = service();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("vm-restore-replay"),
                },
                "create-restore-replay",
                "create-restore-replay-key",
                1,
            ))
            .unwrap();
        let timestamp_e = version(RESTORE_TIMESTAMP_E);
        let command = restore_snapshot_command("vm-restore-replay", "snap-1", timestamp_e);
        let accepted = service
            .submit(submission(
                command.clone(),
                "restore-replay-1",
                "restore-replay-key",
                1,
            ))
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);

        // Advance the Core VM CAS counter V from 1 to 2 after the restore row
        // was journaled with V=1.
        service
            .submit(submission(
                MutationCommand::StopVm {
                    vm_id: VmId::new("vm-restore-replay").unwrap(),
                },
                "stop-restore-replay",
                "stop-restore-replay-key",
                1,
            ))
            .unwrap();
        assert_eq!(
            service
                .vm(&VmId::new("vm-restore-replay").unwrap())
                .unwrap()
                .resource_version,
            version(2)
        );

        // Exact same E/op/key/G replay resolves the journaled V=1 and must
        // replay even though the live Core VM version is now 2.
        let replay = service
            .submit(submission(
                command.clone(),
                "restore-replay-1",
                "restore-replay-key",
                1,
            ))
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id, accepted.operation.id);
        let entry = service.operation(&accepted.operation.id).unwrap();
        let parsed = CanonicalRequest::try_from_value(&entry.request)
            .unwrap()
            .expect("restore snapshot request must be a canonical envelope");
        assert_eq!(parsed.command, command);
        assert_eq!(
            parsed.expected_vm_version,
            serde_json::json!(1),
            "replay keeps the journaled Core CAS version, not the advanced live V"
        );

        // Changed E under the same identity still conflicts without a second
        // journal row (even now that the live V is 2).
        let changed = restore_snapshot_command(
            "vm-restore-replay",
            "snap-1",
            version(RESTORE_TIMESTAMP_E + 1),
        );
        let error = service
            .submit(submission(
                changed,
                "restore-replay-2",
                "restore-replay-key",
                1,
            ))
            .unwrap_err();
        assert!(
            matches!(
                error,
                OperationServiceError::Store(StoreError::IdempotencyConflict { .. })
            ),
            "changed E must conflict with the journaled fingerprint, got {error:?}"
        );
        assert_eq!(
            service
                .operations()
                .unwrap()
                .into_iter()
                .filter(|entry| entry.operation.kind == OperationKind::RestoreSnapshot)
                .count(),
            1,
            "changed E must not journal a second restore row"
        );
    }

    fn adapt_nfs_delete_command(spec: &serde_json::Value) -> MutationCommand {
        let nfs = spec.get("nfs").unwrap();
        MutationCommand::DeleteVolume {
            volume_id: VolumeId::new("vol-nfs-del").unwrap(),
            source_generation: version(5),
            expected_generation: version(4),
            backend_class: "nfs".to_owned(),
            nfs_mount_path: nfs
                .get("mount_path")
                .and_then(|v| v.as_str())
                .map(str::to_owned),
            nfs_fsid: nfs.get("fsid").and_then(|v| v.as_str()).map(str::to_owned),
            image_type: nfs
                .get("image_type")
                .and_then(|v| v.as_str())
                .map(str::to_owned),
            migratable: nfs.get("migratable").and_then(|v| v.as_bool()),
            owner_id: "u-operator".to_owned(),
            volume_kind: "data".to_owned(),
            create_reclaim_operation_id: None,
            create_reclaim_vm_id: None,
        }
    }

    // ---- P7-3 migration operation acceptance ------------------------------

    fn running_vm(service: &mut OperationService, id: &str) -> (VmId, u64, u64) {
        let vm_id = VmId::new(id).unwrap();
        service
            .submit(submission(
                MutationCommand::CreateVm { definition: vm(id) },
                &format!("create-{id}"),
                &format!("create-{id}-key"),
                1,
            ))
            .unwrap();
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Running)
            .unwrap();
        service
            .submit(submission(
                MutationCommand::StartVm {
                    vm_id: vm_id.clone(),
                },
                &format!("start-{id}"),
                &format!("start-{id}-key"),
                1,
            ))
            .unwrap();
        // Source migration requires both observed+requested Running and the
        // live VM version.
        let version = service.vm(&vm_id).unwrap().resource_version.get();
        (vm_id, version, 1)
    }

    fn migrate_command(
        migration_id: &str,
        vm_id: &VmId,
        role: MigrationRole,
        placement: u64,
        handoff: u64,
    ) -> MutationCommand {
        MutationCommand::MigrateVm {
            migration_id: MigrationId::new(migration_id).unwrap(),
            vm_id: vm_id.clone(),
            role,
            peer_node_id: HostId::new("peer-node-2").unwrap(),
            mode: MigrationMode::SharedStorageMemory,
            expected_placement_generation: version(placement),
            handoff_epoch: version(handoff),
            receiver_url: "tcp://10.0.0.2:49152".to_owned(),
            destination_vm_definition: None,
            downtime_ms: None,
            timeout_s: None,
            timeout_strategy: None,
            connections: None,
            stream_security: 0,
            migration_tls_ca_sha256: String::new(),
        }
    }

    fn cancel_migration_command(
        migration_id: &str,
        vm_id: &VmId,
        target_role: MigrationRole,
        placement: u64,
        handoff: u64,
    ) -> MutationCommand {
        MutationCommand::CancelMigration {
            migration_id: MigrationId::new(migration_id).unwrap(),
            vm_id: vm_id.clone(),
            target_role,
            target_operation_id: cellhv_core_types::migration_operation_id(
                &MigrationId::new(migration_id).unwrap(),
                target_role,
            )
            .unwrap(),
            expected_placement_generation: version(placement),
            handoff_epoch: version(handoff),
        }
    }

    #[test]
    fn migration_acceptance_replays_conflicts_and_fences_without_side_effects() {
        let (_dir, _path, mut service) = service();
        let (vm_id, vm_version, _) = running_vm(&mut service, "a");

        let command = migrate_command("m-1", &vm_id, MigrationRole::Source, 3, 4);
        let source = submission(
            command.clone(),
            "migration:m-1:source",
            "migrate-m-1",
            vm_version,
        );
        let accepted = service.submit(source.clone()).unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.operation.kind, OperationKind::MigrateVm);
        // Journal-only w.r.t. VM desired state/resource version.
        let vm_after = service.vm(&vm_id).unwrap();
        assert_eq!(vm_after.resource_version.get(), vm_version);
        assert_eq!(vm_after.requested_power_state, RequestedPowerState::Running);

        // Accepted means no effect claimed; status/inspection are durable and
        // carry no source intent until the executor claims and records it.
        let status = service
            .migration_status(&MigrationId::new("m-1").unwrap(), MigrationRole::Source)
            .unwrap()
            .expect("migration status");
        assert_eq!(status.entry.operation.status, OperationStatus::Accepted);
        assert_eq!(status.record.local_phase, MigrationPhase::Accepted);
        assert!(status.record.intent_recorded_at.is_none());
        let inspection = service
            .inspect_migration(&MigrationId::new("m-1").unwrap(), MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert!(inspection.cancellations.is_empty());
        assert!(inspection.start_fence.is_none());

        // Deterministic operation id binding is checked before journaling.
        let wrong_id = service
            .submit(submission(
                command.clone(),
                "not-the-bound-id",
                "migrate-wrong-id",
                vm_version,
            ))
            .unwrap_err();
        assert!(matches!(wrong_id, OperationServiceError::Invalid(_)));
        assert!(service
            .operation(&OperationId::new("not-the-bound-id").unwrap())
            .is_err());

        // Same key+fingerprint replays the original even after later VM
        // changes moved the expected version; no duplicate journal or record.
        service
            .submit(submission(
                MutationCommand::RebootVm {
                    vm_id: vm_id.clone(),
                },
                "reboot-after-migration",
                "reboot-after-key",
                vm_version,
            ))
            .unwrap();
        assert_eq!(
            service.vm(&vm_id).unwrap().resource_version.get(),
            vm_version + 1
        );
        let replay = service.submit(source).unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation, accepted.operation);
        assert_eq!(service.migration_records().unwrap().len(), 1);

        // Replay resolution precedes command validation: a changed payload
        // under the same key is an idempotency conflict even when the changed
        // migration command would fail URL validation on a new submission.
        let mut malformed_replay = command.clone();
        if let MutationCommand::MigrateVm { receiver_url, .. } = &mut malformed_replay {
            *receiver_url = "tcp://127.0.0.1:49152".to_owned();
        }
        let malformed_conflict = service
            .submit(submission(
                malformed_replay,
                "migration:m-1:source",
                "migrate-m-1",
                vm_version,
            ))
            .unwrap_err();
        assert!(matches!(
            malformed_conflict,
            OperationServiceError::Store(StoreError::IdempotencyConflict { .. })
        ));
        assert_eq!(service.migration_records().unwrap().len(), 1);

        // Same key with conflicting payload fails closed.
        let conflicting = service
            .submit(submission(
                migrate_command("m-1", &vm_id, MigrationRole::Source, 3, 5),
                "migration:m-1:source",
                "migrate-m-1",
                vm_version,
            ))
            .unwrap_err();
        assert!(matches!(
            conflicting,
            OperationServiceError::Store(StoreError::IdempotencyConflict { .. })
        ));
        assert_eq!(service.migration_records().unwrap().len(), 1);

        // Expected VM version fence fails before journaling a new migration.
        let stale = service
            .submit(submission(
                migrate_command("m-stale", &vm_id, MigrationRole::Source, 3, 4),
                "migration:m-stale:source",
                "migrate-m-stale",
                vm_version,
            ))
            .unwrap_err();
        assert!(matches!(
            stale,
            OperationServiceError::Store(StoreError::StaleVersion { .. })
        ));
        assert!(service
            .operation(&OperationId::new("migration:m-stale:source").unwrap())
            .is_err());
        assert!(service
            .migration_record(&MigrationId::new("m-stale").unwrap(), MigrationRole::Source)
            .unwrap()
            .is_none());

        // One active migration per VM, across roles.
        let active = service
            .submit(submission(
                migrate_command("m-active", &vm_id, MigrationRole::Source, 3, 4),
                "migration:m-active:source",
                "migrate-m-active",
                vm_version + 1,
            ))
            .unwrap_err();
        assert!(matches!(
            active,
            OperationServiceError::Refused { ref code, .. } if code == "MIGRATION_IN_PROGRESS"
        ));

        // Invalid receiver URLs and zero authority fences are refused before
        // journaling.
        for bad_url in [
            "tcp://127.0.0.1:49152",
            "tcp://255.255.255.255:49152",
            "tcp://169.254.1.2:49152",
            "tcp://10.0.0.2:+49152",
            "tcp://10.0.0.2:049152",
        ] {
            let mut invalid_url = migrate_command("m-url", &vm_id, MigrationRole::Source, 3, 4);
            if let MutationCommand::MigrateVm { receiver_url, .. } = &mut invalid_url {
                *receiver_url = bad_url.to_owned();
            }
            let refused = service
                .submit(submission(
                    invalid_url,
                    "migration:m-url:source",
                    "migrate-m-url",
                    vm_version + 1,
                ))
                .unwrap_err();
            assert!(
                matches!(
                    refused,
                    OperationServiceError::Refused { ref code, .. } if code == "MIGRATION_NETWORK_UNISOLATED"
                ),
                "{bad_url}: {refused:?}"
            );
        }
        let mut unsafe_peer = migrate_command("m-peer", &vm_id, MigrationRole::Source, 3, 4);
        if let MutationCommand::MigrateVm { peer_node_id, .. } = &mut unsafe_peer {
            *peer_node_id = HostId::new("../peer").unwrap();
        }
        let unsafe_peer = service
            .submit(submission(
                unsafe_peer,
                "migration:m-peer:source",
                "migrate-m-peer",
                vm_version + 1,
            ))
            .unwrap_err();
        assert!(matches!(unsafe_peer, OperationServiceError::Invalid(_)));
        assert_eq!(service.migration_records().unwrap().len(), 1);
        assert!(service
            .operation(&OperationId::new("migration:m-url:source").unwrap())
            .is_err());

        // Destination conflict when the local VM is still observed live.
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("dest"),
                },
                "create-dest",
                "create-dest-key",
                1,
            ))
            .unwrap();
        let dest_id = VmId::new("dest").unwrap();
        service
            .persist_observed_vm_state(&dest_id, ObservedPowerState::Created)
            .unwrap();
        let conflict = service
            .submit(submission(
                migrate_command(
                    "m-dest-conflict",
                    &dest_id,
                    MigrationRole::Destination,
                    3,
                    4,
                ),
                "migration:m-dest-conflict:destination",
                "migrate-dest-conflict",
                1,
            ))
            .unwrap_err();
        assert!(matches!(
            conflict,
            OperationServiceError::Refused { ref code, .. } if code == "MIGRATION_DEST_CONFLICT"
        ));
        // A stopped/unknown destination is accepted and remains journal-only.
        service
            .persist_observed_vm_state(&dest_id, ObservedPowerState::Stopped)
            .unwrap();
        let dest_command = migrate_command("m-dest", &dest_id, MigrationRole::Destination, 3, 4);
        let dest_accepted = service
            .submit(submission(
                dest_command.clone(),
                "migration:m-dest:destination",
                "migrate-dest",
                1,
            ))
            .unwrap();
        assert_eq!(dest_accepted.disposition, Acceptance::Accepted);
        assert_eq!(service.vm(&dest_id).unwrap().resource_version.get(), 1);
        assert!(service
            .migration_status(
                &MigrationId::new("m-dest").unwrap(),
                MigrationRole::Destination
            )
            .unwrap()
            .is_some());

        // Source must also be running to start a migration.
        service
            .persist_observed_vm_state(&dest_id, ObservedPowerState::Stopped)
            .unwrap();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("stopped"),
                },
                "create-stopped",
                "create-stopped-key",
                1,
            ))
            .unwrap();
        let stopped_id = VmId::new("stopped").unwrap();
        let source_not_running = service
            .submit(submission(
                migrate_command("m-stopped", &stopped_id, MigrationRole::Source, 3, 4),
                "migration:m-stopped:source",
                "migrate-stopped",
                1,
            ))
            .unwrap_err();
        assert!(matches!(
            source_not_running,
            OperationServiceError::Refused { ref code, .. } if code == "MIGRATION_VM_UNHEALTHY"
        ));

        // An in-flight snapshot/restore keeps the source unhealthy even when
        // the VM desired power state is Running.
        let (snapshot_vm_id, snapshot_version, _) = running_vm(&mut service, "snap-source");
        service
            .submit(submission(
                MutationCommand::SnapshotVm {
                    vm_id: snapshot_vm_id.clone(),
                    snapshot_name: "snap-in-flight".to_owned(),
                },
                "snap-in-flight",
                "snap-in-flight-key",
                snapshot_version,
            ))
            .unwrap();
        let snapshot_in_flight = service
            .submit(submission(
                migrate_command(
                    "m-snapshot-in-flight",
                    &snapshot_vm_id,
                    MigrationRole::Source,
                    3,
                    4,
                ),
                "migration:m-snapshot-in-flight:source",
                "migrate-snapshot-in-flight",
                snapshot_version,
            ))
            .unwrap_err();
        assert!(matches!(
            snapshot_in_flight,
            OperationServiceError::Refused { ref code, .. } if code == "MIGRATION_VM_UNHEALTHY"
        ));
        assert!(service
            .migration_record(
                &MigrationId::new("m-snapshot-in-flight").unwrap(),
                MigrationRole::Source
            )
            .unwrap()
            .is_none());
    }

    #[test]
    fn migration_destination_staged_cancel_accepts_pre_staging_version_and_refuses_stale() {
        let (_dir, _path, mut service) = service();
        let definition = |id: &str| {
            let mut definition = vm(id);
            definition.hypervisor_tuning = Some(cellhv_core_types::HypervisorTuning {
                memory_shared: Some(true),
                ..cellhv_core_types::HypervisorTuning::default()
            });
            definition
        };
        let (vm_id, source_version, _) = running_vm(&mut service, "dest-cancel-staged");
        let source_migration = MigrationId::new("m-dest-cancel-staged-source").unwrap();
        let source_operation =
            OperationId::new("migration:m-dest-cancel-staged-source:source").unwrap();
        service
            .submit(submission(
                migrate_command(
                    "m-dest-cancel-staged-source",
                    &vm_id,
                    MigrationRole::Source,
                    3,
                    4,
                ),
                source_operation.as_str(),
                "migrate-dest-cancel-staged-source",
                source_version,
            ))
            .unwrap();
        let token = AttemptToken::new("attempt-dest-cancel-staged-source").unwrap();
        service.claim_attempt(&source_operation, &token).unwrap();
        service
            .record_migration_source_intent(&source_migration, &source_operation, Some(&token))
            .unwrap();
        service
            .record_migration_send_invoked(&source_migration, &source_operation, Some(&token))
            .unwrap();
        service
            .record_migration_cutover_observed(&source_migration, &source_operation, None)
            .unwrap();
        service
            .record_migration_source_completed(&source_migration, &source_operation, None)
            .unwrap();
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Stopped)
            .unwrap();

        let migration_id = MigrationId::new("m-dest-cancel-staged").unwrap();
        let operation_id = OperationId::new("migration:m-dest-cancel-staged:destination").unwrap();
        let mut return_command = migrate_command(
            "m-dest-cancel-staged",
            &vm_id,
            MigrationRole::Destination,
            3,
            4,
        );
        if let MutationCommand::MigrateVm {
            destination_vm_definition,
            ..
        } = &mut return_command
        {
            *destination_vm_definition = Some(definition("dest-cancel-staged"));
        }
        service
            .submit(submission(
                return_command,
                operation_id.as_str(),
                "migrate-dest-cancel-staged",
                source_version,
            ))
            .unwrap();
        let staging = service
            .migration_destination_staging(&migration_id, &vm_id)
            .unwrap()
            .expect("staged destination provenance");
        assert_eq!(staging.state, "staged");
        assert_eq!(staging.staged_vm_version, version(source_version + 1));
        assert_eq!(
            service.vm(&vm_id).unwrap().resource_version,
            version(source_version + 1)
        );

        let cancel_id =
            OperationId::new("migration:m-dest-cancel-staged:cancel:destination").unwrap();
        let wrong_expected = service
            .submit_cancel_migration(submission(
                cancel_migration_command(
                    "m-dest-cancel-staged",
                    &vm_id,
                    MigrationRole::Destination,
                    3,
                    4,
                ),
                cancel_id.as_str(),
                "cancel-dest-cancel-staged-wrong",
                source_version + 2,
            ))
            .unwrap_err();
        assert!(
            matches!(
                wrong_expected,
                OperationServiceError::Store(StoreError::StaleVersion {
                    kind: "vm",
                    expected,
                    actual,
                    ..
                }) if expected == source_version + 2 && actual == source_version + 1
            ),
            "{wrong_expected:?}"
        );
        assert!(service.operation(&cancel_id).is_err());
        assert!(service
            .migration_cancellation(&cancel_id)
            .unwrap()
            .is_none());

        let accepted = service
            .submit_cancel_migration(submission(
                cancel_migration_command(
                    "m-dest-cancel-staged",
                    &vm_id,
                    MigrationRole::Destination,
                    3,
                    4,
                ),
                cancel_id.as_str(),
                "cancel-dest-cancel-staged",
                source_version,
            ))
            .unwrap();
        let accepted = match accepted {
            CancelMigrationAcceptance::Accepted(accepted) => accepted,
            CancelMigrationAcceptance::NotTracked => panic!("staged destination is tracked"),
        };
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        let marker = service
            .migration_cancellation(&cancel_id)
            .unwrap()
            .expect("durable cancellation marker");
        assert_eq!(marker.target_operation_id, operation_id);
        assert!(marker.consumed_at.is_none());
        // Cancellation journals only the marker; the exact staged row remains
        // for runtime/reaper cleanup and terminal confirmation.
        assert_eq!(
            service.vm(&vm_id).unwrap().resource_version,
            version(source_version + 1)
        );
        assert_eq!(
            service
                .migration_destination_staging(&migration_id, &vm_id)
                .unwrap()
                .expect("staged provenance remains"),
            staging
        );
    }

    #[test]
    fn migration_destination_preflight_reuses_exact_cleaned_tombstone_and_completed_source() {
        let (_dir, _path, mut service) = service();
        let destination_definition = |id: &str| {
            let mut definition = vm(id);
            definition.hypervisor_tuning = Some(cellhv_core_types::HypervisorTuning {
                memory_shared: Some(true),
                ..cellhv_core_types::HypervisorTuning::default()
            });
            definition
        };

        // A pre-send failed destination staging migration cleans its staged row
        // into a tombstone at version 2. A new destination migration observes
        // that exact foreign provenance, refuses a stale version, and can stage
        // at the exact tombstone version.
        let cleanup_vm = VmId::new("dest-retry-cleanup").unwrap();
        let mut first = migrate_command(
            "m-dest-cleanup-first",
            &cleanup_vm,
            MigrationRole::Destination,
            3,
            4,
        );
        if let MutationCommand::MigrateVm {
            destination_vm_definition,
            ..
        } = &mut first
        {
            *destination_vm_definition = Some(destination_definition("dest-retry-cleanup"));
        }
        service
            .submit(submission(
                first,
                "migration:m-dest-cleanup-first:destination",
                "migrate-dest-cleanup-first",
                1,
            ))
            .unwrap();
        let first_migration = MigrationId::new("m-dest-cleanup-first").unwrap();
        let first_operation =
            OperationId::new("migration:m-dest-cleanup-first:destination").unwrap();
        let first_token = AttemptToken::new("attempt-dest-cleanup-first").unwrap();
        service
            .claim_attempt(&first_operation, &first_token)
            .unwrap();
        service
            .cleanup_migration_destination_staging(&first_migration, &first_operation)
            .unwrap();
        service
            .record_migration_refused(
                &first_migration,
                MigrationRole::Destination,
                &first_operation,
                "MIGRATION_DEST_CONFLICT",
                "pre-send cleanup completed",
            )
            .unwrap();
        let second_migration = MigrationId::new("m-dest-cleanup-second").unwrap();
        let second_operation =
            OperationId::new("migration:m-dest-cleanup-second:destination").unwrap();
        let observed = service
            .observe_vm_core_state_for_migration(
                &cleanup_vm,
                &second_migration,
                &second_operation,
                MigrationRole::Destination,
            )
            .unwrap();
        assert_eq!(
            observed.status,
            cellhv_core_store::VmCoreStateStatus::ReclaimableCleanStagingTombstone
        );
        assert_eq!(observed.resource_version, Some(version(2)));
        assert_eq!(
            observed.staging_provenance,
            Some(cellhv_core_store::VmCoreStateStagingProvenance {
                migration_id: first_migration.clone(),
                operation_id: first_operation.clone(),
                role: MigrationRole::Destination,
            })
        );

        let mut stale = migrate_command(
            "m-dest-cleanup-stale",
            &cleanup_vm,
            MigrationRole::Destination,
            3,
            4,
        );
        if let MutationCommand::MigrateVm {
            destination_vm_definition,
            ..
        } = &mut stale
        {
            *destination_vm_definition = Some(destination_definition("dest-retry-cleanup"));
        }
        let stale_error = service
            .submit(submission(
                stale,
                "migration:m-dest-cleanup-stale:destination",
                "migrate-dest-cleanup-stale",
                1,
            ))
            .unwrap_err();
        assert!(
            matches!(
                stale_error,
                OperationServiceError::Refused { ref code, .. } if code == "MIGRATION_DEST_CONFLICT"
            ),
            "{stale_error:?}"
        );

        let mut retry = migrate_command(
            "m-dest-cleanup-second",
            &cleanup_vm,
            MigrationRole::Destination,
            3,
            4,
        );
        if let MutationCommand::MigrateVm {
            destination_vm_definition,
            ..
        } = &mut retry
        {
            *destination_vm_definition = Some(destination_definition("dest-retry-cleanup"));
        }
        let accepted = service
            .submit(submission(
                retry,
                "migration:m-dest-cleanup-second:destination",
                "migrate-dest-cleanup-second",
                2,
            ))
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        let restaged = service
            .migration_destination_staging(&second_migration, &cleanup_vm)
            .unwrap()
            .expect("second destination staging provenance");
        assert_eq!(restaged.state, "staged");
        assert_eq!(restaged.staged_vm_version, version(3));
        assert_eq!(
            service.vm(&cleanup_vm).unwrap().resource_version,
            version(3)
        );

        // A live row exactly proven as a completed migration source at its
        // current version is likewise accepted as a destination staging base;
        // stale expected version and any non-provenance live row remain fenced.
        let (source_vm, source_version, _) = running_vm(&mut service, "dest-retry-source");
        let source_migration = MigrationId::new("m-dest-return-source").unwrap();
        let source_operation = OperationId::new("migration:m-dest-return-source:source").unwrap();
        service
            .submit(submission(
                migrate_command(
                    "m-dest-return-source",
                    &source_vm,
                    MigrationRole::Source,
                    3,
                    4,
                ),
                source_operation.as_str(),
                "migrate-dest-return-source",
                source_version,
            ))
            .unwrap();
        let token = AttemptToken::new("attempt-dest-return-source").unwrap();
        service.claim_attempt(&source_operation, &token).unwrap();
        service
            .record_migration_source_intent(&source_migration, &source_operation, Some(&token))
            .unwrap();
        service
            .record_migration_send_invoked(&source_migration, &source_operation, Some(&token))
            .unwrap();
        service
            .record_migration_cutover_observed(&source_migration, &source_operation, None)
            .unwrap();
        let completed_source = service
            .record_migration_source_completed(&source_migration, &source_operation, None)
            .unwrap();
        service
            .persist_observed_vm_state(&source_vm, ObservedPowerState::Stopped)
            .unwrap();
        let return_migration = MigrationId::new("m-dest-return").unwrap();
        let return_operation = OperationId::new("migration:m-dest-return:destination").unwrap();
        let observed_source = service
            .observe_vm_core_state_for_migration(
                &source_vm,
                &return_migration,
                &return_operation,
                MigrationRole::Destination,
            )
            .unwrap();
        assert_eq!(
            observed_source.status,
            cellhv_core_store::VmCoreStateStatus::CompletedSource
        );
        assert_eq!(
            observed_source.resource_version,
            Some(version(source_version))
        );
        assert_eq!(
            observed_source.source_provenance,
            Some(cellhv_core_store::VmCoreStateSourceProvenance {
                migration_id: source_migration.clone(),
                operation_id: source_operation.clone(),
                role: MigrationRole::Source,
            })
        );

        let mut stale_return = migrate_command(
            "m-dest-return-stale",
            &source_vm,
            MigrationRole::Destination,
            3,
            4,
        );
        if let MutationCommand::MigrateVm {
            destination_vm_definition,
            ..
        } = &mut stale_return
        {
            *destination_vm_definition = Some(destination_definition("dest-retry-source"));
        }
        let stale_return_error = service
            .submit(submission(
                stale_return,
                "migration:m-dest-return-stale:destination",
                "migrate-dest-return-stale",
                source_version + 1,
            ))
            .unwrap_err();
        assert!(
            matches!(
                stale_return_error,
                OperationServiceError::Refused { ref code, .. } if code == "MIGRATION_DEST_CONFLICT"
            ),
            "{stale_return_error:?}"
        );

        let mut return_command = migrate_command(
            "m-dest-return",
            &source_vm,
            MigrationRole::Destination,
            3,
            4,
        );
        if let MutationCommand::MigrateVm {
            destination_vm_definition,
            ..
        } = &mut return_command
        {
            *destination_vm_definition = Some(destination_definition("dest-retry-source"));
        }
        let accepted_return = service
            .submit(submission(
                return_command,
                "migration:m-dest-return:destination",
                "migrate-dest-return",
                source_version,
            ))
            .unwrap();
        assert_eq!(accepted_return.disposition, Acceptance::Accepted);
        let return_staging = service
            .migration_destination_staging(&return_migration, &source_vm)
            .unwrap()
            .expect("return destination staging provenance");
        assert_eq!(return_staging.state, "staged");
        assert_eq!(
            return_staging.staged_vm_version,
            version(source_version + 1)
        );
        assert_eq!(
            service
                .migration_record(&source_migration, MigrationRole::Source)
                .unwrap()
                .unwrap(),
            completed_source
        );
        assert!(service
            .unresolved_source_migration_intent(&source_vm)
            .unwrap());
        assert_eq!(
            service
                .migration_start_fence_for_vm(&source_vm)
                .unwrap()
                .expect("historical source fence remains")
                .restart_class,
            MigrationRestartClass::PostCutover
        );
        // Inspection reports each record's own fence: the VM-level oracle
        // still prioritizes the historical completed source, while the active
        // return destination observation carries its own destination identity
        // and cannot be misattributed to the source migration.
        let source_inspection = service
            .inspect_migration(&source_migration, MigrationRole::Source)
            .unwrap()
            .expect("historical source inspection");
        assert_eq!(
            source_inspection
                .start_fence
                .expect("historical source keeps own fence")
                .migration_id,
            source_migration
        );
        let destination_inspection = service
            .inspect_migration(&return_migration, MigrationRole::Destination)
            .unwrap()
            .expect("active destination inspection");
        let destination_fence = destination_inspection
            .start_fence
            .expect("active destination reports its own fence");
        assert_eq!(destination_fence.migration_id, return_migration);
        assert_eq!(destination_fence.role, MigrationRole::Destination);
        assert_eq!(destination_fence.operation_id, return_operation);
        assert_eq!(
            destination_fence.restart_class,
            MigrationRestartClass::PreCutover
        );
        assert_eq!(
            destination_fence.phase,
            destination_inspection.status.record.local_phase
        );

        // Completing the return destination activation supersedes the
        // historical source intent transactionally, preserves its history,
        // and leaves the VM startable again.
        let return_token = AttemptToken::new("attempt-dest-return").unwrap();
        service
            .claim_attempt(&return_operation, &return_token)
            .unwrap();
        service
            .record_migration_standby_preparing(
                &return_migration,
                &return_operation,
                Some(&return_token),
            )
            .unwrap();
        service
            .record_migration_receiver_ready(
                &return_migration,
                &return_operation,
                Some(&return_token),
            )
            .unwrap();
        service
            .record_migration_receive_started(
                &return_migration,
                &return_operation,
                Some(&return_token),
            )
            .unwrap();
        service
            .record_migration_receive_completed(
                &return_migration,
                &return_operation,
                Some(&return_token),
            )
            .unwrap();
        service
            .record_migration_activation_observed(
                &return_migration,
                &return_operation,
                Some(&return_token),
            )
            .unwrap();
        let completed_return = service
            .record_migration_activated(&return_migration, &return_operation, Some(&return_token))
            .unwrap();
        assert_eq!(completed_return.local_phase, MigrationPhase::Completed);
        assert!(!completed_return.active);
        assert!(completed_return.activated_at.is_some());
        let source_after_return = service
            .migration_record(&source_migration, MigrationRole::Source)
            .unwrap()
            .expect("historical source record remains auditable");
        assert_eq!(source_after_return.local_phase, MigrationPhase::Completed);
        assert!(!source_after_return.active);
        assert_eq!(
            source_after_return.intent_recorded_at,
            completed_source.intent_recorded_at
        );
        assert_eq!(
            source_after_return.send_invoked_at,
            completed_source.send_invoked_at
        );
        assert_eq!(
            source_after_return.cutover_observed_at,
            completed_source.cutover_observed_at
        );
        assert_eq!(
            source_after_return.terminal_at,
            completed_source.terminal_at
        );
        assert!(source_after_return.intent_cleared_at.is_some());
        assert_eq!(
            source_after_return.intent_clear_reason.as_deref(),
            Some("superseded_by_destination_activation")
        );
        assert!(!source_after_return.has_unresolved_source_intent());
        assert!(!service
            .unresolved_source_migration_intent(&source_vm)
            .unwrap());
        assert!(service
            .migration_start_fence_for_vm(&source_vm)
            .unwrap()
            .is_none());
        assert!(service
            .inspect_migration(&source_migration, MigrationRole::Source)
            .unwrap()
            .expect("historical source inspection")
            .start_fence
            .is_none());
        assert!(service
            .inspect_migration(&return_migration, MigrationRole::Destination)
            .unwrap()
            .expect("completed destination inspection")
            .start_fence
            .is_none());
        let returned_version = service.vm(&source_vm).unwrap().resource_version.get();
        for (kind, suffix, expected_version) in [
            (OperationKind::StartVm, "start", returned_version),
            (OperationKind::RebootVm, "reboot", returned_version + 1),
            (OperationKind::ResumeVm, "resume", returned_version + 2),
        ] {
            let command = match kind {
                OperationKind::StartVm => MutationCommand::StartVm {
                    vm_id: source_vm.clone(),
                },
                OperationKind::RebootVm => MutationCommand::RebootVm {
                    vm_id: source_vm.clone(),
                },
                OperationKind::ResumeVm => MutationCommand::ResumeVm {
                    vm_id: source_vm.clone(),
                },
                _ => unreachable!(),
            };
            let accepted = service
                .submit(submission(
                    command,
                    &format!("{suffix}-after-return"),
                    &format!("{suffix}-after-return-key"),
                    expected_version,
                ))
                .unwrap();
            assert_eq!(accepted.disposition, Acceptance::Accepted);
            assert_eq!(accepted.operation.kind, kind);
        }
    }

    #[test]
    fn cancel_migration_binds_target_identity_and_replays_without_side_effects() {
        let (_dir, _path, mut service) = service();
        let (vm_id, vm_version, _) = running_vm(&mut service, "a");
        let command = cancel_migration_command("m-cancel", &vm_id, MigrationRole::Source, 3, 4);
        assert!(command.lock_subjects().is_empty());
        assert_eq!(command.kind(), OperationKind::CancelMigration);
        assert_eq!(command.vm_id(), Some(&vm_id));
        let cancel_id = OperationId::new("migration:m-cancel:cancel:source").unwrap();
        let cancel_submission = submission(
            command.clone(),
            cancel_id.as_str(),
            "cancel-m-cancel",
            vm_version,
        );
        // Dispatch-scoped cancel can be accepted before any migration record
        // exists; it creates only the durable cancel marker/journal row.
        let accepted = service.submit(cancel_submission.clone()).unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        let marker = service.migration_cancellation(&cancel_id).unwrap().unwrap();
        assert_eq!(marker.migration_id, MigrationId::new("m-cancel").unwrap());
        assert_eq!(marker.target_role, MigrationRole::Source);
        assert_eq!(
            marker.target_operation_id,
            OperationId::new("migration:m-cancel:source").unwrap()
        );
        assert!(service
            .migration_record_by_operation(&marker.target_operation_id)
            .unwrap()
            .is_none());
        assert_eq!(
            service.vm(&vm_id).unwrap().resource_version.get(),
            vm_version
        );

        // Wrong cancel id or target_operation_id binding is rejected before
        // journaling.
        let wrong_cancel_id = service
            .submit(submission(
                command.clone(),
                "migration:m-cancel:source",
                "cancel-wrong-id",
                vm_version,
            ))
            .unwrap_err();
        assert!(matches!(wrong_cancel_id, OperationServiceError::Invalid(_)));
        let mut wrong_target = command.clone();
        if let MutationCommand::CancelMigration {
            target_operation_id,
            ..
        } = &mut wrong_target
        {
            *target_operation_id = OperationId::new("migration:m-other:source").unwrap();
        }
        let wrong_target = service
            .submit(submission(
                wrong_target,
                cancel_id.as_str(),
                "cancel-wrong-target",
                vm_version,
            ))
            .unwrap_err();
        assert!(matches!(wrong_target, OperationServiceError::Invalid(_)));

        // Replay same key+fingerprint after a later VM change; conflicting
        // payload fails closed.
        service
            .submit(submission(
                MutationCommand::RebootVm {
                    vm_id: vm_id.clone(),
                },
                "reboot-after-cancel",
                "reboot-after-cancel-key",
                vm_version,
            ))
            .unwrap();
        let replay = service.submit(cancel_submission.clone()).unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation, accepted.operation);
        let mut conflicting = command.clone();
        if let MutationCommand::CancelMigration { handoff_epoch, .. } = &mut conflicting {
            *handoff_epoch = version(9);
        }
        let conflict = service
            .submit(submission(
                conflicting,
                cancel_id.as_str(),
                "cancel-m-cancel",
                vm_version,
            ))
            .unwrap_err();
        assert!(matches!(
            conflict,
            OperationServiceError::Store(StoreError::IdempotencyConflict { .. })
        ));

        // Cancel fences against an existing durable migration record's
        // identity/authority.
        let migration = service
            .submit(submission(
                migrate_command("m-existing", &vm_id, MigrationRole::Source, 3, 4),
                "migration:m-existing:source",
                "migrate-m-existing",
                vm_version + 1,
            ))
            .unwrap();
        assert_eq!(migration.disposition, Acceptance::Accepted);
        let matching = service
            .submit(submission(
                cancel_migration_command("m-existing", &vm_id, MigrationRole::Source, 3, 4),
                "migration:m-existing:cancel:source",
                "cancel-m-existing",
                vm_version + 1,
            ))
            .unwrap();
        assert_eq!(matching.disposition, Acceptance::Accepted);
        let mismatched_placement = service
            .submit(submission(
                cancel_migration_command("m-existing", &vm_id, MigrationRole::Source, 9, 4),
                "migration:m-existing:cancel:source",
                "cancel-m-existing-mismatch",
                vm_version + 1,
            ))
            .unwrap_err();
        assert!(matches!(
            mismatched_placement,
            OperationServiceError::Refused { ref code, .. } if code == "MIGRATION_PRECONDITION_FAILED"
        ));
        assert_eq!(
            service
                .migration_cancellations_for_target(
                    &OperationId::new("migration:m-existing:source").unwrap()
                )
                .unwrap()
                .len(),
            1
        );
        // Consuming a durable cancellation marker with the wrong target
        // operation id is a typed precondition refusal, not a lost store
        // string error.
        let existing_cancel_id = OperationId::new("migration:m-existing:cancel:source").unwrap();
        let consume_mismatch = service
            .consume_migration_cancellation(
                &existing_cancel_id,
                &OperationId::new("migration:m-existing:destination").unwrap(),
                MigrationCancellationOutcome::NeedsAttention,
            )
            .unwrap_err();
        assert!(matches!(
            consume_mismatch,
            OperationServiceError::Refused { ref code, .. } if code == "MIGRATION_PRECONDITION_FAILED"
        ));
        assert!(service
            .pending_migration_cancellation(
                &OperationId::new("migration:m-existing:source").unwrap()
            )
            .unwrap()
            .is_some());
        // Stale expected VM version is fenced before journaling cancellation.
        let stale = service
            .submit(submission(
                cancel_migration_command("m-existing", &vm_id, MigrationRole::Source, 3, 4),
                "migration:m-existing:cancel:source",
                "cancel-m-existing-stale",
                vm_version,
            ))
            .unwrap_err();
        assert!(matches!(
            stale,
            OperationServiceError::Store(StoreError::StaleVersion { .. })
        ));
        assert_eq!(
            service
                .migration_cancellations_for_target(
                    &OperationId::new("migration:m-existing:source").unwrap()
                )
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn destination_absent_cancel_reports_not_tracked_without_journaling() {
        let (_dir, _path, mut service) = service();
        let vm_id = VmId::new("absent-destination").unwrap();
        let command = cancel_migration_command(
            "m-absent-destination",
            &vm_id,
            MigrationRole::Destination,
            3,
            4,
        );
        let cancel_id =
            OperationId::new("migration:m-absent-destination:cancel:destination").unwrap();
        let absent_submission = submission(
            command.clone(),
            cancel_id.as_str(),
            "cancel-m-absent-destination",
            1,
        );

        let outcome = service
            .submit_cancel_migration(absent_submission.clone())
            .unwrap();
        assert_eq!(outcome, CancelMigrationAcceptance::NotTracked);

        // No operation, idempotency mapping, cancellation marker, migration
        // record, event, or VM row was created.
        assert!(service.operation(&cancel_id).is_err());
        assert!(service
            .migration_cancellation(&cancel_id)
            .unwrap()
            .is_none());
        assert!(service.migration_records().unwrap().is_empty());
        assert!(service.vm(&vm_id).is_err());
        assert!(service
            .pending_migration_cancellation(
                &OperationId::new("migration:m-absent-destination:destination").unwrap()
            )
            .unwrap()
            .is_none());

        // Repeating the same dispatch-scoped cancellation remains not_tracked.
        let replay = service
            .submit_cancel_migration(absent_submission.clone())
            .unwrap();
        assert_eq!(replay, CancelMigrationAcceptance::NotTracked);
        assert!(service.operation(&cancel_id).is_err());

        // The legacy `submit` wrapper still maps not_tracked to a VM
        // not-found error for callers that cannot carry the outcome.
        let legacy = service.submit(absent_submission).unwrap_err();
        assert!(matches!(
            legacy,
            OperationServiceError::Store(StoreError::NotFound { kind: "vm", .. })
        ));

        // Source-absent cancellation remains a refusal.
        let source_command =
            cancel_migration_command("m-absent-source", &vm_id, MigrationRole::Source, 3, 4);
        let source_refused = service
            .submit_cancel_migration(submission(
                source_command,
                "migration:m-absent-source:cancel:source",
                "cancel-m-absent-source",
                1,
            ))
            .unwrap_err();
        assert!(matches!(
            source_refused,
            OperationServiceError::Store(StoreError::NotFound { kind: "vm", .. })
        ));

        // Absent destination cancellation requires the initial expected VM
        // version.
        let wrong_version = service
            .submit_cancel_migration(submission(
                command,
                cancel_id.as_str(),
                "cancel-m-absent-wrong-version",
                2,
            ))
            .unwrap_err();
        assert!(matches!(
            wrong_version,
            OperationServiceError::Refused { ref code, .. } if code == "MIGRATION_PRECONDITION_FAILED"
        ));
        assert!(service.operation(&cancel_id).is_err());
    }

    #[test]
    fn vms_for_projection_omits_completed_source_while_vms_retains_authority() {
        let (_dir, _path, mut service) = service();
        let (vm_id, vm_version, _) = running_vm(&mut service, "proj-source");
        let other_id = VmId::new("proj-other").unwrap();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("proj-other"),
                },
                "create-proj-other",
                "create-proj-other-key",
                1,
            ))
            .unwrap();
        service
            .submit(submission(
                migrate_command("m-proj-source", &vm_id, MigrationRole::Source, 3, 4),
                "migration:m-proj-source:source",
                "migrate-proj-source",
                vm_version,
            ))
            .unwrap();
        let migration_id = MigrationId::new("m-proj-source").unwrap();
        let operation_id = OperationId::new("migration:m-proj-source:source").unwrap();
        let token = AttemptToken::new("attempt-proj-source").unwrap();
        service.claim_attempt(&operation_id, &token).unwrap();
        service
            .record_migration_source_intent(&migration_id, &operation_id, Some(&token))
            .unwrap();
        service
            .record_migration_send_invoked(&migration_id, &operation_id, Some(&token))
            .unwrap();
        service
            .record_migration_cutover_observed(&migration_id, &operation_id, None)
            .unwrap();
        let completed = service
            .record_migration_source_completed(&migration_id, &operation_id, None)
            .unwrap();
        assert_eq!(completed.local_phase, MigrationPhase::Completed);
        assert!(completed.has_unresolved_source_intent());

        let authority_ids: Vec<String> = service
            .vms()
            .unwrap()
            .into_iter()
            .map(|definition| definition.id.to_string())
            .collect();
        assert_eq!(authority_ids, vec!["proj-other", "proj-source"]);
        let projected_ids: Vec<String> = service
            .vms_for_projection()
            .unwrap()
            .into_iter()
            .map(|definition| definition.id.to_string())
            .collect();
        assert_eq!(projected_ids, vec!["proj-other"]);
        assert!(service.unresolved_source_migration_intent(&vm_id).unwrap());
        let fence = service
            .migration_start_fence_for_vm(&vm_id)
            .unwrap()
            .expect("completed source retains no-resume fence");
        assert_eq!(fence.restart_class, MigrationRestartClass::PostCutover);
        assert_eq!(service.vm(&other_id).unwrap().id, other_id);
    }

    #[test]
    fn migration_inspection_and_cancellation_evidence_preserve_no_source_resume() {
        let (_dir, _path, mut service) = service();
        let (vm_id, vm_version, _) = running_vm(&mut service, "a");
        service
            .submit(submission(
                migrate_command("m-inspect", &vm_id, MigrationRole::Source, 3, 4),
                "migration:m-inspect:source",
                "migrate-m-inspect",
                vm_version,
            ))
            .unwrap();
        let migration_id = MigrationId::new("m-inspect").unwrap();
        let operation_id = OperationId::new("migration:m-inspect:source").unwrap();
        let token = AttemptToken::new("attempt-inspect").unwrap();
        service.claim_attempt(&operation_id, &token).unwrap();

        let record = service
            .record_migration_source_intent(&migration_id, &operation_id, Some(&token))
            .unwrap();
        assert_eq!(record.local_phase, MigrationPhase::Prepared);
        assert_eq!(
            service
                .migration_restart_classification(&migration_id, MigrationRole::Source)
                .unwrap(),
            Some(MigrationRestartClass::PreSend)
        );
        assert!(service.unresolved_source_migration_intent(&vm_id).unwrap());
        let record = service
            .record_migration_send_invoked(&migration_id, &operation_id, Some(&token))
            .unwrap();
        assert_eq!(record.local_phase, MigrationPhase::Transferring);
        assert_eq!(
            service
                .migration_restart_classification(&migration_id, MigrationRole::Source)
                .unwrap(),
            Some(MigrationRestartClass::SendInvokedAmbiguous)
        );
        let fence = service
            .migration_start_fence_for_vm(&vm_id)
            .unwrap()
            .expect("send-invoked fence");
        assert_eq!(
            fence.restart_class,
            MigrationRestartClass::SendInvokedAmbiguous
        );
        assert!(fence.reason.contains("never resume"));

        // Record a dispatch-scoped cancellation after send; it is evidence
        // only, never a source resume or rollback authority.
        service
            .submit(submission(
                cancel_migration_command("m-inspect", &vm_id, MigrationRole::Source, 3, 4),
                "migration:m-inspect:cancel:source",
                "cancel-m-inspect",
                vm_version,
            ))
            .unwrap();
        let cancel_id = OperationId::new("migration:m-inspect:cancel:source").unwrap();
        let inspection = service
            .inspect_migration(&migration_id, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(
            inspection.status.record.local_phase,
            MigrationPhase::Transferring
        );
        assert_eq!(inspection.cancellations.len(), 1);
        assert!(inspection.cancellations[0].consumed_at.is_none());
        assert_eq!(
            inspection.start_fence.expect("source fence").migration_id,
            migration_id
        );
        assert!(service
            .pending_migration_cancellation(&operation_id)
            .unwrap()
            .is_some());

        // Cancellation consumption is idempotent for the same outcome and
        // conflicts on a different outcome.
        let consumed = service
            .consume_migration_cancellation(
                &cancel_id,
                &operation_id,
                MigrationCancellationOutcome::NeedsAttention,
            )
            .unwrap();
        assert_eq!(
            consumed.outcome,
            Some(MigrationCancellationOutcome::NeedsAttention)
        );
        assert_eq!(
            service
                .consume_migration_cancellation(
                    &cancel_id,
                    &operation_id,
                    MigrationCancellationOutcome::NeedsAttention,
                )
                .unwrap(),
            consumed
        );
        assert!(matches!(
            service.consume_migration_cancellation(
                &cancel_id,
                &operation_id,
                MigrationCancellationOutcome::PreSendRollback,
            ),
            Err(OperationServiceError::Store(StoreError::Conflict { .. }))
        ));

        // Source intent remains unresolved across durable restart
        // classification and inspection: no source resume is inferred.
        assert!(service.unresolved_source_migration_intent(&vm_id).unwrap());
        assert_eq!(
            service
                .migration_restart_classification(&migration_id, MigrationRole::Source)
                .unwrap(),
            Some(MigrationRestartClass::SendInvokedAmbiguous)
        );
        let inspection = service
            .inspect_migration(&migration_id, MigrationRole::Source)
            .unwrap()
            .unwrap();
        assert_eq!(
            inspection
                .start_fence
                .expect("retained source fence")
                .restart_class,
            MigrationRestartClass::SendInvokedAmbiguous
        );
    }

    #[tokio::test]
    async fn authority_actor_exposes_migration_fence_and_standby_transitions() {
        let dir = tempfile::tempdir().unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let path = dir.path().join("core.db");
        let host = cellhv_core_types::HostIdentity {
            id: HostId::new("node-1").unwrap(),
            resource_version: ResourceVersion::ONE,
        };
        let mut service = OperationService::create_new(&path, &host).unwrap();
        let vm_id = VmId::new("dest").unwrap();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("dest"),
                },
                "create-dest",
                "create-dest-key",
                1,
            ))
            .unwrap();
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Stopped)
            .unwrap();
        let vm_version = service.vm(&vm_id).unwrap().resource_version.get();
        service
            .submit(submission(
                migrate_command("m-actor", &vm_id, MigrationRole::Destination, 3, 4),
                "migration:m-actor:destination",
                "migrate-m-actor",
                vm_version,
            ))
            .unwrap();
        let (authority, join) = AuthorityActor::spawn(service, 16).unwrap();
        let migration_id = MigrationId::new("m-actor").unwrap();
        let operation_id = OperationId::new("migration:m-actor:destination").unwrap();
        let token = AttemptToken::new("attempt-actor").unwrap();
        authority
            .execution_handle()
            .claim_attempt(operation_id.clone(), token.clone())
            .await
            .unwrap();
        let record = authority
            .record_migration_standby_preparing(
                migration_id.clone(),
                operation_id.clone(),
                Some(token),
            )
            .await
            .unwrap();
        assert_eq!(record.local_phase, MigrationPhase::Prepared);
        assert_eq!(
            authority
                .migration_record_by_operation(operation_id.clone())
                .await
                .unwrap()
                .expect("record by operation")
                .migration_id,
            migration_id
        );
        assert_eq!(
            authority
                .active_migration_for_vm(vm_id.clone())
                .await
                .unwrap()
                .expect("active migration")
                .operation_id,
            operation_id
        );
        let fence = authority
            .migration_start_fence(vm_id.clone())
            .await
            .unwrap()
            .expect("standby fence");
        assert_eq!(fence.role, MigrationRole::Destination);
        assert_eq!(fence.restart_class, MigrationRestartClass::PreCutover);
        let cleanup_pending = authority
            .record_migration_cleanup_pending(
                migration_id.clone(),
                MigrationRole::Destination,
                operation_id.clone(),
                "MIGRATION_PRECONDITION_FAILED".to_owned(),
                "destination standby cleanup pending".to_owned(),
            )
            .await
            .unwrap();
        assert_eq!(cleanup_pending.local_phase, MigrationPhase::CleanupPending);
        assert!(cleanup_pending.active);
        assert!(cleanup_pending.terminal_at.is_none());
        assert_eq!(
            cleanup_pending.refusal_code.as_deref(),
            Some("MIGRATION_PRECONDITION_FAILED")
        );
        assert_eq!(
            cleanup_pending.refusal_reason.as_deref(),
            Some("destination standby cleanup pending")
        );
        // Authoritative Core durable state (not NodeCache) is what the
        // oracle reads; cancellation marker queries work through the actor.
        authority
            .submit(submission(
                cancel_migration_command("m-actor", &vm_id, MigrationRole::Destination, 3, 4),
                "migration:m-actor:cancel:destination",
                "cancel-m-actor",
                vm_version,
            ))
            .await
            .unwrap();
        let cancel_id = OperationId::new("migration:m-actor:cancel:destination").unwrap();
        assert_eq!(
            authority
                .migration_cancellation(cancel_id.clone())
                .await
                .unwrap()
                .expect("cancel marker")
                .target_operation_id,
            operation_id
        );
        assert_eq!(
            authority
                .pending_migration_cancellation(operation_id.clone())
                .await
                .unwrap()
                .expect("pending cancel")
                .operation_id,
            cancel_id
        );
        // Operator resolution goes through the authority boundary: only an
        // active NeedsAttention record is resolvable, destination completion
        // requires activation proof, and inspection notes preserve refusal
        // evidence through the actor.
        assert!(authority
            .resolve_migration_needs_attention(
                migration_id.clone(),
                MigrationRole::Destination,
                operation_id.clone(),
                false,
                "must not resolve an in-flight standby".to_owned(),
            )
            .await
            .is_err());
        let attention = authority
            .record_migration_needs_attention(
                migration_id.clone(),
                MigrationRole::Destination,
                operation_id.clone(),
                Some("MIGRATION_CUTOVER_UNKNOWN".to_owned()),
                "destination state requires inspection".to_owned(),
            )
            .await
            .unwrap();
        assert_eq!(attention.local_phase, MigrationPhase::NeedsAttention);
        assert!(attention.active);
        assert!(attention.terminal_at.is_none());
        assert!(authority
            .resolve_migration_needs_attention(
                migration_id.clone(),
                MigrationRole::Destination,
                operation_id.clone(),
                true,
                "must not complete without activation proof".to_owned(),
            )
            .await
            .is_err());
        let resolved = authority
            .resolve_migration_needs_attention(
                migration_id.clone(),
                MigrationRole::Destination,
                operation_id.clone(),
                false,
                "operator inspected; awaiting activation proof".to_owned(),
            )
            .await
            .unwrap();
        assert_eq!(resolved.local_phase, MigrationPhase::NeedsAttention);
        assert!(resolved.active);
        assert_eq!(
            resolved.resolution_note.as_deref(),
            Some("operator inspected; awaiting activation proof")
        );
        assert_eq!(resolved.resolution_completed, Some(false));
        assert_eq!(
            resolved.refusal_code.as_deref(),
            Some("MIGRATION_CUTOVER_UNKNOWN")
        );
        assert_eq!(
            resolved.refusal_reason.as_deref(),
            Some("destination state requires inspection")
        );
        // A provably pre-send cleanup-failure NeedsAttention can be finalized
        // through the authority boundary with an operator evidence note; the
        // terminal record preserves refusal evidence and frees the VM slot.
        let finalized = authority
            .finalize_migration_needs_attention_pre_send(
                migration_id.clone(),
                MigrationRole::Destination,
                operation_id.clone(),
                MigrationPhase::RolledBack,
                "operator confirmed pre-send cleanup failure".to_owned(),
            )
            .await
            .unwrap();
        assert_eq!(finalized.local_phase, MigrationPhase::RolledBack);
        assert!(!finalized.active);
        assert!(finalized.terminal_at.is_some());
        assert_eq!(finalized.resolution_completed, Some(false));
        assert_eq!(
            finalized.resolution_note.as_deref(),
            Some("operator confirmed pre-send cleanup failure")
        );
        assert_eq!(
            finalized.refusal_code.as_deref(),
            Some("MIGRATION_CUTOVER_UNKNOWN")
        );
        assert!(authority
            .active_migration_for_vm(vm_id.clone())
            .await
            .unwrap()
            .is_none());
        assert!(authority
            .finalize_migration_needs_attention_pre_send(
                migration_id.clone(),
                MigrationRole::Destination,
                operation_id.clone(),
                MigrationPhase::Refused,
                "terminal record must reject a second finalization".to_owned(),
            )
            .await
            .is_err());
        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn authority_actor_forward_completes_needs_attention_with_durable_proof() {
        let dir = tempfile::tempdir().unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let path = dir.path().join("core.db");
        let host = cellhv_core_types::HostIdentity {
            id: HostId::new("node-1").unwrap(),
            resource_version: ResourceVersion::ONE,
        };
        let mut service = OperationService::create_new(&path, &host).unwrap();

        let destination_vm = VmId::new("dest-fwd-actor").unwrap();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("dest-fwd-actor"),
                },
                "create-dest-fwd-actor",
                "create-dest-fwd-actor-key",
                1,
            ))
            .unwrap();
        service
            .persist_observed_vm_state(&destination_vm, ObservedPowerState::Stopped)
            .unwrap();
        let destination_version = service.vm(&destination_vm).unwrap().resource_version.get();
        service
            .submit(submission(
                migrate_command(
                    "m-dest-fwd-actor",
                    &destination_vm,
                    MigrationRole::Destination,
                    3,
                    4,
                ),
                "migration:m-dest-fwd-actor:destination",
                "migrate-dest-fwd-actor",
                destination_version,
            ))
            .unwrap();

        let (source_vm, source_version, _) = running_vm(&mut service, "src-fwd-actor");
        service
            .submit(submission(
                migrate_command("m-src-fwd-actor", &source_vm, MigrationRole::Source, 3, 4),
                "migration:m-src-fwd-actor:source",
                "migrate-src-fwd-actor",
                source_version,
            ))
            .unwrap();

        let (authority, join) = AuthorityActor::spawn(service, 16).unwrap();
        let destination_migration = MigrationId::new("m-dest-fwd-actor").unwrap();
        let destination_operation =
            OperationId::new("migration:m-dest-fwd-actor:destination").unwrap();
        let destination_token = AttemptToken::new("attempt-dest-fwd-actor").unwrap();
        authority
            .execution_handle()
            .claim_attempt(destination_operation.clone(), destination_token.clone())
            .await
            .unwrap();
        authority
            .record_migration_standby_preparing(
                destination_migration.clone(),
                destination_operation.clone(),
                Some(destination_token.clone()),
            )
            .await
            .unwrap();
        authority
            .record_migration_receiver_ready(
                destination_migration.clone(),
                destination_operation.clone(),
                Some(destination_token.clone()),
            )
            .await
            .unwrap();
        authority
            .record_migration_receive_started(
                destination_migration.clone(),
                destination_operation.clone(),
                Some(destination_token.clone()),
            )
            .await
            .unwrap();
        authority
            .record_migration_receive_completed(
                destination_migration.clone(),
                destination_operation.clone(),
                Some(destination_token.clone()),
            )
            .await
            .unwrap();
        authority
            .record_migration_activation_observed(
                destination_migration.clone(),
                destination_operation.clone(),
                Some(destination_token),
            )
            .await
            .unwrap();
        authority
            .record_migration_needs_attention(
                destination_migration.clone(),
                MigrationRole::Destination,
                destination_operation.clone(),
                Some("MIGRATION_ACTIVATION_FAILED".to_owned()),
                "destination activation proof re-verification failed".to_owned(),
            )
            .await
            .unwrap();

        assert!(matches!(
            authority
                .resolve_migration_needs_attention_forward_complete(
                    destination_migration.clone(),
                    MigrationRole::Destination,
                    destination_operation.clone(),
                    " ".to_owned(),
                )
                .await,
            Err(AuthorityActorError::Service(OperationServiceError::Store(
                StoreError::InvalidDomain(_)
            )))
        ));
        assert!(matches!(
            authority
                .resolve_migration_needs_attention_forward_complete(
                    destination_migration.clone(),
                    MigrationRole::Destination,
                    OperationId::new("migration:m-other:destination").unwrap(),
                    "wrong operation must fail closed".to_owned(),
                )
                .await,
            Err(AuthorityActorError::Service(OperationServiceError::Store(
                StoreError::Conflict { .. }
            )))
        ));
        let destination_note = "runtime re-verified promoted and running destination";
        let destination_completed = authority
            .resolve_migration_needs_attention_forward_complete(
                destination_migration.clone(),
                MigrationRole::Destination,
                destination_operation.clone(),
                destination_note.to_owned(),
            )
            .await
            .unwrap();
        assert_eq!(destination_completed.local_phase, MigrationPhase::Completed);
        assert!(!destination_completed.active);
        assert!(destination_completed.terminal_at.is_some());
        assert!(destination_completed.activated_at.is_some());
        assert!(destination_completed.receive_completed_at.is_some());
        assert!(destination_completed.activation_observed_at.is_some());
        assert_eq!(destination_completed.resolution_completed, Some(true));
        assert_eq!(
            destination_completed.resolution_note.as_deref(),
            Some(destination_note)
        );
        assert_eq!(
            destination_completed.refusal_code.as_deref(),
            Some("MIGRATION_ACTIVATION_FAILED")
        );
        assert!(!destination_completed.holds_start_fence());
        assert!(matches!(
            authority
                .resolve_migration_needs_attention_forward_complete(
                    destination_migration,
                    MigrationRole::Destination,
                    destination_operation,
                    "terminal replay must fail closed".to_owned(),
                )
                .await,
            Err(AuthorityActorError::Service(OperationServiceError::Store(
                StoreError::Conflict { .. }
            )))
        ));

        let source_migration = MigrationId::new("m-src-fwd-actor").unwrap();
        let source_operation = OperationId::new("migration:m-src-fwd-actor:source").unwrap();
        let source_token = AttemptToken::new("attempt-src-fwd-actor").unwrap();
        authority
            .execution_handle()
            .claim_attempt(source_operation.clone(), source_token.clone())
            .await
            .unwrap();
        authority
            .record_migration_source_intent(
                source_migration.clone(),
                source_operation.clone(),
                Some(source_token.clone()),
            )
            .await
            .unwrap();
        authority
            .record_migration_send_invoked(
                source_migration.clone(),
                source_operation.clone(),
                Some(source_token),
            )
            .await
            .unwrap();
        authority
            .record_migration_cutover_observed(
                source_migration.clone(),
                source_operation.clone(),
                None,
            )
            .await
            .unwrap();
        authority
            .record_migration_needs_attention(
                source_migration.clone(),
                MigrationRole::Source,
                source_operation.clone(),
                Some("MIGRATION_CUTOVER_UNKNOWN".to_owned()),
                "source terminal completion failed after cutover proof".to_owned(),
            )
            .await
            .unwrap();
        assert!(matches!(
            authority
                .resolve_migration_needs_attention_forward_complete(
                    source_migration.clone(),
                    MigrationRole::Source,
                    OperationId::new("migration:m-other:source").unwrap(),
                    "wrong operation must fail closed".to_owned(),
                )
                .await,
            Err(AuthorityActorError::Service(OperationServiceError::Store(
                StoreError::Conflict { .. }
            )))
        ));
        assert!(matches!(
            authority
                .resolve_migration_needs_attention_forward_complete(
                    source_migration.clone(),
                    MigrationRole::Source,
                    source_operation.clone(),
                    "\t".to_owned(),
                )
                .await,
            Err(AuthorityActorError::Service(OperationServiceError::Store(
                StoreError::InvalidDomain(_)
            )))
        ));
        let source_note = "runtime re-verified source cutover completion";
        let source_completed = authority
            .resolve_migration_needs_attention_forward_complete(
                source_migration.clone(),
                MigrationRole::Source,
                source_operation.clone(),
                source_note.to_owned(),
            )
            .await
            .unwrap();
        assert_eq!(source_completed.local_phase, MigrationPhase::Completed);
        assert!(!source_completed.active);
        assert!(source_completed.terminal_at.is_some());
        assert!(source_completed.send_invoked_at.is_some());
        assert!(source_completed.cutover_observed_at.is_some());
        assert!(source_completed.intent_cleared_at.is_none());
        assert!(source_completed.has_unresolved_source_intent());
        assert_eq!(source_completed.resolution_completed, Some(true));
        assert_eq!(
            source_completed.resolution_note.as_deref(),
            Some(source_note)
        );
        assert_eq!(
            source_completed.refusal_code.as_deref(),
            Some("MIGRATION_CUTOVER_UNKNOWN")
        );
        let fence = authority
            .migration_start_fence(source_vm)
            .await
            .unwrap()
            .expect("completed source remains fenced");
        assert_eq!(fence.restart_class, MigrationRestartClass::PostCutover);
        assert!(matches!(
            authority
                .resolve_migration_needs_attention_forward_complete(
                    source_migration,
                    MigrationRole::Source,
                    source_operation,
                    "terminal replay must fail closed".to_owned(),
                )
                .await,
            Err(AuthorityActorError::Service(OperationServiceError::Store(
                StoreError::Conflict { .. }
            )))
        ));
        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn authority_actor_serializes_source_intent_fence_and_restart_queries() {
        let dir = tempfile::tempdir().unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let path = dir.path().join("core.db");
        let host = cellhv_core_types::HostIdentity {
            id: HostId::new("node-1").unwrap(),
            resource_version: ResourceVersion::ONE,
        };
        let mut service = OperationService::create_new(&path, &host).unwrap();
        let (vm_id, vm_version, _) = running_vm(&mut service, "source-actor");
        service
            .submit(submission(
                migrate_command("m-source-actor", &vm_id, MigrationRole::Source, 3, 4),
                "migration:m-source-actor:source",
                "migrate-source-actor",
                vm_version,
            ))
            .unwrap();
        let (authority, join) = AuthorityActor::spawn(service, 16).unwrap();
        let migration_id = MigrationId::new("m-source-actor").unwrap();
        let operation_id = OperationId::new("migration:m-source-actor:source").unwrap();
        let token = AttemptToken::new("attempt-source-actor").unwrap();
        authority
            .execution_handle()
            .claim_attempt(operation_id.clone(), token.clone())
            .await
            .unwrap();
        let record = authority
            .record_migration_source_intent(
                migration_id.clone(),
                operation_id.clone(),
                Some(token.clone()),
            )
            .await
            .unwrap();
        assert_eq!(record.local_phase, MigrationPhase::Prepared);
        assert!(authority
            .unresolved_source_migration_intent(vm_id.clone())
            .await
            .unwrap());
        assert_eq!(
            authority
                .source_migration_intent_for_vm(vm_id.clone())
                .await
                .unwrap()
                .expect("source intent")
                .migration_id,
            migration_id
        );
        let fence = authority
            .migration_start_fence(vm_id.clone())
            .await
            .unwrap()
            .expect("source start fence");
        assert_eq!(fence.role, MigrationRole::Source);
        assert_eq!(fence.restart_class, MigrationRestartClass::PreSend);
        assert_eq!(
            authority
                .migration_restart_classification(migration_id.clone(), MigrationRole::Source)
                .await
                .unwrap(),
            Some(MigrationRestartClass::PreSend)
        );
        // Send-invoked ambiguity is serialized through the same authority.
        let record = authority
            .record_migration_send_invoked(migration_id.clone(), operation_id.clone(), Some(token))
            .await
            .unwrap();
        assert_eq!(record.local_phase, MigrationPhase::Transferring);
        assert_eq!(
            authority
                .migration_start_fence(vm_id.clone())
                .await
                .unwrap()
                .expect("send fence")
                .restart_class,
            MigrationRestartClass::SendInvokedAmbiguous
        );
        assert_eq!(
            authority
                .inspect_migration(migration_id.clone(), MigrationRole::Source)
                .await
                .unwrap()
                .expect("inspection")
                .start_fence
                .expect("inspection fence")
                .migration_id,
            migration_id
        );

        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    // ---- ADR-053 O2a online resize carrier and acceptance contracts ----

    fn online_resize_command(
        volume_id: &str,
        attached_vm_id: Option<&str>,
        attachment_id: Option<&str>,
    ) -> MutationCommand {
        MutationCommand::ResizeVolume {
            volume_id: VolumeId::new(volume_id).unwrap(),
            source_generation: version(3),
            expected_generation: version(3),
            backend_class: "local".to_owned(),
            size_bytes: 8192,
            current_size_bytes: 4096,
            image_type: Some("raw".to_owned()),
            migratable: Some(true),
            nfs_mount_path: None,
            nfs_fsid: None,
            owner_id: "u-operator".to_owned(),
            volume_kind: "data".to_owned(),
            attached_vm_id: attached_vm_id.map(|vm| VmId::new(vm).unwrap()),
            online: true,
            attachment_id: attachment_id.map(str::to_owned),
        }
    }

    fn attach_storage_with_id(
        service: &mut OperationService,
        vm_id: &VmId,
        volume_id: &str,
        attachment_id: &str,
    ) -> u64 {
        let expected = service.vm(vm_id).unwrap().resource_version.get();
        service
            .submit(submission(
                MutationCommand::AttachVolume {
                    vm_id: vm_id.clone(),
                    attachment: cellhv_core_types::StorageAttachmentRef {
                        attachment_id: attachment_id.to_owned(),
                        storage_ref: volume_id.to_owned(),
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
                        qos: None,
                    },
                    online: false,
                },
                &format!("attach-online-{volume_id}-{attachment_id}"),
                &format!("attach-online-{volume_id}-{attachment_id}-key"),
                expected,
            ))
            .unwrap();
        expected + 1
    }

    /// Create a VM attached to `volume_id` with `attachment_id` and bring it
    /// to strict desired+observed Running.
    fn running_online_service(
        volume_id: &str,
        attachment_id: &str,
    ) -> (TempDir, std::path::PathBuf, OperationService, VmId) {
        let (dir, path, mut service) = service();
        let vm_id = VmId::new("vm-online").unwrap();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("vm-online"),
                },
                "create-online",
                "create-online-key",
                1,
            ))
            .unwrap();
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Stopped)
            .unwrap();
        let after_attach = attach_storage_with_id(&mut service, &vm_id, volume_id, attachment_id);
        service
            .submit(submission(
                MutationCommand::StartVm {
                    vm_id: vm_id.clone(),
                },
                "start-online",
                "start-online-key",
                after_attach,
            ))
            .unwrap();
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Running)
            .unwrap();
        (dir, path, service, vm_id)
    }

    #[test]
    fn online_resize_canonical_serialization_byte_compat_and_malformed_fields() {
        // Offline detached canonical JSON omits both additive online fields
        // (and attached_vm_id), preserving pre-B3/O2a fingerprints.
        let offline = resize_volume_command(
            "vol-bytes",
            "u-operator",
            "data",
            "local",
            3,
            2,
            4096,
            8192,
            Some("raw"),
            Some(true),
        );
        let json = serde_json::to_value(&offline).unwrap();
        assert!(json.get("attached_vm_id").is_none());
        assert!(json.get("online").is_none());
        assert!(json.get("attachment_id").is_none());
        let historical = serde_json::json!({
            "command": "resize_volume",
            "volume_id": "vol-bytes",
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
        });
        assert_eq!(json, historical, "offline canonical bytes must not drift");
        let offline_fp = canonical_request_fingerprint(&serde_json::json!({
            "command": offline,
            "expected_vm_version": null,
        }))
        .unwrap();
        let historical_fp = canonical_request_fingerprint(&serde_json::json!({
            "command": historical,
            "expected_vm_version": null,
        }))
        .unwrap();
        assert_eq!(offline_fp, historical_fp);

        // Online binds online + attached_vm_id + attachment_id in the
        // canonical request/fingerprint.
        let online = online_resize_command("vol-bytes", Some("vm-online"), Some("disk-online"));
        let online_json = serde_json::to_value(&online).unwrap();
        assert_eq!(online_json["online"], serde_json::json!(true));
        assert_eq!(
            online_json["attachment_id"],
            serde_json::json!("disk-online")
        );
        assert_eq!(
            online_json["attached_vm_id"],
            serde_json::json!("vm-online")
        );
        let online_fp = canonical_request_fingerprint(&serde_json::json!({
            "command": online,
            "expected_vm_version": null,
        }))
        .unwrap();
        assert_ne!(online_fp, offline_fp);
        let different_attachment =
            online_resize_command("vol-bytes", Some("vm-online"), Some("disk-other"));
        let different_fp = canonical_request_fingerprint(&serde_json::json!({
            "command": different_attachment,
            "expected_vm_version": null,
        }))
        .unwrap();
        assert_ne!(
            online_fp, different_fp,
            "attachment identity must bind into the fingerprint"
        );

        // Malformed types and unknown fields fail strict deserialization.
        let mut wrong_bool = serde_json::to_value(&online).unwrap();
        wrong_bool["online"] = serde_json::json!("true");
        assert!(serde_json::from_value::<MutationCommand>(wrong_bool).is_err());
        let mut wrong_attachment = serde_json::to_value(&online).unwrap();
        wrong_attachment["attachment_id"] = serde_json::json!(7);
        assert!(serde_json::from_value::<MutationCommand>(wrong_attachment).is_err());
        let mut unknown = serde_json::to_value(&online).unwrap();
        unknown["online_resize"] = serde_json::json!(true);
        assert!(serde_json::from_value::<MutationCommand>(unknown).is_err());
    }

    #[test]
    fn online_resize_validates_partial_fields_and_locks_volume_and_vm() {
        let (_dir, _path, mut service, vm_id) = running_online_service("vol-online", "disk-online");
        let volume_lock = OperationSubject::Volume(VolumeId::new("vol-online").unwrap());
        let vm_lock = OperationSubject::Vm(vm_id.clone());

        let invalid = [
            (
                "missing attachment id",
                online_resize_command("vol-online", Some("vm-online"), None),
            ),
            (
                "empty attachment id",
                online_resize_command("vol-online", Some("vm-online"), Some("")),
            ),
            (
                "unsafe attachment id",
                online_resize_command("vol-online", Some("vm-online"), Some("../disk")),
            ),
            (
                "missing attached vm",
                online_resize_command("vol-online", None, Some("disk-online")),
            ),
            (
                "offline with attachment id",
                MutationCommand::ResizeVolume {
                    volume_id: VolumeId::new("vol-online").unwrap(),
                    source_generation: version(3),
                    expected_generation: version(3),
                    backend_class: "local".to_owned(),
                    size_bytes: 8192,
                    current_size_bytes: 4096,
                    image_type: Some("raw".to_owned()),
                    migratable: Some(true),
                    nfs_mount_path: None,
                    nfs_fsid: None,
                    owner_id: "u-operator".to_owned(),
                    volume_kind: "data".to_owned(),
                    attached_vm_id: Some(vm_id.clone()),
                    online: false,
                    attachment_id: Some("disk-online".to_owned()),
                },
            ),
            (
                "qcow2 online",
                MutationCommand::ResizeVolume {
                    volume_id: VolumeId::new("vol-online").unwrap(),
                    source_generation: version(3),
                    expected_generation: version(3),
                    backend_class: "local".to_owned(),
                    size_bytes: 8192,
                    current_size_bytes: 4096,
                    image_type: Some("qcow2".to_owned()),
                    migratable: Some(true),
                    nfs_mount_path: None,
                    nfs_fsid: None,
                    owner_id: "u-operator".to_owned(),
                    volume_kind: "data".to_owned(),
                    attached_vm_id: Some(vm_id.clone()),
                    online: true,
                    attachment_id: Some("disk-online".to_owned()),
                },
            ),
            (
                "shrink online",
                MutationCommand::ResizeVolume {
                    volume_id: VolumeId::new("vol-online").unwrap(),
                    source_generation: version(3),
                    expected_generation: version(3),
                    backend_class: "local".to_owned(),
                    size_bytes: 4096,
                    current_size_bytes: 4096,
                    image_type: Some("raw".to_owned()),
                    migratable: Some(true),
                    nfs_mount_path: None,
                    nfs_fsid: None,
                    owner_id: "u-operator".to_owned(),
                    volume_kind: "data".to_owned(),
                    attached_vm_id: Some(vm_id.clone()),
                    online: true,
                    attachment_id: Some("disk-online".to_owned()),
                },
            ),
        ];
        for (index, (label, command)) in invalid.into_iter().enumerate() {
            let error = service
                .submit(volume_submission(
                    command,
                    &format!("online-invalid-{index}"),
                    &format!("online-invalid-key-{index}"),
                ))
                .expect_err(label);
            assert!(
                matches!(error, OperationServiceError::Invalid(_)),
                "{label}: expected Invalid, got {error:?}"
            );
        }
        assert_eq!(
            service.vm(&vm_id).unwrap().resource_version,
            version(3),
            "refused online submissions must not mutate VM state"
        );

        let command = online_resize_command("vol-online", Some("vm-online"), Some("disk-online"));
        assert_eq!(
            command.lock_subjects(),
            vec![vm_lock.clone(), volume_lock.clone()],
            "online resize must lock both the volume and its VM"
        );
        let accepted = service
            .submit(volume_submission(
                command.clone(),
                "online-ok",
                "online-ok-key",
            ))
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.operation.subject, volume_lock);
        let replay = service
            .submit(volume_submission(
                command.clone(),
                "online-ok-replay",
                "online-ok-key",
            ))
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id.as_str(), "online-ok");
        let entry = service
            .operation(&OperationId::new("online-ok").unwrap())
            .unwrap();
        let envelope = CanonicalRequest::try_from_value(&entry.request)
            .unwrap()
            .expect("online resize envelope");
        assert_eq!(envelope.command, command);
    }

    #[test]
    fn online_resize_accept_enforces_durable_attachment_binding_and_running_vm() {
        let (_dir, _path, mut service, vm_id) = running_online_service("vol-online", "disk-online");
        let expect_refused = |service: &mut OperationService,
                              label: &str,
                              command: MutationCommand,
                              code: &str| {
            let error = service
                .submit(volume_submission(
                    command,
                    &format!("online-refuse-{label}"),
                    &format!("online-refuse-key-{label}"),
                ))
                .expect_err(label);
            assert!(
                matches!(&error, OperationServiceError::Refused { code: actual, .. } if actual == code),
                "{label}: expected refused {code}, got {error:?}"
            );
        };

        expect_refused(
            &mut service,
            "attachment-mismatch",
            online_resize_command("vol-online", Some("vm-online"), Some("disk-other")),
            "RESIZE_ATTACHMENT_ID_MISMATCH",
        );
        expect_refused(
            &mut service,
            "owner-mismatch",
            online_resize_command("vol-online", Some("vm-other"), Some("disk-online")),
            "RESIZE_ATTACHED_VM_MISMATCH",
        );
        expect_refused(
            &mut service,
            "detached",
            online_resize_command("vol-detached", Some("vm-online"), Some("disk-online")),
            "RESIZE_ATTACHED_VM_MISMATCH",
        );

        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Unknown)
            .unwrap();
        expect_refused(
            &mut service,
            "unobserved",
            online_resize_command("vol-online", Some("vm-online"), Some("disk-online")),
            "RESIZE_VM_STATE_UNOBSERVED",
        );
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Paused)
            .unwrap();
        expect_refused(
            &mut service,
            "not-running-observed",
            online_resize_command("vol-online", Some("vm-online"), Some("disk-online")),
            "RESIZE_VM_NOT_RUNNING",
        );
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Running)
            .unwrap();
        let version_now = service.vm(&vm_id).unwrap().resource_version.get();
        service
            .submit(submission(
                MutationCommand::PauseVm {
                    vm_id: vm_id.clone(),
                },
                "pause-online",
                "pause-online-key",
                version_now,
            ))
            .unwrap();
        expect_refused(
            &mut service,
            "not-running-desired",
            online_resize_command("vol-online", Some("vm-online"), Some("disk-online")),
            "RESIZE_VM_NOT_RUNNING",
        );
    }

    #[test]
    fn partial_online_resize_submit_rearms_and_refuses_competing_size() {
        let (_dir, _path, mut service, _vm_id) =
            running_online_service("vol-online", "disk-online");
        let command = online_resize_command("vol-online", Some("vm-online"), Some("disk-online"));
        let accepted = service
            .submit(volume_submission(
                command.clone(),
                "online-partial",
                "online-partial-key",
            ))
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        let token = AttemptToken::new("attempt-online-partial").unwrap();
        service
            .claim_attempt(&accepted.operation.id, &token)
            .unwrap();
        service
            .finish(
                &accepted.operation.id,
                &token,
                TerminalOutcome::Failed(serde_json::json!({
                    "code": "RESIZE_STORAGE_GROWN_DEVICE_PENDING",
                    "message": "storage grown; device resize pending"
                })),
            )
            .unwrap();
        // Competing different size (whether same-key or new-key) is refused
        // while the typed partial claim remains unresolved.
        let mut different = command.clone();
        if let MutationCommand::ResizeVolume { size_bytes, .. } = &mut different {
            *size_bytes = 16384;
        }
        let same_key_error = service
            .submit(volume_submission(
                different.clone(),
                "online-partial",
                "online-partial-key",
            ))
            .expect_err("same key different size is an idempotency conflict");
        assert!(matches!(
            same_key_error,
            OperationServiceError::Store(StoreError::IdempotencyConflict { .. })
        ));
        let new_key_error = service
            .submit(volume_submission(
                different,
                "online-partial-new",
                "online-partial-new-key",
            ))
            .expect_err("new different-size op must be refused");
        assert!(
            matches!(
                &new_key_error,
                OperationServiceError::Refused { code, .. } if code == "RESIZE_OPERATION_CONFLICT"
            ),
            "unexpected conflict error: {new_key_error:?}"
        );

        // Exact same-operation replay re-arms the existing row preserving
        // its identity, fingerprint, and durable step events.
        let rearmed = service
            .submit(volume_submission(
                command.clone(),
                "online-partial-retry",
                "online-partial-key",
            ))
            .unwrap();
        assert_eq!(rearmed.disposition, Acceptance::Replay);
        assert_eq!(rearmed.operation.id, accepted.operation.id);
        assert_eq!(rearmed.operation.status, OperationStatus::Accepted);
        let entry = service.operation(&accepted.operation.id).unwrap();
        assert!(entry.error.is_none());
        let events = service
            .list_operation_events(&accepted.operation.id)
            .unwrap();
        assert!(events.iter().any(|event| event.kind == "operation.rearmed"));
    }
    // ---- ADR-053 O2b online disk attach carrier and acceptance ----

    fn online_attach_attachment(
        volume_id: &str,
        attachment_id: &str,
    ) -> cellhv_core_types::StorageAttachmentRef {
        cellhv_core_types::StorageAttachmentRef {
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
            qos: None,
        }
    }

    fn online_attach_command(vm_id: &str, volume_id: &str, attachment_id: &str) -> MutationCommand {
        MutationCommand::AttachVolume {
            vm_id: VmId::new(vm_id).unwrap(),
            attachment: online_attach_attachment(volume_id, attachment_id),
            online: true,
        }
    }

    #[test]
    fn attach_online_canonical_serialization_preserves_offline_bytes() {
        let offline = MutationCommand::AttachVolume {
            vm_id: VmId::new("vm-bytes").unwrap(),
            attachment: cellhv_core_types::StorageAttachmentRef {
                attachment_id: "disk-offline".to_owned(),
                storage_ref: "vol-bytes".to_owned(),
                read_only: false,
                size_bytes: None,
                seed_from: None,
                backend_class: Some("local".to_owned()),
                nfs_mount_path: None,
                nfs_fsid: None,
                image_type: Some("raw".to_owned()),
                migratable: None,
                direct: None,
                locator: Some("vol-bytes.img".to_owned()),
                qos: None,
            },
            online: false,
        };
        let json = serde_json::to_value(&offline).unwrap();
        assert!(
            json.get("online").is_none(),
            "absent/default online must not materialize in offline canonical bytes: {json}"
        );
        let historical = serde_json::json!({
            "command": "attach_volume",
            "vm_id": "vm-bytes",
            "attachment": {
                "attachment_id": "disk-offline",
                "storage_ref": "vol-bytes",
                "read_only": false,
                "size_bytes": null,
                "seed_from": null,
                "backend_class": "local",
                "image_type": "raw",
                "locator": "vol-bytes.img"
            }
        });
        assert_eq!(
            json, historical,
            "offline attach canonical bytes must not drift"
        );
        let offline_fp = canonical_request_fingerprint(&serde_json::json!({
            "command": offline,
            "expected_vm_version": 1,
        }))
        .unwrap();
        let historical_fp = canonical_request_fingerprint(&serde_json::json!({
            "command": historical,
            "expected_vm_version": 1,
        }))
        .unwrap();
        assert_eq!(offline_fp, historical_fp);

        let online = online_attach_command("vm-bytes", "vol-bytes", "disk-online");
        let online_json = serde_json::to_value(&online).unwrap();
        assert_eq!(online_json["online"], serde_json::json!(true));
        let online_fp = canonical_request_fingerprint(&serde_json::json!({
            "command": online,
            "expected_vm_version": 1,
        }))
        .unwrap();
        assert_ne!(online_fp, offline_fp);
        let other = online_attach_command("vm-bytes", "vol-bytes", "disk-other");
        let other_fp = canonical_request_fingerprint(&serde_json::json!({
            "command": other,
            "expected_vm_version": 1,
        }))
        .unwrap();
        assert_ne!(
            online_fp, other_fp,
            "explicit attachment identity must bind into the online fingerprint"
        );

        // Malformed/unknown online fields fail strict deserialization.
        let mut wrong_bool = serde_json::to_value(&online).unwrap();
        wrong_bool["online"] = serde_json::json!("true");
        assert!(serde_json::from_value::<MutationCommand>(wrong_bool).is_err());
        let mut unknown = serde_json::to_value(&online).unwrap();
        unknown["online_attach"] = serde_json::json!(true);
        assert!(serde_json::from_value::<MutationCommand>(unknown).is_err());
    }

    #[test]
    fn attach_online_validates_qualified_fields_identity_and_running_state() {
        let (_dir, _path, mut service, _vm_id) = running_online_service("vol-seed", "disk-seed");
        let vm_lock = OperationSubject::Vm(VmId::new("vm-online").unwrap());
        let volume_lock = OperationSubject::Volume(VolumeId::new("vol-online").unwrap());
        let online = online_attach_command("vm-online", "vol-online", "disk-online");
        let subjects = online.lock_subjects();
        assert!(
            subjects.contains(&vm_lock) && subjects.contains(&volume_lock),
            "online attach must lock both the target VM and volume: {subjects:?}"
        );

        let version_now = service
            .vm(&VmId::new("vm-online").unwrap())
            .unwrap()
            .resource_version
            .get();
        let mut cases: Vec<(&str, MutationCommand)> = Vec::new();
        macro_rules! case {
            ($name:literal, $mutate:expr) => {{
                let mut cmd = online_attach_command("vm-online", "vol-online", "disk-online");
                if let MutationCommand::AttachVolume { attachment, .. } = &mut cmd {
                    ($mutate)(attachment);
                }
                cases.push(($name, cmd));
            }};
        }
        case!(
            "read-only",
            |a: &mut cellhv_core_types::StorageAttachmentRef| {
                a.read_only = true;
            }
        );
        case!(
            "non-local",
            |a: &mut cellhv_core_types::StorageAttachmentRef| {
                a.backend_class = Some("nfs".to_owned());
            }
        );
        case!(
            "nfs-identity",
            |a: &mut cellhv_core_types::StorageAttachmentRef| {
                a.nfs_mount_path = Some("/mnt/x".to_owned());
                a.nfs_fsid = Some("1".to_owned());
                a.migratable = Some(false);
            }
        );
        case!(
            "qcow2",
            |a: &mut cellhv_core_types::StorageAttachmentRef| {
                a.image_type = Some("qcow2".to_owned());
            }
        );
        case!(
            "direct",
            |a: &mut cellhv_core_types::StorageAttachmentRef| {
                a.direct = Some(true);
            }
        );
        case!(
            "size-hint",
            |a: &mut cellhv_core_types::StorageAttachmentRef| {
                a.size_bytes = Some(1024);
            }
        );
        case!(
            "seed-hint",
            |a: &mut cellhv_core_types::StorageAttachmentRef| {
                a.seed_from = Some("/seed.raw".to_owned());
            }
        );
        case!(
            "missing-locator",
            |a: &mut cellhv_core_types::StorageAttachmentRef| {
                a.locator = None;
            }
        );
        case!(
            "wrong-locator",
            |a: &mut cellhv_core_types::StorageAttachmentRef| {
                a.locator = Some("other.img".to_owned());
            }
        );
        case!(
            "legacy-derived-id",
            |a: &mut cellhv_core_types::StorageAttachmentRef| {
                a.attachment_id = "vol-online".to_owned();
            }
        );
        case!(
            "unsafe-id",
            |a: &mut cellhv_core_types::StorageAttachmentRef| {
                a.attachment_id = "../disk".to_owned();
            }
        );

        for (index, (label, command)) in cases.into_iter().enumerate() {
            let error = service
                .submit(submission(
                    command,
                    &format!("online-attach-invalid-{index}"),
                    &format!("online-attach-invalid-key-{index}"),
                    version_now,
                ))
                .expect_err(label);
            assert!(
                matches!(error, OperationServiceError::Invalid(_)),
                "{label}: expected Invalid, got {error:?}"
            );
        }
        // Strict desired+observed Running is required before journaling.
        let vm_id = VmId::new("vm-online").unwrap();
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Paused)
            .unwrap();
        let error = service
            .submit(submission(
                online_attach_command("vm-online", "vol-online", "disk-online"),
                "online-attach-not-running",
                "online-attach-not-running-key",
                version_now,
            ))
            .expect_err("paused observed VM must refuse online attach");
        assert!(
            matches!(error, OperationServiceError::Invalid(ref message) if message.contains("Running")),
            "unexpected non-running refusal: {error:?}"
        );
    }

    #[test]
    fn attach_online_accepts_qualified_running_vm_and_replays_idempotently() {
        let (_dir, _path, mut service, vm_id) = running_online_service("vol-seed", "disk-seed");
        let version_now = service.vm(&vm_id).unwrap().resource_version.get();
        let command = online_attach_command("vm-online", "vol-online", "disk-online");
        let accepted = service
            .submit(submission(
                command.clone(),
                "online-attach-accept",
                "online-attach-key",
                version_now,
            ))
            .expect("qualified online attach must accept");
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.operation.kind, OperationKind::AttachVolume);
        // Journal acceptance records desired topology only; no device/observed
        // success is claimed before runtime evidence.
        let desired = service.vm(&vm_id).unwrap();
        assert!(desired.storage.iter().any(|item| {
            item.attachment_id == "disk-online" && item.storage_ref == "vol-online"
        }));
        let events = service
            .list_operation_events(&accepted.operation.id)
            .unwrap();
        assert!(!events
            .iter()
            .any(|event| event.kind == "attach.device_added"));
        let entry = service.operation(&accepted.operation.id).unwrap();
        assert_eq!(entry.operation.status, OperationStatus::Accepted);

        // Exact replay converges on the same canonical request/fingerprint.
        let replay = service
            .submit(submission(
                command.clone(),
                "online-attach-accept",
                "online-attach-key",
                version_now,
            ))
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id, accepted.operation.id);
        assert_eq!(
            replay.operation.request_fingerprint,
            accepted.operation.request_fingerprint
        );

        // Changed online identity under the same key is an idempotency
        // conflict, and a new operation against the now-attached volume fails.
        let changed = online_attach_command("vm-online", "vol-online", "disk-other");
        let conflict = service
            .submit(submission(
                changed.clone(),
                "online-attach-accept",
                "online-attach-key",
                version_now,
            ))
            .expect_err("changed online attach identity on same key must conflict");
        assert!(matches!(
            conflict,
            OperationServiceError::Store(StoreError::IdempotencyConflict { .. })
        ));
        let current_version = service.vm(&vm_id).unwrap().resource_version.get();
        let duplicate = service
            .submit(submission(
                changed,
                "online-attach-dup",
                "online-attach-dup-key",
                current_version,
            ))
            .expect_err("second conflicting attach for same volume must fail");
        assert!(
            matches!(duplicate, OperationServiceError::Invalid(ref message) if message.contains("already attached")),
            "unexpected duplicate refusal: {duplicate:?}"
        );
    }

    // ---- ADR-053 O2c online NIC attach carrier and acceptance ----

    fn online_network_attachment(
        network_ref: &str,
        attachment_id: &str,
    ) -> cellhv_core_types::NetworkAttachmentRef {
        cellhv_core_types::NetworkAttachmentRef {
            attachment_id: attachment_id.to_owned(),
            network_ref: network_ref.to_owned(),
            mac_address: Some("02:00:00:00:00:41".to_owned()),
            addressing: Some(cellhv_core_types::NicAddressing {
                ip_address: "10.60.0.11".to_owned(),
                cidr: "10.60.0.0/24".to_owned(),
                gateway: "10.60.0.1".to_owned(),
            }),
            firewall_policy_json: None,
            l2: Some(cellhv_core_types::NetworkAttachmentL2 {
                vlan_id: Some(100),
                uplink_iface: Some("eth0".to_owned()),
                l2_segment_id: None,
                mtu: None,
                dhcp_mode: Some("external".to_owned()),
                migratable: false,
                role: None,
            }),
        }
    }

    fn online_attach_network_command(
        vm_id: &str,
        network_ref: &str,
        attachment_id: &str,
    ) -> MutationCommand {
        MutationCommand::AttachNetwork {
            vm_id: VmId::new(vm_id).unwrap(),
            attachment: online_network_attachment(network_ref, attachment_id),
            online: true,
        }
    }

    fn running_online_network_service(
        vm_name: &str,
    ) -> (TempDir, std::path::PathBuf, OperationService, VmId) {
        let (dir, path, mut service) = service();
        let vm_id = VmId::new(vm_name).unwrap();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm(vm_name),
                },
                "create-online-net",
                "create-online-net-key",
                1,
            ))
            .unwrap();
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Stopped)
            .unwrap();
        service
            .submit(submission(
                MutationCommand::StartVm {
                    vm_id: vm_id.clone(),
                },
                "start-online-net",
                "start-online-net-key",
                1,
            ))
            .unwrap();
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Running)
            .unwrap();
        (dir, path, service, vm_id)
    }

    #[test]
    fn attach_network_online_canonical_serialization_preserves_offline_bytes() {
        let attachment = online_network_attachment("net-bytes", "nic-offline");
        let offline = MutationCommand::AttachNetwork {
            vm_id: VmId::new("vm-bytes").unwrap(),
            attachment: attachment.clone(),
            online: false,
        };
        let json = serde_json::to_value(&offline).unwrap();
        assert!(
            json.get("online").is_none(),
            "absent/default online must not materialize in offline canonical bytes: {json}"
        );
        let mut historical_attachment = serde_json::to_value(&attachment).unwrap();
        // Historical B1 attachment without online intent.
        let historical = serde_json::json!({
            "command": "attach_network",
            "vm_id": "vm-bytes",
            "attachment": historical_attachment.take(),
        });
        assert_eq!(
            json, historical,
            "offline attach network canonical bytes must not drift"
        );
        let offline_fp = canonical_request_fingerprint(&serde_json::json!({
            "command": offline,
            "expected_vm_version": 1,
        }))
        .unwrap();
        let historical_fp = canonical_request_fingerprint(&serde_json::json!({
            "command": historical,
            "expected_vm_version": 1,
        }))
        .unwrap();
        assert_eq!(offline_fp, historical_fp);

        let online = online_attach_network_command("vm-bytes", "net-bytes", "nic-online");
        let online_json = serde_json::to_value(&online).unwrap();
        assert_eq!(online_json["online"], serde_json::json!(true));
        let online_fp = canonical_request_fingerprint(&serde_json::json!({
            "command": online,
            "expected_vm_version": 1,
        }))
        .unwrap();
        assert_ne!(online_fp, offline_fp);
        let other = online_attach_network_command("vm-bytes", "net-bytes", "nic-other");
        let other_fp = canonical_request_fingerprint(&serde_json::json!({
            "command": other,
            "expected_vm_version": 1,
        }))
        .unwrap();
        assert_ne!(
            online_fp, other_fp,
            "explicit attachment identity must bind into the online network fingerprint"
        );

        // Malformed/unknown online fields fail strict deserialization.
        let mut wrong_bool = serde_json::to_value(&online).unwrap();
        wrong_bool["online"] = serde_json::json!("true");
        assert!(serde_json::from_value::<MutationCommand>(wrong_bool).is_err());
        let mut unknown = serde_json::to_value(&online).unwrap();
        unknown["online_nic"] = serde_json::json!(true);
        assert!(serde_json::from_value::<MutationCommand>(unknown).is_err());
        let mut partial = serde_json::to_value(&online).unwrap();
        partial["attachment"]
            .as_object_mut()
            .unwrap()
            .remove("mac_address");
        assert!(serde_json::from_value::<MutationCommand>(partial).is_ok());
        // Missing MAC parses but fails online qualification below.
    }

    #[test]
    fn attach_network_online_validates_qualified_fields_identity_and_running_state() {
        let (_dir, _path, mut service, vm_id) = running_online_network_service("vm-online-net");
        let vm_lock = OperationSubject::Vm(VmId::new("vm-online-net").unwrap());
        let online = online_attach_network_command("vm-online-net", "net-online", "nic-online");
        let subjects = online.lock_subjects();
        assert!(
            subjects.contains(&vm_lock),
            "online NIC attach must lock the target VM: {subjects:?}"
        );

        let version_now = service.vm(&vm_id).unwrap().resource_version.get();
        let mut cases: Vec<(&str, MutationCommand)> = Vec::new();
        macro_rules! case {
            ($name:literal, $mutate:expr) => {{
                let mut cmd =
                    online_attach_network_command("vm-online-net", "net-online", "nic-online");
                if let MutationCommand::AttachNetwork { attachment, .. } = &mut cmd {
                    ($mutate)(attachment);
                }
                cases.push(($name, cmd));
            }};
        }
        case!(
            "missing MAC",
            |a: &mut cellhv_core_types::NetworkAttachmentRef| {
                a.mac_address = None;
            }
        );
        case!(
            "missing addressing",
            |a: &mut cellhv_core_types::NetworkAttachmentRef| {
                a.addressing = None;
            }
        );
        case!(
            "missing access mode",
            |a: &mut cellhv_core_types::NetworkAttachmentRef| {
                a.l2 = None;
            }
        );
        case!(
            "mtu-only non-access L2",
            |a: &mut cellhv_core_types::NetworkAttachmentRef| {
                a.l2 = Some(cellhv_core_types::NetworkAttachmentL2 {
                    mtu: Some(1400),
                    ..Default::default()
                });
            }
        );
        case!(
            "tenant-only L2",
            |a: &mut cellhv_core_types::NetworkAttachmentRef| {
                a.l2 = Some(cellhv_core_types::NetworkAttachmentL2 {
                    role: Some("tenant".to_owned()),
                    ..Default::default()
                });
            }
        );
        case!(
            "malformed access L2",
            |a: &mut cellhv_core_types::NetworkAttachmentRef| {
                a.l2 = Some(cellhv_core_types::NetworkAttachmentL2 {
                    vlan_id: Some(100),
                    uplink_iface: None,
                    ..Default::default()
                });
            }
        );
        case!(
            "legacy derived id",
            |a: &mut cellhv_core_types::NetworkAttachmentRef| {
                a.attachment_id = "vm-online-net-net-online".to_owned();
            }
        );
        case!(
            "attachment equals network",
            |a: &mut cellhv_core_types::NetworkAttachmentRef| {
                a.attachment_id = "net-online".to_owned();
            }
        );
        case!(
            "unsafe attachment id",
            |a: &mut cellhv_core_types::NetworkAttachmentRef| {
                a.attachment_id = "../nic".to_owned();
            }
        );
        case!(
            "unsafe network id",
            |a: &mut cellhv_core_types::NetworkAttachmentRef| {
                a.network_ref = "../net".to_owned();
            }
        );
        for (index, (label, command)) in cases.into_iter().enumerate() {
            let error = service
                .submit(submission(
                    command,
                    &format!("online-nic-invalid-{index}"),
                    &format!("online-nic-invalid-key-{index}"),
                    version_now,
                ))
                .expect_err(label);
            assert!(
                matches!(error, OperationServiceError::Invalid(_)),
                "{label}: expected Invalid, got {error:?}"
            );
        }
        // Strict desired+observed Running is required before journaling.
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Paused)
            .unwrap();
        let error = service
            .submit(submission(
                online_attach_network_command("vm-online-net", "net-online", "nic-online"),
                "online-nic-not-running",
                "online-nic-not-running-key",
                version_now,
            ))
            .expect_err("paused observed VM must refuse online NIC attach");
        assert!(
            matches!(error, OperationServiceError::Invalid(ref message) if message.contains("Running")),
            "unexpected non-running refusal: {error:?}"
        );
    }

    #[test]
    fn attach_network_online_accepts_qualified_running_vm_and_replays_idempotently() {
        let (_dir, _path, mut service, vm_id) = running_online_network_service("vm-online-net");
        let version_now = service.vm(&vm_id).unwrap().resource_version.get();
        let command = online_attach_network_command("vm-online-net", "net-online", "nic-online");
        let accepted = service
            .submit(submission(
                command.clone(),
                "online-nic-accept",
                "online-nic-key",
                version_now,
            ))
            .expect("qualified online NIC attach must accept");
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.operation.kind, OperationKind::AttachNetwork);
        let desired = service.vm(&vm_id).unwrap();
        assert!(desired.networks.iter().any(|item| {
            item.attachment_id == "nic-online" && item.network_ref == "net-online"
        }));
        let events = service
            .list_operation_events(&accepted.operation.id)
            .unwrap();
        assert!(!events
            .iter()
            .any(|event| event.kind == "attach.device_added"));
        let entry = service.operation(&accepted.operation.id).unwrap();
        assert_eq!(entry.operation.status, OperationStatus::Accepted);

        // Exact replay converges on the same canonical request/fingerprint.
        let replay = service
            .submit(submission(
                command.clone(),
                "online-nic-accept",
                "online-nic-key",
                version_now,
            ))
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id, accepted.operation.id);
        assert_eq!(
            replay.operation.request_fingerprint,
            accepted.operation.request_fingerprint
        );

        // Changed online identity under the same key is an idempotency conflict.
        let changed = online_attach_network_command("vm-online-net", "net-online", "nic-other");
        let conflict = service
            .submit(submission(
                changed.clone(),
                "online-nic-accept",
                "online-nic-key",
                version_now,
            ))
            .expect_err("changed online NIC identity on same key must conflict");
        assert!(matches!(
            conflict,
            OperationServiceError::Store(StoreError::IdempotencyConflict { .. })
        ));
        // A different attachment on the same network is allowed (multiple NICs
        // per network are valid); reusing an attachment id for another network conflicts.
        let current_version = service.vm(&vm_id).unwrap().resource_version.get();
        let mut second_command =
            online_attach_network_command("vm-online-net", "net-online", "nic-second");
        if let MutationCommand::AttachNetwork { attachment, .. } = &mut second_command {
            attachment.mac_address = Some("02:00:00:00:00:42".to_owned());
            attachment.addressing.as_mut().unwrap().ip_address = "10.60.0.12".to_owned();
        }
        let second = service
            .submit(submission(
                second_command,
                "online-nic-second",
                "online-nic-second-key",
                current_version,
            ))
            .expect("second NIC on same network must accept");
        assert_eq!(second.disposition, Acceptance::Accepted);
        let current_version = service.vm(&vm_id).unwrap().resource_version.get();
        let duplicate_id = service
            .submit(submission(
                online_attach_network_command("vm-online-net", "net-other", "nic-online"),
                "online-nic-dup-id",
                "online-nic-dup-id-key",
                current_version,
            ))
            .expect_err("reusing attachment id on another network must fail");
        assert!(
            matches!(duplicate_id, OperationServiceError::Invalid(ref message) if message.contains("is already attached")),
            "unexpected duplicate refusal: {duplicate_id:?}"
        );
    }

    #[test]
    fn update_vm_balloon_target_is_distinct_and_features_are_immutable() {
        let (_dir, _path, mut service) = service();
        let mut initial = vm("a");
        initial.balloon = Some(cellhv_core_types::BalloonConfig::default());
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: initial,
                },
                "create-balloon",
                "create-balloon",
                1,
            ))
            .unwrap();
        let current = service.vm(&VmId::new("a").unwrap()).unwrap();
        let mut retarget = current.clone();
        retarget.resource_version = version(2);
        retarget.balloon.as_mut().unwrap().size_bytes = 512;
        let accepted = service
            .submit(submission(
                MutationCommand::UpdateVm {
                    definition: retarget.clone(),
                },
                "retarget-balloon",
                "retarget-balloon",
                1,
            ))
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(
            service
                .operation(&OperationId::new("retarget-balloon").unwrap())
                .unwrap()
                .update_vm_effect,
            Some(cellhv_core_types::UpdateVmEffect::BalloonTargetChanged)
        );
        assert_eq!(
            service
                .vm(&VmId::new("a").unwrap())
                .unwrap()
                .balloon
                .unwrap()
                .size_bytes,
            512
        );

        let mut detach = retarget.clone();
        detach.resource_version = version(3);
        detach.balloon = None;
        let error = service
            .submit(submission(
                MutationCommand::UpdateVm { definition: detach },
                "detach-balloon",
                "detach-balloon",
                2,
            ))
            .unwrap_err();
        assert!(
            matches!(error, OperationServiceError::Invalid(ref m) if m.contains("virtio-balloon")),
            "unexpected detach error: {error:?}"
        );

        let mut flip_feature = retarget.clone();
        flip_feature.resource_version = version(3);
        flip_feature.balloon.as_mut().unwrap().deflate_on_oom = false;
        let error = service
            .submit(submission(
                MutationCommand::UpdateVm {
                    definition: flip_feature,
                },
                "feature-balloon",
                "feature-balloon",
                2,
            ))
            .unwrap_err();
        assert!(
            matches!(error, OperationServiceError::Invalid(ref m) if m.contains("virtio-balloon")),
            "unexpected feature error: {error:?}"
        );

        let mut combined = retarget;
        combined.resource_version = version(3);
        combined.compute = ComputeSpec::new(4, 2048).unwrap();
        combined.balloon.as_mut().unwrap().size_bytes = 1024;
        let error = service
            .submit(submission(
                MutationCommand::UpdateVm {
                    definition: combined,
                },
                "combined-balloon",
                "combined-balloon",
                2,
            ))
            .unwrap_err();
        assert!(
            matches!(error, OperationServiceError::Invalid(ref m) if m.contains("compute and balloon")),
            "unexpected combined error: {error:?}"
        );
    }

    fn hugepage_test_now_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    }

    fn hugepage_test_snapshot(
        default_size: u64,
        pools: Vec<(u64, u64, u64)>,
    ) -> HugePageHostSnapshot {
        HugePageHostSnapshot::ok(
            default_size,
            hugepage_test_now_ms(),
            pools
                .into_iter()
                .map(
                    |(page_size_bytes, total_pages, free_pages)| HugePagePoolSnapshot {
                        page_size_bytes,
                        total_pages,
                        free_pages,
                        reserved_pages: 0,
                        surplus_pages: 0,
                    },
                )
                .collect(),
        )
    }

    fn hugepage_vm(id: &str, memory_bytes: u64) -> VmDefinition {
        use cellhv_core_types::HypervisorTuning;
        let mut definition = vm(id);
        definition.compute = ComputeSpec::new(2, memory_bytes).unwrap();
        definition.hypervisor_tuning = Some(HypervisorTuning {
            memory_hugepages: Some(true),
            memory_hugepage_size_bytes: Some(2_097_152),
            ..HypervisorTuning::default()
        });
        definition
    }

    #[test]
    fn hugepage_refusal_codes_map_to_typed_operation_refusals() {
        for (code, reason) in [
            ("HUGE_PAGE_INVENTORY_UNAVAILABLE", "host probe unavailable"),
            ("HUGE_PAGE_SIZE_UNSUPPORTED", "host hstate missing"),
            ("HUGE_PAGE_CAPACITY_EXHAUSTED", "reserved > total"),
            (
                "HUGE_PAGE_UPDATE_REQUIRES_STOPPED",
                "observed state Running",
            ),
            ("MIGRATION_HUGE_PAGE_UNSUPPORTED", "same-node transfer"),
            (
                "MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE",
                "freshness missing",
            ),
            ("MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED", "destination full"),
            (
                "MIGRATION_HUGE_PAGE_POLICY_MISMATCH",
                "source 2MiB dest 1GiB",
            ),
        ] {
            let mapped =
                map_migration_store_error(StoreError::InvalidDomain(format!("{code}: {reason}")));
            match mapped {
                OperationServiceError::Refused {
                    code: mapped_code,
                    reason: mapped_reason,
                } => {
                    assert_eq!(mapped_code, code);
                    assert_eq!(mapped_reason, reason);
                }
                other => panic!("{code} did not map to typed refusal: {other:?}"),
            }
        }
    }

    #[test]
    fn hugepage_probe_absence_stale_and_capacity_refuse_before_journaling() {
        let (_dir, _path, mut service) = service();
        assert!(!service.has_hugepage_probe_provider());
        let definition = hugepage_vm("vm-hp-probe", 16 * 1024 * 1024);

        // Absent provider: effective hugepages create is refused inventory
        // unavailable before any journal row.
        let error = service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: definition.clone(),
                },
                "op-hp-no-provider",
                "key-hp-no-provider",
                1,
            ))
            .unwrap_err();
        assert!(
            matches!(error, OperationServiceError::Refused { ref code, .. } if code == "HUGE_PAGE_INVENTORY_UNAVAILABLE"),
            "{error:?}"
        );
        assert!(service.store.list_operations(10).unwrap().is_empty());

        // Partial probe is non-OK and refuses the same way.
        let mut partial = hugepage_test_snapshot(2_097_152, vec![(2_097_152, 16, 16)]);
        partial.status = HugePageProbeStatus::Partial;
        partial.detail = Some("degraded".into());
        service.set_hugepage_probe_provider(Arc::new(move || partial.clone()));
        let error = service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: definition.clone(),
                },
                "op-hp-partial",
                "key-hp-partial",
                1,
            ))
            .unwrap_err();
        assert!(
            matches!(error, OperationServiceError::Refused { ref code, .. } if code == "HUGE_PAGE_INVENTORY_UNAVAILABLE"),
            "{error:?}"
        );
        assert!(service.store.list_operations(10).unwrap().is_empty());

        // Missing requested pool refuses size unsupported.
        service.set_hugepage_probe_provider(Arc::new(|| {
            hugepage_test_snapshot(2_097_152, vec![(1_073_741_824, 4, 4)])
        }));
        let error = service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: definition.clone(),
                },
                "op-hp-no-pool",
                "key-hp-no-pool",
                1,
            ))
            .unwrap_err();
        assert!(
            matches!(error, OperationServiceError::Refused { ref code, .. } if code == "HUGE_PAGE_SIZE_UNSUPPORTED"),
            "{error:?}"
        );
        assert!(service.store.list_operations(10).unwrap().is_empty());

        // Insufficient capacity refuses and writes nothing.
        service.set_hugepage_probe_provider(Arc::new(|| {
            hugepage_test_snapshot(2_097_152, vec![(2_097_152, 4, 4)])
        }));
        let error = service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: definition.clone(),
                },
                "op-hp-capacity",
                "key-hp-capacity",
                1,
            ))
            .unwrap_err();
        assert!(
            matches!(error, OperationServiceError::Refused { ref code, .. } if code == "HUGE_PAGE_CAPACITY_EXHAUSTED"),
            "{error:?}"
        );
        assert!(service.store.list_operations(10).unwrap().is_empty());

        // Fresh OK probe admits.
        service.set_hugepage_probe_provider(Arc::new(|| {
            hugepage_test_snapshot(2_097_152, vec![(2_097_152, 16, 16)])
        }));
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: definition.clone(),
                },
                "op-hp-ok",
                "key-hp-ok",
                1,
            ))
            .unwrap();
        assert_eq!(service.store.list_operations(10).unwrap().len(), 1);
        // Idempotent replay does not call the provider or add reservation.
        let replay = service
            .submit(submission(
                MutationCommand::CreateVm { definition },
                "op-hp-ok",
                "key-hp-ok",
                1,
            ))
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
    }

    #[test]
    fn hugepage_update_requires_stopped_refuses_before_probe_and_journal() {
        use cellhv_core_types::HypervisorTuning;
        let (_dir, _path, mut service) = service();
        service.set_hugepage_probe_provider(Arc::new(|| {
            hugepage_test_snapshot(2_097_152, vec![(2_097_152, 16, 16)])
        }));
        let definition = hugepage_vm("vm-hp-update", 16 * 1024 * 1024);
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: definition.clone(),
                },
                "op-hp-update-create",
                "key-hp-update-create",
                1,
            ))
            .unwrap();
        // Observed state remains Unknown -> update pair must refuse typed
        // before provider or journaling.
        service.set_hugepage_probe_provider(Arc::new(|| -> HugePageHostSnapshot {
            panic!("live-VM refusal must happen before host probe");
        }));
        let mut desired = definition.clone();
        desired.resource_version = version(2);
        desired.hypervisor_tuning = Some(HypervisorTuning {
            memory_hugepages: Some(false),
            memory_hugepage_size_bytes: None,
            ..HypervisorTuning::default()
        });
        let error = service
            .submit(submission(
                MutationCommand::UpdateVm {
                    definition: desired,
                },
                "op-hp-update-refused",
                "key-hp-update-refused",
                1,
            ))
            .unwrap_err();
        assert!(
            matches!(error, OperationServiceError::Refused { ref code, .. } if code == "HUGE_PAGE_UPDATE_REQUIRES_STOPPED"),
            "{error:?}"
        );
        assert_eq!(service.store.list_operations(10).unwrap().len(), 1);
    }

    #[test]
    fn hugepage_parallel_start_probe_is_serialized_and_consumes_dynamic_free_pages() {
        let (_dir, _path, mut service) = service();
        let good = hugepage_test_snapshot(2_097_152, vec![(2_097_152, 16, 16)]);
        service.set_hugepage_probe_provider(Arc::new({
            let good = good.clone();
            move || good.clone()
        }));
        let vm_a = hugepage_vm("vm-hp-par-a", 16 * 1024 * 1024);
        let vm_b = hugepage_vm("vm-hp-par-b", 16 * 1024 * 1024);
        for (definition, id) in [(&vm_a, "a"), (&vm_b, "b")] {
            service
                .submit(submission(
                    MutationCommand::CreateVm {
                        definition: definition.clone(),
                    },
                    &format!("op-hp-par-create-{id}"),
                    &format!("key-hp-par-create-{id}"),
                    1,
                ))
                .unwrap();
        }
        // Mark both stopped and clear the create operations with terminal
        // outcomes so starts may be accepted.
        for (definition, id) in [(&vm_a, "a"), (&vm_b, "b")] {
            service
                .persist_observed_vm_state(&definition.id, ObservedPowerState::Stopped)
                .unwrap();
            let op_id = OperationId::new(format!("op-hp-par-create-{id}")).unwrap();
            let claimed = service
                .store
                .claim_operation(&op_id, "attempt-create")
                .unwrap();
            assert_eq!(
                claimed.disposition,
                cellhv_core_store::ClaimDisposition::Acquired
            );
            service
                .store
                .persist_terminal_operation(
                    &op_id,
                    "attempt-create",
                    OperationStatus::Succeeded,
                    Some(&serde_json::json!({"created":true})),
                    None,
                )
                .unwrap();
        }

        // First start observes free_pages=8, second observes free_pages=0:
        // only one VMM can consume the remaining free pages.
        let snapshots = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from([
            hugepage_test_snapshot(2_097_152, vec![(2_097_152, 16, 8)]),
            hugepage_test_snapshot(2_097_152, vec![(2_097_152, 16, 0)]),
        ])));
        let snapshots_for_probe = Arc::clone(&snapshots);
        service.set_hugepage_probe_provider(Arc::new(move || {
            snapshots_for_probe
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected extra hugepage probe")
        }));
        service
            .submit(submission(
                MutationCommand::StartVm {
                    vm_id: vm_a.id.clone(),
                },
                "op-hp-par-start-a",
                "key-hp-par-start-a",
                1,
            ))
            .unwrap();
        let error = service
            .submit(submission(
                MutationCommand::StartVm {
                    vm_id: vm_b.id.clone(),
                },
                "op-hp-par-start-b",
                "key-hp-par-start-b",
                1,
            ))
            .unwrap_err();
        assert!(
            matches!(error, OperationServiceError::Refused { ref code, .. } if code == "HUGE_PAGE_CAPACITY_EXHAUSTED"),
            "{error:?}"
        );
        assert!(snapshots.lock().unwrap().is_empty());
        assert!(service
            .store
            .operation(&OperationId::new("op-hp-par-start-b").unwrap())
            .is_err());
    }

    #[test]
    fn hugepage_materialization_revalidation_uses_fresh_probe_and_maps_capacity_refusal() {
        let (_dir, _path, mut service) = service();
        let total_ok = hugepage_test_snapshot(2_097_152, vec![(2_097_152, 16, 12)]);
        service.set_hugepage_probe_provider(Arc::new({
            let snapshot = total_ok.clone();
            move || snapshot.clone()
        }));
        let vm_a = hugepage_vm("vm-hp-mat-a", 16 * 1024 * 1024);
        let vm_b = hugepage_vm("vm-hp-mat-b", 16 * 1024 * 1024);
        for (definition, id) in [(&vm_a, "a"), (&vm_b, "b")] {
            service
                .submit(submission(
                    MutationCommand::CreateVm {
                        definition: definition.clone(),
                    },
                    &format!("op-hp-mat-create-{id}"),
                    &format!("key-hp-mat-create-{id}"),
                    1,
                ))
                .unwrap();
            service
                .persist_observed_vm_state(&definition.id, ObservedPowerState::Stopped)
                .unwrap();
        }
        // A fresh probe after the first VMM materializes reports free=4.
        let snapshots = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from([
            total_ok.clone(),
            hugepage_test_snapshot(2_097_152, vec![(2_097_152, 16, 4)]),
        ])));
        let snapshots_for_probe = Arc::clone(&snapshots);
        service.set_hugepage_probe_provider(Arc::new(move || {
            snapshots_for_probe
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected extra materialization probe")
        }));
        service
            .revalidate_hugepage_materialization(
                &vm_a.id,
                OperationKind::StartVm,
                HugePageMaterializationEvidence::RequiresFreePages,
            )
            .unwrap();
        let error = service
            .revalidate_hugepage_materialization(
                &vm_b.id,
                OperationKind::StartVm,
                HugePageMaterializationEvidence::RequiresFreePages,
            )
            .unwrap_err();
        assert!(
            matches!(error, OperationServiceError::Refused { ref code, .. } if code == "HUGE_PAGE_CAPACITY_EXHAUSTED"),
            "{error:?}"
        );
        assert!(snapshots.lock().unwrap().is_empty());

        // No probe provider fails closed as inventory unavailable.
        service.set_hugepage_probe_provider(Arc::new(|| -> HugePageHostSnapshot {
            panic!("no-provider test must not call a probe")
        }));
        let mut no_probe = service;
        no_probe.hugepage_probe = None;
        let error = no_probe
            .revalidate_hugepage_materialization(
                &vm_a.id,
                OperationKind::StartVm,
                HugePageMaterializationEvidence::RequiresFreePages,
            )
            .unwrap_err();
        assert!(
            matches!(error, OperationServiceError::Refused { ref code, .. } if code == "HUGE_PAGE_INVENTORY_UNAVAILABLE"),
            "{error:?}"
        );
    }

    #[test]
    fn hugepage_materialization_revalidation_uses_live_owner_evidence_not_stale_observed_state() {
        let (_dir, _path, mut service) = service();
        let total_ok = hugepage_test_snapshot(2_097_152, vec![(2_097_152, 16, 12)]);
        service.set_hugepage_probe_provider(Arc::new({
            let snapshot = total_ok.clone();
            move || snapshot.clone()
        }));
        let vm = hugepage_vm("vm-hp-mat-stale", 16 * 1024 * 1024);
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm.clone(),
                },
                "op-hp-mat-stale-create",
                "key-hp-mat-stale-create",
                1,
            ))
            .unwrap();
        let consumed = hugepage_test_snapshot(2_097_152, vec![(2_097_152, 16, 4)]);
        service.set_hugepage_probe_provider(Arc::new({
            let snapshot = consumed;
            move || snapshot.clone()
        }));

        for (observed, operation_kind) in [
            (ObservedPowerState::Running, OperationKind::StartVm),
            (ObservedPowerState::Paused, OperationKind::ResumeVm),
            (ObservedPowerState::Running, OperationKind::RebootVm),
        ] {
            service.persist_observed_vm_state(&vm.id, observed).unwrap();
            let error = service
                .revalidate_hugepage_materialization(
                    &vm.id,
                    operation_kind,
                    HugePageMaterializationEvidence::RequiresFreePages,
                )
                .unwrap_err();
            assert!(
                matches!(error, OperationServiceError::Refused { ref code, .. } if code == "HUGE_PAGE_CAPACITY_EXHAUSTED"),
                "{observed:?}/{operation_kind:?}: {error:?}"
            );
            service
                .revalidate_hugepage_materialization(
                    &vm.id,
                    operation_kind,
                    HugePageMaterializationEvidence::ProvenLiveVmmOwner,
                )
                .unwrap_or_else(|error| {
                    panic!("{observed:?}/{operation_kind:?} live owner: {error:?}")
                });
        }
        service
            .persist_observed_vm_state(&vm.id, ObservedPowerState::Paused)
            .unwrap();
        for operation_kind in [
            OperationKind::CreateVm,
            OperationKind::RestoreSnapshot,
            OperationKind::MigrateVm,
        ] {
            let error = service
                .revalidate_hugepage_materialization(
                    &vm.id,
                    operation_kind,
                    HugePageMaterializationEvidence::ProvenLiveVmmOwner,
                )
                .unwrap_err();
            assert!(
                matches!(error, OperationServiceError::Refused { ref code, .. } if code == "HUGE_PAGE_CAPACITY_EXHAUSTED"),
                "{operation_kind:?}: {error:?}"
            );
        }
    }

    fn media_ref(id: &str, path: &str) -> cellhv_core_types::IsoMediaAttachmentRef {
        cellhv_core_types::IsoMediaAttachmentRef {
            attachment_id: id.to_string(),
            source_path: path.to_string(),
        }
    }

    fn firmware_vm(id: &str) -> VmDefinition {
        let mut definition = vm(id);
        definition.boot.firmware = Some("fw-ref".to_string());
        definition
    }

    fn seed_stopped_vm(
        service: &mut OperationService,
        definition: VmDefinition,
        suffix: &str,
    ) -> VmId {
        let vm_id = definition.id.clone();
        service
            .submit(submission(
                MutationCommand::CreateVm { definition },
                &format!("create-media-{suffix}"),
                &format!("key-create-media-{suffix}"),
                1,
            ))
            .unwrap();
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Stopped)
            .unwrap();
        vm_id
    }

    #[test]
    fn iso_media_attach_is_stopped_only_replays_and_rejects_cross_kind_collisions() {
        let (_dir, _path, mut service) = service();
        let vm_id = seed_stopped_vm(&mut service, firmware_vm("vm-media-ops"), "base");

        // Unknown observed state refuses before journaling or persistence.
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Unknown)
            .unwrap();
        let unobserved = service
            .submit(submission(
                MutationCommand::AttachIsoMedia {
                    vm_id: vm_id.clone(),
                    attachment: media_ref("media-a", "/var/lib/chv/media/a.iso"),
                },
                "op-media-unobserved",
                "key-media-unobserved",
                1,
            ))
            .unwrap_err();
        assert!(
            matches!(unobserved, OperationServiceError::Refused { ref code, .. } if code == "ISO_MEDIA_VM_STATE_UNOBSERVED"),
            "{unobserved:?}"
        );
        assert!(service
            .operation(&OperationId::new("op-media-unobserved").unwrap())
            .is_err());
        assert!(service.store.get_vm(&vm_id).unwrap().media.is_empty());

        // Running observed state is refused and leaves the definition untouched.
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Running)
            .unwrap();
        let running = service
            .submit(submission(
                MutationCommand::AttachIsoMedia {
                    vm_id: vm_id.clone(),
                    attachment: media_ref("media-a", "/var/lib/chv/media/a.iso"),
                },
                "op-media-running",
                "key-media-running",
                1,
            ))
            .unwrap_err();
        assert!(
            matches!(running, OperationServiceError::Refused { ref code, .. } if code == "ISO_MEDIA_VM_NOT_STOPPED"),
            "{running:?}"
        );
        assert!(service
            .operation(&OperationId::new("op-media-running").unwrap())
            .is_err());
        assert!(service.store.get_vm(&vm_id).unwrap().media.is_empty());

        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Stopped)
            .unwrap();
        let attach = MutationCommand::AttachIsoMedia {
            vm_id: vm_id.clone(),
            attachment: media_ref("media-a", "/var/lib/chv/media/a.iso"),
        };
        let accepted = service
            .submit(submission(
                attach.clone(),
                "op-media-attach",
                "key-media-attach",
                1,
            ))
            .unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.operation.kind, OperationKind::AttachIsoMedia);
        assert_eq!(
            accepted.operation.subject,
            OperationSubject::Vm(vm_id.clone())
        );
        let after = service.store.get_vm(&vm_id).unwrap();
        assert_eq!(
            after.media,
            vec![media_ref("media-a", "/var/lib/chv/media/a.iso")]
        );
        assert_eq!(after.resource_version.get(), 2);

        let replay = service
            .submit(submission(
                attach,
                "op-media-attach-replay",
                "key-media-attach",
                1,
            ))
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id.as_str(), "op-media-attach");
        assert_eq!(service.store.get_vm(&vm_id).unwrap().media.len(), 1);

        let conflict = service
            .submit(submission(
                MutationCommand::AttachIsoMedia {
                    vm_id: vm_id.clone(),
                    attachment: media_ref("media-a", "/var/lib/chv/media/b.iso"),
                },
                "op-media-conflict",
                "key-media-attach",
                1,
            ))
            .unwrap_err();
        assert!(
            matches!(
                conflict,
                OperationServiceError::Store(
                    cellhv_core_store::StoreError::IdempotencyConflict { .. }
                )
            ),
            "{conflict:?}"
        );

        // Same id with a different payload on a new key is refused; cross-kind
        // collision is refused as well.
        let mismatch = service
            .submit(submission(
                MutationCommand::AttachIsoMedia {
                    vm_id: vm_id.clone(),
                    attachment: media_ref("media-a", "/var/lib/chv/media/b.iso"),
                },
                "op-media-mismatch",
                "key-media-mismatch",
                2,
            ))
            .unwrap_err();
        assert!(
            matches!(mismatch, OperationServiceError::Invalid(_)),
            "{mismatch:?}"
        );
        assert!(service
            .operation(&OperationId::new("op-media-mismatch").unwrap())
            .is_err());

        let mut with_storage = service.store.get_vm(&vm_id).unwrap();
        with_storage
            .storage
            .push(cellhv_core_types::StorageAttachmentRef {
                attachment_id: "disk-0".to_string(),
                storage_ref: "vol-1".to_string(),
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
                qos: None,
            });
        service
            .submit(submission(
                MutationCommand::AttachVolume {
                    vm_id: vm_id.clone(),
                    attachment: with_storage.storage[0].clone(),
                    online: false,
                },
                "op-media-storage",
                "key-media-storage",
                2,
            ))
            .unwrap();
        let collision = service
            .submit(submission(
                MutationCommand::AttachIsoMedia {
                    vm_id: vm_id.clone(),
                    attachment: media_ref("disk-0", "/var/lib/chv/media/c.iso"),
                },
                "op-media-collision",
                "key-media-collision",
                3,
            ))
            .unwrap_err();
        assert!(
            matches!(collision, OperationServiceError::Invalid(_)),
            "{collision:?}"
        );
        assert!(service
            .operation(&OperationId::new("op-media-collision").unwrap())
            .is_err());
    }

    #[test]
    fn iso_media_detach_refuses_boot_order_reference_and_preserves_other_media() {
        let (_dir, _path, mut service) = service();
        let vm_id = seed_stopped_vm(&mut service, firmware_vm("vm-media-detach"), "detach");
        service
            .submit(submission(
                MutationCommand::AttachIsoMedia {
                    vm_id: vm_id.clone(),
                    attachment: media_ref("media-a", "/var/lib/chv/media/a.iso"),
                },
                "op-detach-attach-a",
                "key-detach-attach-a",
                1,
            ))
            .unwrap();
        service
            .submit(submission(
                MutationCommand::UpdateBootOrder {
                    vm_id: vm_id.clone(),
                    ordered_attachment_ids: vec!["media-a".to_string()],
                },
                "op-detach-boot-order",
                "key-detach-boot-order",
                2,
            ))
            .unwrap();
        let refused = service
            .submit(submission(
                MutationCommand::DetachIsoMedia {
                    vm_id: vm_id.clone(),
                    attachment_id: "media-a".to_string(),
                },
                "op-detach-refused",
                "key-detach-refused",
                3,
            ))
            .unwrap_err();
        assert!(
            matches!(refused, OperationServiceError::Refused { ref code, .. } if code == "ISO_MEDIA_DETACH_REFERENCED_BY_BOOT_ORDER"),
            "{refused:?}"
        );
        assert!(service
            .operation(&OperationId::new("op-detach-refused").unwrap())
            .is_err());
        assert_eq!(service.store.get_vm(&vm_id).unwrap().media.len(), 1);

        service
            .submit(submission(
                MutationCommand::UpdateBootOrder {
                    vm_id: vm_id.clone(),
                    ordered_attachment_ids: vec![],
                },
                "op-detach-clear-order",
                "key-detach-clear-order",
                3,
            ))
            .unwrap();
        let detached = service
            .submit(submission(
                MutationCommand::DetachIsoMedia {
                    vm_id: vm_id.clone(),
                    attachment_id: "media-a".to_string(),
                },
                "op-detach-accept",
                "key-detach-accept",
                4,
            ))
            .unwrap();
        assert_eq!(detached.disposition, Acceptance::Accepted);
        assert_eq!(detached.operation.kind, OperationKind::DetachIsoMedia);
        let after = service.store.get_vm(&vm_id).unwrap();
        assert!(after.media.is_empty());
        assert!(after.boot_order.is_empty());
        assert_eq!(after.resource_version.get(), 5);

        // Shared Core/CP/BFF contract for detaching a non-existent ISO media
        // attachment: a fresh operation is rejected typed Invalid before
        // journaling and does not advance the desired version.
        let missing = service
            .submit(submission(
                MutationCommand::DetachIsoMedia {
                    vm_id: vm_id.clone(),
                    attachment_id: "media-missing".to_string(),
                },
                "op-detach-missing",
                "key-detach-missing",
                5,
            ))
            .unwrap_err();
        assert!(
            matches!(missing, OperationServiceError::Invalid(ref message) if message.contains("not attached")),
            "{missing:?}"
        );
        assert!(service
            .operation(&OperationId::new("op-detach-missing").unwrap())
            .is_err());
        let refused = service.store.get_vm(&vm_id).unwrap();
        assert_eq!(refused.resource_version.get(), 5);
        assert!(refused.media.is_empty());

        // Exact idempotency replay of the earlier successful detach remains
        // accepted even though the desired attachment is already gone.
        let replay = service
            .submit(submission(
                MutationCommand::DetachIsoMedia {
                    vm_id: vm_id.clone(),
                    attachment_id: "media-a".to_string(),
                },
                "op-detach-accept-replay",
                "key-detach-accept",
                4,
            ))
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id.as_str(), "op-detach-accept");
        assert_eq!(
            service.store.get_vm(&vm_id).unwrap().resource_version.get(),
            5
        );
    }

    #[test]
    fn storage_detach_refuses_boot_order_reference_before_version_advance() {
        let (_dir, _path, mut service) = service();
        let mut definition = firmware_vm("vm-storage-detach-ref");
        definition.storage = vec![serde_json::from_value(serde_json::json!({
            "attachment_id": "disk-0",
            "storage_ref": "volume-1",
            "read_only": false,
        }))
        .unwrap()];
        let vm_id = seed_stopped_vm(&mut service, definition, "storage-detach-ref");
        service
            .submit(submission(
                MutationCommand::UpdateBootOrder {
                    vm_id: vm_id.clone(),
                    ordered_attachment_ids: vec!["disk-0".to_string()],
                },
                "op-storage-detach-boot-order",
                "key-storage-detach-boot-order",
                1,
            ))
            .unwrap();
        let before = service.store.get_vm(&vm_id).unwrap();
        assert_eq!(before.resource_version.get(), 2);

        // Both the explicit attachment id and a storage_ref that resolves to
        // the boot-referenced attachment must refuse before journaling or
        // advancing the desired version.
        for (label, attachment_id, storage_ref) in [
            ("explicit-id", "disk-0", "volume-other"),
            ("resolved-reference", "disk-other", "volume-1"),
        ] {
            let operation = format!("op-storage-detach-ref-{label}");
            let error = service
                .submit(submission(
                    MutationCommand::DetachVolume {
                        vm_id: vm_id.clone(),
                        attachment_id: attachment_id.to_string(),
                        storage_ref: storage_ref.to_string(),
                    },
                    &operation,
                    &format!("key-storage-detach-ref-{label}"),
                    2,
                ))
                .unwrap_err();
            assert!(
                matches!(
                    error,
                    OperationServiceError::Refused { ref code, .. }
                        if code == "STORAGE_DETACH_REFERENCED_BY_BOOT_ORDER"
                ),
                "{label}: {error:?}"
            );
            assert!(service
                .operation(&OperationId::new(operation).unwrap())
                .is_err());
            assert_eq!(service.store.get_vm(&vm_id).unwrap(), before);
        }

        service
            .submit(submission(
                MutationCommand::UpdateBootOrder {
                    vm_id: vm_id.clone(),
                    ordered_attachment_ids: Vec::new(),
                },
                "op-storage-detach-clear-order",
                "key-storage-detach-clear-order",
                2,
            ))
            .unwrap();
        assert_eq!(
            service.store.get_vm(&vm_id).unwrap().resource_version.get(),
            3
        );
        service
            .submit(submission(
                MutationCommand::DetachVolume {
                    vm_id: vm_id.clone(),
                    attachment_id: "disk-0".to_string(),
                    storage_ref: "volume-1".to_string(),
                },
                "op-storage-detach-accept",
                "key-storage-detach-accept",
                3,
            ))
            .unwrap();
        let after = service.store.get_vm(&vm_id).unwrap();
        assert!(after.storage.is_empty());
        assert_eq!(after.resource_version.get(), 4);
    }

    #[test]
    fn boot_order_requires_firmware_stopped_and_only_storage_or_media_refs() {
        let (_dir, _path, mut service) = service();
        let vm_id = seed_stopped_vm(&mut service, firmware_vm("vm-boot-order"), "order");
        // Unknown/missing/network ids are rejected before journaling.
        for (label, ids) in [
            ("unknown", vec!["missing".to_string()]),
            ("unsafe", vec!["../x".to_string()]),
            (
                "duplicate",
                vec!["media-a".to_string(), "media-a".to_string()],
            ),
        ] {
            let error = service
                .submit(submission(
                    MutationCommand::UpdateBootOrder {
                        vm_id: vm_id.clone(),
                        ordered_attachment_ids: ids,
                    },
                    &format!("op-order-{label}"),
                    &format!("key-order-{label}"),
                    1,
                ))
                .unwrap_err();
            assert!(
                matches!(error, OperationServiceError::Invalid(_)),
                "{label}: {error:?}"
            );
            assert!(service
                .operation(&OperationId::new(format!("op-order-{label}")).unwrap())
                .is_err());
        }
        service
            .submit(submission(
                MutationCommand::AttachIsoMedia {
                    vm_id: vm_id.clone(),
                    attachment: media_ref("media-a", "/var/lib/chv/media/a.iso"),
                },
                "op-order-media",
                "key-order-media",
                1,
            ))
            .unwrap();
        // Valid order with media id succeeds when stopped and firmware booted.
        let accepted = service
            .submit(submission(
                MutationCommand::UpdateBootOrder {
                    vm_id: vm_id.clone(),
                    ordered_attachment_ids: vec!["media-a".to_string()],
                },
                "op-order-accept",
                "key-order-accept",
                2,
            ))
            .unwrap();
        assert_eq!(accepted.operation.kind, OperationKind::UpdateBootOrder);
        let stored = service.store.get_vm(&vm_id).unwrap();
        assert_eq!(stored.boot_order, vec!["media-a".to_string()]);
        let replay = service
            .submit(submission(
                MutationCommand::UpdateBootOrder {
                    vm_id: vm_id.clone(),
                    ordered_attachment_ids: vec!["media-a".to_string()],
                },
                "op-order-accept-replay",
                "key-order-accept",
                2,
            ))
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);

        // Running VM refuses boot-order edits.
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Running)
            .unwrap();
        let running = service
            .submit(submission(
                MutationCommand::UpdateBootOrder {
                    vm_id: vm_id.clone(),
                    ordered_attachment_ids: vec![],
                },
                "op-order-running",
                "key-order-running",
                3,
            ))
            .unwrap_err();
        assert!(
            matches!(running, OperationServiceError::Refused { ref code, .. } if code == "BOOT_ORDER_VM_NOT_STOPPED"),
            "{running:?}"
        );
        assert!(service
            .operation(&OperationId::new("op-order-running").unwrap())
            .is_err());

        // Direct-kernel VM refuses non-empty boot order, but empty clearing
        // remains allowed.
        let direct_id = seed_stopped_vm(&mut service, vm("vm-boot-order-direct"), "order-direct");
        let direct = service
            .submit(submission(
                MutationCommand::UpdateBootOrder {
                    vm_id: direct_id.clone(),
                    ordered_attachment_ids: vec!["media-a".to_string()],
                },
                "op-order-direct",
                "key-order-direct",
                1,
            ))
            .unwrap_err();
        assert!(
            matches!(direct, OperationServiceError::Refused { ref code, .. } if code == "BOOT_ORDER_DIRECT_KERNEL_UNSUPPORTED"),
            "{direct:?}"
        );
        assert!(service
            .operation(&OperationId::new("op-order-direct").unwrap())
            .is_err());
        service
            .submit(submission(
                MutationCommand::UpdateBootOrder {
                    vm_id: direct_id.clone(),
                    ordered_attachment_ids: vec![],
                },
                "op-order-direct-empty",
                "key-order-direct-empty",
                1,
            ))
            .unwrap();
    }

    fn reserved_compute(
        vcpus: u32,
        memory_bytes: u64,
        max_vcpus: Option<u32>,
        max_memory_bytes: Option<u64>,
    ) -> ComputeSpec {
        ComputeSpec::new_with_reservation(
            vcpus,
            memory_bytes,
            None,
            None,
            max_vcpus,
            max_memory_bytes,
            max_memory_bytes.map(|_| cellhv_core_types::MemoryHotplugMethod::Acpi),
        )
        .unwrap()
    }

    fn raw_reserved_compute(
        vcpus: u32,
        memory_bytes: u64,
        max_vcpus: Option<u32>,
        max_memory_bytes: Option<u64>,
    ) -> ComputeSpec {
        ComputeSpec {
            vcpus,
            memory_bytes,
            topology: None,
            core_scheduling: None,
            max_vcpus,
            max_memory_bytes,
            memory_hotplug_method: max_memory_bytes
                .map(|_| cellhv_core_types::MemoryHotplugMethod::Acpi),
        }
    }

    #[test]
    fn create_with_compute_reservation_round_trips_reopens_and_fails_closed_without_support() {
        let (_dir, path, mut service) = service();
        let mut definition = vm("reserved");
        definition.compute = reserved_compute(2, 1024, Some(8), Some(4096));

        // Default support is false: refusal happens before journaling and
        // leaves no VM, operation, migration, or event side effect.
        let refused = service
            .submit(submission(
                MutationCommand::CreateVm { definition },
                "create-reserved-refused",
                "create-reserved-refused",
                1,
            ))
            .unwrap_err();
        assert!(
            matches!(
                refused,
                OperationServiceError::Refused { ref code, .. }
                    if code == cellhv_core_types::COMPUTE_RESERVATION_SUPPORT_UNPROVEN
            ),
            "{refused:?}"
        );
        assert!(service.vms().unwrap().is_empty());
        assert!(service.operations().unwrap().is_empty());
        assert!(service.events_after(0, 1000).unwrap().is_empty());
        assert!(service
            .operation(&OperationId::new("create-reserved-refused").unwrap())
            .is_err());

        service.set_compute_reservation_support(true);
        assert!(service.compute_reservation_support());
        let mut definition = vm("reserved");
        definition.compute = reserved_compute(2, 1024, Some(8), Some(4096));
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: definition.clone(),
                },
                "create-reserved",
                "create-reserved",
                1,
            ))
            .unwrap();
        let stored = service.vm(&definition.id).unwrap();
        assert_eq!(stored.compute, definition.compute);
        assert_eq!(stored.compute.max_vcpus, Some(8));
        assert_eq!(stored.compute.max_memory_bytes, Some(4096));
        assert_eq!(
            stored.compute.memory_hotplug_method,
            Some(cellhv_core_types::MemoryHotplugMethod::Acpi)
        );

        // Reopen the durable store: the definition round-trips verbatim.
        drop(service);
        let mut reopened = OperationService::open_existing(&path).unwrap();
        assert_eq!(
            reopened.vm(&definition.id).unwrap().compute,
            definition.compute
        );

        // Pre-B4.1 unreserved definitions retain historical absent fields and
        // read back unreserved.
        let mut legacy = vm("legacy");
        legacy.compute = ComputeSpec::new(2, 1024).unwrap();
        let encoded = serde_json::to_value(&legacy.compute).unwrap();
        assert!(encoded.get("max_vcpus").is_none());
        assert!(encoded.get("max_memory_bytes").is_none());
        assert!(encoded.get("memory_hotplug_method").is_none());
        reopened
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: legacy.clone(),
                },
                "create-legacy",
                "create-legacy",
                1,
            ))
            .unwrap();
        let stored_legacy = reopened.vm(&legacy.id).unwrap();
        assert!(!stored_legacy.compute.has_reservation());
        assert_eq!(stored_legacy.compute.max_vcpus, None);
        assert_eq!(stored_legacy.compute.max_memory_bytes, None);
        assert_eq!(stored_legacy.compute.memory_hotplug_method, None);
    }

    #[test]
    fn update_vm_rejects_reservation_changes_and_enforces_immutable_ceilings() {
        let (_dir, _path, mut service) = service();
        service.set_compute_reservation_support(true);
        let mut definition = vm("reserved-update");
        definition.compute = reserved_compute(2, 1024, Some(8), Some(4096));
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: definition.clone(),
                },
                "create-reserved-update",
                "create-reserved-update",
                1,
            ))
            .unwrap();
        let current = service.vm(&definition.id).unwrap();
        let ops_before = service.operations().unwrap().len();
        let events_before = service.events_after(0, 1000).unwrap().len();

        // Reservation fields are immutable on UpdateVm and refused before
        // journaling.
        for (label, compute) in [
            (
                "change-max-vcpus",
                reserved_compute(2, 1024, Some(16), Some(4096)),
            ),
            (
                "change-max-memory",
                reserved_compute(2, 1024, Some(8), Some(8192)),
            ),
            ("drop-reservation", ComputeSpec::new(2, 1024).unwrap()),
        ] {
            let mut changed = current.clone();
            changed.resource_version = version(2);
            changed.compute = compute;
            let error = service
                .submit(submission(
                    MutationCommand::UpdateVm {
                        definition: changed,
                    },
                    &format!("update-{label}"),
                    &format!("update-{label}"),
                    1,
                ))
                .unwrap_err();
            assert!(
                matches!(error, OperationServiceError::Invalid(ref message) if message.contains("immutable compute reservation")),
                "{label}: {error:?}"
            );
            assert!(service
                .operation(&OperationId::new(format!("update-{label}")).unwrap())
                .is_err());
        }
        assert_eq!(service.operations().unwrap().len(), ops_before);
        assert_eq!(service.events_after(0, 1000).unwrap().len(), events_before);
        assert_eq!(service.vm(&definition.id).unwrap(), current);

        // A stopped update inside the immutable ceilings is accepted and
        // keeps the reservation fields intact.
        let mut within = current.clone();
        within.resource_version = version(2);
        within.compute = reserved_compute(4, 2048, Some(8), Some(4096));
        service
            .submit(submission(
                MutationCommand::UpdateVm {
                    definition: within.clone(),
                },
                "update-within-ceiling",
                "update-within-ceiling",
                1,
            ))
            .unwrap();
        let updated = service.vm(&definition.id).unwrap();
        assert_eq!(updated.compute.vcpus, 4);
        assert_eq!(updated.compute.memory_bytes, 2048);
        assert_eq!(updated.compute.max_vcpus, Some(8));
        assert_eq!(updated.compute.max_memory_bytes, Some(4096));

        // Over/at-ceiling current values are rejected before journaling. The
        // canonical model currently requires positive headroom, so these
        // malformed states are constructed raw and must still fail closed.
        for (label, compute) in [
            (
                "over-vcpu-ceiling",
                raw_reserved_compute(9, 2048, Some(8), Some(4096)),
            ),
            (
                "over-memory-ceiling",
                raw_reserved_compute(4, 8192, Some(8), Some(4096)),
            ),
            (
                "at-vcpu-ceiling",
                raw_reserved_compute(8, 2048, Some(8), Some(4096)),
            ),
            (
                "at-memory-ceiling",
                raw_reserved_compute(4, 4096, Some(8), Some(4096)),
            ),
        ] {
            let mut over = updated.clone();
            over.resource_version = version(3);
            over.compute = compute;
            let error = service
                .submit(submission(
                    MutationCommand::UpdateVm { definition: over },
                    &format!("update-{label}"),
                    &format!("update-{label}"),
                    2,
                ))
                .unwrap_err();
            assert!(
                matches!(error, OperationServiceError::Invalid(_)),
                "{label}: {error:?}"
            );
            assert!(service
                .operation(&OperationId::new(format!("update-{label}")).unwrap())
                .is_err());
        }
        assert_eq!(service.vm(&definition.id).unwrap(), updated);

        // A stale expected version remains a typed stale-version failure and
        // journals nothing.
        let mut stale = updated.clone();
        stale.resource_version = version(2);
        stale.display_name = Some("stale".to_owned());
        let error = service
            .submit(submission(
                MutationCommand::UpdateVm { definition: stale },
                "update-stale-reserved",
                "update-stale-reserved",
                1,
            ))
            .unwrap_err();
        assert!(matches!(
            error,
            OperationServiceError::Store(StoreError::StaleVersion { .. })
        ));
        assert!(service
            .operation(&OperationId::new("update-stale-reserved").unwrap())
            .is_err());
    }

    #[test]
    fn b4_2_live_compute_admission_gate_reservation_and_unresolved_refusals() {
        let (_dir, _path, mut service) = service();
        service.set_compute_reservation_support(true);
        let reserved_id = VmId::new("live-admission").unwrap();
        let mut definition = vm("live-admission");
        definition.compute = reserved_compute(2, 1024, Some(8), Some(4096));
        service
            .submit(submission(
                MutationCommand::CreateVm { definition },
                "create-live-admission",
                "create-live-admission",
                1,
            ))
            .unwrap();
        service
            .persist_observed_vm_state(&reserved_id, ObservedPowerState::Running)
            .unwrap();
        service
            .submit(submission(
                MutationCommand::StartVm {
                    vm_id: reserved_id.clone(),
                },
                "start-live-admission",
                "start-live-admission",
                1,
            ))
            .unwrap();
        let current = service.vm(&reserved_id).unwrap();
        let current_version = current.resource_version.get();

        // 1. Default-off live gate refuses a running reserved compute growth
        //    before journaling or side effects.
        let mut growth = current.clone();
        growth.resource_version = version(current_version + 1);
        growth.compute = reserved_compute(4, 2048, Some(8), Some(4096));
        let ops_before = service.operations().unwrap().len();
        let events_before = service.events_after(0, 1000).unwrap().len();
        let refused = service
            .submit(submission(
                MutationCommand::UpdateVm {
                    definition: growth.clone(),
                },
                "update-live-gated",
                "update-live-gated",
                current_version,
            ))
            .unwrap_err();
        assert!(
            matches!(
                refused,
                OperationServiceError::Refused { ref code, .. }
                    if code == cellhv_core_types::LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN
            ),
            "{refused:?}"
        );
        assert_eq!(service.operations().unwrap().len(), ops_before);
        assert_eq!(service.events_after(0, 1000).unwrap().len(), events_before);
        assert_eq!(service.vm(&reserved_id).unwrap(), current);
        assert!(service
            .operation(&OperationId::new("update-live-gated").unwrap())
            .is_err());

        // 2. Enabling the internal gate admits valid growth within the
        //    immutable reservation and preserves reservation fields.
        service.set_live_compute_update_support(true);
        assert!(service.live_compute_update_support());

        // Shrink is refused typed before journaling.
        let mut shrink = current.clone();
        shrink.resource_version = version(current_version + 1);
        shrink.compute = reserved_compute(1, 2048, Some(8), Some(4096));
        let refused = service
            .submit(submission(
                MutationCommand::UpdateVm { definition: shrink },
                "update-live-shrink",
                "update-live-shrink",
                current_version,
            ))
            .unwrap_err();
        assert!(
            matches!(
                refused,
                OperationServiceError::Refused { ref code, .. }
                    if code == cellhv_core_types::LIVE_COMPUTE_UPDATE_SHRINK_UNSUPPORTED
            ),
            "{refused:?}"
        );
        // At-ceiling target (no strict positive headroom) is refused typed.
        let mut at_ceiling = current.clone();
        at_ceiling.resource_version = version(current_version + 1);
        at_ceiling.compute = raw_reserved_compute(8, 2048, Some(8), Some(4096));
        let refused = service
            .submit(submission(
                MutationCommand::UpdateVm {
                    definition: at_ceiling,
                },
                "update-live-ceiling",
                "update-live-ceiling",
                current_version,
            ))
            .unwrap_err();
        assert!(
            matches!(
                refused,
                OperationServiceError::Refused { ref code, .. }
                    if code == cellhv_core_types::LIVE_COMPUTE_UPDATE_OUT_OF_RESERVATION
            ),
            "{refused:?}"
        );
        // Virtio-mem target is refused typed even when reservation-equal.
        let mut virtio = current.clone();
        virtio.resource_version = version(current_version + 1);
        virtio.compute = ComputeSpec {
            memory_hotplug_method: Some(cellhv_core_types::MemoryHotplugMethod::VirtioMem),
            ..growth.compute.clone()
        };
        let retained_virtio = ComputeSpec {
            memory_hotplug_method: Some(cellhv_core_types::MemoryHotplugMethod::VirtioMem),
            ..current.compute.clone()
        };
        // Admission compares against the stored reservation; changing method
        // is a reservation mismatch first, which is also fail-closed typed.
        let refused = service
            .submit(submission(
                MutationCommand::UpdateVm { definition: virtio },
                "update-live-virtio",
                "update-live-virtio",
                current_version,
            ))
            .unwrap_err();
        assert!(
            matches!(
                refused,
                OperationServiceError::Refused { ref code, .. }
                    if code == cellhv_core_types::LIVE_COMPUTE_UPDATE_RESERVATION_MISMATCH
            ),
            "{refused:?}"
        );
        let _ = retained_virtio;
        assert_eq!(service.operations().unwrap().len(), ops_before);
        assert_eq!(service.vm(&reserved_id).unwrap(), current);

        // Valid growth is accepted, preserving the immutable reservation.
        service
            .submit(submission(
                MutationCommand::UpdateVm {
                    definition: growth.clone(),
                },
                "update-live-growth",
                "update-live-growth",
                current_version,
            ))
            .unwrap();
        let updated = service.vm(&reserved_id).unwrap();
        assert_eq!(updated.compute, growth.compute);
        assert_eq!(updated.compute.max_vcpus, Some(8));
        assert_eq!(updated.compute.max_memory_bytes, Some(4096));
        let entry = service
            .operation(&OperationId::new("update-live-growth").unwrap())
            .unwrap();
        assert_eq!(
            entry.update_vm_effect,
            Some(cellhv_core_types::UpdateVmEffect::ComputeChanged)
        );
        // Complete the first update before admitting another UpdateVm for the
        // same VM (finding 2 admission guard blocks non-terminal windows).
        let growth_token = AttemptToken::new("attempt-update-live-growth").unwrap();
        service
            .claim_attempt(
                &OperationId::new("update-live-growth").unwrap(),
                &growth_token,
            )
            .unwrap();
        service
            .finish(
                &OperationId::new("update-live-growth").unwrap(),
                &growth_token,
                TerminalOutcome::Succeeded(None),
            )
            .unwrap();

        // 3. A same-desired update on a running reserved VM is never
        //    classified MetadataOnly; it routes through live convergence.
        let updated_version = updated.resource_version.get();
        let mut same_desired = updated.clone();
        same_desired.resource_version = version(updated_version + 1);
        service
            .submit(submission(
                MutationCommand::UpdateVm {
                    definition: same_desired,
                },
                "update-live-same-desired",
                "update-live-same-desired",
                updated_version,
            ))
            .unwrap();
        let same_entry = service
            .operation(&OperationId::new("update-live-same-desired").unwrap())
            .unwrap();
        assert_eq!(
            same_entry.update_vm_effect,
            Some(cellhv_core_types::UpdateVmEffect::ComputeChanged),
            "same-desired running reserved update must require live inspection, not MetadataOnly"
        );

        // 4. Unreserved running compute updates fail closed on the shared
        //    transition validator even with the internal gate enabled.
        let (unreserved_id, unreserved_version, _) = running_vm(&mut service, "live-unreserved");
        let unreserved_current = service.vm(&unreserved_id).unwrap();
        let mut unreserved_update = unreserved_current.clone();
        unreserved_update.resource_version = version(unreserved_version + 1);
        unreserved_update.compute = ComputeSpec::new(4, 4096).unwrap();
        let ops_before = service.operations().unwrap().len();
        let refused = service
            .submit(submission(
                MutationCommand::UpdateVm {
                    definition: unreserved_update,
                },
                "update-live-unreserved",
                "update-live-unreserved",
                unreserved_version,
            ))
            .unwrap_err();
        assert!(
            matches!(
                refused,
                OperationServiceError::Refused { ref code, .. }
                    if code == cellhv_core_types::LIVE_COMPUTE_UPDATE_RESERVATION_REQUIRED
            ),
            "{refused:?}"
        );
        assert_eq!(service.operations().unwrap().len(), ops_before);

        // 5. Unresolved durable live progress refuses a new conflicting
        //    update (including same-desired/metadata updates), naming the
        //    unresolved operation id.
        let (pending_id, pending_version, _) = running_vm(&mut service, "live-pending");
        let pending_current = service.vm(&pending_id).unwrap();
        let mut pending_update = pending_current.clone();
        pending_update.resource_version = version(pending_version + 1);
        let pending_op = "update-live-pending";
        service
            .submit(submission(
                MutationCommand::UpdateVm {
                    definition: pending_update,
                },
                pending_op,
                pending_op,
                pending_version,
            ))
            .unwrap();
        service
            .append_operation_event(
                &OperationId::new(pending_op).unwrap(),
                "live-pending-progress",
                "operation.live_compute.progress",
                serde_json::json!({
                    "schema_version": 1,
                    "dimension": "cpu",
                    "phase": "send",
                    "target": 4,
                    "observed": 2,
                    "attempt": 1
                }),
            )
            .unwrap();
        let pending_stored = service.vm(&pending_id).unwrap();
        let mut conflicting = pending_stored.clone();
        conflicting.resource_version = version(pending_stored.resource_version.get() + 1);
        let ops_before = service.operations().unwrap().len();
        let refused = service
            .submit(submission(
                MutationCommand::UpdateVm {
                    definition: conflicting,
                },
                "update-live-conflict",
                "update-live-conflict",
                pending_stored.resource_version.get(),
            ))
            .unwrap_err();
        match refused {
            OperationServiceError::Refused { code, reason } => {
                assert_eq!(
                    code,
                    cellhv_core_types::LIVE_COMPUTE_UPDATE_UNRESOLVED_PROGRESS
                );
                assert!(
                    reason.contains(pending_op),
                    "refusal must name unresolved operation: {reason}"
                );
                assert!(reason.contains("same-desired no-op cannot report convergence"));
            }
            other => panic!("expected typed unresolved-progress refusal, got {other:?}"),
        }
        assert_eq!(service.operations().unwrap().len(), ops_before);
    }

    #[test]
    fn b4_2_update_vm_admission_blocks_pre_progress_window_and_releases_after_terminal_convergence()
    {
        let (_dir, _path, mut service) = service();
        service.set_compute_reservation_support(true);
        service.set_live_compute_update_support(true);
        let vm_id = VmId::new("live-window").unwrap();
        let mut definition = vm("live-window");
        definition.compute = reserved_compute(2, 1024, Some(8), Some(4096));
        service
            .submit(submission(
                MutationCommand::CreateVm { definition },
                "create-live-window",
                "create-live-window",
                1,
            ))
            .unwrap();
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Running)
            .unwrap();
        service
            .submit(submission(
                MutationCommand::StartVm {
                    vm_id: vm_id.clone(),
                },
                "start-live-window",
                "start-live-window",
                1,
            ))
            .unwrap();
        let current = service.vm(&vm_id).unwrap();
        let mut pending = current.clone();
        pending.resource_version = current.resource_version.next().unwrap();
        pending.compute = reserved_compute(3, 2048, Some(8), Some(4096));
        pending.display_name = Some("pending live growth".to_owned());
        let existing_op = OperationId::new("existing-window-update").unwrap();
        let pending_submission = submission(
            MutationCommand::UpdateVm {
                definition: pending,
            },
            existing_op.as_str(),
            "existing-window-update-key",
            current.resource_version.get(),
        );
        let accepted = service.submit(pending_submission.clone()).unwrap();
        assert_eq!(accepted.disposition, Acceptance::Accepted);
        assert_eq!(accepted.operation.status, OperationStatus::Accepted);

        let pending_stored = service.vm(&vm_id).unwrap();
        let conflict_op = OperationId::new("conflict-window-growth").unwrap();
        let mut growth = pending_stored.clone();
        growth.resource_version = pending_stored.resource_version.next().unwrap();
        growth.compute = reserved_compute(4, 2048, Some(8), Some(4096));
        let conflict_submission = submission(
            MutationCommand::UpdateVm {
                definition: growth.clone(),
            },
            conflict_op.as_str(),
            "conflict-window-growth-key",
            pending_stored.resource_version.get(),
        );
        let mut metadata_only = pending_stored.clone();
        metadata_only.resource_version = pending_stored.resource_version.next().unwrap();
        metadata_only.display_name = Some("metadata-only while pending".to_owned());
        let metadata_submission = submission(
            MutationCommand::UpdateVm {
                definition: metadata_only.clone(),
            },
            "metadata-window-update",
            "metadata-window-update-key",
            pending_stored.resource_version.get(),
        );
        let mut same_desired = pending_stored.clone();
        same_desired.resource_version = pending_stored.resource_version.next().unwrap();
        let same_desired_submission = submission(
            MutationCommand::UpdateVm {
                definition: same_desired,
            },
            "noop-window-update",
            "noop-window-update-key",
            pending_stored.resource_version.get(),
        );

        let assert_no_side_effects =
            |service: &OperationService, operations_before: usize, events_before: usize| {
                assert_eq!(service.operations().unwrap().len(), operations_before);
                assert_eq!(service.events_after(0, 2000).unwrap().len(), events_before);
                assert_eq!(service.vm(&vm_id).unwrap(), pending_stored);
                for refused in [
                    conflict_op.as_str(),
                    "metadata-window-update",
                    "noop-window-update",
                ] {
                    assert!(service
                        .operation(&OperationId::new(refused).unwrap())
                        .is_err());
                }
            };

        // Accepted/running pre-progress window: no live-compute progress
        // event exists yet, but both conflicting growth and metadata-only /
        // same-desired updates are refused typed naming the unresolved op.
        let operations_before = service.operations().unwrap().len();
        let events_before = service.events_after(0, 2000).unwrap().len();
        for (label, candidate) in [
            ("accepted-growth", conflict_submission.clone()),
            ("accepted-metadata", metadata_submission.clone()),
            ("accepted-noop", same_desired_submission.clone()),
        ] {
            let error = service.submit(candidate).unwrap_err();
            match error {
                OperationServiceError::Refused { code, reason } => {
                    assert_eq!(
                        code,
                        cellhv_core_types::LIVE_COMPUTE_UPDATE_UNRESOLVED_PROGRESS,
                        "{label}"
                    );
                    assert!(reason.contains(existing_op.as_str()), "{label}: {reason}");
                    if label.ends_with("metadata") || label.ends_with("noop") {
                        assert!(
                            reason.contains("same-desired no-op cannot report convergence"),
                            "{label}: {reason}"
                        );
                    }
                }
                other => panic!("{label}: expected typed refusal, got {other:?}"),
            }
        }
        assert_no_side_effects(&service, operations_before, events_before);

        // Explicit retry of the exact existing operation stays allowed and
        // returns that same operation as an idempotent replay.
        let replay = service.submit(pending_submission.clone()).unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id, existing_op);
        assert_eq!(replay.operation.status, OperationStatus::Accepted);
        assert_no_side_effects(&service, operations_before, events_before);

        // Claimed/running, still before any durable progress event: refusal
        // remains fail-closed and side-effect free.
        let existing_token = AttemptToken::new("attempt-existing-window").unwrap();
        service
            .claim_attempt(&existing_op, &existing_token)
            .unwrap();
        let operations_before_running = service.operations().unwrap().len();
        let events_before_running = service.events_after(0, 2000).unwrap().len();
        for (label, candidate) in [
            ("running-growth", conflict_submission.clone()),
            ("running-metadata", metadata_submission.clone()),
            ("running-noop", same_desired_submission),
        ] {
            let error = service.submit(candidate).unwrap_err();
            match error {
                OperationServiceError::Refused { code, reason } => {
                    assert_eq!(
                        code,
                        cellhv_core_types::LIVE_COMPUTE_UPDATE_UNRESOLVED_PROGRESS,
                        "{label}"
                    );
                    assert!(reason.contains(existing_op.as_str()), "{label}: {reason}");
                }
                other => panic!("{label}: expected typed refusal, got {other:?}"),
            }
        }
        assert_no_side_effects(&service, operations_before_running, events_before_running);
        let running_replay = service.submit(pending_submission).unwrap();
        assert_eq!(running_replay.disposition, Acceptance::Replay);
        assert_eq!(running_replay.operation.id, existing_op);
        assert_eq!(running_replay.operation.status, OperationStatus::Running);

        // Terminalizing the existing operation releases admission; reusing
        // the previously refused id/key proves no stale operation or
        // idempotency side effect was left behind.
        service
            .finish(
                &existing_op,
                &existing_token,
                TerminalOutcome::Succeeded(None),
            )
            .unwrap();
        let admitted_growth = service.submit(conflict_submission).unwrap();
        assert_eq!(admitted_growth.disposition, Acceptance::Accepted);
        assert_eq!(admitted_growth.operation.id, conflict_op);
        assert_eq!(admitted_growth.operation.status, OperationStatus::Accepted);
        assert_eq!(
            service.operation(&conflict_op).unwrap().update_vm_effect,
            Some(cellhv_core_types::UpdateVmEffect::ComputeChanged)
        );

        // Append a validated converged result while the growth operation is
        // still non-terminal: a new same-VM update remains refused until the
        // operation itself terminalizes (durable progress cannot substitute
        // for terminal operation state).
        let converged_id = cellhv_core_types::live_compute_result_event_id(
            conflict_op.as_str(),
            cellhv_core_types::LiveComputeResultPhase::Converged,
            &[
                cellhv_core_types::LiveComputeDimension::Cpu,
                cellhv_core_types::LiveComputeDimension::Memory,
            ],
            &cellhv_core_types::LiveComputeResultTargets {
                cpu: Some(4),
                memory: Some(2048),
            },
            1,
        );
        service
            .append_operation_event(
                &conflict_op,
                &converged_id,
                cellhv_core_types::LIVE_COMPUTE_RESULT_KIND,
                serde_json::json!({
                    "schema_version": 1,
                    "phase": "converged",
                    "confirmed_dimensions": ["cpu", "memory"],
                    "targets": {"cpu": 4, "memory": 2048},
                    "attempt": 1,
                }),
            )
            .unwrap();
        let growth_stored = service.vm(&vm_id).unwrap();
        let mut post_growth_metadata = growth_stored.clone();
        post_growth_metadata.resource_version = growth_stored.resource_version.next().unwrap();
        post_growth_metadata.display_name = Some("metadata after growth".to_owned());
        let post_growth_submission = submission(
            MutationCommand::UpdateVm {
                definition: post_growth_metadata,
            },
            "post-growth-window-update",
            "post-growth-window-update-key",
            growth_stored.resource_version.get(),
        );
        let still_refused = service.submit(post_growth_submission.clone()).unwrap_err();
        assert!(
            matches!(
                still_refused,
                OperationServiceError::Refused { ref code, ref reason }
                    if code == cellhv_core_types::LIVE_COMPUTE_UPDATE_UNRESOLVED_PROGRESS
                        && reason.contains(conflict_op.as_str())
            ),
            "{still_refused:?}"
        );
        let growth_token = AttemptToken::new("attempt-admitted-growth").unwrap();
        service.claim_attempt(&conflict_op, &growth_token).unwrap();
        service
            .finish(
                &conflict_op,
                &growth_token,
                TerminalOutcome::Succeeded(Some(serde_json::json!({"converged": true}))),
            )
            .unwrap();

        // Terminal operation plus validated converged result releases the VM
        // and admits the next metadata-only update.
        let admitted_metadata = service.submit(post_growth_submission).unwrap();
        assert_eq!(admitted_metadata.disposition, Acceptance::Accepted);
        assert_eq!(
            admitted_metadata.operation.status,
            OperationStatus::Accepted
        );
        assert_eq!(
            service
                .operation(&admitted_metadata.operation.id)
                .unwrap()
                .update_vm_effect,
            Some(cellhv_core_types::UpdateVmEffect::MetadataOnly)
        );
    }

    #[test]
    fn b4_2_partial_live_compute_resolution_gate_historical_and_retry_semantics() {
        let (_dir, _path, mut service) = service();
        service.set_compute_reservation_support(true);
        service.set_live_compute_update_support(true);
        let vm_id = VmId::new("live-recovery-vm").unwrap();
        let mut definition = vm("live-recovery-vm");
        definition.compute = reserved_compute(2, 1024, Some(8), Some(4096));
        service
            .submit(submission(
                MutationCommand::CreateVm { definition },
                "create-live-recovery",
                "create-live-recovery",
                1,
            ))
            .unwrap();
        service
            .persist_observed_vm_state(&vm_id, ObservedPowerState::Running)
            .unwrap();
        service
            .submit(submission(
                MutationCommand::StartVm {
                    vm_id: vm_id.clone(),
                },
                "start-live-recovery",
                "start-live-recovery",
                1,
            ))
            .unwrap();
        let current = service.vm(&vm_id).unwrap();
        let current_version = current.resource_version.get();
        let mut growth = current.clone();
        growth.resource_version = version(current_version + 1);
        growth.compute = reserved_compute(4, 2048, Some(8), Some(4096));
        let op = OperationId::new("update-live-recovery").unwrap();
        let live_submission = submission(
            MutationCommand::UpdateVm { definition: growth },
            op.as_str(),
            "update-live-recovery",
            current_version,
        );
        service.submit(live_submission.clone()).unwrap();
        let token1 = AttemptToken::new("attempt-live-recovery-1").unwrap();
        service.claim_attempt(&op, &token1).unwrap();
        let targets = cellhv_core_types::LiveComputeResultTargets {
            cpu: Some(4),
            memory: Some(2048),
        };
        let partial_id = cellhv_core_types::live_compute_result_event_id(
            op.as_str(),
            cellhv_core_types::LiveComputeResultPhase::Partial,
            &[cellhv_core_types::LiveComputeDimension::Cpu],
            &targets,
            1,
        );
        service
            .append_operation_event(
                &op,
                &partial_id,
                cellhv_core_types::LIVE_COMPUTE_RESULT_KIND,
                serde_json::json!({
                    "schema_version": 1,
                    "phase": "partial",
                    "confirmed_dimensions": ["cpu"],
                    "targets": {"cpu": 4, "memory": 2048},
                    "attempt": 1,
                    "error_code": "LIVE_COMPUTE_UPDATE_PARTIAL",
                }),
            )
            .unwrap();
        service
            .mark_operation_abandoned(&op, "RUNTIME_LIVE_COMPUTE_PARTIAL")
            .unwrap();
        let inspected = service.restart_operations().unwrap();
        let inspected = inspected
            .iter()
            .find(|restart| restart.entry.operation.id == op)
            .expect("partial operation must be inspect-required");
        assert_eq!(inspected.disposition, RestartDisposition::InspectRequired);
        assert_eq!(
            inspected
                .recovery_assessment
                .as_ref()
                .map(|assessment| assessment.revision),
            Some(1)
        );
        assert!(!inspected.rearmed);

        // Both operator resolution dispositions must fail closed while the
        // partial live-compute result is non-converged; no false terminal
        // success/failure and no permanent mutation.
        for succeeded in [true, false] {
            let rejected = service
                .resolve_inspect_required(&op, succeeded, "operator inspected partial retry")
                .unwrap_err();
            assert!(
                matches!(
                    rejected,
                    OperationServiceError::Refused { ref code, .. }
                        if code == cellhv_core_types::LIVE_COMPUTE_UPDATE_UNRESOLVED_PROGRESS
                ),
                "resolution disposition succeeded={succeeded} must refuse: {rejected:?}"
            );
            let entry = service.operation(&op).unwrap();
            assert_eq!(entry.operation.status, OperationStatus::Running);
            assert!(entry.result.is_none());
            assert!(entry.error.is_none());
            assert_eq!(
                entry
                    .recovery_assessment
                    .as_ref()
                    .map(|assessment| assessment.revision),
                Some(1)
            );
        }
        assert!(!service
            .list_operation_events(&op)
            .unwrap()
            .iter()
            .any(|event| event.kind == "operation.succeeded" || event.kind == "operation.failed"));

        // Withdrawing the live gate must refuse same-operation rearm rather
        // than re-arm into a terminal claim-time Unsupported that would strand
        // the durable partial result forever.
        service.set_live_compute_update_support(false);
        let gate_refused = service.submit(live_submission.clone()).unwrap_err();
        assert!(
            matches!(
                gate_refused,
                OperationServiceError::Refused { ref code, .. }
                    if code == cellhv_core_types::LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN
            ),
            "{gate_refused:?}"
        );
        assert_eq!(
            service.operation(&op).unwrap().operation.status,
            OperationStatus::Running
        );
        assert!(!service
            .list_operation_events(&op)
            .unwrap()
            .iter()
            .any(|event| event.kind == "operation.rearmed"));

        // Explicit retry with support restored re-arms the same operation; the
        // pre-rearm assessment must not project as current InspectRequired on
        // the accepted/running retry or support historical-marker resolution.
        service.set_live_compute_update_support(true);
        let rearmed = service.submit(live_submission.clone()).unwrap();
        assert_eq!(rearmed.disposition, Acceptance::Replay);
        assert_eq!(rearmed.operation.id, op);
        assert_eq!(rearmed.operation.status, OperationStatus::Accepted);
        assert_eq!(rearmed.operation.attempt_count, 0);
        let rearmed_entry = service.operation(&op).unwrap();
        assert!(
            rearmed_entry.recovery_assessment.is_none(),
            "historical revision-1 marker must not remain current after rearm"
        );
        let rearmed_restarts = service.restart_operations().unwrap();
        let rearmed_restart = rearmed_restarts
            .iter()
            .find(|restart| restart.entry.operation.id == op)
            .expect("rearmed operation must be restart-visible");
        assert_eq!(rearmed_restart.disposition, RestartDisposition::Ready);
        assert!(rearmed_restart.rearmed);
        assert!(rearmed_restart.recovery_assessment.is_none());
        assert!(rearmed_restart.entry.recovery_assessment.is_none());
        let token2 = AttemptToken::new("attempt-live-recovery-2").unwrap();
        service.claim_attempt(&op, &token2).unwrap();
        let retry_entry = service.operation(&op).unwrap();
        assert_eq!(retry_entry.operation.status, OperationStatus::Running);
        assert!(
            retry_entry.recovery_assessment.is_none(),
            "fresh running retry must not inherit the historical marker"
        );
        let retry_restarts = service.restart_operations().unwrap();
        assert!(
            retry_restarts
                .iter()
                .all(|restart| restart.entry.operation.id != op),
            "a freshly claimed retry is in-flight in this process, not InspectRequired"
        );
        for succeeded in [true, false] {
            let rejected = service
                .resolve_inspect_required(&op, succeeded, "historical marker rejected")
                .unwrap_err();
            assert!(
                matches!(
                    rejected,
                    OperationServiceError::Store(StoreError::Conflict {
                        kind: "operation",
                        ..
                    })
                ),
                "historical/token-mismatched marker must not resolve retry: {rejected:?}"
            );
            assert_eq!(
                service.operation(&op).unwrap().operation.status,
                OperationStatus::Running
            );
        }

        // A fresh post-rearm assessment on the current attempt is visible and
        // rearmable again, but still cannot operator-resolve non-converged
        // partial live-compute progress.
        let fresh = service
            .record_recovery_assessment(
                &op,
                &token2,
                RecoveryAssessment {
                    expected_assessment_revision: 1,
                    classification: RecoveryClassification::ExitedOwned,
                    disposition: RecoveryDisposition::ExitedPendingPolicy,
                    evidence: serde_json::json!({"source": "fresh-post-rearm-abandonment"}),
                },
            )
            .unwrap();
        assert_eq!(fresh.record.revision, 2);
        let current_restart = service
            .restart_operations()
            .unwrap()
            .into_iter()
            .find(|restart| restart.entry.operation.id == op)
            .expect("current abandonment marker must be inspect-required");
        assert_eq!(
            current_restart.disposition,
            RestartDisposition::InspectRequired
        );
        assert_eq!(
            current_restart
                .recovery_assessment
                .as_ref()
                .map(|assessment| assessment.revision),
            Some(2)
        );
        let still_refused = service
            .resolve_inspect_required(&op, true, "partial progress still pending")
            .unwrap_err();
        assert!(
            matches!(
                still_refused,
                OperationServiceError::Refused { ref code, .. }
                    if code == cellhv_core_types::LIVE_COMPUTE_UPDATE_UNRESOLVED_PROGRESS
            ),
            "{still_refused:?}"
        );

        // Retrying the same operation after the fresh marker converges the
        // remaining durable live-compute result and releases admission.
        let second_rearm = service.submit(live_submission).unwrap();
        assert_eq!(second_rearm.disposition, Acceptance::Replay);
        assert_eq!(second_rearm.operation.status, OperationStatus::Accepted);
        assert_eq!(second_rearm.operation.attempt_count, 0);
        let token3 = AttemptToken::new("attempt-live-recovery-3").unwrap();
        service.claim_attempt(&op, &token3).unwrap();
        let attempt = service
            .operation(&op)
            .unwrap()
            .operation
            .attempt_count
            .max(1);
        let converged_id = cellhv_core_types::live_compute_result_event_id(
            op.as_str(),
            cellhv_core_types::LiveComputeResultPhase::Converged,
            &[
                cellhv_core_types::LiveComputeDimension::Cpu,
                cellhv_core_types::LiveComputeDimension::Memory,
            ],
            &targets,
            attempt,
        );
        service
            .append_operation_event(
                &op,
                &converged_id,
                cellhv_core_types::LIVE_COMPUTE_RESULT_KIND,
                serde_json::json!({
                    "schema_version": 1,
                    "phase": "converged",
                    "confirmed_dimensions": ["cpu", "memory"],
                    "targets": {"cpu": 4, "memory": 2048},
                    "attempt": attempt,
                }),
            )
            .unwrap();
        service
            .finish(
                &op,
                &token3,
                TerminalOutcome::Succeeded(Some(serde_json::json!({"converged": true}))),
            )
            .unwrap();
        let completed = service.operation(&op).unwrap();
        assert_eq!(completed.operation.status, OperationStatus::Succeeded);
        assert!(completed.error.is_none());
        assert!(
            completed.recovery_assessment.is_none(),
            "pre-rearm assessment must not classify converged terminal success"
        );
        assert!(!service
            .store
            .has_pending_resize_or_live_compute_progress(vm_id.as_str())
            .unwrap());
        let updated = service.vm(&vm_id).unwrap();
        let mut metadata = updated.clone();
        metadata.resource_version = updated.resource_version.next().unwrap();
        metadata.display_name = Some("admission released after convergence".to_owned());
        let admitted = service
            .submit(submission(
                MutationCommand::UpdateVm {
                    definition: metadata,
                },
                "post-live-recovery-metadata",
                "post-live-recovery-metadata",
                updated.resource_version.get(),
            ))
            .unwrap();
        assert_eq!(admitted.disposition, Acceptance::Accepted);
        assert_eq!(
            admitted.operation.status,
            OperationStatus::Accepted,
            "retry convergence must release the partial admission block"
        );
    }

    #[test]
    fn migration_refuses_reservation_pending_resize_and_reserved_destination_before_journaling() {
        let (_dir, _path, mut service) = service();
        service.set_compute_reservation_support(true);

        let reserved_id = VmId::new("reserved-migrate").unwrap();
        let mut definition = vm("reserved-migrate");
        definition.compute = reserved_compute(2, 1024, Some(8), Some(4096));
        service
            .submit(submission(
                MutationCommand::CreateVm { definition },
                "create-reserved-migrate",
                "create-reserved-migrate",
                1,
            ))
            .unwrap();
        service
            .persist_observed_vm_state(&reserved_id, ObservedPowerState::Running)
            .unwrap();
        service
            .submit(submission(
                MutationCommand::StartVm {
                    vm_id: reserved_id.clone(),
                },
                "start-reserved-migrate",
                "start-reserved-migrate",
                1,
            ))
            .unwrap();
        let reserved_version = service.vm(&reserved_id).unwrap().resource_version.get();
        let ops_before = service.operations().unwrap().len();
        let refused = service
            .submit(submission(
                migrate_command("m-reserved", &reserved_id, MigrationRole::Source, 3, 4),
                "migration:m-reserved:source",
                "migrate-reserved",
                reserved_version,
            ))
            .unwrap_err();
        assert!(
            matches!(
                refused,
                OperationServiceError::Refused { ref code, .. }
                    if code == cellhv_core_types::COMPUTE_RESERVATION_MIGRATION_UNSUPPORTED
            ),
            "{refused:?}"
        );
        assert_eq!(service.operations().unwrap().len(), ops_before);
        assert!(service
            .operation(&OperationId::new("migration:m-reserved:source").unwrap())
            .is_err());
        assert!(service.migration_records().unwrap().is_empty());

        // A VM with a durable accepted UpdateVm (pending-resize marker) is
        // refused even though the VM itself is unreserved. Use a metadata-only
        // UpdateVm so the default-off B4.2 live gate does not refuse the
        // running compute change before this fixture can journal it.
        let (pending_id, pending_version, _) = running_vm(&mut service, "pending-resize");
        let current = service.vm(&pending_id).unwrap();
        let mut update = current.clone();
        update.resource_version = version(pending_version + 1);
        update.display_name = Some("pending-resize-update".to_owned());
        service
            .submit(submission(
                MutationCommand::UpdateVm { definition: update },
                "update-pending-resize",
                "update-pending-resize",
                pending_version,
            ))
            .unwrap();
        let ops_before = service.operations().unwrap().len();
        let refused = service
            .submit(submission(
                migrate_command("m-pending-resize", &pending_id, MigrationRole::Source, 3, 4),
                "migration:m-pending-resize:source",
                "migrate-pending-resize",
                pending_version + 1,
            ))
            .unwrap_err();
        assert!(
            matches!(
                refused,
                OperationServiceError::Refused { ref code, .. }
                    if code == cellhv_core_types::COMPUTE_RESERVATION_MIGRATION_UNSUPPORTED
            ),
            "{refused:?}"
        );
        assert_eq!(service.operations().unwrap().len(), ops_before);
        assert!(service
            .operation(&OperationId::new("migration:m-pending-resize:source").unwrap())
            .is_err());

        // An incomplete durable live-compute event also refuses migration;
        // a clearly terminal phase does not trip the predicate.
        let (live_progress_id, live_progress_version, _) =
            running_vm(&mut service, "live-progress");
        service
            .append_operation_event(
                &OperationId::new("start-live-progress").unwrap(),
                "live-progress-running",
                "operation.live_compute.progress",
                serde_json::json!({
                    "schema_version": 1,
                    "dimension": "cpu",
                    "phase": "send",
                    "target": 8,
                    "observed": 4,
                    "attempt": 1
                }),
            )
            .unwrap();
        let refused = service
            .submit(submission(
                migrate_command(
                    "m-live-progress",
                    &live_progress_id,
                    MigrationRole::Source,
                    3,
                    4,
                ),
                "migration:m-live-progress:source",
                "migrate-live-progress",
                live_progress_version,
            ))
            .unwrap_err();
        assert!(
            matches!(
                refused,
                OperationServiceError::Refused { ref code, .. }
                    if code == cellhv_core_types::COMPUTE_RESERVATION_MIGRATION_UNSUPPORTED
            ),
            "{refused:?}"
        );
        assert!(service
            .operation(&OperationId::new("migration:m-live-progress:source").unwrap())
            .is_err());

        let (live_terminal_id, live_terminal_version, _) =
            running_vm(&mut service, "live-terminal");
        service
            .append_operation_event(
                &OperationId::new("start-live-terminal").unwrap(),
                "live-terminal-converged",
                "operation.live_compute.result",
                serde_json::json!({
                    "schema_version": 1,
                    "phase": "converged",
                    "confirmed_dimensions": ["cpu", "memory"],
                    "targets": {"cpu": 8, "memory": 4294967296u64},
                    "attempt": 1
                }),
            )
            .unwrap();
        service
            .submit(submission(
                migrate_command(
                    "m-live-terminal",
                    &live_terminal_id,
                    MigrationRole::Source,
                    3,
                    4,
                ),
                "migration:m-live-terminal:source",
                "migrate-live-terminal",
                live_terminal_version,
            ))
            .unwrap();

        // A destination definition carrying reservation fields is refused
        // before journaling/staging.
        let dest_id = VmId::new("dest-reserved").unwrap();
        service
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("dest-reserved"),
                },
                "create-dest-reserved",
                "create-dest-reserved",
                1,
            ))
            .unwrap();
        service
            .persist_observed_vm_state(&dest_id, ObservedPowerState::Stopped)
            .unwrap();
        let mut destination_definition = vm("dest-reserved");
        destination_definition.compute = reserved_compute(2, 1024, Some(8), Some(4096));
        destination_definition.resource_version = version(1);
        let mut command = migrate_command(
            "m-dest-reserved",
            &dest_id,
            MigrationRole::Destination,
            3,
            4,
        );
        if let MutationCommand::MigrateVm {
            destination_vm_definition,
            ..
        } = &mut command
        {
            *destination_vm_definition = Some(destination_definition);
        }
        let ops_before = service.operations().unwrap().len();
        let refused = service
            .submit(submission(
                command,
                "migration:m-dest-reserved:destination",
                "migrate-dest-reserved",
                1,
            ))
            .unwrap_err();
        assert!(
            matches!(
                refused,
                OperationServiceError::Refused { ref code, .. }
                    if code == cellhv_core_types::COMPUTE_RESERVATION_MIGRATION_UNSUPPORTED
            ),
            "{refused:?}"
        );
        assert_eq!(service.operations().unwrap().len(), ops_before);
        assert!(service
            .operation(&OperationId::new("migration:m-dest-reserved:destination").unwrap())
            .is_err());
    }

    #[test]
    fn update_vm_rejects_media_and_boot_order_changes() {
        let (_dir, _path, mut service) = service();
        let vm_id = seed_stopped_vm(&mut service, firmware_vm("vm-update-media"), "update");
        let current = service.store.get_vm(&vm_id).unwrap();

        let mut with_media = current.clone();
        with_media.resource_version = version(2);
        with_media
            .media
            .push(media_ref("media-a", "/var/lib/chv/media/a.iso"));
        let error = service
            .submit(submission(
                MutationCommand::UpdateVm {
                    definition: with_media,
                },
                "op-update-media",
                "key-update-media",
                1,
            ))
            .unwrap_err();
        assert!(
            matches!(error, OperationServiceError::Invalid(ref message) if message.contains("ISO media or boot order")),
            "{error:?}"
        );
        assert!(service
            .operation(&OperationId::new("op-update-media").unwrap())
            .is_err());
        assert!(service.store.get_vm(&vm_id).unwrap().media.is_empty());

        service
            .submit(submission(
                MutationCommand::AttachIsoMedia {
                    vm_id: vm_id.clone(),
                    attachment: media_ref("media-a", "/var/lib/chv/media/a.iso"),
                },
                "op-update-attach",
                "key-update-attach",
                1,
            ))
            .unwrap();
        let current = service.store.get_vm(&vm_id).unwrap();
        let mut with_order = current.clone();
        with_order.resource_version = version(3);
        with_order.boot_order = vec!["media-a".to_string()];
        let error = service
            .submit(submission(
                MutationCommand::UpdateVm {
                    definition: with_order,
                },
                "op-update-order",
                "key-update-order",
                2,
            ))
            .unwrap_err();
        assert!(
            matches!(error, OperationServiceError::Invalid(ref message) if message.contains("ISO media or boot order")),
            "{error:?}"
        );
        assert!(service
            .operation(&OperationId::new("op-update-order").unwrap())
            .is_err());
    }
}
