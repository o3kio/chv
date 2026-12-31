//! Single full-side-effect Core runtime: stord/nwd volume+NIC setup, VM
//! runtime directory, and Cloud Hypervisor create/start/stop/reboot/delete.
//!
//! `CloudHypervisorCoreRuntime` is the Core executor's effector (M2.2a). It
//! receives a journal [`OperationJournalEntry`] whose `request` is the
//! canonical envelope `{"command": {...}, "expected_vm_version": N}` (see
//! `canonical_request` in cellhv-core-operations) and performs every side
//! effect itself — it does NOT delegate volume/NIC preparation to the legacy
//! reconcile path.
//!
//! # Envelope parsing (latent-bug fix)
//! The old adapter-only runtime deserialized `operation.request` straight into
//! `VmDefinition`, which ALWAYS failed because the envelope wraps the
//! internally-tagged `MutationCommand` and `VmDefinition` denies unknown
//! fields. The runtime now strips the envelope through the shared
//! [`CanonicalRequest`] (`cellhv-core-operations`) and dispatches on the real
//! `MutationCommand`.
//!
//! # In-memory side-effect state
//! Successful creates record the stord/nwd handle state in an in-memory map so
//! a later delete can drain (detach+close volumes, detach NICs). Delete always
//! attempts the drain best-effort, EVEN when the hypervisor delete itself
//! failed, so a failed delete cannot strand open stord/nwd handles; the tracked
//! entry is preserved for a later retry when the delete did not succeed. The
//! map is in-memory only: a daemon restart loses it. When that happens, the
//! delete falls back to draining from a DURABLE observed-attachment source
//! ([`ObservedAttachmentSource`], #405 — production: the NodeCache
//! compatibility projection, whose VM axis the startup rebuild re-seeds from
//! the Core store before the executor starts), so a VM created before a
//! restart still gets its host taps detached and its stord volumes
//! detached/closed. When even that source has nothing (no cache record), the
//! delete logs the "no durable handle persistence" residual and still returns
//! Ok (the delete already succeeded; a leaking handle is a logged residual,
//! not an infinite-retry failure). M2.2a deliberately adds no durable handle
//! persistence; the fallback narrows that debt to the cache-empty case.

use crate::adapter::{
    AddNetParams, AddedDiskObservation, AddedNetObservation, CloudHypervisorAdapter,
    SnapshotResumeGate, SnapshotVmFailure, StoppedVmNetworkMutation, StoppedVmNetworkMutationError,
    VmConfig, VmDiskConfig, VmNicConfig,
};
use crate::restore_marker::{
    self, MarkerReadError, RestoreMarker, RestorePhase, SnapshotDestinationCleanup,
    SnapshotDestinationError,
};
use cellhv_core_executor::{CoreVmRuntime, RuntimeFailure};
use cellhv_core_operations::{
    AuthorityActorError, AuthorityHandle, CanonicalRequest, ErrorClass,
    HugePageMaterializationEvidence, MigrationCancellationOutcome, MigrationRecord,
    MutationCommand, OperationJournalEntry, OperationServiceError,
};
use cellhv_core_types::{
    canonical_request_fingerprint, migration_cancel_operation_id, migration_operation_id,
    MigrationId, MigrationMode, MigrationPhase, MigrationRole, ObservedPowerState, OperationId,
    OperationKind, RequestedPowerState, StorageAttachmentRef, VmDefinition, VmId,
};
use chv_errors::ChvError;
use chv_hypervisor_api::resources::{
    ensure_vm_runtime_dir, vm_api_socket, vm_runtime_dir, HostResourceController,
    NetworkUsageLookup, NoObservedAttachments, ObservedAttachmentSource, ObservedVmAttachments,
    VmNicAttachmentRef, DEFAULT_NIC_CIDR,
};
use chv_hypervisor_api::{bridge_name_for_network, AddDiskParams, AlwaysInUse};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::{debug, error, info, warn};

/// D-CL1 rule 3, executor half: the durable lease fence consulted before an
/// explicit `StartVm`/`RebootVm`.
///
/// The legacy `AgentServer` handlers consult the fence themselves, but the
/// Core executor performs the adapter call directly. Without this oracle a
/// fenced VM could be booted from the Core journal even though the explicit
/// handler verified nothing. The protocol is operation-scoped: the explicit
/// handler records the operation id it verified, `start_refusal` admits only
/// that id, and `start_admitted` clears the fence after the adapter start
/// succeeds. An enforcement rewrite of the fence (which always writes no
/// authorization) invalidates a prior authorization.
#[async_trait::async_trait]
pub trait LeaseFenceOracle: Send + Sync {
    /// `Some(reason)` means the executor must refuse this start/reboot
    /// before touching the hypervisor. `None` admits it.
    async fn start_refusal(&self, vm_id: &str, operation_id: &str) -> Option<String>;

    /// The adapter start/reboot for `operation_id` succeeded. An
    /// implementation clears the fence only when this operation owns the
    /// recorded authorization.
    async fn start_admitted(&self, vm_id: &str, operation_id: &str);

    /// `Some(reason)` means the executor must refuse this resume before
    /// touching the hypervisor. An unfenced VM is admitted; a fenced VM is
    /// admitted only when `operation_id` owns the persisted, non-clearing
    /// resume authorization.
    async fn resume_refusal(&self, vm_id: &str, operation_id: &str) -> Option<String>;

    /// The adapter resume for `operation_id` succeeded. An implementation
    /// clears only the matching resume authorization and retains the fence.
    async fn resume_admitted(&self, vm_id: &str, operation_id: &str);
}

/// Snapshot-specific bridge from [`LeaseFenceOracle`] to the adapter's
/// coordinated snapshot lifecycle. The adapter calls `resume_refusal` after
/// the snapshot request and again immediately before sending the internal
/// resume (under the adapter's per-VM lifecycle lock when it has one), so a
/// fence written during the pause window or between the first admission and
/// the resume request still blocks the stale writer. The oracle only reads the
/// durable fence cache; lease enforcement records the fence after its pause
/// ladder without holding that cache lock while acquiring a VM lifecycle lock
/// (and the adapter holds its lifecycle lock only while reading the fence), so
/// there is no lock-order cycle.
struct SnapshotFenceGate<'a> {
    lease_fence: Option<&'a dyn LeaseFenceOracle>,
}

#[async_trait::async_trait]
impl SnapshotResumeGate for SnapshotFenceGate<'_> {
    async fn resume_refusal(&self, vm_id: &str, operation_id: &str) -> Option<String> {
        let oracle = self.lease_fence?;
        match oracle.resume_refusal(vm_id, operation_id).await {
            Some(reason) => {
                warn!(
                    marker = "NFS_LEASE_FENCED_VM:",
                    vm_id,
                    operation_id,
                    reason = %reason,
                    "refusing to resume a paused VM after snapshot: lease-fenced without matching resume authorization"
                );
                Some(reason)
            }
            None => None,
        }
    }

    async fn resume_admitted(&self, vm_id: &str, operation_id: &str) {
        if let Some(oracle) = self.lease_fence {
            oracle.resume_admitted(vm_id, operation_id).await;
        }
    }
}

/// Core durable migration fence consulted before every start-family effect
/// (`CreateVm`, `StartVm`, `RebootVm`, `ResumeVm`). Implementations read the
/// Core store migration record — never legacy `NodeCache` — and refuse while
/// an unresolved source intent or an unactivated destination standby holds
/// the VM. The runtime also consults its bound [`AuthorityHandle`] directly
/// when no explicit oracle is wired.
#[async_trait::async_trait]
pub trait MigrationFenceOracle: Send + Sync {
    /// `Some(reason)` refuses the start-family effect before any side effect.
    async fn start_refusal(&self, vm_id: &str, operation_id: &str) -> Option<String>;
}

/// E04 M2 safety gate: is the source volume attached to a VM that is
/// running (and therefore writing the backing file)?
///
/// A volume snapshot/clone copies the backing file byte-for-byte. Copying a
/// live disk produces an inconsistent artifact, so the executor refuses
/// unless the volume is detached or attached only to a stopped VM. The
/// answer must come from the durable Core projection (production:
/// `NodeCache`, re-seeded from the Core store before the executor starts).
///
/// The runtime's default is fail-closed ([`AssumeVolumeInUse`]): a runtime
/// constructed without a real oracle refuses every volume snapshot/clone
/// rather than copying a disk it cannot prove is idle.
#[async_trait::async_trait]
pub trait VolumeInUseOracle: Send + Sync {
    /// `Some(vm_id)` means `volume_id` is attached to a running or paused VM.
    /// `None` means the volume is detached or attached only to stopped VMs.
    async fn running_attachment(&self, volume_id: &str) -> Option<String>;

    /// #1080 delete gate: `Some(owner)` means ANY attachment or live handle
    /// for `volume_id` exists — including an attachment to a stopped VM, an
    /// open-but-unattached session, or cached attachment evidence. A destroy
    /// must fail closed on any such evidence, not only on a running writer.
    ///
    /// Defaults fail closed so a custom oracle that only implements the
    /// snapshot/clone check cannot accidentally authorize a delete.
    async fn any_attachment(&self, _volume_id: &str) -> Option<String> {
        Some("<unknown>".to_string())
    }

    /// B3 resize gate: distinct per-purpose evidence exposing durable
    /// attachment ownership and the attached VM's desired+observed
    /// power-state labels. This deliberately does NOT reuse
    /// [`Self::any_attachment`], which stays fail-closed for destructive
    /// delete/snapshot gates.
    ///
    /// Defaults fail closed: a custom oracle that has not been taught how to
    /// prove resize ownership refuses every resize.
    async fn resize_attachment(&self, _volume_id: &str) -> ResizeAttachmentEvidence {
        ResizeAttachmentEvidence::Refused {
            reason: "<unknown>".to_string(),
        }
    }

    /// ADR-053 O2a online resize gate: distinct evidence binding an exact
    /// durable attachment id to its owning VM and power-state labels. Kept
    /// separate from offline `resize_attachment` so offline behavior and
    /// destructive delete/snapshot `any_attachment` gates are unchanged.
    /// Defaults fail closed; implementations that cannot prove the exact
    /// attachment id must never authorize online growth.
    async fn resize_online_attachment(
        &self,
        _volume_id: &str,
        _attachment_id: &str,
    ) -> ResizeAttachmentEvidence {
        ResizeAttachmentEvidence::Refused {
            reason: "online attachment identity evidence is unavailable".to_string(),
        }
    }
}

/// B3 durable attachment/power-state evidence for one volume resize.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResizeAttachmentEvidence {
    /// No durable attachment, projected disk, cached handle, or open session.
    Detached,
    /// A single durable owner with explicit desired/observed power-state
    /// labels (absent/empty means the evidence is missing and must fail
    /// closed as unobserved).
    Attached {
        vm_id: String,
        desired_power_state: Option<String>,
        observed_power_state: Option<String>,
    },
    /// ADR-053 O2a: a single durable owner plus the exact projected
    /// attachment id. Used only by the online gate.
    OnlineAttached {
        vm_id: String,
        attachment_id: String,
        desired_power_state: Option<String>,
        observed_power_state: Option<String>,
    },
    /// A cached/resident attachment handle or session still holds the volume.
    ActiveHandle { owner: String },
    /// Attachment ownership or a competing fragment is ambiguous.
    Ambiguous { reason: String },
    /// The oracle could not resolve attachment evidence (fail closed).
    Refused { reason: String },
}

/// Fail-closed [`VolumeInUseOracle`] default: every volume is treated as
/// attached to a running VM until composition wires a real authority.
pub struct AssumeVolumeInUse;

#[async_trait::async_trait]
impl VolumeInUseOracle for AssumeVolumeInUse {
    async fn running_attachment(&self, _volume_id: &str) -> Option<String> {
        Some("<unknown>".to_string())
    }
}

/// #1080 F1 delete-generation authority: the generation this node last
/// observed for a volume.
///
/// A Core-managed `DeleteVolume` must carry a caller `expected_generation`
/// that equals this authoritative observation before any session close, lease
/// release, or backing-store destroy. `None` means unobserved and fails
/// closed; production wires `NodeCacheVolumeGeneration` over the node-bound
/// authoritative observation map, seeded from Core/legacy observation paths
/// and from the side-effect-free `ObserveVolumeGeneration` backfill.
#[async_trait::async_trait]
pub trait VolumeGenerationOracle: Send + Sync {
    async fn observed_generation(&self, volume_id: &str) -> Option<u64>;
}

/// Fail-closed [`VolumeGenerationOracle`] default: no volume generation is
/// considered observed until composition wires a real authority.
pub struct AssumeVolumeUnobserved;

#[async_trait::async_trait]
impl VolumeGenerationOracle for AssumeVolumeUnobserved {
    async fn observed_generation(&self, _volume_id: &str) -> Option<u64> {
        None
    }
}

/// Runtime-side mirror of the `cellhv-core-types` path-safety rule.
///
/// The authority-side gate lives in `VmDefinition::validate`, `StorageAttachmentRef::validate`
/// and `NetworkAttachmentRef::validate` (`crates/cellhv-core-types`); that is what keeps a
/// traversal from ever being journaled. cellhv-core-types must stay free of a
/// `chv-hypervisor-api` dependency, so this tiny rule is duplicated here
/// DELIBERATELY: even a pre-journaled row that never passed the authority gate
/// must not become an fs-mutation primitive through this runtime.
/// Translate the Core hypervisor tuning mirror back into the legacy override
/// surface for the hypervisor-facing `VmConfig`, field for field. Field parity
/// with `cellhv_core_types::HypervisorTuning` is pinned by
/// `tuning_to_legacy_pins_field_parity_with_core_mirror` below: adding a field
/// to either side without mirroring it fails that test (the fixture is a fully
/// populated struct literal, so the compiler forces it).
fn tuning_to_legacy(
    tuning: &cellhv_core_types::HypervisorTuning,
) -> chv_common::hypervisor::HypervisorOverrides {
    chv_common::hypervisor::HypervisorOverrides {
        cpu_nested: tuning.cpu_nested,
        cpu_amx: tuning.cpu_amx,
        cpu_kvm_hyperv: tuning.cpu_kvm_hyperv,
        memory_mergeable: tuning.memory_mergeable,
        memory_hugepages: tuning.memory_hugepages,
        memory_hugepage_size_bytes: tuning.memory_hugepage_size_bytes,
        memory_shared: tuning.memory_shared,
        memory_prefault: tuning.memory_prefault,
        iommu: tuning.iommu,
        rng_src: tuning.rng_src.clone(),
        watchdog: tuning.watchdog,
        landlock_enable: tuning.landlock_enable,
        serial_mode: tuning.serial_mode.clone(),
        console_mode: tuning.console_mode.clone(),
        pvpanic: tuning.pvpanic,
        tpm_type: tuning.tpm_type.clone(),
        tpm_socket_path: tuning.tpm_socket_path.clone(),
    }
}

/// Shared with the process adapter (adoption scan) — see there for the
/// second call site. Delegates to the canonical shared `chv-common` safe-id
/// contract so agent runtime path guards cannot drift from Core/CP/BFF/UI.
pub(crate) fn is_safe_resource_id(value: &str) -> bool {
    chv_common::is_safe_id(value)
}

/// The validated `nfs` export identity carried by a Core storage
/// attachment (E07): mount root, export `f_fsid`, image type, and the
/// migration intent.
struct NfsAttachmentIdentity<'a> {
    mount_path: &'a str,
    fsid: &'a str,
    image_type: &'a str,
    migratable: bool,
}

/// Resolve the class-`nfs` identity from a Core attachment, refusing a
/// partial one with the same field vocabulary the authority validator
/// uses. The authority already enforces all-or-nothing, so this only
/// fires for a row journaled outside that gate — never for a valid
/// definition.
fn nfs_attachment_identity(
    storage: &StorageAttachmentRef,
) -> Result<NfsAttachmentIdentity<'_>, ChvError> {
    let missing = |field: &'static str| ChvError::InvalidArgument {
        field: field.to_string(),
        reason: "class nfs requires the export identity (nfs_mount_path, nfs_fsid, \
                 image_type, migratable)"
            .to_string(),
    };
    Ok(NfsAttachmentIdentity {
        mount_path: storage
            .nfs_mount_path
            .as_deref()
            .ok_or_else(|| missing("storage.nfs_mount_path"))?,
        fsid: storage
            .nfs_fsid
            .as_deref()
            .ok_or_else(|| missing("storage.nfs_fsid"))?,
        image_type: storage
            .image_type
            .as_deref()
            .ok_or_else(|| missing("storage.image_type"))?,
        migratable: storage
            .migratable
            .ok_or_else(|| missing("storage.migratable"))?,
    })
}

/// Normalize a declared storage image type to the canonical `raw`/`qcow2`
/// tokens the stord locator options and Cloud Hypervisor accept.
///
/// `None` stays `None` so the historical path-extension fallback is kept.
/// The accept set and error text come from
/// [`chv_hypervisor_api::resources::normalize_declared_image_type`], the
/// same authority the legacy `DiskSpec` config builder uses, so the two
/// paths cannot drift. The Core path keeps its historical
/// case-insensitive read (then normalizes to the canonical token); any
/// other value is refused instead of silently becoming `Raw` or falling
/// back to autodetect.
fn canonical_persisted_migration_image_type(value: Option<&str>) -> Option<&'static str> {
    match value? {
        "Raw" => Some("raw"),
        "Qcow2" => Some("qcow2"),
        _ => None,
    }
}

fn declared_image_type(value: Option<&str>) -> Result<Option<&'static str>, ChvError> {
    value
        .map(|declared| {
            let normalized = declared.to_ascii_lowercase();
            chv_hypervisor_api::resources::normalize_declared_image_type(&normalized).map_err(
                |reason| ChvError::InvalidArgument {
                    field: "storage.image_type".to_string(),
                    reason,
                },
            )
        })
        .transpose()
}

/// Belt-and-braces canonicalization: require the VM runtime dir to be a strict
/// descendant of `{runtime_dir}/vms`, even against symlinks/`..` in the
/// containing tree. A VM dir that is not a strict descendant is refused as an
/// invalid (path-unsafe) request; a canonicalize failure is an internal error.
fn verify_vm_dir_within_base(vm_dir: &Path, base: &Path) -> Result<(), RuntimeFailure> {
    let base_canonical = std::fs::canonicalize(base).map_err(|_| RuntimeFailure::Internal)?;
    let vm_dir_canonical = std::fs::canonicalize(vm_dir).map_err(|_| RuntimeFailure::Internal)?;
    if watched_path_is_strict_descendant(&vm_dir_canonical, &base_canonical) {
        Ok(())
    } else {
        Err(RuntimeFailure::InvalidRequest)
    }
}

/// True when `candidate` is a strict (component-wise) descendant of `base`.
fn watched_path_is_strict_descendant(candidate: &Path, base: &Path) -> bool {
    candidate.starts_with(base) && candidate != base
}

/// #974: derive the exact local embedded boot locator the create path used
/// (`{runtime_dir}/vms/{vm_id}/{volume_id}.img`) and canonicalize every
/// existing ancestor/artifact. The VM directory must resolve to exactly the
/// expected `base_canonical/{vm_id}` and the artifact must resolve to exactly
/// `vm_canonical/{volume_id}.img`: a symlink to a sibling VM directory, a
/// sibling artifact, or anywhere else is refused rather than accepting a
/// same-tree path that could destroy another VM's boot volume. A missing
/// artifact is valid (stord destroy is idempotent).
fn canonical_embedded_boot_locator(
    runtime_dir: &Path,
    vm_id: &str,
    volume_id: &str,
) -> Result<String, RuntimeFailure> {
    if !chv_common::is_safe_id(vm_id) || !chv_common::is_safe_id(volume_id) {
        return Err(RuntimeFailure::CreateReclaimIdentityInvalid);
    }
    let runtime_canonical = std::fs::canonicalize(runtime_dir)
        .map_err(|_| RuntimeFailure::CreateReclaimLocatorUnproven)?;
    let base_probe = runtime_dir.join("vms");
    let base_canonical = match std::fs::symlink_metadata(&base_probe) {
        Ok(_) => {
            let canonical = std::fs::canonicalize(&base_probe)
                .map_err(|_| RuntimeFailure::CreateReclaimLocatorUnproven)?;
            if !watched_path_is_strict_descendant(&canonical, &runtime_canonical) {
                return Err(RuntimeFailure::CreateReclaimLocatorUnproven);
            }
            canonical
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => runtime_canonical.join("vms"),
        Err(_) => return Err(RuntimeFailure::CreateReclaimLocatorUnproven),
    };
    let expected_vm_canonical = base_canonical.join(vm_id);
    let vm_probe = base_probe.join(vm_id);
    let vm_canonical = match std::fs::symlink_metadata(&vm_probe) {
        Ok(_) => {
            let canonical = std::fs::canonicalize(&vm_probe)
                .map_err(|_| RuntimeFailure::CreateReclaimLocatorUnproven)?;
            if canonical != expected_vm_canonical {
                return Err(RuntimeFailure::CreateReclaimLocatorUnproven);
            }
            canonical
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => expected_vm_canonical,
        Err(_) => return Err(RuntimeFailure::CreateReclaimLocatorUnproven),
    };
    let artifact_name = format!("{volume_id}.img");
    let expected_artifact_canonical = vm_canonical.join(&artifact_name);
    let artifact_probe = vm_probe.join(&artifact_name);
    match std::fs::symlink_metadata(&artifact_probe) {
        Ok(_) => {
            let canonical = std::fs::canonicalize(&artifact_probe)
                .map_err(|_| RuntimeFailure::CreateReclaimLocatorUnproven)?;
            if canonical != expected_artifact_canonical {
                return Err(RuntimeFailure::CreateReclaimLocatorUnproven);
            }
            Ok(canonical.to_string_lossy().into_owned())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(expected_artifact_canonical.to_string_lossy().into_owned())
        }
        Err(_) => Err(RuntimeFailure::CreateReclaimLocatorUnproven),
    }
}

/// In-memory record of the stord/nwd handle state created for a VM.
///
/// Only lifetimes in process memory: a daemon restart loses this and delete
/// degrades to the logged crash residual (see module docs).
#[derive(Default, Clone)]
struct VmSideEffects {
    /// `(volume_id, attachment_handle, attached)` tuples, in open order. Only
    /// fully-successful creates are recorded, so every stored volume is
    /// attached; the flag is kept so the drain follows the same
    /// HostResourceController contract as the create-unwind path.
    volumes: Vec<(String, String, bool)>,
    /// Attached NICs (id, network, guest MAC), in attach order. The network
    /// and MAC are threaded so the delete drain can release the matching
    /// DHCP reservation (#792).
    nics: Vec<VmNicAttachmentRef>,
    /// DISTINCT `network_id`s the VM's NICs attach to, in attach order
    /// (#356 N5) — the input to the last-detach teardown decision. In-memory
    /// like `nics`: after a daemon restart both are gone, so a delete simply
    /// drains nothing and no teardown fires (residue, never an outage).
    networks: Vec<String>,
}

/// Durable/in-memory metadata recovered for one network attachment.
struct ResolvedNetworkAttachmentMetadata {
    port_id: String,
    network_id: String,
    mac_address: String,
    ip_address: String,
    cidr: String,
    gateway: String,
    mtu: Option<u32>,
}

/// The persisted/observed incarnation of one network attachment resolved at
/// stopped-VM detach/replace time.
struct ResolvedNetworkPort {
    port_id: String,
    network_id: String,
    mac_address: String,
    ip_address: String,
    cidr: String,
    gateway: String,
    mtu: Option<u32>,
    has_config_entry: bool,
}

struct AttachedNetworkNic {
    config: VmNicConfig,
    nic: VmNicAttachmentRef,
    tap_created: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttachNicPhase {
    /// Failure before the nwd attach RPC: no NIC/tap/DHCP mutation occurred.
    PreMutation,
    /// The nwd attach RPC ran and returned an error. nwd compensates its own
    /// partial mutation, but the caller still treats the port as potentially
    /// mutated and may attempt defensive compensation when a previous port is
    /// being replaced on the same id.
    NwdAttach,
}

struct AttachNicFailure {
    phase: AttachNicPhase,
    error: ChvError,
}

enum StoppedNetworkMutationAction {
    Attach {
        attachment: cellhv_core_types::NetworkAttachmentRef,
    },
    Detach {
        attachment_id: String,
    },
    Replace {
        attachment_id: String,
        attachment: cellhv_core_types::NetworkAttachmentRef,
    },
}

enum StoppedMediaMutationAction {
    Attach {
        attachment: cellhv_core_types::IsoMediaAttachmentRef,
    },
    Detach {
        attachment_id: String,
    },
    UpdateBootOrder {
        ordered_attachment_ids: Vec<String>,
    },
}

struct RuntimeStoppedMediaMutation<'a> {
    runtime: &'a CloudHypervisorCoreRuntime,
    vm_id: String,
    op_id: String,
    action: StoppedMediaMutationAction,
    failure: Arc<Mutex<Option<RuntimeFailure>>>,
}

#[async_trait::async_trait]
impl StoppedVmNetworkMutation for RuntimeStoppedMediaMutation<'_> {
    async fn apply(&self) -> Result<(), ChvError> {
        let result = self
            .runtime
            .apply_media_boot_mutation_locked(&self.vm_id, &self.op_id, &self.action)
            .await;
        match result {
            Ok(()) => Ok(()),
            Err(failure) => {
                let mut slot = self
                    .failure
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *slot = Some(failure);
                Err(ChvError::Internal {
                    reason: "stopped media/boot-order mutation failed; captured typed failure"
                        .to_string(),
                })
            }
        }
    }
}

struct RuntimeStoppedNetworkMutation<'a> {
    runtime: &'a CloudHypervisorCoreRuntime,
    vm_id: String,
    op_id: String,
    action: StoppedNetworkMutationAction,
    failure: Arc<Mutex<Option<RuntimeFailure>>>,
}

#[async_trait::async_trait]
impl StoppedVmNetworkMutation for RuntimeStoppedNetworkMutation<'_> {
    async fn apply(&self) -> Result<(), ChvError> {
        let result = match &self.action {
            StoppedNetworkMutationAction::Attach { attachment } => {
                self.runtime
                    .apply_attach_network_locked(&self.vm_id, &self.op_id, attachment)
                    .await
            }
            StoppedNetworkMutationAction::Detach { attachment_id } => {
                self.runtime
                    .apply_detach_network_locked(&self.vm_id, &self.op_id, attachment_id)
                    .await
            }
            StoppedNetworkMutationAction::Replace {
                attachment_id,
                attachment,
            } => {
                self.runtime
                    .apply_replace_network_attachment_locked(
                        &self.vm_id,
                        &self.op_id,
                        attachment_id,
                        attachment,
                    )
                    .await
            }
        };
        match result {
            Ok(()) => Ok(()),
            Err(failure) => {
                let mut slot = self
                    .failure
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *slot = Some(failure);
                Err(ChvError::Internal {
                    reason: "stopped-VM network attachment mutation failed".to_string(),
                })
            }
        }
    }
}

/// Lock-owned stopped-VM disk staging for the next respawn. The adapter's
/// stopped-mutation seam holds the per-VM lifecycle lock across the stopped
/// proof and this callback, so the persisted-config read, derived queue
/// validation, atomic write, and readback are serialized with every other
/// lifecycle operation for the VM.
struct RuntimeStoppedDiskMutation<'a> {
    vm_dir: &'a Path,
    params: &'a AddDiskParams,
}

#[async_trait::async_trait]
impl StoppedVmNetworkMutation for RuntimeStoppedDiskMutation<'_> {
    async fn apply(&self) -> Result<(), ChvError> {
        crate::process::persist_disk_for_next_boot(self.vm_dir, self.params)
    }
}

type LiveNetworkAttachOutcome = Result<Option<serde_json::Value>, RuntimeFailure>;

struct RuntimeLiveNetworkAttachMutation<'a> {
    runtime: &'a CloudHypervisorCoreRuntime,
    vm_id: String,
    op_id: String,
    attachment: cellhv_core_types::NetworkAttachmentRef,
    outcome: Arc<Mutex<Option<LiveNetworkAttachOutcome>>>,
}

#[async_trait::async_trait]
impl crate::adapter::LiveVmNetworkAttachMutation for RuntimeLiveNetworkAttachMutation<'_> {
    async fn apply(&self) -> Result<(), ChvError> {
        let result = self
            .runtime
            .apply_live_network_attach_locked(&self.vm_id, &self.op_id, &self.attachment)
            .await;
        let failed = result.is_err();
        *self
            .outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
        if failed {
            Err(ChvError::Internal {
                reason: "live-VM network attachment mutation failed".to_string(),
            })
        } else {
            Ok(())
        }
    }
}

/// Test-only one-shot pause point after durable destination receiver
/// readiness commits and before the post-boundary cancellation check /
/// `receive_started_at` commit. Never armed in production.
struct MigrationPostReceiverReadyGate {
    reached: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

/// The production Cloud Hypervisor effector runtime.
/// Runtime-only resolved boot fields for a Core `VmDefinition`.
struct ResolvedDefinitionBoot {
    kernel_path: PathBuf,
    firmware_path: Option<PathBuf>,
    boot_mode: Option<cellhv_core_types::BootMode>,
    initramfs_path: Option<PathBuf>,
    cmdline: Option<String>,
    boot_identity: Option<cellhv_core_types::VmBootSpecV1>,
}

pub struct CloudHypervisorCoreRuntime {
    adapter: Arc<dyn CloudHypervisorAdapter>,
    resources: Arc<dyn HostResourceController>,
    runtime_dir: PathBuf,
    /// Durable last-detach safety check (#356 N5): answers "does any VM
    /// other than the deleting one still use this network" from the Core
    /// store. Defaults to fail-closed ([`AlwaysInUse`] — no teardown ever
    /// fires) until [`Self::with_network_usage`] wires the real authority.
    network_usage: Arc<dyn NetworkUsageLookup>,
    /// Per-VM in-memory handle map (see module docs for lifetime).
    side_effects: Mutex<HashMap<String, VmSideEffects>>,
    /// Durable observed-attachment fallback for the delete drain (#405):
    /// consulted ONLY when the in-memory map has no entry for the VM (any
    /// VM created before an agent restart). Defaults to
    /// [`NoObservedAttachments`] (fail-open: the logged crash residual)
    /// until [`Self::with_observed_attachments`] wires a real source.
    observed_attachments: Arc<dyn ObservedAttachmentSource>,
    /// Node-level default backend class for stord volume opens (#379):
    /// what the volume open dispatches when the disk's
    /// [`cellhv_core_types::StorageAttachmentRef`] carries no class of
    /// its own. Defaults to
    /// [`chv_hypervisor_api::resources::DEFAULT_BACKEND_CLASS`] —
    /// byte-identical to the historical inline `"local"` literal, and no
    /// production wiring sets it, so the per-volume class (PR 2's A7
    /// field, threaded through the Core definition) is the only
    /// class-changing input.
    default_backend_class: String,
    /// The LVM volume group LVM-class opens are located against (#379
    /// DP5): shapes the `/dev/mapper/{vg}-{vid}` dm-path locator the
    /// standard `device_allowlist` admits. Defaults to stord's own
    /// `chv-vg`; the agent wires the operator's configured group via
    /// [`Self::with_lvm_volume_group`] (the same stord-config source as
    /// the node's reported backend class, DP4).
    lvm_volume_group: String,
    /// D-CL1 rule 3 executor gate. Defaults to `None`, which keeps a runtime
    /// constructed without a composition's cache byte-identical to the
    /// pre-round-4 behavior (tests and non-agent embedders).
    lease_fence: Option<Arc<dyn LeaseFenceOracle>>,
    /// Durable Core migration start-family fence. When `None`, the runtime
    /// consults any authority bound through [`CoreVmRuntime::bind_migration_authority`].
    migration_fence: Option<Arc<dyn MigrationFenceOracle>>,
    /// Bound durable Core authority for migration transitions. Installed by
    /// the runtime owner after the authority actor starts and before the
    /// executor can claim operations.
    migration_authority: Mutex<Option<AuthorityHandle>>,
    /// #1256 slice 2: node-local serialized critical section for hugepage
    /// materialization revalidation (fresh probe + Core `BEGIN IMMEDIATE`)
    /// through the adapter VMM materialization call. Held across both so
    /// parallel create/start/restore/standby attempts cannot both consume the
    /// same remaining host hugepage free pages.
    materialization_lock: tokio::sync::Mutex<()>,
    /// Bounded wait for CP-internal destination activation/promotion.
    migration_activation_timeout: Duration,
    /// Bounded wait for the destination receiver listener after the receive
    /// task starts.
    migration_receiver_ready_timeout: Duration,
    /// Doc-hidden integration-test gate for the exact durable
    /// `receiver_ready_at` -> `receive_started_at` window. `None` in all
    /// production paths.
    migration_post_receiver_ready_gate: Mutex<Option<MigrationPostReceiverReadyGate>>,
    /// Doc-hidden integration-test gate immediately before a completed
    /// migration's pending-cancellation drain/consume. `None` in all
    /// production paths.
    migration_completed_cancellation_gate: Mutex<Option<MigrationPostReceiverReadyGate>>,
    /// Doc-hidden integration-test gate immediately before a pre-send
    /// rollback/terminal-replay pending-cancellation consume. `None` in all
    /// production paths.
    migration_pre_send_cancellation_gate: Mutex<Option<MigrationPostReceiverReadyGate>>,
    /// ADR-056: agent-composed materializer for confined per-migration TLS
    /// snapshots. `None` fails closed for any `tcp:` migration.
    migration_tls_materializer: Option<Arc<dyn crate::migration_tls::MigrationTlsMaterializer>>,
    /// E04 M2: live-disk copy gate. Fail-closed by default; production wires
    /// the NodeCache-backed oracle.
    volume_in_use: Arc<dyn VolumeInUseOracle>,
    /// #1080 F1: authoritative last-observed volume generation for the
    /// Core-managed delete equality gate. Fail-closed by default; production
    /// wires the NodeCache-backed oracle.
    volume_generation: Arc<dyn VolumeGenerationOracle>,
    /// ADR-022 node-local managed boot artifact store. Defaults under the
    /// node's `/var/lib/chv/boot-artifacts` (derived from the runtime root);
    /// tests and composition may override with `with_boot_artifact_store`.
    boot_artifacts: crate::boot_artifacts::BootArtifactStore,
    /// #1213: node-local ISO media-root allowlist. Empty fails closed: no
    /// ISO media source can be attached until an operator configures a root.
    media_roots: Vec<PathBuf>,
    /// Doc-hidden integration-test one-shot writer-failure injection for the
    /// initial create-time media/boot-order sidecar. `false` in production.
    debug_fail_initial_media_persist: AtomicBool,
    /// #1204 B4.2 default-false internal live-compute execution support gate.
    /// Production never sets this in B4.2; the runtime refuses live compute
    /// intents typed unless this explicit internal proof is enabled.
    live_compute_update_support: AtomicBool,
}

/// Liveness verdict for a restore-marker retry. `adapter.vm_info` gives the
/// authoritative live state when it succeeds, but `vm_info` errors do not
/// prove a dead VMM: a tracked dead-adopted entry or a transient API failure
/// can surface as `Io`/other errors. Every non-live adapter result is
/// therefore corroborated with the pinned `/proc` socket-owner probe before
/// retrying a fresh restore.
enum CoreMarkerVmProbe {
    Live {
        state: String,
    },
    LiveWithoutInfo {
        pid: u32,
    },
    ProvenDead,
    Unknown {
        error: Option<ChvError>,
        reason: String,
    },
}

/// `(backend_class, locator, options, normalized_image_type)` for one storage
/// attachment open.
type StorageOpenPlan = (String, String, HashMap<String, String>, Option<String>);

/// #1256 slice 2: pre-materialization hugepage admission gate failure.
enum MaterializationRevalidationError {
    Refused {
        code: String,
        reason: String,
        failure: RuntimeFailure,
    },
    Other(RuntimeFailure),
}

impl MaterializationRevalidationError {
    fn into_failure(self) -> RuntimeFailure {
        match self {
            Self::Refused { failure, .. } | Self::Other(failure) => failure,
        }
    }
}

/// #1204 B4.2 durable per-dimension live-compute progress sink backed by the
/// existing Core operation-events table through the bound `AuthorityHandle`.
/// Event IDs are deterministic per operation/dimension/phase/target/observed/
/// attempt; latest durable progress is seeded from prior events so replay or
/// retry inspects instead of resending.
struct RuntimeLiveComputeProgressSink {
    authority: AuthorityHandle,
    operation_id: OperationId,
    vm_id: VmId,
    latest: Mutex<
        HashMap<
            cellhv_core_types::LiveComputeDimension,
            (cellhv_core_types::LiveComputeProgressPhase, u64),
        >,
    >,
}

impl RuntimeLiveComputeProgressSink {
    fn new(
        authority: AuthorityHandle,
        operation_id: OperationId,
        vm_id: VmId,
        latest: HashMap<
            cellhv_core_types::LiveComputeDimension,
            (cellhv_core_types::LiveComputeProgressPhase, u64),
        >,
    ) -> Self {
        Self {
            authority,
            operation_id,
            vm_id,
            latest: Mutex::new(latest),
        }
    }
}

#[async_trait::async_trait]
impl chv_hypervisor_api::LiveComputeProgressSink for RuntimeLiveComputeProgressSink {
    async fn record_progress(
        &self,
        dimension: cellhv_core_types::LiveComputeDimension,
        phase: cellhv_core_types::LiveComputeProgressPhase,
        target: u64,
        observed: u64,
        attempt: u32,
        error_code: Option<&str>,
        reason: Option<&str>,
    ) -> Result<(), ChvError> {
        use cellhv_core_types::{
            live_compute_progress_event_id, LiveComputeProgressEvent,
            LIVE_COMPUTE_EVENT_SCHEMA_VERSION, LIVE_COMPUTE_PROGRESS_KIND,
        };
        let event = LiveComputeProgressEvent {
            schema_version: LIVE_COMPUTE_EVENT_SCHEMA_VERSION,
            dimension,
            phase,
            target,
            observed,
            attempt,
            error_code: error_code.map(str::to_string),
            reason: reason.map(str::to_string),
        };
        event.validate().map_err(|_| ChvError::Internal {
            reason: "live compute progress event validation failed".to_string(),
        })?;
        let payload = serde_json::to_value(&event).map_err(|_| ChvError::Internal {
            reason: "live compute progress event serialization failed".to_string(),
        })?;
        let event_id = live_compute_progress_event_id(
            self.operation_id.as_str(),
            dimension,
            phase,
            target,
            observed,
            attempt,
        );
        self.authority
            .append_operation_event(
                self.operation_id.clone(),
                event_id,
                LIVE_COMPUTE_PROGRESS_KIND.to_string(),
                payload,
            )
            .await
            .map_err(|error| {
                warn!(
                    error = ?error,
                    operation_id = self.operation_id.as_str(),
                    vm_id = self.vm_id.as_str(),
                    "durable live compute progress event append failed"
                );
                ChvError::Internal {
                    reason: "durable live compute progress event append failed".to_string(),
                }
            })?;
        self.latest
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(dimension, (phase, target));
        Ok(())
    }

    fn latest_progress(
        &self,
        dimension: cellhv_core_types::LiveComputeDimension,
    ) -> Option<(cellhv_core_types::LiveComputeProgressPhase, u64)> {
        self.latest
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&dimension)
            .copied()
    }
}

/// Append one validated operation-level live-compute result event.
#[allow(clippy::too_many_arguments)]
async fn append_runtime_live_compute_result(
    authority: &AuthorityHandle,
    operation_id: &OperationId,
    phase: cellhv_core_types::LiveComputeResultPhase,
    confirmed_dimensions: Vec<cellhv_core_types::LiveComputeDimension>,
    targets: cellhv_core_types::LiveComputeResultTargets,
    attempt: u32,
    error_code: Option<&str>,
    reason: Option<&str>,
) -> Result<(), ChvError> {
    use cellhv_core_types::{
        live_compute_result_event_id, LiveComputeResultEvent, LIVE_COMPUTE_EVENT_SCHEMA_VERSION,
        LIVE_COMPUTE_RESULT_KIND,
    };
    let event = LiveComputeResultEvent {
        schema_version: LIVE_COMPUTE_EVENT_SCHEMA_VERSION,
        phase,
        confirmed_dimensions: confirmed_dimensions.clone(),
        targets: targets.clone(),
        attempt,
        error_code: error_code.map(str::to_string),
        reason: reason.map(str::to_string),
    };
    event.validate().map_err(|_| ChvError::Internal {
        reason: "live compute result event validation failed".to_string(),
    })?;
    let payload = serde_json::to_value(&event).map_err(|_| ChvError::Internal {
        reason: "live compute result event serialization failed".to_string(),
    })?;
    let event_id = live_compute_result_event_id(
        operation_id.as_str(),
        phase,
        &confirmed_dimensions,
        &targets,
        attempt,
    );
    authority
        .append_operation_event(
            operation_id.clone(),
            event_id,
            LIVE_COMPUTE_RESULT_KIND.to_string(),
            payload,
        )
        .await
        .map_err(|error| {
            warn!(
                error = ?error,
                operation_id = operation_id.as_str(),
                "durable live compute result event append failed"
            );
            ChvError::Internal {
                reason: "durable live compute result event append failed".to_string(),
            }
        })?;
    Ok(())
}

impl CloudHypervisorCoreRuntime {
    pub fn new(
        adapter: Arc<dyn CloudHypervisorAdapter>,
        resources: Arc<dyn HostResourceController>,
        runtime_dir: PathBuf,
    ) -> Self {
        let boot_artifacts =
            crate::boot_artifacts::boot_artifact_store_for_runtime_dir(&runtime_dir);
        Self {
            adapter,
            resources,
            runtime_dir,
            boot_artifacts,
            network_usage: Arc::new(AlwaysInUse),
            side_effects: Mutex::new(HashMap::new()),
            observed_attachments: Arc::new(NoObservedAttachments),
            default_backend_class: chv_hypervisor_api::resources::DEFAULT_BACKEND_CLASS.to_string(),
            lvm_volume_group: chv_hypervisor_api::resources::DEFAULT_LVM_VOLUME_GROUP.to_string(),
            lease_fence: None,
            migration_fence: None,
            migration_authority: Mutex::new(None),
            materialization_lock: tokio::sync::Mutex::new(()),
            migration_activation_timeout: Duration::from_secs(60),
            migration_receiver_ready_timeout: Duration::from_secs(5),
            migration_post_receiver_ready_gate: Mutex::new(None),
            migration_completed_cancellation_gate: Mutex::new(None),
            migration_pre_send_cancellation_gate: Mutex::new(None),
            migration_tls_materializer: None,
            volume_in_use: Arc::new(AssumeVolumeInUse),
            volume_generation: Arc::new(AssumeVolumeUnobserved),
            media_roots: Vec::new(),
            debug_fail_initial_media_persist: AtomicBool::new(false),
            live_compute_update_support: AtomicBool::new(false),
        }
    }

    /// Wire the ADR-056 agent-side migration TLS materializer. Without it
    /// every `tcp:` migration fails closed (`MIGRATION_TLS_UNSUPPORTED`).
    pub fn with_migration_tls_materializer(
        mut self,
        materializer: Arc<dyn crate::migration_tls::MigrationTlsMaterializer>,
    ) -> Self {
        self.migration_tls_materializer = Some(materializer);
        self
    }

    /// Wire the durable "attached to a running VM" authority for the E04
    /// volume snapshot/clone safety gate. Without it the fail-closed default
    /// refuses every volume copy.
    pub fn with_volume_in_use(mut self, oracle: Arc<dyn VolumeInUseOracle>) -> Self {
        self.volume_in_use = oracle;
        self
    }

    /// Wire the durable last-observed volume-generation authority for the
    /// #1080 Core-managed delete equality gate. Without it the fail-closed
    /// default refuses every delete.
    pub fn with_volume_generation(mut self, oracle: Arc<dyn VolumeGenerationOracle>) -> Self {
        self.volume_generation = oracle;
        self
    }

    /// Wire the durable network-usage authority for last-detach teardown
    /// (#356 N5). Without this, the runtime never tears network topology
    /// down (fail-closed default): host residue is then cleaned by network
    /// delete / node reprovision instead.
    pub fn with_network_usage(mut self, lookup: Arc<dyn NetworkUsageLookup>) -> Self {
        self.network_usage = lookup;
        self
    }

    /// Wire the durable observed-attachment source for the delete-time
    /// side-effect fallback drain (#405). Without this, a delete that finds
    /// no in-memory record (any VM created before an agent restart) drains
    /// nothing and logs the M2.2a crash residual (fail-open default).
    pub fn with_observed_attachments(mut self, source: Arc<dyn ObservedAttachmentSource>) -> Self {
        self.observed_attachments = source;
        self
    }

    /// Set the node-level default backend class for stord volume opens
    /// (#379). Defaults to `"local"` (the historical literal); a
    /// per-volume class carried by the Core definition (PR 2's A7 field)
    /// overrides this per attachment, with this value as the
    /// absent-field fallback.
    pub fn with_default_backend_class(mut self, backend_class: impl Into<String>) -> Self {
        self.default_backend_class = backend_class.into();
        self
    }

    /// Set the LVM volume group LVM-class opens are located against
    /// (#379 DP5). The agent passes the operator's stord-config value so
    /// the dm-path locator and the backend's own `/dev/{vg}/{vid}`
    /// derivation agree.
    pub fn with_lvm_volume_group(mut self, volume_group: impl Into<String>) -> Self {
        self.lvm_volume_group = volume_group.into();
        self
    }

    /// Configure the node-local ISO media-root allowlist (#1213). Empty (the
    /// default) fails closed for every media attach.
    pub fn with_media_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.media_roots = roots;
        self
    }

    /// #1204 B4.2 internal default-false live-compute execution support proof.
    /// Production wiring must leave this false in B4.2; tests opt in through
    /// this explicit internal seam. No public capability token or
    /// advertisement is implied.
    pub fn with_live_compute_update_support(self, supported: bool) -> Self {
        self.live_compute_update_support
            .store(supported, Ordering::SeqCst);
        self
    }

    /// Mutable form of the internal live-compute support gate for compositions
    /// that hold `Arc<CloudHypervisorCoreRuntime>`.
    pub fn set_live_compute_update_support(&self, supported: bool) {
        self.live_compute_update_support
            .store(supported, Ordering::SeqCst);
    }

    /// Doc-hidden integration-test seam: make the next create-time initial
    /// media/boot-order sidecar write fail through the writer-injection path.
    #[doc(hidden)]
    pub fn debug_fail_next_initial_media_persist(&self) {
        self.debug_fail_initial_media_persist
            .store(true, Ordering::SeqCst);
    }

    /// Override the node-local managed boot artifact root.
    pub fn with_boot_artifact_store(
        mut self,
        store: crate::boot_artifacts::BootArtifactStore,
    ) -> Self {
        self.boot_artifacts = store;
        self
    }

    /// Resolve a VmDefinition boot identity into runtime-only local paths.
    ///
    /// Legacy path-based definitions preserve their existing behavior; v1
    /// direct-kernel definitions resolve kernel/optional initramfs from one
    /// verified boot-set manifest and never fall back to firmware.
    fn resolve_definition_boot(
        &self,
        definition: &cellhv_core_types::VmDefinition,
    ) -> Result<ResolvedDefinitionBoot, ChvError> {
        use cellhv_core_types::VmBootSpecV1;
        match &definition.boot.v1 {
            Some(VmBootSpecV1::Firmware { firmware }) => {
                let path = self.boot_artifacts.resolve_firmware(firmware)?;
                Ok(ResolvedDefinitionBoot {
                    kernel_path: PathBuf::new(),
                    firmware_path: Some(path),
                    boot_mode: Some(cellhv_core_types::BootMode::Firmware),
                    initramfs_path: None,
                    cmdline: None,
                    boot_identity: definition.boot.v1.clone(),
                })
            }
            Some(VmBootSpecV1::DirectKernel { boot_set, cmdline }) => {
                let resolved = self.boot_artifacts.resolve_boot_set(boot_set)?;
                Ok(ResolvedDefinitionBoot {
                    kernel_path: resolved.kernel_path,
                    firmware_path: None,
                    boot_mode: Some(cellhv_core_types::BootMode::DirectKernel),
                    initramfs_path: resolved.initramfs_path,
                    cmdline: Some(cmdline.clone()),
                    boot_identity: definition.boot.v1.clone(),
                })
            }
            None => Ok(ResolvedDefinitionBoot {
                kernel_path: PathBuf::from(&definition.boot.kernel),
                firmware_path: definition.boot.firmware.as_ref().map(PathBuf::from),
                boot_mode: None,
                initramfs_path: None,
                cmdline: None,
                boot_identity: None,
            }),
        }
    }

    /// Wire the durable lease-fence oracle (D-CL1 rule 3, executor half).
    /// Without it the executor never consults the fence; the core-managed and
    /// core-native compositions wire the NodeCache-backed oracle.
    pub fn with_lease_fence_oracle(mut self, oracle: Arc<dyn LeaseFenceOracle>) -> Self {
        self.lease_fence = Some(oracle);
        self
    }

    /// Wire an explicit Core migration start-family fence oracle. When not
    /// wired, the runtime consults its bound Core authority directly (and
    /// fails closed when neither is available).
    pub fn with_migration_fence_oracle(mut self, oracle: Arc<dyn MigrationFenceOracle>) -> Self {
        self.migration_fence = Some(oracle);
        self
    }

    /// Override the bounded destination activation observation wait.
    pub fn with_migration_activation_timeout(mut self, timeout: Duration) -> Self {
        self.migration_activation_timeout = timeout;
        self
    }

    /// Override the bounded receiver readiness wait.
    pub fn with_migration_receiver_ready_timeout(mut self, timeout: Duration) -> Self {
        self.migration_receiver_ready_timeout = timeout;
        self
    }

    fn bound_migration_authority(&self) -> Option<AuthorityHandle> {
        match self.migration_authority.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// #1256 slice 2: map a materialization-time authority refusal to the
    /// contract's typed runtime failure while retaining the stable code/reason
    /// for pre-send migration cleanup evidence.
    fn map_materialization_revalidation_error(
        error: AuthorityActorError,
    ) -> MaterializationRevalidationError {
        match error {
            AuthorityActorError::Service(OperationServiceError::Refused { code, reason }) => {
                warn!(
                    code = %code,
                    reason = %reason,
                    "hugepage materialization admission refused"
                );
                let failure = Self::hugepage_failure_for_code(&code, reason.clone())
                    .or_else(|| Self::migration_failure_for_code(&code))
                    .unwrap_or(RuntimeFailure::Internal);
                MaterializationRevalidationError::Refused {
                    code,
                    reason,
                    failure,
                }
            }
            other => {
                warn!(
                    error = %other,
                    "hugepage materialization admission authority failure; refusing before VMM materialization"
                );
                MaterializationRevalidationError::Other(RuntimeFailure::Internal)
            }
        }
    }

    /// Acquire the node-local materialization lock and revalidate hugepage
    /// admission (fresh host probe + Core `BEGIN IMMEDIATE`) before the adapter
    /// materializes a VMM. The returned guard must be held until the adapter
    /// materialization call completes so concurrent attempts serialize.
    ///
    /// `evidence` is runtime-derived evidence of whether a live VMM already
    /// owns the VM's hugepage allocation; durable `observed_power_state`
    /// alone is never treated as live-owner proof.
    async fn begin_hugepage_materialization(
        &self,
        vm_id: &str,
        operation_kind: OperationKind,
        evidence: HugePageMaterializationEvidence,
    ) -> std::result::Result<tokio::sync::MutexGuard<'_, ()>, MaterializationRevalidationError>
    {
        let guard = self.materialization_lock.lock().await;
        let Some(authority) = self.bound_migration_authority() else {
            // Unit/embedder runtimes without an authority binding retain
            // pre-slice-2 behavior; production composition binds the Core
            // authority before the executor claims any operation.
            return Ok(guard);
        };
        self.revalidate_hugepage_materialization_under_guard(
            &guard,
            authority,
            vm_id,
            operation_kind,
            evidence,
        )
        .await?;
        Ok(guard)
    }

    /// Acquire the materialization lock and revalidate start/reboot/resume
    /// admission. Most operations are decided by the conservative
    /// `RequiresFreePages` check first (which also short-circuits VMs without
    /// effective hugepage policy without an extra adapter probe). Only when
    /// that check refuses capacity exhaustion do we probe actual VMM liveness
    /// (adapter `vm_info` corroborated by the runtime-dir `/proc` socket-owner
    /// scan) and retry with `ProvenLiveVmmOwner`. A dead, missing, or unknown
    /// VMM keeps the capacity refusal; durable `observed_power_state` is never
    /// consulted as live-owner proof.
    async fn begin_hugepage_materialization_with_live_probe(
        &self,
        vm_id: &str,
        operation_kind: OperationKind,
    ) -> std::result::Result<tokio::sync::MutexGuard<'_, ()>, MaterializationRevalidationError>
    {
        let guard = self.materialization_lock.lock().await;
        let Some(authority) = self.bound_migration_authority() else {
            return Ok(guard);
        };
        let refusal = match self
            .revalidate_hugepage_materialization_under_guard(
                &guard,
                authority.clone(),
                vm_id,
                operation_kind,
                HugePageMaterializationEvidence::RequiresFreePages,
            )
            .await
        {
            Ok(()) => return Ok(guard),
            Err(error) => error,
        };
        let capacity_refusal = matches!(
            &refusal,
            MaterializationRevalidationError::Refused { code, .. }
                if code == "HUGE_PAGE_CAPACITY_EXHAUSTED"
        );
        if !capacity_refusal {
            return Err(refusal);
        }
        let vm_dir = vm_runtime_dir(&self.runtime_dir, vm_id);
        let evidence = match self.probe_marker_vm_liveness(vm_id, &vm_dir).await {
            CoreMarkerVmProbe::Live { .. } | CoreMarkerVmProbe::LiveWithoutInfo { .. } => {
                HugePageMaterializationEvidence::ProvenLiveVmmOwner
            }
            CoreMarkerVmProbe::ProvenDead | CoreMarkerVmProbe::Unknown { .. } => {
                return Err(refusal);
            }
        };
        self.revalidate_hugepage_materialization_under_guard(
            &guard,
            authority,
            vm_id,
            operation_kind,
            evidence,
        )
        .await?;
        Ok(guard)
    }

    async fn revalidate_hugepage_materialization_under_guard(
        &self,
        _guard: &tokio::sync::MutexGuard<'_, ()>,
        authority: AuthorityHandle,
        vm_id: &str,
        operation_kind: OperationKind,
        evidence: HugePageMaterializationEvidence,
    ) -> std::result::Result<(), MaterializationRevalidationError> {
        let parsed = VmId::new(vm_id)
            .map_err(|_| MaterializationRevalidationError::Other(RuntimeFailure::InvalidRequest))?;
        match authority
            .revalidate_hugepage_materialization(parsed, operation_kind, evidence)
            .await
        {
            Ok(()) => Ok(()),
            Err(error) => Err(Self::map_materialization_revalidation_error(error)),
        }
    }

    /// Map Cloud Hypervisor's `vm.info` state to Core's observed power
    /// vocabulary. `Shutdown` is a stopped guest (`--no-shutdown` keeps only
    /// the VMM shell); any other state is the non-running `Created` shell.
    fn observed_power_state_from_ch_state(state: &str) -> ObservedPowerState {
        if state.eq_ignore_ascii_case("Running") {
            ObservedPowerState::Running
        } else if state.eq_ignore_ascii_case("Paused") {
            ObservedPowerState::Paused
        } else if state.eq_ignore_ascii_case("Shutdown") {
            ObservedPowerState::Stopped
        } else {
            ObservedPowerState::Created
        }
    }

    /// Best-effort observation of the adapter's actual VM power state.
    /// Returns `None` when the probe fails; callers must fail closed and never
    /// infer Running from a failed probe.
    async fn observe_power_state(&self, vm_id: &str) -> Option<ObservedPowerState> {
        match self.adapter.vm_info(vm_id).await {
            Ok(info) => Some(Self::observed_power_state_from_ch_state(&info.state)),
            Err(error) => {
                debug!(
                    vm_id,
                    error = %error,
                    "observed power-state probe failed"
                );
                None
            }
        }
    }

    /// Persist an observed VM power state through the bound Core authority.
    /// Runtimes without a bound authority (unit/integration doubles) are a
    /// no-op; persistence failures are logged and never mask a successful
    /// lifecycle effect.
    async fn persist_observed_power_state(&self, vm_id: &str, observed: ObservedPowerState) {
        let Some(authority) = self.bound_migration_authority() else {
            return;
        };
        let Ok(parsed) = VmId::new(vm_id) else {
            warn!(
                vm_id,
                "cannot persist observed power state for an invalid vm id"
            );
            return;
        };
        if let Err(error) = authority.persist_observed_vm_state(parsed, observed).await {
            warn!(
                vm_id,
                observed = ?observed,
                error = %error,
                "failed to persist observed VM power state; continuing"
            );
        }
    }

    /// Probe the adapter and persist its actual state. A failed probe persists
    /// `Unknown` (never leaves stale `Running` trusted, never guesses a state).
    async fn refresh_observed_power_state(&self, vm_id: &str) {
        let observed = self
            .observe_power_state(vm_id)
            .await
            .unwrap_or(ObservedPowerState::Unknown);
        self.persist_observed_power_state(vm_id, observed).await;
    }

    /// De-envelope the canonical request into its command. A value that is not
    /// the canonical envelope shape is a malformed request.
    /// Detect a raw shared-storage migration request that explicitly tries to
    /// smuggle the pause-first option into the canonical envelope. The Core
    /// `MigrationCommand` intentionally has no `pause_first` field; this
    /// check exists only to preserve the exact contract refusal code.
    fn request_has_pause_first_shared_migration(request: &serde_json::Value) -> bool {
        let Some(command) = request.get("command").and_then(|value| value.as_object()) else {
            return false;
        };
        command.get("command").and_then(|value| value.as_str()) == Some("migrate_vm")
            && command.get("mode").and_then(|value| value.as_str()) == Some("shared_storage_memory")
            && command.get("pause_first").and_then(|value| value.as_bool()) == Some(true)
    }

    fn request_command(request: &serde_json::Value) -> Result<MutationCommand, RuntimeFailure> {
        // Recognize `pause_first=true` on a shared-mode raw request, strip
        // only that field to recover the deterministic identity for the
        // durable refusal, then deserialize strictly. Every other unknown
        // field still fails closed as InvalidRequest.
        let normalized;
        let value = if Self::request_has_pause_first_shared_migration(request) {
            let mut value = request.clone();
            if let Some(command) = value.get_mut("command").and_then(|v| v.as_object_mut()) {
                command.remove("pause_first");
            }
            normalized = value;
            &normalized
        } else {
            request
        };
        let envelope = match CanonicalRequest::try_from_value(value) {
            Ok(Some(envelope)) => envelope,
            Ok(None) | Err(_) => return Err(RuntimeFailure::InvalidRequest),
        };
        Ok(envelope.command)
    }

    /// Map an effector error to the closed public-safe [`RuntimeFailure`] set.
    ///
    /// The mapping is also the LAST place the underlying reason exists —
    /// the journal persists only the public-safe code, so a terminally
    /// failed operation would otherwise be SILENT in the agent log (the
    /// M4.4 re-qualification spent a full forensic session on exactly
    /// that: a create failed RUNTIME_UNAVAILABLE with zero log lines).
    /// Log the reason here, at warn, before dropping it.
    fn map_err(e: ChvError) -> RuntimeFailure {
        warn!(error = ?e, "vm runtime effector failed; mapping to public-safe failure code");
        match e {
            ChvError::NotFound { .. } => RuntimeFailure::NotFound,
            ChvError::AlreadyExists { .. } | ChvError::Conflict { .. } => RuntimeFailure::Conflict,
            ChvError::InvalidArgument { .. } | ChvError::BadRequest { .. } => {
                RuntimeFailure::InvalidRequest
            }
            // E04: an unsupported backend is a durable refusal, never a
            // silent success. `Unsupported` is the executor's typed
            // terminal outcome (same family as the old fail-closed arm).
            ChvError::SnapshotUnsupportedBackend { .. }
            | ChvError::Unimplemented { .. }
            | ChvError::FeatureDisabled { .. } => RuntimeFailure::Unsupported,
            ChvError::Precondition { code, reason } => {
                Self::hugepage_failure_for_code(&code, reason.clone())
                    .or_else(|| Self::migration_failure_for_code(&code))
                    .or_else(|| Self::inject_nmi_failure_for_code(&code))
                    .or_else(|| Self::boot_artifact_failure_for_code(&code))
                    .or_else(|| Self::media_boot_failure_for_code(&code))
                    .unwrap_or(RuntimeFailure::Conflict)
            }
            ChvError::MigrationSourceResumed { .. } => RuntimeFailure::MigrationSourceResumed,
            ChvError::MigrationTimeoutCanceled { .. } => RuntimeFailure::MigrationTimeoutCanceled,
            ChvError::SnapshotInUse { .. } => RuntimeFailure::SnapshotInUse,
            ChvError::VolumeInUse { .. } => RuntimeFailure::VolumeInUse,
            ChvError::CloneCapacity { .. } | ChvError::ResourceExhausted { .. } => {
                RuntimeFailure::ResourceExhausted
            }
            // E09 (#936): retain the typed attach-disk identity through the
            // Core runtime → executor JSON → Core ack → CP operation chain.
            ChvError::AttachDiskBufferedIo { .. } => RuntimeFailure::AttachDiskBufferedIo,
            ChvError::AttachDiskLiveSpecUnresolved { .. } => {
                RuntimeFailure::AttachDiskLiveSpecUnresolved
            }
            ChvError::AttachDiskSerialMismatch { .. } => RuntimeFailure::AttachDiskSerialMismatch,
            ChvError::AttachDiskLiveStateUnknown { .. } => {
                RuntimeFailure::AttachDiskLiveStateUnknown
            }
            ChvError::AttachDiskNotApplied { .. } => RuntimeFailure::AttachDiskNotApplied,
            ChvError::AttachNetLiveSpecUnresolved { .. } => {
                RuntimeFailure::AttachNetLiveSpecUnresolved
            }
            ChvError::AttachNetLiveStateUnknown { .. } => RuntimeFailure::AttachNetLiveStateUnknown,
            ChvError::AttachNetNotApplied { .. } => RuntimeFailure::AttachNetNotApplied,
            // #1032: keep the firmware-boot image-shape verdict typed. Both
            // are deterministic pre-VMM refusals, so neither joins the
            // retryable create-failure set.
            ChvError::BootArtifactMissingEsp { .. } => RuntimeFailure::BootArtifactMissingEsp,
            ChvError::BootArtifactProbeFailed { .. } => RuntimeFailure::BootArtifactProbeFailed,
            // #1032: the VMM accepted the boot but no guest execution was
            // observed. Preserve the typed `BOOT_DID_NOT_EXECUTE` code so the
            // control plane retains the materialised boot volume (#1042).
            ChvError::BootDidNotExecute { .. } => RuntimeFailure::BootDidNotExecute,
            ChvError::BackendUnavailable { .. } | ChvError::NetworkUnavailable { .. } => {
                RuntimeFailure::RuntimeUnavailable
            }
            _ => RuntimeFailure::Internal,
        }
    }

    /// Map a normative migration refusal code to its additive
    /// [`RuntimeFailure`] variant. Unknown codes are left to the existing
    /// mapping so no existing error meaning changes.
    fn migration_failure_for_code(code: &str) -> Option<RuntimeFailure> {
        match code {
            "MIGRATION_IN_PROGRESS" => Some(RuntimeFailure::MigrationInProgress),
            "MIGRATION_PRECONDITION_FAILED" => Some(RuntimeFailure::MigrationPreconditionFailed),
            "MIGRATION_LEASE_CONFLICT" => Some(RuntimeFailure::MigrationLeaseConflict),
            "MIGRATION_DEST_CONFLICT" => Some(RuntimeFailure::MigrationDestConflict),
            "MIGRATION_NETWORK_UNISOLATED" => Some(RuntimeFailure::MigrationNetworkUnisolated),
            "MIGRATION_DEST_CAPACITY" => Some(RuntimeFailure::MigrationDestCapacity),
            "MIGRATION_UNSUPPORTED_LOCAL_STORAGE" => {
                Some(RuntimeFailure::MigrationUnsupportedLocalStorage)
            }
            "MIGRATION_UNSUPPORTED_QCOW2" => Some(RuntimeFailure::MigrationUnsupportedQcow2),
            "MIGRATION_VOLUME_READ_ONLY" => Some(RuntimeFailure::MigrationVolumeReadOnly),
            "MIGRATION_UNSUPPORTED_NETWORK" => Some(RuntimeFailure::MigrationUnsupportedNetwork),
            "MIGRATION_DISK_BUFFERED_IO" => Some(RuntimeFailure::MigrationDiskBufferedIo),
            "MIGRATION_MEMORY_NOT_SHARED" => Some(RuntimeFailure::MigrationMemoryNotShared),
            "MIGRATION_CUTOVER_UNKNOWN" => Some(RuntimeFailure::MigrationCutoverUnknown),
            "MIGRATION_ACTIVATION_FAILED" => Some(RuntimeFailure::MigrationActivationFailed),
            "MIGRATION_SOURCE_RESUMED" => Some(RuntimeFailure::MigrationSourceResumed),
            "MIGRATION_TIMEOUT_CANCELED" => Some(RuntimeFailure::MigrationTimeoutCanceled),
            "MIGRATION_DISK_SPEC_UNRESOLVED" => Some(RuntimeFailure::MigrationDiskSpecUnresolved),
            "MIGRATION_UNSUPPORTED_NAT" => Some(RuntimeFailure::MigrationUnsupportedNat),
            "MIGRATION_CPU_INCOMPATIBLE" => Some(RuntimeFailure::MigrationCpuIncompatible),
            "MIGRATION_DEST_PATH_MISMATCH" => Some(RuntimeFailure::MigrationDestPathMismatch),
            "MIGRATION_PAUSE_FIRST_UNSUPPORTED" => {
                Some(RuntimeFailure::MigrationPauseFirstUnsupported)
            }
            "MIGRATION_VM_UNHEALTHY" => Some(RuntimeFailure::MigrationVmUnhealthy),
            "MIGRATION_SEED_LOCAL" => Some(RuntimeFailure::MigrationSeedLocal),
            "MIGRATION_TLS_UNSUPPORTED" => Some(RuntimeFailure::MigrationTlsUnsupported),
            "MIGRATION_TLS_MATERIAL_MISSING" => Some(RuntimeFailure::MigrationTlsMaterialMissing),
            "MIGRATION_TLS_MATERIAL_INVALID" => Some(RuntimeFailure::MigrationTlsMaterialInvalid),
            "MIGRATION_TLS_MATERIAL_EXPIRED" => Some(RuntimeFailure::MigrationTlsMaterialExpired),
            "MIGRATION_TLS_TRUST_MISMATCH" => Some(RuntimeFailure::MigrationTlsTrustMismatch),
            "MIGRATION_TLS_HANDSHAKE_FAILED" => Some(RuntimeFailure::MigrationTlsHandshakeFailed),
            "MIGRATION_ANTI_AFFINITY" => Some(RuntimeFailure::MigrationAntiAffinity),
            "MIGRATION_SOURCE_UNREACHABLE" => Some(RuntimeFailure::MigrationSourceUnreachable),
            "MIGRATION_DEST_UNREACHABLE" => Some(RuntimeFailure::MigrationDestUnreachable),
            "MIGRATION_DID_NOT_CONVERGE" => Some(RuntimeFailure::MigrationDidNotConverge),
            "MIGRATION_HUGE_PAGE_UNSUPPORTED" => {
                Some(RuntimeFailure::MigrationHugePageUnsupported(String::new()))
            }
            "MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE" => Some(
                RuntimeFailure::MigrationHugePageInventoryUnavailable(String::new()),
            ),
            "MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED" => Some(
                RuntimeFailure::MigrationHugePageCapacityExhausted(String::new()),
            ),
            "MIGRATION_HUGE_PAGE_POLICY_MISMATCH" => Some(
                RuntimeFailure::MigrationHugePagePolicyMismatch(String::new()),
            ),
            "AMBIGUOUS" => Some(RuntimeFailure::Ambiguous),
            _ => None,
        }
    }

    /// Map ADR-022 boot artifact refusal codes to their typed Core codes.
    fn boot_artifact_failure_for_code(code: &str) -> Option<RuntimeFailure> {
        match code {
            "BOOT_ARTIFACT_UNAVAILABLE" => Some(RuntimeFailure::BootArtifactUnavailable),
            "BOOT_ARTIFACT_DIGEST_MISMATCH" => Some(RuntimeFailure::BootArtifactDigestMismatch),
            "BOOT_ARTIFACT_SET_MISSING" => Some(RuntimeFailure::BootArtifactSetMissing),
            "BOOT_ARCHITECTURE_MISMATCH" => Some(RuntimeFailure::BootArchitectureMismatch),
            "BOOT_IDENTITY_MISSING" => Some(RuntimeFailure::BootIdentityMissing),
            "BOOT_IDENTITY_INVALID" => Some(RuntimeFailure::BootIdentityInvalid),
            "BOOT_IDENTITY_MISMATCH" => Some(RuntimeFailure::BootIdentityMismatch),
            "BOOT_PAYLOAD_MISMATCH" => Some(RuntimeFailure::BootPayloadMismatch),
            "BOOT_SNAPSHOT_MISMATCH" => Some(RuntimeFailure::BootSnapshotMismatch),
            _ => None,
        }
    }

    /// Map #1213 persisted ISO-media/boot-order refusal codes only for their
    /// exact matching causes.
    fn media_boot_failure_for_code(code: &str) -> Option<RuntimeFailure> {
        match code {
            "ISO_MEDIA_STATE_INVALID" => Some(RuntimeFailure::IsoMediaInvalid),
            "ISO_MEDIA_DETACH_REFERENCED_BY_BOOT_ORDER" => {
                Some(RuntimeFailure::IsoMediaDetachReferencedByBootOrder)
            }
            "STORAGE_DETACH_REFERENCED_BY_BOOT_ORDER" => {
                Some(RuntimeFailure::StorageDetachReferencedByBootOrder)
            }
            "BOOT_ORDER_DIRECT_KERNEL_UNSUPPORTED" => {
                Some(RuntimeFailure::BootOrderDirectKernelUnsupported)
            }
            _ => None,
        }
    }

    /// Map #1256 slice 2 hugepage admission/update refusal codes to their
    /// additive typed failures, preserving the operator-facing reason.
    fn hugepage_failure_for_code(code: &str, reason: String) -> Option<RuntimeFailure> {
        match code {
            "HUGE_PAGE_INVENTORY_UNAVAILABLE" => {
                Some(RuntimeFailure::HugePageInventoryUnavailable(reason))
            }
            "HUGE_PAGE_SIZE_UNSUPPORTED" => Some(RuntimeFailure::HugePageSizeUnsupported(reason)),
            "HUGE_PAGE_CAPACITY_EXHAUSTED" => {
                Some(RuntimeFailure::HugePageCapacityExhausted(reason))
            }
            "HUGE_PAGE_UPDATE_REQUIRES_STOPPED" => {
                Some(RuntimeFailure::HugePageUpdateRequiresStopped(reason))
            }
            "MIGRATION_HUGE_PAGE_UNSUPPORTED" => {
                Some(RuntimeFailure::MigrationHugePageUnsupported(reason))
            }
            "MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE" => Some(
                RuntimeFailure::MigrationHugePageInventoryUnavailable(reason),
            ),
            "MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED" => {
                Some(RuntimeFailure::MigrationHugePageCapacityExhausted(reason))
            }
            "MIGRATION_HUGE_PAGE_POLICY_MISMATCH" => {
                Some(RuntimeFailure::MigrationHugePagePolicyMismatch(reason))
            }
            _ => None,
        }
    }

    /// Map an NMI refusal code to its additive typed failure. Unknown codes
    /// keep the existing generic mapping semantics.
    fn inject_nmi_failure_for_code(code: &str) -> Option<RuntimeFailure> {
        match code {
            "INJECT_NMI_VM_NOT_RUNNING" => Some(RuntimeFailure::InjectNmiVmNotRunning),
            "INJECT_NMI_VM_STATE_UNOBSERVED" => Some(RuntimeFailure::InjectNmiVmStateUnobserved),
            "INJECT_NMI_VM_NOT_FOUND" => Some(RuntimeFailure::InjectNmiVmNotFound),
            _ => None,
        }
    }

    fn map_inject_nmi_adapter_error(error: ChvError) -> RuntimeFailure {
        match error {
            ChvError::Precondition { code, .. } => Self::inject_nmi_failure_for_code(&code)
                .unwrap_or_else(|| {
                    warn!(
                        code = %code,
                        "unknown NMI precondition refusal code; mapping to Conflict"
                    );
                    RuntimeFailure::Conflict
                }),
            ChvError::NotFound { .. } => RuntimeFailure::InjectNmiVmNotFound,
            // Post-send ambiguity must leave the operation InspectRequired:
            // the interrupt may already have reached the guest and must not
            // be blindly re-sent.
            error @ (ChvError::OutcomeUnknown { .. } | ChvError::Timeout { .. }) => {
                warn!(error = ?error, "NMI injection outcome is ambiguous; refusing replay");
                RuntimeFailure::Ambiguous
            }
            other => Self::map_err(other),
        }
    }

    /// Classify a Core authority error so post-cutover handlers can tell a
    /// deterministic authority refusal apart from transport/store/authority
    /// failures in logs and durable evidence while keeping every post-cutover
    /// outcome non-terminal.
    fn migration_authority_error_class(error: &AuthorityActorError) -> (&'static str, String) {
        match error {
            AuthorityActorError::Service(OperationServiceError::Refused { code, reason }) => (
                "deterministic_authority_refusal",
                format!("authority refused migration transition code={code} reason={reason}"),
            ),
            AuthorityActorError::Service(OperationServiceError::Store(store_error)) => (
                "authority_store_failure",
                format!("Core authority store failure: {store_error}"),
            ),
            AuthorityActorError::Service(other) => (
                "authority_service_failure",
                format!("Core authority service failure: {other}"),
            ),
            AuthorityActorError::Unavailable => (
                "authority_unavailable",
                "Core authority is unavailable".to_string(),
            ),
            other => (
                "authority_transport_failure",
                format!("Core authority transport failure: {other}"),
            ),
        }
    }

    fn map_migration_authority_error(error: AuthorityActorError) -> RuntimeFailure {
        let (kind, detail) = Self::migration_authority_error_class(&error);
        match error {
            AuthorityActorError::Service(OperationServiceError::Refused { code, reason }) => {
                warn!(
                    code = %code,
                    reason = %reason,
                    kind,
                    "Core authority refused migration transition"
                );
                Self::hugepage_failure_for_code(&code, reason)
                    .or_else(|| Self::migration_failure_for_code(&code))
                    .unwrap_or(RuntimeFailure::MigrationPreconditionFailed)
            }
            other => {
                warn!(
                    error = %other,
                    kind,
                    detail = %detail,
                    "Core authority migration transition failed; failing closed as non-terminal ambiguity"
                );
                RuntimeFailure::Ambiguous
            }
        }
    }

    fn migration_precondition(code: &str, reason: impl Into<String>) -> ChvError {
        ChvError::Precondition {
            code: code.to_string(),
            reason: reason.into(),
        }
    }

    /// Map a destination receive failure observed before receiver readiness to
    /// a typed pre-send refusal. Only known refusal codes are preserved; the
    /// destination never records the source-proof
    /// `MIGRATION_TLS_HANDSHAKE_FAILED` code even if a misbehaving adapter
    /// returned it before readiness.
    fn destination_receive_early_failure_refusal(
        failure: DestinationReceiveEarlyFailure,
    ) -> (RuntimeFailure, String) {
        match failure {
            DestinationReceiveEarlyFailure::Precondition { code, reason }
                if code != chv_common::migration_tls::MIGRATION_TLS_HANDSHAKE_FAILED =>
            {
                let mapped = Self::hugepage_failure_for_code(&code, reason.clone())
                    .or_else(|| Self::migration_failure_for_code(&code))
                    .unwrap_or(RuntimeFailure::MigrationPreconditionFailed);
                (
                    mapped,
                    format!(
                        "destination receive refused before receiver readiness ({code}): {reason}"
                    ),
                )
            }
            DestinationReceiveEarlyFailure::Precondition { code, reason } => (
                RuntimeFailure::MigrationPreconditionFailed,
                format!(
                    "destination receive failed before receiver readiness (destination cannot report source-proof {code}): {reason}"
                ),
            ),
            DestinationReceiveEarlyFailure::Other { reason } => (
                RuntimeFailure::MigrationPreconditionFailed,
                format!("destination receive failed before receiver readiness: {reason}"),
            ),
        }
    }

    /// Runtime-side canonical migration receiver URL validation. The adapter
    /// hands the endpoint to `SocketAddr::parse`, which accepts Rust integer
    /// spellings such as `+49152`/`049152`, and IPv4 broadcast is syntactically
    /// valid even though it is not a routable migration peer. Require the
    /// exact canonical `<ipv4>:<port>` text the adapter will dial, then apply
    /// the shared structural validator and receiver-port pool.
    fn validate_migration_receiver_url_strict(receiver_url: &str) -> Result<(), RuntimeFailure> {
        let reject = |detail: String| -> RuntimeFailure {
            warn!(
                receiver_url,
                reason = %detail,
                "migration receiver URL rejected by canonical runtime validation"
            );
            RuntimeFailure::MigrationNetworkUnisolated
        };
        let address = receiver_url
            .strip_prefix("tcp://")
            .ok_or_else(|| reject("receiver_url must use tcp://<ip>:<port>".to_string()))?;
        let socket: std::net::SocketAddr = address.parse().map_err(|_| {
            reject(format!(
                "receiver_url {receiver_url:?} is not a canonical numeric <ipv4>:<port> endpoint"
            ))
        })?;
        let std::net::SocketAddr::V4(v4) = socket else {
            return Err(reject(format!(
                "receiver_url {receiver_url:?} must name an IPv4 address"
            )));
        };
        if socket.to_string() != address {
            return Err(reject(format!(
                "receiver_url {receiver_url:?} uses a non-canonical host or port spelling"
            )));
        }
        let host = *v4.ip();
        if host.is_unspecified()
            || host.is_loopback()
            || host.is_multicast()
            || host.is_broadcast()
            || host.is_link_local()
        {
            return Err(reject(format!(
                "receiver_url {receiver_url:?} must name a routable migration address"
            )));
        }
        let port = v4.port();
        if !cellhv_core_types::MIGRATION_RECEIVER_PORTS.contains(&port) {
            return Err(reject(format!(
                "receiver_url {receiver_url:?} uses port {port}, outside the approved migration receiver range {}..={}",
                cellhv_core_types::MIGRATION_RECEIVER_PORTS.start(),
                cellhv_core_types::MIGRATION_RECEIVER_PORTS.end()
            )));
        }
        cellhv_core_types::validate_migration_receiver_url(receiver_url).map_err(Self::map_err)?;
        Ok(())
    }

    /// Normalize one absolute migration path exactly once. Padded values,
    /// relative paths, `.`/`..` segments, repeated separators, and trailing
    /// separators are rejected so every later consumer sees the same bytes.
    fn normalize_migration_absolute_path(value: &str) -> Option<PathBuf> {
        if value.is_empty()
            || value != value.trim()
            || value.contains('\0')
            || value.contains('\\')
            || !Path::new(value).is_absolute()
        {
            return None;
        }
        let mut normalized = PathBuf::from("/");
        for component in Path::new(value).components() {
            match component {
                std::path::Component::RootDir => {}
                std::path::Component::Normal(part) => normalized.push(part),
                std::path::Component::CurDir
                | std::path::Component::ParentDir
                | std::path::Component::Prefix(_) => return None,
            }
        }
        if normalized.to_string_lossy() != value {
            return None;
        }
        Some(normalized)
    }

    /// Map an update-compute effector failure to the closed public-safe
    /// [`RuntimeFailure`] set without conflating a deterministic unsupported
    /// refusal with a post-side-effect ambiguous outcome.
    fn map_update_err(e: ChvError) -> RuntimeFailure {
        match e {
            ChvError::Unimplemented { .. } | ChvError::FeatureDisabled { .. } => {
                warn!(
                    error = ?e,
                    "vm compute update is unsupported by the hypervisor adapter"
                );
                RuntimeFailure::Unsupported
            }
            ChvError::OutcomeUnknown { .. } | ChvError::Timeout { .. } => {
                warn!(
                    error = ?e,
                    "vm compute update outcome is ambiguous; leaving it for inspection"
                );
                RuntimeFailure::Ambiguous
            }
            ChvError::Precondition { code, reason } => {
                if let Some(failure) = Self::live_compute_failure_for_code(&code) {
                    warn!(
                        code = %code,
                        reason = %reason,
                        "live compute update refused with typed precondition"
                    );
                    failure
                } else {
                    Self::map_err(ChvError::Precondition { code, reason })
                }
            }
            other => Self::map_err(other),
        }
    }

    /// Map #1204 B4.2 live-compute refusal codes to typed runtime failures so
    /// the stable public code survives into the journal terminal error body.
    fn live_compute_failure_for_code(code: &str) -> Option<RuntimeFailure> {
        match code {
            cellhv_core_types::LIVE_COMPUTE_UPDATE_FEATURE_DISABLED => {
                Some(RuntimeFailure::LiveComputeUpdateFeatureDisabled)
            }
            cellhv_core_types::LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN => {
                Some(RuntimeFailure::LiveComputeUpdateSupportUnproven)
            }
            cellhv_core_types::LIVE_COMPUTE_UPDATE_CAS_REQUIRED => {
                Some(RuntimeFailure::LiveComputeUpdateCasRequired)
            }
            cellhv_core_types::LIVE_COMPUTE_UPDATE_RESERVATION_REQUIRED => {
                Some(RuntimeFailure::LiveComputeUpdateReservationRequired)
            }
            cellhv_core_types::LIVE_COMPUTE_UPDATE_RESERVATION_MISMATCH => {
                Some(RuntimeFailure::LiveComputeUpdateReservationMismatch)
            }
            cellhv_core_types::LIVE_COMPUTE_UPDATE_SHRINK_UNSUPPORTED => {
                Some(RuntimeFailure::LiveComputeUpdateShrinkUnsupported)
            }
            cellhv_core_types::LIVE_COMPUTE_UPDATE_OUT_OF_RESERVATION => {
                Some(RuntimeFailure::LiveComputeUpdateOutOfReservation)
            }
            cellhv_core_types::LIVE_COMPUTE_UPDATE_METHOD_UNSUPPORTED => {
                Some(RuntimeFailure::LiveComputeUpdateMethodUnsupported)
            }
            cellhv_core_types::LIVE_COMPUTE_UPDATE_UNRESOLVED_PROGRESS => {
                Some(RuntimeFailure::LiveComputeUpdateUnresolvedProgress)
            }
            cellhv_core_types::LIVE_COMPUTE_UPDATE_STATE_UNSUPPORTED => {
                Some(RuntimeFailure::LiveComputeUpdateStateUnsupported)
            }
            cellhv_core_types::LIVE_COMPUTE_UPDATE_GRANULARITY_UNPROVEN => {
                Some(RuntimeFailure::LiveComputeUpdateGranularityUnproven)
            }
            // #1204 B4.3 QP-2: an unaligned measured memory target is a
            // deterministic pre-send granularity refusal. The executor's
            // closed RuntimeFailure set is unchanged, so it keeps the stable
            // granularity-unproven failure class.
            crate::live_compute_granularity::LIVE_COMPUTE_UPDATE_MEMORY_GRANULARITY_UNALIGNED => {
                Some(RuntimeFailure::LiveComputeUpdateGranularityUnproven)
            }
            _ => None,
        }
    }

    /// Snapshot lifecycle errors after the pause window has started: an
    /// indeterminate transport outcome (lost reply / timeout) may have left
    /// the guest paused or the artifact half-written, so it is `Ambiguous`
    /// rather than a definite terminal failure. Deterministic refusals keep
    /// their stable typed mapping.
    fn snapshot_error_is_ambiguous(error: &ChvError) -> bool {
        matches!(
            error,
            ChvError::OutcomeUnknown { .. } | ChvError::Timeout { .. }
        )
    }

    fn map_snapshot_lifecycle_err(error: ChvError) -> RuntimeFailure {
        if Self::snapshot_error_is_ambiguous(&error) {
            warn!(
                error = ?error,
                "vm snapshot lifecycle outcome is ambiguous; leaving it for inspection"
            );
            RuntimeFailure::Ambiguous
        } else {
            Self::map_err(error)
        }
    }

    /// Best-effort fail-closed cleanup of the pre-created destination leaf
    /// after a DEFINITE pre-snapshot or Cloud Hypervisor failure. Only a
    /// provably empty real directory is removed; partial artifacts, symlinks,
    /// and ambiguous/raced leaves are preserved and logged. Cleanup failures
    /// never mask the primary snapshot failure.
    fn cleanup_empty_snapshot_destination_after_failure(
        &self,
        vm_id: &str,
        operation_id: &str,
        snapshot_name: &str,
    ) {
        match restore_marker::cleanup_empty_snapshot_destination(
            &self.runtime_dir,
            vm_id,
            snapshot_name,
        ) {
            Ok(SnapshotDestinationCleanup::Removed | SnapshotDestinationCleanup::Missing) => {}
            Ok(SnapshotDestinationCleanup::Preserved) => {
                warn!(
                    vm_id = %vm_id,
                    operation_id = %operation_id,
                    snapshot_name = %snapshot_name,
                    "preserving non-empty or ambiguous snapshot destination left by failed snapshot"
                );
            }
            Err(error) => {
                warn!(
                    vm_id = %vm_id,
                    operation_id = %operation_id,
                    snapshot_name = %snapshot_name,
                    error = %error,
                    "failed to clean up empty snapshot destination; preserving it for inspection"
                );
            }
        }
    }

    fn map_marker_error(error: MarkerReadError) -> RuntimeFailure {
        warn!(error = %error, "restore marker failed validation; failing closed");
        match error {
            MarkerReadError::Invalid(_) => RuntimeFailure::Conflict,
            MarkerReadError::Io(_) => RuntimeFailure::Internal,
        }
    }

    fn write_restore_marker_file(
        vm_dir: &Path,
        phase: RestorePhase,
        snapshot_path: &str,
        restore_options: chv_common::restore_options::RestoreOptions,
    ) -> Result<(), RuntimeFailure> {
        let marker = RestoreMarker {
            phase,
            snapshot_path: snapshot_path.to_string(),
            restore_options,
        };
        restore_marker::write_marker(vm_dir, &marker).map_err(Self::map_marker_error)
    }

    /// Fail-closed recovery validation for the durable OnDemand restore pin.
    /// An OnDemand marker must keep a matching pin whose canonical and staged
    /// artifacts are present and unmodified; non-OnDemand markers must not
    /// carry an unexpected pin.
    fn validate_restore_pin_for_marker(
        vm_dir: &Path,
        marker: &RestoreMarker,
    ) -> Result<(), RuntimeFailure> {
        let resolved = marker
            .restore_options
            .resolve()
            .map_err(|_| RuntimeFailure::InvalidRequest)?;
        let pin = restore_marker::read_pin(vm_dir).map_err(|error| {
            warn!(error = %error, "restore pin failed validation; failing closed");
            match error {
                MarkerReadError::Invalid(_) => RuntimeFailure::Conflict,
                MarkerReadError::Io(_) => RuntimeFailure::Internal,
            }
        })?;
        if !resolved.requires_snapshot_backing() {
            if pin.is_some() {
                warn!(
                    snapshot = %marker.snapshot_path,
                    "non-OnDemand restore marker has an unexpected durable restore pin; failing closed"
                );
                return Err(RuntimeFailure::Conflict);
            }
            return Ok(());
        }
        let Some(pin) = pin else {
            // A failed fresh OnDemand attempt rolls back to RestoreIntent and
            // (usually) restores the previous pin, which is None on a first
            // attempt. Only RestoreIntent may retry without a pin, and only
            // after the phase-specific liveness probe proves the VMM dead;
            // RestoredPaused/Resuming still require the durable pin here.
            if marker.phase == RestorePhase::RestoreIntent {
                warn!(
                    snapshot = %marker.snapshot_path,
                    "OnDemand restore_intent marker has no durable pin after rollback; deferring to proven-dead liveness check"
                );
                return Ok(());
            }
            warn!(
                snapshot = %marker.snapshot_path,
                "OnDemand restore marker is missing its durable restore pin; failing closed"
            );
            return Err(RuntimeFailure::Conflict);
        };
        if pin.canonical_snapshot_path != marker.snapshot_path {
            warn!(
                marker_path = %marker.snapshot_path,
                pin_path = %pin.canonical_snapshot_path,
                "OnDemand restore pin path differs from restore marker; failing closed"
            );
            return Err(RuntimeFailure::Conflict);
        }
        restore_marker::verify_restore_pin_artifacts(&pin).map_err(|reason| {
            warn!(
                snapshot = %marker.snapshot_path,
                reason = %reason,
                "OnDemand restore pin artifacts are unavailable or modified; failing closed"
            );
            RuntimeFailure::Conflict
        })?;
        Ok(())
    }

    async fn create_vm(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        let MutationCommand::CreateVm { definition } = Self::request_command(&operation.request)?
        else {
            // A CreateVm-kind operation carrying a different command is a
            // journal-integrity failure, not a user mistake.
            return Err(RuntimeFailure::InvalidRequest);
        };
        // Layer-B path-safety guard: even a pre-journaled row that bypassed the
        // authority-side `VmDefinition::validate` must never become an
        // fs-mutation primitive (see `is_safe_resource_id`).
        if !is_safe_resource_id(definition.id.as_str()) {
            return Err(RuntimeFailure::InvalidRequest);
        }
        for storage in &definition.storage {
            if !is_safe_resource_id(storage.storage_ref.as_str()) {
                return Err(RuntimeFailure::InvalidRequest);
            }
        }
        for network in &definition.networks {
            if !is_safe_resource_id(network.network_ref.as_str()) {
                return Err(RuntimeFailure::InvalidRequest);
            }
        }
        // #1036/#1015 review: resolve the journal's authoritative VM subject
        // BEFORE any side effect. This used to run only while recording the
        // side-effect map, after the VMM and storage were materialised; a
        // malformed journal then returned `InvalidRequest`, which the control
        // plane treats as releasable, stranding a real VMM/attachment. Now a
        // bad subject is refused while nothing exists.
        let net_multi_queue = crate::process::multi_queue_required_for_boot_vcpus(
            definition.compute.vcpus,
        )
        .map_err(|reason| {
            Self::map_err(ChvError::InvalidArgument {
                field: "compute.vcpus".to_string(),
                reason,
            })
        })?;
        let journal_vm_id = operation
            .operation
            .require_vm_id()
            .map_err(|_| RuntimeFailure::InvalidRequest)?
            .clone();
        let vm_id = definition.id.as_str();
        // #1036/#1015 review: boot-on-create must not bypass the lease fence.
        // Consult it BEFORE any side effect so a fenced create never
        // materialises a VM directory, an attached volume, or a VMM. The
        // create-time boot re-consults it below through
        // `boot_guest_with_fence`; this early check is what keeps a refusal
        // free of side effects. The check is unconditional: even a `Stopped`
        // create would open and attach storage on behalf of a fenced VM.
        self.consult_start_fence(vm_id, op_id).await?;
        // Resolve and verify boot artifacts before any runtime-dir/volume/NIC/
        // VMM side effect. A missing, corrupt, or wrong-architecture artifact
        // fails closed; there is never a firmware fallback.
        let ResolvedDefinitionBoot {
            kernel_path: boot_kernel,
            firmware_path: boot_firmware,
            boot_mode,
            initramfs_path: boot_initramfs,
            cmdline: boot_cmdline,
            boot_identity,
        } = self
            .resolve_definition_boot(&definition)
            .map_err(Self::map_err)?;
        // #1256 slice 2: revalidate hugepage admission inside the node-local
        // serialized materialization critical section before any VMM/runtime
        // side effect, and hold it through VMM materialization.
        let _hugepage_materialization_guard = self
            .begin_hugepage_materialization(
                vm_id,
                OperationKind::CreateVm,
                HugePageMaterializationEvidence::RequiresFreePages,
            )
            .await
            .map_err(MaterializationRevalidationError::into_failure)?;
        let vm_dir = vm_runtime_dir(&self.runtime_dir, vm_id);
        ensure_vm_runtime_dir(&vm_dir)
            .await
            .map_err(Self::map_err)?;
        // Canonicalize and confirm the VM dir is a strict descendant of
        // `{runtime_dir}/vms` (belt-and-braces on top of the id guard).
        if let Err(e) = verify_vm_dir_within_base(&vm_dir, &self.runtime_dir.join("vms")) {
            // The create never reached any attached resource, so the freshly
            // created `vm_dir` is stray: remove it best-effort (log-only so a
            // cleanup failure can never mask the verify failure).
            if let Err(cleanup_err) = tokio::fs::remove_dir_all(&vm_dir).await {
                tracing::warn!(
                    vm_id,
                    error = %cleanup_err,
                    "failed to remove stray vm dir after verify failure"
                );
            }
            return Err(e);
        }

        // #1213: validate any create-time ISO media and boot-order payload
        // before opening storage/NIC side effects. The minimal slice defers a
        // create wizard surface, but a Core definition that carries media or
        // boot order must converge through the same node-local rules.
        let mut canonical_media: Vec<cellhv_core_types::IsoMediaAttachmentRef> = Vec::new();
        for media in &definition.media {
            let canonical = crate::process::validate_iso_media_source(&self.media_roots, media)
                .map_err(Self::map_err)?;
            canonical_media.push(cellhv_core_types::IsoMediaAttachmentRef {
                attachment_id: media.attachment_id.clone(),
                source_path: canonical,
            });
        }
        if !definition.boot_order.is_empty() {
            let firmware_boot = matches!(boot_mode, Some(cellhv_core_types::BootMode::Firmware))
                || (boot_mode.is_none() && boot_firmware.is_some());
            if !firmware_boot {
                return Err(RuntimeFailure::BootOrderDirectKernelUnsupported);
            }
        }
        let mut opened_volumes: Vec<(String, String, bool)> = Vec::new();
        let mut attached_nic_ids: Vec<VmNicAttachmentRef> = Vec::new();
        let mut disks: Vec<VmDiskConfig> = Vec::new();
        let mut nics: Vec<VmNicConfig> = Vec::new();

        for storage in &definition.storage {
            if let Err(e) = self
                .open_and_attach_volume(
                    storage,
                    &vm_dir,
                    vm_id,
                    op_id,
                    &mut disks,
                    &mut opened_volumes,
                )
                .await
            {
                self.teardown_partial_create(
                    vm_id,
                    &vm_dir,
                    &attached_nic_ids,
                    &opened_volumes,
                    op_id,
                )
                .await;
                return Err(e);
            }
        }
        for media in &canonical_media {
            disks.push(VmDiskConfig {
                path: PathBuf::from(&media.source_path),
                read_only: true,
                id: Some(media.attachment_id.clone()),
                serial: None,
                image_type: Some("raw".to_string()),
                direct: false,
                qos: None,
            });
        }
        // Capture the emitted disk order before boot_order promotion so the
        // media-state sidecar preserves the true baseline order for later
        // boot-order clears.
        let base_disk_order: Vec<String> =
            disks.iter().filter_map(|disk| disk.id.clone()).collect();
        if !definition.boot_order.is_empty() {
            let mut ordered = Vec::with_capacity(disks.len());
            for id in &definition.boot_order {
                if let Some(index) = disks
                    .iter()
                    .position(|disk| disk.id.as_deref() == Some(id.as_str()))
                {
                    ordered.push(disks.remove(index));
                }
            }
            ordered.append(&mut disks);
            disks = ordered;
        }
        for network in &definition.networks {
            if let Err(e) = self
                .ensure_and_attach_nic(
                    network,
                    vm_id,
                    op_id,
                    net_multi_queue,
                    &mut nics,
                    &mut attached_nic_ids,
                )
                .await
            {
                self.teardown_partial_create(
                    vm_id,
                    &vm_dir,
                    &attached_nic_ids,
                    &opened_volumes,
                    op_id,
                )
                .await;
                return Err(Self::map_err(e));
            }
        }

        // G5 vsock device: strictly opt-in. The definition carries only
        // the opt-in marker — the node authority owns the addressing.
        // CID: durable, monotonic, node-scoped allocation (never reused;
        // a VMM respawn keeps the CID persisted in vm-config.json).
        // Socket: the device's host-side socket under the VM's runtime
        // dir — the VMM binds it (the host→guest entry; unused by the
        // monitoring transport, which is guest-initiated) and connects
        // out to "<socket>_<port>" per guest connection, which the
        // node-side relay (chv-agent) listens on. Fail closed: an
        // opted-in VM is never silently created device-less. The
        // allocator does blocking I/O (flock cursor); it runs on the
        // blocking pool because this is an async context.
        let vsock = match &definition.vsock {
            Some(_) => {
                let runtime_dir = self.runtime_dir.clone();
                let vm_dir_for_vsock = vm_dir.clone();
                let prepared = tokio::task::spawn_blocking(move || {
                    chv_hypervisor_api::prepare_vm_vsock_device(&runtime_dir, &vm_dir_for_vsock)
                })
                .await
                .map_err(|e| ChvError::Internal {
                    reason: format!("vsock device preparation task failed: {e}"),
                })
                .and_then(|device| {
                    device.map_err(|e| ChvError::Internal {
                        reason: format!("vsock device preparation failed: {e}"),
                    })
                });
                match prepared {
                    Ok(device) => Some(device),
                    Err(error) => {
                        // The volumes and NICs are already attached and the
                        // device was never handed to the hypervisor: give the
                        // prepared resources back exactly like a failed
                        // adapter create.
                        self.teardown_partial_create(
                            vm_id,
                            &vm_dir,
                            &attached_nic_ids,
                            &opened_volumes,
                            op_id,
                        )
                        .await;
                        return Err(Self::map_err(error));
                    }
                }
            }
            None => None,
        };

        let config = VmConfig {
            max_vcpus: definition.compute.max_vcpus,
            max_memory_bytes: definition.compute.max_memory_bytes,
            memory_hotplug_method: definition.compute.memory_hotplug_method,
            vm_id: vm_id.to_string(),
            cpus: definition.compute.vcpus,
            memory_bytes: definition.compute.memory_bytes,
            topology: definition.compute.topology,
            core_scheduling: definition.compute.core_scheduling,
            kernel_path: boot_kernel,
            firmware_path: boot_firmware,
            disks,
            nics,
            api_socket_path: vm_api_socket(&vm_dir),
            cloud_init_userdata: definition.cloud_init_userdata.clone(),
            hypervisor_overrides: definition.hypervisor_tuning.as_ref().map(tuning_to_legacy),
            vsock,
            balloon: definition.balloon,
            platform_identity: definition.platform.clone(),
            boot_mode,
            initramfs_path: boot_initramfs,
            cmdline: boot_cmdline,
            boot_identity,
        };

        if let Err(e) = self.adapter.create_vm(&config, Some(op_id)).await {
            self.teardown_partial_create(vm_id, &vm_dir, &attached_nic_ids, &opened_volumes, op_id)
                .await;
            return Err(Self::map_err(e));
        }
        // The adapter accepted the create: the VMM shell is materialised
        // (CH state `Created`). A requested Running create boots below and
        // updates this to Running on success.
        self.persist_observed_power_state(vm_id, ObservedPowerState::Created)
            .await;

        // Record the in-memory handle map BEFORE any post-materialisation
        // create-time failure (notably initial media-sidecar persistence) so a
        // later delete can still drain the volumes/NICs the created VMM owns.
        //
        // #1036/#1015 review: the VMM and its attached storage are already
        // materialised here. A poisoned mutex is an internal bug, but returning
        // a releasable code (`Internal`) would let the control plane detach the
        // boot volume while the VMM is live. Report the post-materialisation
        // code instead; the delete arm falls back to the durable observed
        // attachments when the in-memory entry could not be recorded.
        {
            let Ok(mut map) = self.side_effects.lock() else {
                warn!(
                    vm_id,
                    operation_id = op_id,
                    "side-effects mutex poisoned after materialising the VMM and storage; \
                     reporting BOOT_DID_NOT_EXECUTE so the control plane retains the boot volume"
                );
                return Err(RuntimeFailure::BootDidNotExecute);
            };
            // Key by the operation's authoritative `vm_id` (equal to
            // definition.id by authority construction, but keeping the map
            // keyed on the operation makes the runtime robust to an
            // inconsistent journal).
            map.insert(
                journal_vm_id.as_str().to_string(),
                VmSideEffects {
                    volumes: opened_volumes,
                    nics: attached_nic_ids,
                    // Distinct network ids in attach order — the last-detach
                    // teardown input (#356 N5).
                    networks: {
                        let mut networks: Vec<String> = Vec::new();
                        for network in &definition.networks {
                            if !networks.contains(&network.network_ref) {
                                networks.push(network.network_ref.clone());
                            }
                        }
                        networks
                    },
                },
            );
        }

        if !canonical_media.is_empty() || !definition.boot_order.is_empty() {
            let persist_result = if self
                .debug_fail_initial_media_persist
                .swap(false, Ordering::SeqCst)
            {
                crate::process::persist_initial_media_state_with_writer(
                    &vm_dir,
                    &canonical_media,
                    &definition.boot_order,
                    &base_disk_order,
                    |_, _| {
                        Err(crate::process::AtomicWriteError::AfterRename(
                            std::io::Error::other("injected initial media sidecar writer failure"),
                        ))
                    },
                )
            } else {
                crate::process::persist_initial_media_state(
                    &vm_dir,
                    &canonical_media,
                    &definition.boot_order,
                    &base_disk_order,
                )
            };
            if let Err(error) = persist_result {
                // The VMM and storage are already materialised; sidecar
                // persistence can be partially durable and the side-effect
                // handles have been retained above. Never report a releasable
                // terminal `Internal` failure here: inspect-required/ambiguous
                // is the truthful class for an uncertain post-materialisation
                // create outcome.
                warn!(
                    vm_id,
                    operation_id = op_id,
                    error = %error,
                    "initial ISO media state persistence failed after VMM materialization; returning Ambiguous with side-effect handles retained"
                );
                return Err(RuntimeFailure::Ambiguous);
            }
        }

        // #1036: a create whose definition requests `Running` must actually
        // boot the guest before the operation reports Succeeded. The adapter
        // create only spawns the VMM (CH state `Created`); the explicit
        // StartVm path issues this same boot. Go through the fence-aware
        // helper so the create-time boot is held to the same authorization
        // (`start_refusal`/`start_admitted`) as an explicit start.
        //
        // The side-effect entry above is deliberately kept on boot failure so
        // a later delete can still drain the volumes/NICs the failed create
        // owns. The boot's underlying adapter error is logged in
        // `boot_guest_with_fence`; the create does not surface its mapped code.
        // The materialised VMM and open volume sessions exist, so the control
        // plane must see the distinct `BOOT_DID_NOT_EXECUTE` code and must
        // not release the boot volume as "never materialised" (#1036/#1015).
        if definition.requested_power_state == RequestedPowerState::Running {
            if let Err(failure) = self.boot_guest_with_fence(vm_id, op_id, false).await {
                // #1032 review: a fail-closed console generation barrier
                // (`RuntimeUnavailable`) is a RETRYABLE lifecycle failure that
                // deliberately never issued `vm.boot`. Preserve it instead of
                // collapsing it into the terminal `BOOT_DID_NOT_EXECUTE`
                // verdict; the side-effect handles are still retained so a
                // retry/delete can drain the materialised VMM and storage.
                // Every other boot failure keeps the #1036/#1015
                // `BOOT_DID_NOT_EXECUTE` retention contract.
                if matches!(failure, RuntimeFailure::RuntimeUnavailable) {
                    warn!(
                        vm_id,
                        operation_id = op_id,
                        "VM create materialised the VMM and storage but the console generation \
                         barrier failed before boot; retaining the VMM/storage and reporting the \
                         retryable runtime-unavailable failure"
                    );
                    return Err(failure);
                }
                warn!(
                    vm_id,
                    operation_id = op_id,
                    error = ?failure,
                    "VM create materialised the VMM and storage but the boot did not execute; \
                     retaining the side-effect handles for delete and reporting BOOT_DID_NOT_EXECUTE"
                );
                return Err(RuntimeFailure::BootDidNotExecute);
            }
        }
        Ok(None)
    }

    /// Open+attach one storage attachment and record its disk config + handle.
    async fn open_and_attach_volume(
        &self,
        storage: &StorageAttachmentRef,
        vm_dir: &Path,
        vm_id: &str,
        op_id: &str,
        disks: &mut Vec<VmDiskConfig>,
        opened: &mut Vec<(String, String, bool)>,
    ) -> Result<(), RuntimeFailure> {
        // Validate and canonicalize the declared type before any stord side
        // effect, exactly like the live attach path: an NFS volume is always
        // exported as `{volume_id}.img` even when its content is qcow2, and
        // an unknown value must not silently become Raw or autodetect.
        let image_type =
            declared_image_type(storage.image_type.as_deref()).map_err(Self::map_err)?;
        let mut normalized = storage.clone();
        normalized.image_type = image_type.map(str::to_string);
        let serial =
            chv_hypervisor_api::virtio_blk_serial_for_volume_id(storage.storage_ref.as_str())
                .map_err(Self::map_err)?;
        // Bind the stord session to the durable Core attachment identity
        // (the projected disk id) rather than letting stord derive a local
        // backend handle; stord keeps that protocol handle separate from the
        // actual backend handle, so later online operations match the same
        // identity.
        let (handle, export_path) = self
            .open_and_attach_volume_handle(
                &normalized,
                vm_dir,
                vm_id,
                op_id,
                Some(normalized.attachment_id.as_str()),
            )
            .await?;
        opened.push((storage.storage_ref.clone(), handle, true));
        disks.push(VmDiskConfig {
            path: PathBuf::from(export_path),
            read_only: storage.read_only,
            id: Some(storage.attachment_id.clone()),
            serial: Some(serial),
            // The declared image type wins; `None` keeps the historical
            // path-extension fallback unchanged.
            image_type: normalized.image_type.clone(),
            // E07.2d: the Core definition carries the CP's O_DIRECT intent
            // (`storage.direct`), so a migratable `nfs` disk is created
            // buffered only when the CP did not ask for `direct=true`.
            // Absent stays absent on the wire and is false here, exactly
            // like the legacy `DiskSpec::direct_io()` accessor.
            direct: storage.direct.unwrap_or(false),
            qos: storage.qos,
        });
        Ok(())
    }

    /// Open (lease acquired by the resource seam before the stord open) and
    /// attach one volume to the VM, returning `(attachment_handle,
    /// export_path)`.
    ///
    /// Used by both create (which records a disk config from the returned
    /// path) and the dynamic AttachVolume operation (which hot-plugs it). An
    /// attach failure closes the just-opened session and releases the lease
    /// before returning, so a refused attach never strands a writer.
    /// Resolve the effective class, locator, options map, and normalized
    /// declared image type for one storage attachment. Shared by the ordinary
    /// write-open path and the destination standby open path so both shape
    /// the class/locator/options identically.
    fn storage_open_plan(
        &self,
        storage: &StorageAttachmentRef,
        vm_dir: &Path,
    ) -> Result<StorageOpenPlan, ChvError> {
        let volume_id = storage.storage_ref.as_str();
        let backend_class = storage
            .backend_class
            .as_deref()
            .unwrap_or(&self.default_backend_class);
        let image_type = declared_image_type(storage.image_type.as_deref())?;
        let nfs_identity = if backend_class == "nfs" {
            Some(nfs_attachment_identity(storage)?)
        } else {
            let carries_identity = storage.nfs_mount_path.is_some()
                || storage.nfs_fsid.is_some()
                || storage.migratable.is_some();
            if carries_identity {
                return Err(ChvError::InvalidArgument {
                    field: "storage.backend_class".to_string(),
                    reason: format!(
                        "backend class '{backend_class}' must not carry the nfs export identity"
                    ),
                });
            }
            None
        };
        let locator = if backend_class == "lvm" {
            chv_hypervisor_api::resources::lvm_locator(&self.lvm_volume_group, volume_id)
        } else if let Some(identity) = &nfs_identity {
            chv_hypervisor_api::resources::nfs_volume_locator(identity.mount_path, volume_id)
                .map_err(|reason| ChvError::InvalidArgument {
                    field: "nfs".to_string(),
                    reason,
                })?
                .to_string_lossy()
                .into_owned()
        } else if let Some(explicit) = storage.locator.as_deref() {
            explicit.to_string()
        } else {
            vm_dir
                .join(format!("{volume_id}.img"))
                .to_string_lossy()
                .into_owned()
        };
        let mut open_options = HashMap::new();
        if let Some(size_bytes) = storage.size_bytes {
            open_options.insert("size_bytes".to_string(), size_bytes.to_string());
        }
        if let Some(seed_from) = storage
            .seed_from
            .as_ref()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            open_options.insert("seed_from".to_string(), seed_from.to_string());
        }
        if let Some(identity) = &nfs_identity {
            open_options.extend(
                chv_hypervisor_api::resources::nfs_locator_options(
                    identity.mount_path,
                    identity.fsid,
                    identity.image_type,
                    identity.migratable,
                )
                .map_err(|reason| ChvError::InvalidArgument {
                    field: "nfs".to_string(),
                    reason,
                })?,
            );
        } else if let Some(declared) = image_type {
            open_options.insert("image_type".to_string(), declared.to_string());
        }
        Ok((
            backend_class.to_string(),
            locator,
            open_options,
            image_type.map(str::to_string),
        ))
    }

    async fn open_and_attach_volume_handle(
        &self,
        storage: &StorageAttachmentRef,
        vm_dir: &Path,
        vm_id: &str,
        op_id: &str,
        explicit_attachment_id: Option<&str>,
    ) -> Result<(String, String), RuntimeFailure> {
        let volume_id = storage.storage_ref.as_str();
        let (backend_class, locator, open_options, _image_type) = self
            .storage_open_plan(storage, vm_dir)
            .map_err(Self::map_err)?;
        let (_volume_id, handle, _export_path) = match explicit_attachment_id {
            Some(attachment_id) => {
                let opened = self
                    .resources
                    .open_volume_with_attachment(
                        volume_id,
                        &backend_class,
                        &locator,
                        storage.read_only,
                        open_options,
                        Some(op_id),
                        Some(attachment_id),
                    )
                    .await
                    .map_err(Self::map_err)?;
                if opened.1 != attachment_id {
                    let returned = opened.1.clone();
                    let original_detail = format!(
                        "stord opened volume {volume_id} with handle '{returned}', expected explicit attachment_id '{attachment_id}'"
                    );
                    match self
                        .resources
                        .close_volume(volume_id, &returned, Some(op_id))
                        .await
                    {
                        Ok(()) => {
                            return Err(RuntimeFailure::Conflict);
                        }
                        Err(close_error) => {
                            let cleanup = format!(
                                "close_volume volume {volume_id} handle '{returned}': {close_error}"
                            );
                            error!(
                                vm_id,
                                volume_id,
                                operation_id = op_id,
                                original = %original_detail,
                                error = %close_error,
                                "stord returned a mismatched explicit attachment handle and the follow-up close also failed; the session may leak its lease"
                            );
                            return Err(RuntimeFailure::VolumeSessionCleanupFailed {
                                original: Box::new(RuntimeFailure::Conflict),
                                original_detail,
                                cleanup,
                            });
                        }
                    }
                }
                opened
            }
            None => self
                .resources
                .open_volume(
                    volume_id,
                    &backend_class,
                    &locator,
                    storage.read_only,
                    open_options,
                    Some(op_id),
                )
                .await
                .map_err(Self::map_err)?,
        };
        match self
            .resources
            .attach_volume_to_vm(volume_id, vm_id, &handle, Some(op_id))
            .await
        {
            Ok((_export_kind, export_path)) => Ok((handle, export_path)),
            Err(error) => match self
                .resources
                .close_volume(volume_id, &handle, Some(op_id))
                .await
            {
                Ok(()) => Err(Self::map_err(error)),
                Err(close_error) => {
                    let original_detail = error.to_string();
                    let cleanup =
                        format!("close_volume volume {volume_id} handle '{handle}': {close_error}");
                    let original = Self::map_err(error);
                    error!(
                        vm_id,
                        volume_id,
                        operation_id = op_id,
                        original = ?original,
                        original_detail = %original_detail,
                        error = %close_error,
                        "attach failed and the follow-up volume close also failed; the session may leak its lease"
                    );
                    Err(RuntimeFailure::VolumeSessionCleanupFailed {
                        original: Box::new(original),
                        original_detail,
                        cleanup,
                    })
                }
            },
        }
    }

    /// E07: dynamically attach one storage volume to a running VM.
    ///
    /// The command already passed the authority gate (validated attachment,
    /// next VM definition journaled). This effector performs the host side
    /// effects in the safe order: open under the lease (the resource seam
    /// grants before stord opens), attach to the VM, then hot-plug the
    /// exported disk into Cloud Hypervisor. A hot-plug failure unwinds the
    /// stord attach/close so the lease is not held by a volume the guest
    /// never saw.
    async fn attach_volume(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        let MutationCommand::AttachVolume {
            vm_id,
            mut attachment,
            online,
        } = Self::request_command(&operation.request)?
        else {
            return Err(RuntimeFailure::InvalidRequest);
        };
        let vm_id = vm_id.as_str();
        if !is_safe_resource_id(vm_id)
            || !is_safe_resource_id(attachment.storage_ref.as_str())
            || !is_safe_resource_id(attachment.attachment_id.as_str())
        {
            return Err(RuntimeFailure::InvalidRequest);
        }
        // Carry the declared storage image type to the hypervisor instead of
        // inferring it from the exported path: an NFS volume is always named
        // `{volume_id}.img`, even when its content is qcow2. Anything other
        // than raw/qcow2 is refused before any stord side effect rather than
        // silently becoming Raw (or falling back to autodetect).
        let image_type =
            declared_image_type(attachment.image_type.as_deref()).map_err(Self::map_err)?;
        let serial =
            chv_hypervisor_api::virtio_blk_serial_for_volume_id(attachment.storage_ref.as_str())
                .map_err(Self::map_err)?;
        // Normalize the value the stord open sees as well: the nfs locator
        // option producer only accepts the lowercase tokens, while the
        // declared identity comparison above is deliberately case-insensitive.
        attachment.image_type = image_type.map(str::to_string);
        let vm_dir = vm_runtime_dir(&self.runtime_dir, vm_id);
        if online {
            // ADR-053 O2b defense in depth: online intent must keep its
            // explicit, non-derived attachment identity and clean local raw
            // detached qualification, prove the VM strictly Running through
            // durable authority and the live VMM, then hot-plug only onto that
            // Running VMM. Any failure before the device step performs no
            // stopped staging/fallback; after the step an unproven outcome
            // preserves the session and reports Ambiguous.
            if attachment.attachment_id == attachment.storage_ref {
                return Err(RuntimeFailure::AttachLegacyIdForbidden);
            }
            let canonical_locator = format!("{}.img", attachment.storage_ref);
            let online_qualified = !attachment.read_only
                && attachment.size_bytes.is_none()
                && attachment.seed_from.is_none()
                && matches!(attachment.backend_class.as_deref(), None | Some("local"))
                && attachment.nfs_mount_path.is_none()
                && attachment.nfs_fsid.is_none()
                && attachment.migratable.is_none()
                && attachment.direct.is_none()
                && attachment
                    .image_type
                    .as_deref()
                    .is_none_or(|image_type| image_type == "raw")
                && attachment.locator.as_deref() == Some(canonical_locator.as_str());
            if !online_qualified {
                return Err(RuntimeFailure::AttachOnlineFieldsInvalid);
            }
            let Some(authority) = self.bound_migration_authority() else {
                return Err(RuntimeFailure::RuntimeUnavailable);
            };
            let parsed_vm = VmId::new(vm_id).map_err(|_| RuntimeFailure::InvalidRequest)?;
            match authority.vm(parsed_vm).await {
                Ok(definition) => {
                    if definition.requested_power_state != RequestedPowerState::Running {
                        return Err(RuntimeFailure::AttachVmNotRunning);
                    }
                    match definition.observed_power_state {
                        ObservedPowerState::Unknown => {
                            return Err(RuntimeFailure::AttachVmStateUnobserved);
                        }
                        ObservedPowerState::Running => {}
                        _ => return Err(RuntimeFailure::AttachVmNotRunning),
                    }
                }
                Err(AuthorityActorError::Service(error))
                    if matches!(error, OperationServiceError::Store(_))
                        && error.class() == cellhv_core_operations::ErrorClass::NotFound =>
                {
                    return Err(RuntimeFailure::AttachVmNotFound);
                }
                Err(_) => return Err(RuntimeFailure::AttachVmStateUnobserved),
            }
            match self.adapter.vm_info(vm_id).await {
                Ok(info) if info.state.eq_ignore_ascii_case("Running") => {}
                Ok(_) => return Err(RuntimeFailure::AttachVmNotRunning),
                Err(ChvError::NotFound { .. }) => return Err(RuntimeFailure::AttachVmNotFound),
                Err(_) => return Err(RuntimeFailure::AttachVmUnreachable),
            }
            if self
                .volume_in_use
                .any_attachment(attachment.storage_ref.as_str())
                .await
                .is_some()
            {
                return Err(RuntimeFailure::AttachVolumeAttached);
            }
            match self.side_effects.lock() {
                Ok(map) => {
                    if map.values().any(|effects| {
                        effects.volumes.iter().any(|(volume_id, handle, _)| {
                            volume_id == attachment.storage_ref.as_str()
                                || handle == attachment.attachment_id.as_str()
                        })
                    }) {
                        return Err(RuntimeFailure::AttachAttachmentConflict);
                    }
                }
                Err(_) => return Err(RuntimeFailure::AttachAttachmentConflict),
            }
            let explicit_attachment_id = attachment.attachment_id.clone();
            let (handle, export_path) = match self
                .open_and_attach_volume_handle(
                    &attachment,
                    &vm_dir,
                    vm_id,
                    op_id,
                    Some(explicit_attachment_id.as_str()),
                )
                .await
            {
                Ok(value) => value,
                Err(failure) => return Err(failure),
            };
            let params = AddDiskParams {
                path: PathBuf::from(&export_path),
                read_only: false,
                id: Some(explicit_attachment_id.clone()),
                serial: Some(serial.clone()),
                image_type: Some("raw".to_string()),
                direct: false,
                qos: attachment.qos,
            };
            let parsed_op = cellhv_core_types::OperationId::new(op_id.to_string())
                .map_err(|_| RuntimeFailure::InvalidRequest)?;
            authority
                .append_operation_event(
                    parsed_op.clone(),
                    format!("{op_id}:online-attach:session-opened"),
                    "attach.session_opened".to_string(),
                    serde_json::json!({
                        "volume_id": attachment.storage_ref.as_str(),
                        "vm_id": vm_id,
                        "attachment_id": explicit_attachment_id.as_str(),
                        "export_path": export_path.as_str(),
                    }),
                )
                .await
                .map_err(|_| RuntimeFailure::Ambiguous)?;
            match self.adapter.add_disk(vm_id, &params, Some(op_id)).await {
                Ok(_accepted) => {
                    let observed = match self
                        .adapter
                        .observe_added_disk(vm_id, &params, Some(op_id))
                        .await
                    {
                        Ok(observation) => observation,
                        Err(error) => {
                            warn!(
                                vm_id,
                                volume_id = attachment.storage_ref.as_str(),
                                attachment_id = explicit_attachment_id.as_str(),
                                operation_id = op_id,
                                error = %error,
                                "online attach could not observe the live disk after add-disk; preserving the session for inspection"
                            );
                            return Err(RuntimeFailure::Ambiguous);
                        }
                    };
                    if observed != AddedDiskObservation::Present {
                        warn!(
                            vm_id,
                            volume_id = attachment.storage_ref.as_str(),
                            attachment_id = explicit_attachment_id.as_str(),
                            operation_id = op_id,
                            observation = ?observed,
                            "online attach add-disk was accepted but the device was not observed present; preserving the session for inspection"
                        );
                        return Err(RuntimeFailure::Ambiguous);
                    }
                    authority
                        .append_operation_event(
                            parsed_op,
                            format!("{op_id}:online-attach:device-added"),
                            "attach.device_added".to_string(),
                            serde_json::json!({
                                "volume_id": attachment.storage_ref.as_str(),
                                "vm_id": vm_id,
                                "attachment_id": explicit_attachment_id.as_str(),
                                "export_path": export_path.as_str(),
                                "observed_device_present": true,
                            }),
                        )
                        .await
                        .map_err(|_| RuntimeFailure::Ambiguous)?;
                    if let Ok(mut map) = self.side_effects.lock() {
                        if let Some(entry) = map.get_mut(vm_id) {
                            entry
                                .volumes
                                .push((attachment.storage_ref.clone(), handle, true));
                        }
                    }
                    return Ok(Some(serde_json::json!({
                        "volume_id": attachment.storage_ref.as_str(),
                        "vm_id": vm_id,
                        "attachment_id": explicit_attachment_id.as_str(),
                        "observed_device_present": true,
                        "guest_visibility": false,
                    })));
                }
                Err(error) if matches!(error, ChvError::AttachDiskNotApplied { .. }) => {
                    let clean = self
                        .unwind_dynamic_attach(vm_id, &attachment.storage_ref, &handle, op_id)
                        .await;
                    return Err(if clean {
                        Self::map_err(error)
                    } else {
                        RuntimeFailure::RuntimeUnavailable
                    });
                }
                Err(error) => {
                    error!(
                        vm_id,
                        volume_id = attachment.storage_ref.as_str(),
                        attachment_id = explicit_attachment_id.as_str(),
                        operation_id = op_id,
                        error = ?error,
                        "online attach add-disk outcome is not proven-not-applied; preserving the session and reporting ambiguity"
                    );
                    return Err(RuntimeFailure::Ambiguous);
                }
            }
        }
        // Stopped/offline attach must bind stord's protocol attachment handle
        // to the same durable Core attachment identity the projected disk and
        // later online operations use. Stord records the explicit id as
        // `attachment_handle` while keeping the backend-derived handle
        // separate, so online resize/session validation matches instead of
        // seeing the backend handle as the session identity.
        let (handle, export_path) = match self
            .open_and_attach_volume_handle(
                &attachment,
                &vm_dir,
                vm_id,
                op_id,
                Some(attachment.attachment_id.as_str()),
            )
            .await
        {
            Ok(value) => value,
            Err(failure) => return Err(failure),
        };
        let params = AddDiskParams {
            path: PathBuf::from(&export_path),
            read_only: attachment.read_only,
            id: Some(attachment.attachment_id.clone()),
            serial: Some(serial.clone()),
            image_type: image_type.map(str::to_string),
            direct: attachment.direct.unwrap_or(false),
            qos: attachment.qos,
        };
        // M1: a stopped VM must still end up with the disk, either attached to
        // a live-but-powered-off VMM (a guest-initiated shutdown keeps the
        // device manager alive under `--no-shutdown`, and a later `/vm.boot`
        // boots that same device set) or staged in the persisted `vm.create`
        // payload when the VMM process is gone (the next start respawns and
        // replays it; explicit operator StopVm always takes this branch). Go
        // through `add_disk` for a reachable VMM so the in-place boot path
        // carries the disk: persisting only the payload would be a lie for a
        // guest-powered-off, still-live VMM. A `NotFound` probe
        // means there is no VMM to attach to, so the payload is the next
        // boot's source. Any other probe error fails closed — never guess
        // "stopped" and silently defer a disk.
        match self.adapter.get_vm_state(vm_id).await {
            Ok(state) => {
                info!(
                    vm_id,
                    state = %state,
                    volume_id = %attachment.storage_ref,
                    operation_id = op_id,
                    "attaching volume to a reachable VMM (hot-plug or next in-place boot)"
                );
                if let Err(error) = self.adapter.add_disk(vm_id, &params, Some(op_id)).await {
                    // Only a proven-not-applied add-disk may be unwound. Any
                    // other failure — already-live buffered/unresolved, or an
                    // indeterminate outcome after a lost response — means the
                    // guest may already own the device; detaching/closing the
                    // stord session would revoke the lease under a live disk.
                    // Keep the session and report the typed failure.
                    if matches!(error, ChvError::AttachDiskNotApplied { .. }) {
                        // The guest never received the disk: detach and close
                        // so the volume is not left attached/leased to a VM
                        // that does not use it. A cleanup failure is escalated
                        // as `RuntimeUnavailable` (the lease may still be
                        // held); otherwise the original typed error is the
                        // cause.
                        let clean = self
                            .unwind_dynamic_attach(vm_id, &attachment.storage_ref, &handle, op_id)
                            .await;
                        return Err(if clean {
                            Self::map_err(error)
                        } else {
                            RuntimeFailure::RuntimeUnavailable
                        });
                    }
                    error!(
                        vm_id,
                        volume_id = %attachment.storage_ref,
                        operation_id = op_id,
                        error = ?error,
                        "add-disk did not prove the device absent; preserving the stord session because the guest may own the live disk"
                    );
                    return Err(Self::map_err(error));
                }
            }
            Err(ChvError::NotFound { .. }) => {
                let mutation = RuntimeStoppedDiskMutation {
                    vm_dir: &vm_dir,
                    params: &params,
                };
                match self
                    .adapter
                    .apply_stopped_vm_network_mutation(vm_id, Some(op_id), &mutation)
                    .await
                {
                    Ok(()) => info!(
                        vm_id,
                        volume_id = %attachment.storage_ref,
                        operation_id = op_id,
                        "attached volume staged in vm-config.json for the next VMM respawn; no VMM is running"
                    ),
                    Err(StoppedVmNetworkMutationError::Failed(error)) => {
                        // Persistence can fail after the atomic rename (a failed
                        // directory fsync), so the next-boot payload may already
                        // contain the disk. The session must not be unwound on an
                        // outcome that is not provably pre-write; report the
                        // failure and preserve the lease.
                        error!(
                            vm_id,
                            volume_id = %attachment.storage_ref,
                            operation_id = op_id,
                            error = %error,
                            "next-boot disk persistence failed with an indeterminate write outcome; preserving the stord session"
                        );
                        return Err(Self::map_err(error));
                    }
                    Err(StoppedVmNetworkMutationError::RequiresStoppedVm { reason }) => {
                        error!(
                            vm_id,
                            volume_id = %attachment.storage_ref,
                            operation_id = op_id,
                            reason = %reason,
                            "stopped-VM disk staging refused: VM state changed and is no longer proven stopped"
                        );
                        return Err(Self::map_err(ChvError::Precondition {
                            code: "VM_NOT_STOPPED".to_string(),
                            reason,
                        }));
                    }
                }
            }
            Err(error) => {
                // Liveness could not be established (and it was not an
                // authoritative `NotFound`). A prior attempt may have
                // hot-plugged the disk, so only a proven-not-live outcome may
                // unwind; preserve the stord session and fail with the typed
                // probe error.
                error!(
                    vm_id,
                    volume_id = %attachment.storage_ref,
                    operation_id = op_id,
                    error = %error,
                    "liveness probe failed with an indeterminate result; preserving the stord session"
                );
                return Err(Self::map_err(error));
            }
        }
        // Track the new handle on an existing in-memory entry only. Creating
        // one here would suppress the durable observed-attachment fallback
        // used by an adopted VM's delete drain (it would look "fully
        // tracked" while its NICs are not). A VM without an entry still
        // works: delete/detach fall back to the observed projection.
        if let Ok(mut map) = self.side_effects.lock() {
            if let Some(entry) = map.get_mut(vm_id) {
                entry
                    .volumes
                    .push((attachment.storage_ref.clone(), handle, true));
            }
        }
        Ok(None)
    }

    /// Undo the stord side of a dynamic attach that will not be used by the
    /// guest. Returns `true` when both the detach and the close succeeded;
    /// a failed step is escalated to `error!` and the caller reports a
    /// terminal `RuntimeUnavailable` so the leaked lease is not silent
    /// (M2: never warn-only when release fails).
    async fn unwind_dynamic_attach(
        &self,
        vm_id: &str,
        storage_ref: &str,
        handle: &str,
        op_id: &str,
    ) -> bool {
        let mut clean = true;
        if let Err(detach_error) = self
            .resources
            .detach_volume_from_vm(storage_ref, vm_id, false, Some(op_id))
            .await
        {
            clean = false;
            error!(
                vm_id,
                volume_id = storage_ref,
                operation_id = op_id,
                error = %detach_error,
                "attach failed and the follow-up detach also failed; the session may stay bound to the VM"
            );
        }
        if let Err(close_error) = self
            .resources
            .close_volume(storage_ref, handle, Some(op_id))
            .await
        {
            clean = false;
            error!(
                vm_id,
                volume_id = storage_ref,
                operation_id = op_id,
                error = %close_error,
                "attach failed and the follow-up close also failed; the session may leak its lease"
            );
        }
        clean
    }

    /// E07: dynamically detach one storage volume from a running VM.
    ///
    /// Order: remove the device from the running VMM first (the guest-scoped
    /// effect), then detach from stord and close the session (which releases
    /// the write lease). A missing device/session is treated as an
    /// idempotent success: a retried detach after a partially applied attempt
    /// must converge, not fail forever.
    ///
    /// Device absence is proven from the live VMM's `vm.info`, using a
    /// two-part check: the id must be absent from both `config.disks` and the
    /// live `device_tree`. Cloud Hypervisor drops the config entry immediately
    /// on remove-device but keeps the device-tree node until the guest handles
    /// the ACPI eject, so config-absent alone is not proof. The check runs
    /// before `vm.remove-device` and again after a failed removal. Proven
    /// absence skips the removal or turns a refused removal into success; a
    /// present or uninspectable live device is never treated as success (#936
    /// discipline). A VM left in the pre-fix state — Cloud Hypervisor still
    /// reserves the device id, so a re-attach fails as
    /// `ATTACH_DISK_NOT_APPLIED` — is cleared by a stop/start, which rebuilds
    /// the CH device manager from `vm-config.json`. `IdentifierNotUnique` is
    /// deliberately not treated as a successful replay.
    async fn detach_volume(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        let MutationCommand::DetachVolume {
            vm_id,
            attachment_id,
            storage_ref,
        } = Self::request_command(&operation.request)?
        else {
            return Err(RuntimeFailure::InvalidRequest);
        };
        let vm_id = vm_id.as_str();
        if !is_safe_resource_id(vm_id)
            || !is_safe_resource_id(attachment_id.as_str())
            || !is_safe_resource_id(storage_ref.as_str())
        {
            return Err(RuntimeFailure::InvalidRequest);
        }
        let vm_dir = vm_runtime_dir(&self.runtime_dir, vm_id);
        let api_socket = vm_api_socket(&vm_dir);
        // Runtime defense-in-depth: an existing media-state sidecar that
        // references this storage attachment from boot_order refuses the
        // detach before any live device or persisted state is mutated.
        if let Err(error) =
            crate::process::preflight_hot_remove_device(&vm_dir, attachment_id.as_str())
        {
            return Err(Self::map_err(error));
        }
        // Prove absence before the CH call: a device that is already gone
        // must not turn a retried detach into a failure. Only a live VMM that
        // positively does not list the id may skip `vm.remove-device`; an
        // uninspectable VMM falls through to the call (and to its error).
        let absent_before = match crate::process::inspect_live_device(
            &api_socket,
            attachment_id.as_str(),
        )
        .await
        {
            Ok(crate::process::LiveDeviceState::Absent) => true,
            Ok(crate::process::LiveDeviceState::Present) => false,
            Ok(crate::process::LiveDeviceState::Uninspectable) => {
                debug!(
                    vm_id,
                    device_id = %attachment_id,
                    operation_id = op_id,
                    "detach: live device state is ambiguous; falling back to vm.remove-device"
                );
                false
            }
            Err(error) => {
                debug!(
                    vm_id,
                    device_id = %attachment_id,
                    operation_id = op_id,
                    error = %error,
                    "detach: could not inspect the live VMM before vm.remove-device; falling back to the removal call"
                );
                false
            }
        };
        if absent_before {
            // Drop it from the persisted payload too: a stale entry would
            // resurrect a volume the desired state removed on the next boot.
            if let Err(error) =
                crate::process::persist_hot_removed_device_checked(&vm_dir, attachment_id.as_str())
            {
                return Err(Self::map_err(error));
            }
            warn!(
                vm_id,
                device_id = %attachment_id,
                operation_id = op_id,
                "detach: device is already absent from the live VMM; treating as already removed"
            );
        } else {
            match self
                .adapter
                .remove_device(vm_id, attachment_id.as_str(), Some(op_id))
                .await
            {
                Ok(()) => {
                    // Keep any existing media-state sidecar in lockstep with
                    // the persisted payload after a successful adapter
                    // removal. ProcessCloudHypervisorAdapter already performs
                    // this checked commit, so this is idempotent there, and it
                    // keeps the runtime-owned invariant for every adapter.
                    if let Err(error) = crate::process::persist_hot_removed_device_checked(
                        &vm_dir,
                        attachment_id.as_str(),
                    ) {
                        return Err(Self::map_err(error));
                    }
                }
                Err(ChvError::NotFound { .. }) => {
                    // A stopped VM has no live VMM device to remove, but the
                    // attachment may have been staged into `vm-config.json` by
                    // M1's stopped-attach path. Drop it there too so the next
                    // boot does not resurrect a volume the desired state removed.
                    if let Err(error) = crate::process::persist_hot_removed_device_checked(
                        &vm_dir,
                        attachment_id.as_str(),
                    ) {
                        return Err(Self::map_err(error));
                    }
                    warn!(
                        vm_id,
                        device_id = %attachment_id,
                        operation_id = op_id,
                        "detach: device is not present in the VMM; treating as already removed"
                    );
                }
                Err(error) => {
                    // Re-inspect instead of parsing CH error text: the removal
                    // may have applied while the reply was lost, or the device
                    // may have vanished between the pre-check and the call.
                    // Only proven absence may complete the detach; a present
                    // or unreadable live device keeps the existing failure and
                    // the stord session (#936).
                    match crate::process::inspect_live_device(&api_socket, attachment_id.as_str())
                        .await
                    {
                        Ok(crate::process::LiveDeviceState::Absent) => {
                            if let Err(error) = crate::process::persist_hot_removed_device_checked(
                                &vm_dir,
                                attachment_id.as_str(),
                            ) {
                                return Err(Self::map_err(error));
                            }
                            warn!(
                                vm_id,
                                device_id = %attachment_id,
                                operation_id = op_id,
                                "detach: vm.remove-device failed but the device is absent from the live VMM; treating as already removed"
                            );
                        }
                        Ok(crate::process::LiveDeviceState::Present) => {
                            return Err(Self::map_err(error));
                        }
                        Ok(crate::process::LiveDeviceState::Uninspectable) => {
                            warn!(
                                vm_id,
                                device_id = %attachment_id,
                                operation_id = op_id,
                                "detach: vm.remove-device failed and the live device state is ambiguous; keeping the failure"
                            );
                            return Err(Self::map_err(error));
                        }
                        Err(inspect_error) => {
                            warn!(
                                vm_id,
                                device_id = %attachment_id,
                                operation_id = op_id,
                                error = %inspect_error,
                                "detach: vm.remove-device failed and the follow-up vm.info also failed; keeping the failure"
                            );
                            return Err(Self::map_err(error));
                        }
                    }
                }
            }
        }
        match self
            .resources
            .detach_volume_from_vm(storage_ref.as_str(), vm_id, false, Some(op_id))
            .await
        {
            Ok(()) => {}
            Err(ChvError::NotFound { .. }) => {
                warn!(
                    vm_id,
                    volume_id = %storage_ref,
                    operation_id = op_id,
                    "detach: stord reports no live attachment; treating as already detached"
                );
            }
            Err(error) => return Err(Self::map_err(error)),
        }
        // Pull a tracked handle (and its attachment flag) so the close uses
        // the exact session this runtime opened. After a restart the map is
        // empty; close whatever detached session stord still holds for the
        // volume instead, which is the same lease-release contract.
        let handle = match self.side_effects.lock() {
            Ok(mut map) => map.get_mut(vm_id).and_then(|entry| {
                let position = entry
                    .volumes
                    .iter()
                    .position(|(volume_id, _, _)| volume_id == storage_ref.as_str())?;
                Some(entry.volumes.remove(position).1)
            }),
            Err(_) => None,
        };
        if let Some(handle) = handle {
            self.resources
                .close_volume(storage_ref.as_str(), &handle, Some(op_id))
                .await
                .map_err(Self::map_err)?;
        } else {
            self.resources
                .close_detached_volume_sessions(storage_ref.as_str(), Some(op_id))
                .await
                .map_err(Self::map_err)?;
        }
        Ok(None)
    }

    /// Ensure topology + attach one NIC and record its config + nic_id.
    #[allow(clippy::too_many_arguments)]
    async fn ensure_and_attach_nic(
        &self,
        network: &cellhv_core_types::NetworkAttachmentRef,
        vm_id: &str,
        op_id: &str,
        multi_queue: bool,
        nics: &mut Vec<VmNicConfig>,
        attached: &mut Vec<VmNicAttachmentRef>,
    ) -> Result<(), ChvError> {
        // #1252a: create uses the same encoded `<attachment_id>::<network_ref>`
        // port identity as stopped-VM attach/replace so the nwd attach id,
        // persisted `net[].id`, and durable sidecar metadata agree.
        let nid =
            crate::process::network_port_id(&network.attachment_id, network.network_ref.as_str());
        let attached_nic = self
            .attach_nic_with_id(network, vm_id, &nid, op_id, "", multi_queue, false)
            .await
            .map_err(|failure| failure.error)?;
        nics.push(attached_nic.config);
        attached.push(attached_nic.nic);
        Ok(())
    }

    /// Ensure topology/firewall and attach one NIC under an explicit nwd NIC
    /// id (`<attachment_id>::<network_ref>`). Create, stopped attach/replace,
    /// and migration all share this attachment-scoped identity so multiple
    /// NICs may share a network and replace can create the new port before
    /// removing the old one.
    #[allow(clippy::too_many_arguments)]
    async fn attach_nic_with_id(
        &self,
        network: &cellhv_core_types::NetworkAttachmentRef,
        vm_id: &str,
        nid: &str,
        op_id: &str,
        replace_mac_address: &str,
        multi_queue: bool,
        require_addressing: bool,
    ) -> Result<AttachedNetworkNic, AttachNicFailure> {
        let network_id = network.network_ref.as_str();
        let bridge = bridge_name_for_network(network_id);
        // Addressing assigned by the control plane (internal IPAM) is carried
        // on the attachment; absent fields fall back to the topology default.
        // An empty CIDR (a network row without one — the BFF's
        // build_agent_vm_spec emits `unwrap_or_default()`) defaults exactly
        // like the legacy reconcile path, so the two authorities cannot
        // diverge on the same data.
        let (ip_address, cidr, gateway) = match &network.addressing {
            Some(addressing) => (
                addressing.ip_address.clone(),
                if addressing.cidr.is_empty() {
                    DEFAULT_NIC_CIDR.to_string()
                } else {
                    addressing.cidr.clone()
                },
                addressing.gateway.clone(),
            ),
            None => (String::new(), DEFAULT_NIC_CIDR.to_string(), String::new()),
        };
        let mac_address = network.mac_address.clone().unwrap_or_default();
        if require_addressing && mac_address.trim().is_empty() {
            return Err(AttachNicFailure {
                phase: AttachNicPhase::PreMutation,
                error: ChvError::InvalidArgument {
                    field: "network.mac_address".to_string(),
                    reason: format!(
                        "refusing network attachment {} without a non-empty MAC address",
                        network.attachment_id
                    ),
                },
            });
        }
        if require_addressing && ip_address.trim().is_empty() {
            return Err(AttachNicFailure {
                phase: AttachNicPhase::PreMutation,
                error: ChvError::InvalidArgument {
                    field: "network.addressing.ip_address".to_string(),
                    reason: format!(
                        "refusing network attachment {} without a non-empty IPAM address",
                        network.attachment_id
                    ),
                },
            });
        }
        let nic_mtu =
            chv_hypervisor_api::normalize_net_mtu(network.l2.as_ref().and_then(|l2| l2.mtu))
                .map_err(|error| AttachNicFailure {
                    phase: AttachNicPhase::PreMutation,
                    error: ChvError::InvalidArgument {
                        field: "network.l2.mtu".to_string(),
                        reason: error.to_string(),
                    },
                })?;
        let l2 = network
            .l2
            .as_ref()
            .map(|l2| chv_hypervisor_api::resources::NetworkL2Spec {
                vlan_id: l2.vlan_id,
                uplink_iface: l2.uplink_iface.clone(),
                l2_segment_id: l2.l2_segment_id.clone(),
                mtu: l2.mtu,
                dhcp_mode: l2.dhcp_mode.clone(),
                migratable: l2.migratable,
                role: l2.role.clone(),
            });
        self.resources
            .ensure_network_topology(
                network_id,
                &bridge,
                &cidr,
                &gateway,
                l2.as_ref(),
                Some(op_id),
            )
            .await
            .map_err(|error| AttachNicFailure {
                phase: AttachNicPhase::PreMutation,
                error,
            })?;
        // Attach-time policy application (#355): every network gets a
        // filtered boundary BEFORE the NIC attaches so no guest traffic
        // can flow outside the CHV boundary. DP4 (ruled 2026-10-08):
        // a non-empty snapshot applies the operator's rules on top of
        // default-deny; no snapshot, a blank, or an empty ruleset
        // (`[]` = no user rules) applies the shared BASELINE (DHCP
        // UDP 67/68, DNS UDP/TCP 53; established/related rides the
        // engine's conntrack head rule) — replacing the pre-DP4 skip
        // (rule-less networks were left unfiltered) and the #360
        // cutoff (an empty ruleset was never applied because bare
        // default-deny with zero allows cut a network's guests off
        // entirely). The version is content-derived so retries are
        // idempotent; nwd records it for later policy re-scoping only.
        // NOTE: a create that fails AFTER this point leaves the applied
        // policy in place — deliberately, exactly like the ensured
        // topology: both are network-scoped (not VM-scoped) state, the
        // create-unwind path only reverses VM-scoped effects, and nwd
        // removes the policy at network teardown.
        // NOTE (pre-existing, unchanged): the HostResourceController
        // seam calls the UNCHECKED nwd variant, so a semantic refusal
        // here is swallowed and the attach proceeds — the follow-up
        // flagged in #355 PR 1; the DP4 baseline does not widen it
        // (a refused baseline leaves the network exactly as
        // unfiltered as the pre-DP4 skip did).
        let baseline = chv_common::firewall::baseline_policy_json();
        let policy_json: &[u8] = match network.firewall_policy_json.as_deref() {
            Some(p) if !chv_common::firewall_ruleset_is_empty(p) => p.as_bytes(),
            _ => baseline.as_bytes(),
        };
        let policy_version = format!(
            "attach-{:016x}",
            chv_common::fnv1a_hash(&String::from_utf8_lossy(policy_json))
        );
        self.resources
            .set_firewall_policy(network_id, &policy_version, policy_json, Some(op_id))
            .await
            .map_err(|error| AttachNicFailure {
                phase: AttachNicPhase::PreMutation,
                error,
            })?;
        let attach_result = self
            .resources
            .attach_vm_nic_replacing(
                nid,
                vm_id,
                network_id,
                &mac_address,
                &ip_address,
                replace_mac_address,
                multi_queue,
                Some(op_id),
            )
            .await
            .map_err(|error| AttachNicFailure {
                phase: AttachNicPhase::NwdAttach,
                error,
            })?;
        Ok(AttachedNetworkNic {
            config: VmNicConfig {
                id: Some(nid.to_string()),
                network_id: network_id.to_string(),
                mac_address: mac_address.clone(),
                ip_address,
                tap_name: attach_result.tap_handle,
                cidr,
                gateway,
                mtu: nic_mtu,
            },
            nic: VmNicAttachmentRef {
                nic_id: nid.to_string(),
                network_id: network_id.to_string(),
                mac_address,
            },
            tap_created: attach_result.tap_created,
        })
    }

    async fn ensure_side_effects_unpoisoned(&self) -> Result<(), RuntimeFailure> {
        match self.side_effects.lock() {
            Ok(_) => Ok(()),
            Err(_) => {
                warn!(
                    "side-effects mutex is poisoned; refusing network attachment mutation fail-closed"
                );
                Err(RuntimeFailure::Internal)
            }
        }
    }

    /// Resolve the authoritative nwd port id for the migration-authority
    /// metadata fallback. #1252a create/attach persist encoded
    /// `<attachment_id>::<network_ref>` ids, while pre-#1252a artifacts use
    /// the legacy bare/id-less convention. The durable payload/sidecar is the
    /// only evidence of which identity version an attachment used: use the
    /// resolved identity when it is unambiguous, and fail closed when no
    /// durable evidence exists or the persisted identities conflict.
    fn authority_attachment_port_id(
        vm_id: &str,
        vm_dir: &Path,
        attachment_id: &str,
        network_id: &str,
        mac_address: &str,
    ) -> Result<String, RuntimeFailure> {
        match crate::process::resolve_persisted_network_port_identity(
            vm_id,
            vm_dir,
            attachment_id,
            network_id,
            mac_address,
        ) {
            Ok(Some(identity)) => Ok(identity.port_id().to_string()),
            Ok(None) => {
                warn!(
                    vm_id,
                    attachment_id,
                    network_id,
                    "refusing network metadata authority fallback: durable artifacts do not establish the attachment port identity version"
                );
                Err(RuntimeFailure::Conflict)
            }
            Err(error) => {
                warn!(
                    vm_id,
                    attachment_id,
                    network_id,
                    error = %error,
                    "refusing network metadata authority fallback: persisted port identity is ambiguous or conflicts"
                );
                Err(Self::map_err(error))
            }
        }
    }

    async fn network_attachment_metadata(
        &self,
        vm_id: &str,
        attachment_id: &str,
        vm_dir: &Path,
    ) -> Result<Option<ResolvedNetworkAttachmentMetadata>, RuntimeFailure> {
        let matches = |port_id: &str, stored_attachment_id: &str| {
            stored_attachment_id == attachment_id
                || crate::process::network_port_matches_attachment(port_id, attachment_id)
        };
        // Durable sidecar metadata is the authoritative recovery source after
        // a restart or for id-less legacy persisted entries.
        let sidecar =
            crate::process::read_network_attachment_metadata(vm_dir).map_err(Self::map_err)?;
        if let Some(entry) = sidecar
            .iter()
            .find(|entry| matches(&entry.port_id, &entry.attachment_id))
        {
            return Ok(Some(ResolvedNetworkAttachmentMetadata {
                port_id: entry.port_id.clone(),
                network_id: entry.network_id.clone(),
                mac_address: entry.mac_address.clone(),
                ip_address: entry.ip_address.clone(),
                cidr: entry.cidr.clone(),
                gateway: entry.gateway.clone(),
                mtu: entry.mtu,
            }));
        }
        let legacy_seed = crate::process::recover_seed_network_addressing(vm_dir);
        let from_mac = |mac: &str| legacy_seed.get(&mac.to_ascii_lowercase()).cloned();
        let sidecar_for_mac = |mac: &str| {
            sidecar
                .iter()
                .find(|entry| entry.mac_address.eq_ignore_ascii_case(mac))
        };
        if let Ok(map) = self.side_effects.lock() {
            if let Some(entry) = map.get(vm_id) {
                if let Some(nic) = entry.nics.iter().find(|nic| {
                    crate::process::network_port_matches_attachment(&nic.nic_id, attachment_id)
                        || nic.nic_id.eq_ignore_ascii_case(attachment_id)
                }) {
                    let sidecar_entry = sidecar_for_mac(&nic.mac_address);
                    let legacy = from_mac(&nic.mac_address);
                    let legacy_forwarded = legacy
                        .as_ref()
                        .map(|value| value.rollback_forwarded_addressing());
                    return Ok(Some(ResolvedNetworkAttachmentMetadata {
                        port_id: nic.nic_id.clone(),
                        network_id: nic.network_id.clone(),
                        mac_address: nic.mac_address.clone(),
                        ip_address: sidecar_entry
                            .map(|entry| entry.ip_address.clone())
                            .or_else(|| legacy.as_ref().map(|value| value.ip_address.clone()))
                            .unwrap_or_default(),
                        cidr: sidecar_entry
                            .map(|entry| entry.cidr.clone())
                            .or_else(|| legacy_forwarded.as_ref().map(|value| value.0.clone()))
                            .unwrap_or_default(),
                        gateway: sidecar_entry
                            .map(|entry| entry.gateway.clone())
                            .or_else(|| legacy_forwarded.as_ref().map(|value| value.1.clone()))
                            .unwrap_or_default(),
                        mtu: sidecar_entry.and_then(|entry| entry.mtu),
                    }));
                }
            }
        } else {
            return Err(RuntimeFailure::Internal);
        }
        let observed = self
            .observed_attachments
            .observed_attachments(vm_id)
            .await
            .map_err(Self::map_err)?;
        if let Some(nic) = observed
            .nics
            .iter()
            .find(|nic| crate::process::network_port_matches_attachment(&nic.nic_id, attachment_id))
        {
            let sidecar_entry = sidecar_for_mac(&nic.mac_address);
            let legacy = from_mac(&nic.mac_address);
            let legacy_forwarded = legacy
                .as_ref()
                .map(|value| value.rollback_forwarded_addressing());
            return Ok(Some(ResolvedNetworkAttachmentMetadata {
                port_id: nic.nic_id.clone(),
                network_id: nic.network_id.clone(),
                mac_address: nic.mac_address.clone(),
                ip_address: sidecar_entry
                    .map(|entry| entry.ip_address.clone())
                    .or_else(|| legacy.as_ref().map(|value| value.ip_address.clone()))
                    .unwrap_or_default(),
                cidr: sidecar_entry
                    .map(|entry| entry.cidr.clone())
                    .or_else(|| legacy_forwarded.as_ref().map(|value| value.0.clone()))
                    .unwrap_or_default(),
                gateway: sidecar_entry
                    .map(|entry| entry.gateway.clone())
                    .or_else(|| legacy_forwarded.as_ref().map(|value| value.1.clone()))
                    .unwrap_or_default(),
                mtu: sidecar_entry.and_then(|entry| entry.mtu),
            }));
        }
        let Some(authority) = self.bound_migration_authority() else {
            return Ok(None);
        };
        let Some(parsed) = VmId::new(vm_id).ok() else {
            return Ok(None);
        };
        let Ok(definition) = authority.vm(parsed).await else {
            return Ok(None);
        };
        let Some(attachment) = definition
            .networks
            .iter()
            .find(|network| network.attachment_id == attachment_id)
        else {
            return Ok(None);
        };
        let addressing = attachment.addressing.as_ref();
        let mac_address = attachment.mac_address.clone().unwrap_or_default();
        let port_id = Self::authority_attachment_port_id(
            vm_id,
            vm_dir,
            attachment_id,
            attachment.network_ref.as_str(),
            &mac_address,
        )?;
        Ok(Some(ResolvedNetworkAttachmentMetadata {
            port_id,
            network_id: attachment.network_ref.clone(),
            mac_address,
            ip_address: addressing
                .map(|addressing| addressing.ip_address.clone())
                .unwrap_or_default(),
            cidr: addressing
                .map(|addressing| addressing.cidr.clone())
                .unwrap_or_default(),
            gateway: addressing
                .map(|addressing| addressing.gateway.clone())
                .unwrap_or_default(),
            mtu: chv_hypervisor_api::normalize_net_mtu(
                attachment.l2.as_ref().and_then(|l2| l2.mtu),
            )
            .map_err(Self::map_err)?,
        }))
    }

    fn reject_ambiguous_persisted_network_port_ids(
        vm_id: &str,
        vm_dir: &Path,
        op_id: &str,
    ) -> Result<(), RuntimeFailure> {
        // No config yet is not an ambiguity: let the normal attach path create
        // side effects and then fail/roll back on the persistence error.
        if !vm_dir.join(crate::process::VM_CONFIG_FILE_NAME).exists() {
            return Ok(());
        }
        let ports = crate::process::read_persisted_network_ports(vm_dir).map_err(Self::map_err)?;
        let ambiguous: Vec<&str> = ports
            .iter()
            .filter_map(|port| port.id.as_deref())
            .filter(|id| id.contains(':') && crate::process::decode_network_port_id(id).is_none())
            .collect();
        if !ambiguous.is_empty() {
            warn!(
                vm_id,
                operation_id = op_id,
                ambiguous_ports = ?ambiguous,
                "refusing network mutation: persisted port ids contain ambiguous colon-containing legacy identities"
            );
            return Err(RuntimeFailure::Conflict);
        }
        Ok(())
    }

    async fn resolve_existing_network_port(
        &self,
        vm_id: &str,
        attachment_id: &str,
        vm_dir: &Path,
        op_id: &str,
    ) -> Result<Option<ResolvedNetworkPort>, RuntimeFailure> {
        Self::reject_ambiguous_persisted_network_port_ids(vm_id, vm_dir, op_id)?;
        let ports = crate::process::read_persisted_network_ports(vm_dir).map_err(Self::map_err)?;
        let metadata = self
            .network_attachment_metadata(vm_id, attachment_id, vm_dir)
            .await?;
        let id_match = ports
            .iter()
            .position(|port| {
                port.id.as_deref().is_some_and(|id| {
                    crate::process::network_port_matches_attachment(id, attachment_id)
                })
            })
            .map(|index| (index, true));
        if let Some((index, _)) = id_match {
            let entry = &ports[index];
            let Some(id) = entry.id.clone() else {
                return Err(RuntimeFailure::InvalidRequest);
            };
            let network_id = crate::process::decode_network_port_id(&id)
                .filter(|(stored, _)| *stored == attachment_id)
                .map(|(_, network)| network.to_string())
                .or_else(|| metadata.as_ref().map(|m| m.network_id.clone()))
                .unwrap_or_default();
            let mac_address = if entry.mac.trim().is_empty() {
                metadata
                    .as_ref()
                    .map(|m| m.mac_address.clone())
                    .unwrap_or_default()
            } else {
                entry.mac.clone()
            };
            let metadata = metadata.filter(|m| {
                m.network_id == network_id
                    || (m.mac_address.eq_ignore_ascii_case(&mac_address))
                    || m.port_id == id
            });
            info!(
                vm_id,
                attachment_id,
                port_id = %id,
                operation_id = op_id,
                "resolved persisted network attachment entry"
            );
            return Ok(Some(ResolvedNetworkPort {
                port_id: id,
                network_id,
                mac_address,
                ip_address: metadata
                    .as_ref()
                    .map(|m| m.ip_address.clone())
                    .unwrap_or_default(),
                cidr: metadata
                    .as_ref()
                    .map(|m| m.cidr.clone())
                    .unwrap_or_default(),
                gateway: metadata
                    .as_ref()
                    .map(|m| m.gateway.clone())
                    .unwrap_or_default(),
                mtu: metadata.as_ref().and_then(|m| m.mtu),
                has_config_entry: true,
            }));
        }
        let id_less: Vec<_> = ports.iter().filter(|port| port.id.is_none()).collect();
        let Some(metadata) = metadata else {
            if !id_less.is_empty() {
                warn!(
                    vm_id,
                    attachment_id,
                    operation_id = op_id,
                    legacy_entries = id_less.len(),
                    "refusing network attachment resolution: legacy id-less persisted entries exist but no durable metadata unambiguously matches this attachment"
                );
                return Err(RuntimeFailure::Conflict);
            }
            return Ok(None);
        };
        if !metadata.mac_address.trim().is_empty() {
            let matches: Vec<_> = id_less
                .iter()
                .filter(|entry| entry.mac.eq_ignore_ascii_case(&metadata.mac_address))
                .collect();
            if matches.len() > 1 {
                warn!(
                    vm_id,
                    attachment_id,
                    operation_id = op_id,
                    mac = %metadata.mac_address,
                    "refusing network attachment resolution: multiple legacy id-less persisted entries match the attachment MAC"
                );
                return Err(RuntimeFailure::Conflict);
            }
            if let Some(entry) = matches.first() {
                return Ok(Some(ResolvedNetworkPort {
                    port_id: metadata.port_id,
                    network_id: metadata.network_id,
                    mac_address: if entry.mac.trim().is_empty() {
                        metadata.mac_address
                    } else {
                        entry.mac.clone()
                    },
                    ip_address: metadata.ip_address,
                    cidr: metadata.cidr,
                    gateway: metadata.gateway,
                    mtu: metadata.mtu,
                    has_config_entry: true,
                }));
            }
        }
        if !id_less.is_empty() {
            warn!(
                vm_id,
                attachment_id,
                operation_id = op_id,
                legacy_entries = id_less.len(),
                "refusing network attachment resolution: legacy id-less persisted entries exist but none matches the attachment metadata"
            );
            return Err(RuntimeFailure::Conflict);
        }
        Ok(Some(ResolvedNetworkPort {
            port_id: metadata.port_id,
            network_id: metadata.network_id,
            mac_address: metadata.mac_address,
            ip_address: metadata.ip_address,
            cidr: metadata.cidr,
            gateway: metadata.gateway,
            mtu: metadata.mtu,
            has_config_entry: false,
        }))
    }

    fn validate_network_port_rollback_addressing(port: &ResolvedNetworkPort) -> Result<(), String> {
        // Preflight MUST accept exactly what nwd's rollback attach path will
        // accept. Dropping a port only to have the compensating re-attach
        // rejected typed InvalidArgument for malformed persisted metadata
        // would leave the VM detached with no rollback. Validate the canonical
        // safe-id contract, MAC, and IPv4 addressing before ANY side effect.
        chv_common::validate_safe_id(&port.network_id).map_err(|reason| {
            format!(
                "cannot roll back network attachment {} with invalid network id {:?}: {reason}",
                port.port_id, port.network_id
            )
        })?;
        if port.mac_address.trim().is_empty() || port.ip_address.trim().is_empty() {
            return Err(format!(
                "cannot roll back network attachment {} without durable MAC and IP addressing (mac={:?}, ip={:?})",
                port.port_id, port.mac_address, port.ip_address
            ));
        }
        chv_common::canonical_mac_address(&port.mac_address).map_err(|reason| {
            format!(
                "cannot roll back network attachment {} with malformed MAC {:?}: {reason}",
                port.port_id, port.mac_address
            )
        })?;
        chv_common::parse_canonical_ipv4_address(&port.ip_address).map_err(|reason| {
            format!(
                "cannot roll back network attachment {} with malformed IP {:?}: {reason}",
                port.port_id, port.ip_address
            )
        })?;
        chv_hypervisor_api::normalize_net_mtu(port.mtu).map_err(|reason| {
            format!(
                "cannot roll back network attachment {} with invalid MTU {:?}: {reason}",
                port.port_id, port.mtu
            )
        })?;
        // Forwarded CIDR/gateway are optional for legacy metadata, but if
        // either was persisted both must form a valid addressing tuple with
        // the guest IP (the same tuple the seed/config path forwards).
        if !port.cidr.is_empty() || !port.gateway.is_empty() {
            if port.cidr.is_empty() || port.gateway.is_empty() {
                return Err(format!(
                    "cannot roll back network attachment {} with incomplete forwarded addressing (cidr={:?}, gateway={:?})",
                    port.port_id, port.cidr, port.gateway
                ));
            }
            chv_common::validate_ipv4_addressing(&port.ip_address, &port.cidr, &port.gateway)
                .map_err(|reason| {
                    format!(
                        "cannot roll back network attachment {} with malformed forwarded addressing (ip={:?}, cidr={:?}, gateway={:?}): {reason}",
                        port.port_id, port.ip_address, port.cidr, port.gateway
                    )
                })?;
        }
        Ok(())
    }

    async fn reattach_existing_network_port(
        &self,
        vm_id: &str,
        port: &ResolvedNetworkPort,
        // Derived and validated during preflight before ANY nwd/topology side
        // effect, so rollback never re-parses (possibly partially updated)
        // persisted config to choose the restored TAP's queue flag.
        multi_queue: bool,
        op_id: &str,
        replace_mac_address: &str,
    ) -> Result<(), ChvError> {
        if let Err(reason) = Self::validate_network_port_rollback_addressing(port) {
            return Err(ChvError::Internal { reason });
        }
        debug!(
            vm_id,
            port_id = %port.port_id,
            network_id = %port.network_id,
            cidr = %port.cidr,
            gateway = %port.gateway,
            multi_queue,
            operation_id = op_id,
            "re-attaching previous network port during rollback"
        );
        self.resources
            .attach_vm_nic_replacing(
                &port.port_id,
                vm_id,
                &port.network_id,
                &port.mac_address,
                &port.ip_address,
                replace_mac_address,
                multi_queue,
                Some(op_id),
            )
            .await
            .map(|_| ())
    }

    fn record_network_side_effect(
        &self,
        vm_id: &str,
        attachment: VmNicAttachmentRef,
        replaced_nic_id: Option<&str>,
    ) -> Result<(), RuntimeFailure> {
        let mut map = self.side_effects.lock().map_err(|_| {
            warn!(
                vm_id,
                "side-effects mutex is poisoned; network side-effect bookkeeping failed"
            );
            RuntimeFailure::Internal
        })?;
        let Some(entry) = map.get_mut(vm_id) else {
            return Ok(());
        };
        if let Some(replaced) = replaced_nic_id {
            entry.nics.retain(|nic| nic.nic_id != replaced);
        }
        entry.nics.retain(|nic| nic.nic_id != attachment.nic_id);
        let network_id = attachment.network_id.clone();
        entry.nics.push(attachment);
        if !network_id.is_empty() && !entry.networks.contains(&network_id) {
            entry.networks.push(network_id);
        }
        Ok(())
    }

    fn remove_network_side_effect(
        &self,
        vm_id: &str,
        nic_id_value: &str,
        network_id: &str,
    ) -> Result<(), RuntimeFailure> {
        let mut map = self.side_effects.lock().map_err(|_| {
            warn!(
                vm_id,
                "side-effects mutex is poisoned; network side-effect bookkeeping failed"
            );
            RuntimeFailure::Internal
        })?;
        let Some(entry) = map.get_mut(vm_id) else {
            return Ok(());
        };
        entry.nics.retain(|nic| nic.nic_id != nic_id_value);
        if !network_id.is_empty() && !entry.nics.iter().any(|nic| nic.network_id == network_id) {
            entry.networks.retain(|network| network != network_id);
        }
        Ok(())
    }

    fn network_mutation_failure(
        vm_id: &str,
        op_id: &str,
        action: &str,
        original: ChvError,
        rollback_failures: Vec<String>,
    ) -> RuntimeFailure {
        let original_detail = original.to_string();
        let mapped = Self::map_err(original);
        if rollback_failures.is_empty() {
            warn!(
                vm_id,
                operation_id = op_id,
                action,
                original_error = %original_detail,
                "network attachment mutation failed; original failure preserved"
            );
            mapped
        } else {
            let rollback = rollback_failures.join("; ");
            error!(
                vm_id,
                operation_id = op_id,
                action,
                original_error = %original_detail,
                rollback_failures = %rollback,
                "network attachment mutation failed and rollback also failed; reporting a combined typed failure retaining the original failure"
            );
            RuntimeFailure::NetworkAttachmentRollbackFailed {
                original: Box::new(mapped),
                original_detail,
                rollback,
            }
        }
    }

    async fn apply_attach_network_locked(
        &self,
        vm_id: &str,
        op_id: &str,
        attachment: &cellhv_core_types::NetworkAttachmentRef,
    ) -> Result<(), RuntimeFailure> {
        self.ensure_side_effects_unpoisoned().await?;
        let vm_dir = vm_runtime_dir(&self.runtime_dir, vm_id);
        Self::reject_ambiguous_persisted_network_port_ids(vm_id, &vm_dir, op_id)?;
        let multi_queue =
            crate::process::read_persisted_new_nic_multi_queue(&vm_dir).map_err(Self::map_err)?;
        let port_id =
            crate::process::network_port_id(&attachment.attachment_id, &attachment.network_ref);
        let attached = self
            .attach_nic_with_id(attachment, vm_id, &port_id, op_id, "", multi_queue, true)
            .await
            .map_err(|failure| Self::map_err(failure.error))?;
        let AttachedNetworkNic {
            config,
            nic,
            tap_created,
        } = attached;
        let change = crate::process::PersistedNetworkConfigChange::Upsert {
            attachment_id: attachment.attachment_id.clone(),
            entry: crate::process::NetworkPortEntry {
                id: port_id.clone(),
                mac: config.mac_address.clone(),
                tap: config.tap_name.clone(),
                mtu: config.mtu,
            },
        };
        let metadata_change = crate::process::PersistedNetworkMetadataChange::Upsert(
            crate::process::PersistedNetworkAttachmentMetadata {
                port_id: port_id.clone(),
                attachment_id: attachment.attachment_id.clone(),
                network_id: attachment.network_ref.clone(),
                mac_address: config.mac_address.clone(),
                ip_address: config.ip_address.clone(),
                cidr: config.cidr.clone(),
                gateway: config.gateway.clone(),
                mtu: config.mtu,
            },
        );
        if let Err(error) = crate::process::persist_network_attachment_update(
            &vm_dir,
            vm_id,
            &change,
            &metadata_change,
        )
        .await
        {
            let mut rollback_failures = Vec::new();
            if tap_created {
                error!(
                    vm_id,
                    attachment_id = %attachment.attachment_id,
                    port_id = %port_id,
                    operation_id = op_id,
                    error = %error,
                    "network config persistence failed after nwd attach; rolling back the newly created port"
                );
                if let Err(rollback_error) = self
                    .resources
                    .detach_vm_nic(
                        &port_id,
                        vm_id,
                        &attachment.network_ref,
                        &config.mac_address,
                        Some(op_id),
                    )
                    .await
                {
                    rollback_failures.push(format!("detach new port {port_id}: {rollback_error}"));
                }
            } else {
                warn!(
                    vm_id,
                    attachment_id = %attachment.attachment_id,
                    port_id = %port_id,
                    operation_id = op_id,
                    error = %error,
                    "network config persistence failed after nwd attach; reused pre-existing tap left intact (not deleted)"
                );
            }
            return Err(Self::network_mutation_failure(
                vm_id,
                op_id,
                "attach",
                error,
                rollback_failures,
            ));
        }
        self.record_network_side_effect(vm_id, nic, None)?;
        info!(
            vm_id,
            attachment_id = %attachment.attachment_id,
            network_id = %attachment.network_ref,
            operation_id = op_id,
            "attached network NIC to stopped VM"
        );
        Ok(())
    }

    async fn apply_detach_network_locked(
        &self,
        vm_id: &str,
        op_id: &str,
        attachment_id: &str,
    ) -> Result<(), RuntimeFailure> {
        self.ensure_side_effects_unpoisoned().await?;
        let vm_dir = vm_runtime_dir(&self.runtime_dir, vm_id);
        let Some(existing) = self
            .resolve_existing_network_port(vm_id, attachment_id, &vm_dir, op_id)
            .await?
        else {
            info!(
                vm_id,
                attachment_id,
                operation_id = op_id,
                "network attachment is already detached; converging idempotently"
            );
            return Ok(());
        };
        if let Err(reason) = Self::validate_network_port_rollback_addressing(&existing) {
            warn!(
                vm_id,
                attachment_id,
                port_id = %existing.port_id,
                operation_id = op_id,
                reason = %reason,
                "refusing side-effectful network detach: durable rollback addressing is unavailable"
            );
            return Err(RuntimeFailure::Conflict);
        }
        // Derive the restored port's queue requirement during preflight too:
        // malformed persisted net queue fields must fail closed before the
        // nwd detach/topology side effect rather than making rollback fail
        // after deleting the old TAP.
        let existing_multi_queue = match crate::process::persisted_network_port_multi_queue(
            &vm_dir,
            &existing.port_id,
        ) {
            Ok(value) => value,
            Err(error) => {
                warn!(
                    vm_id,
                    attachment_id,
                    port_id = %existing.port_id,
                    operation_id = op_id,
                    reason = %error,
                    "refusing side-effectful network detach: persisted net queue layout is malformed"
                );
                return Err(Self::map_err(error));
            }
        };
        self.resources
            .detach_vm_nic(
                &existing.port_id,
                vm_id,
                &existing.network_id,
                &existing.mac_address,
                Some(op_id),
            )
            .await
            .map_err(Self::map_err)?;
        let change = crate::process::PersistedNetworkConfigChange::Remove {
            attachment_id: attachment_id.to_string(),
            mac_hint: Some(existing.mac_address.clone()),
        };
        let metadata_change = crate::process::PersistedNetworkMetadataChange::Remove {
            attachment_id: attachment_id.to_string(),
        };
        if let Err(error) = crate::process::persist_network_attachment_update(
            &vm_dir,
            vm_id,
            &change,
            &metadata_change,
        )
        .await
        {
            error!(
                vm_id,
                attachment_id,
                port_id = %existing.port_id,
                operation_id = op_id,
                error = %error,
                "network config persistence failed after nwd detach; restoring the previous port"
            );
            let mut rollback_failures = Vec::new();
            if let Err(rollback_error) = self
                .reattach_existing_network_port(vm_id, &existing, existing_multi_queue, op_id, "")
                .await
            {
                rollback_failures.push(format!(
                    "reattach previous port {}: {rollback_error}",
                    existing.port_id
                ));
            }
            return Err(Self::network_mutation_failure(
                vm_id,
                op_id,
                "detach",
                error,
                rollback_failures,
            ));
        }
        self.remove_network_side_effect(vm_id, &existing.port_id, &existing.network_id)?;
        info!(
            vm_id,
            attachment_id,
            network_id = %existing.network_id,
            operation_id = op_id,
            "detached network NIC from stopped VM"
        );
        Ok(())
    }

    async fn apply_replace_network_attachment_locked(
        &self,
        vm_id: &str,
        op_id: &str,
        attachment_id: &str,
        attachment: &cellhv_core_types::NetworkAttachmentRef,
    ) -> Result<(), RuntimeFailure> {
        self.ensure_side_effects_unpoisoned().await?;
        let vm_dir = vm_runtime_dir(&self.runtime_dir, vm_id);
        let new_multi_queue =
            crate::process::read_persisted_new_nic_multi_queue(&vm_dir).map_err(Self::map_err)?;
        let Some(existing) = self
            .resolve_existing_network_port(vm_id, attachment_id, &vm_dir, op_id)
            .await?
        else {
            warn!(
                vm_id,
                attachment_id,
                network_id = %attachment.network_ref,
                operation_id = op_id,
                config_net_entries = crate::process::read_persisted_network_ports(&vm_dir)
                    .map(|ports| ports.len())
                    .unwrap_or(0),
                "replace network attachment refused: no persisted or observed config entry for the target attachment"
            );
            return Err(RuntimeFailure::InvalidRequest);
        };
        if !existing.has_config_entry {
            warn!(
                vm_id,
                attachment_id,
                network_id = %attachment.network_ref,
                operation_id = op_id,
                config_net_entries = crate::process::read_persisted_network_ports(&vm_dir)
                    .map(|ports| ports.len())
                    .unwrap_or(0),
                "replace network attachment refused: target attachment has no persisted vm-config.json net entry"
            );
            return Err(RuntimeFailure::InvalidRequest);
        }
        // Every later rollback path re-attaches this previous port through nwd.
        // Refuse before ANY replace side effect when durable rollback
        // addressing (network, MAC, IP) is unavailable, matching detach's
        // fail-closed typed Conflict instead of detaching the old port and
        // then failing rollback with an internal error.
        if let Err(reason) = Self::validate_network_port_rollback_addressing(&existing) {
            warn!(
                vm_id,
                attachment_id,
                port_id = %existing.port_id,
                operation_id = op_id,
                reason = %reason,
                "refusing side-effectful network replace: durable rollback addressing is unavailable"
            );
            return Err(RuntimeFailure::Conflict);
        }
        // Derive the restored port's queue requirement during preflight too:
        // malformed persisted net queue fields must fail closed before any
        // replace side effect instead of making rollback fail later.
        let existing_multi_queue = match crate::process::persisted_network_port_multi_queue(
            &vm_dir,
            &existing.port_id,
        ) {
            Ok(value) => value,
            Err(error) => {
                warn!(
                    vm_id,
                    attachment_id,
                    port_id = %existing.port_id,
                    operation_id = op_id,
                    reason = %error,
                    "refusing side-effectful network replace: persisted net queue layout is malformed"
                );
                return Err(Self::map_err(error));
            }
        };
        let new_port_id =
            crate::process::network_port_id(&attachment.attachment_id, &attachment.network_ref);
        let old_port_removed = existing.port_id != new_port_id;
        let same_port_queue_change = !old_port_removed && new_multi_queue != existing_multi_queue;
        if same_port_queue_change {
            // nwd reuses an existing same-port TAP as-is, so a same-port
            // replace that changes the required queue layout must delete the
            // old TAP first. Otherwise the TAP would keep the wrong
            // IFF_MULTI_QUEUE flag while the new config persists a different
            // num_queues, making the next cold boot fail. Pre-detaching makes
            // nwd create a fresh TAP with the requested flag.
            if let Err(error) = self
                .resources
                .detach_vm_nic(
                    &existing.port_id,
                    vm_id,
                    &existing.network_id,
                    &existing.mac_address,
                    Some(op_id),
                )
                .await
            {
                let mut rollback_failures = Vec::new();
                // The detach may have failed before mutating anything or may
                // have left the TAP in an uncertain state; re-attaching the
                // previous port with its cached queue layout is idempotent
                // and re-asserts the durable old DHCP reservation.
                if let Err(rollback_error) = self
                    .reattach_existing_network_port(
                        vm_id,
                        &existing,
                        existing_multi_queue,
                        op_id,
                        "",
                    )
                    .await
                {
                    rollback_failures.push(format!(
                        "reattach previous port {}: {rollback_error}",
                        existing.port_id
                    ));
                }
                return Err(Self::network_mutation_failure(
                    vm_id,
                    op_id,
                    "replace-pre-detach",
                    error,
                    rollback_failures,
                ));
            }
        }
        // Same-port replace passes the previous MAC so nwd releases its DHCP
        // reservation when the MAC changes (same-MAC new-IP updates in place).
        let replace_mac_address = if old_port_removed {
            ""
        } else {
            existing.mac_address.as_str()
        };
        let attached = match self
            .attach_nic_with_id(
                attachment,
                vm_id,
                &new_port_id,
                op_id,
                replace_mac_address,
                new_multi_queue,
                true,
            )
            .await
        {
            Ok(value) => value,
            Err(failure) => {
                let mut rollback_failures = Vec::new();
                let nwd_attach_attempted = failure.phase == AttachNicPhase::NwdAttach;
                // Only an attempted nwd attach can have mutated a reused
                // same-port tap, and a queue-layout change pre-detached the
                // old port before this attach. Pre-mutation failures with an
                // unchanged queue layout never touched the previous port, so
                // do not issue a needless reattach that could mask the
                // original error.
                if !old_port_removed && (nwd_attach_attempted || same_port_queue_change) {
                    let attempted_mac = attachment.mac_address.clone().unwrap_or_default();
                    let rollback_replace_mac = if nwd_attach_attempted
                        && !attempted_mac.trim().is_empty()
                        && !attempted_mac.eq_ignore_ascii_case(&existing.mac_address)
                    {
                        attempted_mac.as_str()
                    } else {
                        ""
                    };
                    // A failed same-port attach whose requested queue layout
                    // differs from the previous port's may have created a TAP
                    // that nwd could not compensate (e.g. rollback itself
                    // failed), leaving a TAP with the wrong multi_queue flag.
                    // Detach the shared port id first so re-attaching the old
                    // port recreates its TAP with the persisted old flag.
                    // Passing the durable old MAC matches nwd's prior
                    // attachment metadata; the re-attach below releases the
                    // attempted new MAC's DHCP reservation.
                    if nwd_attach_attempted && new_multi_queue != existing_multi_queue {
                        if let Err(detach_error) = self
                            .resources
                            .detach_vm_nic(
                                &existing.port_id,
                                vm_id,
                                &existing.network_id,
                                &existing.mac_address,
                                Some(op_id),
                            )
                            .await
                        {
                            rollback_failures.push(format!(
                                "detach failed new port {}: {detach_error}",
                                existing.port_id
                            ));
                        }
                    }
                    if let Err(rollback_error) = self
                        .reattach_existing_network_port(
                            vm_id,
                            &existing,
                            existing_multi_queue,
                            op_id,
                            rollback_replace_mac,
                        )
                        .await
                    {
                        rollback_failures.push(format!(
                            "reattach previous port {}: {rollback_error}",
                            existing.port_id
                        ));
                    }
                }
                return Err(Self::network_mutation_failure(
                    vm_id,
                    op_id,
                    "replace-attach",
                    failure.error,
                    rollback_failures,
                ));
            }
        };
        if same_port_queue_change && !attached.tap_created {
            // Pre-detach should force nwd to create a fresh TAP for the new
            // queue layout. If nwd still reports a reused TAP, fail closed and
            // restore the previous port rather than persisting a layout that
            // contradicts the TAP flag.
            let mut rollback_failures = Vec::new();
            let attempted_mac = attached.config.mac_address.as_str();
            let rollback_replace_mac = if !attempted_mac.trim().is_empty()
                && !attempted_mac.eq_ignore_ascii_case(&existing.mac_address)
            {
                attempted_mac
            } else {
                ""
            };
            if let Err(detach_error) = self
                .resources
                .detach_vm_nic(
                    &new_port_id,
                    vm_id,
                    &attachment.network_ref,
                    &attached.config.mac_address,
                    Some(op_id),
                )
                .await
            {
                rollback_failures.push(format!("detach new port {new_port_id}: {detach_error}"));
            }
            if let Err(rollback_error) = self
                .reattach_existing_network_port(
                    vm_id,
                    &existing,
                    existing_multi_queue,
                    op_id,
                    rollback_replace_mac,
                )
                .await
            {
                rollback_failures.push(format!(
                    "reattach previous port {}: {rollback_error}",
                    existing.port_id
                ));
            }
            return Err(Self::network_mutation_failure(
                vm_id,
                op_id,
                "replace-attach-reused-tap",
                ChvError::Internal {
                    reason: format!(
                        "nwd reused an existing TAP for {new_port_id} after queue-layout pre-detach"
                    ),
                },
                rollback_failures,
            ));
        }
        let AttachedNetworkNic {
            config: new_config,
            nic: new_nic,
            tap_created: new_tap_created,
        } = attached;
        let new_entry = crate::process::NetworkPortEntry {
            id: new_port_id.clone(),
            mac: new_config.mac_address.clone(),
            tap: new_config.tap_name.clone(),
            mtu: new_config.mtu,
        };
        if old_port_removed {
            if let Err(error) = self
                .resources
                .detach_vm_nic(
                    &existing.port_id,
                    vm_id,
                    &existing.network_id,
                    &existing.mac_address,
                    Some(op_id),
                )
                .await
            {
                let mut rollback_failures = Vec::new();
                error!(
                    vm_id,
                    attachment_id,
                    old_port_id = %existing.port_id,
                    new_port_id = %new_port_id,
                    operation_id = op_id,
                    error = %error,
                    "old network port detach failed during replace; rolling back the new port"
                );
                if new_tap_created {
                    if let Err(rollback_error) = self
                        .resources
                        .detach_vm_nic(
                            &new_port_id,
                            vm_id,
                            &attachment.network_ref,
                            &new_config.mac_address,
                            Some(op_id),
                        )
                        .await
                    {
                        rollback_failures
                            .push(format!("detach new port {new_port_id}: {rollback_error}"));
                    }
                } else {
                    warn!(
                        vm_id,
                        new_port_id = %new_port_id,
                        operation_id = op_id,
                        "old network port detach failed; replacement reused a pre-existing tap and was left intact during rollback"
                    );
                }
                return Err(Self::network_mutation_failure(
                    vm_id,
                    op_id,
                    "replace-old-detach",
                    error,
                    rollback_failures,
                ));
            }
        }
        let change = crate::process::PersistedNetworkConfigChange::Replace {
            attachment_id: attachment_id.to_string(),
            mac_hint: Some(existing.mac_address.clone()),
            new: new_entry,
        };
        let metadata_change = crate::process::PersistedNetworkMetadataChange::Upsert(
            crate::process::PersistedNetworkAttachmentMetadata {
                port_id: new_port_id.clone(),
                attachment_id: attachment.attachment_id.clone(),
                network_id: attachment.network_ref.clone(),
                mac_address: new_config.mac_address.clone(),
                ip_address: new_config.ip_address.clone(),
                cidr: new_config.cidr.clone(),
                gateway: new_config.gateway.clone(),
                mtu: new_config.mtu,
            },
        );
        if let Err(error) = crate::process::persist_network_attachment_update(
            &vm_dir,
            vm_id,
            &change,
            &metadata_change,
        )
        .await
        {
            error!(
                vm_id,
                attachment_id,
                old_port_id = %existing.port_id,
                new_port_id = %new_port_id,
                operation_id = op_id,
                error = %error,
                "network config persistence failed during replace; rolling back the port swap"
            );
            let mut rollback_failures = Vec::new();
            // Re-ensure the previous port metadata and DHCP reservation even
            // when the replacement reused the same port id (same attachment
            // and network): nwd attach is idempotent on the existing tap. When
            // the port was reused and the MAC changed, release the new MAC's
            // just-written reservation as part of the rollback.
            let rollback_replace_mac = if !old_port_removed
                && !new_config
                    .mac_address
                    .eq_ignore_ascii_case(&existing.mac_address)
            {
                new_config.mac_address.as_str()
            } else {
                ""
            };
            // Same-port replace that created a new TAP (or changed the queue
            // layout): delete the replacement TAP BEFORE re-attaching the
            // previous port. Both share the same port id/TAP name, so nwd would
            // otherwise reuse the newly created TAP as-is even when its
            // multi_queue flag contradicts the restored legacy persisted net
            // entry (plain TAP). Detaching first makes the re-attach recreate
            // the TAP with the old persisted queue flag.
            if !old_port_removed && (new_tap_created || same_port_queue_change) {
                if let Err(rollback_error) = self
                    .resources
                    .detach_vm_nic(
                        &new_port_id,
                        vm_id,
                        &attachment.network_ref,
                        &new_config.mac_address,
                        Some(op_id),
                    )
                    .await
                {
                    rollback_failures
                        .push(format!("detach new port {new_port_id}: {rollback_error}"));
                }
            }
            if let Err(rollback_error) = self
                .reattach_existing_network_port(
                    vm_id,
                    &existing,
                    existing_multi_queue,
                    op_id,
                    rollback_replace_mac,
                )
                .await
            {
                rollback_failures.push(format!(
                    "reattach previous port {}: {rollback_error}",
                    existing.port_id
                ));
            }
            // Always attempt to remove the replacement port even when
            // restoring the previous port failed; never orphan a newly
            // created port. A reused pre-existing tap is left intact.
            if old_port_removed {
                if new_tap_created {
                    if let Err(rollback_error) = self
                        .resources
                        .detach_vm_nic(
                            &new_port_id,
                            vm_id,
                            &attachment.network_ref,
                            &new_config.mac_address,
                            Some(op_id),
                        )
                        .await
                    {
                        rollback_failures
                            .push(format!("detach new port {new_port_id}: {rollback_error}"));
                    }
                } else {
                    warn!(
                        vm_id,
                        new_port_id = %new_port_id,
                        operation_id = op_id,
                        "replace rollback left a reused pre-existing replacement tap intact (not deleted)"
                    );
                }
            }
            return Err(Self::network_mutation_failure(
                vm_id,
                op_id,
                "replace-config-persist",
                error,
                rollback_failures,
            ));
        }
        self.record_network_side_effect(
            vm_id,
            new_nic,
            old_port_removed.then_some(existing.port_id.as_str()),
        )?;
        info!(
            vm_id,
            attachment_id,
            old_network_id = %existing.network_id,
            new_network_id = %attachment.network_ref,
            new_port_id = %new_port_id,
            operation_id = op_id,
            "replaced network NIC on stopped VM"
        );
        Ok(())
    }

    fn map_media_persist_error(
        error: ChvError,
        action: &StoppedMediaMutationAction,
    ) -> RuntimeFailure {
        warn!(error = %error, "ISO media/boot-order persisted-config mutation failed");
        match error {
            ChvError::OutcomeUnknown { .. } | ChvError::Timeout { .. } => RuntimeFailure::Ambiguous,
            ChvError::Precondition { code, reason } => {
                if let Some(failure) = Self::media_boot_failure_for_code(&code) {
                    return failure;
                }
                // Unknown preconditions are not evidence of a direct-kernel
                // refusal or an ISO-media defect; use the generic mapping.
                Self::map_err(ChvError::Precondition { code, reason })
            }
            ChvError::InvalidArgument { .. } => match action {
                // Persisted boot-order duplicate/unknown references are
                // request-invalid, not direct-kernel refusals.
                StoppedMediaMutationAction::UpdateBootOrder { .. } => {
                    RuntimeFailure::InvalidRequest
                }
                _ => RuntimeFailure::IsoMediaInvalid,
            },
            ChvError::Conflict { .. } => {
                // Detach conflicts include storage-disk id collisions; only
                // the exact boot-order reference precondition above maps to
                // IsoMediaDetachReferencedByBootOrder.
                RuntimeFailure::Conflict
            }
            other => Self::map_err(other),
        }
    }

    async fn apply_media_boot_mutation_locked(
        &self,
        vm_id: &str,
        op_id: &str,
        action: &StoppedMediaMutationAction,
    ) -> Result<(), RuntimeFailure> {
        let vm_dir = vm_runtime_dir(&self.runtime_dir, vm_id);
        let vm_dir_check = vm_dir.clone();
        let vm_id_log = vm_id.to_string();
        let op_id_log = op_id.to_string();
        let action_owned = match action {
            StoppedMediaMutationAction::Attach { attachment } => {
                StoppedMediaMutationAction::Attach {
                    attachment: attachment.clone(),
                }
            }
            StoppedMediaMutationAction::Detach { attachment_id } => {
                StoppedMediaMutationAction::Detach {
                    attachment_id: attachment_id.clone(),
                }
            }
            StoppedMediaMutationAction::UpdateBootOrder {
                ordered_attachment_ids,
            } => StoppedMediaMutationAction::UpdateBootOrder {
                ordered_attachment_ids: ordered_attachment_ids.clone(),
            },
        };
        let media_roots = self.media_roots.clone();
        let result = tokio::task::spawn_blocking(move || match action_owned {
            StoppedMediaMutationAction::Attach { attachment } => {
                crate::process::persist_iso_media_attach(&vm_dir_check, &media_roots, &attachment)
                    .map_err(|error| (error, "attach_iso_media"))
            }
            StoppedMediaMutationAction::Detach { attachment_id } => {
                crate::process::persist_iso_media_detach(&vm_dir_check, &attachment_id)
                    .map_err(|error| (error, "detach_iso_media"))
            }
            StoppedMediaMutationAction::UpdateBootOrder {
                ordered_attachment_ids,
            } => crate::process::persist_boot_order(&vm_dir_check, &ordered_attachment_ids)
                .map_err(|error| (error, "update_boot_order")),
        })
        .await
        .map_err(|error| {
            error!(
                vm_id = vm_id_log,
                operation_id = op_id_log,
                error = %error,
                "ISO media/boot-order blocking persistence task failed"
            );
            RuntimeFailure::Internal
        })?;
        match result {
            Ok(()) => {
                info!(
                    vm_id,
                    operation_id = op_id,
                    "persisted stopped-VM ISO media/boot-order next-boot configuration"
                );
                Ok(())
            }
            Err((error, _phase)) => Err(Self::map_media_persist_error(error, action)),
        }
    }

    async fn apply_stopped_media_mutation(
        &self,
        vm_id: &str,
        op_id: &str,
        action: StoppedMediaMutationAction,
    ) -> Result<(), RuntimeFailure> {
        let failure = Arc::new(Mutex::new(None));
        let is_boot_order = matches!(action, StoppedMediaMutationAction::UpdateBootOrder { .. });
        let mutation = RuntimeStoppedMediaMutation {
            runtime: self,
            vm_id: vm_id.to_string(),
            op_id: op_id.to_string(),
            action,
            failure: Arc::clone(&failure),
        };
        match self
            .adapter
            .apply_stopped_vm_network_mutation(vm_id, Some(op_id), &mutation)
            .await
        {
            Ok(()) => Ok(()),
            Err(StoppedVmNetworkMutationError::RequiresStoppedVm { reason }) => {
                warn!(
                    vm_id,
                    operation_id = op_id,
                    reason = %reason,
                    "ISO media/boot-order mutation refused: VM is not proven stopped"
                );
                Err(if is_boot_order {
                    RuntimeFailure::BootOrderVmNotStopped
                } else {
                    RuntimeFailure::IsoMediaVmNotStopped
                })
            }
            Err(StoppedVmNetworkMutationError::Failed(error)) => {
                let captured = failure
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                match captured {
                    Some(failure) => Err(failure),
                    None => Err(Self::map_err(error)),
                }
            }
        }
    }

    async fn attach_iso_media(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        let MutationCommand::AttachIsoMedia { vm_id, attachment } =
            Self::request_command(&operation.request)?
        else {
            return Err(RuntimeFailure::InvalidRequest);
        };
        let vm_id = vm_id.as_str();
        if !is_safe_resource_id(vm_id) || !is_safe_resource_id(&attachment.attachment_id) {
            return Err(RuntimeFailure::InvalidRequest);
        }
        attachment
            .validate()
            .map_err(|_| RuntimeFailure::IsoMediaInvalid)?;
        self.apply_stopped_media_mutation(
            vm_id,
            op_id,
            StoppedMediaMutationAction::Attach { attachment },
        )
        .await?;
        Ok(None)
    }

    async fn detach_iso_media(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        let MutationCommand::DetachIsoMedia {
            vm_id,
            attachment_id,
        } = Self::request_command(&operation.request)?
        else {
            return Err(RuntimeFailure::InvalidRequest);
        };
        let vm_id = vm_id.as_str();
        if !is_safe_resource_id(vm_id)
            || cellhv_core_types::require_safe_network_attachment_id(
                &attachment_id,
                "media.attachment_id",
            )
            .is_err()
        {
            return Err(RuntimeFailure::InvalidRequest);
        }
        self.apply_stopped_media_mutation(
            vm_id,
            op_id,
            StoppedMediaMutationAction::Detach { attachment_id },
        )
        .await?;
        Ok(None)
    }

    async fn update_boot_order(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        let MutationCommand::UpdateBootOrder {
            vm_id,
            ordered_attachment_ids,
        } = Self::request_command(&operation.request)?
        else {
            return Err(RuntimeFailure::InvalidRequest);
        };
        let vm_id = vm_id.as_str();
        if !is_safe_resource_id(vm_id) {
            return Err(RuntimeFailure::InvalidRequest);
        }
        let mut seen = HashSet::new();
        for id in &ordered_attachment_ids {
            if cellhv_core_types::require_safe_id(id, "boot_order.attachment_id").is_err()
                || !seen.insert(id.as_str())
            {
                return Err(RuntimeFailure::InvalidRequest);
            }
        }
        self.apply_stopped_media_mutation(
            vm_id,
            op_id,
            StoppedMediaMutationAction::UpdateBootOrder {
                ordered_attachment_ids,
            },
        )
        .await?;
        Ok(None)
    }

    async fn apply_stopped_network_mutation(
        &self,
        vm_id: &str,
        op_id: &str,
        action: StoppedNetworkMutationAction,
    ) -> Result<(), RuntimeFailure> {
        let failure = Arc::new(Mutex::new(None));
        let mutation = RuntimeStoppedNetworkMutation {
            runtime: self,
            vm_id: vm_id.to_string(),
            op_id: op_id.to_string(),
            action,
            failure: Arc::clone(&failure),
        };
        match self
            .adapter
            .apply_stopped_vm_network_mutation(vm_id, Some(op_id), &mutation)
            .await
        {
            Ok(()) => Ok(()),
            Err(StoppedVmNetworkMutationError::RequiresStoppedVm { reason }) => {
                warn!(
                    vm_id,
                    operation_id = op_id,
                    reason = %reason,
                    "network attachment mutation refused: VM is not proven stopped"
                );
                Err(RuntimeFailure::NetworkAttachmentRequiresStoppedVm)
            }
            Err(StoppedVmNetworkMutationError::Failed(error)) => {
                let captured = failure
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                match captured {
                    Some(failure) => Err(failure),
                    None => Err(Self::map_err(error)),
                }
            }
        }
    }

    async fn attach_network(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        let MutationCommand::AttachNetwork {
            vm_id,
            attachment,
            online,
        } = Self::request_command(&operation.request)?
        else {
            return Err(RuntimeFailure::InvalidRequest);
        };
        let vm_id = vm_id.as_str();
        if !is_safe_resource_id(vm_id)
            || !is_safe_resource_id(&attachment.attachment_id)
            || !is_safe_resource_id(&attachment.network_ref)
        {
            return Err(RuntimeFailure::InvalidRequest);
        }
        attachment.validate().map_err(Self::map_err)?;
        if online {
            // ADR-053 O2c: explicit online intent selects a distinct live
            // path. It never enters the stopped-only mutation seam.
            return self.attach_network_online(vm_id, op_id, &attachment).await;
        }
        self.apply_stopped_network_mutation(
            vm_id,
            op_id,
            StoppedNetworkMutationAction::Attach { attachment },
        )
        .await?;
        Ok(None)
    }

    /// ADR-053 O2c: attach one new NIC to a strictly Running VM without
    /// stopping, restarting, or staging a next-boot mutation.
    ///
    /// The entire live mutation (Running recheck, nwd port attach/rollback,
    /// `vm.add-net`, observation, and config convergence) runs inside the
    /// adapter's per-VM lifecycle lock via
    /// `apply_live_vm_network_attach`, mirroring the stopped network mutation
    /// seam.
    async fn attach_network_online(
        &self,
        vm_id: &str,
        op_id: &str,
        attachment: &cellhv_core_types::NetworkAttachmentRef,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        let legacy_id = format!("{vm_id}-{}", attachment.network_ref);
        if attachment.attachment_id == attachment.network_ref
            || attachment.attachment_id == legacy_id
            || attachment.attachment_id == vm_id
        {
            return Err(RuntimeFailure::AttachLegacyIdForbidden);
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
        let complete_addressing = attachment.addressing.as_ref().is_some_and(|addressing| {
            !addressing.cidr.trim().is_empty() && !addressing.gateway.trim().is_empty()
        });
        if attachment.mac_address.is_none() || !complete_addressing || !access_mode {
            return Err(RuntimeFailure::AttachOnlineFieldsInvalid);
        }
        self.ensure_side_effects_unpoisoned().await?;
        let outcome = Arc::new(Mutex::new(None));
        let mutation = RuntimeLiveNetworkAttachMutation {
            runtime: self,
            vm_id: vm_id.to_string(),
            op_id: op_id.to_string(),
            attachment: attachment.clone(),
            outcome: Arc::clone(&outcome),
        };
        match self
            .adapter
            .apply_live_vm_network_attach(vm_id, Some(op_id), &mutation)
            .await
        {
            Ok(()) => {
                let result = outcome
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                match result {
                    Some(Ok(result)) => Ok(result),
                    Some(Err(failure)) => Err(failure),
                    None => Err(RuntimeFailure::Internal),
                }
            }
            Err(crate::adapter::LiveVmNetworkAttachMutationError::RequiresRunningVm { reason }) => {
                warn!(
                    vm_id,
                    operation_id = op_id,
                    reason = %reason,
                    "online NIC attach refused: VM is not proven Running under the lifecycle lock"
                );
                Err(RuntimeFailure::AttachVmNotRunning)
            }
            Err(crate::adapter::LiveVmNetworkAttachMutationError::Failed(error)) => {
                let captured = outcome
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                match captured {
                    Some(Ok(result)) => Ok(result),
                    Some(Err(failure)) => Err(failure),
                    None => {
                        // Adapter failed before invoking the mutation callback
                        // (under-lock `vm_info` inspection or refusal).
                        match error {
                            ChvError::NotFound { .. } => Err(RuntimeFailure::AttachVmNotFound),
                            _ => Err(RuntimeFailure::AttachVmUnreachable),
                        }
                    }
                }
            }
        }
    }

    /// Body of the live NIC attach mutation, executed by the adapter while the
    /// per-VM lifecycle lock is held and the VMM has been proven Running.
    async fn apply_live_network_attach_locked(
        &self,
        vm_id: &str,
        op_id: &str,
        attachment: &cellhv_core_types::NetworkAttachmentRef,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        let vm_dir = vm_runtime_dir(&self.runtime_dir, vm_id);
        let Some(authority) = self.bound_migration_authority() else {
            return Err(RuntimeFailure::RuntimeUnavailable);
        };
        let parsed_vm = VmId::new(vm_id).map_err(|_| RuntimeFailure::InvalidRequest)?;
        match authority.vm(parsed_vm).await {
            Ok(definition) => {
                if definition.requested_power_state != RequestedPowerState::Running {
                    return Err(RuntimeFailure::AttachVmNotRunning);
                }
                match definition.observed_power_state {
                    ObservedPowerState::Unknown => {
                        return Err(RuntimeFailure::AttachVmStateUnobserved);
                    }
                    ObservedPowerState::Running => {}
                    _ => return Err(RuntimeFailure::AttachVmNotRunning),
                }
            }
            Err(AuthorityActorError::Service(error))
                if matches!(error, OperationServiceError::Store(_))
                    && error.class() == cellhv_core_operations::ErrorClass::NotFound =>
            {
                return Err(RuntimeFailure::AttachVmNotFound);
            }
            Err(_) => return Err(RuntimeFailure::AttachVmStateUnobserved),
        }
        Self::reject_ambiguous_persisted_network_port_ids(vm_id, &vm_dir, op_id)?;
        let port_id =
            crate::process::network_port_id(&attachment.attachment_id, &attachment.network_ref);
        let expected_mac = attachment.mac_address.clone().unwrap_or_default();
        match self.side_effects.lock() {
            Ok(map) => {
                if let Some(entry) = map.get(vm_id) {
                    if let Some(existing) = entry.nics.iter().find(|nic| {
                        nic.nic_id == port_id
                            || crate::process::network_port_matches_attachment(
                                &nic.nic_id,
                                &attachment.attachment_id,
                            )
                    }) {
                        if existing.nic_id != port_id
                            || existing.network_id != attachment.network_ref.as_str()
                            || !existing.mac_address.eq_ignore_ascii_case(&expected_mac)
                        {
                            return Err(RuntimeFailure::AttachAttachmentConflict);
                        }
                    }
                }
            }
            Err(_) => return Err(RuntimeFailure::AttachAttachmentConflict),
        }
        let multi_queue =
            crate::process::read_persisted_new_nic_multi_queue(&vm_dir).map_err(Self::map_err)?;
        let attached = self
            .attach_nic_with_id(attachment, vm_id, &port_id, op_id, "", multi_queue, true)
            .await
            .map_err(|failure| Self::map_err(failure.error))?;
        let AttachedNetworkNic {
            config,
            nic,
            tap_created,
        } = attached;
        let parsed_op = cellhv_core_types::OperationId::new(op_id.to_string())
            .map_err(|_| RuntimeFailure::InvalidRequest)?;
        if let Err(error) = authority
            .append_operation_event(
                parsed_op.clone(),
                format!("{op_id}:online-attach:network-port-attached"),
                "attach.network_port_attached".to_string(),
                serde_json::json!({
                    "vm_id": vm_id,
                    "attachment_id": attachment.attachment_id.as_str(),
                    "network_id": attachment.network_ref.as_str(),
                    "port_id": port_id.as_str(),
                    "tap_created": tap_created,
                }),
            )
            .await
        {
            warn!(
                vm_id,
                attachment_id = %attachment.attachment_id,
                port_id = %port_id,
                operation_id = op_id,
                error = %error,
                "online NIC attach could not record durable port evidence; rolling back the pre-device port"
            );
            let rollback = self
                .rollback_online_network_port(
                    vm_id,
                    attachment,
                    &port_id,
                    &config.mac_address,
                    tap_created,
                    op_id,
                )
                .await;
            if rollback.is_empty() {
                return Err(RuntimeFailure::Internal);
            }
            return Err(RuntimeFailure::NetworkAttachmentRollbackFailed {
                original: Box::new(RuntimeFailure::Internal),
                original_detail: format!("append network port operation event failed: {error}"),
                rollback: rollback.join("; "),
            });
        }
        let params = AddNetParams {
            tap_name: config.tap_name.clone(),
            mac_address: config.mac_address.clone(),
            id: Some(port_id.clone()),
            mtu: config.mtu,
        };
        match self.adapter.add_net(vm_id, &params, Some(op_id)).await {
            Ok(_accepted) => {}
            Err(error) => {
                if matches!(error, ChvError::AttachNetNotApplied { .. }) {
                    let original_detail = error.to_string();
                    let rollback = self
                        .rollback_online_network_port(
                            vm_id,
                            attachment,
                            &port_id,
                            &config.mac_address,
                            tap_created,
                            op_id,
                        )
                        .await;
                    if rollback.is_empty() {
                        warn!(
                            vm_id,
                            attachment_id = %attachment.attachment_id,
                            port_id = %port_id,
                            operation_id = op_id,
                            original_error = %original_detail,
                            "online NIC add-net was proven not applied; rolled back the newly created port"
                        );
                        return Err(Self::map_err(error));
                    }
                    return Err(Self::network_mutation_failure(
                        vm_id,
                        op_id,
                        "online-attach-pre-device",
                        error,
                        rollback,
                    ));
                }
                if matches!(error, ChvError::AttachNetLiveSpecUnresolved { .. }) {
                    error!(
                        vm_id,
                        attachment_id = %attachment.attachment_id,
                        port_id = %port_id,
                        operation_id = op_id,
                        error = %error,
                        marker = "ATTACH_NET_LIVE_SPEC_UNRESOLVED",
                        "online NIC add-net live spec is unresolved; preserving the nwd port/device state without rollback for inspection"
                    );
                    return Err(RuntimeFailure::Ambiguous);
                }
                error!(
                    vm_id,
                    attachment_id = %attachment.attachment_id,
                    port_id = %port_id,
                    operation_id = op_id,
                    error = ?error,
                    "online NIC add-net outcome is ambiguous; preserving the port and live device state for inspection"
                );
                return Err(RuntimeFailure::Ambiguous);
            }
        }
        let observed = match self
            .adapter
            .observe_added_net(vm_id, &params, Some(op_id))
            .await
        {
            Ok(observation) => observation,
            Err(error) => {
                warn!(
                    vm_id,
                    attachment_id = %attachment.attachment_id,
                    port_id = %port_id,
                    operation_id = op_id,
                    error = %error,
                    "online NIC attach could not observe the live device after add-net; preserving the port for inspection"
                );
                return Err(RuntimeFailure::Ambiguous);
            }
        };
        if observed != AddedNetObservation::Present {
            warn!(
                vm_id,
                attachment_id = %attachment.attachment_id,
                port_id = %port_id,
                operation_id = op_id,
                observation = ?observed,
                "online NIC add-net was accepted but the device was not observed present; preserving the port for inspection"
            );
            return Err(RuntimeFailure::Ambiguous);
        }
        if let Err(failure) = self.record_network_side_effect(vm_id, nic, None) {
            warn!(
                vm_id,
                attachment_id = %attachment.attachment_id,
                port_id = %port_id,
                operation_id = op_id,
                failure = ?failure,
                "online NIC attach succeeded live but side-effect bookkeeping failed; preserving the live device"
            );
            return Err(RuntimeFailure::Ambiguous);
        }
        if let Err(error) = authority
            .append_operation_event(
                parsed_op,
                format!("{op_id}:online-attach:device-added"),
                "attach.device_added".to_string(),
                serde_json::json!({
                    "vm_id": vm_id,
                    "attachment_id": attachment.attachment_id.as_str(),
                    "network_id": attachment.network_ref.as_str(),
                    "port_id": port_id.as_str(),
                    "tap_name": config.tap_name.as_str(),
                    "mac_address": config.mac_address.as_str(),
                    "observed_device_present": true,
                }),
            )
            .await
        {
            warn!(
                vm_id,
                attachment_id = %attachment.attachment_id,
                port_id = %port_id,
                operation_id = op_id,
                error = %error,
                "online NIC device is live but durable device evidence could not be recorded; preserving the live NIC for inspection"
            );
            return Err(RuntimeFailure::Ambiguous);
        }
        let change = crate::process::PersistedNetworkConfigChange::Upsert {
            attachment_id: attachment.attachment_id.clone(),
            entry: crate::process::NetworkPortEntry {
                id: port_id.clone(),
                mac: config.mac_address.clone(),
                tap: config.tap_name.clone(),
                mtu: config.mtu,
            },
        };
        let metadata_change = crate::process::PersistedNetworkMetadataChange::Upsert(
            crate::process::PersistedNetworkAttachmentMetadata {
                port_id: port_id.clone(),
                attachment_id: attachment.attachment_id.clone(),
                network_id: attachment.network_ref.clone(),
                mac_address: config.mac_address.clone(),
                ip_address: config.ip_address.clone(),
                cidr: config.cidr.clone(),
                gateway: config.gateway.clone(),
                mtu: config.mtu,
            },
        );
        if let Err(error) = crate::process::persist_network_attachment_update(
            &vm_dir,
            vm_id,
            &change,
            &metadata_change,
        )
        .await
        {
            error!(
                vm_id,
                attachment_id = %attachment.attachment_id,
                port_id = %port_id,
                operation_id = op_id,
                error = %error,
                "online NIC attach persisted-config convergence failed after the device was live; preserving the live NIC and port for inspection"
            );
            return Err(RuntimeFailure::Ambiguous);
        }
        info!(
            vm_id,
            attachment_id = %attachment.attachment_id,
            network_id = %attachment.network_ref,
            port_id = %port_id,
            operation_id = op_id,
            "attached network NIC to running VM and converged persisted config"
        );
        Ok(Some(serde_json::json!({
            "vm_id": vm_id,
            "attachment_id": attachment.attachment_id.as_str(),
            "network_id": attachment.network_ref.as_str(),
            "port_id": port_id.as_str(),
            "observed_device_present": true,
            "guest_visibility": false,
        })))
    }

    /// Roll back a port created by the online attach pre-device phase. A tap
    /// newly created by this attempt is detached; a reused pre-existing tap is
    /// preserved while only this attachment's port metadata/DHCP reservation
    /// is released (and prior tap state restored where known).
    async fn rollback_online_network_port(
        &self,
        vm_id: &str,
        attachment: &cellhv_core_types::NetworkAttachmentRef,
        port_id: &str,
        mac_address: &str,
        tap_created: bool,
        op_id: &str,
    ) -> Vec<String> {
        if !tap_created {
            warn!(
                vm_id,
                attachment_id = %attachment.attachment_id,
                port_id,
                operation_id = op_id,
                "online NIC pre-device rollback preserves a reused pre-existing tap while releasing the new port"
            );
        }
        match self
            .resources
            .rollback_vm_nic_attach(
                port_id,
                vm_id,
                &attachment.network_ref,
                mac_address,
                tap_created,
                Some(op_id),
            )
            .await
        {
            Ok(()) => Vec::new(),
            Err(error) => vec![if tap_created {
                format!("detach new port {port_id}: {error}")
            } else {
                format!("rollback reused-tap port {port_id}: {error}")
            }],
        }
    }

    async fn detach_network(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        let MutationCommand::DetachNetwork {
            vm_id,
            attachment_id,
        } = Self::request_command(&operation.request)?
        else {
            return Err(RuntimeFailure::InvalidRequest);
        };
        let vm_id = vm_id.as_str();
        if !is_safe_resource_id(vm_id)
            || cellhv_core_types::require_safe_network_attachment_id(
                &attachment_id,
                "network.attachment_id",
            )
            .is_err()
        {
            return Err(RuntimeFailure::InvalidRequest);
        }
        self.apply_stopped_network_mutation(
            vm_id,
            op_id,
            StoppedNetworkMutationAction::Detach { attachment_id },
        )
        .await?;
        Ok(None)
    }

    async fn replace_network_attachment(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        let MutationCommand::ReplaceNetworkAttachment {
            vm_id,
            attachment_id,
            attachment,
        } = Self::request_command(&operation.request)?
        else {
            return Err(RuntimeFailure::InvalidRequest);
        };
        let vm_id = vm_id.as_str();
        if !is_safe_resource_id(vm_id)
            || cellhv_core_types::require_safe_network_attachment_id(
                &attachment_id,
                "network.attachment_id",
            )
            .is_err()
            || cellhv_core_types::require_safe_network_attachment_id(
                &attachment.network_ref,
                "network.network_ref",
            )
            .is_err()
            || attachment.attachment_id != attachment_id
        {
            return Err(RuntimeFailure::InvalidRequest);
        }
        attachment.validate().map_err(Self::map_err)?;
        self.apply_stopped_network_mutation(
            vm_id,
            op_id,
            StoppedNetworkMutationAction::Replace {
                attachment_id,
                attachment,
            },
        )
        .await?;
        Ok(None)
    }

    /// Best-effort unwind of a partially-created VM: detach attached NICs in
    /// reverse, close opened volumes in reverse (attach+close only those that
    /// were actually attached, per the HostResourceController contract that a
    /// never-attached volume is closed without a detach), then remove the VM
    /// directory. Every step logs and continues; errors never escalate the
    /// original create failure.
    async fn teardown_partial_create(
        &self,
        vm_id: &str,
        vm_dir: &Path,
        nics: &[VmNicAttachmentRef],
        volumes: &[(String, String, bool)],
        op_id: &str,
    ) {
        for nic in nics.iter().rev() {
            if let Err(e) = self
                .resources
                .detach_vm_nic(
                    &nic.nic_id,
                    vm_id,
                    &nic.network_id,
                    &nic.mac_address,
                    Some(op_id),
                )
                .await
            {
                warn!(vm_id, nic_id = %nic.nic_id, error = %e, "create unwind: detach_vm_nic failed, continuing");
            }
        }
        for (volume_id, handle, attached) in volumes.iter().rev() {
            if *attached {
                if let Err(e) = self
                    .resources
                    .detach_volume_from_vm(volume_id, vm_id, false, Some(op_id))
                    .await
                {
                    warn!(vm_id, volume_id, error = %e, "create unwind: detach_volume_from_vm failed, continuing");
                }
            }
            if let Err(e) = self
                .resources
                .close_volume(volume_id, handle, Some(op_id))
                .await
            {
                warn!(vm_id, volume_id, error = %e, "create unwind: close_volume failed, continuing");
            }
        }
        if let Err(e) = tokio::fs::remove_dir_all(vm_dir).await {
            warn!(vm_id, path = %vm_dir.display(), error = %e, "create unwind: failed to remove vm dir (best-effort)");
        }
    }

    /// Best-effort drain of a VM's tracked side effects, on any delete path.
    ///
    /// The drain always attempts cleanup once a delete is in flight so a failed
    /// hypervisor delete cannot strand open stord/nwd resources. When
    /// `keep_entry` is true (the delete did NOT succeed), the tracked entry is
    /// preserved so a later retry can finish the drain; when false (delete
    /// succeeded) the entry is removed. Every cleanup step is best-effort and
    /// logs-and-continues; no drain failure ever escalates the delete outcome.
    ///
    /// When there is no tracked entry (a VM created before an agent restart),
    /// the drain falls back to the durable observed-attachment source (#405,
    /// see the `None` arm below) before giving up with the logged crash
    /// residual.
    async fn drain_side_effects(
        &self,
        vm_id: &str,
        op_id: &str,
        keep_entry: bool,
        pre_resolved_observed: Option<Result<ObservedVmAttachments, ChvError>>,
    ) {
        let effects = match self.side_effects.lock() {
            Ok(mut map) => {
                let entry = map.remove(vm_id);
                if keep_entry {
                    if let Some(entry) = entry.as_ref() {
                        map.insert(vm_id.to_string(), entry.clone());
                    }
                }
                entry
            }
            Err(_poisoned) => {
                warn!(
                    vm_id,
                    operation_id = op_id,
                    "side-effects mutex poisoned during delete; handle state lost"
                );
                None
            }
        };
        let Some(effects) = effects else {
            // #405 fallback: after a daemon restart the in-memory handle
            // map is gone, but the delete's side effects (host taps,
            // stord sessions) are still live on the node. Drain them from
            // the DURABLE observed-attachment source (production: the
            // NodeCache projection, re-seeded from the Core store at
            // startup) — mirroring the CH adapter's own `delete_untracked_vm`
            // precedent for the no-entry delete case. This fallback runs
            // on BOTH delete outcomes (the caller already decided
            // `keep_entry`); there is no entry to keep, and every step is
            // the same best-effort log-and-continue as the tracked drain,
            // so a missing tap (nwd detach is Ok on "cannot find device")
            // or an unknown volume cannot fail the delete.
            let observed = match pre_resolved_observed {
                Some(result) => result,
                None => self.observed_attachments.observed_attachments(vm_id).await,
            };
            let observed = match observed {
                Ok(observed) => observed,
                Err(error) => {
                    warn!(
                        vm_id,
                        operation_id = op_id,
                        error = %error,
                        "refusing post-restart fallback side-effect drain: durable observed attachment identity is ambiguous or unreadable"
                    );
                    return;
                }
            };
            if observed.is_empty() {
                // Documented crash residual: neither the in-memory map nor
                // the durable observed state knows this VM's handles, so
                // stord/nwd handles may leak (M2.2a adds no durable handle
                // persistence; the fallback above narrows but does not
                // eliminate that debt).
                warn!(
                    vm_id,
                    operation_id = op_id,
                    "no in-memory side-effect state available for delete; leaking stord/nwd handles is a documented crash residual (no durable handle persistence in M2.2a)"
                );
                return;
            }
            info!(
                vm_id,
                operation_id = op_id,
                volumes = observed.volumes.len(),
                nics = observed.nics.len(),
                "no in-memory side-effect state for delete; draining stord/nwd handles from durable observed attachments (post-restart fallback)"
            );
            for (volume_id, handle) in &observed.volumes {
                // #711: the Core create path never records a handle in the
                // cache, so the fallback cannot rely on observed state alone.
                // Detach is idempotent and keyed by (volume, vm); after it
                // clears `vm_id`, close the recorded handle (if any) and
                // every detached session for the volume. The latter closes
                // this detach and any session left open by a crash (or
                // failed close) between an earlier detach and close.
                // Attached sessions are never touched.
                if let Err(e) = self
                    .resources
                    .detach_volume_from_vm(volume_id, vm_id, false, Some(op_id))
                    .await
                {
                    warn!(vm_id, volume_id, error = %e, "delete cleanup: detach_volume failed, continuing");
                }
                if let Some(handle) = handle {
                    if let Err(e) = self
                        .resources
                        .close_volume(volume_id, handle, Some(op_id))
                        .await
                    {
                        warn!(vm_id, volume_id, error = %e, "delete cleanup: close_volume failed, continuing");
                    }
                }
                if let Err(e) = self
                    .resources
                    .close_detached_volume_sessions(volume_id, Some(op_id))
                    .await
                {
                    warn!(vm_id, volume_id, error = %e, "delete cleanup: close_detached_volume_sessions failed, continuing");
                }
            }
            for nic in &observed.nics {
                if let Err(e) = self
                    .resources
                    .detach_vm_nic(
                        &nic.nic_id,
                        vm_id,
                        &nic.network_id,
                        &nic.mac_address,
                        Some(op_id),
                    )
                    .await
                {
                    warn!(vm_id, nic_id = %nic.nic_id, error = %e, "delete cleanup: detach_nic failed, continuing");
                }
            }
            // Deliberately NO last-detach network teardown on the fallback
            // path: the tracked path's teardown input (`effects.networks`)
            // comes from the in-memory record, and promoting network
            // teardown onto the restart path is a separate decision with
            // its own authority guards (#356 N5). Host topology residue
            // from a post-restart delete is cleaned by network delete /
            // node reprovision, exactly as before this fallback existed.
            return;
        };
        for (volume_id, handle, attached) in effects.volumes.iter().rev() {
            if *attached {
                if let Err(e) = self
                    .resources
                    .detach_volume_from_vm(volume_id, vm_id, false, Some(op_id))
                    .await
                {
                    warn!(vm_id, volume_id, error = %e, "delete cleanup: detach_volume failed, continuing");
                }
            }
            if let Err(e) = self
                .resources
                .close_volume(volume_id, handle, Some(op_id))
                .await
            {
                warn!(vm_id, volume_id, error = %e, "delete cleanup: close_volume failed, continuing");
            }
            // A failed close leaves a `detached` row that the fallback sweep
            // only reaches after a restart. Sweep it now as well, mirroring
            // the fallback arm (#711 review).
            if let Err(e) = self
                .resources
                .close_detached_volume_sessions(volume_id, Some(op_id))
                .await
            {
                warn!(vm_id, volume_id, error = %e, "delete cleanup: close_detached_volume_sessions failed, continuing");
            }
        }
        for nic in effects.nics.iter().rev() {
            if let Err(e) = self
                .resources
                .detach_vm_nic(
                    &nic.nic_id,
                    vm_id,
                    &nic.network_id,
                    &nic.mac_address,
                    Some(op_id),
                )
                .await
            {
                warn!(vm_id, nic_id = %nic.nic_id, error = %e, "delete cleanup: detach_nic failed, continuing");
            }
        }
        // #356 N5 — last-detach host teardown. Only after a SUCCESSFUL
        // delete (`keep_entry` is false): the VM's NICs are detached and
        // the authority tombstoned it, so this node's claim on the
        // network's topology (bridge / namespace / dnsmasq / nft table)
        // may be over. The in-use check comes from the DURABLE authority
        // (`network_usage`), never from this in-memory map: after a
        // daemon restart the map is empty and "no entry references the
        // network" would falsely authorize cutting a still-running
        // pre-restart VM off its bridge. A failed check skips the
        // teardown (residue, never an outage); a failed teardown is
        // best-effort with a loud warning for the same reason.
        if !keep_entry {
            for network_id in &effects.networks {
                // Durable authority first: does any live VM (other than the
                // deleting one) still reference the network?
                let in_use = {
                    // The lookup does disk I/O + JSON parsing (the Core
                    // store's VM list); keep it OFF the async worker.
                    let lookup = self.network_usage.clone();
                    let network = network_id.clone();
                    let vm = vm_id.to_string();
                    match tokio::task::spawn_blocking(move || lookup.network_in_use(&network, &vm))
                        .await
                    {
                        Ok(in_use) => in_use,
                        Err(join_error) => {
                            // The lookup panicked (join failure): fail closed.
                            warn!(
                                vm_id,
                                network_id,
                                error = %join_error,
                                "network-usage lookup task failed; treating the network as in use"
                            );
                            continue;
                        }
                    }
                };
                if in_use {
                    continue;
                }
                // In-session veto (#356 review): the store tombstones a VM
                // when its delete is ACCEPTED, so a sibling whose delete
                // later FAILED (retry pending, VMM still running, taps
                // still enslaved) is invisible to the lookup — and nwd
                // deletes the bridge unconditionally. Failed deletes
                // retain their side-effects entry for the retry, so any
                // OTHER retained entry referencing the network vetoes the
                // teardown. In-memory state only ever VETOES here, never
                // authorizes: after a daemon restart the map is empty and
                // this guard degrades to the durable store's answer.
                if self.session_retains_network_user(network_id, vm_id) {
                    continue;
                }
                if let Err(e) = self
                    .resources
                    .delete_network_topology(network_id, Some(op_id))
                    .await
                {
                    warn!(
                        vm_id,
                        network_id,
                        error = %e,
                        "last-detach network teardown failed; host residue (bridge/dnsmasq/nft) remains until network delete or node reprovision"
                    );
                }
            }
        }
    }

    /// In-session veto for last-detach teardown: true when any OTHER VM's
    /// retained side-effects entry still references `network_id`.
    ///
    /// A failed delete keeps its entry (the retry needs the handles) while
    /// the durable authority has already tombstoned the VM at accept — this
    /// map is the only in-process signal that such a VM's host effects (VMM,
    /// enslaved taps) are still live. Veto-only by design: an unreadable map
    /// also vetoes (fail closed), and the map is NEVER used to authorize a
    /// teardown — after a daemon restart it is empty and the decision
    /// degrades to the durable store's answer. Residual, documented: a VM
    /// tombstoned pre-restart whose delete then failed and whose VMM was
    /// adopted after the restart is invisible to both authorities; its
    /// network can be torn down by a sibling's successful delete.
    fn session_retains_network_user(&self, network_id: &str, excluding_vm: &str) -> bool {
        let Ok(map) = self.side_effects.lock() else {
            warn!(
                network_id,
                "side-effects mutex poisoned during teardown veto check; vetoing teardown"
            );
            return true;
        };
        map.iter().any(|(vm, effects)| {
            vm.as_str() != excluding_vm && effects.networks.iter().any(|n| n == network_id)
        })
    }

    async fn delete_vm(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        // Key the drain by the operation's authoritative `vm_id` (the same key
        // the CreateVm arm inserts under).
        let vm_id = operation
            .operation
            .require_vm_id()
            .map_err(|_| RuntimeFailure::InvalidRequest)?
            .as_str();
        // #1252a: the production adapter removes `vm-config.json` and the
        // network metadata sidecar during delete, so the post-restart
        // fallback source must resolve authoritative nwd port identities from
        // those durable artifacts BEFORE the adapter delete runs. Only
        // resolve when there is no tracked side-effect entry: a tracked
        // delete must never consult the fallback source.
        let pre_resolved_observed = {
            let tracked = match self.side_effects.lock() {
                Ok(map) => map.contains_key(vm_id),
                Err(_) => false,
            };
            if tracked {
                None
            } else {
                Some(self.observed_attachments.observed_attachments(vm_id).await)
            }
        };
        let mut delete_result = self.adapter.delete_vm(vm_id, Some(op_id)).await;
        // Idempotent delete: the force-stop path removes the adapter's map
        // entry by design (pre-existing force-stop semantics), so a delete
        // issued after a force stop finds no runtime entry and the adapter
        // reports NotFound — although the VM exists at the authority and its
        // runtime dir is still on disk (run 8d of the M2.5 qualification: the
        // S2 retry stop's graceful window expired, the force fallback dropped
        // the entry, and the subsequent delete failed NOT_FOUND on every
        // retry). When the runtime dir shows the VM once ran on this node,
        // the delete's runtime goal — no live VMM, no adapter-owned
        // artifacts — is completable from the shared layout, so finish the
        // cleanup the adapter would have done and succeed. A VM with neither
        // an entry nor a runtime dir never ran on this node: NotFound stays
        // NotFound (a misrouted delete must surface, not silently no-op).
        if let Err(ChvError::NotFound { .. }) = &delete_result {
            if vm_runtime_dir(&self.runtime_dir, vm_id).is_dir() {
                // Adapter-agnostic FALLBACK only: the production process
                // adapter handles the no-entry case itself, inside its
                // per-VM lifecycle lock (reaping any live untracked
                // owner — "no entry" is not proof of "no VMM" — before
                // removing artifacts) and returns Ok for it; this arm
                // therefore fires for it only when the dir holds no
                // persisted payload (e.g. a prior partial delete). Mock
                // and future adapters that return NotFound for the
                // residual get the idempotent cleanup here. When the
                // runtime dir shows the VM once ran on this node, the
                // delete's runtime goal — no adapter-owned artifacts —
                // is completable from the shared layout. A VM with
                // neither an entry nor a runtime dir never ran on this
                // node: NotFound stays NotFound (a misrouted delete
                // must surface, not silently no-op).
                self.remove_orphaned_vm_artifacts(vm_id, op_id).await;
                delete_result = Ok(());
            }
        }
        if delete_result.is_err() {
            tracing::warn!(
                vm_id,
                operation_id = op_id,
                "hypervisor delete failed; draining tracked side effects best-effort"
            );
        }
        // Best-effort drain REGARDLESS of the delete result so a failed delete
        // cannot strand open stord/nwd resources. Keep the tracked entry when
        // the delete did NOT succeed so a later retry can finish the drain.
        self.drain_side_effects(vm_id, op_id, delete_result.is_err(), pre_resolved_observed)
            .await;
        delete_result.map_err(Self::map_err)?;
        Ok(None)
    }

    /// Best-effort removal of the adapter-owned artifacts (the api socket,
    /// the pid file, the persisted creation payload) for a VM whose runtime
    /// entry is already gone — the same set the adapter's delete removes,
    /// derived from the shared layout helpers so the two cannot drift. Disk
    /// images and the VM directory itself belong to the storage/authority
    /// layers and are deliberately left alone.
    async fn remove_orphaned_vm_artifacts(&self, vm_id: &str, op_id: &str) {
        let vm_dir = vm_runtime_dir(&self.runtime_dir, vm_id);
        info!(
            vm_id,
            operation_id = op_id,
            "no runtime entry for delete (force-stopped or prior delete); cleaning adapter-owned artifacts from the runtime dir"
        );
        // Confined cleanup: only a real Unix socket at the api socket path and
        // regular pid/config files are removed, relative to a pinned no-follow
        // vm directory; symlinks/non-regular entries are preserved and logged.
        crate::process::remove_confined_socket_best_effort(
            &vm_api_socket(&vm_dir),
            vm_id,
            "orphaned vm api socket",
        );
        crate::process::remove_confined_regular_file_best_effort(
            &vm_dir,
            crate::process::VM_PID_FILE_NAME,
            vm_id,
            "orphaned vm pidfile",
        );
        crate::process::remove_confined_regular_file_best_effort(
            &vm_dir,
            crate::process::VM_CONFIG_FILE_NAME,
            vm_id,
            "orphaned vm config",
        );
        crate::process::remove_confined_regular_file_best_effort(
            &vm_dir,
            crate::process::VM_NETWORK_METADATA_FILE_NAME,
            vm_id,
            "orphaned vm network attachment metadata",
        );
        crate::process::remove_confined_regular_file_best_effort(
            &vm_dir,
            crate::vm_boot_identity::VM_BOOT_IDENTITY_FILE_NAME,
            vm_id,
            "orphaned vm boot identity sidecar",
        );
        crate::process::remove_confined_regular_file_best_effort(
            &vm_dir,
            crate::process::VM_MEDIA_STATE_FILE_NAME,
            vm_id,
            "orphaned vm media state sidecar",
        );
    }
}

/// Test-only visibility into the tracked side-effects map (doc-hidden so
/// integration tests in the external `tests/` crate can assert no entry is
/// stranded after a successful delete). NOT `cfg(test)`: it must compile into
/// normal builds so the cross-crate test can call it.
#[doc(hidden)]
impl CloudHypervisorCoreRuntime {
    pub fn debug_side_effects_len(&self) -> usize {
        // A poisoned lock is unreachable in production (no panic is taken
        // while holding the guard); 0 is only the deterministic fallback this
        // doc-hidden test observer exposes to integration tests.
        match self.side_effects.lock() {
            Ok(guard) => guard.len(),
            Err(_) => 0,
        }
    }

    /// Poison the side-effect mutex so integration tests can exercise the
    /// post-materialisation bookkeeping failure. The panic is contained here;
    /// only the poisoned guard escapes.
    #[doc(hidden)]
    #[allow(
        clippy::panic,
        reason = "intentional test-only mutex poisoning; the panic is contained by catch_unwind"
    )]
    pub fn debug_poison_side_effects(&self) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = self
                .side_effects
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            panic!("intentional side-effects mutex poison for test");
        }));
    }

    /// Arm a one-shot deterministic pause immediately after the destination's
    /// durable `receiver_ready_at` commit and before its post-readiness
    /// cancellation check / `receive_started_at` commit. Returns
    /// `(reached, release)` notifications; calling `release.notify_one()`
    /// resumes execution. Doc-hidden test support for integration tests only.
    #[doc(hidden)]
    pub fn debug_park_after_migration_receiver_ready(
        &self,
    ) -> (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>) {
        let reached = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let mut gate = self
            .migration_post_receiver_ready_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *gate = Some(MigrationPostReceiverReadyGate {
            reached: Arc::clone(&reached),
            release: Arc::clone(&release),
        });
        (reached, release)
    }

    /// Doc-hidden integration-test gate immediately before a completed
    /// migration consumes a pending cancellation marker. Lets tests inject a
    /// real authority failure after the terminal migration transition.
    pub fn debug_park_before_migration_completed_cancellation_drain(
        &self,
    ) -> (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>) {
        let reached = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let mut gate = self
            .migration_completed_cancellation_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *gate = Some(MigrationPostReceiverReadyGate {
            reached: Arc::clone(&reached),
            release: Arc::clone(&release),
        });
        (reached, release)
    }

    /// Doc-hidden integration-test gate immediately before a pre-send terminal
    /// rollback/replay consumes a pending cancellation marker as
    /// `PreSendRollback`. Lets tests inject a real authority failure after the
    /// terminal rollback record was committed.
    pub fn debug_park_before_migration_pre_send_cancellation_drain(
        &self,
    ) -> (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>) {
        let reached = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let mut gate = self
            .migration_pre_send_cancellation_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *gate = Some(MigrationPostReceiverReadyGate {
            reached: Arc::clone(&reached),
            release: Arc::clone(&release),
        });
        (reached, release)
    }
}

impl CloudHypervisorCoreRuntime {
    /// Consult the durable lease fence for a start-family effect.
    ///
    /// A refusal is a `Conflict` (the operation is terminally refused, matching
    /// the explicit handler's `FAILED_PRECONDITION` family) and never reaches
    /// the adapter. Shared by the explicit `StartVm`/`RebootVm` path and the
    /// create-time boot; create also calls it before materialising anything.
    async fn consult_start_fence(
        &self,
        vm_id: &str,
        op_id: &str,
    ) -> std::result::Result<(), RuntimeFailure> {
        if let Some(oracle) = &self.lease_fence {
            if let Some(reason) = oracle.start_refusal(vm_id, op_id).await {
                warn!(
                    marker = "NFS_LEASE_FENCED_VM:",
                    vm_id,
                    operation_id = op_id,
                    reason,
                    "refusing to start, reboot, or materialise a lease-fenced VM in the Core executor"
                );
                return Err(RuntimeFailure::Conflict);
            }
        }
        self.consult_migration_fence(vm_id, op_id).await?;
        Ok(())
    }

    /// Consult the durable Core migration start-family fence. An explicit
    /// [`MigrationFenceOracle`] wins; otherwise the runtime consults its
    /// bound [`AuthorityHandle`] reading the Core store directly (never the
    /// legacy NodeCache). An unbound runtime/test double without migration
    /// state remains unfenced; a bound authority query failure fails closed.
    async fn consult_migration_fence(
        &self,
        vm_id: &str,
        op_id: &str,
    ) -> std::result::Result<(), RuntimeFailure> {
        if let Some(oracle) = &self.migration_fence {
            if let Some(reason) = oracle.start_refusal(vm_id, op_id).await {
                warn!(
                    marker = "MIGRATION_FENCE_BLOCKED:",
                    vm_id = vm_id,
                    operation_id = op_id,
                    reason = %reason,
                    "refusing a start-family effect while a Core migration fence is unresolved"
                );
                return Err(RuntimeFailure::MigrationPreconditionFailed);
            }
            return Ok(());
        }
        let Some(authority) = self.bound_migration_authority() else {
            return Ok(());
        };
        let parsed = VmId::new(vm_id).map_err(|_| RuntimeFailure::InvalidRequest)?;
        match authority.migration_start_fence(parsed).await {
            Ok(None) => Ok(()),
            Ok(Some(fence)) => {
                warn!(
                    marker = "MIGRATION_FENCE_BLOCKED:",
                    vm_id = vm_id,
                    operation_id = op_id,
                    migration_id = %fence.migration_id,
                    role = %fence.role,
                    reason = fence.reason,
                    "refusing a start-family effect while a Core migration fence is unresolved"
                );
                Err(RuntimeFailure::MigrationPreconditionFailed)
            }
            Err(error) => {
                warn!(
                    vm_id = vm_id,
                    operation_id = op_id,
                    error = %error,
                    "Core migration fence query failed; failing closed"
                );
                Err(RuntimeFailure::MigrationPreconditionFailed)
            }
        }
    }

    /// Report an admitted start-family effect back to the fence. Called only
    /// after the adapter call succeeded; an implementation clears the fence
    /// only when this operation still owns the authorization.
    async fn admit_start(&self, vm_id: &str, op_id: &str) {
        if let Some(oracle) = &self.lease_fence {
            oracle.start_admitted(vm_id, op_id).await;
        }
    }

    /// Consult the durable lease fence for an explicit resume.
    ///
    /// An unfenced VM needs no resume authorization. A fenced VM is admitted
    /// only for the operation id whose non-clearing resume authorization the
    /// handler persisted after its current-epoch check; an enforcement rewrite
    /// clears that authorization and therefore refuses a stale resume. A
    /// refusal is a terminal `Conflict` and never reaches the adapter.
    async fn consult_resume_fence(
        &self,
        vm_id: &str,
        op_id: &str,
    ) -> std::result::Result<(), RuntimeFailure> {
        if let Some(oracle) = &self.lease_fence {
            if let Some(reason) = oracle.resume_refusal(vm_id, op_id).await {
                warn!(
                    marker = "NFS_LEASE_FENCED_VM:",
                    vm_id,
                    operation_id = op_id,
                    reason,
                    "refusing to resume a lease-fenced VM without a matching operation-scoped authorization in the Core executor"
                );
                return Err(RuntimeFailure::Conflict);
            }
        }
        self.consult_migration_fence(vm_id, op_id).await?;
        Ok(())
    }

    /// Report an admitted resume back to the fence. Called only after the
    /// adapter call succeeded; an implementation clears only the matching
    /// resume authorization and never lifts the fence.
    async fn admit_resume(&self, vm_id: &str, op_id: &str) {
        if let Some(oracle) = &self.lease_fence {
            oracle.resume_admitted(vm_id, op_id).await;
        }
    }

    /// Fence-checked resume for the explicit operation. A refusal or failed
    /// adapter call never reaches `admit_resume`, and a successful resume
    /// retains the durable fence.
    async fn resume_with_fence(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> std::result::Result<(), RuntimeFailure> {
        let vm_id = operation
            .operation
            .require_vm_id()
            .map_err(|_| RuntimeFailure::InvalidRequest)?
            .as_str();
        self.consult_resume_fence(vm_id, op_id).await?;
        let _hugepage_materialization_guard = self
            .begin_hugepage_materialization_with_live_probe(vm_id, OperationKind::ResumeVm)
            .await
            .map_err(MaterializationRevalidationError::into_failure)?;
        if let Err(error) = self.adapter.resume_vm(vm_id, Some(op_id)).await {
            self.refresh_observed_power_state(vm_id).await;
            return Err(Self::map_err(error));
        }
        self.admit_resume(vm_id, op_id).await;
        self.persist_observed_power_state(vm_id, ObservedPowerState::Running)
            .await;
        Ok(())
    }

    /// Fence-checked guest boot shared by the explicit `StartVm` path and the
    /// create-time boot (#1036). A refusal or a failed adapter call never
    /// reaches `start_admitted`, so the fence survives.
    async fn boot_guest_with_fence(
        &self,
        vm_id: &str,
        op_id: &str,
        revalidate_materialization: bool,
    ) -> std::result::Result<(), RuntimeFailure> {
        self.consult_start_fence(vm_id, op_id).await?;
        let _hugepage_materialization_guard = if revalidate_materialization {
            Some(
                self.begin_hugepage_materialization_with_live_probe(vm_id, OperationKind::StartVm)
                    .await
                    .map_err(MaterializationRevalidationError::into_failure)?,
            )
        } else {
            None
        };
        if let Err(error) = self.adapter.start_vm(vm_id, Some(op_id)).await {
            // Keep the adapter's own error visible before it is collapsed to a
            // runtime-neutral code. For a create this is the underlying cause
            // behind `BOOT_DID_NOT_EXECUTE`.
            warn!(
                vm_id,
                operation_id = op_id,
                error = %error,
                "adapter boot failed"
            );
            self.refresh_observed_power_state(vm_id).await;
            return Err(Self::map_err(error));
        }
        self.admit_start(vm_id, op_id).await;
        self.persist_observed_power_state(vm_id, ObservedPowerState::Running)
            .await;
        Ok(())
    }

    /// Fence-checked start/reboot for the explicit operations. A refusal is a
    /// `Conflict` and never reaches the adapter; a failed adapter call never
    /// reaches `start_admitted`, so the fence survives.
    async fn start_with_fence(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> std::result::Result<(), RuntimeFailure> {
        let vm_id = operation
            .operation
            .require_vm_id()
            .map_err(|_| RuntimeFailure::InvalidRequest)?
            .as_str();
        match operation.operation.kind {
            // `execute` calls this for the start-family kinds; `CreateVm` is
            // accepted so a caller can reuse the same fence-checked boot.
            OperationKind::StartVm | OperationKind::CreateVm => {
                self.boot_guest_with_fence(vm_id, op_id, true).await?;
            }
            OperationKind::RebootVm => {
                self.consult_start_fence(vm_id, op_id).await?;
                let _hugepage_materialization_guard = self
                    .begin_hugepage_materialization_with_live_probe(vm_id, OperationKind::RebootVm)
                    .await
                    .map_err(MaterializationRevalidationError::into_failure)?;
                if let Err(error) = self.adapter.reboot_vm(vm_id, Some(op_id)).await {
                    self.refresh_observed_power_state(vm_id).await;
                    return Err(Self::map_err(error));
                }
                self.admit_start(vm_id, op_id).await;
                self.persist_observed_power_state(vm_id, ObservedPowerState::Running)
                    .await;
            }
            _ => return Err(RuntimeFailure::InvalidRequest),
        }
        Ok(())
    }

    /// Execute a volume snapshot (E04).
    ///
    /// The executor already holds the source volume's single-writer lock for
    /// this operation's whole duration (`MutationCommand::lock_subjects`), so
    /// no other journaled writer can touch the source while stord copies it.
    /// The backend does the actual copy through its session; a timeout or
    /// crash leaves the operation non-terminal and the restart classifier
    /// marks it `InspectRequired` rather than retrying the copy blindly.
    async fn snapshot_volume(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        let MutationCommand::SnapshotVolume {
            volume_id,
            snapshot_name,
            ..
        } = Self::request_command(&operation.request)?
        else {
            return Err(RuntimeFailure::InvalidRequest);
        };
        // Defense in depth: even a journal row that bypassed the authority
        // gate must not turn a backend file name into a path primitive.
        if !is_safe_resource_id(volume_id.as_str()) || !is_safe_resource_id(&snapshot_name) {
            return Err(RuntimeFailure::InvalidRequest);
        }
        // M2: never copy a live disk. A volume attached to a running VM is
        // writing the backing file; pause/freeze is not attempted here, so
        // the operation is refused with the typed SNAPSHOT_IN_USE code.
        // Detached volumes and volumes attached only to stopped VMs proceed.
        if let Some(vm_id) = self
            .volume_in_use
            .running_attachment(volume_id.as_str())
            .await
        {
            warn!(
                volume_id = volume_id.as_str(),
                vm_id,
                operation_id = op_id,
                "refusing volume snapshot: source is attached to a running VM"
            );
            return Err(RuntimeFailure::SnapshotInUse);
        }
        self.resources
            .prepare_volume_snapshot(volume_id.as_str(), &snapshot_name, Some(op_id))
            .await
            .map_err(Self::map_err)?;
        Ok(None)
    }

    /// Execute a volume clone (E04).
    ///
    /// Holds both the target (journal subject) and source volume locks for
    /// the copy window via the executor's lock set; the source is read-only
    /// and the target is the only writer of the new artifact. A crash mid-copy
    /// is never retried blindly (restart disposition `InspectRequired`).
    async fn clone_volume(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        let MutationCommand::CloneVolume {
            source_volume_id,
            target_volume_id,
            snapshot_name,
            ..
        } = Self::request_command(&operation.request)?
        else {
            return Err(RuntimeFailure::InvalidRequest);
        };
        if !is_safe_resource_id(source_volume_id.as_str())
            || !is_safe_resource_id(target_volume_id.as_str())
            || !is_safe_resource_id(&snapshot_name)
        {
            return Err(RuntimeFailure::InvalidRequest);
        }
        // M2: the clone reads the source backing file; a source attached to a
        // running VM is being written and must not be copied. The target is
        // new and has no live writer.
        if let Some(vm_id) = self
            .volume_in_use
            .running_attachment(source_volume_id.as_str())
            .await
        {
            warn!(
                source_volume_id = source_volume_id.as_str(),
                target_volume_id = target_volume_id.as_str(),
                vm_id,
                operation_id = op_id,
                "refusing volume clone: source is attached to a running VM"
            );
            return Err(RuntimeFailure::SnapshotInUse);
        }
        self.resources
            .prepare_volume_clone(source_volume_id.as_str(), &snapshot_name, Some(op_id))
            .await
            .map_err(Self::map_err)?;
        Ok(None)
    }

    /// Execute a standalone data-volume create (row 1).
    ///
    /// Defense in depth: even a pre-journaled row that bypassed the Core
    /// authority validator must carry safe ownership/kind provenance, the
    /// dispatch generation, a positive bounded size, a local-qualified class,
    /// coherent image/migratability metadata, and no NFS export fields before
    /// provisioning reaches stord. Successful provisioning produces only the
    /// backing carrier: no stord session, lease, or VM-axis projection is
    /// created.
    async fn create_volume(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        use chv_hypervisor_api::resources::{is_known_backend_class, MAX_VOLUME_BYTES};
        let MutationCommand::CreateVolume {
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
        } = Self::request_command(&operation.request)?
        else {
            return Err(RuntimeFailure::InvalidRequest);
        };
        let subject_volume = operation
            .operation
            .volume_id()
            .ok_or(RuntimeFailure::InvalidRequest)?;
        if subject_volume.as_str() != volume_id.as_str() {
            return Err(RuntimeFailure::InvalidRequest);
        }
        cellhv_core_types::require_safe_id(volume_id.as_str(), "volume_id")
            .map_err(|_| RuntimeFailure::InvalidRequest)?;
        cellhv_core_types::require_safe_id(&owner_id, "owner_id")
            .map_err(|_| RuntimeFailure::InvalidRequest)?;
        if volume_kind != "data" || source_generation.get() == 0 {
            return Err(RuntimeFailure::InvalidRequest);
        }
        if !is_known_backend_class(&backend_class) {
            return Err(RuntimeFailure::InvalidRequest);
        }
        if backend_class != "local" {
            warn!(
                volume_id = volume_id.as_str(),
                backend_class = %backend_class,
                operation_id = op_id,
                "refusing core-managed volume create: only backend class local is qualified"
            );
            return Err(RuntimeFailure::Unsupported);
        }
        if nfs_mount_path.is_some() || nfs_fsid.is_some() {
            return Err(RuntimeFailure::InvalidRequest);
        }
        if size_bytes == 0
            || size_bytes > MAX_VOLUME_BYTES as u64
            || i64::try_from(size_bytes).is_err()
        {
            return Err(RuntimeFailure::InvalidRequest);
        }
        let mut options = HashMap::new();
        if let Some(declared) = image_type.as_deref() {
            let normalized = declared_image_type(Some(declared)).map_err(Self::map_err)?;
            let Some(normalized) = normalized else {
                return Err(RuntimeFailure::InvalidRequest);
            };
            if normalized != "raw" {
                return Err(RuntimeFailure::InvalidRequest);
            }
            options.insert("image_type".to_string(), normalized.to_string());
        }
        if let Some(migratable) = migratable {
            options.insert("migratable".to_string(), migratable.to_string());
        }
        let locator = format!("{}.img", volume_id.as_str());
        self.resources
            .provision_volume(
                volume_id.as_str(),
                backend_class.as_str(),
                &locator,
                options,
                size_bytes,
                Some(op_id),
            )
            .await
            .map_err(Self::map_err)?;
        Ok(None)
    }

    /// Execute a standalone data-volume delete (#1080).
    ///
    /// Defense in depth: even a pre-journaled row that bypassed the Core
    /// authority validator must carry safe provenance, a `data` kind, a
    /// known class, a coherent NFS identity, and no attachment or live
    /// handle before any backing-store destroy reaches stord. The runtime
    /// derives the locator/options exactly like the legacy delete carrier
    /// (`local`/`iscsi`/`ceph` relative `{volume_id}.img`, `lvm`
    /// `/dev/mapper/{vg}-{vid}`, `nfs` validated absolute export locator +
    /// the four export options).
    async fn delete_volume(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        use chv_hypervisor_api::resources::{
            is_known_backend_class, lvm_locator, nfs_locator_options, nfs_volume_locator,
        };
        let MutationCommand::DeleteVolume {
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
        } = Self::request_command(&operation.request)?
        else {
            return Err(RuntimeFailure::InvalidRequest);
        };
        let subject_volume = operation
            .operation
            .volume_id()
            .ok_or(RuntimeFailure::InvalidRequest)?;
        if subject_volume.as_str() != volume_id.as_str() {
            return Err(RuntimeFailure::InvalidRequest);
        }
        cellhv_core_types::require_safe_id(volume_id.as_str(), "volume_id")
            .map_err(|_| RuntimeFailure::InvalidRequest)?;
        cellhv_core_types::require_safe_id(&owner_id, "owner_id")
            .map_err(|_| RuntimeFailure::InvalidRequest)?;
        if source_generation.get() == 0 || expected_generation.get() == 0 {
            return Err(RuntimeFailure::InvalidRequest);
        }
        let create_reclaim = match (
            create_reclaim_operation_id.as_deref(),
            create_reclaim_vm_id.as_deref(),
        ) {
            (None, None) => None,
            (Some(create_operation_id), Some(create_vm_id)) => {
                cellhv_core_types::require_safe_id(
                    create_operation_id,
                    "create_reclaim_operation_id",
                )
                .map_err(|_| RuntimeFailure::CreateReclaimIdentityInvalid)?;
                cellhv_core_types::require_safe_id(create_vm_id, "create_reclaim_vm_id")
                    .map_err(|_| RuntimeFailure::CreateReclaimIdentityInvalid)?;
                if create_operation_id == operation.operation.id.as_str() {
                    return Err(RuntimeFailure::CreateReclaimIdentityInvalid);
                }
                if !matches!(volume_kind.as_str(), "" | "boot") {
                    return Err(RuntimeFailure::CreateReclaimIdentityInvalid);
                }
                if source_generation.get() <= expected_generation.get() {
                    return Err(RuntimeFailure::CreateReclaimGenerationInvalid);
                }
                Some((create_operation_id, create_vm_id))
            }
            _ => return Err(RuntimeFailure::CreateReclaimIdentityInvalid),
        };
        if !is_known_backend_class(&backend_class) {
            return Err(if create_reclaim.is_some() {
                RuntimeFailure::CreateReclaimLocatorUnproven
            } else {
                RuntimeFailure::InvalidRequest
            });
        }
        if create_reclaim.is_none() && volume_kind != "data" {
            return Err(RuntimeFailure::InvalidRequest);
        }
        if create_reclaim.is_some() && !matches!(backend_class.as_str(), "local" | "lvm" | "nfs") {
            return Err(RuntimeFailure::CreateReclaimLocatorUnproven);
        }
        let mut options = HashMap::new();
        let locator = if backend_class == "nfs" {
            let mount = nfs_mount_path
                .as_deref()
                .ok_or(if create_reclaim.is_some() {
                    RuntimeFailure::CreateReclaimLocatorUnproven
                } else {
                    RuntimeFailure::InvalidRequest
                })?;
            let fsid = nfs_fsid.as_deref().ok_or(if create_reclaim.is_some() {
                RuntimeFailure::CreateReclaimLocatorUnproven
            } else {
                RuntimeFailure::InvalidRequest
            })?;
            let format = image_type.as_deref().ok_or(if create_reclaim.is_some() {
                RuntimeFailure::CreateReclaimLocatorUnproven
            } else {
                RuntimeFailure::InvalidRequest
            })?;
            let migratable = migratable.ok_or(if create_reclaim.is_some() {
                RuntimeFailure::CreateReclaimLocatorUnproven
            } else {
                RuntimeFailure::InvalidRequest
            })?;
            options = if create_reclaim.is_some() {
                nfs_locator_options(mount, fsid, format, migratable)
                    .map_err(|_| RuntimeFailure::CreateReclaimLocatorUnproven)?
            } else {
                nfs_locator_options(mount, fsid, format, migratable)
                    .map_err(|reason| ChvError::InvalidArgument {
                        field: "nfs".to_string(),
                        reason,
                    })
                    .map_err(Self::map_err)?
            };
            let nfs_locator = if create_reclaim.is_some() {
                nfs_volume_locator(mount, volume_id.as_str())
                    .map_err(|_| RuntimeFailure::CreateReclaimLocatorUnproven)?
            } else {
                nfs_volume_locator(mount, volume_id.as_str())
                    .map_err(|reason| ChvError::InvalidArgument {
                        field: "nfs".to_string(),
                        reason,
                    })
                    .map_err(Self::map_err)?
            };
            nfs_locator.to_string_lossy().into_owned()
        } else {
            if nfs_mount_path.is_some() || nfs_fsid.is_some() || migratable.is_some() {
                return Err(if create_reclaim.is_some() {
                    RuntimeFailure::CreateReclaimLocatorUnproven
                } else {
                    RuntimeFailure::InvalidRequest
                });
            }
            if let Some(declared) = image_type.as_deref() {
                let normalized = if create_reclaim.is_some() {
                    declared_image_type(Some(declared))
                        .map_err(|_| RuntimeFailure::CreateReclaimLocatorUnproven)?
                } else {
                    declared_image_type(Some(declared)).map_err(Self::map_err)?
                };
                if let Some(normalized) = normalized {
                    options.insert("image_type".to_string(), normalized.to_string());
                }
            }
            if backend_class == "lvm" {
                lvm_locator(&self.lvm_volume_group, volume_id.as_str())
            } else if let Some((_, create_vm_id)) = create_reclaim {
                canonical_embedded_boot_locator(
                    &self.runtime_dir,
                    create_vm_id,
                    volume_id.as_str(),
                )?
            } else {
                format!("{}.img", volume_id.as_str())
            }
        };
        if let Some((create_operation_id, create_vm_id)) = create_reclaim {
            info!(
                volume_id = volume_id.as_str(),
                create_operation_id,
                create_vm_id,
                operation_id = op_id,
                backend_class = %backend_class,
                locator = %locator,
                "executing #974 create-reclaim boot-volume delete with proven locator"
            );
        }
        // #1080 F1 contract rule 10: the caller's explicit
        // `expected_generation` (distinct from the dispatch target
        // `source_generation`/`meta.desired_state_version`) must equal this
        // node's authoritative last-observed generation. Fail closed when
        // unobserved or mismatched, BEFORE any session close, lease release,
        // attachment drain, or backing-store destroy.
        let expected = expected_generation.get();
        match self
            .volume_generation
            .observed_generation(volume_id.as_str())
            .await
        {
            Some(observed) if observed > 0 && observed == expected => {}
            Some(observed) => {
                warn!(
                    volume_id = volume_id.as_str(),
                    expected_generation = expected,
                    observed_generation = observed,
                    operation_id = op_id,
                    "refusing volume delete: expected_generation does not match the last observed generation"
                );
                return Err(RuntimeFailure::VolumeGenerationMismatch);
            }
            None => {
                warn!(
                    volume_id = volume_id.as_str(),
                    expected_generation = expected,
                    operation_id = op_id,
                    "refusing volume delete: this node has no authoritative generation observation"
                );
                return Err(RuntimeFailure::VolumeGenerationMismatch);
            }
        }
        // Fail closed on ANY durable attachment or cached handle, not only a
        // running VM: destroying a volume a stopped VM still references (or
        // an open session still holds) would orphan that consumer.
        if let Some(owner) = self.volume_in_use.any_attachment(volume_id.as_str()).await {
            warn!(
                volume_id = volume_id.as_str(),
                owner = %owner,
                operation_id = op_id,
                "refusing volume delete: durable attachment or handle evidence exists"
            );
            return Err(RuntimeFailure::VolumeInUse);
        }
        let in_memory_attachment = match self.side_effects.lock() {
            Ok(map) => map.iter().find_map(|(vm_id, effects)| {
                effects
                    .volumes
                    .iter()
                    .any(|(id, _, _)| id == volume_id.as_str())
                    .then(|| vm_id.clone())
            }),
            Err(_) => Some("<unknown>".to_string()),
        };
        if let Some(vm_id) = in_memory_attachment {
            warn!(
                volume_id = volume_id.as_str(),
                vm_id,
                operation_id = op_id,
                "refusing volume delete: an in-memory VM side-effect entry still owns the volume"
            );
            return Err(RuntimeFailure::VolumeInUse);
        }
        self.resources
            .destroy_volume(
                volume_id.as_str(),
                backend_class.as_str(),
                &locator,
                options,
                Some(op_id),
            )
            .await
            .map_err(Self::map_err)?;
        Ok(None)
    }

    /// Execute a detached standalone data-volume resize (row 16).
    ///
    /// Defense in depth: even a pre-journaled row that bypassed the Core
    /// authority validator must carry safe provenance, a `data` kind, the
    /// expected old/new sizes in growth-only bounded order, local-only class,
    /// raw/coherent format metadata, no NFS fields, a matching observed
    /// generation, and no attachment or handle evidence before any resize
    /// reaches stord. A successful resize never creates a stord session or
    /// VM-axis projection.
    async fn resize_volume(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        use chv_hypervisor_api::resources::{
            is_known_backend_class, VolumeResizeRequest, MAX_VOLUME_BYTES,
        };
        let MutationCommand::ResizeVolume {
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
        } = Self::request_command(&operation.request)?
        else {
            return Err(RuntimeFailure::InvalidRequest);
        };
        let subject_volume = operation
            .operation
            .volume_id()
            .ok_or(RuntimeFailure::InvalidRequest)?;
        if subject_volume.as_str() != volume_id.as_str() {
            return Err(RuntimeFailure::InvalidRequest);
        }
        cellhv_core_types::require_safe_id(volume_id.as_str(), "volume_id")
            .map_err(|_| RuntimeFailure::InvalidRequest)?;
        cellhv_core_types::require_safe_id(&owner_id, "owner_id")
            .map_err(|_| RuntimeFailure::InvalidRequest)?;
        if let Some(vm_id) = &attached_vm_id {
            cellhv_core_types::require_safe_id(vm_id.as_str(), "attached_vm_id")
                .map_err(|_| RuntimeFailure::InvalidRequest)?;
        }
        if online {
            let Some(attachment) = attachment_id.as_deref() else {
                return Err(RuntimeFailure::InvalidRequest);
            };
            if attached_vm_id.is_none() || !is_safe_resource_id(attachment) {
                return Err(RuntimeFailure::InvalidRequest);
            }
        } else if attachment_id.is_some() {
            return Err(RuntimeFailure::InvalidRequest);
        }
        if volume_kind != "data" || source_generation.get() == 0 || expected_generation.get() == 0 {
            return Err(RuntimeFailure::InvalidRequest);
        }
        if !is_known_backend_class(&backend_class) {
            return Err(RuntimeFailure::InvalidRequest);
        }
        if backend_class != "local" {
            warn!(
                volume_id = volume_id.as_str(),
                backend_class = %backend_class,
                operation_id = op_id,
                "refusing core-managed volume resize: only backend class local is qualified"
            );
            return Err(RuntimeFailure::Unsupported);
        }
        if nfs_mount_path.is_some() || nfs_fsid.is_some() {
            return Err(RuntimeFailure::InvalidRequest);
        }
        let max = MAX_VOLUME_BYTES as u64;
        for value in [current_size_bytes, size_bytes] {
            if value == 0 || value > max || i64::try_from(value).is_err() {
                return Err(RuntimeFailure::InvalidRequest);
            }
        }
        if size_bytes <= current_size_bytes {
            return Err(RuntimeFailure::InvalidRequest);
        }
        let mut options = HashMap::new();
        if let Some(declared) = image_type.as_deref() {
            let normalized = declared_image_type(Some(declared)).map_err(Self::map_err)?;
            let Some(normalized) = normalized else {
                return Err(RuntimeFailure::InvalidRequest);
            };
            if normalized != "raw" {
                return Err(RuntimeFailure::InvalidRequest);
            }
            options.insert("image_type".to_string(), normalized.to_string());
        }
        if let Some(migratable) = migratable {
            options.insert("migratable".to_string(), migratable.to_string());
        }
        let expected = expected_generation.get();
        match self
            .volume_generation
            .observed_generation(volume_id.as_str())
            .await
        {
            Some(observed) if observed > 0 && observed == expected => {}
            Some(observed) => {
                warn!(
                    volume_id = volume_id.as_str(),
                    expected_generation = expected,
                    observed_generation = observed,
                    operation_id = op_id,
                    "refusing volume resize: expected_generation does not match the last observed generation"
                );
                return Err(RuntimeFailure::VolumeGenerationMismatch);
            }
            None => {
                warn!(
                    volume_id = volume_id.as_str(),
                    expected_generation = expected,
                    operation_id = op_id,
                    "refusing volume resize: this node has no authoritative generation observation"
                );
                return Err(RuntimeFailure::VolumeGenerationMismatch);
            }
        }
        if online {
            use chv_hypervisor_api::resources::VolumeResizeRequest;
            let online_attachment_id = attachment_id
                .clone()
                .ok_or(RuntimeFailure::InvalidRequest)?;
            let requested_vm_id = attached_vm_id
                .as_ref()
                .ok_or(RuntimeFailure::InvalidRequest)?;
            let evidence = self
                .volume_in_use
                .resize_online_attachment(volume_id.as_str(), &online_attachment_id)
                .await;
            let (owner_vm_id, desired_power_state, observed_power_state) = match evidence {
                ResizeAttachmentEvidence::OnlineAttached {
                    vm_id,
                    attachment_id: evidence_attachment_id,
                    desired_power_state,
                    observed_power_state,
                } if evidence_attachment_id == online_attachment_id => {
                    (vm_id, desired_power_state, observed_power_state)
                }
                ResizeAttachmentEvidence::OnlineAttached { .. } => {
                    return Err(RuntimeFailure::ResizeAttachmentMismatch);
                }
                ResizeAttachmentEvidence::Attached { .. } => {
                    // Online intent requires the exact attachment-id-bound
                    // evidence; generic offline evidence must fail closed.
                    return Err(RuntimeFailure::ResizeAttachmentMismatch);
                }
                ResizeAttachmentEvidence::Detached => {
                    return Err(RuntimeFailure::ResizeAttachmentRequired);
                }
                ResizeAttachmentEvidence::ActiveHandle { owner } => {
                    warn!(
                        volume_id = volume_id.as_str(),
                        owner = %owner,
                        operation_id = op_id,
                        "refusing online volume resize: a cached/resident handle or session conflicts with the requested attachment"
                    );
                    return Err(RuntimeFailure::VolumeInUse);
                }
                ResizeAttachmentEvidence::Ambiguous { reason } => {
                    warn!(
                        volume_id = volume_id.as_str(),
                        reason = %reason,
                        operation_id = op_id,
                        "refusing online volume resize: attachment ownership is ambiguous"
                    );
                    return Err(RuntimeFailure::ResizeAttachmentAmbiguous);
                }
                ResizeAttachmentEvidence::Refused { reason } => {
                    warn!(
                        volume_id = volume_id.as_str(),
                        reason = %reason,
                        operation_id = op_id,
                        "refusing online volume resize: attachment evidence could not be proven"
                    );
                    return Err(RuntimeFailure::VolumeInUse);
                }
            };
            if requested_vm_id.as_str() != owner_vm_id {
                return Err(RuntimeFailure::ResizeAttachmentMismatch);
            }
            let normalize = |value: Option<String>| {
                value
                    .map(|state| state.trim().to_ascii_lowercase())
                    .filter(|state| !state.is_empty())
            };
            let desired = normalize(desired_power_state);
            let observed = normalize(observed_power_state);
            let Some(desired) = desired else {
                return Err(RuntimeFailure::ResizeVmStateUnobserved);
            };
            let Some(observed) = observed else {
                return Err(RuntimeFailure::ResizeVmStateUnobserved);
            };
            if observed == "unknown" {
                return Err(RuntimeFailure::ResizeVmStateUnobserved);
            }
            if desired != "running" || observed != "running" {
                warn!(
                    volume_id = volume_id.as_str(),
                    vm_id = owner_vm_id,
                    desired_power_state = %desired,
                    observed_power_state = %observed,
                    operation_id = op_id,
                    "refusing online volume resize: attached VM must be strictly Running in both desired and observed state"
                );
                return Err(RuntimeFailure::ResizeVmNotRunning);
            }
            // Defense in depth under the VM lock: the durable Core authority
            // must also say strictly Running, and the VMM must be reachable
            // in Running state. Never stop, restart, pause, or recreate it.
            if let Some(authority) = self.bound_migration_authority() {
                let parsed =
                    VmId::new(owner_vm_id.as_str()).map_err(|_| RuntimeFailure::InvalidRequest)?;
                match authority.vm(parsed).await {
                    Ok(definition) => {
                        if definition.requested_power_state != RequestedPowerState::Running {
                            return Err(RuntimeFailure::ResizeVmNotRunning);
                        }
                        match definition.observed_power_state {
                            ObservedPowerState::Unknown => {
                                return Err(RuntimeFailure::ResizeVmStateUnobserved);
                            }
                            ObservedPowerState::Running => {}
                            _ => return Err(RuntimeFailure::ResizeVmNotRunning),
                        }
                    }
                    Err(AuthorityActorError::Service(error))
                        if matches!(error, OperationServiceError::Store(_))
                            && error.class() == cellhv_core_operations::ErrorClass::NotFound =>
                    {
                        return Err(RuntimeFailure::ResizeVmNotFound);
                    }
                    Err(error) => {
                        warn!(
                            volume_id = volume_id.as_str(),
                            vm_id = owner_vm_id,
                            operation_id = op_id,
                            error = %error,
                            "refusing online volume resize: authoritative VM state could not be queried"
                        );
                        return Err(RuntimeFailure::ResizeVmStateUnobserved);
                    }
                }
            }
            match self.adapter.vm_info(owner_vm_id.as_str()).await {
                Ok(info) if info.state.eq_ignore_ascii_case("Running") => {}
                Ok(info) => {
                    warn!(
                        volume_id = volume_id.as_str(),
                        vm_id = owner_vm_id,
                        operation_id = op_id,
                        state = %info.state,
                        "refusing online volume resize: VMM is not Running"
                    );
                    return Err(RuntimeFailure::ResizeVmNotRunning);
                }
                Err(ChvError::NotFound { .. }) => return Err(RuntimeFailure::ResizeVmNotFound),
                Err(error) => {
                    warn!(
                        volume_id = volume_id.as_str(),
                        vm_id = owner_vm_id,
                        operation_id = op_id,
                        error = %error,
                        "refusing online volume resize: VMM is unreachable"
                    );
                    return Err(RuntimeFailure::ResizeVmNotRunning);
                }
            }
            // In-memory side-effect entries for the same owner represent the
            // live attachment; a conflicting owner still fails closed.
            match self.side_effects.lock() {
                Ok(map) => {
                    for (owner, effects) in map.iter() {
                        if effects
                            .volumes
                            .iter()
                            .any(|(id, _, _)| id == volume_id.as_str())
                            && owner != owner_vm_id.as_str()
                        {
                            return Err(RuntimeFailure::VolumeInUse);
                        }
                    }
                }
                Err(_) => return Err(RuntimeFailure::VolumeInUse),
            }
            let locator = format!("{}.img", volume_id.as_str());
            let request = VolumeResizeRequest {
                volume_id: volume_id.as_str().to_string(),
                backend_class,
                locator,
                options,
                expected_old_size_bytes: current_size_bytes,
                new_size_bytes: size_bytes,
                expected_generation: expected,
                owner_id,
                volume_kind,
                image_type,
                operation_id: op_id.to_string(),
                attached_vm_id: Some(owner_vm_id.clone()),
                online: true,
                attachment_id: Some(online_attachment_id.clone()),
            };
            let parsed_op = cellhv_core_types::OperationId::new(op_id.to_string())
                .map_err(|_| RuntimeFailure::InvalidRequest)?;
            let Some(authority) = self.bound_migration_authority() else {
                warn!(
                    volume_id = volume_id.as_str(),
                    operation_id = op_id,
                    "refusing online volume resize: durable Core authority is unavailable for step evidence"
                );
                return Err(RuntimeFailure::RuntimeUnavailable);
            };
            // Always revalidate/execute the storage step first. For a
            // same-operation retry after a typed partial, stord's committed
            // claim replay revalidates the exact new carrier size and active
            // matching session without mutating storage again, so the retry
            // revalidates the claim and proceeds to only the device step.
            match self.resources.resize_volume(request.clone()).await {
                Ok(()) => {}
                Err(error)
                    if matches!(
                        error,
                        ChvError::OutcomeUnknown { .. }
                            | ChvError::Timeout { .. }
                            | ChvError::BackendUnavailable { .. }
                    ) =>
                {
                    warn!(
                        volume_id = volume_id.as_str(),
                        operation_id = op_id,
                        error = %error,
                        "online resize storage growth outcome is unknown; retaining claim for inspection"
                    );
                    return Err(RuntimeFailure::Ambiguous);
                }
                Err(error) => return Err(Self::map_err(error)),
            }
            authority
                .append_operation_event(
                    parsed_op.clone(),
                    format!("{op_id}:online-resize:storage-grown"),
                    "resize.storage_grown".to_string(),
                    serde_json::json!({
                        "volume_id": volume_id.as_str(),
                        "vm_id": owner_vm_id.as_str(),
                        "attachment_id": online_attachment_id.as_str(),
                        "expected_old_size_bytes": current_size_bytes,
                        "new_size_bytes": size_bytes,
                        "expected_generation": expected,
                    }),
                )
                .await
                .map_err(|_| RuntimeFailure::Ambiguous)?;
            match self
                .adapter
                .resize_disk(
                    owner_vm_id.as_str(),
                    online_attachment_id.as_str(),
                    size_bytes,
                    Some(op_id),
                )
                .await
            {
                Ok(()) => {}
                Err(error)
                    if matches!(
                        error,
                        ChvError::OutcomeUnknown { .. }
                            | ChvError::Timeout { .. }
                            | ChvError::BackendUnavailable { .. }
                    ) =>
                {
                    warn!(
                        volume_id = volume_id.as_str(),
                        vm_id = owner_vm_id.as_str(),
                        attachment_id = online_attachment_id.as_str(),
                        operation_id = op_id,
                        error = %error,
                        "online resize device resize outcome is unknown; retaining claim for inspection"
                    );
                    return Err(RuntimeFailure::Ambiguous);
                }
                Err(error) => {
                    warn!(
                        volume_id = volume_id.as_str(),
                        vm_id = owner_vm_id.as_str(),
                        attachment_id = online_attachment_id.as_str(),
                        operation_id = op_id,
                        error = %error,
                        "online resize device resize was proven not applied; storage remains grown and device is pending"
                    );
                    authority
                        .append_operation_event(
                            parsed_op.clone(),
                            format!("{op_id}:online-resize:device-pending"),
                            "resize.device_pending".to_string(),
                            serde_json::json!({
                                "volume_id": volume_id.as_str(),
                                "vm_id": owner_vm_id.as_str(),
                                "attachment_id": online_attachment_id.as_str(),
                                "new_size_bytes": size_bytes,
                                "expected_generation": expected,
                            }),
                        )
                        .await
                        .map_err(|_| RuntimeFailure::Ambiguous)?;
                    return Err(RuntimeFailure::ResizeStorageGrownDevicePending);
                }
            }
            authority
                .append_operation_event(
                    parsed_op,
                    format!("{op_id}:online-resize:device-resized"),
                    "resize.device_resized".to_string(),
                    serde_json::json!({
                        "volume_id": volume_id.as_str(),
                        "vm_id": owner_vm_id.as_str(),
                        "attachment_id": online_attachment_id.as_str(),
                        "new_size_bytes": size_bytes,
                        "expected_generation": expected,
                    }),
                )
                .await
                .map_err(|_| RuntimeFailure::Ambiguous)?;
            return Ok(Some(serde_json::json!({
                "capacity_bytes": size_bytes,
                "capacity_exposed": true,
                "guest_grown": false,
                "volume_id": volume_id.as_str(),
                "attached_vm_id": owner_vm_id.as_str(),
                "attachment_id": online_attachment_id.as_str(),
            })));
        }
        let attachment = self
            .volume_in_use
            .resize_attachment(volume_id.as_str())
            .await;
        let effective_attached_vm_id = match attachment {
            ResizeAttachmentEvidence::Detached => {
                if let Some(vm_id) = &attached_vm_id {
                    warn!(
                        volume_id = volume_id.as_str(),
                        attached_vm_id = vm_id.as_str(),
                        operation_id = op_id,
                        "refusing volume resize: attached_vm_id supplied for a detached volume"
                    );
                    return Err(RuntimeFailure::ResizeAttachmentMismatch);
                }
                None
            }
            ResizeAttachmentEvidence::ActiveHandle { owner } => {
                warn!(
                    volume_id = volume_id.as_str(),
                    owner = %owner,
                    operation_id = op_id,
                    "refusing volume resize: a resident attachment handle or session still owns the volume"
                );
                return Err(RuntimeFailure::VolumeInUse);
            }
            ResizeAttachmentEvidence::Ambiguous { reason } => {
                warn!(
                    volume_id = volume_id.as_str(),
                    reason = %reason,
                    operation_id = op_id,
                    "refusing volume resize: attachment ownership is ambiguous"
                );
                return Err(RuntimeFailure::ResizeAttachmentAmbiguous);
            }
            ResizeAttachmentEvidence::Refused { reason } => {
                warn!(
                    volume_id = volume_id.as_str(),
                    reason = %reason,
                    operation_id = op_id,
                    "refusing volume resize: attachment state could not be proven"
                );
                return Err(RuntimeFailure::VolumeInUse);
            }
            ResizeAttachmentEvidence::Attached {
                vm_id: owner_vm_id,
                desired_power_state,
                observed_power_state,
            }
            | ResizeAttachmentEvidence::OnlineAttached {
                vm_id: owner_vm_id,
                desired_power_state,
                observed_power_state,
                ..
            } => {
                let Some(requested_vm_id) = attached_vm_id.as_ref() else {
                    warn!(
                        volume_id = volume_id.as_str(),
                        owner_vm_id = %owner_vm_id,
                        operation_id = op_id,
                        "refusing volume resize: attached volume is missing its durable attached_vm_id"
                    );
                    return Err(RuntimeFailure::ResizeAttachmentRequired);
                };
                if requested_vm_id.as_str() != owner_vm_id {
                    warn!(
                        volume_id = volume_id.as_str(),
                        attached_vm_id = requested_vm_id.as_str(),
                        owner_vm_id = %owner_vm_id,
                        operation_id = op_id,
                        "refusing volume resize: attached_vm_id disagrees with durable attachment owner"
                    );
                    return Err(RuntimeFailure::ResizeAttachmentMismatch);
                }
                let normalize = |value: Option<String>| {
                    value
                        .map(|state| state.trim().to_ascii_lowercase())
                        .filter(|state| !state.is_empty())
                };
                let desired = normalize(desired_power_state);
                let observed = normalize(observed_power_state);
                let Some(desired) = desired else {
                    warn!(
                        volume_id = volume_id.as_str(),
                        vm_id = owner_vm_id,
                        operation_id = op_id,
                        "refusing volume resize: attached VM desired power-state evidence is missing"
                    );
                    return Err(RuntimeFailure::ResizeVmStateUnobserved);
                };
                if desired != "stopped" {
                    warn!(
                        volume_id = volume_id.as_str(),
                        vm_id = owner_vm_id,
                        desired_power_state = %desired,
                        operation_id = op_id,
                        "refusing volume resize: attached VM desired state is not stopped"
                    );
                    return Err(RuntimeFailure::ResizeVmNotStopped);
                }
                let Some(observed) = observed else {
                    warn!(
                        volume_id = volume_id.as_str(),
                        vm_id = owner_vm_id,
                        operation_id = op_id,
                        "refusing volume resize: attached VM observed power-state evidence is missing"
                    );
                    return Err(RuntimeFailure::ResizeVmStateUnobserved);
                };
                if observed == "unknown" {
                    warn!(
                        volume_id = volume_id.as_str(),
                        vm_id = owner_vm_id,
                        operation_id = op_id,
                        "refusing volume resize: attached VM observed state is unobserved"
                    );
                    return Err(RuntimeFailure::ResizeVmStateUnobserved);
                }
                if observed != "stopped" {
                    warn!(
                        volume_id = volume_id.as_str(),
                        vm_id = owner_vm_id,
                        observed_power_state = %observed,
                        operation_id = op_id,
                        "refusing volume resize: attached VM observed state is not stopped"
                    );
                    return Err(RuntimeFailure::ResizeVmNotStopped);
                }
                // Defense in depth: when a durable Core authority is bound,
                // re-check the authoritative VM row so a lagging NodeCache
                // projection cannot authorize a resize after a racing start.
                if let Some(authority) = self.bound_migration_authority() {
                    let parsed = VmId::new(owner_vm_id.as_str())
                        .map_err(|_| RuntimeFailure::InvalidRequest)?;
                    match authority.vm(parsed).await {
                        Ok(definition) => {
                            if definition.requested_power_state != RequestedPowerState::Stopped {
                                return Err(RuntimeFailure::ResizeVmNotStopped);
                            }
                            match definition.observed_power_state {
                                ObservedPowerState::Unknown => {
                                    return Err(RuntimeFailure::ResizeVmStateUnobserved);
                                }
                                ObservedPowerState::Stopped => {}
                                _ => return Err(RuntimeFailure::ResizeVmNotStopped),
                            }
                        }
                        Err(AuthorityActorError::Service(error))
                            if matches!(error, OperationServiceError::Store(_))
                                && error.class()
                                    == cellhv_core_operations::ErrorClass::NotFound =>
                        {
                            return Err(RuntimeFailure::ResizeVmNotFound);
                        }
                        Err(error) => {
                            warn!(
                                volume_id = volume_id.as_str(),
                                vm_id = %owner_vm_id,
                                operation_id = op_id,
                                error = %error,
                                "refusing volume resize: authoritative VM state could not be queried"
                            );
                            return Err(RuntimeFailure::ResizeVmStateUnobserved);
                        }
                    }
                }
                Some(owner_vm_id)
            }
        };
        // The oracle above reports durable attachment ownership; the
        // in-memory map tracks resident/open stord handles and is a distinct
        // active-handle check. Even a VM projected Stopped cannot resize while
        // this process still holds an active handle/session for the volume.
        let in_memory_attachment = match self.side_effects.lock() {
            Ok(map) => map.iter().find_map(|(vm_id, effects)| {
                effects
                    .volumes
                    .iter()
                    .any(|(id, _, _)| id == volume_id.as_str())
                    .then(|| vm_id.clone())
            }),
            Err(_) => Some("<unknown>".to_string()),
        };
        if let Some(vm_id) = in_memory_attachment {
            warn!(
                volume_id = volume_id.as_str(),
                vm_id,
                operation_id = op_id,
                "refusing volume resize: an in-memory active/resident handle still owns the volume"
            );
            return Err(RuntimeFailure::VolumeInUse);
        }
        let locator = format!("{}.img", volume_id.as_str());
        self.resources
            .resize_volume(VolumeResizeRequest {
                volume_id: volume_id.as_str().to_string(),
                backend_class,
                locator,
                options,
                expected_old_size_bytes: current_size_bytes,
                new_size_bytes: size_bytes,
                expected_generation: expected,
                owner_id,
                volume_kind,
                image_type,
                operation_id: op_id.to_string(),
                attached_vm_id: effective_attached_vm_id,
                online: online && attachment_id.is_some(),
                attachment_id,
            })
            .await
            .map_err(Self::map_err)?;
        Ok(None)
    }

    /// Apply a desired-definition update.
    ///
    /// When Core acceptance classified the update as `MetadataOnly` (compute
    /// unchanged; metadata may have changed or the update may be a complete
    /// no-op), convergence is journal-only: no compute call, no `vm.info` read
    /// (unless a platform identity must be converged), no VMM teardown. #1250
    /// one-time platform identity assignment (`None -> Some`) is metadata-only;
    /// its durable platform-assignment classification (`update_vm_platform_assigned`)
    /// governs runtime behavior: `Some(true)` requires a definition platform
    /// and atomically rewrites only the persisted next-boot `vm-config.json`
    /// through the adapter, never mutating a live VMM; `Some(false)` is a pure
    /// journal no-op regardless of the definition platform; legacy journals
    /// that omit the classification (`None`) fail closed if the definition
    /// carries a platform identity and otherwise converge as a pure no-op,
    /// never calling the adapter.
    ///
    /// For compute changes (or legacy journals without an `update_vm_effect`)
    /// the adapter owns the per-VM lifecycle lock across inspection, persisted
    /// next-boot config convergence, and any VMM side effect. The desired
    /// platform identity is passed through so the adapter can atomically merge
    /// it with the compute update into the persisted next-boot config. A
    /// stopped/non-running VM persists the target config atomically; a
    /// running VM already at the target converges persisted configuration
    /// without a VMM call; a running VM needing a live compute change is
    /// refused typed (`Unsupported`) before any side effect. Ambiguous
    /// post-effect failures map to `RuntimeFailure::Ambiguous` so the executor
    /// keeps the operation inspect-required instead of terminally failing or
    /// blindly retrying.
    /// #1204 B4.2 gated live-compute `UpdateVm` convergence. Inspects durable
    /// operation events first (terminal replay never dispatches; ambiguous
    /// recovery seeds prior state so no dimension resends blindly), routes
    /// through the reservation-aware live adapter seam with the durable
    /// per-dimension progress sink, and persists the single validated
    /// operation-level result marker.
    async fn live_update_vm_compute(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
        definition: &VmDefinition,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        use cellhv_core_types::{
            live_compute_event_sequence_keeps_pending, LiveComputeDimension, LiveComputeEvent,
            LiveComputeProgressPhase, LiveComputeResultEvent, LiveComputeResultPhase,
            LiveComputeResultTargets, LIVE_COMPUTE_EVENT_PREFIX,
        };
        if !self.live_compute_update_support.load(Ordering::SeqCst) {
            return Err(RuntimeFailure::LiveComputeUpdateSupportUnproven);
        }
        let Some(authority) = self.bound_migration_authority() else {
            warn!(
                vm_id = definition.id.as_str(),
                operation_id = op_id,
                "live compute update refused: no durable Core authority is bound"
            );
            return Err(RuntimeFailure::LiveComputeUpdateSupportUnproven);
        };
        let operation_id = OperationId::new(op_id).map_err(|_| RuntimeFailure::InvalidRequest)?;
        let vm_id = definition.id.clone();
        let events = authority
            .list_operation_events(operation_id.clone())
            .await
            .map_err(|error| {
                warn!(
                    error = ?error,
                    vm_id = vm_id.as_str(),
                    operation_id = op_id,
                    "cannot read durable live compute events before dispatch"
                );
                RuntimeFailure::Internal
            })?;
        let mut latest = HashMap::new();
        let mut latest_result: Option<LiveComputeResultEvent> = None;
        let mut sequence = Vec::new();
        for event in &events {
            if !event.kind.starts_with(LIVE_COMPUTE_EVENT_PREFIX) {
                continue;
            }
            sequence.push((event.kind.clone(), event.payload.clone()));
            match LiveComputeEvent::parse(&event.kind, &event.payload) {
                Ok(Some(LiveComputeEvent::Progress(progress))) => {
                    latest.insert(progress.dimension, (progress.phase, progress.target));
                }
                Ok(Some(LiveComputeEvent::Result(result))) => {
                    latest_result = Some(result);
                }
                Ok(None) => {}
                Err(_) => {
                    return Err(RuntimeFailure::LiveComputeUpdateUnresolvedProgress);
                }
            }
        }
        // A clean validated terminal result converges replay without any
        // runtime/VMM dispatch. A malformed or premature terminal marker is
        // refused fail-closed instead of being trusted.
        if !sequence.is_empty() && !live_compute_event_sequence_keeps_pending(&sequence) {
            info!(
                vm_id = vm_id.as_str(),
                operation_id = op_id,
                "live compute terminal result already durable; replay dispatches no VMM call"
            );
            return Ok(None);
        }
        if let Some(result) = &latest_result {
            if result.phase == LiveComputeResultPhase::Converged {
                return Err(RuntimeFailure::LiveComputeUpdateUnresolvedProgress);
            }
            if result.phase == LiveComputeResultPhase::Ambiguous {
                // Operation-wide ambiguity is not attributable to one
                // dimension; seed any dimension without a progress marker as
                // ambiguous so recovery inspects live state instead of
                // blindly resending it.
                for (dimension, target) in [
                    (
                        LiveComputeDimension::Cpu,
                        u64::from(definition.compute.vcpus),
                    ),
                    (
                        LiveComputeDimension::Memory,
                        definition.compute.memory_bytes,
                    ),
                ] {
                    latest
                        .entry(dimension)
                        .or_insert((LiveComputeProgressPhase::Ambiguous, target));
                }
            }
        }
        let attempt = operation.operation.attempt_count.max(1);
        let targets = LiveComputeResultTargets {
            cpu: Some(u64::from(definition.compute.vcpus)),
            memory: Some(definition.compute.memory_bytes),
        };
        let sink = RuntimeLiveComputeProgressSink::new(
            authority.clone(),
            operation_id.clone(),
            vm_id.clone(),
            latest,
        );
        let outcome = match self
            .adapter
            .live_update_vm_compute_spec(
                definition.id.as_str(),
                &definition.compute,
                definition.platform.as_ref(),
                Some(op_id),
                attempt,
                &sink,
            )
            .await
        {
            Ok(outcome) => outcome,
            Err(error) => {
                let mapped = Self::map_update_err(error);
                if matches!(mapped, RuntimeFailure::Ambiguous) {
                    if let Err(error) = append_runtime_live_compute_result(
                        &authority,
                        &operation_id,
                        LiveComputeResultPhase::Ambiguous,
                        Vec::new(),
                        targets,
                        attempt,
                        Some("LIVE_COMPUTE_OUTCOME_AMBIGUOUS"),
                        Some("live compute outcome is ambiguous; inspect before retrying"),
                    )
                    .await
                    {
                        warn!(error = ?error, operation_id = op_id, "live compute ambiguous result marker could not be recorded");
                    }
                }
                return Err(mapped);
            }
        };
        match outcome {
            chv_hypervisor_api::LiveComputeUpdateOutcome::AlreadyConverged {
                observed_cpus,
                observed_memory_bytes,
            }
            | chv_hypervisor_api::LiveComputeUpdateOutcome::Converged {
                observed_cpus,
                observed_memory_bytes,
            } => {
                if let Err(error) = append_runtime_live_compute_result(
                    &authority,
                    &operation_id,
                    LiveComputeResultPhase::Converged,
                    vec![
                        cellhv_core_types::LiveComputeDimension::Cpu,
                        cellhv_core_types::LiveComputeDimension::Memory,
                    ],
                    targets,
                    attempt,
                    None,
                    None,
                )
                .await
                {
                    warn!(
                        error = ?error,
                        vm_id = vm_id.as_str(),
                        operation_id = op_id,
                        "live compute converged result marker could not be recorded; leaving operation for inspection"
                    );
                    return Err(RuntimeFailure::Ambiguous);
                }
                info!(
                    vm_id = vm_id.as_str(),
                    operation_id = op_id,
                    cpus = definition.compute.vcpus,
                    memory_bytes = definition.compute.memory_bytes,
                    observed_cpus,
                    observed_memory_bytes,
                    "vm live compute update converged"
                );
                Ok(None)
            }
            chv_hypervisor_api::LiveComputeUpdateOutcome::Partial {
                confirmed_cpu_target,
                confirmed_memory_target,
                observed_cpus,
                observed_memory_bytes,
            } => {
                let mut confirmed = Vec::new();
                if confirmed_cpu_target.is_some() {
                    confirmed.push(cellhv_core_types::LiveComputeDimension::Cpu);
                }
                if confirmed_memory_target.is_some() {
                    confirmed.push(cellhv_core_types::LiveComputeDimension::Memory);
                }
                if confirmed.is_empty() {
                    return Err(RuntimeFailure::Internal);
                }
                if let Err(error) = append_runtime_live_compute_result(
                    &authority,
                    &operation_id,
                    LiveComputeResultPhase::Partial,
                    confirmed,
                    targets,
                    attempt,
                    Some(cellhv_core_types::LIVE_COMPUTE_UPDATE_PARTIAL),
                    Some(
                        "at least one live compute dimension was confirmed; retry the same operation to converge the remaining dimension",
                    ),
                )
                .await
                {
                    warn!(
                        error = ?error,
                        vm_id = vm_id.as_str(),
                        operation_id = op_id,
                        "live compute partial result marker could not be recorded; leaving operation for inspection"
                    );
                    return Err(RuntimeFailure::Ambiguous);
                }
                info!(
                    vm_id = vm_id.as_str(),
                    operation_id = op_id,
                    observed_cpus,
                    observed_memory_bytes,
                    "vm live compute update recorded truthful partial convergence"
                );
                Err(RuntimeFailure::LiveComputeUpdatePartial)
            }
            chv_hypervisor_api::LiveComputeUpdateOutcome::Ambiguous {
                dimension,
                error_code,
                reason,
            } => {
                if dimension.is_none() {
                    let safe_code = if !error_code.is_empty()
                        && error_code.len() <= 96
                        && error_code
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
                    {
                        error_code.as_str()
                    } else {
                        "LIVE_COMPUTE_OUTCOME_AMBIGUOUS"
                    };
                    if let Err(error) = append_runtime_live_compute_result(
                        &authority,
                        &operation_id,
                        LiveComputeResultPhase::Ambiguous,
                        Vec::new(),
                        targets,
                        attempt,
                        Some(safe_code),
                        Some("live compute outcome is ambiguous; inspect before retrying"),
                    )
                    .await
                    {
                        warn!(error = ?error, operation_id = op_id, "live compute ambiguous result marker could not be recorded");
                    }
                }
                warn!(
                    vm_id = vm_id.as_str(),
                    operation_id = op_id,
                    dimension = ?dimension,
                    "vm live compute update outcome is ambiguous; leaving operation for inspection"
                );
                let _ = reason;
                Err(RuntimeFailure::Ambiguous)
            }
        }
    }

    async fn update_vm(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        let MutationCommand::UpdateVm { definition } = Self::request_command(&operation.request)?
        else {
            return Err(RuntimeFailure::InvalidRequest);
        };
        let vm_id = definition.id.as_str();
        if !is_safe_resource_id(vm_id) {
            return Err(RuntimeFailure::InvalidRequest);
        }
        let journal_vm_id = operation
            .operation
            .require_vm_id()
            .map_err(|_| RuntimeFailure::InvalidRequest)?;
        if journal_vm_id != &definition.id {
            return Err(RuntimeFailure::InvalidRequest);
        }
        if operation.update_vm_effect
            == Some(cellhv_core_types::UpdateVmEffect::BalloonTargetChanged)
        {
            let balloon = definition.balloon.ok_or(RuntimeFailure::InvalidRequest)?;
            self.adapter
                .update_vm_balloon_target(vm_id, balloon.size_bytes, Some(op_id))
                .await
                .map_err(Self::map_update_err)?;
            info!(
                vm_id,
                operation_id = op_id,
                balloon_size_bytes = balloon.size_bytes,
                "vm balloon target update converged"
            );
            return Ok(None);
        }
        if operation.update_vm_effect
            == Some(cellhv_core_types::UpdateVmEffect::HugepagePolicyChanged)
        {
            let (memory_hugepages, memory_hugepage_size_bytes) = definition
                .hypervisor_tuning
                .as_ref()
                .map(|tuning| (tuning.memory_hugepages, tuning.memory_hugepage_size_bytes))
                .unwrap_or((None, None));
            self.adapter
                .update_vm_hugepage_policy(
                    vm_id,
                    memory_hugepages,
                    memory_hugepage_size_bytes,
                    Some(op_id),
                )
                .await
                .map_err(Self::map_update_err)?;
            info!(
                vm_id,
                operation_id = op_id,
                memory_hugepages = ?memory_hugepages,
                memory_hugepage_size_bytes = ?memory_hugepage_size_bytes,
                "vm hugepage policy update converged for next boot"
            );
            return Ok(None);
        }
        if operation.update_vm_effect == Some(cellhv_core_types::UpdateVmEffect::MetadataOnly) {
            match (operation.update_vm_platform_assigned, &definition.platform) {
                (Some(true), Some(platform)) => {
                    self.adapter
                        .update_vm_platform_identity(vm_id, platform, Some(op_id))
                        .await
                        .map_err(Self::map_update_err)?;
                    info!(
                        vm_id,
                        operation_id = op_id,
                        "metadata-only vm update converged persisted platform identity for next cold boot/respawn"
                    );
                }
                (Some(true), None) => {
                    warn!(
                        vm_id,
                        operation_id = op_id,
                        "metadata-only vm update claims platform assignment without a definition platform"
                    );
                    return Err(RuntimeFailure::InvalidRequest);
                }
                (Some(false), _) => {
                    info!(
                        vm_id,
                        operation_id = op_id,
                        "metadata-only vm update converged without VMM or adapter effect"
                    );
                }
                (None, Some(_)) => {
                    warn!(
                        vm_id,
                        operation_id = op_id,
                        "legacy metadata-only vm update cannot carry a platform identity assignment without durable classification"
                    );
                    return Err(RuntimeFailure::InvalidRequest);
                }
                (None, None) => {
                    info!(
                        vm_id,
                        operation_id = op_id,
                        "compute-unchanged vm update converged without VMM or adapter effect"
                    );
                }
            }
            return Ok(None);
        }
        let live_compute_intent = operation.update_vm_effect
            == Some(cellhv_core_types::UpdateVmEffect::ComputeChanged)
            && definition.compute.has_reservation()
            && matches!(
                definition.observed_power_state,
                ObservedPowerState::Running | ObservedPowerState::Paused
            );
        if live_compute_intent {
            return self
                .live_update_vm_compute(operation, op_id, &definition)
                .await;
        }
        let outcome = self
            .adapter
            .update_vm_compute_spec(
                vm_id,
                &definition.compute,
                definition.platform.as_ref(),
                Some(op_id),
            )
            .await
            .map_err(Self::map_update_err)?;
        info!(
            vm_id,
            operation_id = op_id,
            cpus = definition.compute.vcpus,
            memory_bytes = definition.compute.memory_bytes,
            outcome = ?outcome,
            "vm compute update converged"
        );
        Ok(None)
    }

    /// Execute a standalone data-volume snapshot delete.
    ///
    /// The caller has already journaled the operation and its durable volume
    /// kind was checked at CP accept time. The executor still re-checks the
    /// command/subject boundary and fences execution on this node's
    /// authoritative volume generation. Destructive work is limited to the
    /// named snapshot through stord; this path never closes the volume,
    /// releases its lease, destroys the carrier, or touches a live session.
    async fn delete_volume_snapshot(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        let MutationCommand::DeleteVolumeSnapshot {
            volume_id,
            snapshot_name,
            source_generation,
            expected_generation,
            backend_class,
            volume_spec_json,
            owner_id,
            volume_kind,
        } = Self::request_command(&operation.request)?
        else {
            return Err(RuntimeFailure::InvalidRequest);
        };
        let subject_volume = operation
            .operation
            .volume_id()
            .ok_or(RuntimeFailure::InvalidRequest)?;
        if subject_volume.as_str() != volume_id.as_str() {
            return Err(RuntimeFailure::InvalidRequest);
        }
        cellhv_core_types::require_safe_id(volume_id.as_str(), "volume_id")
            .map_err(|_| RuntimeFailure::InvalidRequest)?;
        cellhv_core_types::require_safe_id(&snapshot_name, "snapshot_name")
            .map_err(|_| RuntimeFailure::InvalidRequest)?;
        if snapshot_name.trim() != snapshot_name
            || snapshot_name.starts_with("snapshot_name=")
            || source_generation.get() == 0
            || expected_generation.get() == 0
            || owner_id.is_empty()
            || volume_kind != "data"
            || !matches!(backend_class.as_str(), "local" | "local-file" | "localdisk")
        {
            return Err(RuntimeFailure::InvalidRequest);
        }
        // G is the auto-reserved dispatch/journal generation. Keep it bound
        // to the operation row; E is the caller-observed precondition and is
        // deliberately compared to the node's observation instead.
        if operation
            .request_metadata
            .as_ref()
            .and_then(|metadata| metadata.legacy_generation)
            != Some(source_generation.get())
        {
            return Err(RuntimeFailure::InvalidRequest);
        }
        let spec: serde_json::Value = if volume_spec_json.is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_slice(&volume_spec_json).map_err(|_| RuntimeFailure::InvalidRequest)?
        };
        if spec.get("nfs").is_some()
            || spec
                .as_object()
                .is_some_and(|object| object.keys().any(|key| key == "nfs_mount_path"))
        {
            return Err(RuntimeFailure::InvalidRequest);
        }
        // The destructive precondition is the caller-observed volume
        // generation E. The dispatch generation G is internal reservation
        // bookkeeping and must never be compared to the node observation.
        match self
            .volume_generation
            .observed_generation(volume_id.as_str())
            .await
        {
            Some(observed) if observed > 0 && observed == expected_generation.get() => {}
            Some(observed) => {
                warn!(
                    volume_id = volume_id.as_str(),
                    expected_generation = expected_generation.get(),
                    observed_generation = observed,
                    operation_id = op_id,
                    "refusing snapshot delete: node generation does not match the caller-observed generation"
                );
                return Err(RuntimeFailure::VolumeGenerationMismatch);
            }
            None => {
                warn!(
                    volume_id = volume_id.as_str(),
                    expected_generation = expected_generation.get(),
                    operation_id = op_id,
                    "refusing snapshot delete: this node has no authoritative generation observation"
                );
                return Err(RuntimeFailure::VolumeGenerationMismatch);
            }
        }
        // Detachment means no attachment of ANY kind, not merely no running
        // VM: stopped-VM references, projected disks, unparseable fragments,
        // and cached handles all fail closed.
        if let Some(owner) = self.volume_in_use.any_attachment(volume_id.as_str()).await {
            warn!(
                volume_id = volume_id.as_str(),
                owner = %owner,
                operation_id = op_id,
                "refusing snapshot delete: durable attachment or cached handle evidence exists"
            );
            return Err(RuntimeFailure::VolumeInUse);
        }
        let in_memory_attachment = match self.side_effects.lock() {
            Ok(map) => map.iter().find_map(|(vm_id, effects)| {
                effects
                    .volumes
                    .iter()
                    .any(|(id, _, _)| id == volume_id.as_str())
                    .then(|| vm_id.clone())
            }),
            Err(_) => Some("<unknown>".to_string()),
        };
        if let Some(vm_id) = in_memory_attachment {
            warn!(
                volume_id = volume_id.as_str(),
                vm_id,
                operation_id = op_id,
                "refusing snapshot delete: an in-memory VM side-effect entry still owns the volume"
            );
            return Err(RuntimeFailure::VolumeInUse);
        }
        self.resources
            .delete_volume_snapshot(
                volume_id.as_str(),
                &snapshot_name,
                Some(op_id),
                Some(expected_generation.get()),
            )
            .await
            .map_err(Self::map_err)?;
        Ok(None)
    }

    /// Execute a detached standalone data-volume snapshot restore (row 3).
    ///
    /// The caller has already journaled the operation and its durable volume
    /// provenance was checked at CP accept time. The executor re-checks the
    /// command/subject boundary and fences execution on this node's
    /// authoritative volume generation. Only detached local raw `data`
    /// volumes with no attachments, cached handles, or lease evidence reach
    /// stord; restore never creates a session or VM-axis projection.
    async fn restore_volume(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        use chv_hypervisor_api::resources::{
            is_known_backend_class, normalize_declared_image_type,
        };
        let MutationCommand::RestoreVolume {
            volume_id,
            snapshot_name,
            source_generation,
            expected_generation,
            backend_class,
            volume_spec_json,
            owner_id,
            volume_kind,
        } = Self::request_command(&operation.request)?
        else {
            return Err(RuntimeFailure::InvalidRequest);
        };
        let subject_volume = operation
            .operation
            .volume_id()
            .ok_or(RuntimeFailure::InvalidRequest)?;
        if subject_volume.as_str() != volume_id.as_str() {
            return Err(RuntimeFailure::InvalidRequest);
        }
        if !chv_common::is_safe_id(volume_id.as_str())
            || !chv_common::is_safe_id(&snapshot_name)
            || !chv_common::is_safe_id(&owner_id)
        {
            return Err(RuntimeFailure::InvalidRequest);
        }
        if snapshot_name.len() > 255
            || snapshot_name.trim() != snapshot_name
            || snapshot_name.starts_with("snapshot_name=")
            || source_generation.get() == 0
            || expected_generation.get() == 0
            || i64::try_from(expected_generation.get()).is_err()
            || volume_kind != "data"
        {
            return Err(RuntimeFailure::InvalidRequest);
        }
        if !is_known_backend_class(&backend_class) {
            return Err(RuntimeFailure::InvalidRequest);
        }
        if backend_class != "local" {
            warn!(
                volume_id = volume_id.as_str(),
                backend_class = %backend_class,
                operation_id = op_id,
                "refusing core-managed volume restore: only backend class local is qualified"
            );
            return Err(RuntimeFailure::Unsupported);
        }
        // G is the auto-reserved dispatch/journal generation. Keep it bound
        // to the operation row; E is the caller-observed precondition and is
        // deliberately compared to the node's observation instead.
        if operation
            .request_metadata
            .as_ref()
            .and_then(|metadata| metadata.legacy_generation)
            != Some(source_generation.get())
        {
            return Err(RuntimeFailure::InvalidRequest);
        }
        let spec: serde_json::Value = if volume_spec_json.is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_slice(&volume_spec_json).map_err(|_| RuntimeFailure::InvalidRequest)?
        };
        let object = spec.as_object().ok_or(RuntimeFailure::InvalidRequest)?;
        for key in object.keys() {
            if key == "nfs"
                || key.contains("nfs")
                || matches!(key.as_str(), "mount_path" | "fsid" | "export_ref")
            {
                return Err(RuntimeFailure::InvalidRequest);
            }
            if !matches!(key.as_str(), "image_type" | "migratable") {
                return Err(RuntimeFailure::InvalidRequest);
            }
        }
        match object.get("image_type") {
            None | Some(serde_json::Value::Null) => {}
            Some(serde_json::Value::String(raw)) => {
                let normalized = normalize_declared_image_type(raw.trim())
                    .map_err(|_| RuntimeFailure::InvalidRequest)?;
                if normalized != "raw" {
                    return Err(RuntimeFailure::InvalidRequest);
                }
            }
            Some(_) => return Err(RuntimeFailure::InvalidRequest),
        }
        match object.get("migratable") {
            None | Some(serde_json::Value::Null) | Some(serde_json::Value::Bool(_)) => {}
            Some(_) => return Err(RuntimeFailure::InvalidRequest),
        }
        // The restore precondition is the caller-observed volume generation E.
        // The dispatch generation G is internal reservation bookkeeping and
        // must never be compared to the node observation.
        match self
            .volume_generation
            .observed_generation(volume_id.as_str())
            .await
        {
            Some(observed) if observed > 0 && observed == expected_generation.get() => {}
            Some(observed) => {
                warn!(
                    volume_id = volume_id.as_str(),
                    expected_generation = expected_generation.get(),
                    observed_generation = observed,
                    operation_id = op_id,
                    "refusing snapshot restore: node generation does not match the caller-observed generation"
                );
                return Err(RuntimeFailure::VolumeGenerationMismatch);
            }
            None => {
                warn!(
                    volume_id = volume_id.as_str(),
                    expected_generation = expected_generation.get(),
                    operation_id = op_id,
                    "refusing snapshot restore: this node has no authoritative generation observation"
                );
                return Err(RuntimeFailure::VolumeGenerationMismatch);
            }
        }
        // Detachment means no attachment of ANY kind, not merely no running
        // VM: stopped-VM references, projected disks, unparseable fragments,
        // and cached handles all fail closed.
        if let Some(owner) = self.volume_in_use.any_attachment(volume_id.as_str()).await {
            warn!(
                volume_id = volume_id.as_str(),
                owner = %owner,
                operation_id = op_id,
                "refusing snapshot restore: durable attachment or cached handle evidence exists"
            );
            return Err(RuntimeFailure::VolumeInUse);
        }
        let in_memory_attachment = match self.side_effects.lock() {
            Ok(map) => map.iter().find_map(|(vm_id, effects)| {
                effects
                    .volumes
                    .iter()
                    .any(|(id, _, _)| id == volume_id.as_str())
                    .then(|| vm_id.clone())
            }),
            Err(_) => Some("<unknown>".to_string()),
        };
        if let Some(vm_id) = in_memory_attachment {
            warn!(
                volume_id = volume_id.as_str(),
                vm_id,
                operation_id = op_id,
                "refusing snapshot restore: an in-memory VM side-effect entry still owns the volume"
            );
            return Err(RuntimeFailure::VolumeInUse);
        }
        self.resources
            .restore_volume_snapshot(
                volume_id.as_str(),
                &snapshot_name,
                Some(op_id),
                Some(expected_generation.get()),
            )
            .await
            .map_err(Self::map_err)?;
        Ok(None)
    }

    /// Execute a VM snapshot (E04).
    ///
    /// A running guest is paused first so the hypervisor snapshot is
    /// crash-consistent, then resumed whether the snapshot succeeded or
    /// failed (a failed snapshot must never leave the guest paused). A
    /// non-running guest is snapshotted directly; a backend that cannot
    /// snapshot it fails closed (typed error, never a false success).
    async fn snapshot_vm(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        if operation.operation.kind != OperationKind::SnapshotVm {
            return Err(RuntimeFailure::InvalidRequest);
        }
        let MutationCommand::SnapshotVm {
            vm_id,
            snapshot_name,
        } = Self::request_command(&operation.request)?
        else {
            return Err(RuntimeFailure::InvalidRequest);
        };
        let journal_vm_id = operation
            .operation
            .require_vm_id()
            .map_err(|_| RuntimeFailure::InvalidRequest)?;
        if journal_vm_id != &vm_id {
            return Err(RuntimeFailure::InvalidRequest);
        }
        if !is_safe_resource_id(vm_id.as_str()) {
            return Err(RuntimeFailure::InvalidRequest);
        }
        // Prove the guest exists with a read-only preflight before a valid
        // destination creates runtime/snapshot directories, so an unknown
        // guest refusal leaves the runtime tree untouched. The authoritative
        // state read still happens inside the adapter's single-flight
        // lifecycle lock below.
        self.adapter
            .vm_info(vm_id.as_str())
            .await
            .map_err(Self::map_err)?;
        // M9: the legacy RPC calls this a "destination" and historically
        // accepted a path straight into `file://{destination}`. Confine it to
        // this VM's snapshot root before any hypervisor effect: structural
        // validation runs before directory creation, traversal is no-follow,
        // and the destination leaf is created atomically with mkdirat and
        // reopened O_DIRECTORY|O_NOFOLLOW, so a pre-existing or concurrently
        // planted leaf (including a symlink) is refused rather than reused.
        // Cloud Hypervisor then writes into the already-created confined leaf.
        let destination = restore_marker::resolve_new_snapshot_destination(
            &self.runtime_dir,
            vm_id.as_str(),
            &snapshot_name,
        )
        .map_err(|error| {
            warn!(
                vm_id = vm_id.as_str(),
                operation_id = op_id,
                error = %error,
                "vm snapshot destination refused"
            );
            match error {
                SnapshotDestinationError::Invalid(_) => RuntimeFailure::InvalidRequest,
                SnapshotDestinationError::Io(_) => RuntimeFailure::Internal,
            }
        })?;
        let destination = destination
            .to_str()
            .ok_or(RuntimeFailure::InvalidRequest)?
            .to_string();
        let gate = SnapshotFenceGate {
            lease_fence: self.lease_fence.as_deref(),
        };
        match self
            .adapter
            .snapshot_vm_lifecycle(vm_id.as_str(), &destination, op_id, &gate)
            .await
        {
            Ok(()) => {
                self.refresh_observed_power_state(vm_id.as_str()).await;
                Ok(None)
            }
            Err(SnapshotVmFailure::Inspect(error)) => {
                self.refresh_observed_power_state(vm_id.as_str()).await;
                if !Self::snapshot_error_is_ambiguous(&error) {
                    self.cleanup_empty_snapshot_destination_after_failure(
                        vm_id.as_str(),
                        op_id,
                        &snapshot_name,
                    );
                }
                Err(Self::map_err(error))
            }
            Err(SnapshotVmFailure::Pause(error)) => {
                self.refresh_observed_power_state(vm_id.as_str()).await;
                if !Self::snapshot_error_is_ambiguous(&error) {
                    self.cleanup_empty_snapshot_destination_after_failure(
                        vm_id.as_str(),
                        op_id,
                        &snapshot_name,
                    );
                }
                Err(Self::map_snapshot_lifecycle_err(error))
            }
            Err(SnapshotVmFailure::Snapshot(error)) => {
                self.refresh_observed_power_state(vm_id.as_str()).await;
                if !Self::snapshot_error_is_ambiguous(&error) {
                    self.cleanup_empty_snapshot_destination_after_failure(
                        vm_id.as_str(),
                        op_id,
                        &snapshot_name,
                    );
                }
                Err(Self::map_snapshot_lifecycle_err(error))
            }
            Err(SnapshotVmFailure::Resume(error)) => {
                // The guest was paused and the snapshot may have succeeded,
                // but it could not be proven running again. Never
                // terminalize as definite failure and never blind-retry:
                // surface ambiguity for inspection.
                warn!(
                    vm_id = vm_id.as_str(),
                    operation_id = op_id,
                    error = ?error,
                    "vm snapshot resume failed; the guest may remain paused"
                );
                self.refresh_observed_power_state(vm_id.as_str()).await;
                Err(RuntimeFailure::Ambiguous)
            }
            Err(SnapshotVmFailure::SnapshotAndResume { snapshot, resume }) => {
                warn!(
                    vm_id = vm_id.as_str(),
                    operation_id = op_id,
                    error = ?snapshot,
                    resume_error = ?resume,
                    "vm snapshot and resume both failed; the guest may remain paused"
                );
                self.refresh_observed_power_state(vm_id.as_str()).await;
                Err(RuntimeFailure::Ambiguous)
            }
            Err(SnapshotVmFailure::ResumeRefused {
                reason,
                snapshot_error,
            }) => {
                // A fence refusal skips the internal resume and leaves the
                // guest paused. If the snapshot request itself was
                // indeterminate (post-send OutcomeUnknown/Timeout), preserve
                // that ambiguity: the artifact may be partial or committed, so
                // a definite Conflict/Failed would be wrong.
                self.refresh_observed_power_state(vm_id.as_str()).await;
                if snapshot_error
                    .as_ref()
                    .is_some_and(Self::snapshot_error_is_ambiguous)
                {
                    warn!(
                        vm_id = vm_id.as_str(),
                        operation_id = op_id,
                        reason = %reason,
                        snapshot_error = ?snapshot_error,
                        "vm snapshot outcome ambiguous and internal resume refused by lease fence; leaving guest paused for inspection"
                    );
                    Err(RuntimeFailure::Ambiguous)
                } else {
                    if snapshot_error.is_some() {
                        // The snapshot itself was a definite failure before
                        // the fence refused resume; only an empty leaf may be
                        // reclaimed. A successful snapshot (None) keeps its
                        // artifacts.
                        self.cleanup_empty_snapshot_destination_after_failure(
                            vm_id.as_str(),
                            op_id,
                            &snapshot_name,
                        );
                    }
                    warn!(
                        vm_id = vm_id.as_str(),
                        operation_id = op_id,
                        reason = %reason,
                        "vm snapshot internal resume refused by lease fence; leaving guest paused"
                    );
                    Err(RuntimeFailure::Conflict)
                }
            }
        }
    }

    /// Corroborate `adapter.vm_info` with the runtime-dir `/proc` liveness
    /// probe so an adapter error can never be mistaken for a proven-dead VMM.
    async fn probe_marker_vm_liveness(&self, vm_id: &str, vm_dir: &Path) -> CoreMarkerVmProbe {
        match self.adapter.vm_info(vm_id).await {
            Ok(info) => CoreMarkerVmProbe::Live { state: info.state },
            Err(error) => {
                let adapter_error_was_not_found = matches!(error, ChvError::NotFound { .. });
                match crate::process::probe_vm_runtime_liveness(vm_dir) {
                    crate::process::VmRuntimeLiveness::None => CoreMarkerVmProbe::ProvenDead,
                    crate::process::VmRuntimeLiveness::Found(pid) => {
                        CoreMarkerVmProbe::LiveWithoutInfo { pid }
                    }
                    crate::process::VmRuntimeLiveness::Unreadable(reason) => {
                        CoreMarkerVmProbe::Unknown {
                            // Preserve the adapter's own error mapping when the
                            // original vm_info failure was not NotFound.
                            error: if adapter_error_was_not_found {
                                None
                            } else {
                                Some(error)
                            },
                            reason,
                        }
                    }
                }
            }
        }
    }

    fn marker_probe_unknown_failure(
        error: Option<ChvError>,
        vm_id: &str,
        phase: &str,
        reason: &str,
    ) -> RuntimeFailure {
        if let Some(error) = error {
            return Self::map_err(error);
        }
        warn!(
            vm_id = vm_id,
            phase = phase,
            reason = reason,
            "refusing snapshot restore retry: VMM liveness could not be proven"
        );
        RuntimeFailure::Internal
    }

    /// #1204 B4.1: require the persisted payload's compute reservation to
    /// equal the durable Core definition exactly before any restore marker
    /// write or hypervisor effect. Authority-less in-process executor tests
    /// remain unchanged; production Core-managed runtimes bind the authority.
    async fn validate_restore_compute_reservation_against_durable_definition(
        &self,
        vm_id: &VmId,
        persisted: &serde_json::Value,
        op_id: &str,
    ) -> Result<(), RuntimeFailure> {
        let Some(authority) = self.bound_migration_authority() else {
            return Ok(());
        };
        let definition = match authority.vm(vm_id.clone()).await {
            Ok(definition) => definition,
            Err(error) => {
                warn!(
                    vm_id = vm_id.as_str(),
                    operation_id = op_id,
                    error = %error,
                    "refusing snapshot restore: durable VM definition is unavailable"
                );
                return Err(RuntimeFailure::InvalidRequest);
            }
        };
        restore_marker::validate_persisted_compute_reservation_matches_definition(
            persisted,
            &definition.compute,
        )
        .map_err(|reason| {
            warn!(
                vm_id = vm_id.as_str(),
                operation_id = op_id,
                reason = %reason,
                "refusing snapshot restore: persisted compute reservation does not match durable definition"
            );
            RuntimeFailure::InvalidRequest
        })
    }

    /// Execute a Core-managed VM snapshot restore (Row 4).
    ///
    /// The snapshot artifacts are validated read-only under the VM's confined
    /// snapshot root and cross-checked against the authorized persisted
    /// `vm-config.json` BEFORE any marker write or hypervisor effect. A durable
    /// restore marker makes retries explicit:
    /// - `restore_intent` dead -> re-run the fresh restore from the marker path;
    /// - `restored_paused` live paused + matching path -> idempotent success;
    /// - mismatch, wrong state, malformed, or a dead `resuming` marker fail
    ///   closed.
    ///
    /// Failure leaves `restore_intent` recorded (fail-closed, retryable); this
    /// path never calls `/vm.create` or cold-boots.
    async fn restore_snapshot(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        let MutationCommand::RestoreSnapshot {
            vm_id,
            snapshot_path,
            expected_generation: _,
            restore_options,
        } = Self::request_command(&operation.request)?
        else {
            return Err(RuntimeFailure::InvalidRequest);
        };
        restore_options
            .validate()
            .map_err(|_| RuntimeFailure::InvalidRequest)?;
        let journal_vm_id = operation
            .operation
            .require_vm_id()
            .map_err(|_| RuntimeFailure::InvalidRequest)?;
        if journal_vm_id != &vm_id {
            return Err(RuntimeFailure::InvalidRequest);
        }
        if !is_safe_resource_id(vm_id.as_str()) {
            return Err(RuntimeFailure::InvalidRequest);
        }
        let vm_dir = vm_runtime_dir(&self.runtime_dir, vm_id.as_str());
        // Validate any existing marker before snapshot artifact or persisted
        // config validation: malformed, mismatched, or resuming markers must
        // not be masked by artifact/config errors (mirrors adapter ordering).
        let marker = restore_marker::read_marker(&vm_dir).map_err(Self::map_marker_error)?;
        if let Some(marker) = &marker {
            if marker.restore_options != restore_options {
                warn!(
                    vm_id = vm_id.as_str(),
                    operation_id = op_id,
                    "refusing snapshot restore retry: restore options differ from the existing restore marker"
                );
                return Err(RuntimeFailure::Conflict);
            }
            Self::validate_restore_pin_for_marker(&vm_dir, marker)?;
            if marker.phase == RestorePhase::Resuming {
                match self.probe_marker_vm_liveness(vm_id.as_str(), &vm_dir).await {
                    CoreMarkerVmProbe::Live { state } => {
                        warn!(
                            vm_id = vm_id.as_str(),
                            operation_id = op_id,
                            state = %state,
                            "refusing snapshot restore retry: restore is in the resuming phase"
                        );
                        return Err(RuntimeFailure::Conflict);
                    }
                    CoreMarkerVmProbe::LiveWithoutInfo { pid } => {
                        warn!(
                            vm_id = vm_id.as_str(),
                            operation_id = op_id,
                            pid,
                            "refusing snapshot restore retry: resuming marker has a live VMM without vm.info"
                        );
                        return Err(RuntimeFailure::Conflict);
                    }
                    CoreMarkerVmProbe::ProvenDead => {
                        warn!(
                            vm_id = vm_id.as_str(),
                            operation_id = op_id,
                            "refusing snapshot restore retry: resuming marker is dead (fail closed)"
                        );
                        return Err(RuntimeFailure::Conflict);
                    }
                    CoreMarkerVmProbe::Unknown { error, reason } => {
                        warn!(
                            vm_id = vm_id.as_str(),
                            operation_id = op_id,
                            reason = %reason,
                            "resuming retry: VM liveness probe is unknown; failing closed"
                        );
                        return Err(Self::marker_probe_unknown_failure(
                            error,
                            vm_id.as_str(),
                            "resuming",
                            &reason,
                        ));
                    }
                }
            }
        }
        let canonical_path = restore_marker::resolve_confined_snapshot_path(
            &self.runtime_dir,
            vm_id.as_str(),
            &snapshot_path,
        )
        .map_err(|reason| {
            warn!(
                vm_id = vm_id.as_str(),
                operation_id = op_id,
                reason = %reason,
                "refusing snapshot restore: invalid or unconfined snapshot path"
            );
            RuntimeFailure::InvalidRequest
        })?;
        let canonical_path = canonical_path
            .to_str()
            .ok_or(RuntimeFailure::InvalidRequest)?
            .to_string();
        if let Some(marker) = &marker {
            if marker.snapshot_path != canonical_path {
                warn!(
                    vm_id = vm_id.as_str(),
                    operation_id = op_id,
                    marker_path = %marker.snapshot_path,
                    requested_path = %canonical_path,
                    "refusing snapshot restore: restore marker records a different snapshot path"
                );
                return Err(RuntimeFailure::Conflict);
            }
        }
        let persisted = restore_marker::read_vm_config_json(&vm_dir).map_err(|reason| {
            warn!(
                vm_id = vm_id.as_str(),
                operation_id = op_id,
                reason = %reason,
                "refusing snapshot restore: persisted vm config is unavailable or invalid"
            );
            RuntimeFailure::InvalidRequest
        })?;
        self.validate_restore_compute_reservation_against_durable_definition(
            &vm_id, &persisted, op_id,
        )
        .await?;
        let inspected = restore_marker::inspect_confined_snapshot(
            &self.runtime_dir,
            vm_id.as_str(),
            &snapshot_path,
        )
        .map_err(|reason| {
            warn!(
                vm_id = vm_id.as_str(),
                operation_id = op_id,
                reason = %reason,
                "refusing snapshot restore: invalid or unconfined snapshot artifacts"
            );
            RuntimeFailure::InvalidRequest
        })?;
        if inspected.canonical_path.to_str() != Some(canonical_path.as_str()) {
            warn!(
                vm_id = vm_id.as_str(),
                operation_id = op_id,
                "refusing snapshot restore: canonical snapshot path changed during validation"
            );
            return Err(RuntimeFailure::InvalidRequest);
        }
        crate::vm_boot_identity::validate_restore_boot_contract(
            &vm_dir,
            &inspected.config,
            &persisted,
        )
        .map_err(|error| {
            warn!(
                vm_id = vm_id.as_str(),
                operation_id = op_id,
                reason = %error,
                "refusing snapshot restore: snapshot config does not match the authorized VM config or durable boot identity"
            );
            match error {
                ChvError::Precondition { code, .. } => {
                    Self::boot_artifact_failure_for_code(&code)
                        .unwrap_or(RuntimeFailure::InvalidRequest)
                }
                _ => RuntimeFailure::InvalidRequest,
            }
        })?;
        match marker {
            None => {
                // A marker-less restore always materializes a fresh VMM (the
                // adapter refuses if a live VMM already exists), so it must
                // require fresh free pages regardless of a durable observed
                // Running/Paused row.
                let _hugepage_materialization_guard = self
                    .begin_hugepage_materialization(
                        vm_id.as_str(),
                        OperationKind::RestoreSnapshot,
                        HugePageMaterializationEvidence::RequiresFreePages,
                    )
                    .await
                    .map_err(MaterializationRevalidationError::into_failure)?;
                Self::write_restore_marker_file(
                    &vm_dir,
                    RestorePhase::RestoreIntent,
                    &canonical_path,
                    restore_options,
                )?;
                self.complete_fresh_snapshot_restore(
                    vm_id.as_str(),
                    &canonical_path,
                    &vm_dir,
                    restore_options,
                    op_id,
                )
                .await?;
                Ok(None)
            }
            Some(marker) => {
                match marker.phase {
                    RestorePhase::RestoreIntent => {
                        match self.probe_marker_vm_liveness(vm_id.as_str(), &vm_dir).await {
                            CoreMarkerVmProbe::Live { state } => {
                                // Any live/known VM runtime entry during the
                                // pre-spawn intent phase is unexpected; fail
                                // closed rather than re-restoring over it.
                                warn!(
                                    vm_id = vm_id.as_str(),
                                    operation_id = op_id,
                                    state = %state,
                                    "refusing snapshot restore retry: restore_intent marker has an existing VMM"
                                );
                                return Err(RuntimeFailure::Conflict);
                            }
                            CoreMarkerVmProbe::LiveWithoutInfo { pid } => {
                                warn!(
                                    vm_id = vm_id.as_str(),
                                    operation_id = op_id,
                                    pid,
                                    "refusing snapshot restore retry: restore_intent marker has a live VMM without vm.info"
                                );
                                return Err(RuntimeFailure::Conflict);
                            }
                            CoreMarkerVmProbe::ProvenDead => {
                                debug!(
                                    vm_id = vm_id.as_str(),
                                    operation_id = op_id,
                                    "restore_intent retry: no live VMM, re-restoring"
                                );
                            }
                            CoreMarkerVmProbe::Unknown { error, reason } => {
                                // The liveness probe itself failed; fail
                                // closed instead of guessing whether a VMM
                                // is still present.
                                warn!(
                                    vm_id = vm_id.as_str(),
                                    operation_id = op_id,
                                    reason = %reason,
                                    "restore_intent retry: VM liveness probe is unknown; failing closed"
                                );
                                return Err(Self::marker_probe_unknown_failure(
                                    error,
                                    vm_id.as_str(),
                                    "restore_intent",
                                    &reason,
                                ));
                            }
                        }
                        let _hugepage_materialization_guard = self
                            .begin_hugepage_materialization(
                                vm_id.as_str(),
                                OperationKind::RestoreSnapshot,
                                HugePageMaterializationEvidence::RequiresFreePages,
                            )
                            .await
                            .map_err(MaterializationRevalidationError::into_failure)?;
                        self.complete_fresh_snapshot_restore(
                            vm_id.as_str(),
                            &canonical_path,
                            &vm_dir,
                            restore_options,
                            op_id,
                        )
                        .await?;
                        Ok(None)
                    }
                    RestorePhase::RestoredPaused => {
                        match self.probe_marker_vm_liveness(vm_id.as_str(), &vm_dir).await {
                            CoreMarkerVmProbe::Live { state }
                                if state.eq_ignore_ascii_case("paused") =>
                            {
                                info!(
                                    vm_id = vm_id.as_str(),
                                    operation_id = op_id,
                                    "snapshot restore is already complete: restored VM is paused"
                                );
                                self.persist_observed_power_state(
                                    vm_id.as_str(),
                                    ObservedPowerState::Paused,
                                )
                                .await;
                                Ok(None)
                            }
                            CoreMarkerVmProbe::Live { state } => {
                                warn!(
                                    vm_id = vm_id.as_str(),
                                    operation_id = op_id,
                                    state = %state,
                                    "refusing snapshot restore retry: restored_paused marker but VM state is not Paused"
                                );
                                Err(RuntimeFailure::Conflict)
                            }
                            CoreMarkerVmProbe::LiveWithoutInfo { pid } => {
                                warn!(
                                    vm_id = vm_id.as_str(),
                                    operation_id = op_id,
                                    pid,
                                    "refusing snapshot restore retry: restored_paused marker has a live VMM without vm.info"
                                );
                                Err(RuntimeFailure::Conflict)
                            }
                            CoreMarkerVmProbe::ProvenDead => {
                                debug!(
                                    vm_id = vm_id.as_str(),
                                    operation_id = op_id,
                                    "restored_paused retry: no live VMM, revalidating and re-restoring"
                                );
                                let _hugepage_materialization_guard = self
                                    .begin_hugepage_materialization(
                                        vm_id.as_str(),
                                        OperationKind::RestoreSnapshot,
                                        HugePageMaterializationEvidence::RequiresFreePages,
                                    )
                                    .await
                                    .map_err(MaterializationRevalidationError::into_failure)?;
                                self.complete_fresh_snapshot_restore(
                                    vm_id.as_str(),
                                    &canonical_path,
                                    &vm_dir,
                                    restore_options,
                                    op_id,
                                )
                                .await?;
                                Ok(None)
                            }
                            CoreMarkerVmProbe::Unknown { error, reason } => {
                                warn!(
                                    vm_id = vm_id.as_str(),
                                    operation_id = op_id,
                                    reason = %reason,
                                    "restored_paused retry: VM liveness probe is unknown; failing closed"
                                );
                                Err(Self::marker_probe_unknown_failure(
                                    error,
                                    vm_id.as_str(),
                                    "restored_paused",
                                    &reason,
                                ))
                            }
                        }
                    }
                    RestorePhase::Resuming => {
                        // Resuming markers are rejected before path/config/
                        // artifact validation; retain a fail-closed arm.
                        warn!(
                            vm_id = vm_id.as_str(),
                            operation_id = op_id,
                            "refusing snapshot restore retry: restore is in the resuming phase"
                        );
                        Err(RuntimeFailure::Conflict)
                    }
                }
            }
        }
    }

    async fn complete_fresh_snapshot_restore(
        &self,
        vm_id: &str,
        canonical_path: &str,
        vm_dir: &Path,
        restore_options: chv_common::restore_options::RestoreOptions,
        op_id: &str,
    ) -> Result<(), RuntimeFailure> {
        self.adapter
            .restore_snapshot_fresh_with_options(
                vm_id,
                canonical_path,
                &restore_options,
                Some(op_id),
            )
            .await
            .map_err(Self::map_err)?;
        // The adapter owns the durable transition to restored_paused after it
        // verifies the paused VMM state. Verify that contract rather than
        // writing a duplicate marker from the Core runtime.
        match restore_marker::read_marker(vm_dir).map_err(Self::map_marker_error)? {
            Some(marker)
                if marker.phase == RestorePhase::RestoredPaused
                    && marker.snapshot_path == canonical_path
                    && marker.restore_options == restore_options => {}
            Some(marker) => {
                warn!(
                    vm_id = vm_id,
                    operation_id = op_id,
                    phase = ?marker.phase,
                    "fresh restore returned success but restore marker does not match restored_paused"
                );
                return Err(RuntimeFailure::Conflict);
            }
            None => {
                warn!(
                    vm_id = vm_id,
                    operation_id = op_id,
                    "fresh restore returned success but restore marker is missing"
                );
                return Err(RuntimeFailure::Conflict);
            }
        }
        self.persist_observed_power_state(vm_id, ObservedPowerState::Paused)
            .await;
        info!(
            vm_id = vm_id,
            operation_id = op_id,
            snapshot = canonical_path,
            "snapshot restore completed (adapter recorded restored_paused marker)"
        );
        Ok(())
    }
}

/// Destination standby resources to unwind with checked evidence.
struct DestinationCleanupTarget<'a> {
    vm_id: &'a str,
    vm_dir: &'a Path,
    nics: &'a [VmNicAttachmentRef],
    volumes: &'a [(String, String, bool)],
    op_id: &'a str,
    adapter_created: bool,
    migration_tls_dir: Option<&'a Path>,
}

/// ADR-056 destination TLS snapshot ownership decision handed to the spawned
/// receive worker. `Undecided` when the sender disappears (or when a
/// post-send failure returns early) fails closed to retention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DestinationTlsCleanupPolicy {
    Undecided,
    CleanOnReturn,
    /// Clean the snapshot after the receive worker returns only when the
    /// worker observed the destination-only classified TLS handshake failure
    /// (ADR-056 §6). Every generic post-receive-start error/unknown retains
    /// the snapshot for inspection.
    CleanOnTlsHandshakeFailure,
    Retain,
}

/// Error summary reported by the destination receive worker as soon as the CH
/// call returns so pre-readiness failures do not wait out the receiver-ready
/// timeout. The worker still owns the original result and TLS snapshot cleanup
/// policy decision.
#[derive(Debug)]
enum DestinationReceiveEarlyFailure {
    Precondition { code: String, reason: String },
    Other { reason: String },
}

/// Outcome of waiting for the destination receiver to become ready before any
/// durable `receiver_ready_at`/`receive_started_at` marker exists.
enum DestinationReadyOutcome {
    Ready(Result<(), ChvError>),
    EarlyFailure(DestinationReceiveEarlyFailure),
}

/// Durable pre-send destination transition that must be committed before any
/// destructive cleanup or cancellation consumption.
enum DestinationPreSendTransition<'a> {
    Refuse {
        code: &'a str,
        reason: String,
        failure: RuntimeFailure,
    },
    Rollback {
        reason: &'a str,
        failure: RuntimeFailure,
    },
}

/// Parsed and authority-verified migration command plus its durable record.
struct CoreMigrationRequest {
    migration_id: MigrationId,
    vm_id: VmId,
    receiver_url: String,
    record: MigrationRecord,
    destination_vm_definition: Option<VmDefinition>,
    send_options: chv_common::migration_tuning::MigrationSendOptions,
    stream_security: i32,
    migration_tls_ca_sha256: String,
}

/// Failure while loading destination staging provenance: either the authority
/// read itself failed (pre-send authority ambiguity) or the durable provenance
/// was missing/inconsistent with the accepted request and live VM definition.
enum DestinationStagingError {
    Authority(AuthorityActorError),
    Invalid(ChvError),
}

/// Outcome of destination activation re-verification during forward
/// completion. A pending cancellation/authority failure has already parked
/// durable `NeedsAttention` (via the shared post-cutover cancellation poll), so
/// the caller returns that failure directly instead of re-parking it.
enum ForwardCompletionVerificationError {
    Cancellation(RuntimeFailure),
    Failed(String),
}

impl CloudHypervisorCoreRuntime {
    fn require_migration_authority(&self) -> Result<AuthorityHandle, RuntimeFailure> {
        self.bound_migration_authority().ok_or_else(|| {
            warn!(
                marker = "MIGRATION_PRECONDITION_FAILED",
                "migration operation refused: no durable Core authority is bound to the runtime"
            );
            RuntimeFailure::MigrationPreconditionFailed
        })
    }

    /// Bounded ADR-056 TLS log fields for a migration error (static tokens
    /// only; never certificate/PEM content).
    fn migration_tls_log_fields(error: &ChvError) -> (&'static str, &str) {
        match error {
            ChvError::Precondition { code, reason } => {
                chv_common::migration_tls::migration_tls_log_fields(code, reason)
                    .unwrap_or(("-", "-"))
            }
            ChvError::MigrationTlsHandshakeFailed { classification, .. } => {
                ("tls_handshake", classification.as_str())
            }
            _ => ("-", "-"),
        }
    }

    /// Map a deterministic pre-send failure. Timeouts/unknown replies before
    /// any transfer is authorized are still a provably pre-send refusal, not
    /// a retryable generic internal failure.
    fn map_migration_pre_send_err(error: ChvError) -> RuntimeFailure {
        match error {
            ChvError::Timeout { .. } | ChvError::OutcomeUnknown { .. } => {
                warn!(
                    error = ?error,
                    "pre-send migration step was ambiguous; rolling back before any send"
                );
                RuntimeFailure::MigrationPreconditionFailed
            }
            // A pre-send migration conflict is the destination stale tap/VM
            // definition conflict (contract §5.1), not a generic operation
            // conflict. The source preflight never produces this class.
            ChvError::AlreadyExists { .. } | ChvError::Conflict { .. } => {
                warn!(
                    error = ?error,
                    "pre-send migration hit a destination/local conflict; refusing as MIGRATION_DEST_CONFLICT"
                );
                RuntimeFailure::MigrationDestConflict
            }
            ChvError::Precondition { code, reason } => Self::hugepage_failure_for_code(
                &code, reason,
            )
            .or_else(|| Self::migration_failure_for_code(&code))
            .or_else(|| Self::boot_artifact_failure_for_code(&code))
            .unwrap_or_else(|| {
                warn!(
                    code = %code,
                    "unknown migration precondition code; refusing as MIGRATION_PRECONDITION_FAILED"
                );
                RuntimeFailure::MigrationPreconditionFailed
            }),
            other => Self::map_err(other),
        }
    }

    fn migration_error_record(error: &ChvError) -> (String, String) {
        (
            Self::migration_error_code(error).to_string(),
            error.to_string(),
        )
    }

    fn migration_error_code(error: &ChvError) -> &'static str {
        match error {
            ChvError::Precondition { code, .. } => Self::migration_failure_for_code(code)
                .or_else(|| Self::boot_artifact_failure_for_code(code))
                .map_or("MIGRATION_PRECONDITION_FAILED", |failure| failure.code()),
            ChvError::MigrationSourceResumed { .. } => {
                RuntimeFailure::MigrationSourceResumed.code()
            }
            ChvError::MigrationTimeoutCanceled { .. } => {
                RuntimeFailure::MigrationTimeoutCanceled.code()
            }
            ChvError::MigrationTlsHandshakeFailed { .. } => {
                RuntimeFailure::MigrationCutoverUnknown.code()
            }
            ChvError::Timeout { .. } | ChvError::OutcomeUnknown { .. } => {
                RuntimeFailure::MigrationPreconditionFailed.code()
            }
            ChvError::InvalidArgument { .. } | ChvError::BadRequest { .. } => {
                RuntimeFailure::InvalidRequest.code()
            }
            ChvError::NotFound { .. } => RuntimeFailure::NotFound.code(),
            ChvError::AlreadyExists { .. } | ChvError::Conflict { .. } => {
                RuntimeFailure::MigrationDestConflict.code()
            }
            ChvError::Unimplemented { .. } | ChvError::FeatureDisabled { .. } => {
                RuntimeFailure::Unsupported.code()
            }
            ChvError::ResourceExhausted { .. } | ChvError::QuotaExceeded { .. } => {
                RuntimeFailure::ResourceExhausted.code()
            }
            ChvError::BackendUnavailable { .. } | ChvError::NetworkUnavailable { .. } => {
                RuntimeFailure::RuntimeUnavailable.code()
            }
            _ => RuntimeFailure::Internal.code(),
        }
    }

    /// Re-validate the live-migration storage rules against fresh local Core
    /// desired state using the one shared validator (also used by acceptance).
    fn validate_migration_definition(&self, definition: &VmDefinition) -> Result<(), ChvError> {
        cellhv_core_types::validate_migration_definition(definition, &self.default_backend_class)
    }

    /// Load and verify the durable P7-5 destination staging provenance accepted
    /// atomically with the migration operation. The returned definition is the
    /// only source of truth for standby VMM creation, storage/NIC setup, and
    /// activation verification on the destination lane; any missing,
    /// mismatched, or mutated provenance fails closed as a precondition.
    async fn verify_staged_destination_definition(
        &self,
        authority: &AuthorityHandle,
        migration_id: &MigrationId,
        vm_id: &VmId,
        operation_id: &cellhv_core_types::OperationId,
        request_definition: &VmDefinition,
        live_definition: &VmDefinition,
    ) -> Result<VmDefinition, DestinationStagingError> {
        let staging = authority
            .migration_destination_staging(migration_id.clone(), vm_id.clone())
            .await
            .map_err(DestinationStagingError::Authority)?;
        let invalid = |reason: String| {
            DestinationStagingError::Invalid(Self::migration_precondition(
                "MIGRATION_DEST_CONFLICT",
                reason,
            ))
        };
        let Some(staging) = staging else {
            return Err(invalid(format!(
                "destination migration {migration_id} has no staged definition provenance"
            )));
        };
        if staging.migration_id != *migration_id
            || staging.vm_id != *vm_id
            || staging.operation_id != *operation_id
        {
            return Err(invalid(format!(
                "destination staging provenance for {migration_id} does not bind to the accepted migration operation"
            )));
        }
        if staging.state != "staged"
            || staging.cleaned_vm_version.is_some()
            || staging.activated_vm_version.is_some()
            || staging.cleaned_at.is_some()
            || staging.activated_at.is_some()
        {
            return Err(invalid(format!(
                "destination staging provenance for {migration_id} is not in the activatable staged state"
            )));
        }
        let staged: VmDefinition =
            serde_json::from_str(&staging.definition_json).map_err(|error| {
                DestinationStagingError::Invalid(ChvError::Internal {
                    reason: format!(
                        "destination staging definition for {migration_id} is invalid: {error}"
                    ),
                })
            })?;
        if staged.id != *vm_id
            || staged.resource_version != staging.staged_vm_version
            || staged.requested_power_state != RequestedPowerState::Stopped
            || staged.observed_power_state != ObservedPowerState::Unknown
        {
            return Err(invalid(format!(
                "destination staging definition for {migration_id} is not canonical"
            )));
        }
        let fingerprint = canonical_request_fingerprint(
            &serde_json::to_value(&staged).map_err(|error| {
                DestinationStagingError::Invalid(ChvError::Internal {
                    reason: format!(
                        "destination staging definition for {migration_id} could not be encoded: {error}"
                    ),
                })
            })?,
        )
        .map_err(|error| {
            DestinationStagingError::Invalid(ChvError::Internal {
                reason: format!(
                    "destination staging definition for {migration_id} could not be fingerprinted: {error}"
                ),
            })
        })?;
        if fingerprint != staging.definition_fingerprint {
            return Err(invalid(format!(
                "destination staging definition fingerprint mismatch for {migration_id}"
            )));
        }
        if request_definition.id != *vm_id {
            return Err(invalid(format!(
                "destination request definition vm id differs from migration vm {vm_id}"
            )));
        }
        let mut normalized_request = request_definition.clone();
        normalized_request.resource_version = staged.resource_version;
        normalized_request.requested_power_state = RequestedPowerState::Stopped;
        normalized_request.observed_power_state = ObservedPowerState::Unknown;
        if normalized_request != staged {
            return Err(invalid(format!(
                "destination staging definition for {migration_id} differs from the accepted migration request"
            )));
        }
        if live_definition.id != *vm_id
            || live_definition.resource_version != staging.staged_vm_version
        {
            return Err(invalid(format!(
                "staged destination VM {vm_id} version/identity disagrees with its durable staging provenance"
            )));
        }
        let mut normalized_live = live_definition.clone();
        normalized_live.observed_power_state = ObservedPowerState::Unknown;
        let mut normalized_staged = staged.clone();
        normalized_staged.observed_power_state = ObservedPowerState::Unknown;
        if normalized_live != normalized_staged {
            return Err(invalid(format!(
                "live destination VM {vm_id} differs from its exact staged definition"
            )));
        }
        self.validate_migration_definition(&staged)
            .map_err(DestinationStagingError::Invalid)?;
        Ok(staged)
    }

    /// Prove the source's persisted authorized `vm-config.json` balloon
    /// configuration matches the live definition. Absent on both sides is
    /// preserved; any configured/absent mismatch or feature/size drift is
    /// refused fail-closed before migration intent.
    fn validate_source_applied_balloon_spec(
        &self,
        vm_id: &str,
        definition: &VmDefinition,
    ) -> Result<(), ChvError> {
        let vm_dir = vm_runtime_dir(&self.runtime_dir, vm_id);
        let persisted = restore_marker::read_vm_config_json(&vm_dir).map_err(|reason| {
            Self::migration_precondition(
                "MIGRATION_PRECONDITION_FAILED",
                format!(
                    "source vm {vm_id} persisted vm-config.json could not be resolved for balloon validation ({reason})"
                ),
            )
        })?;
        restore_marker::validate_persisted_balloon_matches_config(
            &persisted,
            definition.balloon.as_ref(),
        )
        .map_err(|reason| {
            Self::migration_precondition(
                "MIGRATION_PRECONDITION_FAILED",
                format!(
                    "source vm {vm_id} persisted balloon configuration does not match the live VM definition: {reason}"
                ),
            )
        })
    }

    /// Prove the source's persisted authorized `vm-config.json` hugepage
    /// policy (boolean + explicit singular size) matches the live definition.
    /// Divergence fails closed with `MIGRATION_HUGE_PAGE_POLICY_MISMATCH`.
    fn validate_source_applied_hugepage_spec(
        &self,
        vm_id: &str,
        definition: &VmDefinition,
    ) -> Result<(), ChvError> {
        let vm_dir = vm_runtime_dir(&self.runtime_dir, vm_id);
        let persisted = restore_marker::read_vm_config_json(&vm_dir).map_err(|reason| {
            Self::migration_precondition(
                "MIGRATION_HUGE_PAGE_POLICY_MISMATCH",
                format!(
                    "source vm {vm_id} persisted vm-config.json could not be resolved for hugepage policy validation ({reason})"
                ),
            )
        })?;
        let (memory_hugepages, memory_hugepage_size_bytes) = definition
            .hypervisor_tuning
            .as_ref()
            .map(|tuning| (tuning.memory_hugepages, tuning.memory_hugepage_size_bytes))
            .unwrap_or((None, None));
        restore_marker::validate_persisted_hugepage_policy_matches_config(
            &persisted,
            memory_hugepages,
            memory_hugepage_size_bytes,
        )
        .map_err(|reason| {
            Self::migration_precondition(
                "MIGRATION_HUGE_PAGE_POLICY_MISMATCH",
                format!(
                    "source vm {vm_id} persisted hugepage policy does not match the live VM definition: {reason}"
                ),
            )
        })
    }

    /// Prove the source's *applied* disk configuration matches the live
    /// definition and was opened with O_DIRECT.
    ///
    /// Contract §5.1 `MIGRATION_DISK_SPEC_UNRESOLVED`: the source must read
    /// and parse its persisted `vm-config.json` (the exact Cloud Hypervisor
    /// create payload replayed on respawn) rather than assume every disk is
    /// direct from the desired definition. Missing/malformed/conflicting
    /// evidence fails closed as unresolved; a resolved entry that explicitly
    /// lacks `direct=true` is `MIGRATION_DISK_BUFFERED_IO`.
    fn validate_source_applied_disk_spec(
        &self,
        vm_id: &str,
        definition: &VmDefinition,
    ) -> Result<(), ChvError> {
        let unresolved_spec = |detail: String| {
            Self::migration_precondition(
                "MIGRATION_DISK_SPEC_UNRESOLVED",
                format!(
                    "source vm {vm_id} applied disk spec vm-config.json could not be resolved ({detail}); refusing shared-storage migration because O_DIRECT cannot be proven"
                ),
            )
        };
        let vm_dir = vm_runtime_dir(&self.runtime_dir, vm_id);
        let persisted = restore_marker::read_vm_config_json(&vm_dir)
            .map_err(|reason| unresolved_spec(reason.to_string()))?;
        let Some(disks) = persisted.get("disks").and_then(|value| value.as_array()) else {
            return Err(Self::migration_precondition(
                "MIGRATION_DISK_SPEC_UNRESOLVED",
                format!(
                    "source vm {vm_id} persisted vm-config.json has no disks array; refusing shared-storage migration because O_DIRECT cannot be proven"
                ),
            ));
        };

        struct PersistedDisk<'a> {
            id: Option<&'a str>,
            path: Option<&'a str>,
            serial: Option<&'a str>,
            read_only: bool,
            image_type: Option<&'a str>,
            direct: bool,
            rate_limiter_config: Option<serde_json::Value>,
        }

        // Parse the complete disk projection strictly before matching:
        // any malformed field/entry makes the applied spec unprovable.
        let mut parsed = Vec::with_capacity(disks.len());
        for (index, disk) in disks.iter().enumerate() {
            let Some(object) = disk.as_object() else {
                return Err(unresolved_spec(format!("disks[{index}] is not an object")));
            };
            for field in ["id", "path", "image_type", "serial"] {
                if let Some(value) = object.get(field) {
                    if !value.is_string() {
                        return Err(unresolved_spec(format!(
                            "disks[{index}].{field} is not a string"
                        )));
                    }
                }
            }
            if let Some(serial) = object.get("serial").and_then(|value| value.as_str()) {
                chv_hypervisor_api::validate_virtio_blk_serial(serial)
                    .map_err(|reason| unresolved_spec(format!("disks[{index}].serial {reason}")))?;
            }
            for field in ["readonly", "direct"] {
                if let Some(value) = object.get(field) {
                    if !value.is_boolean() {
                        return Err(unresolved_spec(format!(
                            "disks[{index}].{field} is not a boolean"
                        )));
                    }
                }
            }
            if object.get("vhost_user").and_then(|value| value.as_bool()) == Some(true)
                && object
                    .get("rate_limiter_config")
                    .is_some_and(|value| !value.is_null())
            {
                return Err(unresolved_spec(format!(
                    "disks[{index}].rate_limiter_config is not supported with vhost_user disks"
                )));
            }
            let rate_limiter_config = match object.get("rate_limiter_config") {
                None => None,
                Some(value) => restore_marker::normalize_rate_limiter_config(
                    value,
                    &format!("disks[{index}].rate_limiter_config"),
                )
                .map_err(|reason| {
                    unresolved_spec(format!(
                        "disks[{index}].rate_limiter_config is malformed: {reason}"
                    ))
                })?,
            };
            parsed.push(PersistedDisk {
                id: object.get("id").and_then(|value| value.as_str()),
                path: object.get("path").and_then(|value| value.as_str()),
                serial: object.get("serial").and_then(|value| value.as_str()),
                read_only: object
                    .get("readonly")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false),
                image_type: object.get("image_type").and_then(|value| value.as_str()),
                direct: object
                    .get("direct")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false),
                rate_limiter_config,
            });
        }

        let mut accounted = vec![false; parsed.len()];
        for storage in &definition.storage {
            let unresolved = |detail: String| {
                Self::migration_precondition(
                    "MIGRATION_DISK_SPEC_UNRESOLVED",
                    format!(
                        "source vm {vm_id} applied disk spec for volume {} is unresolved ({detail}); refusing shared-storage migration because O_DIRECT cannot be proven",
                        storage.storage_ref
                    ),
                )
            };
            let expected_image_type = declared_image_type(storage.image_type.as_deref())
                .ok()
                .flatten()
                .ok_or_else(|| {
                    unresolved("definition carries no canonical raw image type".to_string())
                })?;
            let mount_path = storage
                .nfs_mount_path
                .as_deref()
                .ok_or_else(|| unresolved("definition carries no nfs_mount_path".to_string()))?;
            let mount_path =
                Self::normalize_migration_absolute_path(mount_path).ok_or_else(|| {
                    unresolved("definition nfs_mount_path is not normalized absolute".to_string())
                })?;
            let mount_path = mount_path
                .to_str()
                .ok_or_else(|| unresolved("definition nfs_mount_path is not UTF-8".to_string()))?;
            let expected_path = chv_hypervisor_api::resources::nfs_volume_locator(
                mount_path,
                storage.storage_ref.as_str(),
            )
            .map_err(|reason| unresolved(format!("nfs locator path is invalid: {reason}")))?
            .to_string_lossy()
            .into_owned();
            let expected_serial =
                chv_hypervisor_api::virtio_blk_serial_for_volume_id(storage.storage_ref.as_str())
                    .map_err(|reason| {
                        unresolved(format!(
                            "definition volume id cannot derive a deterministic virtio-blk serial: {reason}"
                        ))
                    })?;

            let mut matching_indices = Vec::new();
            for (index, disk) in parsed.iter().enumerate() {
                let id_matches = disk.id == Some(storage.attachment_id.as_str());
                let path_matches = disk.path == Some(expected_path.as_str());
                if id_matches || path_matches {
                    matching_indices.push(index);
                }
            }
            if matching_indices.len() > 1 {
                return Err(unresolved(format!(
                    "vm-config.json has {} conflicting entries for this attachment",
                    matching_indices.len()
                )));
            }
            let Some(index) = matching_indices.first().copied() else {
                return Err(unresolved(format!(
                    "vm-config.json does not carry the requested entry (id {:?}, path {:?})",
                    storage.attachment_id, expected_path
                )));
            };
            if accounted[index] {
                return Err(unresolved(
                    "vm-config.json entry is already claimed by another declared storage entry"
                        .to_string(),
                ));
            }
            accounted[index] = true;
            let disk = &parsed[index];
            if disk.id != Some(storage.attachment_id.as_str())
                || disk.path != Some(expected_path.as_str())
            {
                return Err(unresolved(format!(
                    "vm-config.json entry has conflicting id {:?} / path {:?}",
                    disk.id, disk.path
                )));
            }
            if disk.read_only != storage.read_only {
                return Err(unresolved(format!(
                    "vm-config.json entry read-only {} does not match definition {}",
                    disk.read_only, storage.read_only
                )));
            }
            // #1251: the source's applied persisted disk must carry the exact
            // deterministic serial for the same durable volume id the
            // destination derives, otherwise the migration would move a guest
            // device with different by-id identity. Fail closed; stop/start or
            // respawn does not backfill a pre-serial config, so operators must
            // recreate/rebuild the VM through the create path or otherwise
            // regenerate vm-config.json with the derived serials.
            if disk.serial != Some(expected_serial.as_str()) {
                return Err(Self::migration_precondition(
                    "MIGRATION_DISK_SPEC_UNRESOLVED",
                    format!(
                        "source vm {vm_id} applied disk {} serial {:?} does not match the deterministic serial {expected_serial:?} for the declared durable volume id; refusing shared-storage migration because the destination serial would differ (stop/start or respawn does not backfill a pre-serial config; recreate/rebuild the VM through the create path or regenerate vm-config.json with the derived serial before retrying)",
                        storage.storage_ref, disk.serial
                    ),
                ));
            }
            let persisted_image_type = canonical_persisted_migration_image_type(disk.image_type)
                .ok_or_else(|| {
                    unresolved(format!(
                        "vm-config.json entry image_type {:?} is missing, non-string, or unrecognized",
                        disk.image_type
                    ))
                })?;
            if persisted_image_type != expected_image_type {
                return Err(unresolved(format!(
                    "vm-config.json entry image_type {persisted_image_type:?} does not match definition {expected_image_type:?}"
                )));
            }
            let expected_rate_limiter =
                match chv_hypervisor_api::DiskQos::normalize_option(storage.qos) {
                    Some(qos) => qos.to_rate_limiter_config().map_err(|reason| {
                        unresolved(format!("definition qos is invalid: {reason}"))
                    })?,
                    None => None,
                };
            if disk.rate_limiter_config != expected_rate_limiter {
                return Err(unresolved(format!(
                    "vm-config.json entry rate_limiter_config {:?} does not match definition {:?}",
                    disk.rate_limiter_config, expected_rate_limiter
                )));
            }
            if !disk.direct {
                return Err(Self::migration_precondition(
                    "MIGRATION_DISK_BUFFERED_IO",
                    format!(
                        "source vm {vm_id} applied disk {} has direct=false; shared-storage live migration requires O_DIRECT on every migratable disk",
                        storage.storage_ref
                    ),
                ));
            }
        }

        // Every persisted disk must be accounted for: either exactly one
        // declared migratable storage attachment above, or the single
        // runtime-generated read-only raw cloud-init seed ISO at
        // `{vm_dir}/seed.iso`. An extra local/buffered/unmatched disk is not
        // provably shared or O_DIRECT and fails closed.
        let expected_seed_path = vm_runtime_dir(&self.runtime_dir, vm_id)
            .join("seed.iso")
            .to_string_lossy()
            .into_owned();
        let mut seed_seen = false;
        for (index, disk) in parsed.iter().enumerate() {
            if accounted[index] {
                continue;
            }
            let unaccounted = |detail: String| {
                Self::migration_precondition(
                    "MIGRATION_DISK_SPEC_UNRESOLVED",
                    format!(
                        "source vm {vm_id} persisted vm-config.json disks[{index}] is an unaccounted applied disk ({detail}); refusing shared-storage migration because every disk must match declared storage or the runtime seed ISO"
                    ),
                )
            };
            let is_recognized_seed_iso = disk.id.is_none()
                && disk.path == Some(expected_seed_path.as_str())
                && disk.serial.is_none()
                && disk.read_only
                && canonical_persisted_migration_image_type(disk.image_type) == Some("raw")
                && !disk.direct
                && disk.rate_limiter_config.is_none();
            if !is_recognized_seed_iso {
                return Err(unaccounted(format!(
                    "id {:?} path {:?} serial {:?} readonly={} image_type={:?} direct={}",
                    disk.id, disk.path, disk.serial, disk.read_only, disk.image_type, disk.direct
                )));
            }
            if seed_seen {
                return Err(unaccounted("duplicate runtime seed ISO entry".to_string()));
            }
            seed_seen = true;
        }
        Ok(())
    }

    async fn load_migration_request(
        &self,
        operation: &OperationJournalEntry,
        expected_role: MigrationRole,
    ) -> Result<(AuthorityHandle, CoreMigrationRequest), RuntimeFailure> {
        match self
            .load_migration_request_checked(operation, expected_role)
            .await
        {
            Ok(request) => Ok(request),
            Err(failure) => {
                if matches!(
                    failure,
                    RuntimeFailure::Ambiguous
                        | RuntimeFailure::MigrationCutoverUnknown
                        | RuntimeFailure::MigrationActivationFailed
                ) {
                    return Err(failure);
                }
                Err(self
                    .park_active_migration_on_validation_failure(operation, failure)
                    .await)
            }
        }
    }

    /// A request-validation failure that happens after the Core accepted a
    /// durable migration record must not terminally fail while leaving the
    /// active record behind: park durable NeedsAttention and return
    /// non-terminal `Ambiguous` when the operation maps to an active record.
    async fn park_active_migration_on_validation_failure(
        &self,
        operation: &OperationJournalEntry,
        failure: RuntimeFailure,
    ) -> RuntimeFailure {
        let Some(authority) = self.bound_migration_authority() else {
            return failure;
        };
        let record = match authority
            .migration_record_by_operation(operation.operation.id.clone())
            .await
        {
            Ok(Some(record)) => record,
            Ok(None) => return failure,
            Err(error) => {
                let (kind, detail) = Self::migration_authority_error_class(&error);
                warn!(
                    operation_id = operation.operation.id.as_str(),
                    failure = failure.code(),
                    kind,
                    detail = %detail,
                    "migration request validation failed and durable record lookup also failed; returning non-terminal ambiguity"
                );
                return RuntimeFailure::Ambiguous;
            }
        };
        if !record.active || record.terminal_at.is_some() {
            return failure;
        }
        warn!(
            migration_id = record.migration_id.as_str(),
            role = %record.role,
            operation_id = operation.operation.id.as_str(),
            failure = failure.code(),
            local_phase = ?record.local_phase,
            "migration request validation failed while a durable active migration record exists; parking NeedsAttention instead of returning a terminal failure"
        );
        self.park_migration_needs_attention(
            &authority,
            &record.migration_id,
            record.role,
            &record.operation_id,
            RuntimeFailure::Ambiguous.code(),
            format!(
                "migration request validation failed with {} after the durable active record was accepted; operator inspection is required",
                failure.code()
            ),
            RuntimeFailure::Ambiguous,
            false,
        )
        .await
    }

    /// Handle an early migration authority read/transition failure before any
    /// terminal or side-effect proof exists. Attempt durable NeedsAttention
    /// parking when the active record and operation binding permit it, and
    /// always surface non-terminal `Ambiguous` so replay remains safe and no
    /// terminal refusal/success is fabricated.
    #[allow(clippy::too_many_arguments)]
    async fn early_migration_authority_failure(
        &self,
        authority: &AuthorityHandle,
        migration_id: &MigrationId,
        role: MigrationRole,
        operation_id: &cellhv_core_types::OperationId,
        context: &str,
        error: &AuthorityActorError,
    ) -> RuntimeFailure {
        let (kind, detail) = Self::migration_authority_error_class(error);
        let failure = RuntimeFailure::Ambiguous;
        let reason = format!(
            "{context} failed ({kind}: {detail}); migration record remains active/non-terminal for replay or operator inspection"
        );
        warn!(
            migration_id = migration_id.as_str(),
            role = %role,
            operation_id = operation_id.as_str(),
            context,
            kind,
            detail = %detail,
            "early migration authority failure; attempting durable NeedsAttention parking and returning non-terminal ambiguity"
        );
        if let Err(attention_error) = self
            .record_migration_attention(
                authority,
                migration_id,
                role,
                operation_id,
                failure.code(),
                reason,
            )
            .await
        {
            let (attention_kind, attention_detail) =
                Self::migration_authority_error_class(&attention_error);
            warn!(
                migration_id = migration_id.as_str(),
                role = %role,
                operation_id = operation_id.as_str(),
                context,
                attention_kind,
                attention_detail = %attention_detail,
                "early migration authority failure attention persistence also failed; durable record remains active/replay-safe and failure stays non-terminal"
            );
        }
        failure
    }

    async fn load_migration_request_checked(
        &self,
        operation: &OperationJournalEntry,
        expected_role: MigrationRole,
    ) -> Result<(AuthorityHandle, CoreMigrationRequest), RuntimeFailure> {
        if operation.operation.kind != OperationKind::MigrateVm {
            return Err(RuntimeFailure::InvalidRequest);
        }
        let pause_first_shared = Self::request_has_pause_first_shared_migration(&operation.request);
        let MutationCommand::MigrateVm {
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
            stream_security,
            migration_tls_ca_sha256,
        } = Self::request_command(&operation.request)?
        else {
            return Err(RuntimeFailure::InvalidRequest);
        };
        if role != expected_role {
            return Err(RuntimeFailure::InvalidRequest);
        }
        if mode != MigrationMode::SharedStorageMemory {
            // The Core command type currently has exactly one live mode; this
            // explicit guard is defense-in-depth so a future non-shared mode
            // can never silently enter the shared-storage path.
            return Err(RuntimeFailure::MigrationPreconditionFailed);
        }
        let subject_vm = operation
            .operation
            .require_vm_id()
            .map_err(|_| RuntimeFailure::InvalidRequest)?;
        if subject_vm != &vm_id {
            return Err(RuntimeFailure::InvalidRequest);
        }
        let deterministic_id = migration_operation_id(&migration_id, role)
            .map_err(|_| RuntimeFailure::InvalidRequest)?;
        if deterministic_id != operation.operation.id {
            warn!(
                vm_id = vm_id.as_str(),
                operation_id = operation.operation.id.as_str(),
                expected_operation_id = deterministic_id.as_str(),
                "refusing migration operation whose id does not match its deterministic role binding"
            );
            return Err(RuntimeFailure::InvalidRequest);
        }
        Self::validate_migration_receiver_url_strict(&receiver_url)?;
        let send_options = chv_common::migration_tuning::MigrationSendOptions::resolve_optional(
            downtime_ms,
            timeout_s,
            timeout_strategy,
            connections,
        )
        .map_err(|error| {
            warn!(
                vm_id = vm_id.as_str(),
                operation_id = operation.operation.id.as_str(),
                migration_id = migration_id.as_str(),
                error = %error,
                "refusing migration operation with invalid persisted send-tuning options"
            );
            RuntimeFailure::InvalidRequest
        })?;
        send_options
            .validate_for_destination_url(&receiver_url)
            .map_err(|error| {
                warn!(
                    vm_id = vm_id.as_str(),
                    operation_id = operation.operation.id.as_str(),
                    migration_id = migration_id.as_str(),
                    error = %error,
                    "refusing migration operation with unsupported destination/tuning combination"
                );
                RuntimeFailure::InvalidRequest
            })?;
        let authority = self.require_migration_authority()?;
        let record = match authority
            .migration_record_by_operation(operation.operation.id.clone())
            .await
        {
            Ok(Some(record)) => record,
            Ok(None) => {
                warn!(
                    vm_id = vm_id.as_str(),
                    operation_id = operation.operation.id.as_str(),
                    "migration operation has no durable migration record"
                );
                return Err(RuntimeFailure::MigrationPreconditionFailed);
            }
            Err(error) => {
                return Err(self
                    .early_migration_authority_failure(
                        &authority,
                        &migration_id,
                        role,
                        &operation.operation.id,
                        "migration record read",
                        &error,
                    )
                    .await);
            }
        };
        if record.migration_id != migration_id
            || record.role != role
            || record.vm_id != vm_id
            || record.peer_node_id != peer_node_id
            || record.mode != mode
            || record.placement_generation != expected_placement_generation
            || record.handoff_epoch != handoff_epoch
            || record.receiver_url != receiver_url
        {
            warn!(
                vm_id = vm_id.as_str(),
                operation_id = operation.operation.id.as_str(),
                migration_id = migration_id.as_str(),
                "refusing migration operation whose command differs from its durable record"
            );
            return Err(RuntimeFailure::MigrationPreconditionFailed);
        }
        if role != MigrationRole::Destination && destination_vm_definition.is_some() {
            let code = RuntimeFailure::MigrationPreconditionFailed.code();
            let reason = "destination_vm_definition_json is valid only for Core role=destination shared-storage migration".to_string();
            warn!(
                vm_id = vm_id.as_str(),
                operation_id = operation.operation.id.as_str(),
                migration_id = migration_id.as_str(),
                role = %role,
                code,
                "migration request carried destination_vm_definition outside the destination role"
            );
            return Err(self
                .refuse_migration_or_park(
                    &authority,
                    &migration_id,
                    role,
                    &operation.operation.id,
                    code,
                    reason,
                    RuntimeFailure::MigrationPreconditionFailed,
                )
                .await);
        }
        if pause_first_shared {
            let code = RuntimeFailure::MigrationPauseFirstUnsupported.code();
            let reason = "pause_first=true is not supported with mode=shared_storage_memory; use local_precopy for pause-first".to_string();
            warn!(
                vm_id = vm_id.as_str(),
                operation_id = operation.operation.id.as_str(),
                migration_id = migration_id.as_str(),
                code,
                "shared-storage migration request carried unsupported pause_first=true"
            );
            return Err(self
                .refuse_migration_or_park(
                    &authority,
                    &migration_id,
                    role,
                    &operation.operation.id,
                    code,
                    reason,
                    RuntimeFailure::MigrationPauseFirstUnsupported,
                )
                .await);
        }
        Ok((
            authority,
            CoreMigrationRequest {
                migration_id,
                vm_id,
                receiver_url,
                record,
                destination_vm_definition,
                send_options,
                stream_security,
                migration_tls_ca_sha256,
            },
        ))
    }

    async fn materialize_migration_tls_snapshot(
        &self,
        vm_id: &VmId,
        migration_id: &MigrationId,
        role: MigrationRole,
        receiver_url: &str,
        stream_security: i32,
        migration_tls_ca_sha256: &str,
    ) -> Result<Option<PathBuf>, ChvError> {
        let expected_ca = chv_common::migration_tls::validate_migration_tls_config_fields(
            receiver_url,
            stream_security,
            migration_tls_ca_sha256,
        )
        .map_err(|failure| ChvError::Precondition {
            code: failure.code().to_string(),
            reason: failure.reason().to_string(),
        })?;
        let Some(expected_ca) = expected_ca else {
            return Ok(None);
        };
        let materializer =
            self.migration_tls_materializer
                .as_ref()
                .ok_or_else(|| ChvError::Precondition {
                    code: chv_common::migration_tls::MIGRATION_TLS_UNSUPPORTED.to_string(),
                    reason: "this runtime has no migration TLS identity materializer configured"
                        .to_string(),
                })?;
        let role_text = match role {
            MigrationRole::Source => chv_common::migration_tls::MIGRATION_TLS_SOURCE_ROLE,
            MigrationRole::Destination => chv_common::migration_tls::MIGRATION_TLS_DESTINATION_ROLE,
        };
        materializer
            .materialize(
                vm_id.as_str(),
                migration_id.as_str(),
                role_text,
                &expected_ca,
            )
            .await
            .map(Some)
    }

    async fn cleanup_migration_tls_snapshot(&self, tls_dir: Option<&Path>, role: MigrationRole) {
        let (Some(tls_dir), Some(materializer)) =
            (tls_dir, self.migration_tls_materializer.as_ref())
        else {
            return;
        };
        let role_text = match role {
            MigrationRole::Source => chv_common::migration_tls::MIGRATION_TLS_SOURCE_ROLE,
            MigrationRole::Destination => chv_common::migration_tls::MIGRATION_TLS_DESTINATION_ROLE,
        };
        materializer.cleanup(tls_dir, role_text).await;
    }

    async fn record_migration_refusal(
        &self,
        authority: &AuthorityHandle,
        migration_id: &MigrationId,
        role: MigrationRole,
        op_id: &cellhv_core_types::OperationId,
        code: &str,
        reason: String,
    ) -> Result<(), AuthorityActorError> {
        authority
            .record_migration_refused(
                migration_id.clone(),
                role,
                op_id.clone(),
                code.to_string(),
                reason,
            )
            .await
            .inspect_err(|error| {
                let (kind, detail) = Self::migration_authority_error_class(error);
                warn!(
                    migration_id = migration_id.as_str(),
                    role = %role,
                    code,
                    kind,
                    detail = %detail,
                    "failed to persist migration refusal"
                );
            })
            .map(|_| ())
    }

    async fn record_migration_attention(
        &self,
        authority: &AuthorityHandle,
        migration_id: &MigrationId,
        role: MigrationRole,
        op_id: &cellhv_core_types::OperationId,
        code: &str,
        reason: String,
    ) -> Result<(), AuthorityActorError> {
        authority
            .record_migration_needs_attention(
                migration_id.clone(),
                role,
                op_id.clone(),
                Some(code.to_string()),
                reason,
            )
            .await
            .inspect_err(|error| {
                let (kind, detail) = Self::migration_authority_error_class(error);
                warn!(
                    migration_id = migration_id.as_str(),
                    role = %role,
                    code,
                    kind,
                    detail = %detail,
                    "failed to persist migration NeedsAttention; fence/attention must be recovered by the authority"
                );
            })
            .map(|_| ())
    }

    async fn record_migration_cleanup_pending(
        &self,
        authority: &AuthorityHandle,
        migration_id: &MigrationId,
        role: MigrationRole,
        op_id: &cellhv_core_types::OperationId,
        code: &str,
        reason: String,
    ) -> Result<(), AuthorityActorError> {
        authority
            .record_migration_cleanup_pending(
                migration_id.clone(),
                role,
                op_id.clone(),
                code.to_string(),
                reason,
            )
            .await
            .inspect_err(|error| {
                let (kind, detail) = Self::migration_authority_error_class(error);
                warn!(
                    migration_id = migration_id.as_str(),
                    role = %role,
                    code,
                    kind,
                    detail = %detail,
                    "failed to persist migration cleanup_pending transition"
                );
            })
            .map(|_| ())
    }

    /// Persist a deterministic pre-send refusal. If the terminal refusal
    /// cannot be committed (authority refusal/store/transport failure), do
    /// not return a terminal deterministic failure: attempt to park durable
    /// attention and return non-terminal `Ambiguous` so the operation remains
    /// inspectable and the active record is not left behind a `Failed`
    /// operation.
    #[allow(clippy::too_many_arguments)]
    async fn refuse_migration_or_park(
        &self,
        authority: &AuthorityHandle,
        migration_id: &MigrationId,
        role: MigrationRole,
        op_id: &cellhv_core_types::OperationId,
        code: &str,
        reason: String,
        mapped: RuntimeFailure,
    ) -> RuntimeFailure {
        if role == MigrationRole::Destination {
            let pending_reason = format!(
                "destination pre-send refusal {code} requires cleanup of staged destination resources: {reason}"
            );
            if let Err(error) = self
                .record_migration_cleanup_pending(
                    authority,
                    migration_id,
                    role,
                    op_id,
                    code,
                    pending_reason,
                )
                .await
            {
                let (kind, detail) = Self::migration_authority_error_class(&error);
                let attention_reason = format!(
                    "destination pre-send cleanup_pending {code} could not be persisted ({kind}: {detail}); no cleanup performed and cancellation not consumed"
                );
                warn!(
                    migration_id = migration_id.as_str(),
                    operation_id = op_id.as_str(),
                    code,
                    kind,
                    detail = %detail,
                    "destination pre-send cleanup_pending transition failed; no destructive cleanup performed"
                );
                let _ = self
                    .record_migration_attention(
                        authority,
                        migration_id,
                        role,
                        op_id,
                        RuntimeFailure::Ambiguous.code(),
                        attention_reason,
                    )
                    .await;
                return RuntimeFailure::Ambiguous;
            }
            if let Err(error) = authority
                .cleanup_migration_destination_staging(migration_id.clone(), op_id.clone())
                .await
            {
                let (kind, detail) = Self::migration_authority_error_class(&error);
                let attention_reason = format!(
                    "destination staging cleanup failed before refusal {code} ({kind}: {detail}); record remains active cleanup_pending and requires inspection"
                );
                warn!(
                    migration_id = migration_id.as_str(),
                    operation_id = op_id.as_str(),
                    code,
                    kind,
                    detail = %detail,
                    "destination staging cleanup failed before refusal; parking active NeedsAttention cleanup_pending evidence"
                );
                let _ = self
                    .record_migration_attention(
                        authority,
                        migration_id,
                        role,
                        op_id,
                        RuntimeFailure::Ambiguous.code(),
                        attention_reason,
                    )
                    .await;
                return RuntimeFailure::Ambiguous;
            }
        }
        match self
            .record_migration_refusal(authority, migration_id, role, op_id, code, reason)
            .await
        {
            Ok(()) => mapped,
            Err(error) => {
                let (kind, detail) = Self::migration_authority_error_class(&error);
                let attention_reason = format!(
                    "deterministic refusal {code} could not be persisted ({kind}: {detail}); returning non-terminal ambiguity without destructive cleanup"
                );
                let _ = self
                    .record_migration_attention(
                        authority,
                        migration_id,
                        role,
                        op_id,
                        RuntimeFailure::Ambiguous.code(),
                        attention_reason,
                    )
                    .await;
                RuntimeFailure::Ambiguous
            }
        }
    }

    /// Record durable NeedsAttention and, when this is not a forward-complete
    /// path, burn any pending cancellation as NeedsAttention. Always returns
    /// the caller's non-terminal failure even when the attention write also
    /// fails (authority unavailable); the failure evidence is logged with the
    /// deterministic-vs-transport classification.
    #[allow(clippy::too_many_arguments)]
    async fn park_migration_needs_attention(
        &self,
        authority: &AuthorityHandle,
        migration_id: &MigrationId,
        role: MigrationRole,
        op_id: &cellhv_core_types::OperationId,
        code: &str,
        reason: String,
        failure: RuntimeFailure,
        consume_pending_cancellation: bool,
    ) -> RuntimeFailure {
        let attention_persisted = match self
            .record_migration_attention(authority, migration_id, role, op_id, code, reason)
            .await
        {
            Ok(()) => true,
            Err(error) => {
                let (kind, detail) = Self::migration_authority_error_class(&error);
                warn!(
                    migration_id = migration_id.as_str(),
                    role = %role,
                    operation_id = op_id.as_str(),
                    code,
                    kind,
                    detail = %detail,
                    "durable NeedsAttention parking failed; surfacing non-terminal ambiguity as operation evidence"
                );
                false
            }
        };
        if consume_pending_cancellation {
            if let Err(error) = self
                .consume_pending_cancellation_authority(
                    authority,
                    op_id,
                    MigrationCancellationOutcome::NeedsAttention,
                )
                .await
            {
                let (kind, detail) = Self::migration_authority_error_class(&error);
                warn!(
                    migration_id = migration_id.as_str(),
                    role = %role,
                    code,
                    kind,
                    detail = %detail,
                    "failed to consume pending migration cancellation as NeedsAttention while parking"
                );
            }
        }
        if attention_persisted {
            failure
        } else {
            RuntimeFailure::Ambiguous
        }
    }

    /// Log a post-cutover authority failure with its deterministic-vs-store/
    /// transport classification and optionally park attention. Returns the
    /// caller's non-terminal failure; never a terminal refusal code.
    #[allow(clippy::too_many_arguments)]
    async fn handle_post_cutover_authority_failure(
        &self,
        authority: &AuthorityHandle,
        migration_id: &MigrationId,
        role: MigrationRole,
        op_id: &cellhv_core_types::OperationId,
        context: &str,
        error: &AuthorityActorError,
        failure: RuntimeFailure,
        consume_pending_cancellation: bool,
    ) -> RuntimeFailure {
        let (kind, detail) = Self::migration_authority_error_class(error);
        warn!(
            migration_id = migration_id.as_str(),
            role = %role,
            context,
            kind,
            detail = %detail,
            "post-cutover migration authority operation failed; parking NeedsAttention without cleanup or resume"
        );
        self.park_migration_needs_attention(
            authority,
            migration_id,
            role,
            op_id,
            failure.code(),
            format!("{context} failed ({kind}): {detail}"),
            failure,
            consume_pending_cancellation,
        )
        .await
    }

    async fn consume_pending_cancellation_authority(
        &self,
        authority: &AuthorityHandle,
        op_id: &cellhv_core_types::OperationId,
        outcome: MigrationCancellationOutcome,
    ) -> Result<bool, AuthorityActorError> {
        let Some(cancel) = authority
            .pending_migration_cancellation(op_id.clone())
            .await?
        else {
            return Ok(false);
        };
        authority
            .consume_migration_cancellation(cancel.operation_id, op_id.clone(), outcome)
            .await?;
        Ok(true)
    }

    /// A cancellation-poll authority error at a pre-send/ambiguous checkpoint
    /// must never become a terminal deterministic refusal: fail closed, keep
    /// any materialized resources intact without a durable transition, park
    /// durable NeedsAttention when possible, and surface non-terminal
    /// ambiguity so the operation stays inspectable.
    #[allow(clippy::too_many_arguments)]
    async fn cancellation_poll_authority_failure(
        &self,
        authority: &AuthorityHandle,
        migration_id: &MigrationId,
        role: MigrationRole,
        op_id: &cellhv_core_types::OperationId,
        context: &str,
        error: &AuthorityActorError,
    ) -> RuntimeFailure {
        let (kind, detail) = Self::migration_authority_error_class(error);
        warn!(
            migration_id = migration_id.as_str(),
            role = %role,
            operation_id = op_id.as_str(),
            context,
            kind,
            detail = %detail,
            "migration cancellation poll failed; parking NeedsAttention without terminal mapping or destructive cleanup"
        );
        let failure = RuntimeFailure::Ambiguous;
        let _ = self
            .record_migration_attention(
                authority,
                migration_id,
                role,
                op_id,
                failure.code(),
                format!("{context} failed ({kind}): {detail}"),
            )
            .await;
        failure
    }

    fn insert_side_effects(
        &self,
        vm_id: &str,
        volumes: Vec<(String, String, bool)>,
        nics: Vec<VmNicAttachmentRef>,
        networks: Vec<String>,
    ) {
        match self.side_effects.lock() {
            Ok(mut map) => {
                map.insert(
                    vm_id.to_string(),
                    VmSideEffects {
                        volumes,
                        nics,
                        networks,
                    },
                );
            }
            Err(poisoned) => {
                warn!(
                    vm_id,
                    "side-effects mutex poisoned while recording migration standby handles"
                );
                poisoned.into_inner().insert(
                    vm_id.to_string(),
                    VmSideEffects {
                        volumes,
                        nics,
                        networks,
                    },
                );
            }
        }
    }

    fn remove_side_effects(&self, vm_id: &str) {
        match self.side_effects.lock() {
            Ok(mut map) => {
                map.remove(vm_id);
            }
            Err(poisoned) => {
                poisoned.into_inner().remove(vm_id);
            }
        }
    }

    /// Best-effort cleanup helper for pre-send destination rollbacks and
    /// refusals. Returns detailed failure evidence instead of only warning so
    /// callers can keep durable attention/cleanup-pending evidence and withhold
    /// cancellation consumption when cleanup cannot be proven.
    async fn teardown_partial_create_checked(
        &self,
        vm_id: &str,
        vm_dir: &Path,
        nics: &[VmNicAttachmentRef],
        volumes: &[(String, String, bool)],
        op_id: &str,
    ) -> Vec<String> {
        let mut failures = Vec::new();
        for nic in nics.iter().rev() {
            if let Err(e) = self
                .resources
                .detach_vm_nic(
                    &nic.nic_id,
                    vm_id,
                    &nic.network_id,
                    &nic.mac_address,
                    Some(op_id),
                )
                .await
            {
                warn!(vm_id, nic_id = %nic.nic_id, error = %e, "destination pre-send cleanup: detach_vm_nic failed");
                failures.push(format!("detach_nic {}: {e}", nic.nic_id));
            }
        }
        for (volume_id, handle, attached) in volumes.iter().rev() {
            // `close_volume` requires the volume to have no live VM
            // attachment. Only close when it was never attached or detach
            // succeeded; a failed detach leaves the session attached for
            // reconciliation/operator inspection.
            let mut can_close = true;
            if *attached {
                if let Err(e) = self
                    .resources
                    .detach_volume_from_vm(volume_id, vm_id, false, Some(op_id))
                    .await
                {
                    warn!(vm_id, volume_id, error = %e, "destination pre-send cleanup: detach_volume_from_vm failed; skipping close_volume");
                    failures.push(format!("detach_volume {volume_id}: {e}"));
                    can_close = false;
                }
            }
            if can_close {
                if let Err(e) = self
                    .resources
                    .close_volume(volume_id, handle, Some(op_id))
                    .await
                {
                    warn!(vm_id, volume_id, error = %e, "destination pre-send cleanup: close_volume failed");
                    failures.push(format!("close_volume {volume_id}: {e}"));
                }
            }
        }
        match tokio::fs::remove_dir_all(vm_dir).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                warn!(
                    vm_id,
                    path = %vm_dir.display(),
                    error = %error,
                    "destination pre-send cleanup: failed to remove runtime dir"
                );
                failures.push(format!("remove_runtime_dir {}: {error}", vm_dir.display()));
            }
        }
        failures
    }

    async fn cleanup_destination_standby_checked(
        &self,
        target: &DestinationCleanupTarget<'_>,
    ) -> Result<(), Vec<String>> {
        let mut failures = Vec::new();
        if target.adapter_created {
            match self
                .adapter
                .delete_vm(target.vm_id, Some(target.op_id))
                .await
            {
                Ok(()) => {}
                Err(ChvError::NotFound { .. }) => {}
                Err(error) => {
                    warn!(
                        vm_id = target.vm_id,
                        operation_id = target.op_id,
                        error = %error,
                        "destination cleanup: adapter delete_vm failed; continuing host unwind"
                    );
                    failures.push(format!("delete_vm {}: {error}", target.vm_id));
                }
            }
        }
        failures.extend(
            self.teardown_partial_create_checked(
                target.vm_id,
                target.vm_dir,
                target.nics,
                target.volumes,
                target.op_id,
            )
            .await,
        );
        if failures.is_empty() {
            self.remove_side_effects(target.vm_id);
            Ok(())
        } else {
            Err(failures)
        }
    }

    /// Commit the terminal pre-send refusal/rollback transition after cleanup
    /// is proven (or directly when there is no cleanup target).
    #[allow(clippy::too_many_arguments)]
    async fn finalize_destination_pre_send_transition(
        &self,
        authority: &AuthorityHandle,
        migration_id: &MigrationId,
        operation_id: &cellhv_core_types::OperationId,
        refusal: Option<(&str, &str)>,
        rollback_reason: Option<&str>,
    ) -> Result<(), AuthorityActorError> {
        if let Some((code, reason)) = refusal {
            self.record_migration_refusal(
                authority,
                migration_id,
                MigrationRole::Destination,
                operation_id,
                code,
                reason.to_string(),
            )
            .await
        } else {
            let reason = rollback_reason.unwrap_or("cancelled_pre_send");
            authority
                .record_migration_rolled_back(
                    migration_id.clone(),
                    MigrationRole::Destination,
                    operation_id.clone(),
                    reason.to_string(),
                )
                .await
                .inspect_err(|error| {
                    let (kind, detail) = Self::migration_authority_error_class(error);
                    warn!(
                        migration_id = migration_id.as_str(),
                        operation_id = operation_id.as_str(),
                        reason,
                        kind,
                        detail = %detail,
                        "destination pre-send rollback transition failed"
                    );
                })
                .map(|_| ())
        }
    }

    /// Funnel a pre-worker pre-send destination refusal/rollback through the
    /// store-transition-first unwind and then remove the materialized
    /// destination TLS snapshot synchronously. No CH receive request has
    /// started on these paths, so removal cannot race a receiver worker.
    /// Callers that have already spawned the receive worker must clear
    /// `migration_tls_dir` on their target so the worker owns cleanup.
    #[allow(clippy::too_many_arguments)]
    async fn unwind_destination_pre_send(
        &self,
        authority: &AuthorityHandle,
        migration_id: &MigrationId,
        operation_id: &cellhv_core_types::OperationId,
        cancel_operation_id: Option<cellhv_core_types::OperationId>,
        transition: DestinationPreSendTransition<'_>,
        cleanup: Option<DestinationCleanupTarget<'_>>,
    ) -> RuntimeFailure {
        let migration_tls_dir = cleanup
            .as_ref()
            .and_then(|target| target.migration_tls_dir)
            .map(Path::to_path_buf);
        let failure = self
            .unwind_destination_pre_send_store_transition(
                authority,
                migration_id,
                operation_id,
                cancel_operation_id,
                transition,
                cleanup,
            )
            .await;
        self.cleanup_migration_tls_snapshot(
            migration_tls_dir.as_deref(),
            MigrationRole::Destination,
        )
        .await;
        failure
    }

    /// Funnel every pre-send destination refusal/rollback unwind through the
    /// store-transition-first ordering:
    /// 1. if standby resources may exist, commit the durable active
    ///    `cleanup_pending` window (code/reason) before destructive cleanup;
    ///    on failure do no cleanup and return non-terminal ambiguity;
    /// 2. prove cleanup; on failure park active NeedsAttention/cleanup-pending
    ///    evidence (never finalize refused/rolled_back) and withhold
    ///    cancellation consumption;
    /// 3. after cleanup success, finalize Refused/RolledBack from
    ///    CleanupPending; on failure park active NeedsAttention and withhold
    ///    cancellation;
    /// 4. consume the cancellation only after terminal finalization is proven.
    ///
    /// The same store-transition-first ordering applies even when no standby
    /// cleanup target exists because destination staging cleanup is still
    /// required. The destination TLS snapshot is not touched here; the outer
    /// wrapper or the spawned receive worker owns it.
    #[allow(clippy::too_many_arguments)]
    async fn unwind_destination_pre_send_store_transition(
        &self,
        authority: &AuthorityHandle,
        migration_id: &MigrationId,
        operation_id: &cellhv_core_types::OperationId,
        cancel_operation_id: Option<cellhv_core_types::OperationId>,
        transition: DestinationPreSendTransition<'_>,
        cleanup: Option<DestinationCleanupTarget<'_>>,
    ) -> RuntimeFailure {
        let (failure, pending_code, pending_reason, refusal, rollback_reason) = match transition {
            DestinationPreSendTransition::Refuse {
                code,
                reason,
                failure,
            } => (
                failure,
                code.to_string(),
                reason.clone(),
                Some((code.to_string(), reason)),
                None,
            ),
            DestinationPreSendTransition::Rollback { reason, failure } => (
                failure,
                RuntimeFailure::MigrationPreconditionFailed
                    .code()
                    .to_string(),
                reason.to_string(),
                None,
                Some(reason.to_string()),
            ),
        };
        let refusal_ref = refusal
            .as_ref()
            .map(|(code, reason)| (code.as_str(), reason.as_str()));
        let rollback_ref = rollback_reason.as_deref();

        if let Some(target) = cleanup {
            if let Err(error) = self
                .record_migration_cleanup_pending(
                    authority,
                    migration_id,
                    MigrationRole::Destination,
                    operation_id,
                    &pending_code,
                    pending_reason.clone(),
                )
                .await
            {
                let (kind, detail) = Self::migration_authority_error_class(&error);
                warn!(
                    migration_id = migration_id.as_str(),
                    operation_id = operation_id.as_str(),
                    code = %pending_code,
                    kind,
                    detail = %detail,
                    "destination pre-send cleanup_pending transition failed; no destructive cleanup performed"
                );
                let attention_reason = format!(
                    "destination pre-send cleanup_pending {pending_code} could not be persisted ({kind}: {detail}); no cleanup performed and cancellation not consumed"
                );
                let _ = self
                    .record_migration_attention(
                        authority,
                        migration_id,
                        MigrationRole::Destination,
                        operation_id,
                        RuntimeFailure::Ambiguous.code(),
                        attention_reason,
                    )
                    .await;
                return RuntimeFailure::Ambiguous;
            }

            if let Err(evidence) = self.cleanup_destination_standby_checked(&target).await {
                let detail = evidence.join("; ");
                warn!(
                    migration_id = migration_id.as_str(),
                    operation_id = operation_id.as_str(),
                    cleanup_pending_code = %pending_code,
                    cleanup_failures = %detail,
                    "destination pre-send cleanup failed; parking active NeedsAttention/cleanup-pending evidence and withholding cancellation consumption"
                );
                let attention_reason = format!(
                    "destination pre-send cleanup failed while cleanup_pending ({pending_code}): {detail}; cancellation not consumed and standby resources require inspection"
                );
                if let Err(error) = self
                    .record_migration_attention(
                        authority,
                        migration_id,
                        MigrationRole::Destination,
                        operation_id,
                        RuntimeFailure::Ambiguous.code(),
                        attention_reason,
                    )
                    .await
                {
                    let (kind, detail) = Self::migration_authority_error_class(&error);
                    warn!(
                        migration_id = migration_id.as_str(),
                        operation_id = operation_id.as_str(),
                        kind,
                        detail = %detail,
                        "cleanup failure attention persistence failed; record remains active cleanup_pending and non-terminal"
                    );
                }
                return RuntimeFailure::Ambiguous;
            }

            if let Err(error) = authority
                .cleanup_migration_destination_staging(migration_id.clone(), operation_id.clone())
                .await
            {
                let (kind, detail) = Self::migration_authority_error_class(&error);
                warn!(
                    migration_id = migration_id.as_str(),
                    operation_id = operation_id.as_str(),
                    code = %pending_code,
                    kind,
                    detail = %detail,
                    "destination staging cleanup failed after standby cleanup; parking active NeedsAttention and withholding cancellation consumption"
                );
                let attention_reason = format!(
                    "destination staging cleanup failed while cleanup_pending ({pending_code}): {kind}: {detail}; cancellation not consumed and staging requires inspection"
                );
                if let Err(error) = self
                    .record_migration_attention(
                        authority,
                        migration_id,
                        MigrationRole::Destination,
                        operation_id,
                        RuntimeFailure::Ambiguous.code(),
                        attention_reason,
                    )
                    .await
                {
                    let (kind, detail) = Self::migration_authority_error_class(&error);
                    warn!(
                        migration_id = migration_id.as_str(),
                        operation_id = operation_id.as_str(),
                        kind,
                        detail = %detail,
                        "staging cleanup failure attention persistence failed; record remains active cleanup_pending and non-terminal"
                    );
                }
                return RuntimeFailure::Ambiguous;
            }

            if let Err(error) = self
                .finalize_destination_pre_send_transition(
                    authority,
                    migration_id,
                    operation_id,
                    refusal_ref,
                    rollback_ref,
                )
                .await
            {
                let (kind, detail) = Self::migration_authority_error_class(&error);
                warn!(
                    migration_id = migration_id.as_str(),
                    operation_id = operation_id.as_str(),
                    kind,
                    detail = %detail,
                    "destination cleanup succeeded but terminal refusal/rollback finalization failed; parking active NeedsAttention and withholding cancellation"
                );
                let attention_reason = format!(
                    "destination cleanup succeeded but terminal pre-send finalization failed ({kind}: {detail}); record remains active for inspection and cancellation is not consumed"
                );
                if let Err(error) = self
                    .record_migration_attention(
                        authority,
                        migration_id,
                        MigrationRole::Destination,
                        operation_id,
                        RuntimeFailure::Ambiguous.code(),
                        attention_reason,
                    )
                    .await
                {
                    let (kind, detail) = Self::migration_authority_error_class(&error);
                    warn!(
                        migration_id = migration_id.as_str(),
                        operation_id = operation_id.as_str(),
                        kind,
                        detail = %detail,
                        "finalization failure attention persistence failed; record remains active cleanup_pending and non-terminal"
                    );
                }
                return RuntimeFailure::Ambiguous;
            }
        } else {
            if let Err(error) = self
                .record_migration_cleanup_pending(
                    authority,
                    migration_id,
                    MigrationRole::Destination,
                    operation_id,
                    &pending_code,
                    pending_reason.clone(),
                )
                .await
            {
                let (kind, detail) = Self::migration_authority_error_class(&error);
                warn!(
                    migration_id = migration_id.as_str(),
                    operation_id = operation_id.as_str(),
                    code = %pending_code,
                    kind,
                    detail = %detail,
                    "destination pre-send cleanup_pending transition failed; no staging cleanup performed"
                );
                let attention_reason = format!(
                    "destination pre-send cleanup_pending {pending_code} could not be persisted ({kind}: {detail}); no cleanup performed and cancellation not consumed"
                );
                let _ = self
                    .record_migration_attention(
                        authority,
                        migration_id,
                        MigrationRole::Destination,
                        operation_id,
                        RuntimeFailure::Ambiguous.code(),
                        attention_reason,
                    )
                    .await;
                return RuntimeFailure::Ambiguous;
            }
            if let Err(error) = authority
                .cleanup_migration_destination_staging(migration_id.clone(), operation_id.clone())
                .await
            {
                let (kind, detail) = Self::migration_authority_error_class(&error);
                warn!(
                    migration_id = migration_id.as_str(),
                    operation_id = operation_id.as_str(),
                    code = %pending_code,
                    kind,
                    detail = %detail,
                    "destination staging cleanup failed while cleanup_pending; parking active NeedsAttention and withholding cancellation consumption"
                );
                let attention_reason = format!(
                    "destination staging cleanup failed while cleanup_pending ({pending_code}): {kind}: {detail}; cancellation not consumed and staging requires inspection"
                );
                let _ = self
                    .record_migration_attention(
                        authority,
                        migration_id,
                        MigrationRole::Destination,
                        operation_id,
                        RuntimeFailure::Ambiguous.code(),
                        attention_reason,
                    )
                    .await;
                return RuntimeFailure::Ambiguous;
            }
            if let Err(error) = self
                .finalize_destination_pre_send_transition(
                    authority,
                    migration_id,
                    operation_id,
                    refusal_ref,
                    rollback_ref,
                )
                .await
            {
                let (kind, detail) = Self::migration_authority_error_class(&error);
                warn!(
                    migration_id = migration_id.as_str(),
                    operation_id = operation_id.as_str(),
                    kind,
                    detail = %detail,
                    "destination pre-send refusal/rollback transition failed after cleanup; parking active NeedsAttention and withholding cancellation"
                );
                let attention_reason = format!(
                    "destination pre-send terminal transition could not be persisted ({kind}: {detail}); cancellation not consumed and record remains active for inspection"
                );
                let _ = self
                    .record_migration_attention(
                        authority,
                        migration_id,
                        MigrationRole::Destination,
                        operation_id,
                        RuntimeFailure::Ambiguous.code(),
                        attention_reason,
                    )
                    .await;
                return RuntimeFailure::Ambiguous;
            }
        }

        if let Some(cancel_operation_id) = cancel_operation_id {
            if let Err(error) = authority
                .consume_migration_cancellation(
                    cancel_operation_id,
                    operation_id.clone(),
                    MigrationCancellationOutcome::PreSendRollback,
                )
                .await
            {
                let (kind, detail) = Self::migration_authority_error_class(&error);
                warn!(
                    migration_id = migration_id.as_str(),
                    operation_id = operation_id.as_str(),
                    kind,
                    detail = %detail,
                    "destination pre-send transition finalized and cleanup proven, but cancellation consumption failed"
                );
                return RuntimeFailure::Ambiguous;
            }
        }

        failure
    }

    async fn run_migration_post_receiver_ready_gate(&self) {
        let gate = match self.migration_post_receiver_ready_gate.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(gate) = gate {
            gate.reached.notify_one();
            gate.release.notified().await;
        }
    }

    async fn run_migration_completed_cancellation_gate(&self) {
        let gate = match self.migration_completed_cancellation_gate.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(gate) = gate {
            gate.reached.notify_one();
            gate.release.notified().await;
        }
    }

    async fn run_migration_pre_send_cancellation_gate(&self) {
        let gate = match self.migration_pre_send_cancellation_gate.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(gate) = gate {
            gate.reached.notify_one();
            gate.release.notified().await;
        }
    }

    /// Mirror the store's durable pre-send boundary classification. A
    /// terminal source/destination record is only eligible for a
    /// `PreSendRollback` cancellation drain while none of the send / receiver
    /// readiness / post-cutover markers have been committed. In particular a
    /// source-resumed record (`rolled_back` with `send_invoked_at` set) is
    /// post-send and must never use the pre-send drain outcome.
    fn migration_pre_send_boundary_reached(record: &MigrationRecord) -> bool {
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

    /// Drain any still-pending cancellation for a terminal pre-send
    /// `Refused`/`RolledBack` record before replay returns its stored terminal
    /// result. A consume failure stays non-terminal `Ambiguous` so a later
    /// replay retries the same `PreSendRollback` drain while the terminal
    /// record remains intact.
    async fn drain_terminal_pre_send_migration_cancellation(
        &self,
        authority: &AuthorityHandle,
        operation_id: &cellhv_core_types::OperationId,
        record: &MigrationRecord,
    ) -> Result<(), RuntimeFailure> {
        if !matches!(
            record.local_phase,
            MigrationPhase::Refused | MigrationPhase::RolledBack
        ) || Self::migration_pre_send_boundary_reached(record)
        {
            return Ok(());
        }
        self.run_migration_pre_send_cancellation_gate().await;
        if let Err(error) = self
            .consume_pending_cancellation_authority(
                authority,
                operation_id,
                MigrationCancellationOutcome::PreSendRollback,
            )
            .await
        {
            let (kind, detail) = Self::migration_authority_error_class(&error);
            warn!(
                migration_id = record.migration_id.as_str(),
                role = %record.role,
                operation_id = operation_id.as_str(),
                kind,
                detail = %detail,
                "terminal pre-send migration replay could not drain pending cancellation as PreSendRollback; preserving terminal record and returning non-terminal ambiguity for retry"
            );
            return Err(RuntimeFailure::Ambiguous);
        }
        Ok(())
    }

    /// Whether durable source state proves send success/cutover well enough to
    /// retire this node's epoch-`E` source hints/handles (#1395).
    ///
    /// `Completed` is terminal success. Otherwise only durable
    /// `cutover_observed_at` proves the handoff succeeded, and non-success
    /// terminal states such as `RolledBack` (resumed/timeout/TLS failures that
    /// leave the source authoritative and startable) never qualify even if
    /// stale cutover evidence were present. The send-invoked marker alone is
    /// an ambiguity marker, not send-success proof.
    fn source_send_success_proven(record: &MigrationRecord) -> bool {
        record.local_phase == MigrationPhase::Completed
            || (record.cutover_observed_at.is_some()
                && !matches!(
                    record.local_phase,
                    MigrationPhase::RolledBack | MigrationPhase::Refused
                ))
    }

    fn source_requested_failure(record: &MigrationRecord) -> RuntimeFailure {
        if record.role == MigrationRole::Source && record.send_invoked_at.is_some() {
            match record.intent_clear_reason.as_deref() {
                Some("source_resumed") => return RuntimeFailure::MigrationSourceResumed,
                Some("timeout_canceled") => return RuntimeFailure::MigrationTimeoutCanceled,
                Some("tls_handshake_failed") => return RuntimeFailure::MigrationTlsHandshakeFailed,
                _ => {}
            }
        }
        let mapped = record
            .refusal_code
            .as_deref()
            .and_then(Self::migration_failure_for_code)
            .unwrap_or(RuntimeFailure::MigrationPreconditionFailed);
        if record.local_phase == MigrationPhase::NeedsAttention
            && !matches!(
                mapped,
                RuntimeFailure::Ambiguous
                    | RuntimeFailure::MigrationCutoverUnknown
                    | RuntimeFailure::MigrationActivationFailed
            )
        {
            warn!(
                migration_id = record.migration_id.as_str(),
                role = %record.role,
                refusal_code = ?record.refusal_code,
                "NeedsAttention migration record carried a terminal failure code; preserving non-terminal CutoverUnknown"
            );
            return RuntimeFailure::MigrationCutoverUnknown;
        }
        mapped
    }

    /// Execute the source role of a shared-storage-memory migration.
    ///
    /// The durable source intent and send-invoked markers commit strictly
    /// before `send_migration`. No second send is ever issued once the marker
    /// is set. A pre-send cancellation rolls back cleanly; every non-typed
    /// outcome after the send marker is NeedsAttention/InspectRequired and
    /// never resumes the source.
    async fn drain_completed_migration_cancellation(
        &self,
        authority: &AuthorityHandle,
        operation_id: &cellhv_core_types::OperationId,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        self.run_migration_completed_cancellation_gate().await;
        if let Err(error) = self
            .consume_pending_cancellation_authority(
                authority,
                operation_id,
                MigrationCancellationOutcome::PostSendForward,
            )
            .await
        {
            let (kind, detail) = Self::migration_authority_error_class(&error);
            warn!(
                operation_id = operation_id.as_str(),
                kind,
                detail = %detail,
                "completed migration replay could not drain pending cancellation as PostSendForward; returning non-terminal CutoverUnknown for retry"
            );
            return Err(RuntimeFailure::MigrationCutoverUnknown);
        }
        Ok(None)
    }

    /// Retire this source node's local epoch-`E` migration volume hints and
    /// stord handles after a successful send (#1395, ADR-033 §5 step 7).
    ///
    /// Best-effort: retirement failure must never block or reverse a durable
    /// handoff, and re-running on forward completion/completed replay retries
    /// it idempotently. It never contacts the control plane or releases the
    /// witness at stale `E`, and never touches `E+1`.
    async fn retire_source_migration_volumes(&self, vm_id: &VmId, op_id: &str, context: &str) {
        match self
            .resources
            .retire_migration_source_volumes(vm_id.as_str(), Some(op_id))
            .await
        {
            Ok(()) => {
                info!(
                    vm_id = vm_id.as_str(),
                    operation_id = op_id,
                    context,
                    "retired source migration volume hints and local stord handles"
                );
            }
            Err(error) => {
                warn!(
                    vm_id = vm_id.as_str(),
                    operation_id = op_id,
                    context,
                    error = %error,
                    "source migration volume retirement failed; post-send replay will retry"
                );
            }
        }
    }

    async fn migrate_vm_source(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        let (authority, request) = self
            .load_migration_request(operation, MigrationRole::Source)
            .await?;
        let CoreMigrationRequest {
            migration_id,
            vm_id,
            receiver_url,
            record,
            destination_vm_definition: _,
            send_options,
            stream_security,
            migration_tls_ca_sha256,
        } = request;
        let operation_id = operation.operation.id.clone();
        if record.terminal_at.is_some() {
            if record.local_phase == MigrationPhase::Completed {
                self.retire_source_migration_volumes(
                    &vm_id,
                    operation_id.as_str(),
                    "completed source replay",
                )
                .await;
                let result = self
                    .drain_completed_migration_cancellation(&authority, &operation_id)
                    .await;
                if result.is_ok() {
                    self.persist_observed_power_state(vm_id.as_str(), ObservedPowerState::Stopped)
                        .await;
                }
                return result;
            }
            if Self::source_send_success_proven(&record) {
                self.retire_source_migration_volumes(
                    &vm_id,
                    operation_id.as_str(),
                    "terminal cutover-proven source replay",
                )
                .await;
            }
            self.drain_terminal_pre_send_migration_cancellation(&authority, &operation_id, &record)
                .await?;
            return Err(Self::source_requested_failure(&record));
        }
        if !record.active {
            return Err(Self::source_requested_failure(&record));
        }

        // Durable proof forward-completion runs before the generic
        // NeedsAttention short-circuit: once send-invoked and cutover-observed
        // are both durable, replay completes the source idempotently without
        // re-running live preflight or sending again.
        if record.send_invoked_at.is_some() && record.cutover_observed_at.is_some() {
            self.retire_source_migration_volumes(
                &vm_id,
                operation_id.as_str(),
                "source forward completion",
            )
            .await;
            let completion = if record.local_phase == MigrationPhase::NeedsAttention {
                authority
                    .resolve_migration_needs_attention_forward_complete(
                        migration_id.clone(),
                        MigrationRole::Source,
                        operation_id.clone(),
                        "source forward completion re-verified durable send-invoked and cutover-observed proofs; source intent remains retained".to_string(),
                    )
                    .await
            } else {
                authority
                    .record_migration_source_completed(
                        migration_id.clone(),
                        operation_id.clone(),
                        None,
                    )
                    .await
            };
            match completion {
                Ok(_) => {
                    if let Err(error) = self
                        .consume_pending_cancellation_authority(
                            &authority,
                            &operation_id,
                            MigrationCancellationOutcome::PostSendForward,
                        )
                        .await
                    {
                        let (kind, detail) = Self::migration_authority_error_class(&error);
                        warn!(
                            migration_id = migration_id.as_str(),
                            operation_id = op_id,
                            kind,
                            detail = %detail,
                            "source cutover forward-completion succeeded but pending cancellation drain failed; replay will retry"
                        );
                        return Err(RuntimeFailure::MigrationCutoverUnknown);
                    }
                    self.persist_observed_power_state(vm_id.as_str(), ObservedPowerState::Stopped)
                        .await;
                    return Ok(None);
                }
                Err(error) => {
                    let (kind, detail) = Self::migration_authority_error_class(&error);
                    warn!(
                        migration_id = migration_id.as_str(),
                        operation_id = op_id,
                        kind,
                        detail = %detail,
                        "source cutover proof is durable but forward-completion write failed; parking NeedsAttention without resume"
                    );
                    let failure = RuntimeFailure::MigrationCutoverUnknown;
                    return Err(self
                        .park_migration_needs_attention(
                            &authority,
                            &migration_id,
                            MigrationRole::Source,
                            &operation_id,
                            failure.code(),
                            format!(
                                "source cutover proof is durable but terminal completion failed ({kind}): {detail}"
                            ),
                            failure,
                            true,
                        )
                        .await);
                }
            }
        }

        // A durable NeedsAttention phase without forward-completion proof must
        // never re-run preflight or side effects. Post-send parking consumes a
        // pending cancellation as NeedsAttention; a provably pre-send park
        // withholds consumption so operator finalization and terminal replay
        // can drain it as PreSendRollback once the record is resolved.
        if record.local_phase == MigrationPhase::NeedsAttention {
            if Self::source_send_success_proven(&record) {
                self.retire_source_migration_volumes(
                    &vm_id,
                    operation_id.as_str(),
                    "source cutover-proven NeedsAttention replay",
                )
                .await;
            }
            let failure = Self::source_requested_failure(&record);
            if Self::migration_pre_send_boundary_reached(&record) {
                if let Err(error) = self
                    .consume_pending_cancellation_authority(
                        &authority,
                        &operation_id,
                        MigrationCancellationOutcome::NeedsAttention,
                    )
                    .await
                {
                    let (kind, detail) = Self::migration_authority_error_class(&error);
                    warn!(
                        migration_id = migration_id.as_str(),
                        operation_id = op_id,
                        kind,
                        detail = %detail,
                        "failed to consume pending source cancellation on NeedsAttention replay"
                    );
                }
            }
            return Err(failure);
        }

        // Already-set send marker: never invoke send a second time and never
        // re-run live preflight (the source may already be stopped at
        // cutover). Without cutover proof, park in NeedsAttention/CutoverUnknown
        // for bounded inspection and never resume the source. Hints and
        // handles stay intact until send success/cutover is proven or an
        // operator resolves the record.
        if record.send_invoked_at.is_some() {
            let failure = RuntimeFailure::MigrationCutoverUnknown;
            warn!(
                migration_id = migration_id.as_str(),
                operation_id = op_id,
                code = failure.code(),
                "source send-invoked marker is already set without durable cutover proof; refusing a second send and parking for inspection"
            );
            return Err(self
                .park_migration_needs_attention(
                    &authority,
                    &migration_id,
                    MigrationRole::Source,
                    &operation_id,
                    failure.code(),
                    "source send-invoked marker is already set without durable cutover proof; refusing a second send (inspection required, source must not resume)"
                        .to_string(),
                    failure,
                    true,
                )
                .await);
        }

        // Safe point before any intent: a pre-send cancel rolls back with no
        // side effect and a deterministic refusal.
        let pending_cancel = match authority
            .pending_migration_cancellation(operation_id.clone())
            .await
        {
            Ok(cancel) => cancel,
            Err(error) => {
                return Err(self
                    .cancellation_poll_authority_failure(
                        &authority,
                        &migration_id,
                        MigrationRole::Source,
                        &operation_id,
                        "source pre-intent cancellation poll",
                        &error,
                    )
                    .await);
            }
        };
        if let Some(cancel) = pending_cancel {
            let rollback = if record.intent_recorded_at.is_some() {
                authority
                    .clear_migration_source_intent_pre_send(
                        migration_id.clone(),
                        operation_id.clone(),
                        "cancelled_pre_send".to_string(),
                    )
                    .await
            } else {
                authority
                    .record_migration_rolled_back(
                        migration_id.clone(),
                        MigrationRole::Source,
                        operation_id.clone(),
                        "cancelled_pre_send".to_string(),
                    )
                    .await
            };
            if let Err(error) = rollback {
                let (kind, detail) = Self::migration_authority_error_class(&error);
                warn!(
                    migration_id = migration_id.as_str(),
                    operation_id = op_id,
                    kind,
                    detail = %detail,
                    "source pre-send cancellation rollback transition failed; failing closed without consuming cancellation"
                );
                let _ = self
                    .record_migration_attention(
                        &authority,
                        &migration_id,
                        MigrationRole::Source,
                        &operation_id,
                        RuntimeFailure::Ambiguous.code(),
                        format!(
                            "source pre-send cancellation rollback failed ({kind}): {detail}; cancellation remains pending"
                        ),
                    )
                    .await;
                return Err(RuntimeFailure::Ambiguous);
            }
            self.run_migration_pre_send_cancellation_gate().await;
            if let Err(error) = authority
                .consume_migration_cancellation(
                    cancel.operation_id,
                    operation_id.clone(),
                    MigrationCancellationOutcome::PreSendRollback,
                )
                .await
            {
                let (kind, detail) = Self::migration_authority_error_class(&error);
                warn!(
                    migration_id = migration_id.as_str(),
                    operation_id = op_id,
                    kind,
                    detail = %detail,
                    "source pre-send rollback persisted (terminal record intact) but cancellation consumption failed; returning non-terminal ambiguity for replay retry"
                );
                return Err(RuntimeFailure::Ambiguous);
            }
            return Err(RuntimeFailure::MigrationPreconditionFailed);
        }

        // Re-validate the live definition's storage contract and source
        // running state before any durable intent or hypervisor call.
        let definition = match authority.vm(vm_id.clone()).await {
            Ok(definition) => definition,
            Err(error) => {
                return Err(self
                    .early_migration_authority_failure(
                        &authority,
                        &migration_id,
                        MigrationRole::Source,
                        &operation_id,
                        "source vm definition read",
                        &error,
                    )
                    .await);
            }
        };
        let live_state = match self.adapter.get_vm_state(vm_id.as_str()).await {
            Ok(state) if state.eq_ignore_ascii_case("running") => Ok(()),
            Ok(state) => Err(Self::migration_precondition(
                "MIGRATION_VM_UNHEALTHY",
                format!(
                    "source vm {} is not running (state {state})",
                    vm_id.as_str()
                ),
            )),
            Err(error) => Err(Self::migration_precondition(
                "MIGRATION_VM_UNHEALTHY",
                format!("source vm {} state probe failed: {error}", vm_id.as_str()),
            )),
        };
        let mut preflight = live_state
            .and_then(|()| self.validate_migration_definition(&definition))
            .and_then(|()| self.validate_source_applied_disk_spec(vm_id.as_str(), &definition))
            .and_then(|()| self.validate_source_applied_balloon_spec(vm_id.as_str(), &definition))
            .and_then(|()| self.validate_source_applied_hugepage_spec(vm_id.as_str(), &definition));
        if preflight.is_ok() {
            preflight = match self.adapter.vm_info(vm_id.as_str()).await {
                Ok(info) => restore_marker::validate_live_platform_matches_identity(
                    info.platform.as_ref(),
                    vm_id.as_str(),
                    definition.platform.as_ref(),
                )
                .map_err(|reason| {
                    Self::migration_precondition(
                        "MIGRATION_PRECONDITION_FAILED",
                        format!(
                            "source vm {} live platform identity mismatch: {reason}",
                            vm_id.as_str()
                        ),
                    )
                }),
                Err(error) => Err(Self::migration_precondition(
                    "MIGRATION_PRECONDITION_FAILED",
                    format!(
                        "source vm {} live platform identity probe failed: {error}",
                        vm_id.as_str()
                    ),
                )),
            };
        }
        // ADR-056: validate the transport-security contract and materialize
        // the confined role snapshot before any durable source intent.
        let mut migration_tls_dir: Option<PathBuf> = None;
        if preflight.is_ok() {
            match self
                .materialize_migration_tls_snapshot(
                    &vm_id,
                    &migration_id,
                    MigrationRole::Source,
                    &receiver_url,
                    stream_security,
                    &migration_tls_ca_sha256,
                )
                .await
            {
                Ok(dir) => migration_tls_dir = dir,
                Err(error) => preflight = Err(error),
            }
        }
        if let Err(error) = preflight {
            let (code, reason) = Self::migration_error_record(&error);
            let (stage, classification) = Self::migration_tls_log_fields(&error);
            warn!(
                vm_id = vm_id.as_str(),
                operation_id = op_id,
                migration_id = migration_id.as_str(),
                role = "source",
                peer = %receiver_url,
                stage,
                classification,
                code = %code,
                reason = %reason,
                "source migration preflight refused"
            );
            let mapped = Self::map_migration_pre_send_err(error);
            return Err(self
                .refuse_migration_or_park(
                    &authority,
                    &migration_id,
                    MigrationRole::Source,
                    &operation_id,
                    &code,
                    reason,
                    mapped,
                )
                .await);
        }

        // Durable source intent commits before send.
        if let Err(error) = authority
            .record_migration_source_intent(migration_id.clone(), operation_id.clone(), None)
            .await
        {
            self.cleanup_migration_tls_snapshot(
                migration_tls_dir.as_deref(),
                MigrationRole::Source,
            )
            .await;
            return Err(self
                .early_migration_authority_failure(
                    &authority,
                    &migration_id,
                    MigrationRole::Source,
                    &operation_id,
                    "source pre-send intent transition",
                    &error,
                )
                .await);
        }

        // Re-check cancellation after intent, still strictly before send.
        let pending_cancel = match authority
            .pending_migration_cancellation(operation_id.clone())
            .await
        {
            Ok(cancel) => cancel,
            Err(error) => {
                self.cleanup_migration_tls_snapshot(
                    migration_tls_dir.as_deref(),
                    MigrationRole::Source,
                )
                .await;
                return Err(self
                    .cancellation_poll_authority_failure(
                        &authority,
                        &migration_id,
                        MigrationRole::Source,
                        &operation_id,
                        "source post-intent pre-send cancellation poll",
                        &error,
                    )
                    .await);
            }
        };
        if let Some(cancel) = pending_cancel {
            if let Err(error) = authority
                .clear_migration_source_intent_pre_send(
                    migration_id.clone(),
                    operation_id.clone(),
                    "cancelled_pre_send".to_string(),
                )
                .await
            {
                let (kind, detail) = Self::migration_authority_error_class(&error);
                warn!(
                    migration_id = migration_id.as_str(),
                    operation_id = op_id,
                    kind,
                    detail = %detail,
                    "failed to clear source intent after pre-send cancellation"
                );
                let _ = self
                    .record_migration_attention(
                        &authority,
                        &migration_id,
                        MigrationRole::Source,
                        &operation_id,
                        RuntimeFailure::Ambiguous.code(),
                        format!(
                            "source intent clear after pre-send cancellation failed ({kind}): {detail}"
                        ),
                    )
                    .await;
                self.cleanup_migration_tls_snapshot(
                    migration_tls_dir.as_deref(),
                    MigrationRole::Source,
                )
                .await;
                return Err(RuntimeFailure::Ambiguous);
            }
            self.run_migration_pre_send_cancellation_gate().await;
            if let Err(error) = authority
                .consume_migration_cancellation(
                    cancel.operation_id,
                    operation_id.clone(),
                    MigrationCancellationOutcome::PreSendRollback,
                )
                .await
            {
                let (kind, detail) = Self::migration_authority_error_class(&error);
                warn!(
                    migration_id = migration_id.as_str(),
                    operation_id = op_id,
                    kind,
                    detail = %detail,
                    "source pre-send rollback persisted (terminal record intact) but cancellation consumption failed; returning non-terminal ambiguity for replay retry"
                );
                self.cleanup_migration_tls_snapshot(
                    migration_tls_dir.as_deref(),
                    MigrationRole::Source,
                )
                .await;
                return Err(RuntimeFailure::Ambiguous);
            }
            self.cleanup_migration_tls_snapshot(
                migration_tls_dir.as_deref(),
                MigrationRole::Source,
            )
            .await;
            return Err(RuntimeFailure::MigrationPreconditionFailed);
        }

        // Durable send-invoked marker commits before invoking send. If the
        // marker cannot commit, send is never invoked and the pre-send intent
        // is rolled back so the source stays startable.
        if let Err(error) = authority
            .record_migration_send_invoked(migration_id.clone(), operation_id.clone(), None)
            .await
        {
            let mapped = Self::map_migration_authority_error(error);
            if let Err(clear_error) = authority
                .clear_migration_source_intent_pre_send(
                    migration_id.clone(),
                    operation_id.clone(),
                    "send_marker_not_committed".to_string(),
                )
                .await
            {
                let (kind, detail) = Self::migration_authority_error_class(&clear_error);
                warn!(
                    migration_id = migration_id.as_str(),
                    error = %clear_error,
                    kind,
                    detail = %detail,
                    "send marker failed and pre-send intent rollback also failed; keeping the fence"
                );
                self.cleanup_migration_tls_snapshot(
                    migration_tls_dir.as_deref(),
                    MigrationRole::Source,
                )
                .await;
                return Err(self
                    .early_migration_authority_failure(
                        &authority,
                        &migration_id,
                        MigrationRole::Source,
                        &operation_id,
                        "source send-marker transition with pre-send intent rollback",
                        &clear_error,
                    )
                    .await);
            }
            self.run_migration_pre_send_cancellation_gate().await;
            if let Err(consume_error) = self
                .consume_pending_cancellation_authority(
                    &authority,
                    &operation_id,
                    MigrationCancellationOutcome::PreSendRollback,
                )
                .await
            {
                let (kind, detail) = Self::migration_authority_error_class(&consume_error);
                warn!(
                    migration_id = migration_id.as_str(),
                    operation_id = op_id,
                    kind,
                    detail = %detail,
                    "source send marker failed and pre-send intent rollback persisted (terminal record intact), but pending cancellation drain failed; returning non-terminal ambiguity for replay retry"
                );
                self.cleanup_migration_tls_snapshot(
                    migration_tls_dir.as_deref(),
                    MigrationRole::Source,
                )
                .await;
                return Err(RuntimeFailure::Ambiguous);
            }
            self.cleanup_migration_tls_snapshot(
                migration_tls_dir.as_deref(),
                MigrationRole::Source,
            )
            .await;
            return Err(mapped);
        }

        info!(
            vm_id = vm_id.as_str(),
            migration_id = migration_id.as_str(),
            operation_id = op_id,
            receiver_url = %receiver_url,
            "source migration: invoking send_migration once after durable intent/send markers"
        );
        let send_adapter = Arc::clone(&self.adapter);
        let send_vm_id = vm_id.as_str().to_string();
        let send_receiver_url = receiver_url.clone();
        let send_op_id = op_id.to_string();
        let send_migration_id = migration_id.as_str().to_string();
        let send_tls_dir = migration_tls_dir
            .as_ref()
            .and_then(|path| path.to_str().map(str::to_string));
        let send_result = match tokio::spawn(async move {
            send_adapter
                .send_migration(
                    &send_vm_id,
                    &send_receiver_url,
                    &send_options,
                    send_tls_dir.as_deref(),
                    Some(&send_op_id),
                    Some(&send_migration_id),
                )
                .await
        })
        .await
        {
            Ok(result) => result,
            Err(join_error) => Err(ChvError::OutcomeUnknown {
                operation: format!("send-migration for vm {}", vm_id.as_str()),
                reason: format!("send migration task failed: {join_error}"),
            }),
        };

        match send_result {
            Ok(()) => {
                // #1395: the send succeeded, so the CP is handing the volume to
                // the destination at E+1. Retire this source node's stale E
                // hints/local handles BEFORE cutover-proof persistence so even
                // a NeedsAttention persistence failure cannot leave renewal
                // reacting to NFS_LEASE_STALE or a lingering source handle.
                self.retire_source_migration_volumes(
                    &vm_id,
                    operation_id.as_str(),
                    "source send success",
                )
                .await;
                // Persist cutover proof before consuming any pending
                // cancellation as a forward completion: if this write fails,
                // the cancellation is burned as NeedsAttention below instead
                // of being silently treated as forward-complete.
                if let Err(error) = authority
                    .record_migration_cutover_observed(
                        migration_id.clone(),
                        operation_id.clone(),
                        None,
                    )
                    .await
                {
                    let (kind, detail) = Self::migration_authority_error_class(&error);
                    warn!(
                        migration_id = migration_id.as_str(),
                        operation_id = op_id,
                        kind,
                        detail = %detail,
                        "send_migration succeeded but cutover proof could not be persisted; parking NeedsAttention without resume"
                    );
                    let failure = RuntimeFailure::MigrationCutoverUnknown;
                    return Err(self
                        .park_migration_needs_attention(
                            &authority,
                            &migration_id,
                            MigrationRole::Source,
                            &operation_id,
                            failure.code(),
                            format!(
                                "send_migration succeeded but durable cutover proof was not recorded ({kind}): {detail}"
                            ),
                            failure,
                            true,
                        )
                        .await);
                }
                if let Err(error) = authority
                    .record_migration_source_completed(
                        migration_id.clone(),
                        operation_id.clone(),
                        None,
                    )
                    .await
                {
                    let (kind, detail) = Self::migration_authority_error_class(&error);
                    warn!(
                        migration_id = migration_id.as_str(),
                        operation_id = op_id,
                        kind,
                        detail = %detail,
                        "source cutover proof persisted but terminal completion failed; parking NeedsAttention with forward-completion replay"
                    );
                    let failure = RuntimeFailure::MigrationCutoverUnknown;
                    return Err(self
                        .park_migration_needs_attention(
                            &authority,
                            &migration_id,
                            MigrationRole::Source,
                            &operation_id,
                            failure.code(),
                            format!(
                                "source cutover observed but terminal completion was not recorded ({kind}): {detail}"
                            ),
                            failure,
                            true,
                        )
                        .await);
                }
                self.run_migration_completed_cancellation_gate().await;
                if let Err(error) = self
                    .consume_pending_cancellation_authority(
                        &authority,
                        &operation_id,
                        MigrationCancellationOutcome::PostSendForward,
                    )
                    .await
                {
                    let (kind, detail) = Self::migration_authority_error_class(&error);
                    warn!(
                        migration_id = migration_id.as_str(),
                        operation_id = op_id,
                        kind,
                        detail = %detail,
                        "source migration completed but pending cancellation consumption failed; replay will retry"
                    );
                    return Err(RuntimeFailure::MigrationCutoverUnknown);
                }
                self.persist_observed_power_state(vm_id.as_str(), ObservedPowerState::Stopped)
                    .await;
                // ADR-056 §3: the source TLS snapshot may be removed only after
                // clean terminal success and after the VMM's send has fully
                // returned. Every earlier return keeps it for replay/audit.
                self.cleanup_migration_tls_snapshot(
                    migration_tls_dir.as_deref(),
                    MigrationRole::Source,
                )
                .await;
                Ok(None)
            }
            Err(ChvError::MigrationSourceResumed { .. }) => {
                // Consume pending cancellation before committing the terminal
                // resumed proof so a cancellation-authority failure keeps the
                // durable source intent/fence closed. Only return the terminal
                // `MigrationSourceResumed` after both the cancellation drain
                // and the durable resumed transition succeed.
                self.run_migration_completed_cancellation_gate().await;
                if let Err(error) = self
                    .consume_pending_cancellation_authority(
                        &authority,
                        &operation_id,
                        MigrationCancellationOutcome::NeedsAttention,
                    )
                    .await
                {
                    let (kind, detail) = Self::migration_authority_error_class(&error);
                    warn!(
                        migration_id = migration_id.as_str(),
                        operation_id = op_id,
                        kind,
                        detail = %detail,
                        "typed source-resumed proof received but pending cancellation consumption failed; keeping the source fence closed"
                    );
                    let failure = RuntimeFailure::Ambiguous;
                    return Err(self
                        .park_migration_needs_attention(
                            &authority,
                            &migration_id,
                            MigrationRole::Source,
                            &operation_id,
                            failure.code(),
                            format!(
                                "typed source-resumed proof received but pending cancellation consumption failed ({kind}): {detail}; source fence remains closed and operator inspection is required"
                            ),
                            failure,
                            false,
                        )
                        .await);
                }
                if let Err(error) = authority
                    .record_migration_source_resumed(migration_id.clone(), operation_id.clone())
                    .await
                {
                    let (kind, detail) = Self::migration_authority_error_class(&error);
                    warn!(
                        migration_id = migration_id.as_str(),
                        operation_id = op_id,
                        kind,
                        detail = %detail,
                        "typed source-resumed proof could not be persisted; keeping the fence closed"
                    );
                    let failure = RuntimeFailure::Ambiguous;
                    return Err(self
                        .park_migration_needs_attention(
                            &authority,
                            &migration_id,
                            MigrationRole::Source,
                            &operation_id,
                            failure.code(),
                            format!(
                                "typed source-resumed proof could not be persisted ({kind}): {detail}; keeping the source fence closed and source unresumed"
                            ),
                            failure,
                            false,
                        )
                        .await);
                }
                self.persist_observed_power_state(vm_id.as_str(), ObservedPowerState::Running)
                    .await;
                // ADR-056 audit fix: only clean `Ok(())` terminal success
                // removes the source TLS snapshot. `MigrationSourceResumed` is
                // a non-success outcome, so retain it for inspection/cleanup
                // while the source record/fence may still be referenced.
                Err(RuntimeFailure::MigrationSourceResumed)
            }
            Err(ChvError::MigrationTimeoutCanceled { .. }) => {
                // Issue #1247: a timeout under CHV's `Cancel` strategy is a
                // definite source-still-running outcome. Cloud Hypervisor
                // stopped the transfer and resumed the source; consume pending
                // cancellation and persist the distinct durable proof exactly
                // like the source-resumed proof before returning the typed
                // terminal failure (never OutcomeUnknown/NeedsAttention).
                self.run_migration_completed_cancellation_gate().await;
                if let Err(error) = self
                    .consume_pending_cancellation_authority(
                        &authority,
                        &operation_id,
                        MigrationCancellationOutcome::NeedsAttention,
                    )
                    .await
                {
                    let (kind, detail) = Self::migration_authority_error_class(&error);
                    warn!(
                        migration_id = migration_id.as_str(),
                        operation_id = op_id,
                        kind,
                        detail = %detail,
                        "typed timeout-canceled source proof received but pending cancellation consumption failed; keeping the source fence closed"
                    );
                    let failure = RuntimeFailure::Ambiguous;
                    return Err(self
                        .park_migration_needs_attention(
                            &authority,
                            &migration_id,
                            MigrationRole::Source,
                            &operation_id,
                            failure.code(),
                            format!(
                                "typed timeout-canceled source proof received but pending cancellation consumption failed ({kind}): {detail}; source fence remains closed and operator inspection is required"
                            ),
                            failure,
                            false,
                        )
                        .await);
                }
                if let Err(error) = authority
                    .record_migration_timeout_canceled(migration_id.clone(), operation_id.clone())
                    .await
                {
                    let (kind, detail) = Self::migration_authority_error_class(&error);
                    warn!(
                        migration_id = migration_id.as_str(),
                        operation_id = op_id,
                        kind,
                        detail = %detail,
                        "typed timeout-canceled source proof could not be persisted; keeping the fence closed"
                    );
                    let failure = RuntimeFailure::Ambiguous;
                    return Err(self
                        .park_migration_needs_attention(
                            &authority,
                            &migration_id,
                            MigrationRole::Source,
                            &operation_id,
                            failure.code(),
                            format!(
                                "typed timeout-canceled source proof could not be persisted ({kind}): {detail}; keeping the source fence closed and source unresumed"
                            ),
                            failure,
                            false,
                        )
                        .await);
                }
                self.persist_observed_power_state(vm_id.as_str(), ObservedPowerState::Running)
                    .await;
                // ADR-056 audit fix: only clean `Ok(())` terminal success
                // removes the source TLS snapshot. `MigrationTimeoutCanceled`
                // is a non-success outcome and retains it.
                Err(RuntimeFailure::MigrationTimeoutCanceled)
            }
            Err(ChvError::Precondition { code, reason })
                if code == chv_common::migration_tls::MIGRATION_TLS_HANDSHAKE_FAILED =>
            {
                // ADR-056 §6: the process adapter mapped a TLS handshake
                // failure to this typed precondition only after observing the
                // source VM running through `vm.counters`. Roll back the
                // source intent durably, leave the source Running, retain the
                // TLS snapshot for inspection (non-success), and return the
                // terminal typed failure without a resend.
                warn!(
                    vm_id = vm_id.as_str(),
                    migration_id = migration_id.as_str(),
                    operation_id = op_id,
                    role = "source",
                    peer = %receiver_url,
                    stage = "tls_handshake",
                    classification = Self::migration_tls_log_fields(
                        &ChvError::Precondition {
                            code: code.clone(),
                            reason: reason.clone(),
                        }
                    )
                    .1,
                    reason = %reason,
                    "source migration TLS handshake failed with observed source-running proof; rolling back source intent"
                );
                self.run_migration_completed_cancellation_gate().await;
                if let Err(error) = self
                    .consume_pending_cancellation_authority(
                        &authority,
                        &operation_id,
                        MigrationCancellationOutcome::NeedsAttention,
                    )
                    .await
                {
                    let (kind, detail) = Self::migration_authority_error_class(&error);
                    warn!(
                        migration_id = migration_id.as_str(),
                        operation_id = op_id,
                        kind,
                        detail = %detail,
                        "typed TLS handshake failure proof received but pending cancellation consumption failed; keeping the source fence closed"
                    );
                    let failure = RuntimeFailure::Ambiguous;
                    return Err(self
                        .park_migration_needs_attention(
                            &authority,
                            &migration_id,
                            MigrationRole::Source,
                            &operation_id,
                            failure.code(),
                            format!(
                                "typed TLS handshake failure proof received but pending cancellation consumption failed ({kind}): {detail}; source fence remains closed and operator inspection is required"
                            ),
                            failure,
                            false,
                        )
                        .await);
                }
                if let Err(error) = authority
                    .record_migration_tls_handshake_failed(
                        migration_id.clone(),
                        operation_id.clone(),
                    )
                    .await
                {
                    let (kind, detail) = Self::migration_authority_error_class(&error);
                    warn!(
                        migration_id = migration_id.as_str(),
                        operation_id = op_id,
                        kind,
                        detail = %detail,
                        "typed TLS handshake failure proof could not be persisted; keeping the fence closed"
                    );
                    let failure = RuntimeFailure::Ambiguous;
                    return Err(self
                        .park_migration_needs_attention(
                            &authority,
                            &migration_id,
                            MigrationRole::Source,
                            &operation_id,
                            failure.code(),
                            format!(
                                "typed TLS handshake failure proof could not be persisted ({kind}): {detail}; keeping the source fence closed and source unresumed"
                            ),
                            failure,
                            false,
                        )
                        .await);
                }
                self.persist_observed_power_state(vm_id.as_str(), ObservedPowerState::Running)
                    .await;
                // ADR-056 §3: only clean `Ok(())` terminal success removes the
                // source TLS snapshot; non-success retains it.
                Err(RuntimeFailure::MigrationTlsHandshakeFailed)
            }
            Err(error) => {
                let failure = RuntimeFailure::MigrationCutoverUnknown;
                let (stage, classification) = Self::migration_tls_log_fields(&error);
                if stage != "-" {
                    warn!(
                        vm_id = vm_id.as_str(),
                        migration_id = migration_id.as_str(),
                        operation_id = op_id,
                        role = "source",
                        peer = %receiver_url,
                        stage,
                        classification,
                        code = Self::migration_error_code(&error),
                        error = ?error,
                        "source migration TLS failure after send invocation"
                    );
                }
                let detail = match &error {
                    ChvError::OutcomeUnknown { .. } | ChvError::Timeout { .. } => {
                        format!("send_migration outcome unknown after invocation: {error:?}")
                    }
                    _ => format!(
                        "send_migration failed after invocation without source-resumed proof: {error:?}"
                    ),
                };
                warn!(
                    vm_id = vm_id.as_str(),
                    migration_id = migration_id.as_str(),
                    operation_id = op_id,
                    role = "source",
                    peer = %receiver_url,
                    stage,
                    classification,
                    code = failure.code(),
                    error = ?error,
                    "post-send migration outcome is not proven; parking in NeedsAttention and never resuming source"
                );
                Err(self
                    .park_migration_needs_attention(
                        &authority,
                        &migration_id,
                        MigrationRole::Source,
                        &operation_id,
                        failure.code(),
                        detail,
                        failure,
                        true,
                    )
                    .await)
            }
        }
    }

    /// Execute the destination role of a shared-storage-memory migration.
    ///
    /// The standby VMM is created serial-off with no boot and opens every
    /// volume through the non-writable standby/ticket seam. Receive runs once;
    /// activation/promotion is observed only after CP activation, never
    /// self-promoted before it. Running-without-activation fails closed into
    /// NeedsAttention/ActivationFailed and is never rolled back.
    /// Check for a pending cancellation after the durable receiver-ready
    /// boundary (or after cutover). A pending marker or authority poll error
    /// parks durable NeedsAttention and returns the non-terminal failure; no
    /// destructive cleanup or resume is ever performed.
    async fn post_cutover_cancellation_failure(
        &self,
        authority: &AuthorityHandle,
        migration_id: &MigrationId,
        operation_id: &cellhv_core_types::OperationId,
        cancelled_reason: &str,
        poll_context: &str,
    ) -> Option<RuntimeFailure> {
        match authority
            .pending_migration_cancellation(operation_id.clone())
            .await
        {
            Ok(Some(_)) => Some(
                self.park_migration_needs_attention(
                    authority,
                    migration_id,
                    MigrationRole::Destination,
                    operation_id,
                    RuntimeFailure::MigrationCutoverUnknown.code(),
                    cancelled_reason.to_string(),
                    RuntimeFailure::MigrationCutoverUnknown,
                    true,
                )
                .await,
            ),
            Ok(None) => None,
            Err(error) => Some(
                self.handle_post_cutover_authority_failure(
                    authority,
                    migration_id,
                    MigrationRole::Destination,
                    operation_id,
                    poll_context,
                    &error,
                    RuntimeFailure::MigrationCutoverUnknown,
                    false,
                )
                .await,
            ),
        }
    }

    /// Re-verify CP promotion and the running destination state before
    /// forward-completing a destination record whose durable
    /// `receive_completed_at` + `activation_observed_at` proof survived a
    /// crash/failure of the final activated transition.
    async fn verify_destination_activation_for_forward_completion(
        &self,
        authority: &AuthorityHandle,
        migration_id: &MigrationId,
        operation_id: &cellhv_core_types::OperationId,
        definition: &VmDefinition,
        vm_id: &str,
        op_id: &str,
    ) -> Result<(), ForwardCompletionVerificationError> {
        let volume_ids: Vec<String> = definition
            .storage
            .iter()
            .map(|storage| storage.storage_ref.clone())
            .collect();
        if volume_ids.is_empty() {
            return Err(ForwardCompletionVerificationError::Failed(
                "destination has no standby volume to verify activation".to_string(),
            ));
        }
        let deadline = tokio::time::Instant::now() + self.migration_activation_timeout;
        let mut promoted = vec![false; volume_ids.len()];
        let mut last_promotion_error: Option<String> = None;
        loop {
            let mut all_promoted = true;
            for (index, volume_id) in volume_ids.iter().enumerate() {
                if promoted[index] {
                    continue;
                }
                match self
                    .resources
                    .promote_standby_volume(volume_id, Some(op_id))
                    .await
                {
                    Ok(true) => {
                        promoted[index] = true;
                        last_promotion_error = None;
                    }
                    Ok(false) => all_promoted = false,
                    Err(error) => {
                        last_promotion_error = Some(format!(
                            "standby activation promotion for volume {volume_id} failed: {error}"
                        ));
                        all_promoted = false;
                    }
                }
            }
            if all_promoted {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(ForwardCompletionVerificationError::Failed(
                    match last_promotion_error {
                        Some(error) => format!(
                        "CP activation was not re-observed before the bounded deadline: {error}"
                    ),
                        None => "CP activation was not re-observed before the bounded deadline"
                            .to_string(),
                    },
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // #1395: only after every volume promotion returned Promoted, confirm
        // the destination's promoted write grant rewrites the export witness
        // held@E -> held@E+1 (idempotent lease-bearing open). Failure blocks
        // forward completion and retries until the same bounded deadline.
        let mut confirmed = vec![false; volume_ids.len()];
        let mut last_confirmation_error: Option<String> = None;
        loop {
            if let Some(failure) = self
                .post_cutover_cancellation_failure(
                    authority,
                    migration_id,
                    operation_id,
                    "cancelled while waiting for promoted standby witness confirmation; forward completion not proven",
                    "destination cancellation poll while waiting for promoted standby witness confirmation during forward completion",
                )
                .await
            {
                return Err(ForwardCompletionVerificationError::Cancellation(failure));
            }
            let mut all_confirmed = true;
            for (index, volume_id) in volume_ids.iter().enumerate() {
                if confirmed[index] {
                    continue;
                }
                match self
                    .resources
                    .confirm_promoted_standby_volume(volume_id, Some(op_id))
                    .await
                {
                    Ok(()) => {
                        confirmed[index] = true;
                        last_confirmation_error = None;
                    }
                    Err(error) => {
                        last_confirmation_error = Some(format!(
                            "promoted standby witness confirmation for volume {volume_id} failed: {error}"
                        ));
                        all_confirmed = false;
                    }
                }
            }
            if all_confirmed {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(ForwardCompletionVerificationError::Failed(match last_confirmation_error {
                    Some(error) => format!(
                        "promoted standby witness was not confirmed before the bounded deadline: {error}"
                    ),
                    None => "promoted standby witness was not confirmed before the bounded deadline"
                        .to_string(),
                }));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        match self.adapter.get_vm_state(vm_id).await {
            Ok(state) if state.eq_ignore_ascii_case("running") => Ok(()),
            Ok(state) => Err(ForwardCompletionVerificationError::Failed(format!(
                "destination is not running after activation re-verification: {state}"
            ))),
            Err(error) => Err(ForwardCompletionVerificationError::Failed(format!(
                "destination running-state probe failed during forward completion: {error}"
            ))),
        }
    }

    /// Execute the destination role of a shared-storage-memory migration.
    ///
    /// The standby VMM is created serial-off with no boot and opens every
    /// volume through the non-writable standby/ticket seam. Receive runs once;
    /// activation/promotion is observed only after CP activation, never
    /// self-promoted before it. Running-without-activation fails closed into
    /// NeedsAttention/ActivationFailed and is never rolled back.
    async fn migrate_vm_destination(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        let (authority, request) = self
            .load_migration_request(operation, MigrationRole::Destination)
            .await?;
        let CoreMigrationRequest {
            migration_id,
            vm_id,
            receiver_url,
            record,
            destination_vm_definition,
            send_options: _,
            stream_security,
            migration_tls_ca_sha256,
        } = request;
        let operation_id = operation.operation.id.clone();
        if record.terminal_at.is_some() {
            if record.local_phase == MigrationPhase::Completed {
                let result = self
                    .drain_completed_migration_cancellation(&authority, &operation_id)
                    .await;
                if result.is_ok() {
                    self.persist_observed_power_state(vm_id.as_str(), ObservedPowerState::Running)
                        .await;
                }
                return result;
            }
            self.drain_terminal_pre_send_migration_cancellation(&authority, &operation_id, &record)
                .await?;
            return Err(Self::source_requested_failure(&record));
        }
        if !record.active {
            return Err(Self::source_requested_failure(&record));
        }

        // Durable activation proofs permit idempotent forward completion on
        // replay even when the record was parked in NeedsAttention or the
        // final activated transition failed. Re-verify promotion/running
        // state, record activation terminal, then drain any post-cutover
        // cancellation as a forward completion. No cleanup or receive is ever
        // repeated.
        if record.receive_completed_at.is_some() && record.activation_observed_at.is_some() {
            let live_definition = match authority.vm(vm_id.clone()).await {
                Ok(definition) => definition,
                Err(error) => {
                    return Err(self
                        .handle_post_cutover_authority_failure(
                            &authority,
                            &migration_id,
                            MigrationRole::Destination,
                            &operation_id,
                            "destination forward-completion definition read",
                            &error,
                            RuntimeFailure::MigrationCutoverUnknown,
                            true,
                        )
                        .await);
                }
            };
            let definition = match destination_vm_definition.as_ref() {
                None => live_definition,
                Some(request_definition) => {
                    match self
                        .verify_staged_destination_definition(
                            &authority,
                            &migration_id,
                            &vm_id,
                            &operation_id,
                            request_definition,
                            &live_definition,
                        )
                        .await
                    {
                        Ok(staged) => staged,
                        Err(DestinationStagingError::Authority(error)) => {
                            return Err(self
                                .handle_post_cutover_authority_failure(
                                    &authority,
                                    &migration_id,
                                    MigrationRole::Destination,
                                    &operation_id,
                                    "destination forward-completion staging provenance read",
                                    &error,
                                    RuntimeFailure::MigrationCutoverUnknown,
                                    true,
                                )
                                .await);
                        }
                        Err(DestinationStagingError::Invalid(error)) => {
                            let reason = format!(
                                "destination forward-completion staged definition verification failed: {error}"
                            );
                            warn!(
                                vm_id = vm_id.as_str(),
                                migration_id = migration_id.as_str(),
                                operation_id = op_id,
                                reason = %reason,
                                "destination forward-completion staged definition verification failed; parking NeedsAttention without cleanup"
                            );
                            return Err(self
                                .park_migration_needs_attention(
                                    &authority,
                                    &migration_id,
                                    MigrationRole::Destination,
                                    &operation_id,
                                    RuntimeFailure::MigrationCutoverUnknown.code(),
                                    reason,
                                    RuntimeFailure::MigrationCutoverUnknown,
                                    true,
                                )
                                .await);
                        }
                    }
                }
            };
            match self
                .verify_destination_activation_for_forward_completion(
                    &authority,
                    &migration_id,
                    &operation_id,
                    &definition,
                    vm_id.as_str(),
                    op_id,
                )
                .await
            {
                Ok(()) => {}
                Err(ForwardCompletionVerificationError::Cancellation(failure)) => {
                    return Err(failure);
                }
                Err(ForwardCompletionVerificationError::Failed(reason)) => {
                    warn!(
                        vm_id = vm_id.as_str(),
                        migration_id = migration_id.as_str(),
                        operation_id = op_id,
                        reason = %reason,
                        "destination activation forward-completion re-verification failed; parking NeedsAttention without cleanup"
                    );
                    return Err(self
                        .park_migration_needs_attention(
                            &authority,
                            &migration_id,
                            MigrationRole::Destination,
                            &operation_id,
                            RuntimeFailure::MigrationActivationFailed.code(),
                            reason,
                            RuntimeFailure::MigrationActivationFailed,
                            true,
                        )
                        .await);
                }
            }
            self.persist_observed_power_state(vm_id.as_str(), ObservedPowerState::Running)
                .await;
            let completion = if record.local_phase == MigrationPhase::NeedsAttention {
                authority
                    .resolve_migration_needs_attention_forward_complete(
                        migration_id.clone(),
                        MigrationRole::Destination,
                        operation_id.clone(),
                        "destination forward completion re-verified durable receive-completed and activation-observed proofs and running activation".to_string(),
                    )
                    .await
            } else {
                authority
                    .record_migration_activated(migration_id.clone(), operation_id.clone(), None)
                    .await
            };
            if let Err(error) = completion {
                return Err(self
                    .handle_post_cutover_authority_failure(
                        &authority,
                        &migration_id,
                        MigrationRole::Destination,
                        &operation_id,
                        "destination forward-completion activated/resolved transition",
                        &error,
                        RuntimeFailure::MigrationCutoverUnknown,
                        true,
                    )
                    .await);
            }
            if let Err(error) = self
                .consume_pending_cancellation_authority(
                    &authority,
                    &operation_id,
                    MigrationCancellationOutcome::PostSendForward,
                )
                .await
            {
                let (kind, detail) = Self::migration_authority_error_class(&error);
                warn!(
                    migration_id = migration_id.as_str(),
                    operation_id = op_id,
                    kind,
                    detail = %detail,
                    "destination forward completion succeeded but pending cancellation drain failed; replay will retry"
                );
                return Err(RuntimeFailure::MigrationCutoverUnknown);
            }
            return Ok(None);
        }

        // An active CleanupPending record is the durable pre-send cleanup
        // window. A restart has no in-memory handle state and cannot prove
        // which resources were already released, so fail closed to durable
        // NeedsAttention/Ambiguous without blind cleanup, terminal refusal,
        // resume, or cancellation consumption.
        if record.local_phase == MigrationPhase::CleanupPending {
            let failure = RuntimeFailure::Ambiguous;
            let reason = format!(
                "destination replay found an active cleanup_pending record (code {:?}, reason {:?}); cleanup is unproven, no blind cleanup or terminal refusal performed, operator inspection is required",
                record.refusal_code, record.refusal_reason
            );
            warn!(
                vm_id = vm_id.as_str(),
                migration_id = migration_id.as_str(),
                operation_id = op_id,
                refusal_code = ?record.refusal_code,
                "destination replay encountered active cleanup_pending; failing closed to NeedsAttention without cleanup or cancellation consumption"
            );
            return Err(self
                .park_migration_needs_attention(
                    &authority,
                    &migration_id,
                    MigrationRole::Destination,
                    &operation_id,
                    failure.code(),
                    reason,
                    failure,
                    false,
                )
                .await);
        }

        // Any other destination progress beyond the fresh `Accepted` state
        // means local standby/receiver/cutover effects may exist. A replay or
        // restart has no in-memory Cloud Hypervisor task handle, so it must
        // fail closed to NeedsAttention/InspectRequired: never treat a
        // possible standby as a fresh destination conflict, and never
        // cleanup/delete a destination that may be the running guest.
        if record.local_phase != MigrationPhase::Accepted
            || record.receiver_ready_at.is_some()
            || record.receive_started_at.is_some()
            || record.receive_completed_at.is_some()
            || record.cutover_observed_at.is_some()
            || record.activation_observed_at.is_some()
            || record.activated_at.is_some()
        {
            if record.local_phase == MigrationPhase::NeedsAttention {
                let failure = Self::source_requested_failure(&record);
                if Self::migration_pre_send_boundary_reached(&record) {
                    if let Err(error) = self
                        .consume_pending_cancellation_authority(
                            &authority,
                            &operation_id,
                            MigrationCancellationOutcome::NeedsAttention,
                        )
                        .await
                    {
                        let (kind, detail) = Self::migration_authority_error_class(&error);
                        warn!(
                            migration_id = migration_id.as_str(),
                            operation_id = op_id,
                            kind,
                            detail = %detail,
                            "failed to consume pending destination cancellation on NeedsAttention replay"
                        );
                    }
                }
                return Err(failure);
            }
            let failure = RuntimeFailure::MigrationCutoverUnknown;
            let reason = if record.receive_completed_at.is_some()
                || record.cutover_observed_at.is_some()
                || record.activation_observed_at.is_some()
            {
                "destination receive/cutover already progressed before restart; forward completion requires explicit inspection, no cleanup performed"
            } else if record.receive_started_at.is_some() {
                "destination receive was already started before restart; outcome unknown, no cleanup performed"
            } else if record.receiver_ready_at.is_some() {
                "destination receiver was already ready before restart; source dispatch may have been authorized, no cleanup performed"
            } else {
                "destination standby preparation was already started before restart; inspection required, no cleanup performed"
            };
            // A `Prepared` destination with no receiver-ready/receive/cutover
            // markers is still provably pre-send (standby-preparing only), so
            // its parking must withhold pending cancellation consumption. The
            // marker stays pending for terminal replay to drain as
            // `PreSendRollback` after operator pre-send finalization.
            let consume_pending_cancellation = Self::migration_pre_send_boundary_reached(&record);
            return Err(self
                .park_migration_needs_attention(
                    &authority,
                    &migration_id,
                    MigrationRole::Destination,
                    &operation_id,
                    failure.code(),
                    reason.to_string(),
                    failure,
                    consume_pending_cancellation,
                )
                .await);
        }

        // Cancellation before any destination side effect rolls back cleanly.
        let pending_cancel = match authority
            .pending_migration_cancellation(operation_id.clone())
            .await
        {
            Ok(cancel) => cancel,
            Err(error) => {
                return Err(self
                    .cancellation_poll_authority_failure(
                        &authority,
                        &migration_id,
                        MigrationRole::Destination,
                        &operation_id,
                        "destination pre-standby cancellation poll",
                        &error,
                    )
                    .await);
            }
        };
        if let Some(cancel) = pending_cancel {
            let failure = RuntimeFailure::MigrationPreconditionFailed;
            return Err(self
                .unwind_destination_pre_send(
                    &authority,
                    &migration_id,
                    &operation_id,
                    Some(cancel.operation_id),
                    DestinationPreSendTransition::Rollback {
                        reason: "cancelled_before_standby",
                        failure,
                    },
                    None,
                )
                .await);
        }

        // Fresh local destination-conflict check before touching any resource.
        match self.adapter.vm_info(vm_id.as_str()).await {
            Ok(_) => {
                let mapped = RuntimeFailure::MigrationDestConflict;
                return Err(self
                    .refuse_migration_or_park(
                        &authority,
                        &migration_id,
                        MigrationRole::Destination,
                        &operation_id,
                        mapped.code(),
                        format!("destination vm {} already exists locally", vm_id.as_str()),
                        mapped,
                    )
                    .await);
            }
            Err(ChvError::NotFound { .. }) => {}
            Err(error) => {
                let reason = format!("destination conflict probe failed: {error}");
                let mapped = RuntimeFailure::MigrationPreconditionFailed;
                return Err(self
                    .refuse_migration_or_park(
                        &authority,
                        &migration_id,
                        MigrationRole::Destination,
                        &operation_id,
                        mapped.code(),
                        reason,
                        mapped,
                    )
                    .await);
            }
        }

        let live_definition = match authority.vm(vm_id.clone()).await {
            Ok(definition) => definition,
            Err(error) => {
                return Err(self
                    .early_migration_authority_failure(
                        &authority,
                        &migration_id,
                        MigrationRole::Destination,
                        &operation_id,
                        "destination vm definition read",
                        &error,
                    )
                    .await);
            }
        };
        let definition = match destination_vm_definition.as_ref() {
            None => live_definition,
            Some(request_definition) => {
                match self
                    .verify_staged_destination_definition(
                        &authority,
                        &migration_id,
                        &vm_id,
                        &operation_id,
                        request_definition,
                        &live_definition,
                    )
                    .await
                {
                    Ok(staged) => staged,
                    Err(DestinationStagingError::Authority(error)) => {
                        return Err(self
                            .early_migration_authority_failure(
                                &authority,
                                &migration_id,
                                MigrationRole::Destination,
                                &operation_id,
                                "destination staging provenance read",
                                &error,
                            )
                            .await);
                    }
                    Err(DestinationStagingError::Invalid(error)) => {
                        let (code, reason) = Self::migration_error_record(&error);
                        warn!(
                            vm_id = vm_id.as_str(),
                            operation_id = op_id,
                            migration_id = migration_id.as_str(),
                            code = %code,
                            reason = %reason,
                            "destination staging provenance preflight refused"
                        );
                        let mapped = Self::map_migration_pre_send_err(error);
                        return Err(self
                            .refuse_migration_or_park(
                                &authority,
                                &migration_id,
                                MigrationRole::Destination,
                                &operation_id,
                                &code,
                                reason,
                                mapped,
                            )
                            .await);
                    }
                }
            }
        };
        if let Err(error) = self.validate_migration_definition(&definition) {
            let (code, reason) = Self::migration_error_record(&error);
            warn!(
                vm_id = vm_id.as_str(),
                operation_id = op_id,
                migration_id = migration_id.as_str(),
                code = %code,
                reason = %reason,
                "destination migration preflight refused"
            );
            let mapped = Self::map_migration_pre_send_err(error);
            return Err(self
                .refuse_migration_or_park(
                    &authority,
                    &migration_id,
                    MigrationRole::Destination,
                    &operation_id,
                    &code,
                    reason,
                    mapped,
                )
                .await);
        }
        // #1253 / ADR-022: resolve and verify the exact boot artifacts before
        // any destination side effect (staging marker, runtime dir, volumes,
        // NICs, VMM). A missing/corrupt/wrong-arch artifact is a typed
        // precondition refusal and never falls back to a local default.
        let ResolvedDefinitionBoot {
            kernel_path: boot_kernel,
            firmware_path: boot_firmware,
            boot_mode,
            initramfs_path: boot_initramfs,
            cmdline: boot_cmdline,
            boot_identity,
        } = match self.resolve_definition_boot(&definition) {
            Ok(resolved) => resolved,
            Err(error) => {
                let (code, reason) = Self::migration_error_record(&error);
                warn!(
                    vm_id = vm_id.as_str(),
                    operation_id = op_id,
                    migration_id = migration_id.as_str(),
                    code = %code,
                    reason = %reason,
                    "destination boot artifact preflight refused"
                );
                let mapped = Self::map_migration_pre_send_err(error);
                return Err(self
                    .refuse_migration_or_park(
                        &authority,
                        &migration_id,
                        MigrationRole::Destination,
                        &operation_id,
                        &code,
                        reason,
                        mapped,
                    )
                    .await);
            }
        };
        // #1252a: derive the destination NIC tap multi_queue requirement from
        // the definition's boot vCPUs before any destination side effect. The
        // shared derivation fails closed on an invalid vCPU count.
        let net_multi_queue =
            match crate::process::multi_queue_required_for_boot_vcpus(definition.compute.vcpus) {
                Ok(value) => value,
                Err(reason) => {
                    let error = ChvError::InvalidArgument {
                        field: "compute.vcpus".to_string(),
                        reason,
                    };
                    let (code, reason) = Self::migration_error_record(&error);
                    warn!(
                        vm_id = vm_id.as_str(),
                        operation_id = op_id,
                        migration_id = migration_id.as_str(),
                        code = %code,
                        reason = %reason,
                        "destination network multiqueue preflight refused"
                    );
                    let mapped = Self::map_migration_pre_send_err(error);
                    return Err(self
                        .refuse_migration_or_park(
                            &authority,
                            &migration_id,
                            MigrationRole::Destination,
                            &operation_id,
                            &code,
                            reason,
                            mapped,
                        )
                        .await);
                }
            };
        // #1251: derive destination disk serials from the same durable
        // storage_ref/volume ids the source uses, before any destination side
        // effect. The destination must carry the exact same guest serial as
        // the source; an unsafe/unresolvable id fails closed.
        let disk_serials = match definition
            .storage
            .iter()
            .map(|storage| {
                chv_hypervisor_api::virtio_blk_serial_for_volume_id(
                    storage.storage_ref.as_str(),
                )
                .map_err(|error| {
                    Self::migration_precondition(
                        "MIGRATION_DISK_SPEC_UNRESOLVED",
                        format!(
                            "destination storage {} has no valid durable volume id for a deterministic virtio-blk serial: {error}",
                            storage.storage_ref
                        ),
                    )
                })
            })
            .collect::<Result<Vec<_>, ChvError>>()
        {
            Ok(serials) => serials,
            Err(error) => {
                let (code, reason) = Self::migration_error_record(&error);
                warn!(
                    vm_id = vm_id.as_str(),
                    operation_id = op_id,
                    migration_id = migration_id.as_str(),
                    code = %code,
                    reason = %reason,
                    "destination disk serial preflight refused"
                );
                let mapped = Self::map_migration_pre_send_err(error);
                return Err(self
                    .refuse_migration_or_park(
                        &authority,
                        &migration_id,
                        MigrationRole::Destination,
                        &operation_id,
                        &code,
                        reason,
                        mapped,
                    )
                    .await);
            }
        };
        // ADR-056: validate the transport-security contract and materialize
        // the confined destination role snapshot before the durable standby
        // marker or any destination side effect.
        let migration_tls_dir = match self
            .materialize_migration_tls_snapshot(
                &vm_id,
                &migration_id,
                MigrationRole::Destination,
                &receiver_url,
                stream_security,
                &migration_tls_ca_sha256,
            )
            .await
        {
            Ok(dir) => dir,
            Err(error) => {
                let (code, reason) = Self::migration_error_record(&error);
                let (stage, classification) = Self::migration_tls_log_fields(&error);
                warn!(
                    vm_id = vm_id.as_str(),
                    operation_id = op_id,
                    migration_id = migration_id.as_str(),
                    role = "destination",
                    peer = %receiver_url,
                    stage,
                    classification,
                    code = %code,
                    reason = %reason,
                    "destination migration TLS preflight refused"
                );
                let mapped = Self::map_migration_pre_send_err(error);
                return Err(self
                    .refuse_migration_or_park(
                        &authority,
                        &migration_id,
                        MigrationRole::Destination,
                        &operation_id,
                        &code,
                        reason,
                        mapped,
                    )
                    .await);
            }
        };
        // Commit a durable standby-preparation marker before creating any
        // destination side effect. A crash from here on must fail closed to
        // inspection instead of being mistaken for a fresh destination
        // conflict or silently re-preparing.
        if let Err(error) = authority
            .record_migration_standby_preparing(migration_id.clone(), operation_id.clone(), None)
            .await
        {
            self.cleanup_migration_tls_snapshot(
                migration_tls_dir.as_deref(),
                MigrationRole::Destination,
            )
            .await;
            return Err(self
                .early_migration_authority_failure(
                    &authority,
                    &migration_id,
                    MigrationRole::Destination,
                    &operation_id,
                    "destination standby-preparing transition",
                    &error,
                )
                .await);
        }
        let vm_dir = vm_runtime_dir(&self.runtime_dir, vm_id.as_str());
        if let Err(error) = ensure_vm_runtime_dir(&vm_dir).await {
            let (code, reason) = Self::migration_error_record(&error);
            let mapped = Self::map_migration_pre_send_err(error);
            let cleanup = DestinationCleanupTarget {
                vm_id: vm_id.as_str(),
                vm_dir: &vm_dir,
                nics: &[],
                volumes: &[],
                op_id,
                adapter_created: false,
                migration_tls_dir: migration_tls_dir.as_deref(),
            };
            return Err(self
                .unwind_destination_pre_send(
                    &authority,
                    &migration_id,
                    &operation_id,
                    None,
                    DestinationPreSendTransition::Refuse {
                        code: &code,
                        reason,
                        failure: mapped,
                    },
                    Some(cleanup),
                )
                .await);
        }
        if let Err(failure) = verify_vm_dir_within_base(&vm_dir, &self.runtime_dir.join("vms")) {
            let code = failure.code();
            let reason = "destination VM runtime dir escaped the runtime root".to_string();
            let cleanup = DestinationCleanupTarget {
                vm_id: vm_id.as_str(),
                vm_dir: &vm_dir,
                nics: &[],
                volumes: &[],
                op_id,
                adapter_created: false,
                migration_tls_dir: migration_tls_dir.as_deref(),
            };
            return Err(self
                .unwind_destination_pre_send(
                    &authority,
                    &migration_id,
                    &operation_id,
                    None,
                    DestinationPreSendTransition::Refuse {
                        code,
                        reason,
                        failure,
                    },
                    Some(cleanup),
                )
                .await);
        }

        let mut opened_volumes: Vec<(String, String, bool)> = Vec::new();
        let mut attached_nic_ids: Vec<VmNicAttachmentRef> = Vec::new();
        let mut disks: Vec<VmDiskConfig> = Vec::new();
        let mut nics: Vec<VmNicConfig> = Vec::new();

        for (storage, serial) in definition.storage.iter().zip(disk_serials) {
            let normalized = declared_image_type(storage.image_type.as_deref());
            let (backend_class, locator, open_options, image_type) =
                match self.storage_open_plan(storage, &vm_dir) {
                    Ok(plan) => plan,
                    Err(error) => {
                        let (code, reason) = Self::migration_error_record(&error);
                        let mapped = Self::map_migration_pre_send_err(error);
                        let cleanup = DestinationCleanupTarget {
                            vm_id: vm_id.as_str(),
                            vm_dir: &vm_dir,
                            nics: &attached_nic_ids,
                            volumes: &opened_volumes,
                            op_id,
                            adapter_created: false,
                            migration_tls_dir: migration_tls_dir.as_deref(),
                        };
                        return Err(self
                            .unwind_destination_pre_send(
                                &authority,
                                &migration_id,
                                &operation_id,
                                None,
                                DestinationPreSendTransition::Refuse {
                                    code: &code,
                                    reason,
                                    failure: mapped,
                                },
                                Some(cleanup),
                            )
                            .await);
                    }
                };
            let volume_id = storage.storage_ref.as_str();
            let (_volume_id, handle, _export_path) = match self
                .resources
                .open_volume_standby(
                    volume_id,
                    &backend_class,
                    &locator,
                    open_options,
                    Some(op_id),
                )
                .await
            {
                Ok(opened) => opened,
                Err(error) => {
                    let (code, reason) = Self::migration_error_record(&error);
                    let mapped = Self::map_migration_pre_send_err(error);
                    let cleanup = DestinationCleanupTarget {
                        vm_id: vm_id.as_str(),
                        vm_dir: &vm_dir,
                        nics: &attached_nic_ids,
                        volumes: &opened_volumes,
                        op_id,
                        adapter_created: false,
                        migration_tls_dir: migration_tls_dir.as_deref(),
                    };
                    return Err(self
                        .unwind_destination_pre_send(
                            &authority,
                            &migration_id,
                            &operation_id,
                            None,
                            DestinationPreSendTransition::Refuse {
                                code: &code,
                                reason,
                                failure: mapped,
                            },
                            Some(cleanup),
                        )
                        .await);
                }
            };
            let export_path = match self
                .resources
                .attach_volume_to_vm(volume_id, vm_id.as_str(), &handle, Some(op_id))
                .await
            {
                Ok((_export_kind, export_path)) => export_path,
                Err(error) => {
                    let (code, reason) = Self::migration_error_record(&error);
                    let mapped = Self::map_migration_pre_send_err(error);
                    let mut cleanup_volumes = opened_volumes.clone();
                    cleanup_volumes.push((volume_id.to_string(), handle.clone(), false));
                    let cleanup = DestinationCleanupTarget {
                        vm_id: vm_id.as_str(),
                        vm_dir: &vm_dir,
                        nics: &attached_nic_ids,
                        volumes: &cleanup_volumes,
                        op_id,
                        adapter_created: false,
                        migration_tls_dir: migration_tls_dir.as_deref(),
                    };
                    return Err(self
                        .unwind_destination_pre_send(
                            &authority,
                            &migration_id,
                            &operation_id,
                            None,
                            DestinationPreSendTransition::Refuse {
                                code: &code,
                                reason,
                                failure: mapped,
                            },
                            Some(cleanup),
                        )
                        .await);
                }
            };
            opened_volumes.push((volume_id.to_string(), handle, true));
            disks.push(VmDiskConfig {
                path: PathBuf::from(export_path),
                read_only: storage.read_only,
                id: Some(storage.attachment_id.clone()),
                serial: Some(serial),
                image_type: image_type.or_else(|| normalized.ok().flatten().map(str::to_string)),
                direct: storage.direct.unwrap_or(false),
                qos: storage.qos,
            });
        }

        for network in &definition.networks {
            if let Err(error) = self
                .ensure_and_attach_nic(
                    network,
                    vm_id.as_str(),
                    op_id,
                    net_multi_queue,
                    &mut nics,
                    &mut attached_nic_ids,
                )
                .await
            {
                let (code, reason) = Self::migration_error_record(&error);
                let mapped = Self::map_migration_pre_send_err(error);
                let cleanup = DestinationCleanupTarget {
                    vm_id: vm_id.as_str(),
                    vm_dir: &vm_dir,
                    nics: &attached_nic_ids,
                    volumes: &opened_volumes,
                    op_id,
                    adapter_created: false,
                    migration_tls_dir: migration_tls_dir.as_deref(),
                };
                return Err(self
                    .unwind_destination_pre_send(
                        &authority,
                        &migration_id,
                        &operation_id,
                        None,
                        DestinationPreSendTransition::Refuse {
                            code: &code,
                            reason,
                            failure: mapped,
                        },
                        Some(cleanup),
                    )
                    .await);
            }
        }

        // Still before creating the VMM: cancellation cleans standby and
        // releases only this migration's prepared tickets.
        let pending_cancel = match authority
            .pending_migration_cancellation(operation_id.clone())
            .await
        {
            Ok(cancel) => cancel,
            Err(error) => {
                let failure = self
                    .cancellation_poll_authority_failure(
                        &authority,
                        &migration_id,
                        MigrationRole::Destination,
                        &operation_id,
                        "destination pre-standby-vmm cancellation poll",
                        &error,
                    )
                    .await;
                // No receive worker or standby VMM exists yet; the snapshot is
                // provably unreferenced and must be cleaned synchronously.
                self.cleanup_migration_tls_snapshot(
                    migration_tls_dir.as_deref(),
                    MigrationRole::Destination,
                )
                .await;
                return Err(failure);
            }
        };
        if let Some(cancel) = pending_cancel {
            let failure = RuntimeFailure::MigrationPreconditionFailed;
            let cleanup = DestinationCleanupTarget {
                vm_id: vm_id.as_str(),
                vm_dir: &vm_dir,
                nics: &attached_nic_ids,
                volumes: &opened_volumes,
                op_id,
                adapter_created: false,
                migration_tls_dir: migration_tls_dir.as_deref(),
            };
            return Err(self
                .unwind_destination_pre_send(
                    &authority,
                    &migration_id,
                    &operation_id,
                    Some(cancel.operation_id),
                    DestinationPreSendTransition::Rollback {
                        reason: "cancelled_before_standby_vmm",
                        failure,
                    },
                    Some(cleanup),
                )
                .await);
        }

        // #1256 slice 2: serialize destination standby VMM materialization
        // with a fresh host probe + Core BEGIN IMMEDIATE admission check. A
        // refusal happens before `adapter.create_vm`, unwinds through the
        // pre-send cleanup path (adapter_created=false), and releases the
        // staging reservation only under proven cleanup.
        let _hugepage_materialization_guard = match self
            .begin_hugepage_materialization(
                vm_id.as_str(),
                OperationKind::MigrateVm,
                HugePageMaterializationEvidence::RequiresFreePages,
            )
            .await
        {
            Ok(guard) => guard,
            Err(error) => {
                let (mapped_code, reason, mapped) = match error {
                    MaterializationRevalidationError::Refused {
                        code,
                        reason,
                        failure,
                    } => {
                        let mapped_code = match code.as_str() {
                            "HUGE_PAGE_INVENTORY_UNAVAILABLE" => {
                                "MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE".to_string()
                            }
                            "HUGE_PAGE_SIZE_UNSUPPORTED" | "HUGE_PAGE_UPDATE_REQUIRES_STOPPED" => {
                                "MIGRATION_HUGE_PAGE_UNSUPPORTED".to_string()
                            }
                            "HUGE_PAGE_CAPACITY_EXHAUSTED" => {
                                "MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED".to_string()
                            }
                            _ => code,
                        };
                        let mapped = Self::hugepage_failure_for_code(&mapped_code, reason.clone())
                            .unwrap_or(failure);
                        (mapped_code, reason, mapped)
                    }
                    MaterializationRevalidationError::Other(failure) => {
                        let code = failure.code().to_string();
                        (
                            code.clone(),
                            format!(
                                "destination hugepage materialization revalidation failed ({code})"
                            ),
                            failure,
                        )
                    }
                };
                let cleanup = DestinationCleanupTarget {
                    vm_id: vm_id.as_str(),
                    vm_dir: &vm_dir,
                    nics: &attached_nic_ids,
                    volumes: &opened_volumes,
                    op_id,
                    adapter_created: false,
                    migration_tls_dir: migration_tls_dir.as_deref(),
                };
                return Err(self
                    .unwind_destination_pre_send(
                        &authority,
                        &migration_id,
                        &operation_id,
                        None,
                        DestinationPreSendTransition::Refuse {
                            code: &mapped_code,
                            reason,
                            failure: mapped,
                        },
                        Some(cleanup),
                    )
                    .await);
            }
        };

        let vsock = match &definition.vsock {
            Some(_) => {
                let runtime_dir = self.runtime_dir.clone();
                let vm_dir_for_vsock = vm_dir.clone();
                let prepared = tokio::task::spawn_blocking(move || {
                    chv_hypervisor_api::prepare_vm_vsock_device(&runtime_dir, &vm_dir_for_vsock)
                })
                .await
                .map_err(|error| ChvError::Internal {
                    reason: format!("vsock device preparation task failed: {error}"),
                })
                .and_then(|device| {
                    device.map_err(|error| ChvError::Internal {
                        reason: format!("vsock device preparation failed: {error}"),
                    })
                });
                match prepared {
                    Ok(device) => Some(device),
                    Err(error) => {
                        let (code, reason) = Self::migration_error_record(&error);
                        let mapped = Self::map_migration_pre_send_err(error);
                        let cleanup = DestinationCleanupTarget {
                            vm_id: vm_id.as_str(),
                            vm_dir: &vm_dir,
                            nics: &attached_nic_ids,
                            volumes: &opened_volumes,
                            op_id,
                            adapter_created: false,
                            migration_tls_dir: migration_tls_dir.as_deref(),
                        };
                        return Err(self
                            .unwind_destination_pre_send(
                                &authority,
                                &migration_id,
                                &operation_id,
                                None,
                                DestinationPreSendTransition::Refuse {
                                    code: &code,
                                    reason,
                                    failure: mapped,
                                },
                                Some(cleanup),
                            )
                            .await);
                    }
                }
            }
            None => None,
        };

        // Standby VMM: serial off and no boot. It exists only to host the
        // receiver; the guest resumes solely from the incoming migration and
        // remains fenced until CP activation is observed.
        let mut overrides = definition
            .hypervisor_tuning
            .as_ref()
            .map(tuning_to_legacy)
            .unwrap_or_default();
        overrides.serial_mode = Some("Off".to_string());
        let config = VmConfig {
            max_vcpus: definition.compute.max_vcpus,
            max_memory_bytes: definition.compute.max_memory_bytes,
            memory_hotplug_method: definition.compute.memory_hotplug_method,
            balloon: definition.balloon,
            vm_id: vm_id.as_str().to_string(),
            cpus: definition.compute.vcpus,
            memory_bytes: definition.compute.memory_bytes,
            topology: definition.compute.topology,
            core_scheduling: definition.compute.core_scheduling,
            kernel_path: boot_kernel,
            firmware_path: boot_firmware,
            disks,
            nics,
            api_socket_path: vm_api_socket(&vm_dir),
            cloud_init_userdata: definition.cloud_init_userdata.clone(),
            hypervisor_overrides: Some(overrides),
            vsock,
            platform_identity: definition.platform.clone(),
            boot_mode,
            initramfs_path: boot_initramfs,
            cmdline: boot_cmdline,
            boot_identity,
        };
        if let Err(error) = self.adapter.create_vm(&config, Some(op_id)).await {
            let (code, reason) = Self::migration_error_record(&error);
            let mapped = Self::map_migration_pre_send_err(error);
            let cleanup = DestinationCleanupTarget {
                vm_id: vm_id.as_str(),
                vm_dir: &vm_dir,
                nics: &attached_nic_ids,
                volumes: &opened_volumes,
                op_id,
                adapter_created: false,
                migration_tls_dir: migration_tls_dir.as_deref(),
            };
            return Err(self
                .unwind_destination_pre_send(
                    &authority,
                    &migration_id,
                    &operation_id,
                    None,
                    DestinationPreSendTransition::Refuse {
                        code: &code,
                        reason,
                        failure: mapped,
                    },
                    Some(cleanup),
                )
                .await);
        }
        drop(_hugepage_materialization_guard);
        let mut networks: Vec<String> = Vec::new();
        for network in &definition.networks {
            if !networks.contains(&network.network_ref) {
                networks.push(network.network_ref.clone());
            }
        }
        self.insert_side_effects(
            vm_id.as_str(),
            opened_volumes.clone(),
            attached_nic_ids.clone(),
            networks,
        );

        // A cancel arriving after the standby VMM exists but before receiver
        // transfer still rolls back: delete standby, close standby opens (which
        // releases only this migration's prepared tickets), clear record.
        let pending_cancel = match authority
            .pending_migration_cancellation(operation_id.clone())
            .await
        {
            Ok(cancel) => cancel,
            Err(error) => {
                let failure = self
                    .cancellation_poll_authority_failure(
                        &authority,
                        &migration_id,
                        MigrationRole::Destination,
                        &operation_id,
                        "destination pre-receiver cancellation poll",
                        &error,
                    )
                    .await;
                // No receive worker has been spawned yet; the snapshot is
                // provably unreferenced and must be cleaned synchronously.
                self.cleanup_migration_tls_snapshot(
                    migration_tls_dir.as_deref(),
                    MigrationRole::Destination,
                )
                .await;
                return Err(failure);
            }
        };
        if let Some(cancel) = pending_cancel {
            let failure = RuntimeFailure::MigrationPreconditionFailed;
            let cleanup = DestinationCleanupTarget {
                vm_id: vm_id.as_str(),
                vm_dir: &vm_dir,
                nics: &attached_nic_ids,
                volumes: &opened_volumes,
                op_id,
                adapter_created: true,
                migration_tls_dir: migration_tls_dir.as_deref(),
            };
            return Err(self
                .unwind_destination_pre_send(
                    &authority,
                    &migration_id,
                    &operation_id,
                    Some(cancel.operation_id),
                    DestinationPreSendTransition::Rollback {
                        reason: "cancelled_before_receiver",
                        failure,
                    },
                    Some(cleanup),
                )
                .await);
        }

        // Bind the receiver and drain the incoming stream through the existing
        // adapter primitive. The spawn keeps the in-flight CH task alive even
        // if the operation future is dropped; it is never force-dropped.
        //
        // ADR-056: once the receive worker exists it owns destination TLS
        // snapshot cleanup. Pre-send rollback/failure sends `CleanOnReturn`;
        // the worker removes the snapshot only after `receive_migration` has
        // returned, so no delete can race the in-flight CH request. Post-send
        // paths either send `Retain` or let the sender drop undecided, which
        // fails closed to retention.
        let adapter = Arc::clone(&self.adapter);
        let receive_vm_id = vm_id.as_str().to_string();
        let receive_url = receiver_url.clone();
        let receive_op_id = op_id.to_string();
        let receive_migration_id = migration_id.as_str().to_string();
        let receive_tls_dir_path = migration_tls_dir.clone();
        let receive_tls_dir = receive_tls_dir_path
            .as_ref()
            .and_then(|path| path.to_str().map(str::to_string));
        let receive_materializer = self.migration_tls_materializer.clone();
        let (tls_cleanup_tx, mut tls_cleanup_rx) =
            tokio::sync::watch::channel(DestinationTlsCleanupPolicy::Undecided);
        let (early_failure_tx, mut early_failure_rx) =
            tokio::sync::oneshot::channel::<DestinationReceiveEarlyFailure>();
        let mut receive_handle = tokio::spawn(async move {
            let result = adapter
                .receive_migration(
                    &receive_vm_id,
                    &receive_url,
                    receive_tls_dir.as_deref(),
                    Some(&receive_op_id),
                    Some(&receive_migration_id),
                )
                .await;
            match &result {
                Err(ChvError::Precondition { code, reason }) => {
                    let _ = early_failure_tx.send(DestinationReceiveEarlyFailure::Precondition {
                        code: code.clone(),
                        reason: reason.clone(),
                    });
                }
                Err(other) => {
                    let _ = early_failure_tx.send(DestinationReceiveEarlyFailure::Other {
                        reason: format!("{other:?}"),
                    });
                }
                Ok(()) => {
                    drop(early_failure_tx);
                }
            }
            let policy = loop {
                let current = *tls_cleanup_rx.borrow_and_update();
                if current != DestinationTlsCleanupPolicy::Undecided {
                    break current;
                }
                if tls_cleanup_rx.changed().await.is_err() {
                    // The destination task dropped its decision channel
                    // without deciding; fail closed and retain the snapshot.
                    break DestinationTlsCleanupPolicy::Retain;
                }
            };
            let clean_snapshot = match policy {
                DestinationTlsCleanupPolicy::CleanOnReturn => true,
                DestinationTlsCleanupPolicy::CleanOnTlsHandshakeFailure => {
                    matches!(&result, Err(ChvError::MigrationTlsHandshakeFailed { .. }))
                }
                DestinationTlsCleanupPolicy::Retain | DestinationTlsCleanupPolicy::Undecided => {
                    false
                }
            };
            if clean_snapshot {
                if let (Some(tls_dir), Some(materializer)) = (
                    receive_tls_dir_path.as_deref(),
                    receive_materializer.as_ref(),
                ) {
                    materializer
                        .cleanup(
                            tls_dir,
                            chv_common::migration_tls::MIGRATION_TLS_DESTINATION_ROLE,
                        )
                        .await;
                }
            }
            result
        });
        let mut cancel_poll = tokio::time::interval(Duration::from_millis(10));
        cancel_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        // Poll durable cancellation while awaiting receiver readiness. A
        // pre-send cancellation (before `receiver_ready_at` is durable) cleans
        // the standby and interrupts the awaiting receive by deleting the
        // standby VMM; the spawned CH task itself is never aborted.
        let ready_future = self
            .adapter
            .receive_migration_ready(&receiver_url, self.migration_receiver_ready_timeout);
        tokio::pin!(ready_future);
        let mut early_failure_open = true;
        let ready_outcome = loop {
            tokio::select! {
                biased;
                failure = &mut early_failure_rx, if early_failure_open => {
                    match failure {
                        Ok(failure) => break DestinationReadyOutcome::EarlyFailure(failure),
                        Err(_) => {
                            // The worker returned `Ok(())` and dropped its
                            // sender; stop polling the early-failure channel.
                            early_failure_open = false;
                        }
                    }
                }
                result = &mut ready_future => break DestinationReadyOutcome::Ready(result),
                _ = cancel_poll.tick() => {
                    match authority
                        .pending_migration_cancellation(operation_id.clone())
                        .await
                    {
                        Ok(Some(cancel)) => {
                            let _ = tls_cleanup_tx
                                .send(DestinationTlsCleanupPolicy::CleanOnReturn);
                            let failure = RuntimeFailure::MigrationPreconditionFailed;
                            let cleanup = DestinationCleanupTarget {
                                vm_id: vm_id.as_str(),
                                vm_dir: &vm_dir,
                                nics: &attached_nic_ids,
                                volumes: &opened_volumes,
                                op_id,
                                adapter_created: true,
                                // The receive worker owns snapshot cleanup
                                // after its in-flight CH call returns.
                                migration_tls_dir: None,
                            };
                            let result = self
                                .unwind_destination_pre_send(
                                    &authority,
                                    &migration_id,
                                    &operation_id,
                                    Some(cancel.operation_id),
                                    DestinationPreSendTransition::Rollback {
                                        reason: "cancelled_while_awaiting_receiver",
                                        failure,
                                    },
                                    Some(cleanup),
                                )
                                .await;
                            return Err(result);
                        }
                        Ok(None) => {}
                        Err(error) => {
                            // Receiver readiness/start markers are not durable
                            // yet, so no source dispatch is authorized. The
                            // receive worker still owns cleanup once its CH
                            // call returns; this path returns promptly and
                            // never deletes the snapshot under the worker.
                            let _ = tls_cleanup_tx
                                .send(DestinationTlsCleanupPolicy::CleanOnReturn);
                            return Err(self
                                .cancellation_poll_authority_failure(
                                    &authority,
                                    &migration_id,
                                    MigrationRole::Destination,
                                    &operation_id,
                                    "destination cancellation poll while awaiting receiver receiver-ready",
                                    &error,
                                )
                                .await);
                        }
                    }
                }
            }
        };
        let refusal = match ready_outcome {
            DestinationReadyOutcome::Ready(Ok(())) => None,
            DestinationReadyOutcome::Ready(Err(error)) => Some((
                RuntimeFailure::MigrationPreconditionFailed,
                format!("destination receiver failed to become ready: {error}"),
            )),
            DestinationReadyOutcome::EarlyFailure(failure) => {
                Some(Self::destination_receive_early_failure_refusal(failure))
            }
        };
        if let Some((mapped, reason)) = refusal {
            // The receiver never bound (or its worker returned a pre-readiness
            // refusal): this is still pre-transfer/pre-send. Commit the durable
            // refusal before cleanup; deleting the standby VMM interrupts the
            // background receive task without force-dropping it (the CH
            // request may already be in flight). The receive worker owns TLS
            // snapshot cleanup after that in-flight call returns.
            let _ = tls_cleanup_tx.send(DestinationTlsCleanupPolicy::CleanOnReturn);
            warn!(
                vm_id = vm_id.as_str(),
                migration_id = migration_id.as_str(),
                operation_id = op_id,
                code = mapped.code(),
                reason = %reason,
                "destination migration receive refused before receiver readiness"
            );
            let cleanup = DestinationCleanupTarget {
                vm_id: vm_id.as_str(),
                vm_dir: &vm_dir,
                nics: &attached_nic_ids,
                volumes: &opened_volumes,
                op_id,
                adapter_created: true,
                migration_tls_dir: None,
            };
            return Err(self
                .unwind_destination_pre_send(
                    &authority,
                    &migration_id,
                    &operation_id,
                    None,
                    DestinationPreSendTransition::Refuse {
                        code: mapped.code(),
                        reason,
                        failure: mapped,
                    },
                    Some(cleanup),
                )
                .await);
        }

        // The receiver is ready locally, but the durable `receiver_ready_at`
        // ACK that authorizes source dispatch is not committed yet: a pending
        // cancel here is still provably pre-send rollback.
        match authority
            .pending_migration_cancellation(operation_id.clone())
            .await
        {
            Ok(Some(cancel)) => {
                let _ = tls_cleanup_tx.send(DestinationTlsCleanupPolicy::CleanOnReturn);
                let failure = RuntimeFailure::MigrationPreconditionFailed;
                let cleanup = DestinationCleanupTarget {
                    vm_id: vm_id.as_str(),
                    vm_dir: &vm_dir,
                    nics: &attached_nic_ids,
                    volumes: &opened_volumes,
                    op_id,
                    adapter_created: true,
                    migration_tls_dir: None,
                };
                let result = self
                    .unwind_destination_pre_send(
                        &authority,
                        &migration_id,
                        &operation_id,
                        Some(cancel.operation_id),
                        DestinationPreSendTransition::Rollback {
                            reason: "cancelled_after_receiver_ready_before_receive_started",
                            failure,
                        },
                        Some(cleanup),
                    )
                    .await;
                return Err(result);
            }
            Ok(None) => {}
            Err(error) => {
                return Err(self
                    .handle_post_cutover_authority_failure(
                        &authority,
                        &migration_id,
                        MigrationRole::Destination,
                        &operation_id,
                        "destination cancellation poll after receiver readiness",
                        &error,
                        RuntimeFailure::MigrationCutoverUnknown,
                        false,
                    )
                    .await);
            }
        }
        if let Err(error) = authority
            .record_migration_receiver_ready(migration_id.clone(), operation_id.clone(), None)
            .await
        {
            return Err(self
                .handle_post_cutover_authority_failure(
                    &authority,
                    &migration_id,
                    MigrationRole::Destination,
                    &operation_id,
                    "destination receiver-ready marker persistence",
                    &error,
                    RuntimeFailure::MigrationCutoverUnknown,
                    true,
                )
                .await);
        }
        self.run_migration_post_receiver_ready_gate().await;
        // `receiver_ready_at` is now durable: the control plane may dispatch
        // the source, so cancellation in the receiver-ready -> receive-start
        // window is no longer provably pre-send. Burn it as NeedsAttention and
        // leave the standby VMM, volumes, and prepared tickets untouched.
        if let Some(failure) = self
            .post_cutover_cancellation_failure(
                &authority,
                &migration_id,
                &operation_id,
                "cancelled after destination receiver readiness (source dispatch may be authorized); no cleanup performed",
                "destination cancellation poll after durable receiver readiness",
            )
            .await
        {
            return Err(failure);
        }
        if let Err(error) = authority
            .record_migration_receive_started(migration_id.clone(), operation_id.clone(), None)
            .await
        {
            return Err(self
                .handle_post_cutover_authority_failure(
                    &authority,
                    &migration_id,
                    MigrationRole::Destination,
                    &operation_id,
                    "destination receive-start marker persistence",
                    &error,
                    RuntimeFailure::MigrationCutoverUnknown,
                    true,
                )
                .await);
        }

        // `receive_started_at` is now durable (the source may already have
        // sent since `receiver_ready_at`). Every receive error/join/
        // cancellation from here is post-send or ambiguous and converges
        // through NeedsAttention/CutoverUnknown; never refuse, delete the
        // standby, or release its prepared tickets. The worker removes the TLS
        // snapshot after its in-flight CH call returns only for a classified
        // destination TLS handshake failure (ADR-056 §6); every generic
        // post-send error/unknown retains it for inspection.
        let _ = tls_cleanup_tx.send(DestinationTlsCleanupPolicy::CleanOnTlsHandshakeFailure);
        let receive_result = loop {
            tokio::select! {
                result = &mut receive_handle => break result,
                _ = cancel_poll.tick() => {
                    if let Some(failure) = self
                        .post_cutover_cancellation_failure(
                            &authority,
                            &migration_id,
                            &operation_id,
                            "cancelled after destination receive started; destination may hold the guest or an in-flight transfer, no cleanup performed",
                            "destination cancellation poll after receive start",
                        )
                        .await
                    {
                        return Err(failure);
                    }
                }
            }
        };

        match receive_result {
            Ok(Ok(())) => {
                if let Err(error) = authority
                    .record_migration_receive_completed(
                        migration_id.clone(),
                        operation_id.clone(),
                        None,
                    )
                    .await
                {
                    return Err(self
                        .handle_post_cutover_authority_failure(
                            &authority,
                            &migration_id,
                            MigrationRole::Destination,
                            &operation_id,
                            "destination receive-completion marker persistence",
                            &error,
                            RuntimeFailure::MigrationCutoverUnknown,
                            true,
                        )
                        .await);
                }
            }
            Ok(Err(error)) => {
                let (stage, classification) = Self::migration_tls_log_fields(&error);
                if stage != "-" {
                    warn!(
                        vm_id = vm_id.as_str(),
                        migration_id = migration_id.as_str(),
                        operation_id = op_id,
                        role = "destination",
                        peer = %receiver_url,
                        stage,
                        classification,
                        code = Self::migration_error_code(&error),
                        error = ?error,
                        "destination migration TLS failure after receive start"
                    );
                }
                let detail = match &error {
                    ChvError::OutcomeUnknown { .. } | ChvError::Timeout { .. } => {
                        format!("destination receive outcome unknown after receive start: {error:?}")
                    }
                    _ => format!(
                        "destination receive failed after receive start without cutover proof: {error:?}"
                    ),
                };
                warn!(
                    vm_id = vm_id.as_str(),
                    migration_id = migration_id.as_str(),
                    operation_id = op_id,
                    role = "destination",
                    peer = %receiver_url,
                    stage,
                    classification,
                    code = RuntimeFailure::MigrationCutoverUnknown.code(),
                    error = ?error,
                    "destination receive failed after receive start; parking in NeedsAttention without standby cleanup"
                );
                let failure = RuntimeFailure::MigrationCutoverUnknown;
                return Err(self
                    .park_migration_needs_attention(
                        &authority,
                        &migration_id,
                        MigrationRole::Destination,
                        &operation_id,
                        failure.code(),
                        detail,
                        failure,
                        true,
                    )
                    .await);
            }
            Err(join_error) => {
                let failure = RuntimeFailure::MigrationCutoverUnknown;
                return Err(self
                    .park_migration_needs_attention(
                        &authority,
                        &migration_id,
                        MigrationRole::Destination,
                        &operation_id,
                        failure.code(),
                        format!("destination receive task failed: {join_error}"),
                        failure,
                        true,
                    )
                    .await);
            }
        }

        // Receive completed (cutover observed); cancellation from here is
        // post-cutover: never rollback/delete the running destination.
        if let Some(failure) = self
            .post_cutover_cancellation_failure(
                &authority,
                &migration_id,
                &operation_id,
                "cancelled after destination cutover but before activation observation",
                "destination cancellation poll after cutover",
            )
            .await
        {
            return Err(failure);
        }

        // Observe CP activation by retrying promotion of every standby volume.
        let volume_ids: Vec<String> = definition
            .storage
            .iter()
            .map(|storage| storage.storage_ref.clone())
            .collect();
        if volume_ids.is_empty() {
            let reason = "destination has no standby volume to observe CP activation".to_string();
            warn!(
                vm_id = vm_id.as_str(),
                migration_id = migration_id.as_str(),
                operation_id = op_id,
                "destination activation cannot be observed without a standby volume; parking in NeedsAttention"
            );
            return Err(self
                .park_migration_needs_attention(
                    &authority,
                    &migration_id,
                    MigrationRole::Destination,
                    &operation_id,
                    RuntimeFailure::MigrationActivationFailed.code(),
                    reason,
                    RuntimeFailure::MigrationActivationFailed,
                    true,
                )
                .await);
        }
        let activation_deadline = tokio::time::Instant::now() + self.migration_activation_timeout;
        {
            let mut promoted = vec![false; volume_ids.len()];
            let mut last_promotion_error: Option<String> = None;
            loop {
                if let Some(failure) = self
                    .post_cutover_cancellation_failure(
                        &authority,
                        &migration_id,
                        &operation_id,
                        "cancelled while waiting for CP activation; forward completion not proven",
                        "destination cancellation poll while waiting for CP activation",
                    )
                    .await
                {
                    return Err(failure);
                }
                let mut all_promoted = true;
                for (index, volume_id) in volume_ids.iter().enumerate() {
                    if promoted[index] {
                        continue;
                    }
                    match self
                        .resources
                        .promote_standby_volume(volume_id, Some(op_id))
                        .await
                    {
                        Ok(true) => {
                            promoted[index] = true;
                            last_promotion_error = None;
                        }
                        Ok(false) => all_promoted = false,
                        Err(error) => {
                            let reason = format!(
                                "standby activation promotion for volume {volume_id} failed: {error}"
                            );
                            warn!(
                                vm_id = vm_id.as_str(),
                                migration_id = migration_id.as_str(),
                                operation_id = op_id,
                                volume_id = volume_id.as_str(),
                                error = %error,
                                "standby activation observation attempt failed; retrying until the bounded deadline"
                            );
                            last_promotion_error = Some(reason);
                            all_promoted = false;
                        }
                    }
                }
                if all_promoted {
                    break;
                }
                if tokio::time::Instant::now() >= activation_deadline {
                    let reason = match last_promotion_error {
                        Some(error) => format!(
                            "CP activation was not observed before the bounded deadline: {error}"
                        ),
                        None => {
                            "CP activation was not observed before the bounded deadline".to_string()
                        }
                    };
                    warn!(
                        vm_id = vm_id.as_str(),
                        migration_id = migration_id.as_str(),
                        operation_id = op_id,
                        "destination activation observation timed out; parking in NeedsAttention"
                    );
                    return Err(self
                        .park_migration_needs_attention(
                            &authority,
                            &migration_id,
                            MigrationRole::Destination,
                            &operation_id,
                            RuntimeFailure::MigrationActivationFailed.code(),
                            reason,
                            RuntimeFailure::MigrationActivationFailed,
                            true,
                        )
                        .await);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        // #1395: witness-confirmation/idempotent-promoted-open step. Invoked
        // only after every promote_standby_volume returned Promoted, before
        // any activation success/completion. Confirmation failure must prevent
        // reporting activation success and retry within the same deadline;
        // post-send cancel/failure parks NeedsAttention and never rolls back.
        {
            let mut confirmed = vec![false; volume_ids.len()];
            let mut last_confirmation_error: Option<String> = None;
            loop {
                if let Some(failure) = self
                    .post_cutover_cancellation_failure(
                        &authority,
                        &migration_id,
                        &operation_id,
                        "cancelled while waiting for promoted standby witness confirmation; forward completion not proven",
                        "destination cancellation poll while waiting for promoted standby witness confirmation",
                    )
                    .await
                {
                    return Err(failure);
                }
                let mut all_confirmed = true;
                for (index, volume_id) in volume_ids.iter().enumerate() {
                    if confirmed[index] {
                        continue;
                    }
                    match self
                        .resources
                        .confirm_promoted_standby_volume(volume_id, Some(op_id))
                        .await
                    {
                        Ok(()) => {
                            confirmed[index] = true;
                            last_confirmation_error = None;
                        }
                        Err(error) => {
                            let reason = format!(
                                "promoted standby witness confirmation for volume {volume_id} failed: {error}"
                            );
                            warn!(
                                vm_id = vm_id.as_str(),
                                migration_id = migration_id.as_str(),
                                operation_id = op_id,
                                volume_id = volume_id.as_str(),
                                error = %error,
                                "promoted standby witness confirmation attempt failed; retrying until the bounded deadline"
                            );
                            last_confirmation_error = Some(reason);
                            all_confirmed = false;
                        }
                    }
                }
                if all_confirmed {
                    break;
                }
                if tokio::time::Instant::now() >= activation_deadline {
                    let reason = match last_confirmation_error {
                        Some(error) => format!(
                            "promoted standby witness was not confirmed before the bounded deadline: {error}"
                        ),
                        None => {
                            "promoted standby witness was not confirmed before the bounded deadline"
                                .to_string()
                        }
                    };
                    warn!(
                        vm_id = vm_id.as_str(),
                        migration_id = migration_id.as_str(),
                        operation_id = op_id,
                        "promoted standby witness confirmation timed out; parking in NeedsAttention"
                    );
                    return Err(self
                        .park_migration_needs_attention(
                            &authority,
                            &migration_id,
                            MigrationRole::Destination,
                            &operation_id,
                            RuntimeFailure::MigrationActivationFailed.code(),
                            reason,
                            RuntimeFailure::MigrationActivationFailed,
                            true,
                        )
                        .await);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }

        // Destination must actually be running before success is claimed.
        match self.adapter.get_vm_state(vm_id.as_str()).await {
            Ok(state) if state.eq_ignore_ascii_case("running") => {}
            Ok(state) => {
                let reason =
                    format!("destination is not running after activation observation: {state}");
                warn!(
                    vm_id = vm_id.as_str(),
                    migration_id = migration_id.as_str(),
                    operation_id = op_id,
                    reason = %reason,
                    "destination post-cutover health check failed; parking in NeedsAttention"
                );
                return Err(self
                    .park_migration_needs_attention(
                        &authority,
                        &migration_id,
                        MigrationRole::Destination,
                        &operation_id,
                        RuntimeFailure::MigrationActivationFailed.code(),
                        reason,
                        RuntimeFailure::MigrationActivationFailed,
                        true,
                    )
                    .await);
            }
            Err(error) => {
                let reason = format!("destination running-state probe failed: {error}");
                return Err(self
                    .park_migration_needs_attention(
                        &authority,
                        &migration_id,
                        MigrationRole::Destination,
                        &operation_id,
                        RuntimeFailure::MigrationActivationFailed.code(),
                        reason,
                        RuntimeFailure::MigrationActivationFailed,
                        true,
                    )
                    .await);
            }
        }
        self.persist_observed_power_state(vm_id.as_str(), ObservedPowerState::Running)
            .await;

        if let Err(error) = authority
            .record_migration_activation_observed(migration_id.clone(), operation_id.clone(), None)
            .await
        {
            return Err(self
                .handle_post_cutover_authority_failure(
                    &authority,
                    &migration_id,
                    MigrationRole::Destination,
                    &operation_id,
                    "destination activation-observed marker persistence",
                    &error,
                    RuntimeFailure::MigrationCutoverUnknown,
                    true,
                )
                .await);
        }
        if let Err(error) = authority
            .record_migration_activated(migration_id.clone(), operation_id.clone(), None)
            .await
        {
            return Err(self
                .handle_post_cutover_authority_failure(
                    &authority,
                    &migration_id,
                    MigrationRole::Destination,
                    &operation_id,
                    "destination activated transition persistence",
                    &error,
                    RuntimeFailure::MigrationCutoverUnknown,
                    true,
                )
                .await);
        }
        // Cancellation after full activation/running is a forward completion.
        self.run_migration_completed_cancellation_gate().await;
        if let Err(error) = self
            .consume_pending_cancellation_authority(
                &authority,
                &operation_id,
                MigrationCancellationOutcome::PostSendForward,
            )
            .await
        {
            let (kind, detail) = Self::migration_authority_error_class(&error);
            warn!(
                migration_id = migration_id.as_str(),
                operation_id = op_id,
                kind,
                detail = %detail,
                "destination migration completed but pending cancellation marker consumption failed; returning non-terminal CutoverUnknown for replay drain"
            );
            return Err(RuntimeFailure::MigrationCutoverUnknown);
        }
        // ADR-056 §3: the receive worker returned cleanly long before this
        // terminal success point, and every authority write/cancellation drain
        // has succeeded. Only now is the destination snapshot safe to remove;
        // any earlier refusal/unknown/NeedsAttention path retains it.
        self.cleanup_migration_tls_snapshot(
            migration_tls_dir.as_deref(),
            MigrationRole::Destination,
        )
        .await;
        Ok(None)
    }

    /// Journal-only diagnostic NMI injection.
    ///
    /// Requires a bound Core authority and strict durable desired+observed
    /// Running state before any adapter call. Never mutates persisted power
    /// state or bumps the VM version.
    async fn inject_nmi(
        &self,
        operation: &OperationJournalEntry,
        op_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        if operation.operation.kind != OperationKind::InjectNmiVm {
            return Err(RuntimeFailure::InvalidRequest);
        }
        let MutationCommand::InjectNmiVm { vm_id } = Self::request_command(&operation.request)?
        else {
            return Err(RuntimeFailure::InvalidRequest);
        };
        cellhv_core_types::require_safe_id(vm_id.as_str(), "vm_id")
            .map_err(|_| RuntimeFailure::InvalidRequest)?;
        let subject_vm = operation
            .operation
            .require_vm_id()
            .map_err(|_| RuntimeFailure::InvalidRequest)?;
        if subject_vm != &vm_id {
            return Err(RuntimeFailure::InvalidRequest);
        }
        let Some(authority) = self.bound_migration_authority() else {
            warn!(
                vm_id = vm_id.as_str(),
                operation_id = op_id,
                "refusing NMI injection: no durable Core authority is bound to the runtime"
            );
            return Err(RuntimeFailure::InjectNmiVmStateUnobserved);
        };
        let definition = match authority.vm(vm_id.clone()).await {
            Ok(definition) => definition,
            Err(AuthorityActorError::Service(error)) if error.class() == ErrorClass::NotFound => {
                return Err(RuntimeFailure::InjectNmiVmNotFound);
            }
            Err(error) => {
                warn!(
                    vm_id = vm_id.as_str(),
                    operation_id = op_id,
                    error = %error,
                    "refusing NMI injection: durable VM state could not be read"
                );
                return Err(RuntimeFailure::Internal);
            }
        };
        if definition.observed_power_state == ObservedPowerState::Unknown {
            return Err(RuntimeFailure::InjectNmiVmStateUnobserved);
        }
        if definition.requested_power_state != RequestedPowerState::Running
            || definition.observed_power_state != ObservedPowerState::Running
        {
            return Err(RuntimeFailure::InjectNmiVmNotRunning);
        }

        // #1249 review: durable observed_power_state carries no freshness
        // timestamp. Re-probe the live adapter and require Running before the
        // guest-crashing effect, then send NMI under the SAME per-VM lifecycle
        // lock so a concurrent pause/stop cannot win between probe and send.
        // A failed/non-Running probe fails closed without mutating durable
        // state or issuing any adapter NMI request.
        info!(
            vm_id = vm_id.as_str(),
            operation_id = op_id,
            "injecting NMI via hypervisor adapter"
        );
        self.adapter
            .inject_nmi_if_running(vm_id.as_str(), Some(op_id))
            .await
            .map_err(Self::map_inject_nmi_adapter_error)?;
        Ok(None)
    }

    /// Journaled cancellation control. It performs no hypervisor effect: the
    /// durable cancellation marker was written atomically at acceptance and is
    /// consumed at the safe point by the matching `MigrateVm` role.
    async fn cancel_migration(
        &self,
        operation: &OperationJournalEntry,
    ) -> Result<Option<serde_json::Value>, RuntimeFailure> {
        if operation.operation.kind != OperationKind::CancelMigration {
            return Err(RuntimeFailure::InvalidRequest);
        }
        let MutationCommand::CancelMigration {
            migration_id,
            vm_id,
            target_role,
            target_operation_id,
            ..
        } = Self::request_command(&operation.request)?
        else {
            return Err(RuntimeFailure::InvalidRequest);
        };
        let subject_vm = operation
            .operation
            .require_vm_id()
            .map_err(|_| RuntimeFailure::InvalidRequest)?;
        if subject_vm != &vm_id {
            return Err(RuntimeFailure::InvalidRequest);
        }
        if migration_cancel_operation_id(&migration_id, target_role)
            .map_err(|_| RuntimeFailure::InvalidRequest)?
            != operation.operation.id
            || migration_operation_id(&migration_id, target_role)
                .map_err(|_| RuntimeFailure::InvalidRequest)?
                != target_operation_id
        {
            warn!(
                vm_id = vm_id.as_str(),
                operation_id = operation.operation.id.as_str(),
                migration_id = migration_id.as_str(),
                "refusing cancel migration operation whose id/target does not match its deterministic binding"
            );
            return Err(RuntimeFailure::InvalidRequest);
        }
        let authority = self.require_migration_authority()?;
        // Durable cancellation markers are persisted atomically at acceptance;
        // this control never issues a hypervisor effect. Verify the durable
        // marker exists and still matches the command before succeeding.
        let marker = match authority
            .migration_cancellation(operation.operation.id.clone())
            .await
        {
            Ok(Some(marker)) => marker,
            Ok(None) => return Err(RuntimeFailure::MigrationPreconditionFailed),
            Err(error) => {
                return Err(self
                    .early_migration_authority_failure(
                        &authority,
                        &migration_id,
                        target_role,
                        &target_operation_id,
                        "cancel migration marker read",
                        &error,
                    )
                    .await);
            }
        };
        if marker.migration_id != migration_id
            || marker.vm_id != vm_id
            || marker.target_role != target_role
            || marker.target_operation_id != target_operation_id
        {
            return Err(RuntimeFailure::MigrationPreconditionFailed);
        }
        Ok(None)
    }
}

#[async_trait::async_trait]
impl CoreVmRuntime for CloudHypervisorCoreRuntime {
    async fn execute(
        &self,
        operation: OperationJournalEntry,
    ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
        let op_id = operation.operation.id.as_str();
        match operation.operation.kind {
            OperationKind::CreateVm => self.create_vm(&operation, op_id).await,
            OperationKind::DeleteVm => self.delete_vm(&operation, op_id).await,
            OperationKind::StartVm => {
                self.start_with_fence(&operation, op_id).await?;
                Ok(None)
            }
            OperationKind::StopVm => {
                // Stop without force (matches the legacy lifecycle contract).
                let vm_id = operation
                    .operation
                    .require_vm_id()
                    .map_err(|_| RuntimeFailure::InvalidRequest)?
                    .as_str();
                if let Err(error) = self.adapter.stop_vm(vm_id, false, Some(op_id)).await {
                    self.refresh_observed_power_state(vm_id).await;
                    return Err(Self::map_err(error));
                }
                self.persist_observed_power_state(vm_id, ObservedPowerState::Stopped)
                    .await;
                Ok(None)
            }
            OperationKind::RebootVm => {
                self.start_with_fence(&operation, op_id).await?;
                Ok(None)
            }
            OperationKind::PauseVm => {
                let vm_id = operation
                    .operation
                    .require_vm_id()
                    .map_err(|_| RuntimeFailure::InvalidRequest)?
                    .as_str();
                if let Err(error) = self.adapter.pause_vm(vm_id, Some(op_id)).await {
                    self.refresh_observed_power_state(vm_id).await;
                    return Err(Self::map_err(error));
                }
                self.persist_observed_power_state(vm_id, ObservedPowerState::Paused)
                    .await;
                Ok(None)
            }
            OperationKind::ResumeVm => {
                self.resume_with_fence(&operation, op_id).await?;
                Ok(None)
            }
            // E04 snapshot/clone execute through the Core executor; the
            // executor's lock set keeps the source volume single-writer.
            OperationKind::SnapshotVolume => self.snapshot_volume(&operation, op_id).await,
            OperationKind::CloneVolume => self.clone_volume(&operation, op_id).await,
            OperationKind::DeleteVolume => self.delete_volume(&operation, op_id).await,
            OperationKind::DeleteVolumeSnapshot => {
                self.delete_volume_snapshot(&operation, op_id).await
            }
            OperationKind::CreateVolume => self.create_volume(&operation, op_id).await,
            OperationKind::ResizeVolume => self.resize_volume(&operation, op_id).await,
            OperationKind::RestoreVolume => self.restore_volume(&operation, op_id).await,
            OperationKind::SnapshotVm => self.snapshot_vm(&operation, op_id).await,
            OperationKind::RestoreSnapshot => self.restore_snapshot(&operation, op_id).await,
            // Out-of-RC-lifecycle in M2.2a: these mutate a running VM's
            // attachment set, which needs the M2.2b/M3 projection work and
            // durable handle bookkeeping. Fail closed and honest (Unsupported)
            // rather than falsely reporting Succeeded — and never the old
            // broken InvalidRequest path.
            //
            // E07 wires the volume half (attach/detach) through the durable
            // journal + the lease-before-open resource seam; the network
            // half and the snapshot/clone kinds remain journal-only here.
            OperationKind::AttachVolume => self.attach_volume(&operation, op_id).await,
            OperationKind::DetachVolume => self.detach_volume(&operation, op_id).await,
            OperationKind::UpdateVm => self.update_vm(&operation, op_id).await,
            OperationKind::AttachNetwork => self.attach_network(&operation, op_id).await,
            OperationKind::DetachNetwork => self.detach_network(&operation, op_id).await,
            OperationKind::ReplaceNetworkAttachment => {
                self.replace_network_attachment(&operation, op_id).await
            }
            OperationKind::MigrateVm => match Self::request_command(&operation.request) {
                Ok(MutationCommand::MigrateVm {
                    role: MigrationRole::Source,
                    ..
                }) => self.migrate_vm_source(&operation, op_id).await,
                Ok(MutationCommand::MigrateVm {
                    role: MigrationRole::Destination,
                    ..
                }) => self.migrate_vm_destination(&operation, op_id).await,
                Ok(_) => Err(RuntimeFailure::InvalidRequest),
                Err(failure) => Err(self
                    .park_active_migration_on_validation_failure(&operation, failure)
                    .await),
            },
            OperationKind::CancelMigration => self.cancel_migration(&operation).await,
            OperationKind::InjectNmiVm => self.inject_nmi(&operation, op_id).await,
            OperationKind::AttachIsoMedia => self.attach_iso_media(&operation, op_id).await,
            OperationKind::DetachIsoMedia => self.detach_iso_media(&operation, op_id).await,
            OperationKind::UpdateBootOrder => self.update_boot_order(&operation, op_id).await,
        }
    }

    async fn bind_migration_authority(&self, authority: AuthorityHandle) {
        match self.migration_authority.lock() {
            Ok(mut guard) => {
                *guard = Some(authority);
            }
            Err(poisoned) => {
                *poisoned.into_inner() = Some(authority);
            }
        }
    }

    fn live_compute_update_support(&self) -> bool {
        self.live_compute_update_support.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cellhv_core_types::{
        BootSpec, ComputeSpec, HypervisorTuning, NetworkAttachmentL2, NetworkAttachmentRef,
        ObservedPowerState, RequestedPowerState, ResourceVersion,
    };

    fn migration_preflight_definition(vm_id: &str) -> VmDefinition {
        VmDefinition {
            balloon: None,
            id: VmId::new(vm_id).unwrap(),

            display_name: None,
            description: None,
            labels: std::collections::BTreeMap::new(),
            name: format!("{vm_id}-guest"),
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
                qos: None,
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
            media: Vec::new(),
            boot_order: Vec::new(),
        }
    }

    fn migration_l2(
        migratable: bool,
        dhcp_mode: Option<&str>,
        l2_segment_id: Option<&str>,
        uplink_iface: Option<&str>,
    ) -> NetworkAttachmentL2 {
        NetworkAttachmentL2 {
            vlan_id: None,
            uplink_iface: uplink_iface.map(str::to_owned),
            l2_segment_id: l2_segment_id.map(str::to_owned),
            mtu: None,
            dhcp_mode: dhcp_mode.map(str::to_owned),
            migratable,
            role: Some("tenant".to_owned()),
        }
    }

    fn assert_migration_preflight_code(
        runtime: &CloudHypervisorCoreRuntime,
        definition: &VmDefinition,
        expected: &str,
    ) {
        let error = runtime
            .validate_migration_definition(definition)
            .expect_err("definition should be refused");
        match error {
            ChvError::Precondition { code, .. } => assert_eq!(code, expected),
            other => panic!("expected Precondition {expected}, got {other:?}"),
        }
    }

    #[test]
    fn migration_preflight_refusals_cover_read_only_memory_and_l2_properties() {
        let runtime = CloudHypervisorCoreRuntime::new(
            Arc::new(crate::mock::MockCloudHypervisorAdapter::default()),
            Arc::new(crate::mock::MockHostResourceController::new()),
            PathBuf::from("/tmp/chv-migration-preflight-unit"),
        );
        let valid = migration_preflight_definition("vm-valid");
        assert!(runtime.validate_migration_definition(&valid).is_ok());

        let mut with_topology = valid.clone();
        with_topology.compute = ComputeSpec::new_with_placement(
            2,
            1024,
            Some(cellhv_core_types::CpuTopology {
                threads_per_core: 1,
                cores_per_die: 2,
                dies_per_package: 1,
                packages: 1,
            }),
            None,
        )
        .unwrap();
        assert_migration_preflight_code(
            &runtime,
            &with_topology,
            "MIGRATION_UNSUPPORTED_CPU_PLACEMENT",
        );

        let mut with_core_scheduling = valid.clone();
        with_core_scheduling.compute = ComputeSpec::new_with_placement(
            2,
            1024,
            None,
            Some(cellhv_core_types::CoreScheduling::Off),
        )
        .unwrap();
        assert_migration_preflight_code(
            &runtime,
            &with_core_scheduling,
            "MIGRATION_UNSUPPORTED_CPU_PLACEMENT",
        );

        let mut read_only = valid.clone();
        read_only.storage[0].read_only = true;
        assert_migration_preflight_code(&runtime, &read_only, "MIGRATION_VOLUME_READ_ONLY");

        let mut no_tuning = valid.clone();
        no_tuning.hypervisor_tuning = None;
        assert_migration_preflight_code(&runtime, &no_tuning, "MIGRATION_MEMORY_NOT_SHARED");

        let mut unshared = valid.clone();
        unshared.hypervisor_tuning = Some(HypervisorTuning {
            memory_shared: Some(false),
            memory_hugepages: Some(false),
            ..HypervisorTuning::default()
        });
        assert_migration_preflight_code(&runtime, &unshared, "MIGRATION_MEMORY_NOT_SHARED");

        let mut hugepages_only = valid.clone();
        hugepages_only.hypervisor_tuning = Some(HypervisorTuning {
            memory_shared: Some(false),
            memory_hugepages: Some(true),
            ..HypervisorTuning::default()
        });
        assert!(runtime
            .validate_migration_definition(&hugepages_only)
            .is_ok());

        let mut no_l2 = valid.clone();
        no_l2.networks = vec![NetworkAttachmentRef {
            attachment_id: "nic-0".to_owned(),
            network_ref: "net-0".to_owned(),
            mac_address: None,
            addressing: None,
            firewall_policy_json: None,
            l2: None,
        }];
        assert_migration_preflight_code(&runtime, &no_l2, "MIGRATION_UNSUPPORTED_NETWORK");

        let invalid_l2s = [
            (
                "not-migratable",
                migration_l2(false, Some("none"), Some("seg-a"), Some("eth1")),
            ),
            (
                "chv-dhcp",
                migration_l2(true, Some("chv"), Some("seg-a"), Some("eth1")),
            ),
            (
                "absent-dhcp",
                migration_l2(true, None, Some("seg-a"), Some("eth1")),
            ),
            (
                "absent-segment",
                migration_l2(true, Some("external"), None, Some("eth1")),
            ),
            (
                "blank-segment",
                migration_l2(true, Some("external"), Some("  "), Some("eth1")),
            ),
            (
                "absent-uplink",
                migration_l2(true, Some("external"), Some("seg-a"), None),
            ),
            (
                "blank-uplink",
                migration_l2(true, Some("external"), Some("seg-a"), Some(" ")),
            ),
        ];
        for (label, l2) in invalid_l2s {
            let mut definition = valid.clone();
            definition.networks = vec![NetworkAttachmentRef {
                attachment_id: "nic-0".to_owned(),
                network_ref: "net-0".to_owned(),
                mac_address: None,
                addressing: None,
                firewall_policy_json: None,
                l2: Some(l2),
            }];
            let error = runtime
                .validate_migration_definition(&definition)
                .expect_err(label);
            match error {
                ChvError::Precondition { code, .. } => {
                    assert_eq!(code, "MIGRATION_UNSUPPORTED_NETWORK", "{label}")
                }
                other => panic!("{label}: expected Precondition, got {other:?}"),
            }
        }

        let mut valid_network = valid;
        valid_network.networks = vec![NetworkAttachmentRef {
            attachment_id: "nic-0".to_owned(),
            network_ref: "net-0".to_owned(),
            mac_address: None,
            addressing: None,
            firewall_policy_json: None,
            l2: Some(migration_l2(
                true,
                Some("external"),
                Some("seg-a"),
                Some("eth1"),
            )),
        }];
        assert!(runtime
            .validate_migration_definition(&valid_network)
            .is_ok());
    }

    #[test]
    fn migration_preflight_refusals_cover_storage_identity_and_seed_rules() {
        let runtime = CloudHypervisorCoreRuntime::new(
            Arc::new(crate::mock::MockCloudHypervisorAdapter::default()),
            Arc::new(crate::mock::MockHostResourceController::new()),
            PathBuf::from("/tmp/chv-migration-preflight-storage-unit"),
        );
        let valid = migration_preflight_definition("vm-valid");

        let mut local_class = valid.clone();
        local_class.storage[0].backend_class = Some("local".to_owned());
        assert_migration_preflight_code(
            &runtime,
            &local_class,
            "MIGRATION_UNSUPPORTED_LOCAL_STORAGE",
        );

        let mut not_migratable = valid.clone();
        not_migratable.storage[0].migratable = Some(false);
        assert_migration_preflight_code(
            &runtime,
            &not_migratable,
            "MIGRATION_UNSUPPORTED_LOCAL_STORAGE",
        );

        let mut qcow2 = valid.clone();
        qcow2.storage[0].image_type = Some("qcow2".to_owned());
        assert_migration_preflight_code(&runtime, &qcow2, "MIGRATION_UNSUPPORTED_QCOW2");

        let mut unknown_image = valid.clone();
        unknown_image.storage[0].image_type = Some("vmdk".to_owned());
        assert_migration_preflight_code(&runtime, &unknown_image, "MIGRATION_UNSUPPORTED_QCOW2");

        let mut buffered = valid.clone();
        buffered.storage[0].direct = Some(false);
        assert_migration_preflight_code(&runtime, &buffered, "MIGRATION_DISK_BUFFERED_IO");

        let mut no_direct = valid.clone();
        no_direct.storage[0].direct = None;
        assert_migration_preflight_code(&runtime, &no_direct, "MIGRATION_DISK_BUFFERED_IO");

        let mut relative_mount = valid.clone();
        relative_mount.storage[0].nfs_mount_path = Some("mnt/chv-shared".to_owned());
        assert_migration_preflight_code(&runtime, &relative_mount, "MIGRATION_DEST_PATH_MISMATCH");

        let mut blank_fsid = valid.clone();
        blank_fsid.storage[0].nfs_fsid = Some("   ".to_owned());
        assert_migration_preflight_code(&runtime, &blank_fsid, "MIGRATION_DEST_PATH_MISMATCH");

        let mut missing_mount = valid.clone();
        missing_mount.storage[0].nfs_mount_path = None;
        assert_migration_preflight_code(&runtime, &missing_mount, "MIGRATION_DEST_PATH_MISMATCH");

        let mut missing_fsid = valid.clone();
        missing_fsid.storage[0].nfs_fsid = None;
        assert_migration_preflight_code(&runtime, &missing_fsid, "MIGRATION_DEST_PATH_MISMATCH");

        let mut local_seed = valid.clone();
        local_seed.storage[0].seed_from = Some("/var/lib/images/base.iso".to_owned());
        assert_migration_preflight_code(&runtime, &local_seed, "MIGRATION_SEED_LOCAL");

        let mut escaping_seed = valid.clone();
        escaping_seed.storage[0].seed_from = Some("/mnt/chv-shared/../etc/base.iso".to_owned());
        assert_migration_preflight_code(&runtime, &escaping_seed, "MIGRATION_SEED_LOCAL");

        let temp = tempfile::tempdir().expect("tempdir");
        let mount_dir = temp.path().join("shared-mount");
        std::fs::create_dir_all(&mount_dir).unwrap();
        let seed_file = mount_dir.join("base.iso");
        std::fs::write(&seed_file, b"seed").unwrap();
        let mount_path = mount_dir.to_string_lossy().into_owned();
        let seed_path = seed_file.to_string_lossy().into_owned();

        let mut shared_seed = valid.clone();
        shared_seed.storage[0].nfs_mount_path = Some(mount_path.clone());
        shared_seed.storage[0].seed_from = Some(seed_path.clone());
        assert!(runtime.validate_migration_definition(&shared_seed).is_ok());

        // A missing seed tail is not accepted as a synthetic lexical path.
        let mut missing_seed = valid.clone();
        missing_seed.storage[0].nfs_mount_path = Some(mount_path.clone());
        missing_seed.storage[0].seed_from = Some(format!("{mount_path}/missing/base.iso"));
        assert_migration_preflight_code(&runtime, &missing_seed, "MIGRATION_SEED_LOCAL");

        // A dangling symlink seed must not be folded into the missing tail
        // (lstat sees the symlink itself and rejects it).
        let dangling = mount_dir.join("dangling.iso");
        std::os::unix::fs::symlink(mount_dir.join("missing-target.iso"), &dangling).unwrap();
        let mut dangling_seed = valid.clone();
        dangling_seed.storage[0].nfs_mount_path = Some(mount_path.clone());
        dangling_seed.storage[0].seed_from = Some(dangling.to_string_lossy().into_owned());
        assert_migration_preflight_code(&runtime, &dangling_seed, "MIGRATION_SEED_LOCAL");

        // A symlink component followed by a missing tail is rejected too.
        let outside_dir = temp.path().join("outside");
        std::fs::create_dir_all(&outside_dir).unwrap();
        let symlink_tail = mount_dir.join("alias");
        std::os::unix::fs::symlink(&outside_dir, &symlink_tail).unwrap();
        let mut symlink_missing_tail = valid;
        symlink_missing_tail.storage[0].nfs_mount_path = Some(mount_path.clone());
        symlink_missing_tail.storage[0].seed_from =
            Some(format!("{mount_path}/alias/missing/base.iso"));
        assert_migration_preflight_code(&runtime, &symlink_missing_tail, "MIGRATION_SEED_LOCAL");
    }

    #[test]
    fn migration_failure_mapping_preserves_every_contract_code() {
        let cases = [
            (
                "MIGRATION_UNSUPPORTED_LOCAL_STORAGE",
                RuntimeFailure::MigrationUnsupportedLocalStorage,
            ),
            (
                "MIGRATION_UNSUPPORTED_QCOW2",
                RuntimeFailure::MigrationUnsupportedQcow2,
            ),
            (
                "MIGRATION_VOLUME_READ_ONLY",
                RuntimeFailure::MigrationVolumeReadOnly,
            ),
            (
                "MIGRATION_DISK_BUFFERED_IO",
                RuntimeFailure::MigrationDiskBufferedIo,
            ),
            (
                "MIGRATION_DISK_SPEC_UNRESOLVED",
                RuntimeFailure::MigrationDiskSpecUnresolved,
            ),
            (
                "MIGRATION_UNSUPPORTED_NETWORK",
                RuntimeFailure::MigrationUnsupportedNetwork,
            ),
            (
                "MIGRATION_UNSUPPORTED_NAT",
                RuntimeFailure::MigrationUnsupportedNat,
            ),
            (
                "MIGRATION_CPU_INCOMPATIBLE",
                RuntimeFailure::MigrationCpuIncompatible,
            ),
            (
                "MIGRATION_MEMORY_NOT_SHARED",
                RuntimeFailure::MigrationMemoryNotShared,
            ),
            (
                "MIGRATION_DEST_PATH_MISMATCH",
                RuntimeFailure::MigrationDestPathMismatch,
            ),
            (
                "MIGRATION_DEST_CAPACITY",
                RuntimeFailure::MigrationDestCapacity,
            ),
            ("MIGRATION_IN_PROGRESS", RuntimeFailure::MigrationInProgress),
            (
                "MIGRATION_NETWORK_UNISOLATED",
                RuntimeFailure::MigrationNetworkUnisolated,
            ),
            (
                "MIGRATION_LEASE_CONFLICT",
                RuntimeFailure::MigrationLeaseConflict,
            ),
            (
                "MIGRATION_PAUSE_FIRST_UNSUPPORTED",
                RuntimeFailure::MigrationPauseFirstUnsupported,
            ),
            (
                "MIGRATION_VM_UNHEALTHY",
                RuntimeFailure::MigrationVmUnhealthy,
            ),
            ("MIGRATION_SEED_LOCAL", RuntimeFailure::MigrationSeedLocal),
            (
                "MIGRATION_ANTI_AFFINITY",
                RuntimeFailure::MigrationAntiAffinity,
            ),
            (
                "MIGRATION_DEST_CONFLICT",
                RuntimeFailure::MigrationDestConflict,
            ),
            (
                "MIGRATION_PRECONDITION_FAILED",
                RuntimeFailure::MigrationPreconditionFailed,
            ),
            (
                "MIGRATION_SOURCE_UNREACHABLE",
                RuntimeFailure::MigrationSourceUnreachable,
            ),
            (
                "MIGRATION_DEST_UNREACHABLE",
                RuntimeFailure::MigrationDestUnreachable,
            ),
            (
                "MIGRATION_ACTIVATION_FAILED",
                RuntimeFailure::MigrationActivationFailed,
            ),
            (
                "MIGRATION_CUTOVER_UNKNOWN",
                RuntimeFailure::MigrationCutoverUnknown,
            ),
            (
                "MIGRATION_SOURCE_RESUMED",
                RuntimeFailure::MigrationSourceResumed,
            ),
            (
                "MIGRATION_TIMEOUT_CANCELED",
                RuntimeFailure::MigrationTimeoutCanceled,
            ),
            (
                "MIGRATION_DID_NOT_CONVERGE",
                RuntimeFailure::MigrationDidNotConverge,
            ),
        ];
        for (code, expected) in cases {
            assert_eq!(
                CloudHypervisorCoreRuntime::migration_failure_for_code(code),
                Some(expected.clone()),
                "{code}"
            );
            assert_eq!(expected.code(), code);

            let error = ChvError::Precondition {
                code: code.to_owned(),
                reason: "contract mapping test".to_owned(),
            };
            assert_eq!(
                CloudHypervisorCoreRuntime::map_migration_pre_send_err(error),
                expected,
                "{code}"
            );
            let error = ChvError::Precondition {
                code: code.to_owned(),
                reason: "contract mapping test".to_owned(),
            };
            assert_eq!(
                CloudHypervisorCoreRuntime::migration_error_code(&error),
                code,
                "{code}"
            );
        }

        let unknown = ChvError::Precondition {
            code: "MIGRATION_NOT_IN_CONTRACT".to_owned(),
            reason: "unknown".to_owned(),
        };
        assert_eq!(
            CloudHypervisorCoreRuntime::map_migration_pre_send_err(unknown),
            RuntimeFailure::MigrationPreconditionFailed
        );
        let unknown = ChvError::Precondition {
            code: "MIGRATION_NOT_IN_CONTRACT".to_owned(),
            reason: "unknown".to_owned(),
        };
        assert_eq!(
            CloudHypervisorCoreRuntime::migration_error_code(&unknown),
            "MIGRATION_PRECONDITION_FAILED"
        );

        // A pre-send destination/local conflict maps with the same stable
        // code as its durable refusal record.
        for conflict in [
            ChvError::AlreadyExists {
                resource: "tap".to_owned(),
                id: "tap-vm-1".to_owned(),
            },
            ChvError::Conflict {
                resource: "vm".to_owned(),
                id: "vm-1".to_owned(),
            },
        ] {
            assert_eq!(
                CloudHypervisorCoreRuntime::map_migration_pre_send_err(conflict),
                RuntimeFailure::MigrationDestConflict
            );
        }
        let conflict = ChvError::Conflict {
            resource: "vm".to_owned(),
            id: "vm-1".to_owned(),
        };
        assert_eq!(
            CloudHypervisorCoreRuntime::migration_error_code(&conflict),
            "MIGRATION_DEST_CONFLICT"
        );

        let timeout = ChvError::Timeout {
            operation: "pre-send migration step".to_owned(),
            secs: 1,
        };
        assert_eq!(
            CloudHypervisorCoreRuntime::map_migration_pre_send_err(timeout),
            RuntimeFailure::MigrationPreconditionFailed
        );
        let timeout = ChvError::Timeout {
            operation: "pre-send migration step".to_owned(),
            secs: 1,
        };
        assert_eq!(
            CloudHypervisorCoreRuntime::migration_error_code(&timeout),
            "MIGRATION_PRECONDITION_FAILED"
        );
    }

    #[test]
    fn tuning_to_legacy_pins_field_parity_with_core_mirror() {
        // Fully populated on BOTH sides so the compiler forces this fixture
        // to grow whenever either struct gains a field. The total check is
        // the JSON-equality assertion below: both structs share field names
        // and 1:1 types, so a faithful translation reproduces the input
        // object exactly — any dropped, added, or swapped field breaks it.
        let tuning = cellhv_core_types::HypervisorTuning {
            cpu_nested: Some(true),
            cpu_amx: Some(false),
            cpu_kvm_hyperv: Some(true),
            memory_mergeable: Some(false),
            memory_hugepages: Some(true),
            memory_hugepage_size_bytes: Some(2_097_152),
            memory_shared: Some(false),
            memory_prefault: Some(true),
            iommu: Some(false),
            rng_src: Some("/dev/hwrng".to_string()),
            watchdog: Some(true),
            landlock_enable: Some(false),
            serial_mode: Some("Null".to_string()),
            console_mode: Some("Pty".to_string()),
            pvpanic: Some(true),
            tpm_type: Some("swtpm".to_string()),
            tpm_socket_path: Some("/run/tpm.sock".to_string()),
        };
        let overrides = tuning_to_legacy(&tuning);
        assert_eq!(
            serde_json::to_value(&overrides).unwrap(),
            serde_json::to_value(&tuning).unwrap(),
            "tuning_to_legacy must reproduce the Core object field for field"
        );
        // And the empty mirror stays empty.
        let empty = tuning_to_legacy(&cellhv_core_types::HypervisorTuning::default());
        assert_eq!(
            empty,
            chv_common::hypervisor::HypervisorOverrides::default()
        );
    }

    #[test]
    fn e04_snapshot_refusals_map_to_typed_public_failures() {
        // The executor journals only the public-safe code. Keep the E04
        // contract mapping explicit so an unsupported backend stays a
        // fail-closed `Unsupported` (never a false success), an in-use source
        // is a conflict, and a capacity refusal is distinct from a generic
        // `Internal`.
        assert!(matches!(
            CloudHypervisorCoreRuntime::map_err(ChvError::SnapshotUnsupportedBackend {
                volume_id: "vol-1".to_string(),
                backend: "nfs".to_string(),
                reason: "remote snapshot unsupported".to_string(),
            }),
            RuntimeFailure::Unsupported
        ));
        assert!(matches!(
            CloudHypervisorCoreRuntime::map_err(ChvError::SnapshotInUse {
                volume_id: "vol-1".to_string(),
                reason: "attached to a running VM".to_string(),
            }),
            RuntimeFailure::SnapshotInUse
        ));
        assert!(matches!(
            CloudHypervisorCoreRuntime::map_err(ChvError::CloneCapacity {
                volume_id: "vol-1".to_string(),
                reason: "destination full".to_string(),
            }),
            RuntimeFailure::ResourceExhausted
        ));
        // #939/#946: a copy-time local-class clone ENOSPC/EDQUOT now arrives
        // as `CloneCapacity`; a snapshot/restore copy-time one, and an
        // `nfs`-class clone (the storage-profile prefix takes precedence),
        // stay `ResourceExhausted`. Both keep the resource-exhausted class
        // instead of becoming `RuntimeUnavailable`.
        assert!(matches!(
            CloudHypervisorCoreRuntime::map_err(ChvError::ResourceExhausted {
                reason: "CAPACITY_EXHAUSTED: failed to copy file for snapshot: \
                         No space left on device (os error 28)"
                    .to_string(),
            }),
            RuntimeFailure::ResourceExhausted
        ));
    }

    /// #1032: the firmware-boot image-shape refusals keep their typed codes
    /// through the executor mapping instead of collapsing to `Internal`.
    #[test]
    fn firmware_boot_preflight_refusals_map_to_typed_public_failures() {
        let missing = CloudHypervisorCoreRuntime::map_err(ChvError::BootArtifactMissingEsp {
            detail: "root.img: no EFI system partition".to_string(),
        });
        assert_eq!(missing.code(), "BOOT_ARTIFACT_MISSING_ESP");

        let probe = CloudHypervisorCoreRuntime::map_err(ChvError::BootArtifactProbeFailed {
            reason: "root.img: short read of LBA0".to_string(),
        });
        assert_eq!(probe.code(), "BOOT_ARTIFACT_PROBE_FAILED");
    }

    #[test]
    fn boot_did_not_execute_maps_to_the_executor_retention_code() {
        // #1032: the adapter's typed boot-liveness failure must survive the
        // public-safe mapping as the same code the executor/CP key retention
        // on; a generic `Internal` would release the materialised boot volume.
        let failure = CloudHypervisorCoreRuntime::map_err(ChvError::BootDidNotExecute {
            vm_id: "vm-1".to_string(),
            detail: "no Linux kernel banner appeared within 15s".to_string(),
        });
        assert!(matches!(failure, RuntimeFailure::BootDidNotExecute));
        assert_eq!(failure.code(), "BOOT_DID_NOT_EXECUTE");
    }

    #[test]
    fn migration_authority_errors_classify_refusals_vs_store_and_transport_failures() {
        let refused = AuthorityActorError::Service(OperationServiceError::Refused {
            code: "MIGRATION_DEST_CONFLICT".to_owned(),
            reason: "destination vm already live".to_owned(),
        });
        let (kind, detail) = CloudHypervisorCoreRuntime::migration_authority_error_class(&refused);
        assert_eq!(kind, "deterministic_authority_refusal");
        assert!(detail.contains("MIGRATION_DEST_CONFLICT"), "{detail}");
        assert_eq!(
            CloudHypervisorCoreRuntime::map_migration_authority_error(refused),
            RuntimeFailure::MigrationDestConflict
        );

        let unknown_refusal = AuthorityActorError::Service(OperationServiceError::Refused {
            code: "NOT_A_MIGRATION_CODE".to_owned(),
            reason: "unmapped refusal".to_owned(),
        });
        assert_eq!(
            CloudHypervisorCoreRuntime::map_migration_authority_error(unknown_refusal),
            RuntimeFailure::MigrationPreconditionFailed
        );

        let store = AuthorityActorError::Service(OperationServiceError::Store(
            cellhv_core_store::StoreError::Conflict {
                kind: "operation",
                id: "migration:m-1:source is not running".to_owned(),
            },
        ));
        let (kind, detail) = CloudHypervisorCoreRuntime::migration_authority_error_class(&store);
        assert_eq!(kind, "authority_store_failure");
        assert!(
            detail.contains("migration:m-1:source is not running"),
            "{detail}"
        );
        assert_eq!(
            CloudHypervisorCoreRuntime::map_migration_authority_error(store),
            RuntimeFailure::Ambiguous
        );

        let service =
            AuthorityActorError::Service(OperationServiceError::Invalid("bad request".to_owned()));
        let (kind, _) = CloudHypervisorCoreRuntime::migration_authority_error_class(&service);
        assert_eq!(kind, "authority_service_failure");
        assert_eq!(
            CloudHypervisorCoreRuntime::map_migration_authority_error(service),
            RuntimeFailure::Ambiguous
        );

        let unavailable = AuthorityActorError::Unavailable;
        let (kind, _) = CloudHypervisorCoreRuntime::migration_authority_error_class(&unavailable);
        assert_eq!(kind, "authority_unavailable");
        assert_eq!(
            CloudHypervisorCoreRuntime::map_migration_authority_error(unavailable),
            RuntimeFailure::Ambiguous
        );

        let transport = AuthorityActorError::ThreadPanicked;
        let (kind, _) = CloudHypervisorCoreRuntime::migration_authority_error_class(&transport);
        assert_eq!(kind, "authority_transport_failure");
        assert_eq!(
            CloudHypervisorCoreRuntime::map_migration_authority_error(transport),
            RuntimeFailure::Ambiguous
        );
    }

    #[test]
    fn is_safe_resource_id_rejects_path_components_and_dots() {
        for safe in [
            "vm-1",
            "a.b",
            "default",
            "net-0",
            "VM_2.test",
            &"a".repeat(chv_common::SAFE_ID_MAX_LEN),
        ] {
            assert!(is_safe_resource_id(safe), "{safe} must be safe");
        }
        for unsafe_value in [
            "a/b",
            "a\\b",
            "/etc/passwd",
            "a/../b",
            ".",
            "..",
            "a..b",
            "a\0b",
            "",
            "a:b",
            "a,b",
            "a b",
            "a\tb",
            "a\nb",
            "a\u{e9}b",
            &"a".repeat(chv_common::SAFE_ID_MAX_LEN + 1),
        ] {
            assert!(
                !is_safe_resource_id(unsafe_value),
                "{unsafe_value:?} must be rejected"
            );
        }
    }

    fn write_authority_network_artifacts(
        vm_dir: &Path,
        config: serde_json::Value,
        sidecar: Option<serde_json::Value>,
    ) {
        std::fs::create_dir_all(vm_dir).expect("vm dir");
        std::fs::write(
            vm_dir.join(crate::process::VM_CONFIG_FILE_NAME),
            config.to_string(),
        )
        .expect("write vm config");
        if let Some(sidecar) = sidecar {
            std::fs::write(
                vm_dir.join(crate::process::VM_NETWORK_METADATA_FILE_NAME),
                sidecar.to_string(),
            )
            .expect("write sidecar metadata");
        }
    }

    #[test]
    fn authority_attachment_port_id_resolves_encoded_persisted_identity() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let vm_dir = tmp.path().join("vms").join("vm-encoded");
        write_authority_network_artifacts(
            &vm_dir,
            serde_json::json!({
                "net": [{
                    "id": "nic-auth::net-auth",
                    "mac": "02:00:00:00:00:a1",
                    "tap": "tap-nic-auth-net-auth",
                }]
            }),
            None,
        );
        let port_id = CloudHypervisorCoreRuntime::authority_attachment_port_id(
            "vm-encoded",
            &vm_dir,
            "nic-auth",
            "net-auth",
            "02:00:00:00:00:a1",
        )
        .expect("encoded persisted identity must resolve");
        assert_eq!(
            port_id, "nic-auth::net-auth",
            "authority fallback must synthesize the encoded #1252a port id, not the legacy bare id"
        );
    }

    #[test]
    fn authority_attachment_port_id_preserves_legacy_id_less_identity() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let vm_dir = tmp.path().join("vms").join("vm-legacy");
        write_authority_network_artifacts(
            &vm_dir,
            serde_json::json!({
                "net": [{
                    "mac": "02:00:00:00:00:a2",
                    "tap": "tap-legacy-net-auth",
                }]
            }),
            None,
        );
        let port_id = CloudHypervisorCoreRuntime::authority_attachment_port_id(
            "vm-legacy",
            &vm_dir,
            "nic-legacy",
            "net-auth",
            "02:00:00:00:00:a2",
        )
        .expect("legacy id-less persisted identity must resolve");
        assert_eq!(
            port_id, "vm-legacy-net-auth",
            "legacy id-less artifacts must keep the bare {{vm_id}}-{{network_id}} nwd id"
        );
    }

    #[test]
    fn authority_attachment_port_id_fails_closed_when_identity_version_is_ambiguous() {
        let tmp = tempfile::tempdir().expect("tempdir");

        // Conflicting durable identity versions: explicit config says encoded,
        // sidecar says legacy bare. Neither may silently win.
        let conflict_dir = tmp.path().join("vms").join("vm-conflict");
        write_authority_network_artifacts(
            &conflict_dir,
            serde_json::json!({
                "net": [{
                    "id": "nic-auth::net-auth",
                    "mac": "02:00:00:00:00:a3",
                    "tap": "tap-conflict",
                }]
            }),
            Some(serde_json::json!({
                "version": 1,
                "attachments": [{
                    "port_id": "vm-conflict-net-auth",
                    "attachment_id": "nic-auth",
                    "network_id": "net-auth",
                    "mac_address": "02:00:00:00:00:a3",
                    "ip_address": "10.200.0.3",
                    "cidr": "10.200.0.0/24",
                    "gateway": "10.200.0.1",
                }]
            })),
        );
        assert!(matches!(
            CloudHypervisorCoreRuntime::authority_attachment_port_id(
                "vm-conflict",
                &conflict_dir,
                "nic-auth",
                "net-auth",
                "02:00:00:00:00:a3",
            ),
            Err(RuntimeFailure::Conflict)
        ));

        // No durable identity evidence at all (empty net[]) is also ambiguous:
        // failing closed is safer than guessing either identity version.
        let missing_dir = tmp.path().join("vms").join("vm-missing");
        write_authority_network_artifacts(&missing_dir, serde_json::json!({"net": []}), None);
        assert!(matches!(
            CloudHypervisorCoreRuntime::authority_attachment_port_id(
                "vm-missing",
                &missing_dir,
                "nic-auth",
                "net-auth",
                "02:00:00:00:00:a4",
            ),
            Err(RuntimeFailure::Conflict)
        ));
    }

    #[test]
    fn verify_vm_dir_within_base_accepts_descendants_and_rejects_escapes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let base = tmp.path().join("vms");
        std::fs::create_dir_all(&base).expect("create base");

        // A normal strict descendant is accepted.
        let vm_dir = base.join("vm-1");
        std::fs::create_dir_all(&vm_dir).expect("create vm dir");
        assert!(verify_vm_dir_within_base(&vm_dir, &base).is_ok());

        // The base itself is NOT a strict descendant.
        assert!(matches!(
            verify_vm_dir_within_base(&base, &base),
            Err(RuntimeFailure::InvalidRequest)
        ));

        // A sibling outside the base escapes.
        let sibling = tmp.path().join("other");
        std::fs::create_dir_all(&sibling).expect("create sibling");
        assert!(matches!(
            verify_vm_dir_within_base(&sibling, &base),
            Err(RuntimeFailure::InvalidRequest)
        ));

        // Missing VM dir is an internal error (creation already happened, so a
        // missing canonical target is a real internal inconsistency).
        assert!(matches!(
            verify_vm_dir_within_base(&base.join("ghost"), &base),
            Err(RuntimeFailure::Internal)
        ));
    }

    fn boot_test_store(runtime_dir: &Path) -> crate::boot_artifacts::BootArtifactStore {
        crate::boot_artifacts::boot_artifact_store_for_runtime_dir(runtime_dir)
    }

    fn register_boot_set(
        store: &crate::boot_artifacts::BootArtifactStore,
        arch: &str,
        with_initramfs: bool,
    ) -> cellhv_core_types::BootArtifactSetRef {
        use cellhv_core_types::{BootArtifactMediaType, BootArtifactRef, BootArtifactSetManifest};
        let kernel_bytes = b"runtime-test-kernel";
        let kernel = BootArtifactRef {
            digest: format!("sha256:{}", chv_common::sha256_hex_bytes(kernel_bytes)),
            size_bytes: kernel_bytes.len() as u64,
            media_type: BootArtifactMediaType::Kernel,
            architecture: arch.to_string(),
        };
        store
            .register_artifact_bytes(&kernel, kernel_bytes)
            .expect("register kernel");
        let initramfs = if with_initramfs {
            let bytes = b"runtime-test-initramfs";
            let artifact = BootArtifactRef {
                digest: format!("sha256:{}", chv_common::sha256_hex_bytes(bytes)),
                size_bytes: bytes.len() as u64,
                media_type: BootArtifactMediaType::Initramfs,
                architecture: arch.to_string(),
            };
            store
                .register_artifact_bytes(&artifact, bytes)
                .expect("register initramfs");
            Some(artifact)
        } else {
            None
        };
        let manifest = BootArtifactSetManifest {
            version: 1,
            architecture: arch.to_string(),
            kernel_release: "6.8.0-test".to_string(),
            source_image_digest: format!("sha256:{}", "a".repeat(64)),
            kernel,
            initramfs,
        };
        store
            .register_manifest(&manifest)
            .expect("register manifest")
    }

    #[test]
    fn resolve_definition_boot_v1_resolves_verified_artifacts_without_host_paths() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let runtime_dir = tmp.path().join("agent");
        let store = boot_test_store(&runtime_dir);
        let arch = crate::boot_artifacts::current_boot_architecture();
        let set_ref = register_boot_set(&store, arch, true);
        let runtime = CloudHypervisorCoreRuntime::new(
            Arc::new(crate::mock::MockCloudHypervisorAdapter::default()),
            Arc::new(crate::mock::MockHostResourceController::new()),
            runtime_dir.clone(),
        )
        .with_boot_artifact_store(store.clone());

        let mut direct = migration_preflight_definition("vm-direct-boot");
        direct.boot = BootSpec::direct_kernel(set_ref.clone(), "console=hvc0 root=/dev/vda1 rw")
            .expect("direct boot");
        let direct_boot = runtime
            .resolve_definition_boot(&direct)
            .expect("resolve direct");
        assert_eq!(
            direct_boot.boot_mode,
            Some(cellhv_core_types::BootMode::DirectKernel)
        );
        assert!(direct_boot.kernel_path.is_file());
        assert!(direct_boot.firmware_path.is_none());
        assert!(direct_boot.initramfs_path.expect("initramfs").is_file());
        assert_eq!(
            direct_boot.cmdline.as_deref(),
            Some("console=hvc0 root=/dev/vda1 rw")
        );

        // Firmware v1 resolves from the managed store, never a legacy path.
        let firmware_bytes = b"runtime-test-firmware";
        let firmware_ref = cellhv_core_types::BootArtifactRef {
            digest: format!("sha256:{}", chv_common::sha256_hex_bytes(firmware_bytes)),
            size_bytes: firmware_bytes.len() as u64,
            media_type: cellhv_core_types::BootArtifactMediaType::Firmware,
            architecture: arch.to_string(),
        };
        store
            .register_artifact_bytes(&firmware_ref, firmware_bytes)
            .expect("register firmware");
        let mut firmware_def = migration_preflight_definition("vm-firmware-boot");
        firmware_def.boot = BootSpec::firmware_v1(firmware_ref.clone()).expect("firmware boot");
        let firmware_boot = runtime
            .resolve_definition_boot(&firmware_def)
            .expect("resolve firmware");
        assert!(firmware_boot.kernel_path.as_os_str().is_empty());
        assert!(firmware_boot
            .firmware_path
            .expect("firmware path")
            .is_file());
        assert_eq!(
            firmware_boot.boot_mode,
            Some(cellhv_core_types::BootMode::Firmware)
        );
        assert!(firmware_boot.initramfs_path.is_none());
        assert!(firmware_boot.cmdline.is_none());
    }

    #[test]
    fn resolve_definition_boot_v1_failures_are_typed_and_never_fallback() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let runtime_dir = tmp.path().join("agent");
        let store = boot_test_store(&runtime_dir);
        let arch = crate::boot_artifacts::current_boot_architecture();
        let runtime = CloudHypervisorCoreRuntime::new(
            Arc::new(crate::mock::MockCloudHypervisorAdapter::default()),
            Arc::new(crate::mock::MockHostResourceController::new()),
            runtime_dir.clone(),
        )
        .with_boot_artifact_store(store.clone());

        // Missing boot set: typed BOOT_ARTIFACT_SET_MISSING, no fallback to
        // the definition's legacy path-based boot fields.
        let missing =
            cellhv_core_types::BootArtifactSetRef::new(format!("sha256:{}", "9".repeat(64)))
                .unwrap();
        let mut def = migration_preflight_definition("vm-missing-set");
        def.boot = BootSpec::direct_kernel(missing, "root=/dev/vda1").expect("direct boot");
        assert!(matches!(
            runtime.resolve_definition_boot(&def),
            Err(ChvError::Precondition { ref code, .. }) if code == "BOOT_ARTIFACT_SET_MISSING"
        ));

        // Wrong architecture.
        let wrong_arch = if arch == "x86_64" {
            "aarch64"
        } else {
            "x86_64"
        };
        let wrong_ref = register_boot_set(&store, wrong_arch, false);
        let mut wrong = migration_preflight_definition("vm-wrong-arch");
        wrong.boot = BootSpec::direct_kernel(wrong_ref, "root=/dev/vda1").expect("direct boot");
        assert!(matches!(
            runtime.resolve_definition_boot(&wrong),
            Err(ChvError::Precondition { ref code, .. }) if code == "BOOT_ARCHITECTURE_MISMATCH"
        ));

        // Corrupted kernel bytes fail digest mismatch.
        let good_ref = register_boot_set(&store, arch, false);
        let mut corrupt = migration_preflight_definition("vm-corrupt");
        corrupt.boot = BootSpec::direct_kernel(good_ref, "root=/dev/vda1").expect("direct boot");
        let kernel_path = runtime
            .resolve_definition_boot(&corrupt)
            .expect("baseline resolve")
            .kernel_path;
        std::fs::write(&kernel_path, b"tampered-kernel").unwrap();
        assert!(matches!(
            runtime.resolve_definition_boot(&corrupt),
            Err(ChvError::Precondition { ref code, .. }) if code == "BOOT_ARTIFACT_DIGEST_MISMATCH"
        ));

        // Firmware absent from managed store fails closed with no default
        // firmware substitution.
        let missing_firmware = cellhv_core_types::BootArtifactRef {
            digest: format!("sha256:{}", "8".repeat(64)),
            size_bytes: 16,
            media_type: cellhv_core_types::BootArtifactMediaType::Firmware,
            architecture: arch.to_string(),
        };
        let mut fw = migration_preflight_definition("vm-missing-fw");
        fw.boot = BootSpec::firmware_v1(missing_firmware).expect("firmware boot");
        assert!(matches!(
            runtime.resolve_definition_boot(&fw),
            Err(ChvError::Precondition { ref code, .. }) if code == "BOOT_ARTIFACT_UNAVAILABLE"
        ));

        // Destination pre-send mapping preserves the typed boot refusal code.
        for (code, expected) in [
            ("BOOT_ARTIFACT_UNAVAILABLE", "BOOT_ARTIFACT_UNAVAILABLE"),
            (
                "BOOT_ARTIFACT_DIGEST_MISMATCH",
                "BOOT_ARTIFACT_DIGEST_MISMATCH",
            ),
            ("BOOT_ARTIFACT_SET_MISSING", "BOOT_ARTIFACT_SET_MISSING"),
            ("BOOT_ARCHITECTURE_MISMATCH", "BOOT_ARCHITECTURE_MISMATCH"),
        ] {
            let error = ChvError::Precondition {
                code: code.to_string(),
                reason: "destination boot refusal".to_string(),
            };
            assert_eq!(
                CloudHypervisorCoreRuntime::migration_error_code(&error),
                expected
            );
            assert_eq!(
                CloudHypervisorCoreRuntime::map_migration_pre_send_err(error).code(),
                expected
            );
        }
    }

    /// #1254 review: a persisted-config failure after the live balloon resize
    /// already succeeded is `OutcomeUnknown` and must map to `Ambiguous`
    /// (never a terminal Failed that would drop the live retarget from the
    /// durable operation state).
    #[test]
    fn balloon_persisted_config_failure_after_live_resize_maps_to_ambiguous() {
        let error = ChvError::OutcomeUnknown {
            operation: "vm.resize (balloon) for vm vm-1".to_string(),
            reason: "live balloon resize for vm vm-1 succeeded (status 200), but persisted \
                     next-boot config convergence failed: injected readback failure"
                .to_string(),
        };
        assert!(
            matches!(
                CloudHypervisorCoreRuntime::map_update_err(error),
                RuntimeFailure::Ambiguous
            ),
            "post-live persisted failure must stay Ambiguous, never terminal Failed"
        );
    }

    #[test]
    fn hugepage_and_migration_hugepage_refusals_map_to_typed_failures() {
        for (code, check) in [
            (
                "HUGE_PAGE_INVENTORY_UNAVAILABLE",
                (|f: RuntimeFailure| matches!(f, RuntimeFailure::HugePageInventoryUnavailable(_)))
                    as fn(RuntimeFailure) -> bool,
            ),
            ("HUGE_PAGE_SIZE_UNSUPPORTED", |f| {
                matches!(f, RuntimeFailure::HugePageSizeUnsupported(_))
            }),
            ("HUGE_PAGE_CAPACITY_EXHAUSTED", |f| {
                matches!(f, RuntimeFailure::HugePageCapacityExhausted(_))
            }),
            ("HUGE_PAGE_UPDATE_REQUIRES_STOPPED", |f| {
                matches!(f, RuntimeFailure::HugePageUpdateRequiresStopped(_))
            }),
            ("MIGRATION_HUGE_PAGE_UNSUPPORTED", |f| {
                matches!(f, RuntimeFailure::MigrationHugePageUnsupported(_))
            }),
            ("MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE", |f| {
                matches!(f, RuntimeFailure::MigrationHugePageInventoryUnavailable(_))
            }),
            ("MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED", |f| {
                matches!(f, RuntimeFailure::MigrationHugePageCapacityExhausted(_))
            }),
            ("MIGRATION_HUGE_PAGE_POLICY_MISMATCH", |f| {
                matches!(f, RuntimeFailure::MigrationHugePagePolicyMismatch(_))
            }),
        ] {
            let failure =
                CloudHypervisorCoreRuntime::hugepage_failure_for_code(code, "reason".to_string())
                    .unwrap_or_else(|| panic!("expected typed mapping for {code}"));
            assert!(check(failure), "wrong mapping for {code}");
        }
        assert!(
            CloudHypervisorCoreRuntime::hugepage_failure_for_code("NOT_HUGEPAGE", "r".into())
                .is_none()
        );
    }

    #[test]
    fn media_boot_persistence_ambiguity_maps_to_inspect_required() {
        let error = ChvError::OutcomeUnknown {
            operation: "vm.iso-media.attach".into(),
            reason: "injected durability uncertainty".into(),
        };
        let failure = CloudHypervisorCoreRuntime::map_media_persist_error(
            error,
            &StoppedMediaMutationAction::Attach {
                attachment: cellhv_core_types::IsoMediaAttachmentRef {
                    attachment_id: "media-a".into(),
                    source_path: "/srv/media/install.iso".into(),
                },
            },
        );
        assert!(matches!(failure, RuntimeFailure::Ambiguous), "{failure:?}");
    }

    #[test]
    fn media_boot_error_codes_map_only_to_matching_typed_failures() {
        let attach = StoppedMediaMutationAction::Attach {
            attachment: cellhv_core_types::IsoMediaAttachmentRef {
                attachment_id: "media-a".into(),
                source_path: "/srv/media/install.iso".into(),
            },
        };
        let detach = StoppedMediaMutationAction::Detach {
            attachment_id: "media-a".into(),
        };
        let update = StoppedMediaMutationAction::UpdateBootOrder {
            ordered_attachment_ids: vec!["disk-a".into()],
        };

        let invalid_state = || ChvError::Precondition {
            code: "ISO_MEDIA_STATE_INVALID".into(),
            reason: "tampered persisted sidecar".into(),
        };
        assert!(matches!(
            CloudHypervisorCoreRuntime::map_err(invalid_state()),
            RuntimeFailure::IsoMediaInvalid
        ));
        assert!(matches!(
            CloudHypervisorCoreRuntime::map_media_persist_error(invalid_state(), &attach),
            RuntimeFailure::IsoMediaInvalid
        ));
        assert!(matches!(
            CloudHypervisorCoreRuntime::map_media_persist_error(invalid_state(), &update),
            RuntimeFailure::IsoMediaInvalid
        ));

        let unrelated_precondition = || ChvError::Precondition {
            code: "UNRELATED_PRECONDITION".into(),
            reason: "not a boot-order direct-kernel refusal".into(),
        };
        assert!(matches!(
            CloudHypervisorCoreRuntime::map_media_persist_error(unrelated_precondition(), &update),
            RuntimeFailure::Conflict
        ));
        assert!(matches!(
            CloudHypervisorCoreRuntime::map_media_persist_error(unrelated_precondition(), &attach),
            RuntimeFailure::Conflict
        ));
        assert!(matches!(
            CloudHypervisorCoreRuntime::map_media_persist_error(unrelated_precondition(), &detach),
            RuntimeFailure::Conflict
        ));

        let duplicate_ref = ChvError::InvalidArgument {
            field: "boot_order".into(),
            reason: "duplicate boot_order attachment_id disk-a".into(),
        };
        assert!(matches!(
            CloudHypervisorCoreRuntime::map_media_persist_error(duplicate_ref, &update),
            RuntimeFailure::InvalidRequest
        ));
        let unknown_ref = ChvError::InvalidArgument {
            field: "boot_order".into(),
            reason: "boot_order attachment_id missing does not reference an existing storage or media attachment".into(),
        };
        assert!(matches!(
            CloudHypervisorCoreRuntime::map_media_persist_error(unknown_ref, &update),
            RuntimeFailure::InvalidRequest
        ));

        let direct_kernel = || ChvError::Precondition {
            code: "BOOT_ORDER_DIRECT_KERNEL_UNSUPPORTED".into(),
            reason: "non-empty boot-order updates require firmware boot".into(),
        };
        assert!(matches!(
            CloudHypervisorCoreRuntime::map_media_persist_error(direct_kernel(), &update),
            RuntimeFailure::BootOrderDirectKernelUnsupported
        ));
        assert!(matches!(
            CloudHypervisorCoreRuntime::map_err(direct_kernel()),
            RuntimeFailure::BootOrderDirectKernelUnsupported
        ));

        let detach_storage_collision = ChvError::Conflict {
            resource: "iso_media".into(),
            id: "disk-a".into(),
        };
        assert!(matches!(
            CloudHypervisorCoreRuntime::map_media_persist_error(detach_storage_collision, &detach),
            RuntimeFailure::Conflict
        ));

        let detach_referenced = || ChvError::Precondition {
            code: "ISO_MEDIA_DETACH_REFERENCED_BY_BOOT_ORDER".into(),
            reason: "detached ISO media is still referenced by boot_order".into(),
        };
        assert!(matches!(
            CloudHypervisorCoreRuntime::map_media_persist_error(detach_referenced(), &detach),
            RuntimeFailure::IsoMediaDetachReferencedByBootOrder
        ));
        assert!(matches!(
            CloudHypervisorCoreRuntime::map_err(detach_referenced()),
            RuntimeFailure::IsoMediaDetachReferencedByBootOrder
        ));

        let detach_storage_referenced = || ChvError::Precondition {
            code: "STORAGE_DETACH_REFERENCED_BY_BOOT_ORDER".into(),
            reason: "storage attachment disk-a is still referenced by boot_order".into(),
        };
        assert!(matches!(
            CloudHypervisorCoreRuntime::map_media_persist_error(
                detach_storage_referenced(),
                &detach
            ),
            RuntimeFailure::StorageDetachReferencedByBootOrder
        ));
        assert!(matches!(
            CloudHypervisorCoreRuntime::map_err(detach_storage_referenced()),
            RuntimeFailure::StorageDetachReferencedByBootOrder
        ));

        let attach_invalid_path = ChvError::InvalidArgument {
            field: "media.source_path".into(),
            reason: "outside allowlist".into(),
        };
        assert!(matches!(
            CloudHypervisorCoreRuntime::map_media_persist_error(attach_invalid_path, &attach),
            RuntimeFailure::IsoMediaInvalid
        ));
    }

    #[test]
    fn unaligned_live_memory_refusal_maps_to_granularity_unproven() {
        let error = ChvError::Precondition {
            code: crate::live_compute_granularity::LIVE_COMPUTE_UPDATE_MEMORY_GRANULARITY_UNALIGNED
                .to_string(),
            reason: "live memory target is not aligned to the measured block size".to_string(),
        };
        assert!(matches!(
            CloudHypervisorCoreRuntime::map_update_err(error),
            RuntimeFailure::LiveComputeUpdateGranularityUnproven
        ));
    }
}
