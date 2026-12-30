//! Bounded, runtime-neutral execution of the CellHV Core operation journal.
//!
//! This crate has no production runtime implementation or composition. A
//! future runtime must be injected through [`CoreVmRuntime`]; it cannot bypass
//! the fenced operation capability.

use async_trait::async_trait;
use cellhv_core_operations::{
    AttemptToken, CanonicalRequest, ClaimResult, ExecutionHandle, OperationJournalEntry,
    RestartDisposition, TerminalOutcome,
};
use cellhv_core_types::{canonical_json, OperationId, OperationStatus, OperationSubject, VmId};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use thiserror::Error;
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};
use tokio::task::{JoinError, JoinSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeFailure {
    InvalidRequest,
    Unsupported,
    /// B1 (#1201): a Core-managed network attachment mutation refused because
    /// the VM is not durably stopped. Same public `UNSUPPORTED` code as
    /// `Unsupported`, with the exact operator-facing reason in the journaled
    /// terminal error body.
    NetworkAttachmentRequiresStoppedVm,
    NotFound,
    Conflict,
    /// E04 snapshot refusal: the source volume is attached to a running VM,
    /// so a crash-consistent copy is not safe without pausing it.
    SnapshotInUse,
    /// #1080 volume delete refusal: the volume still has a live attachment,
    /// open session, pending detach, or unconfirmed NFS lease authority.
    /// Never unlink a backing store a writer can still reach.
    VolumeInUse,
    /// #1080 F1: the caller's `expected_generation` did not match this node's
    /// authoritative last-observed volume generation (or none was observed).
    VolumeGenerationMismatch,
    /// #974: the optional boot-reclaim identity pair is absent/mismatched/
    /// unsafe for a boot/NULL-kind delete, or present on an ordinary delete.
    CreateReclaimIdentityInvalid,
    /// #974: the durable create locator shape for a boot-reclaim delete cannot
    /// be proven (unsupported class, unsafe/escaping path, incomplete export
    /// identity, or explicit/unknown locator).
    CreateReclaimLocatorUnproven,
    /// #974: the create-reclaim generation pair is not a fresh tombstone
    /// (source/desired generation must be strictly greater than the caller's
    /// expected/current generation).
    CreateReclaimGenerationInvalid,
    /// B3: an attached-volume resize must carry the durable attached VM id
    /// when attachment evidence names an owner.
    ResizeAttachmentRequired,
    /// B3: resize `attached_vm_id` disagrees with durable attachment evidence
    /// or was supplied for a detached volume.
    ResizeAttachmentMismatch,
    /// B3: attachment evidence for resize is ambiguous/unverifiable.
    ResizeAttachmentAmbiguous,
    /// B3: the attached VM named by durable attachment evidence is missing.
    ResizeVmNotFound,
    /// B3: the attached VM is running, paused, transitioning, or otherwise
    /// not Stopped in both desired and observed state.
    ResizeVmNotStopped,
    /// B3: the attached VM has no explicit observed power-state evidence.
    ResizeVmStateUnobserved,
    /// ADR-053 O2a: online resize requires the attached VM to be strictly
    /// Running in both desired and observed state and its VMM reachable.
    ResizeVmNotRunning,
    /// ADR-053 O2b: online disk attach static qualification failed closed.
    AttachOnlineFieldsInvalid,
    /// ADR-053 O2b: online disk attach requires an explicit attachment id
    /// distinct from the legacy volume-id-derived identity.
    AttachLegacyIdForbidden,
    /// ADR-053 O2b: the target volume still has an active attachment/session.
    AttachVolumeAttached,
    /// ADR-053 O2b: the explicit attachment identity conflicts with an
    /// existing attachment or resident side effect.
    AttachAttachmentConflict,
    /// ADR-053 O2b: the online-attach target VM is missing.
    AttachVmNotFound,
    /// ADR-053 O2b: the online-attach target VM is not strictly Running.
    AttachVmNotRunning,
    /// ADR-053 O2b: the online-attach target VMM is unreachable.
    AttachVmUnreachable,
    /// ADR-053 O2b: the online-attach target VM power state is unobserved.
    AttachVmStateUnobserved,
    /// ADR-053 O2a: the storage carrier was durably grown but the device
    /// resize was proven not applied. Same-operation retry may retry only the
    /// device step; it must never grow storage again or report success.
    ResizeStorageGrownDevicePending,
    /// E04/#939 snapshot or clone copy capacity exhaustion: the destination
    /// lacks space for the copy (pre-check or a copy-time `ENOSPC`/`EDQUOT`).
    ResourceExhausted,
    /// E09 (#936): the live disk exists but was opened buffered while the
    /// request demands O_DIRECT. A deterministic refusal, not a transient
    /// runtime outage.
    AttachDiskBufferedIo,
    /// E09 (#936): the live disk's identity/open mode could not be established.
    AttachDiskLiveSpecUnresolved,
    /// #1251: the live disk exists but carries a different serial than the
    /// requested one; never persist the requested serial or report success.
    AttachDiskSerialMismatch,
    /// E09 (#936): an add-disk may have reached the VMM but its effect could
    /// not be verified. The device may be live; never unwind the session.
    AttachDiskLiveStateUnknown,
    /// E09 (#936): the add-disk was proven not to have reached the VMM, so
    /// the stord session was safely unwound. Distinct from a generic internal
    /// failure to make the cleanup evidence explicit.
    AttachDiskNotApplied,
    /// ADR-053 O2c: the live NIC spec could not be resolved from `vm.info`.
    AttachNetLiveSpecUnresolved,
    /// ADR-053 O2c: a network hot-add outcome could not be verified.
    AttachNetLiveStateUnknown,
    /// ADR-053 O2c: a network hot-add was proven not applied.
    AttachNetNotApplied,
    /// Issue #1249: NMI injection requires the target VM to have durable
    /// desired and observed power state Running.
    InjectNmiVmNotRunning,
    /// Issue #1249: NMI injection requires explicit observed power-state
    /// evidence; an unobserved VM fails closed.
    InjectNmiVmStateUnobserved,
    /// Issue #1249: NMI injection target VM is missing.
    InjectNmiVmNotFound,
    /// #1213: stopped-VM ISO media/boot-order edit refused because the VM is
    /// not durably stopped (unexpected runnable state at execution time).
    IsoMediaVmNotStopped,
    /// #1213: observed power state was unavailable while revalidating a
    /// stopped-only media/boot-order edit.
    IsoMediaVmStateUnobserved,
    /// #1213: ISO media detach refused because boot_order still references it.
    IsoMediaDetachReferencedByBootOrder,
    /// #1213: ordinary storage disk detach refused because boot_order still
    /// references the attachment.
    StorageDetachReferencedByBootOrder,
    /// #1213: ISO media path/allowlist/regular-file/ISO-signature refusal.
    IsoMediaInvalid,
    /// #1213: firmware boot-order edit refused on a non-stopped VM.
    BootOrderVmNotStopped,
    /// #1213: firmware boot-order edit refused without observed stopped state.
    BootOrderVmStateUnobserved,
    /// #1213: non-empty boot-order edit refused for direct-kernel boot.
    BootOrderDirectKernelUnsupported,
    /// #1036/#1032: the create reached the hypervisor and materialised the
    /// VMM and its attached storage, but the subsequent boot did not execute.
    /// Distinct from `Internal`: the control plane must NOT treat the boot
    /// volume as never-materialised and detach it, because the agent retains
    /// the VMM and open volume session for an explicit delete/retry.
    BootDidNotExecute,
    /// #1032: the firmware-boot image-shape preflight proved the raw boot
    /// image has no EFI system partition. A deterministic refusal that occurs
    /// before the VMM process or its API socket is created; any prepared
    /// runtime dir and volume/NIC sessions are unwound.
    BootArtifactMissingEsp,
    /// #1032: the firmware-boot image-shape preflight could not inspect the
    /// image (unreadable or malformed partition table) and no other disk
    /// exposed an ESP. Fail closed; the image shape is unknown, so no VMM is
    /// created.
    BootArtifactProbeFailed,
    /// ADR-022: the exact referenced boot artifact is not materialized in the
    /// node-local managed store. Deterministic pre-VMM refusal; never fallback.
    BootArtifactUnavailable,
    /// ADR-022: a boot artifact or boot-set manifest failed size/digest
    /// verification. Deterministic pre-VMM refusal; never fallback.
    BootArtifactDigestMismatch,
    /// ADR-022: the referenced boot artifact set manifest is absent locally.
    BootArtifactSetMissing,
    /// ADR-022: boot artifact architecture differs from the execution host.
    BootArchitectureMismatch,
    /// ADR-022: a managed v1 boot payload is missing its durable boot identity
    /// sidecar. Deterministic pre-VMM refusal; never fallback.
    BootIdentityMissing,
    /// ADR-022: the durable boot identity sidecar is corrupt, malformed, or
    /// unsafe (oversized/symlinked/non-regular). Deterministic refusal.
    BootIdentityInvalid,
    /// ADR-022: the persisted platform identity disagrees with the durable
    /// boot identity. Deterministic refusal; never fallback.
    BootIdentityMismatch,
    /// ADR-022: the persisted boot payload disagrees with the durable boot
    /// identity (kernel/firmware/initramfs/cmdline/path). Never fallback.
    BootPayloadMismatch,
    /// ADR-022: a snapshot restore's config disagrees with the authorized
    /// persisted configuration before any side effect.
    BootSnapshotMismatch,
    /// #1204 B4.2: the default-off internal live-compute execution gate or
    /// runtime support proof is absent. Deterministic pre-send refusal with no
    /// VMM/config side effect.
    LiveComputeUpdateFeatureDisabled,
    LiveComputeUpdateSupportUnproven,
    LiveComputeUpdateCasRequired,
    LiveComputeUpdateReservationRequired,
    LiveComputeUpdateReservationMismatch,
    LiveComputeUpdateShrinkUnsupported,
    LiveComputeUpdateOutOfReservation,
    LiveComputeUpdateMethodUnsupported,
    LiveComputeUpdateUnresolvedProgress,
    LiveComputeUpdateStateUnsupported,
    LiveComputeUpdateGranularityUnproven,
    /// #1204 B4.2: at least one live-compute dimension was confirmed and
    /// persisted while another required dimension could not be applied. A
    /// non-terminal, inspectable partial outcome; same-operation retry
    /// converges only the remaining dimension.
    LiveComputeUpdatePartial,
    /// The runtime issued a side effect whose outcome could not be determined
    /// (for example a timeout or connection loss after a hypervisor resize
    /// request, or an unverifiable post-write state). The operation must stay
    /// non-terminal for inspection rather than being marked Failed and blindly
    /// retried.
    Ambiguous,
    /// Contract migration refusals preserved through the Core executor
    /// boundary. Only the normative `chv-live-migration-v1` codes are carried;
    /// none changes an existing `RuntimeFailure` meaning.
    MigrationInProgress,
    MigrationPreconditionFailed,
    MigrationLeaseConflict,
    MigrationDestConflict,
    MigrationNetworkUnisolated,
    MigrationDestCapacity,
    /// Existing live-migration contract preflight refusals preserved verbatim
    /// so the runtime never collapses a deterministic disk/network refusal
    /// into a generic conflict.
    MigrationUnsupportedLocalStorage,
    MigrationUnsupportedQcow2,
    MigrationVolumeReadOnly,
    MigrationUnsupportedNetwork,
    MigrationDiskBufferedIo,
    MigrationMemoryNotShared,
    /// Post-send migration outcome unknown. Non-terminal: the executor leaves
    /// the operation running / InspectRequired and never retries or resumes
    /// the source.
    MigrationCutoverUnknown,
    /// Destination activation/promotion failed or timed out after cutover.
    /// Non-terminal NeedsAttention/InspectRequired, never rollback/resume.
    MigrationActivationFailed,
    /// Typed ADR-033 signal that send failed and Cloud Hypervisor resumed the
    /// source. Clears source intent only under explicit proof/recovery rules;
    /// never an implicit source-start authorization.
    MigrationSourceResumed,
    /// Issue #1247: a send-migration timed out under CHV's `Cancel` strategy
    /// and Cloud Hypervisor stopped the transfer and left the source running.
    /// Definite source-still-running outcome: already proven safe by the
    /// runtime, so the executor records a terminal `Failed` operation with this
    /// typed code instead of `OutcomeUnknown`/NeedsAttention.
    MigrationTimeoutCanceled,
    /// #1256 slice 2: host hugepage inventory unavailable/stale/non-OK.
    HugePageInventoryUnavailable(String),
    /// #1256 slice 2: requested size or host default hstate unsupported.
    HugePageSizeUnsupported(String),
    /// #1256 slice 2: durable reservation sum or free-page admission exhausted.
    HugePageCapacityExhausted(String),
    /// #1256 slice 2: hugepage tuning transition refused on a live/unsafe VM.
    HugePageUpdateRequiresStopped(String),
    /// #1256 slice 2: shared-migration hugepage policy unsupported (including
    /// missing capability token or same-node transfer).
    MigrationHugePageUnsupported(String),
    /// #1256 slice 2: shared-migration source/destination hugepage inventory
    /// absent, stale, withdrawn, or non-OK.
    MigrationHugePageInventoryUnavailable(String),
    /// #1256 slice 2: shared-migration inventory fast-fail or destination Core
    /// durable admission exhausted.
    MigrationHugePageCapacityExhausted(String),
    /// #1256 slice 2: source/destination hugepage policy or size divergence.
    MigrationHugePagePolicyMismatch(String),
    /// Contract §5.1 refusals added so the runtime never collapses an
    /// explicit preflight/guard failure into a generic precondition code.
    MigrationDiskSpecUnresolved,
    MigrationUnsupportedNat,
    MigrationCpuIncompatible,
    MigrationDestPathMismatch,
    MigrationPauseFirstUnsupported,
    MigrationVmUnhealthy,
    MigrationSeedLocal,
    /// ADR-056 migration memory-stream TLS preflight and runtime refusals.
    MigrationTlsUnsupported,
    MigrationTlsMaterialMissing,
    MigrationTlsMaterialInvalid,
    MigrationTlsMaterialExpired,
    MigrationTlsTrustMismatch,
    MigrationTlsHandshakeFailed,
    MigrationAntiAffinity,
    MigrationSourceUnreachable,
    MigrationDestUnreachable,
    MigrationDidNotConverge,
    RuntimeUnavailable,
    Internal,
    /// B1 (#1201) sixth-review B1/M1: a stopped-VM network attachment mutation
    /// failed and at least one caller-side rollback step also failed. Carries
    /// the original typed failure (whose public code stays authoritative) plus
    /// the original failure detail and rollback failure details so the terminal
    /// journal preserves both causes instead of collapsing to one.
    NetworkAttachmentRollbackFailed {
        original: Box<RuntimeFailure>,
        original_detail: String,
        rollback: String,
    },
    /// ADR-053 O2b review: a volume open/attach failed and the follow-up
    /// session close also failed, so a stord session/lease may leak. Carries
    /// both underlying causes and escalates the public code to retryable
    /// `RUNTIME_UNAVAILABLE` while preserving structured original/cleanup
    /// evidence in the terminal journal.
    VolumeSessionCleanupFailed {
        original: Box<RuntimeFailure>,
        original_detail: String,
        cleanup: String,
    },
}
impl RuntimeFailure {
    /// The stable public failure code carried into the Core ack/journal.
    ///
    /// Callers that need to project the code into another surface (for
    /// example the legacy reconcile path's `vm_observed_state.last_error`)
    /// use this instead of re-spelling the wire string, so the control
    /// plane's code-keyed retention cannot drift from the executor.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidRequest => "INVALID_REQUEST",
            Self::Unsupported | Self::NetworkAttachmentRequiresStoppedVm => "UNSUPPORTED",
            Self::NotFound => "NOT_FOUND",
            Self::Conflict => "CONFLICT",
            Self::SnapshotInUse => "SNAPSHOT_IN_USE",
            Self::VolumeInUse => "VOLUME_IN_USE",
            Self::VolumeGenerationMismatch => "VOLUME_GENERATION_MISMATCH",
            Self::CreateReclaimIdentityInvalid => "CREATE_RECLAIM_IDENTITY_INVALID",
            Self::CreateReclaimLocatorUnproven => "CREATE_RECLAIM_LOCATOR_UNPROVEN",
            Self::CreateReclaimGenerationInvalid => "CREATE_RECLAIM_GENERATION_INVALID",
            Self::ResizeAttachmentRequired => "RESIZE_ATTACHED_VM_REQUIRED",
            Self::ResizeAttachmentMismatch => "RESIZE_ATTACHED_VM_MISMATCH",
            Self::ResizeAttachmentAmbiguous => "RESIZE_ATTACHMENT_AMBIGUOUS",
            Self::ResizeVmNotFound => "RESIZE_VM_NOT_FOUND",
            Self::ResizeVmNotStopped => "RESIZE_VM_NOT_STOPPED",
            Self::ResizeVmStateUnobserved => "RESIZE_VM_STATE_UNOBSERVED",
            Self::ResizeVmNotRunning => "RESIZE_VM_NOT_RUNNING",
            Self::AttachOnlineFieldsInvalid => "ATTACH_ONLINE_FIELDS_INVALID",
            Self::AttachLegacyIdForbidden => "ATTACH_LEGACY_ID_FORBIDDEN",
            Self::AttachVolumeAttached => "ATTACH_VOLUME_ATTACHED",
            Self::AttachAttachmentConflict => "ATTACH_ATTACHMENT_CONFLICT",
            Self::AttachVmNotFound => "ATTACH_VM_NOT_FOUND",
            Self::AttachVmNotRunning => "ATTACH_VM_NOT_RUNNING",
            Self::AttachVmUnreachable => "ATTACH_VM_UNREACHABLE",
            Self::AttachVmStateUnobserved => "ATTACH_VM_STATE_UNOBSERVED",
            Self::ResizeStorageGrownDevicePending => "RESIZE_STORAGE_GROWN_DEVICE_PENDING",
            Self::ResourceExhausted => "RESOURCE_EXHAUSTED",
            Self::AttachDiskBufferedIo => "ATTACH_DISK_BUFFERED_IO",
            Self::AttachDiskLiveSpecUnresolved => "ATTACH_DISK_LIVE_SPEC_UNRESOLVED",
            Self::AttachDiskSerialMismatch => "ATTACH_DISK_SERIAL_MISMATCH",
            Self::AttachDiskLiveStateUnknown => "ATTACH_DISK_LIVE_STATE_UNKNOWN",
            Self::AttachDiskNotApplied => "ATTACH_DISK_NOT_APPLIED",
            Self::AttachNetLiveSpecUnresolved => "ATTACH_NET_LIVE_SPEC_UNRESOLVED",
            Self::AttachNetLiveStateUnknown => "ATTACH_NET_LIVE_STATE_UNKNOWN",
            Self::AttachNetNotApplied => "ATTACH_NET_NOT_APPLIED",
            Self::InjectNmiVmNotRunning => "INJECT_NMI_VM_NOT_RUNNING",
            Self::InjectNmiVmStateUnobserved => "INJECT_NMI_VM_STATE_UNOBSERVED",
            Self::InjectNmiVmNotFound => "INJECT_NMI_VM_NOT_FOUND",
            Self::IsoMediaVmNotStopped => "ISO_MEDIA_VM_NOT_STOPPED",
            Self::IsoMediaVmStateUnobserved => "ISO_MEDIA_VM_STATE_UNOBSERVED",
            Self::IsoMediaDetachReferencedByBootOrder => {
                "ISO_MEDIA_DETACH_REFERENCED_BY_BOOT_ORDER"
            }
            Self::StorageDetachReferencedByBootOrder => "STORAGE_DETACH_REFERENCED_BY_BOOT_ORDER",
            Self::IsoMediaInvalid => "ISO_MEDIA_INVALID",
            Self::BootOrderVmNotStopped => "BOOT_ORDER_VM_NOT_STOPPED",
            Self::BootOrderVmStateUnobserved => "BOOT_ORDER_VM_STATE_UNOBSERVED",
            Self::BootOrderDirectKernelUnsupported => "BOOT_ORDER_DIRECT_KERNEL_UNSUPPORTED",
            Self::BootDidNotExecute => "BOOT_DID_NOT_EXECUTE",
            Self::BootArtifactMissingEsp => "BOOT_ARTIFACT_MISSING_ESP",
            Self::BootArtifactProbeFailed => "BOOT_ARTIFACT_PROBE_FAILED",
            Self::BootArtifactUnavailable => "BOOT_ARTIFACT_UNAVAILABLE",
            Self::BootArtifactDigestMismatch => "BOOT_ARTIFACT_DIGEST_MISMATCH",
            Self::BootArtifactSetMissing => "BOOT_ARTIFACT_SET_MISSING",
            Self::BootArchitectureMismatch => "BOOT_ARCHITECTURE_MISMATCH",
            Self::BootIdentityMissing => "BOOT_IDENTITY_MISSING",
            Self::BootIdentityInvalid => "BOOT_IDENTITY_INVALID",
            Self::BootIdentityMismatch => "BOOT_IDENTITY_MISMATCH",
            Self::BootPayloadMismatch => "BOOT_PAYLOAD_MISMATCH",
            Self::BootSnapshotMismatch => "BOOT_SNAPSHOT_MISMATCH",
            Self::LiveComputeUpdateFeatureDisabled => "LIVE_COMPUTE_UPDATE_FEATURE_DISABLED",
            Self::LiveComputeUpdateSupportUnproven => "LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN",
            Self::LiveComputeUpdateCasRequired => "LIVE_COMPUTE_UPDATE_CAS_REQUIRED",
            Self::LiveComputeUpdateReservationRequired => {
                "LIVE_COMPUTE_UPDATE_RESERVATION_REQUIRED"
            }
            Self::LiveComputeUpdateReservationMismatch => {
                "LIVE_COMPUTE_UPDATE_RESERVATION_MISMATCH"
            }
            Self::LiveComputeUpdateShrinkUnsupported => "LIVE_COMPUTE_UPDATE_SHRINK_UNSUPPORTED",
            Self::LiveComputeUpdateOutOfReservation => "LIVE_COMPUTE_UPDATE_OUT_OF_RESERVATION",
            Self::LiveComputeUpdateMethodUnsupported => "LIVE_COMPUTE_UPDATE_METHOD_UNSUPPORTED",
            Self::LiveComputeUpdateUnresolvedProgress => "LIVE_COMPUTE_UPDATE_UNRESOLVED_PROGRESS",
            Self::LiveComputeUpdateStateUnsupported => "LIVE_COMPUTE_UPDATE_STATE_UNSUPPORTED",
            Self::LiveComputeUpdateGranularityUnproven => {
                "LIVE_COMPUTE_UPDATE_GRANULARITY_UNPROVEN"
            }
            Self::LiveComputeUpdatePartial => "LIVE_COMPUTE_UPDATE_PARTIAL",
            Self::Ambiguous => "AMBIGUOUS",
            Self::MigrationInProgress => "MIGRATION_IN_PROGRESS",
            Self::MigrationPreconditionFailed => "MIGRATION_PRECONDITION_FAILED",
            Self::MigrationLeaseConflict => "MIGRATION_LEASE_CONFLICT",
            Self::MigrationDestConflict => "MIGRATION_DEST_CONFLICT",
            Self::MigrationNetworkUnisolated => "MIGRATION_NETWORK_UNISOLATED",
            Self::MigrationDestCapacity => "MIGRATION_DEST_CAPACITY",
            Self::MigrationUnsupportedLocalStorage => "MIGRATION_UNSUPPORTED_LOCAL_STORAGE",
            Self::MigrationUnsupportedQcow2 => "MIGRATION_UNSUPPORTED_QCOW2",
            Self::MigrationVolumeReadOnly => "MIGRATION_VOLUME_READ_ONLY",
            Self::MigrationUnsupportedNetwork => "MIGRATION_UNSUPPORTED_NETWORK",
            Self::MigrationDiskBufferedIo => "MIGRATION_DISK_BUFFERED_IO",
            Self::MigrationMemoryNotShared => "MIGRATION_MEMORY_NOT_SHARED",
            Self::MigrationCutoverUnknown => "MIGRATION_CUTOVER_UNKNOWN",
            Self::MigrationActivationFailed => "MIGRATION_ACTIVATION_FAILED",
            Self::MigrationSourceResumed => "MIGRATION_SOURCE_RESUMED",
            Self::MigrationTimeoutCanceled => "MIGRATION_TIMEOUT_CANCELED",
            Self::HugePageInventoryUnavailable(_) => "HUGE_PAGE_INVENTORY_UNAVAILABLE",
            Self::HugePageSizeUnsupported(_) => "HUGE_PAGE_SIZE_UNSUPPORTED",
            Self::HugePageCapacityExhausted(_) => "HUGE_PAGE_CAPACITY_EXHAUSTED",
            Self::HugePageUpdateRequiresStopped(_) => "HUGE_PAGE_UPDATE_REQUIRES_STOPPED",
            Self::MigrationHugePageUnsupported(_) => "MIGRATION_HUGE_PAGE_UNSUPPORTED",
            Self::MigrationHugePageInventoryUnavailable(_) => {
                "MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE"
            }
            Self::MigrationHugePageCapacityExhausted(_) => "MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED",
            Self::MigrationHugePagePolicyMismatch(_) => "MIGRATION_HUGE_PAGE_POLICY_MISMATCH",
            Self::MigrationDiskSpecUnresolved => "MIGRATION_DISK_SPEC_UNRESOLVED",
            Self::MigrationUnsupportedNat => "MIGRATION_UNSUPPORTED_NAT",
            Self::MigrationCpuIncompatible => "MIGRATION_CPU_INCOMPATIBLE",
            Self::MigrationDestPathMismatch => "MIGRATION_DEST_PATH_MISMATCH",
            Self::MigrationPauseFirstUnsupported => "MIGRATION_PAUSE_FIRST_UNSUPPORTED",
            Self::MigrationVmUnhealthy => "MIGRATION_VM_UNHEALTHY",
            Self::MigrationSeedLocal => "MIGRATION_SEED_LOCAL",
            Self::MigrationTlsUnsupported => "MIGRATION_TLS_UNSUPPORTED",
            Self::MigrationTlsMaterialMissing => "MIGRATION_TLS_MATERIAL_MISSING",
            Self::MigrationTlsMaterialInvalid => "MIGRATION_TLS_MATERIAL_INVALID",
            Self::MigrationTlsMaterialExpired => "MIGRATION_TLS_MATERIAL_EXPIRED",
            Self::MigrationTlsTrustMismatch => "MIGRATION_TLS_TRUST_MISMATCH",
            Self::MigrationTlsHandshakeFailed => "MIGRATION_TLS_HANDSHAKE_FAILED",
            Self::MigrationAntiAffinity => "MIGRATION_ANTI_AFFINITY",
            Self::MigrationSourceUnreachable => "MIGRATION_SOURCE_UNREACHABLE",
            Self::MigrationDestUnreachable => "MIGRATION_DEST_UNREACHABLE",
            Self::MigrationDidNotConverge => "MIGRATION_DID_NOT_CONVERGE",
            Self::RuntimeUnavailable => "RUNTIME_UNAVAILABLE",
            Self::Internal => "INTERNAL",
            Self::NetworkAttachmentRollbackFailed { original, .. } => original.code(),
            Self::VolumeSessionCleanupFailed { .. } => "RUNTIME_UNAVAILABLE",
        }
    }

    fn into_json(self) -> serde_json::Value {
        match self {
            Self::HugePageInventoryUnavailable(reason) => {
                serde_json::json!({"code": "HUGE_PAGE_INVENTORY_UNAVAILABLE", "reason": reason})
            }
            Self::HugePageSizeUnsupported(reason) => {
                serde_json::json!({"code": "HUGE_PAGE_SIZE_UNSUPPORTED", "reason": reason})
            }
            Self::HugePageCapacityExhausted(reason) => {
                serde_json::json!({"code": "HUGE_PAGE_CAPACITY_EXHAUSTED", "reason": reason})
            }
            Self::HugePageUpdateRequiresStopped(reason) => {
                serde_json::json!({"code": "HUGE_PAGE_UPDATE_REQUIRES_STOPPED", "reason": reason})
            }
            Self::MigrationHugePageUnsupported(reason) => {
                serde_json::json!({"code": "MIGRATION_HUGE_PAGE_UNSUPPORTED", "reason": reason})
            }
            Self::MigrationHugePageInventoryUnavailable(reason) => serde_json::json!({
                "code": "MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE",
                "reason": reason
            }),
            Self::MigrationHugePageCapacityExhausted(reason) => serde_json::json!({
                "code": "MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED",
                "reason": reason
            }),
            Self::MigrationHugePagePolicyMismatch(reason) => serde_json::json!({
                "code": "MIGRATION_HUGE_PAGE_POLICY_MISMATCH",
                "reason": reason
            }),
            Self::NetworkAttachmentRequiresStoppedVm => serde_json::json!({
                "code": self.code(),
                "reason": "stop the VM or wait for live NIC hot-plug",
            }),
            Self::ResizeStorageGrownDevicePending => serde_json::json!({
                "code": self.code(),
                "reason": "storage carrier was grown to the requested size but the live device resize was proven not applied; retry the same operation to retry only the device step",
                "partial": true,
                "storage_grown": true,
                "device_pending": true,
            }),
            Self::LiveComputeUpdatePartial => serde_json::json!({
                "code": self.code(),
                "reason": "at least one live compute dimension was confirmed and persisted while another required dimension was refused before send; retry the same operation to converge only the remaining dimension",
                "partial": true,
            }),
            Self::LiveComputeUpdateSupportUnproven => serde_json::json!({
                "code": self.code(),
                "reason": "live compute update support proof is absent or unproven on this runtime; no VMM or persisted-config side effect was performed",
            }),
            Self::NetworkAttachmentRollbackFailed {
                original,
                original_detail,
                rollback,
            } => {
                let code = original.code();
                let original_error = original.into_json();
                let reason = match original_error.get("reason").and_then(|v| v.as_str()) {
                    Some(reason) => format!(
                        "original failure ({code}): {original_detail} ({reason}); rollback also failed: {rollback}"
                    ),
                    None => format!(
                        "original failure ({code}): {original_detail}; rollback also failed: {rollback}"
                    ),
                };
                serde_json::json!({
                    "code": code,
                    "reason": reason,
                    "rollback_failed": true,
                    "original_error": original_error,
                    "rollback_failures": rollback,
                })
            }
            Self::VolumeSessionCleanupFailed {
                original,
                original_detail,
                cleanup,
            } => {
                let original_code = original.code();
                let original_error = original.into_json();
                let reason = match original_error.get("reason").and_then(|v| v.as_str()) {
                    Some(reason) => format!(
                        "original failure ({original_code}): {original_detail} ({reason}); session close also failed: {cleanup}"
                    ),
                    None => format!(
                        "original failure ({original_code}): {original_detail}; session close also failed: {cleanup}"
                    ),
                };
                serde_json::json!({
                    "code": "RUNTIME_UNAVAILABLE",
                    "reason": reason,
                    "session_cleanup_failed": true,
                    "original_error": original_error,
                    "cleanup_failures": cleanup,
                })
            }
            _ => serde_json::json!({"code": self.code()}),
        }
    }
}

#[async_trait]
pub trait CoreVmRuntime: Send + Sync + 'static {
    async fn execute(
        &self,
        operation: OperationJournalEntry,
    ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure>;

    /// Binds the durable Core authority handle used by the migration effector
    /// for source-intent/send/listener/activation markers. Default is a
    /// no-op for simple runtimes that never handle migration operations.
    async fn bind_migration_authority(&self, _authority: cellhv_core_operations::AuthorityHandle) {}

    /// #1204 B4.2 default-false internal live-compute execution support
    /// report. The executor re-checks this under the operation claim before
    /// dispatching a live compute update. Simple/fake runtimes default false.
    fn live_compute_update_support(&self) -> bool {
        false
    }
}

#[derive(Debug, Error)]
pub enum ExecutorError {
    #[error("executor concurrency must be greater than zero")]
    InvalidConcurrency,
    #[error("executor queue capacity must be greater than zero")]
    InvalidQueueCapacity,
    #[error("executor is closed")]
    Closed,
    #[error(transparent)]
    Authority(#[from] cellhv_core_operations::AuthorityActorError),
    #[error("executor task failed: {0}")]
    Join(#[from] JoinError),
    #[error("executor drain exceeded {budget:?}; in-flight tasks were cancelled")]
    DrainTimedOut { budget: Duration },
    #[error("executor terminated after a task failure: {fatality:?}")]
    Fatal { fatality: ExecutorFatality },
}

pub type Result<T> = std::result::Result<T, ExecutorError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionFailureCode {
    ClaimAmbiguous,
    ClaimReplay,
    FinishAmbiguous,
    ResultInvalid,
    TaskPanicked,
    TaskCancelled,
    VmQuarantined,
    RuntimeAmbiguous,
    MigrationCutoverUnknown,
    MigrationActivationFailed,
    RuntimeLiveComputePartial,
    RuntimeLiveComputeRetryDeferred,
}

impl ExecutionFailureCode {
    /// Stable wire string recorded in recovery evidence when the executor
    /// abandons an operation.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ClaimAmbiguous => "CLAIM_AMBIGUOUS",
            Self::ClaimReplay => "CLAIM_REPLAY",
            Self::FinishAmbiguous => "FINISH_AMBIGUOUS",
            Self::ResultInvalid => "RESULT_INVALID",
            Self::TaskPanicked => "TASK_PANICKED",
            Self::TaskCancelled => "TASK_CANCELLED",
            Self::VmQuarantined => "VM_QUARANTINED",
            Self::RuntimeAmbiguous => "RUNTIME_AMBIGUOUS",
            Self::MigrationCutoverUnknown => "MIGRATION_CUTOVER_UNKNOWN",
            Self::MigrationActivationFailed => "MIGRATION_ACTIVATION_FAILED",
            Self::RuntimeLiveComputePartial => "RUNTIME_LIVE_COMPUTE_PARTIAL",
            Self::RuntimeLiveComputeRetryDeferred => "RUNTIME_LIVE_COMPUTE_RETRY_DEFERRED",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionFailure {
    pub operation_id: Option<OperationId>,
    /// The operation subject the failed operation targeted (quarantine +
    /// operator context). VM operations quarantine their VM; volume
    /// operations quarantine only their volume.
    pub subject: OperationSubject,
    pub code: ExecutionFailureCode,
}

impl ExecutionFailure {
    pub fn vm_id(&self) -> Option<&VmId> {
        self.subject.vm_id()
    }
}

/// Why the executor terminated and can no longer execute anything: a task
/// failed catastrophically (panic or cancellation) and the scheduler closed
/// ingress for every VM. Surfaced through [`ExecutorError::Fatal`] so the
/// composition fails the process for supervisor restart instead of silently
/// not executing while the authority keeps accepting operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutorFatality {
    pub code: ExecutionFailureCode,
    pub operation_id: Option<OperationId>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecutionReport {
    pub acquired: usize,
    pub claim_replays: usize,
    /// Claims terminally refused by a claim-time fence (#368 C1
    /// create-vs-tombstone): the operation was already terminal-failed by
    /// the store when claimed, so no runtime effect ran. Counted for
    /// visibility; never a failure and never quarantine-worthy.
    pub claim_refusals: usize,
    pub completed: usize,
    pub failures: Vec<ExecutionFailure>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestartScheduleReport {
    pub scheduled: Vec<OperationId>,
    pub inspect_required: Vec<OperationId>,
    pub quarantined: Vec<OperationId>,
    pub capacity_reached: bool,
}

struct Work {
    operation_id: OperationId,
    subject: OperationSubject,
    /// Every subject whose single-writer lock this work holds. A clone holds
    /// both its target and its source volume, not just the journal subject.
    locks: Vec<OperationSubject>,
    attempt_token: AttemptToken,
    _permit: OwnedSemaphorePermit,
}

/// The lock set an entry needs: the canonical command's subjects (a clone
/// includes its source) plus the journal subject as a safety union when the
/// request envelope cannot be parsed.
///
/// The fallback locks only the journal subject (a clone's target). E04 makes
/// that safe by construction: the runtime de-envelopes the request before any
/// effect and returns `InvalidRequest` for a value that is not the canonical
/// envelope, so an unparseable clone can never read the source at all. The
/// only effect-free execution this fallback can admit is the typed refusal;
/// the runtime-side `unparseable_clone_envelope_has_no_side_effects` test pins
/// that invariant (zero controller calls), and E04 clone execution always
/// arrives through a canonical envelope whose `lock_subjects` contains BOTH
/// source and target.
fn lock_subjects_for_entry(entry: &OperationJournalEntry) -> Vec<OperationSubject> {
    let parsed = CanonicalRequest::try_from_value(&entry.request);
    // Cancellation is an effect-free control that must run while the matching
    // migration role holds the VM single-writer lock; it therefore takes no
    // exclusive subject lock even though the journal subject is the VM.
    if let Ok(Some(request)) = &parsed {
        if matches!(
            request.command,
            cellhv_core_operations::MutationCommand::CancelMigration { .. }
        ) {
            return Vec::new();
        }
    }
    let mut locks = match parsed {
        Ok(Some(request)) => request.command.lock_subjects(),
        _ => vec![entry.operation.subject.clone()],
    };
    if !locks.contains(&entry.operation.subject) {
        locks.push(entry.operation.subject.clone());
    }
    // Canonical acquisition order for every multi-subject operation (attach/
    // detach, clone, snapshot/delete) so overlapping locks cannot deadlock.
    locks.sort();
    locks.dedup();
    locks
}

type TokenFactory = Arc<dyn Fn() -> AttemptToken + Send + Sync>;

#[allow(
    clippy::expect_used,
    reason = "the fallback VM id is a non-empty printable ASCII identifier"
)]
fn unknown_vm_subject() -> OperationSubject {
    OperationSubject::Vm(VmId::new("vm-unknown").expect("fallback vm id is valid"))
}

/// Failure containment by operation subject, split by lifetime. VM subjects
/// keep the existing per-VM quarantine; volume subjects (snapshot/clone)
/// quarantine only that volume and never serialize behind unrelated VMs.
///
/// - `failure` is sticky: an ambiguous claim/finish must never be retried
///   in-process. An entry is released only when its operation reached a
///   terminal status in the journal (normally: the operator resolved the
///   InspectRequired operation the abandonment marking produced) — the
///   ambiguity is then decided and new work for the VM may run. Entries
///   whose op is still claimable (`Ready`: the ambiguous claim never took)
///   or invisible (`running` without a marker: the best-effort abandonment
///   marking failed) stay quarantined until a process restart re-derives
///   everything from the journal.
/// - `sticky` holds vm-only entries (no resolvable operation): never
///   released in-process.
/// - `inspect` is re-derived from the journal on every scan: a VM is
///   restart-quarantined exactly while it has an unresolved `InspectRequired`
///   operation, so an operator resolution un-quarantines the VM on the next
///   scan instead of poisoning it for the process lifetime.
#[derive(Default)]
struct QuarantineState {
    failure: Mutex<HashMap<OperationSubject, Vec<OperationId>>>,
    sticky: Mutex<HashSet<OperationSubject>>,
    inspect: Mutex<HashSet<OperationSubject>>,
}

/// One `QuarantineState` failure entry's release rule, evaluated by
/// [`QuarantineState::reconcile_failures`] each scan: `dispositions` is the
/// current incomplete-snapshot disposition per operation; `statuses` carries
/// point-looked-up statuses for entries whose op is absent from that
/// snapshot (a `running` op without the restart marker is excluded from the
/// snapshot — see `OperationService::restart_operations`).
fn failure_entry_keeps(
    operation_id: &OperationId,
    dispositions: &HashMap<OperationId, RestartDisposition>,
    statuses: &HashMap<OperationId, OperationStatus>,
    rearmed_operations: &HashSet<OperationId>,
) -> bool {
    match dispositions.get(operation_id) {
        // Still visibly interrupted: keep quarantining.
        Some(RestartDisposition::InspectRequired) => true,
        // The ambiguous claim never took and the op is claimable again: the
        // ambiguity is unresolved and the op must not be retried
        // in-process — keep until restart. The exception is an explicit
        // same-operation retry that rearmed a durable partial live-compute
        // outcome: the operator asked for that exact operation to run again,
        // so its prior InspectRequired failure quarantine may be released.
        Some(RestartDisposition::Ready) => !rearmed_operations.contains(operation_id),
        // Terminal in the snapshot: released. (Defensive arm: the real
        // snapshot source — `list_incomplete_execution_operations` — only
        // carries `accepted`/`running` ops, so a Terminal disposition
        // cannot appear today; the release path that actually fires is the
        // `None` + terminal point-lookup below. Kept so a future snapshot
        // source that includes terminal dispositions behaves correctly.)
        Some(RestartDisposition::Terminal) => false,
        // Absent from the incomplete snapshot: released only when the
        // journal says the op reached a terminal status (the operator
        // resolved it, or it finished while we were not scanning). A
        // `running` op absent here is unmarked — the best-effort
        // abandonment marking failed — and an unknown status is treated the
        // same: keep until restart.
        None => !matches!(
            statuses.get(operation_id),
            Some(
                OperationStatus::Succeeded | OperationStatus::Failed | OperationStatus::Unsupported
            )
        ),
    }
}

impl QuarantineState {
    fn contains(&self, subject: &OperationSubject) -> bool {
        self.sticky
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(subject)
            || self
                .failure
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(subject)
            || self
                .inspect
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(subject)
    }

    fn record_failure(&self, subject: OperationSubject, operation_id: Option<OperationId>) {
        match operation_id {
            Some(operation_id) => {
                let mut failure = self.failure.lock().unwrap_or_else(|e| e.into_inner());
                let entries = failure.entry(subject).or_default();
                if !entries.contains(&operation_id) {
                    entries.push(operation_id);
                }
            }
            None => {
                self.sticky
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(subject);
            }
        }
    }

    /// Operation ids behind `failure` entries (for the per-scan status
    /// pre-fetch of entries whose op left the incomplete snapshot).
    fn failure_operation_ids(&self) -> Vec<OperationId> {
        self.failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .flatten()
            .cloned()
            .collect()
    }

    /// Releases `failure` entries whose operation reached a terminal status
    /// in the journal. See [`failure_entry_keeps`] for the release rule.
    fn reconcile_failures(
        &self,
        dispositions: &HashMap<OperationId, RestartDisposition>,
        statuses: &HashMap<OperationId, OperationStatus>,
        rearmed_operations: &HashSet<OperationId>,
    ) {
        let mut failure = self.failure.lock().unwrap_or_else(|e| e.into_inner());
        failure.retain(|_subject, entries| {
            entries.retain(|operation_id| {
                failure_entry_keeps(operation_id, dispositions, statuses, rearmed_operations)
            });
            !entries.is_empty()
        });
    }

    fn set_inspect(&self, subjects: HashSet<OperationSubject>) {
        *self.inspect.lock().unwrap_or_else(|e| e.into_inner()) = subjects;
    }
}

/// Upper bound on the retained failure-event ring: a composition that never
/// drains must not grow executor memory without limit.
const MAX_FAILURE_EVENTS: usize = 256;

/// Owns one bounded execution scheduler. Explicit shutdown is required to
/// establish the executor-before-authority shutdown ordering contract.
pub struct JournalExecutor {
    sender: Option<mpsc::Sender<Work>>,
    execution: ExecutionHandle,
    scheduled: Arc<Mutex<HashSet<OperationId>>>,
    quarantined: Arc<QuarantineState>,
    capacity: Arc<Semaphore>,
    scan_lock: tokio::sync::Mutex<()>,
    token_factory: TokenFactory,
    fatality: Arc<Mutex<Option<ExecutorFatality>>>,
    task: Option<tokio::task::JoinHandle<ExecutionReport>>,
    /// Bounded ring of recent in-process execution failures, drained by the
    /// composition (runtime-owner) for logging/telemetry: this crate is
    /// runtime-neutral and holds no logging facade (architecture guard).
    failure_events: Arc<Mutex<VecDeque<ExecutionFailure>>>,
    /// #1204 B4.2 default-false internal live-compute execution gate. The
    /// scheduler re-checks this plus the runtime support proof under the
    /// operation claim before dispatching any live compute update.
    live_compute_update_support: Arc<AtomicBool>,
}

impl JournalExecutor {
    pub fn start(
        execution: ExecutionHandle,
        runtime: Arc<dyn CoreVmRuntime>,
        concurrency: usize,
        queue_capacity: usize,
    ) -> Result<Self> {
        Self::start_with_token_factory(
            execution,
            runtime,
            concurrency,
            queue_capacity,
            Arc::new(|| {
                #[allow(
                    clippy::unwrap_used,
                    reason = "a UUID v7 string is non-empty, bounded, and printable ASCII"
                )]
                let token = AttemptToken::new(uuid::Uuid::now_v7().to_string()).unwrap();
                token
            }),
        )
    }

    fn start_with_token_factory(
        execution: ExecutionHandle,
        runtime: Arc<dyn CoreVmRuntime>,
        concurrency: usize,
        queue_capacity: usize,
        token_factory: TokenFactory,
    ) -> Result<Self> {
        if concurrency == 0 {
            return Err(ExecutorError::InvalidConcurrency);
        }
        if queue_capacity == 0 {
            return Err(ExecutorError::InvalidQueueCapacity);
        }
        let (sender, receiver) = mpsc::channel(queue_capacity);
        let quarantined = Arc::new(QuarantineState::default());
        let fatality: Arc<Mutex<Option<ExecutorFatality>>> = Arc::new(Mutex::new(None));
        let capacity = Arc::new(Semaphore::new(queue_capacity));
        let scheduled: Arc<Mutex<HashSet<OperationId>>> = Arc::new(Mutex::new(HashSet::new()));
        let failure_events: Arc<Mutex<VecDeque<ExecutionFailure>>> =
            Arc::new(Mutex::new(VecDeque::new()));
        let live_compute_update_support = Arc::new(AtomicBool::new(false));
        let task = tokio::spawn(run_scheduler(
            receiver,
            execution.clone(),
            runtime,
            concurrency,
            SchedulerState {
                scheduled: scheduled.clone(),
                quarantined: quarantined.clone(),
                fatality: fatality.clone(),
                failure_events: Arc::clone(&failure_events),
                live_compute_update_support: Arc::clone(&live_compute_update_support),
            },
        ));
        Ok(Self {
            sender: Some(sender),
            execution,
            scheduled,
            quarantined,
            capacity,
            scan_lock: tokio::sync::Mutex::new(()),
            token_factory,
            fatality,
            task: Some(task),
            failure_events,
            live_compute_update_support,
        })
    }

    /// #1204 B4.2 internal default-false live-compute execution gate. Default
    /// false refuses live compute intents terminally under the operation claim
    /// before runtime dispatch. Production never enables this in B4.2; tests
    /// opt in explicitly. No public capability token or advertisement.
    pub fn set_live_compute_update_support(&self, supported: bool) {
        self.live_compute_update_support
            .store(supported, Ordering::SeqCst);
    }

    /// Whether the internal live-compute execution gate is currently enabled.
    pub fn live_compute_update_support(&self) -> bool {
        self.live_compute_update_support.load(Ordering::SeqCst)
    }

    /// Scans the durable journal in authority order. This is the only ingress.
    pub async fn scan_ready(&self) -> Result<RestartScheduleReport> {
        // A terminated scheduler is fatal, not retryable: every later scan
        // would fail while the authority keeps accepting operations.
        if let Some(fatality) = self
            .fatality
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Err(ExecutorError::Fatal { fatality });
        }
        let _scan = self.scan_lock.lock().await;
        let mut report = RestartScheduleReport::default();
        let restart_snapshot = self.execution.restart_operations().await?;
        // Bounded bookkeeping: `scheduled` must only ever hold operations the
        // scheduler is still driving. Every scan prunes it to the set the
        // authority reports as Ready — exactly the operations that could be
        // (re)admitted. Operations that are Running/InspectRequired are already
        // claimed by the scheduler (execute_one only ever reaches a terminal or
        // quarantined state; it never reverts a claimed op to Ready — see
        // execute_one/merge_outcome), so dropping them from `scheduled` cannot
        // cause a duplicate admission. Without this prune, the always-on
        // production poller would grow `scheduled` unboundedly over the
        // lifetime of the node.
        let mut ready_ids: HashSet<OperationId> = HashSet::new();
        let mut inspect_subjects: HashSet<OperationSubject> = HashSet::new();
        let mut dispositions: HashMap<OperationId, RestartDisposition> = HashMap::new();
        let mut rearmed_operations: HashSet<OperationId> = HashSet::new();
        for restart in &restart_snapshot {
            dispositions.insert(restart.entry.operation.id.clone(), restart.disposition);
            if restart.rearmed {
                rearmed_operations.insert(restart.entry.operation.id.clone());
            }
            match restart.disposition {
                RestartDisposition::Ready => {
                    ready_ids.insert(restart.entry.operation.id.clone());
                }
                RestartDisposition::InspectRequired => {
                    for subject in lock_subjects_for_entry(&restart.entry) {
                        inspect_subjects.insert(subject);
                    }
                    report
                        .inspect_required
                        .push(restart.entry.operation.id.clone());
                }
                RestartDisposition::Terminal => {}
            }
        }
        // Release failure quarantines whose operation reached a terminal
        // status (normally: the operator resolved the InspectRequired
        // operation). Entries whose op left the incomplete snapshot need a
        // point lookup to distinguish "resolved" from "running without a
        // marker" (the latter must stay quarantined — see
        // failure_entry_keeps).
        let mut statuses: HashMap<OperationId, OperationStatus> = HashMap::new();
        for operation_id in self.quarantined.failure_operation_ids() {
            if !dispositions.contains_key(&operation_id) {
                if let Ok(entry) = self.execution.operation(operation_id.clone()).await {
                    statuses.insert(operation_id, entry.operation.status);
                }
            }
        }
        self.quarantined
            .reconcile_failures(&dispositions, &statuses, &rearmed_operations);
        // Re-derive the restart quarantine from the current snapshot: a
        // subject is quarantined exactly while it has an unresolved
        // InspectRequired operation, so an operator resolution un-quarantines
        // the subject on the next scan. (An in-flight operation of the live process is not
        // classified InspectRequired — see OperationService::restart_operations
        // — so this cannot quarantine a VM whose operation is executing.)
        self.quarantined.set_inspect(inspect_subjects);
        for restart in restart_snapshot {
            match restart.disposition {
                RestartDisposition::Ready => {
                    let id = restart.entry.operation.id.clone();
                    let subject = restart.entry.operation.subject.clone();
                    let locks = lock_subjects_for_entry(&restart.entry);
                    if locks.iter().any(|lock| self.quarantined.contains(lock)) {
                        report.quarantined.push(id);
                        continue;
                    }
                    if self
                        .scheduled
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .contains(&id)
                    {
                        continue;
                    }
                    let permit = match self.capacity.clone().try_acquire_owned() {
                        Ok(permit) => permit,
                        Err(_) => {
                            report.capacity_reached = true;
                            break;
                        }
                    };
                    self.schedule(id.clone(), subject, locks, permit)?;
                    report.scheduled.push(id);
                }
                RestartDisposition::InspectRequired => {
                    // Quarantined via set_inspect in the first pass.
                }
                RestartDisposition::Terminal => {}
            }
        }
        self.scheduled
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|id| ready_ids.contains(id));
        Ok(report)
    }

    fn schedule(
        &self,
        operation_id: OperationId,
        subject: OperationSubject,
        locks: Vec<OperationSubject>,
        permit: OwnedSemaphorePermit,
    ) -> Result<()> {
        let sender = self.sender.as_ref().ok_or(ExecutorError::Closed)?;
        {
            let mut scheduled = self.scheduled.lock().unwrap_or_else(|e| e.into_inner());
            scheduled.insert(operation_id.clone());
        }
        let work = Work {
            operation_id: operation_id.clone(),
            subject,
            locks,
            attempt_token: (self.token_factory)(),
            _permit: permit,
        };
        if let Err(error) = sender.try_send(work) {
            self.scheduled
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&operation_id);
            return match error {
                mpsc::error::TrySendError::Full(_) => {
                    unreachable!("permit bounds channel admission")
                }
                mpsc::error::TrySendError::Closed(_) => Err(ExecutorError::Closed),
            };
        }
        Ok(())
    }

    /// Drains and returns recent in-process execution failures (bounded
    /// ring; see [`MAX_FAILURE_EVENTS`]). The composition logs these with
    /// full context at its boundary — this crate holds no logging facade.
    pub fn drain_failure_events(&self) -> Vec<ExecutionFailure> {
        let mut events = self
            .failure_events
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        events.drain(..).collect()
    }

    pub async fn shutdown(mut self) -> Result<ExecutionReport> {
        self.close_ingress();
        let task = self.task.take().ok_or(ExecutorError::Closed)?;
        Ok(task.await?)
    }

    /// Graceful shutdown bounded by `budget`, as used by production
    /// compositions. If the scheduler fails to drain within the budget (for
    /// example a wedged runtime), the scheduler task is explicitly cancelled so
    /// the executor stops issuing any further claim/finish RPCs — a task still
    /// talking to a gone authority actor would be a second, unaccounted
    /// effector. Note the boundary of this guarantee: cancellation stops the
    /// executor *task*; a runtime effect that was already initiated is not
    /// rolled back by the executor and is reconciled through the operation's
    /// `InspectRequired` disposition on restart (see
    /// `chv-agent-runtime-ch` for the process-lifecycle counterpart).
    /// Acquired-but-unfinished operations remain `Running` and therefore
    /// `InspectRequired` after restart (the documented crash semantics).
    /// Returns [`ExecutorError::DrainTimedOut`] when the budget expires.
    pub async fn shutdown_bounded(mut self, budget: Duration) -> Result<ExecutionReport> {
        self.close_ingress();
        let task = self.task.take().ok_or(ExecutorError::Closed)?;
        let deadline = tokio::time::Instant::now() + budget;
        loop {
            if task.is_finished() {
                return task.await.map_err(ExecutorError::Join);
            }
            if tokio::time::Instant::now() >= deadline {
                task.abort();
                match task.await {
                    Err(error) if error.is_cancelled() => {
                        return Err(ExecutorError::DrainTimedOut { budget });
                    }
                    Err(error) => return Err(ExecutorError::Join(error)),
                    Ok(_) => return Err(ExecutorError::DrainTimedOut { budget }),
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    pub fn close_ingress(&mut self) {
        drop(self.sender.take());
    }

    /// Cancels in-flight tasks. Any acquired operation remains Running; it
    /// becomes `InspectRequired` only via the abandonment marker or the next
    /// startup classification.
    pub async fn abort(mut self) -> Result<()> {
        drop(self.sender.take());
        let task = self.task.take().ok_or(ExecutorError::Closed)?;
        task.abort();
        match task.await {
            Err(error) if error.is_cancelled() => Ok(()),
            Err(error) => Err(ExecutorError::Join(error)),
            Ok(_) => Ok(()),
        }
    }
}

impl Drop for JournalExecutor {
    fn drop(&mut self) {
        drop(self.sender.take());
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Shared scheduler state handed to the background task (mirrors the
/// `JournalExecutor` fields).
struct SchedulerState {
    scheduled: Arc<Mutex<HashSet<OperationId>>>,
    quarantined: Arc<QuarantineState>,
    fatality: Arc<Mutex<Option<ExecutorFatality>>>,
    failure_events: Arc<Mutex<VecDeque<ExecutionFailure>>>,
    live_compute_update_support: Arc<AtomicBool>,
}

async fn run_scheduler(
    mut receiver: mpsc::Receiver<Work>,
    execution: ExecutionHandle,
    runtime: Arc<dyn CoreVmRuntime>,
    concurrency: usize,
    state: SchedulerState,
) -> ExecutionReport {
    let SchedulerState {
        scheduled,
        quarantined,
        fatality,
        failure_events,
        live_compute_update_support,
    } = state;
    let mut report = ExecutionReport::default();
    let mut pending = VecDeque::new();
    // Serialization is per lock subject set: two operations sharing any VM or
    // volume lock serialize (a clone holds its target *and* source volume),
    // but unrelated subjects run in parallel.
    let mut active_subjects = HashSet::new();
    let mut tasks = JoinSet::new();
    let mut task_owners = std::collections::HashMap::new();
    // Task id → held locks, so a task that panics (whose return value is
    // lost) still releases and quarantines every subject it was executing
    // for.
    let mut task_subjects: std::collections::HashMap<tokio::task::Id, Vec<OperationSubject>> =
        std::collections::HashMap::new();
    let mut ingress_closed = false;

    loop {
        while tasks.len() < concurrency {
            let mut dropped_by_quarantine = Vec::new();
            pending.retain(|work: &Work| {
                if work.locks.iter().any(|lock| quarantined.contains(lock)) {
                    dropped_by_quarantine.push(work.operation_id.clone());
                    false
                } else {
                    true
                }
            });
            // A work dropped before its task ever started was never claimed,
            // so it is safely re-admittable: release its admission record so
            // a later scan (after the VM is un-quarantined) can schedule it
            // again instead of skipping it forever behind the `scheduled`
            // guard.
            if !dropped_by_quarantine.is_empty() {
                let mut scheduled = scheduled.lock().unwrap_or_else(|e| e.into_inner());
                for operation_id in dropped_by_quarantine {
                    scheduled.remove(&operation_id);
                }
            }
            let Some(index) = pending.iter().position(|work: &Work| {
                !work.locks.iter().any(|lock| active_subjects.contains(lock))
            }) else {
                break;
            };
            let Some(work) = pending.remove(index) else {
                break;
            };
            for lock in &work.locks {
                active_subjects.insert(lock.clone());
            }
            let execution = execution.clone();
            let runtime = runtime.clone();
            let live_compute_update_support = live_compute_update_support.clone();
            let operation_id = work.operation_id.clone();
            let work_locks = work.locks.clone();
            let task = tasks.spawn(async move {
                let locks = work.locks.clone();
                let result =
                    execute_one(work, execution, runtime, live_compute_update_support).await;
                (locks, result)
            });
            task_owners.insert(task.id(), operation_id);
            task_subjects.insert(task.id(), work_locks);
        }

        if ingress_closed && pending.is_empty() && tasks.is_empty() {
            break;
        }

        tokio::select! {
            completed = tasks.join_next_with_id(), if !tasks.is_empty() => {
                if let Some(completed) = completed {
                    match completed {
                        Ok((task_id, (locks, outcome))) => {
                            task_owners.remove(&task_id);
                            task_subjects.remove(&task_id);
                            for lock in &locks {
                                active_subjects.remove(lock);
                            }
                            if let WorkOutcome::Failure(failure) = &outcome {
                                // Every `Failure` outcome failure-quarantines
                                // the VM (a claim replay is the idempotent-
                                // success path and never reaches this arm):
                                // an ambiguous claim/finish/result must not be
                                // retried in-process. Released by
                                // reconcile_failures once the operation
                                // reaches a terminal status in the journal.
                                if let Some(operation_id) = &failure.operation_id {
                                    // The operation may have been left `running`
                                    // (finishing it would guess a terminal
                                    // outcome): mark it abandoned so it becomes
                                    // InspectRequired — visible and resolvable —
                                    // without waiting for a restart. Best-effort:
                                    // when the authority is unavailable the
                                    // operation stays unmarked and restart
                                    // classification covers it on the next boot.
                                    let code = failure.code.as_str().to_owned();
                                    // Record the failure event for the
                                    // composition to drain and log: the journal
                                    // is the source of truth, but the operator
                                    // needs the causal link (which operation,
                                    // which failure code) at the moment it
                                    // happens, not only via the next scan's
                                    // inspect-required diff. Bounded ring: a
                                    // wedged composition cannot grow memory.
                                    {
                                        let mut events = failure_events
                                            .lock()
                                            .unwrap_or_else(|e| e.into_inner());
                                        events.push_back(failure.clone());
                                        while events.len() > MAX_FAILURE_EVENTS {
                                            events.pop_front();
                                        }
                                    }
                                    let _ = execution
                                        .mark_operation_abandoned(operation_id.clone(), code)
                                        .await;
                                }
                                // Failure-quarantine every lock subject held by
                                // the ambiguous operation: a VM keeps the
                                // per-VM rule, and a clone quarantines both
                                // its target and its (read) source so no
                                // overlapping snapshot/clone observes the
                                // in-doubt pair. Released once the operation
                                // reaches a terminal status.
                                if outcome.quarantines() {
                                    for lock in &locks {
                                        quarantined.record_failure(
                                            lock.clone(),
                                            failure.operation_id.clone(),
                                        );
                                    }
                                }
                            }
                            merge_outcome(&mut report, outcome);
                        }
                        Err(error) => {
                            let operation_id = task_owners.remove(&error.id());
                            let locks = task_subjects.remove(&error.id()).unwrap_or_else(|| {
                                // A spawned task always has an owner entry;
                                // fall back to the null VM rather than
                                // panicking in the scheduler loop.
                                vec![unknown_vm_subject()]
                            });
                            for lock in &locks {
                                active_subjects.remove(lock);
                            }
                            let subject = locks
                                .first()
                                .cloned()
                                .unwrap_or_else(|| {
                                    unknown_vm_subject()
                                });
                            let code = if error.is_cancelled() { ExecutionFailureCode::TaskCancelled } else { ExecutionFailureCode::TaskPanicked };
                            report.failures.push(ExecutionFailure {
                                operation_id: operation_id.clone(),
                                subject: subject.clone(),
                                code,
                            });
                            // The containment below is the single-effector
                            // invariant (no further claim/finish after a task
                            // failed catastrophically), but it must not be
                            // *silent*: record the fatality — first cause wins,
                            // the abort cascade only appends to the report — so
                            // scan_ready fails the composition instead of
                            // leaving a healthy-looking authority that executes
                            // nothing.
                            {
                                let mut slot = fatality.lock().unwrap_or_else(|e| e.into_inner());
                                if slot.is_none() {
                                    *slot = Some(ExecutorFatality { code, operation_id });
                                }
                            }
                            receiver.close();
                            ingress_closed = true;
                            pending.clear();
                            tasks.abort_all();
                        }
                    }
                }
            }
            work = receiver.recv(), if !ingress_closed => {
                match work {
                    Some(work) => pending.push_back(work),
                    None => ingress_closed = true,
                }
            }
        }
    }
    report
}

enum WorkOutcome {
    AcquiredCompleted,
    ClaimReplay,
    ClaimRefused,
    Failure(ExecutionFailure),
}
impl WorkOutcome {
    /// Whether this outcome must failure-quarantine the VM. A claim replay
    /// is the idempotent-success path (another sender already holds this
    /// claim) and a claim refusal is a DECIDED terminal outcome (the store
    /// fence already persisted Failed) — neither poisons the VM.
    fn quarantines(&self) -> bool {
        matches!(self, Self::Failure(_))
    }
}

/// #1204 B4.2: identify a Core-managed live-compute `UpdateVm` intent carriable
/// by the durable journal entry. Only reservation-bearing compute-effect
/// updates admitted while the VM was running or paused take the gated live
/// path; stopped/next-boot updates preserve B4.1 behavior.
fn events_have_pending_live_compute_progress(events: &[cellhv_core_types::OperationEvent]) -> bool {
    let live_events: Vec<(String, serde_json::Value)> = events
        .iter()
        .filter(|event| {
            event
                .kind
                .starts_with(cellhv_core_types::LIVE_COMPUTE_EVENT_PREFIX)
        })
        .map(|event| (event.kind.clone(), event.payload.clone()))
        .collect();
    if live_events.is_empty() {
        return false;
    }
    cellhv_core_types::live_compute_event_sequence_keeps_pending(&live_events)
}

fn entry_is_live_compute_update(entry: &OperationJournalEntry) -> bool {
    if entry.update_vm_effect != Some(cellhv_core_types::UpdateVmEffect::ComputeChanged) {
        return false;
    }
    let Ok(Some(request)) = CanonicalRequest::try_from_value(&entry.request) else {
        return false;
    };
    match request.command {
        cellhv_core_operations::MutationCommand::UpdateVm { definition } => {
            definition.compute.has_reservation()
                && matches!(
                    definition.observed_power_state,
                    cellhv_core_types::ObservedPowerState::Running
                        | cellhv_core_types::ObservedPowerState::Paused
                )
        }
        _ => false,
    }
}

async fn execute_one(
    work: Work,
    execution: ExecutionHandle,
    runtime: Arc<dyn CoreVmRuntime>,
    live_compute_update_support: Arc<AtomicBool>,
) -> WorkOutcome {
    let claimed = match execution
        .claim_attempt(work.operation_id.clone(), work.attempt_token.clone())
        .await
    {
        Ok(claimed) => claimed,
        Err(_) => {
            return WorkOutcome::Failure(ExecutionFailure {
                operation_id: Some(work.operation_id),
                subject: work.subject.clone(),
                code: ExecutionFailureCode::ClaimAmbiguous,
            })
        }
    };
    let entry = match claimed {
        ClaimResult::Acquired(entry) => entry,
        ClaimResult::Replay(_) => return WorkOutcome::ClaimReplay,
        // Claim-time fence (#368 C1): the store already terminally
        // persisted the operation as Failed (VM_TOMBSTONED) in the claim
        // transaction. There is nothing to execute and nothing to finish —
        // calling finish would conflict with the terminal state. Not
        // ambiguous, not quarantine-worthy.
        ClaimResult::Refused(_) => return WorkOutcome::ClaimRefused,
    };
    let is_live_compute_update = entry_is_live_compute_update(&entry);
    // A retry of an operation with unresolved durable live-compute progress
    // must never be terminally closed by a gate/support withdrawal or
    // deterministic preflight refusal: its earlier progress/result events
    // would then keep the VM permanently pending while rearm rejects the
    // terminal row. Keep such a retry non-terminal/InspectRequired so it stays
    // rearmable and retryable.
    let prior_pending = if is_live_compute_update {
        match execution
            .list_operation_events(work.operation_id.clone())
            .await
        {
            Ok(events) => events_have_pending_live_compute_progress(&events),
            Err(_) => true,
        }
    } else {
        false
    };
    let deferred_retry = |operation_id: OperationId, subject: OperationSubject| {
        WorkOutcome::Failure(ExecutionFailure {
            operation_id: Some(operation_id),
            subject,
            code: ExecutionFailureCode::RuntimeLiveComputeRetryDeferred,
        })
    };
    let terminal = if is_live_compute_update
        && (!live_compute_update_support.load(Ordering::SeqCst)
            || !runtime.live_compute_update_support())
    {
        if prior_pending {
            return deferred_retry(work.operation_id, work.subject);
        }
        // Claim-time default-off support re-check: refuse typed terminally
        // before runtime dispatch, with no VMM/config side effect.
        TerminalOutcome::Unsupported(serde_json::json!({
            "code": "LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN",
            "reason": "live compute update support proof is absent or unproven at executor claim; no VMM or persisted-config side effect was performed",
        }))
    } else {
        match runtime.execute(entry).await {
            Ok(result) if valid_result(&result) => TerminalOutcome::Succeeded(result),
            Ok(_) => {
                return WorkOutcome::Failure(ExecutionFailure {
                    operation_id: Some(work.operation_id),
                    subject: work.subject.clone(),
                    code: ExecutionFailureCode::ResultInvalid,
                })
            }
            Err(
                error @ (RuntimeFailure::Unsupported
                | RuntimeFailure::NetworkAttachmentRequiresStoppedVm
                | RuntimeFailure::LiveComputeUpdateSupportUnproven
                | RuntimeFailure::LiveComputeUpdateFeatureDisabled),
            ) if !(is_live_compute_update && prior_pending) => {
                TerminalOutcome::Unsupported(error.into_json())
            }
            // A post-side-effect outcome we cannot prove either way must not be
            // recorded as terminal Failed: that would let a retry/replacement
            // operation re-issue the side effect. Leave the operation Running and
            // hand it to the scheduler's abandonment path, which marks it
            // InspectRequired and failure-quarantines its subject until an
            // operator resolves it.
            Err(RuntimeFailure::Ambiguous) => {
                return WorkOutcome::Failure(ExecutionFailure {
                    operation_id: Some(work.operation_id),
                    subject: work.subject,
                    code: ExecutionFailureCode::RuntimeAmbiguous,
                })
            }
            // A partial live-compute update is durable and retryable, never a
            // terminal Failed outcome: leave the operation Running so the
            // scheduler marks it InspectRequired and quarantines the VM until
            // an explicit same-operation retry converges the remaining
            // dimension.
            Err(RuntimeFailure::LiveComputeUpdatePartial) => {
                return WorkOutcome::Failure(ExecutionFailure {
                    operation_id: Some(work.operation_id),
                    subject: work.subject,
                    code: ExecutionFailureCode::RuntimeLiveComputePartial,
                })
            }
            // Migration post-send/post-cutover unknown outcomes are never
            // terminal-Failed (which could look retryable) and never retried or
            // resumed: leave the operation Running, mark it InspectRequired via
            // the abandonment path, and failure-quarantine the VM subject.
            Err(RuntimeFailure::MigrationCutoverUnknown) => {
                return WorkOutcome::Failure(ExecutionFailure {
                    operation_id: Some(work.operation_id),
                    subject: work.subject,
                    code: ExecutionFailureCode::MigrationCutoverUnknown,
                })
            }
            Err(RuntimeFailure::MigrationActivationFailed) => {
                return WorkOutcome::Failure(ExecutionFailure {
                    operation_id: Some(work.operation_id),
                    subject: work.subject,
                    code: ExecutionFailureCode::MigrationActivationFailed,
                })
            }
            Err(_) if is_live_compute_update && prior_pending => {
                return deferred_retry(work.operation_id, work.subject);
            }
            Err(error) => TerminalOutcome::Failed(error.into_json()),
        }
    };
    match execution
        .finish(work.operation_id.clone(), work.attempt_token, terminal)
        .await
    {
        Ok(_) => WorkOutcome::AcquiredCompleted,
        Err(_) => WorkOutcome::Failure(ExecutionFailure {
            operation_id: Some(work.operation_id),
            subject: work.subject,
            code: ExecutionFailureCode::FinishAmbiguous,
        }),
    }
}

fn merge_outcome(report: &mut ExecutionReport, outcome: WorkOutcome) {
    match outcome {
        WorkOutcome::AcquiredCompleted => {
            report.acquired += 1;
            report.completed += 1;
        }
        WorkOutcome::ClaimReplay => {
            // Idempotent no-op success: the claim is already held. Counted,
            // never reported as a failure, never quarantine-worthy.
            report.claim_replays += 1;
        }
        WorkOutcome::ClaimRefused => {
            // Decided terminal refusal (store fence persisted the failure):
            // counted for visibility, never a failure, never
            // quarantine-worthy.
            report.claim_refusals += 1;
        }
        WorkOutcome::Failure(failure) => report.failures.push(failure),
    }
}

fn valid_result(result: &Option<serde_json::Value>) -> bool {
    let Some(value) = result else {
        return true;
    };
    if !value.is_object() || canonical_json(value).map_or(true, |bytes| bytes.len() > 64 * 1024) {
        return false;
    }
    fn walk(value: &serde_json::Value, depth: usize, nodes: &mut usize) -> bool {
        *nodes += 1;
        if depth > 16 || *nodes > 4096 {
            return false;
        }
        match value {
            serde_json::Value::String(s) => s.len() <= 16 * 1024,
            serde_json::Value::Array(xs) => xs.iter().all(|v| walk(v, depth + 1, nodes)),
            serde_json::Value::Object(map) => map
                .iter()
                .all(|(k, v)| !k.is_empty() && k.len() <= 128 && walk(v, depth + 1, nodes)),
            _ => true,
        }
    }
    walk(value, 0, &mut 0)
}

pub mod fault;
pub use fault::{FaultPoint, FaultRuntime};

#[cfg(test)]
mod tests;
