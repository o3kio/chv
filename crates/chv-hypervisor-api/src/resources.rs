//! Shared VM resource conventions and the neutral host-resource controller trait.
//!
//! This module is the low shared crate boundary for the Core-driven
//! single-effector runtime (M2.2a). It carries:
//!
//! - pure path/string conventions (VM runtime dir, API socket, bridge name,
//!   NIC id, default NIC CIDR) that both the legacy reconcile path and the Core
//!   runtime share without duplicates;
//! - [`ensure_vm_runtime_dir`] which creates the per-VM runtime directory with
//!   the canonical 0o775 mode and a tolerant `chv-stord` group chown;
//! - [`HostResourceController`], the trait through which `CloudHypervisorCoreRuntime`
//!   performs all stord/nwd side effects without depending on `chv-agent-core`.

use async_trait::async_trait;
use chv_errors::ChvError;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

// #1258: shared per-disk I/O QoS vocabulary lives in `chv-common` so
// `cellhv-core-types`, the control plane, and the runtime share one
// validation/conversion implementation without adding crate edges.
pub use chv_common::balloon::BalloonConfig;
pub use chv_common::disk_qos::{DiskQos, DISK_QOS_REFILL_TIME_MS};

/// The canonical default stord backend class for volume opens (#379).
///
/// Every agent-side class-writing open site (the legacy reconcile create
/// and re-attach loops, the Core executor, the legacy `CreateVm` RPC
/// branch, and the attach handler's spec_json parser) resolves the class
/// from the disk spec or runtime configuration; an absent value means
/// this default — byte-identical to the historical hardcoded literal, so
/// no producer setting the field means zero behavior change. It lives
/// here because it is the default vocabulary of
/// [`HostResourceController::open_volume`]'s `backend_class` parameter:
/// the one seam both `chv-agent-core` and `chv-agent-runtime-ch`
/// reference without depending on each other.
pub const DEFAULT_BACKEND_CLASS: &str = "local";

/// The stord `backend_type` vocabulary the volume-model class field
/// accepts (#379 DP3): `local` (the canonical default,
/// [`DEFAULT_BACKEND_CLASS`]), `iscsi`, `ceph`, `lvm`, and the interim
/// `nfs` class (ADR-031; served by the local file backend).
///
/// This is the single frozen list every accept-time validation of a
/// storage class references (the BFF's VM-create payload in PR 2; the
/// node capability check in PR 3) — the local aliases
/// (`local-file`/`localdisk`) stay accepted at the stord boundary only,
/// and `block` remains an `lvm` alias for the device-allowlist branch,
/// so neither appears here. DP6/#372 will pin chvctl and the BFF to
/// this same list so the surfaces never diverge again.
pub const BACKEND_CLASSES: &[&str] = &["local", "iscsi", "ceph", "lvm", "nfs"];

/// Whether `class` is one of the stord `backend_type` values (#379
/// DP3) — the accept-time vocabulary check for a volume-model storage
/// class. Unknown strings are rejected by callers (HTTP 400 at the
/// BFF); an absent value never reaches this check and means
/// [`DEFAULT_BACKEND_CLASS`].
pub fn is_known_backend_class(class: &str) -> bool {
    BACKEND_CLASSES.contains(&class)
}

/// Whether a volume of `class` may be attached to a VM on a different node
/// than the volume's own `volumes.node_id` (#1081).
///
/// `nfs` is the only storage class this repository's contracts qualify as
/// shared across hosts (ADR-031, and the shared-storage migration preflight
/// which rejects every non-`nfs` class as `MIGRATION_UNSUPPORTED_LOCAL_STORAGE`).
/// `ceph` is intentionally NOT in this set: the migration contract lists it
/// alongside `local`/`lvm`/`iscsi` as unsupported shared storage, so treating
/// it as shareable here would re-open the cross-node misdispatch this guard
/// exists to prevent. `None`/empty normalizes to `local`, and unknown classes
/// deliberately fail closed as non-shareable — a class the control plane does
/// not understand must never be assumed multi-host safe.
pub fn is_shareable_storage_class(class: Option<&str>) -> bool {
    // Match the exact token the rest of the NFS carrier path recognizes
    // (`storage_class == "nfs"`). Do not trim/case-fold here: a class the
    // control plane would not dispatch as NFS must not be treated as shared.
    matches!(class, Some("nfs"))
}

/// The volume-capacity ceiling every create surface enforces (#513
/// PR 3 consolidation): 64 TiB, in BYTES. This is the single shared
/// definition — the same constant-of-record discipline as
/// [`BACKEND_CLASSES`] above it — stated in bytes because the
/// standalone volume-create contract is bytes-denominated
/// (`capacity_bytes`, `POST /v1/volumes/create`); the GiB-denominated
/// surfaces (`volume_size_gb` in the BFF's VM-create and
/// template-create handlers, chvctl's `--disk-size-gb` mirror) derive
/// their `MAX_VOLUME_SIZE_GB` from this value. The value is the
/// historical literal on every site (64 TiB everywhere) — the
/// consolidation de-duplicated the definition, not the bound.
pub const MAX_VOLUME_BYTES: i64 = 64 * 1024 * 1024 * 1024 * 1024;

/// The default LVM volume group name (#379 DP5): mirrors `chv-stord`'s
/// own `lvm_volume_group` default (`cmd/chv-stord/src/main.rs` and
/// `chv-config`'s `StordConfig`) so the agent's LVM locator shaping and
/// the daemon's backend derivation agree when no operator key is set.
pub const DEFAULT_LVM_VOLUME_GROUP: &str = "chv-vg";

/// The standard install's `device_allowlist` (#379 DP5): the patterns
/// `scripts/install.sh` writes into `stord.toml`. The LVM locator
/// convention ([`lvm_locator`]) is shaped so this posture admits it.
pub const STANDARD_DEVICE_ALLOWLIST: &[&str] = &["/dev/dm-*", "/dev/mapper/*"];

/// The #379 DP5 LVM locator convention: a
/// `/dev/mapper/{vg}-{vid}`-shaped dm-path token.
///
/// The LVM backend *ignores* the locator (it derives the device from the
/// sanitized volume id as `/dev/{vg}/{vid}`); the locator's only role is
/// the `device_allowlist` check at the stord open boundary, which gates
/// the raw locator string for `lvm`-class opens. The standard install's
/// [`STANDARD_DEVICE_ALLOWLIST`] therefore admits this shape while it
/// would deny the bare volume id. `is_safe_id` on the volume id (the
/// agent boundary, re-sanitized in the backend) keeps the LV-name
/// component safe; the VG comes from the same operator config source as
/// the node's reported backend class (DP4).
pub fn lvm_locator(volume_group: &str, volume_id: &str) -> String {
    format!("/dev/mapper/{volume_group}-{volume_id}")
}

/// Locator option key for the interim `nfs` class's validated mount root
/// (E07.2a; `crates/chv-stord-backends` `NfsLocatorSpec`).
pub const NFS_MOUNT_PATH_OPTION: &str = "nfs_mount_path";

/// Locator option key for the export's `f_fsid` (E07.2a).
pub const NFS_FSID_OPTION: &str = "nfs_fsid";

/// Locator option key for the volume's image format (`raw`/`qcow2`).
pub const NFS_IMAGE_TYPE_OPTION: &str = "image_type";

/// Locator option key for whether the volume may be live-migrated.
pub const NFS_MIGRATABLE_OPTION: &str = "migratable";

/// Normalize a declared volume image type to the canonical `raw`/`qcow2`
/// tokens the stord locator options and Cloud Hypervisor accept.
///
/// The accept set is exactly the one [`nfs_locator_options`] enforces:
/// case-sensitive `"raw"` or `"qcow2"`. Any other value is refused, never
/// guessed at; callers that own a field name add it to the returned
/// reason. `chv-agent-runtime-ch`'s declared-type check and the legacy
/// `DiskSpec` config builder both delegate here so they cannot drift.
pub fn normalize_declared_image_type(value: &str) -> Result<&'static str, String> {
    match value {
        "raw" => Ok("raw"),
        "qcow2" => Ok("qcow2"),
        other => Err(format!("must be raw or qcow2, got '{other}'")),
    }
}

/// Validate the shared `nfs.mount_path` invariant: a non-empty absolute
/// path. A relative path would silently resolve against stord's local
/// runtime directory instead of the shared export (ADR-031 §2), so both the
/// locator and the locator-option producers refuse it at this one seam.
pub fn validate_nfs_mount_path(mount_path: &str) -> Result<(), String> {
    if mount_path.trim().is_empty() {
        return Err("nfs.mount_path must not be empty".to_string());
    }
    if !Path::new(mount_path).is_absolute() {
        return Err(format!(
            "nfs.mount_path must be an absolute path, got '{mount_path}'"
        ));
    }
    Ok(())
}

/// The one producer of the class-`nfs` locator option map (ADR-031,
/// E07.2a).
///
/// `chv-stord-backends::local::NfsLocatorSpec` requires exactly these
/// four options on create/open/destroy. The map is built here — in the
/// low shared crate both `chv-agent-core` (the legacy `DiskSpec` open
/// sites) and `chv-agent-runtime-ch` (the Core-managed open) depend on —
/// so the two authorities cannot drift on a key name or a validation
/// rule. `chv-agent-core::spec::NfsVolumeSpec::locator_options` delegates
/// here and its historical output is byte-identical.
///
/// Validation mirrors the `nfs` contract: a non-empty absolute mount path,
/// a non-empty fsid, and an image type of `raw` or `qcow2`. `migratable` is
/// serialized as the exact `true`/`false` token the backend parses.
pub fn nfs_locator_options(
    mount_path: &str,
    fsid: &str,
    image_type: &str,
    migratable: bool,
) -> Result<HashMap<String, String>, String> {
    validate_nfs_mount_path(mount_path)?;
    if fsid.trim().is_empty() {
        return Err("nfs.fsid must not be empty".to_string());
    }
    let image_type = normalize_declared_image_type(image_type)
        .map_err(|reason| format!("nfs.image_type {reason}"))?;
    let mut options = HashMap::new();
    options.insert(NFS_MOUNT_PATH_OPTION.to_string(), mount_path.to_string());
    options.insert(NFS_FSID_OPTION.to_string(), fsid.to_string());
    options.insert(NFS_IMAGE_TYPE_OPTION.to_string(), image_type.to_string());
    options.insert(
        NFS_MIGRATABLE_OPTION.to_string(),
        if migratable { "true" } else { "false" }.to_string(),
    );
    Ok(options)
}

/// The one producer of the class-`nfs` absolute volume locator:
/// `{mount_path}/{volume_id}.img` (ADR-031 §2).
///
/// E07.2a refuses a relative `nfs` locator (it would silently resolve
/// against stord's local runtime dir). The volume id is validated here so
/// the agent never constructs `/mnt/chv-shared/../../etc/x.img` in the
/// first place, even though stord's containment check would also refuse
/// it. `chv-agent-core::spec::NfsVolumeSpec::volume_locator` delegates
/// here.
pub fn nfs_volume_locator(mount_path: &str, volume_id: &str) -> Result<PathBuf, String> {
    validate_nfs_mount_path(mount_path)?;
    if !chv_common::is_safe_id(volume_id) {
        return Err(format!(
            "class nfs: volume_id '{volume_id}' is not a safe id \
             (must be a single path component)"
        ));
    }
    Ok(PathBuf::from(mount_path).join(format!("{volume_id}.img")))
}

/// Normalize a storage-class token for comparison (#379 DP4, per DP3's
/// vocabulary): the local aliases (`local-file`/`localdisk`, which
/// pre-#379 inventory probes and the stord boundary emit) fold to the
/// canonical `local`; `NULL`/empty (the volume-model default) is
/// `local` on the request side. Everything else compares verbatim.
pub fn normalize_storage_class(class: &str) -> &str {
    let class = class.trim();
    match class {
        "" | "local" | "local-file" | "localdisk" => DEFAULT_BACKEND_CLASS,
        other => other,
    }
}

/// The #379 DP4 accept-time capability predicate: does a node
/// advertising `advertised` storage classes serve a volume requesting
/// `requested` (`None` = NULL = local)?
///
/// Fail-open discipline (the #495 `ensure_*` shape): an EMPTY advertised
/// list cannot support a rejection — a node whose inventory never
/// landed, or a pre-#379 agent reporting an empty probe, keeps accepting
/// exactly as before — so that case returns `None` and callers accept.
/// `Some(false)` is the definite mismatch (reject with 400); `Some(true)`
/// is the definite match. Advertised tokens are normalized with
/// [`normalize_storage_class`] so legacy `localdisk` reports compare as
/// `local`.
pub fn node_offers_storage_class(advertised: &[String], requested: Option<&str>) -> Option<bool> {
    if advertised.is_empty() {
        return None;
    }
    let requested = normalize_storage_class(requested.unwrap_or(DEFAULT_BACKEND_CLASS));
    Some(
        advertised
            .iter()
            .any(|class| normalize_storage_class(class) == requested),
    )
}

/// Result of a successful host-side NIC attach/replace.
///
/// `tap_created` distinguishes a freshly created tap from an existing
/// same-port tap that was reused (replace or idempotent replay). Callers must
/// only delete newly created taps on rollback; a reused tap is left/restored
/// so rollback cannot destroy a pre-existing port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmNicAttachResult {
    pub namespace_handle: String,
    pub tap_handle: String,
    pub tap_created: bool,
}

/// Returns the per-VM runtime directory for the given VM.
/// This directory holds the VM's socket, logs, PID file, and other runtime artifacts.
///
/// Relocated verbatim from `crates/chv-agent-core/src/reconcile.rs` (M2.2a).
pub fn vm_runtime_dir(base: &Path, vm_id: &str) -> PathBuf {
    base.join("vms").join(vm_id)
}

/// The Cloud Hypervisor API socket for a VM runtime directory.
///
/// Unified convention across the legacy reconcile path and the Core runtime:
/// `{runtime_dir}/vms/{vm_id}/vm.sock`.
pub fn vm_api_socket(vm_dir: &Path) -> PathBuf {
    vm_dir.join("vm.sock")
}

/// The VMM pid file for a VM runtime directory (`ch.pid`).
///
/// Written by the process adapter at spawn/adoption time and removed by the
/// delete path. Shared so the adapter's own cleanup and the Core runtime's
/// orphaned-artifact cleanup (delete after a force stop) cannot drift.
pub fn vm_pid_file(vm_dir: &Path) -> PathBuf {
    vm_dir.join("ch.pid")
}

/// The persisted creation payload for a VM runtime directory
/// (`vm-config.json`).
///
/// Written by the process adapter at create time; the re-spawn and adoption
/// paths rebuild from it. Removed by the delete path (same shared-layout
/// rationale as [`vm_pid_file`]).
pub fn vm_config_file(vm_dir: &Path) -> PathBuf {
    vm_dir.join("vm-config.json")
}

/// The guest serial-console capture log for a VM runtime directory.
pub fn vm_console_log(vm_dir: &Path) -> PathBuf {
    vm_dir.join("console.log")
}

/// The previous generation of the console capture, kept by
/// [`rotate_console_log`].
pub fn vm_console_log_last(vm_dir: &Path) -> PathBuf {
    vm_dir.join("console.log.last")
}

/// Rotates the console evidence one generation back
/// (`console.log` → `console.log.last`, atomically overwriting any
/// previous generation) instead of destroying it.
///
/// The force-stop and recovery paths used to delete the log outright —
/// destroying the only record of what the guest was doing when it was
/// killed (the M2.5 freeze investigation depended on exactly this
/// evidence). One generation is kept: more would grow unbounded in the
/// runtime dir, less is what is being fixed here. A missing log is a
/// no-op (nothing to keep); other failures are returned for the caller
/// to warn about — evidence retention must never fail the stop itself.
pub async fn rotate_console_log(vm_dir: &Path) -> std::io::Result<()> {
    match tokio::fs::rename(vm_console_log(vm_dir), vm_console_log_last(vm_dir)).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Legacy-compatible NIC attachment identifier: `{vm_id}-{network_id}`.
///
/// This exactly matches `cellhv_nodecache_migration::legacy_network_attachment_id`
/// so Core attachment IDs align with the NodeCache projection (M2.2b).
pub fn nic_id(vm_id: &str, network_id: &str) -> String {
    format!("{vm_id}-{network_id}")
}

/// Default NIC subnet CIDR applied when the Core request does not carry one.
///
/// Mirrors the legacy reconcile default (`reconcile.rs` `DEFAULT_NIC_CIDR`).
/// M2.2a residual: the Core create request does not model per-NIC CIDR/gateway,
/// so the runtime always uses this default with an empty gateway.
pub const DEFAULT_NIC_CIDR: &str = "10.0.0.0/24";

/// Ensure the per-VM runtime directory exists with 0o775 permissions and,
/// when running as root and the `chv-stord` group exists, is owned by that
/// group. Both the permission fix and the group chown are best-effort: a
/// failure to chown is logged and does not fail the create (mirrors
/// `reconcile.rs:842-845` semantics).
///
/// # Errors
/// Returns [`ChvError::Io`] only if the directory cannot be created or its
/// permissions cannot be applied.
pub async fn ensure_vm_runtime_dir(vm_dir: &Path) -> Result<(), ChvError> {
    tokio::fs::create_dir_all(vm_dir)
        .await
        .map_err(|e| ChvError::Io {
            path: vm_dir.display().to_string(),
            source: e,
        })?;
    set_mode_775(vm_dir).await?;
    #[cfg(target_family = "unix")]
    chown_chv_stord(vm_dir).await;
    Ok(())
}

#[cfg(target_family = "unix")]
use std::os::unix::fs::PermissionsExt;

#[cfg(target_family = "unix")]
async fn set_mode_775(vm_dir: &Path) -> Result<(), ChvError> {
    tokio::fs::set_permissions(vm_dir, std::fs::Permissions::from_mode(0o775))
        .await
        .map_err(|e| ChvError::Io {
            path: vm_dir.display().to_string(),
            source: e,
        })
}

#[cfg(not(target_family = "unix"))]
async fn set_mode_775(vm_dir: &Path) -> Result<(), ChvError> {
    // Non-unix targets have no meaningful mode to apply; creation succeeded.
    let _ = vm_dir;
    Ok(())
}

/// Best-effort chown of the VM runtime directory to the `chv-stord` group.
/// Only attempted when running as root (non-root agents cannot change group
/// ownership) and when the group exists; any failure is logged and swallowed
/// so a missing/blocked chown never breaks VM create.
#[cfg(target_family = "unix")]
async fn chown_chv_stord(vm_dir: &Path) {
    if !nix::unistd::geteuid().is_root() {
        return;
    }
    match nix::unistd::Group::from_name("chv-stord") {
        Ok(Some(group)) => {
            if let Err(e) = nix::unistd::chown(vm_dir, None, Some(group.gid)) {
                tracing::warn!(
                    path = %vm_dir.display(),
                    error = %e,
                    "chv-stord group chown failed on vm runtime dir; continuing"
                );
            }
        }
        Ok(None) => {
            tracing::debug!(path = %vm_dir.display(), "chv-stord group not present; skipping chown");
        }
        Err(e) => {
            tracing::warn!(
                path = %vm_dir.display(),
                error = %e,
                "chv-stord group lookup failed; skipping chown"
            );
        }
    }
}

/// E03 access-mode L2 identity carried from the control plane to nwd
/// (ADR-032). Every field is optional so an absent value keeps the
/// historical bridge-only tenant topology and older producers remain
/// byte-compatible.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkL2Spec {
    /// 802.1Q tag. `None` means untagged/native VLAN access.
    pub vlan_id: Option<u32>,
    /// Physical/bond uplink the tag rides on. `None` means no access-mode
    /// realization (pure CHV-internal bridge).
    pub uplink_iface: Option<String>,
    /// Operator-declared L2 segment identity for migratable networks.
    pub l2_segment_id: Option<String>,
    /// Network MTU. `None` keeps nwd's historical default.
    pub mtu: Option<u32>,
    /// `external` / `chv` / `none` (ADR-032 §4).
    pub dhcp_mode: Option<String>,
    /// A migratable network must not host CHV-owned state (DHCP/NAT/gateway).
    pub migratable: bool,
    /// `management` / `migration` / `storage` / `tenant`.
    pub role: Option<String>,
}

impl NetworkL2Spec {
    /// Effective network MTU: explicit usable value, else the default 1500.
    /// Out-of-range explicit values are returned unchanged so nwd fails closed.
    pub fn effective_mtu(&self) -> u32 {
        match self.mtu {
            Some(mtu) if mtu > 0 => mtu,
            _ => crate::DEFAULT_NET_MTU,
        }
    }
}

/// Neutral host-resource controller consumed by the Core runtime to perform
/// the stord/nwd side effects of a VM create/delete.
///
/// The production implementation (`chv_agent_core::resources::AgentResourceController`)
/// connects a fresh `StordClient`/`NwdClient` per call, exactly matching the
/// existing agent convention. A publicly exported deterministic mock lives in
/// `crates/chv-agent-runtime-ch/src/mock.rs` so cross-crate integration tests
/// can drive both the runtime and the controller without real daemons.
/// Result of an operation-scoped standalone volume provision (row 1).
///
/// Provisioning creates only the backing carrier: no stord session, handle,
/// or lease exists after success. The returned identity is informational and
/// must not be treated as an attached/open volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvisionedVolume {
    pub volume_id: String,
    pub export_kind: String,
    pub export_path: String,
    pub size_bytes: u64,
}

/// Row 16 / B3: explicit, operation-scoped volume resize request.
///
/// The qualified Core path is a local raw standalone data volume that is
/// either detached or attached to a VM proven Stopped in durable desired and
/// observed state, with no live stord session/handle. `attached_vm_id` carries
/// the durable owner for an attached resize and is absent for detached resize.
/// Every provenance field is validated both by the runtime and by the
/// resource controller (defense in depth); nothing is inferred from an
/// ephemeral session or handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeResizeRequest {
    pub volume_id: String,
    pub backend_class: String,
    pub locator: String,
    pub options: HashMap<String, String>,
    pub expected_old_size_bytes: u64,
    pub new_size_bytes: u64,
    pub expected_generation: u64,
    pub owner_id: String,
    pub volume_kind: String,
    pub image_type: Option<String>,
    pub operation_id: String,
    pub attached_vm_id: Option<String>,
    /// ADR-053 O2a: explicit online growth intent. False preserves the
    /// existing detached/offline-attached behavior.
    pub online: bool,
    /// ADR-053 O2a: Cloud Hypervisor disk / stord attachment handle. Required
    /// safe non-empty id only when `online` is true.
    pub attachment_id: Option<String>,
}

#[async_trait]
pub trait HostResourceController: Send + Sync + 'static {
    /// Provision a standalone volume carrier without creating a stord session.
    ///
    /// Row 1 qualifies only the `local` backend class. Implementations MUST
    /// validate the safe volume id, canonical relative `{volume_id}.img`
    /// locator, local-only class, option allowlist, and size bounds before
    /// contacting stord, and MUST require a non-empty operation id for durable
    /// operation-scoped idempotency. A successful call never leaves an open
    /// session or lease.
    async fn provision_volume(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: HashMap<String, String>,
        size_bytes: u64,
        operation_id: Option<&str>,
    ) -> Result<ProvisionedVolume, ChvError>;
    /// Row 16: resize a detached, session-free standalone volume at an
    /// explicit canonical backend locator.
    ///
    /// Implementations MUST validate the safe volume id, safe owner id,
    /// `data` volume kind, local-only class, canonical `{volume_id}.img`
    /// locator, option allowlist (raw format only, no NFS fields), positive
    /// bounded sizes, growth-only bound (`new_size_bytes >
    /// expected_old_size_bytes`), positive expected generation, and a
    /// non-empty operation id before contacting stord. They MUST NOT create
    /// an open session, handle, or lease. The backend must probe the exact
    /// old size before mutating and return an error on any mismatch; a
    /// successful return means the carrier is durably grown to exactly
    /// `new_size_bytes`.
    async fn resize_volume(&self, request: VolumeResizeRequest) -> Result<(), ChvError>;

    /// Open a volume in the local backend and receive a live attachment handle
    /// plus the export path to attach to the VM.
    ///
    /// # Precondition
    /// The volume is not currently open by this VM lifecycle.
    /// # Postcondition (must be honoured by the caller)
    /// A successful open MUST be followed by [`Self::attach_volume_to_vm`] on
    /// the happy path, and by [`Self::close_volume`] on any path where the
    /// volume ends up unattached. On the happy path the eventual
    /// [`Self::detach_volume_from_vm`] MUST be followed by
    /// [`Self::close_volume`].
    ///
    /// `read_only` is the Core definition's `storage.read_only` intent. It is
    /// required so a controller can refuse a class that has no shared-reader
    /// mode (`nfs`) *before* acquiring write authority; the implementations
    /// must pass it to any lease grant unchanged.
    async fn open_volume(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        read_only: bool,
        options: HashMap<String, String>,
        operation_id: Option<&str>,
    ) -> Result<(String, String, String), ChvError>; // (volume_id, attachment_handle, export_path)

    /// Open a volume with an optional explicit, safe attachment identity
    /// (ADR-053 O2b online attach). The default implementation refuses an
    /// explicit identity so legacy/mock controllers never silently derive or
    /// ignore it; `None` preserves the historical behavior exactly.
    #[allow(clippy::too_many_arguments)]
    async fn open_volume_with_attachment(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        read_only: bool,
        options: HashMap<String, String>,
        operation_id: Option<&str>,
        attachment_id: Option<&str>,
    ) -> Result<(String, String, String), ChvError> {
        if attachment_id.is_some() {
            return Err(ChvError::Unimplemented {
                reason: "explicit online attachment identity is not supported by this resource controller".to_string(),
            });
        }
        self.open_volume(
            volume_id,
            backend_class,
            locator,
            read_only,
            options,
            operation_id,
        )
        .await
    }

    /// Attach an opened volume to a VM, returning the export kind and the final
    /// export path to present to the hypervisor.
    ///
    /// # Precondition
    /// [`Self::open_volume`] succeeded for `attachment_handle`.
    async fn attach_volume_to_vm(
        &self,
        volume_id: &str,
        vm_id: &str,
        attachment_handle: &str,
        operation_id: Option<&str>,
    ) -> Result<(String, String), ChvError>; // (export_kind, export_path)

    /// Detach a volume from a VM (non-forced).
    async fn detach_volume_from_vm(
        &self,
        volume_id: &str,
        vm_id: &str,
        force: bool,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError>;

    /// Close a previously opened volume attachment handle.
    ///
    /// # Precondition
    /// The volume has been detached (or was never attached).
    async fn close_volume(
        &self,
        volume_id: &str,
        attachment_handle: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError>;

    /// Close every stord session for `volume_id` that a detach marked
    /// `detached` (#711).
    ///
    /// A crash or failed close between detach and close leaves exactly this
    /// shape: `vm_id` empty, `runtime_status` `detached`, handle still
    /// present. The delete drain calls this after its own detach to close
    /// both the session it just detached and any leftover from an earlier
    /// interrupted attempt. Sessions still attached to a VM are never
    /// selected, and stord's close guard refuses one that a concurrent
    /// re-attach revived. `open` sessions whose attach has not landed are not
    /// selected here; the volume-delete path reclaims those separately.
    async fn close_detached_volume_sessions(
        &self,
        volume_id: &str,
        operation_id: Option<&str>,
    ) -> Result<usize, ChvError>;

    /// Materialize a snapshot of an open source volume (E04).
    ///
    /// The Core executor calls this only while holding the source volume's
    /// single-writer lock. The stord backend requires a live session for the
    /// volume; a volume with no session is a `NotFound` failure (never a
    /// silent success). Backend refusals are surfaced as typed
    /// `ChvError::SnapshotInUse` / `SnapshotUnsupportedBackend` where stord
    /// reports the corresponding contract code.
    async fn prepare_volume_snapshot(
        &self,
        volume_id: &str,
        snapshot_name: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError>;

    /// Delete one named snapshot of a detached volume.
    ///
    /// The Core executor calls this only after its provenance, generation,
    /// attachment, cached-handle, and lease gates pass. Implementations must
    /// surface stord's in-band refusals as typed errors (never a silent
    /// success), including `SnapshotUnsupportedBackend` for a detached
    /// non-local carrier and `NotFound` for a missing local artifact.
    async fn delete_volume_snapshot(
        &self,
        volume_id: &str,
        snapshot_name: &str,
        operation_id: Option<&str>,
        expected_generation: Option<u64>,
    ) -> Result<(), ChvError>;

    /// Restore one named snapshot onto a detached standalone volume.
    ///
    /// The Core executor calls this only after its provenance, generation,
    /// attachment, cached-handle, and lease gates pass. Implementations MUST
    /// validate the safe volume id, canonical snapshot name, positive expected
    /// generation, and non-empty operation id before contacting stord, and
    /// MUST NOT create an open session, handle, or lease. Stord owns the
    /// atomic detached fence, operation-scoped restore claim, snapshot
    /// identity verification, and verified copy; in-band refusals are typed
    /// errors and are never flattened to success.
    async fn restore_volume_snapshot(
        &self,
        volume_id: &str,
        snapshot_name: &str,
        operation_id: Option<&str>,
        expected_generation: Option<u64>,
    ) -> Result<(), ChvError>;

    /// Materialize a clone of `source_volume_id` under the artifact name
    /// `clone_name` (E04).
    ///
    /// In the migrated legacy RPC path `clone_name` is the target volume's
    /// id, which is also the executor's journal/lock subject. The executor
    /// holds both volume locks for the copy window: the source is read-only
    /// for the copy and the target is the only writer of the new artifact.
    /// Same session and typed-refusal rules as
    /// [`Self::prepare_volume_snapshot`].
    async fn prepare_volume_clone(
        &self,
        source_volume_id: &str,
        clone_name: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError>;

    /// Destroy a volume's backing artifact (#1080).
    ///
    /// `locator` is the class-dependent carrier locator and `options` is the
    /// validated class option map (empty for non-`nfs`, the four export
    /// identity keys for `nfs`). Implementations MUST:
    ///
    /// - validate the safe volume id, class, locator/options contract, and
    ///   path containment/symlink safety before any removal;
    /// - refuse with [`ChvError::VolumeInUse`] while any live/attached/pending
    ///   session or unconfirmed NFS lease authority remains;
    /// - be idempotent when the backing artifact is already absent;
    /// - never follow symlinks or remove a path outside the approved volume
    ///   root.
    async fn destroy_volume(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: HashMap<String, String>,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError>;

    /// Ensure a network's bridge topology exists.
    ///
    /// `l2` carries the E03 access-mode identity (ADR-032). `None` is the
    /// historical untagged, CHV-DHCP, MTU-default tenant topology, so an
    /// older caller's bytes and behavior are unchanged.
    async fn ensure_network_topology(
        &self,
        network_id: &str,
        bridge_name: &str,
        subnet_cidr: &str,
        gateway_ip: &str,
        l2: Option<&NetworkL2Spec>,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError>;

    /// Apply the network's firewall policy on the node (default-deny plus
    /// the operator's rules) via nwd.
    ///
    /// # Precondition
    /// [`Self::ensure_network_topology`] succeeded for `network_id` — nwd
    /// scopes the policy to the CHV-owned interfaces of the ensured
    /// topology and fails closed without them.
    ///
    /// Callers apply the policy ONLY when the network carries a non-empty
    /// policy snapshot: nwd engages default-deny even for an empty
    /// ruleset, which would cut a rule-less network's guests off entirely
    /// (including DHCP). `policy_version` is nwd bookkeeping (recorded for
    /// later re-scoping); a content-derived value keeps retries idempotent.
    async fn set_firewall_policy(
        &self,
        network_id: &str,
        policy_version: &str,
        policy_json: &[u8],
        operation_id: Option<&str>,
    ) -> Result<(), ChvError>;

    /// Demolish a network's host topology on this node (bridge, namespace,
    /// dnsmasq, nft table — nwd's `delete_network_topology`).
    ///
    /// # Precondition
    /// NO other VM on this node still uses `network_id` — the local
    /// teardown deletes the bridge unconditionally, and a tap still
    /// enslaved on it would cut that VM's guest off. The caller's
    /// last-detach decision must come from a durable authority
    /// ([`NetworkUsageLookup`]), never from in-memory state alone
    /// (a daemon restart empties it).
    async fn delete_network_topology(
        &self,
        network_id: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError>;

    /// Attach a NIC to a VM, returning the namespace/tap handles and whether
    /// this call created the tap (false when an existing same-port tap was
    /// reused). `multi_queue` requests a tap created with IFF_MULTI_QUEUE;
    /// pinned CH v53 requires it iff net queue_pairs > 1 (net num_queues >= 4)
    /// and a plain tap otherwise. Existing taps are reused as-is.
    #[allow(clippy::too_many_arguments)]
    async fn attach_vm_nic(
        &self,
        nic_id: &str,
        vm_id: &str,
        network_id: &str,
        mac_address: &str,
        ip_address: &str,
        multi_queue: bool,
        operation_id: Option<&str>,
    ) -> Result<VmNicAttachResult, ChvError>;

    /// Attach/replace a NIC on an existing port id, releasing the previous
    /// MAC's DHCP reservation when `replace_mac_address` is non-empty and
    /// differs from the new MAC. The default fails closed for a non-empty
    /// replacement MAC so an adapter that has not wired reservation cleanup
    /// cannot silently leak stale DHCP hosts entries.
    #[allow(clippy::too_many_arguments)]
    async fn attach_vm_nic_replacing(
        &self,
        nic_id: &str,
        vm_id: &str,
        network_id: &str,
        mac_address: &str,
        ip_address: &str,
        replace_mac_address: &str,
        multi_queue: bool,
        operation_id: Option<&str>,
    ) -> Result<VmNicAttachResult, ChvError> {
        if replace_mac_address.trim().is_empty() {
            return self
                .attach_vm_nic(
                    nic_id,
                    vm_id,
                    network_id,
                    mac_address,
                    ip_address,
                    multi_queue,
                    operation_id,
                )
                .await;
        }
        Err(ChvError::Unimplemented {
            reason: "NIC replacement DHCP reservation cleanup is unsupported by this host resource controller"
                .to_string(),
        })
    }

    /// Detach a NIC from a VM.
    ///
    /// `network_id` and `mac_address` are threaded so the detach can release
    /// the NIC's DHCP reservation in nwd (#792). An empty `mac_address` is an
    /// explicit no-op for older callers that only carried nic ids.
    async fn detach_vm_nic(
        &self,
        nic_id: &str,
        vm_id: &str,
        network_id: &str,
        mac_address: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError>;

    /// Roll back a NIC attachment after a proven pre-device failure.
    ///
    /// A tap newly created by this attach is detached as usual. A reused
    /// pre-existing tap must never be deleted; implementations release only
    /// this attachment's port metadata and DHCP reservation (restoring the
    /// reused tap's prior link state where known). The default preserves the
    /// historical detach-only behavior for test doubles that do not model a
    /// reused tap.
    #[allow(clippy::too_many_arguments)]
    async fn rollback_vm_nic_attach(
        &self,
        nic_id: &str,
        vm_id: &str,
        network_id: &str,
        mac_address: &str,
        tap_created: bool,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        if tap_created {
            self.detach_vm_nic(nic_id, vm_id, network_id, mac_address, operation_id)
                .await
        } else {
            Ok(())
        }
    }

    /// Open one migration-destination standby volume under a verified
    /// `handoff_prepare` ticket.
    ///
    /// Implementations MUST verify the prepared ticket names this node and
    /// the operation, open with `standby=true` and **no** write lease grant
    /// (never an ordinary `open_volume` grant that would fence the live
    /// source), and release only that ticket if the open fails. The default
    /// fails closed so an implementer that has not wired standby semantics
    /// can never turn a destination migration into a write open.
    async fn open_volume_standby(
        &self,
        _volume_id: &str,
        _backend_class: &str,
        _locator: &str,
        _options: HashMap<String, String>,
        _operation_id: Option<&str>,
    ) -> Result<(String, String, String), ChvError> {
        Err(ChvError::Precondition {
            code: "MIGRATION_PRECONDITION_FAILED".to_string(),
            reason: "host resource controller does not implement standby migration volume opens"
                .to_string(),
        })
    }

    /// Open one migration-destination standby volume under a verified
    /// `handoff_prepare` ticket with an optional explicit protocol session
    /// identity (the destination definition's durable `attachment_id`).
    ///
    /// Implementations MUST preserve every [`Self::open_volume_standby`]
    /// guarantee (`standby=true`, no write lease grant, prepared-ticket
    /// verification and release-on-failure) while using `attachment_id` as
    /// the explicit stord session identity so replay matches the source's
    /// create/attach session. The default fails closed for an explicit
    /// identity so legacy controllers can never silently drop it; `None`
    /// delegates to the historical standby open unchanged.
    #[allow(clippy::too_many_arguments)]
    async fn open_volume_standby_with_attachment(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        options: HashMap<String, String>,
        operation_id: Option<&str>,
        attachment_id: Option<&str>,
    ) -> Result<(String, String, String), ChvError> {
        if attachment_id.is_some() {
            return Err(ChvError::Precondition {
                code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                reason: "standby migration volume opens with an explicit attachment identity are not supported by this host resource controller".to_string(),
            });
        }
        self.open_volume_standby(volume_id, backend_class, locator, options, operation_id)
            .await
    }

    /// Observe control-plane activation by retrying a write acquire for a
    /// prepared standby volume and promoting it once to the handed-off epoch.
    /// Returns `Ok(true)` only when CP activation was observed/promoted and
    /// `Ok(false)` while the ticket remains prepared. Never self-promotes
    /// before the control plane commits activation. The default fails closed.
    async fn promote_standby_volume(
        &self,
        _volume_id: &str,
        _operation_id: Option<&str>,
    ) -> Result<bool, ChvError> {
        Err(ChvError::Precondition {
            code: "MIGRATION_ACTIVATION_FAILED".to_string(),
            reason: "host resource controller does not implement migration standby activation observation"
                .to_string(),
        })
    }

    /// Observe control-plane activation for a prepared standby volume while
    /// preserving an optional explicit protocol session identity (the
    /// destination definition's durable `attachment_id`).
    ///
    /// Implementations MUST preserve every [`Self::promote_standby_volume`]
    /// guarantee while replaying the witness promotion under the same
    /// explicit session identity used by the destination standby open. The
    /// default fails closed for an explicit identity so legacy controllers
    /// can never silently drop it; `None` delegates to the historical
    /// promotion unchanged.
    async fn promote_standby_volume_with_attachment(
        &self,
        volume_id: &str,
        operation_id: Option<&str>,
        attachment_id: Option<&str>,
    ) -> Result<bool, ChvError> {
        if attachment_id.is_some() {
            return Err(ChvError::Precondition {
                code: "MIGRATION_ACTIVATION_FAILED".to_string(),
                reason: "standby migration activation with an explicit attachment identity is not supported by this host resource controller".to_string(),
            });
        }
        self.promote_standby_volume(volume_id, operation_id).await
    }

    /// Retire the source node's cached volume lease hints for `vm_id` after a
    /// completed shared-storage migration has durably handed the VM to the
    /// destination (E09, `live-migration-cluster-spec` §5.6).
    ///
    /// The marker grants nothing and must not contact the control plane or
    /// rewrite the export witness: it only tells the source renewal tick to
    /// skip its now-stale epoch and prevents cleanup from issuing a stale
    /// release over the destination's newer authority. Called only after
    /// source completion is durably recorded, never on pre-send, rollback,
    /// failure, timeout, resumed, or unknown paths. Controllers without a
    /// lease cache keep the safe no-op default.
    async fn mark_migration_source_volume_leases_handed_off(
        &self,
        _vm_id: &str,
    ) -> Result<usize, ChvError> {
        Ok(0)
    }
}

/// One VM NIC attachment observed by a durable [`ObservedAttachmentSource`]
/// (#792). Carries the network and guest MAC so a post-restart delete can
/// detach the tap *and* release the matching DHCP reservation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VmNicAttachmentRef {
    pub nic_id: String,
    pub network_id: String,
    pub mac_address: String,
}

/// Durable answer to "does any VM other than `excluding_vm` still reference
/// `network_id` on this node?" — the last-detach teardown safety check
/// (#356 N5).
///
/// The answer MUST come from an authority that survives daemon restarts
/// (the Core store's VM definitions). In-memory runtime state is not
/// sufficient: after a restart it is empty, and "no entry references the
/// network" would falsely authorize tearing down a network a still-running
/// pre-restart VM uses — deleting its bridge would cut that VM's guest off.
///
/// Implementations MUST fail CLOSED (report in-use) whenever the underlying
/// authority cannot be read: a skipped teardown leaves observable residue,
/// a wrong teardown causes an outage.
pub trait NetworkUsageLookup: Send + Sync + 'static {
    fn network_in_use(&self, network_id: &str, excluding_vm: &str) -> bool;
}

/// Fail-closed [`NetworkUsageLookup`]: every network reports as in use, so
/// no teardown ever fires. The runtime's default before
/// `with_network_usage` wires a real authority.
pub struct AlwaysInUse;

impl NetworkUsageLookup for AlwaysInUse {
    fn network_in_use(&self, _network_id: &str, _excluding_vm: &str) -> bool {
        true
    }
}

/// Observed volume + NIC attachments for one VM, as a durable authority
/// recorded them — the delete-time fallback drain input (#405).
///
/// Produced by an [`ObservedAttachmentSource`] when the runtime's
/// in-memory side-effect map has no entry for the VM (any VM created
/// before an agent restart — the map dies with the process).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObservedVmAttachments {
    /// `(volume_id, attachment_handle)` pairs, in the source's record
    /// order. The handle is `Some` only when the source durably recorded
    /// the stord attachment handle. The delete drain no longer depends on
    /// it: detach is keyed by volume + vm, and the drain then closes every
    /// detached session for the volume from stord's session table (#711).
    pub volumes: Vec<(String, Option<String>)>,
    /// Attached NICs (id + network + guest MAC), in attach order.
    pub nics: Vec<VmNicAttachmentRef>,
}

impl ObservedVmAttachments {
    /// True when the source observed nothing to drain for the VM.
    pub fn is_empty(&self) -> bool {
        self.volumes.is_empty() && self.nics.is_empty()
    }
}

/// Durable answer to "which volume and NIC attachments did this node
/// observe for `vm_id`?" — the delete-time side-effect fallback drain's
/// input (#405).
///
/// The answer MUST come from a source that survives daemon restarts
/// (production: the NodeCache compatibility projection, whose VM axis the
/// startup rebuild re-seeds from the Core store before the executor
/// starts). In-memory runtime state is exactly what it replaces: after a
/// restart that map is empty, which is the leak being fixed.
///
/// The source is READ-ONLY from the drain's perspective: it must not
/// remove or mutate the observed state (the delete's own projection owns
/// that), so a FAILED delete can retry the fallback drain idempotently.
///
/// Implementations may return an empty attachment set when the underlying
/// state simply has no record for the VM: an absent answer only leaves the
/// pre-existing logged residual (no drain), never a wrong drain. They MUST
/// fail CLOSED with an error when durable identity evidence is ambiguous or
/// unreadable (for example conflicting persisted port ids): a wrong drain
/// must never be issued from a guessed nwd id.
#[async_trait]
pub trait ObservedAttachmentSource: Send + Sync + 'static {
    async fn observed_attachments(&self, vm_id: &str) -> Result<ObservedVmAttachments, ChvError>;
}

/// Fail-open [`ObservedAttachmentSource`]: no attachments are ever
/// observed, so the delete-time fallback drain degrades to the logged
/// M2.2a crash residual. The runtime's default before
/// `with_observed_attachments` wires a real source.
pub struct NoObservedAttachments;

#[async_trait]
impl ObservedAttachmentSource for NoObservedAttachments {
    async fn observed_attachments(&self, _vm_id: &str) -> Result<ObservedVmAttachments, ChvError> {
        Ok(ObservedVmAttachments::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_class_vocabulary_is_the_stord_backend_type_set() {
        // #379 DP3 pin: the frozen accept-time vocabulary is exactly the
        // stord `backend_type` values with "local" canonical — the local
        // aliases and the device-allowlist "block" alias are NOT accepted
        // here (they stay stord-boundary-only), and typos reject.
        for class in ["local", "iscsi", "ceph", "lvm", "nfs"] {
            assert!(
                is_known_backend_class(class),
                "{class} must be accepted (stord backend_type vocabulary)"
            );
        }
        for rejected in ["local-file", "localdisk", "block", "lvv", "Local", ""] {
            assert!(
                !is_known_backend_class(rejected),
                "{rejected} must be rejected (aliases stay at the stord boundary; typos fail closed)"
            );
        }
        assert_eq!(DEFAULT_BACKEND_CLASS, "local");
        assert!(BACKEND_CLASSES.contains(&DEFAULT_BACKEND_CLASS));
    }

    /// #513 PR 3: the single shared capacity ceiling is 64 TiB in
    /// bytes, and the GiB derivation every `volume_size_gb` site
    /// computes from it is the historical `64 * 1024` GiB literal —
    /// the consolidation must be byte-identical on both scales.
    #[test]
    fn volume_capacity_ceiling_is_64_tib_on_both_scales() {
        assert_eq!(MAX_VOLUME_BYTES, 64 * 1024 * 1024 * 1024 * 1024);
        assert_eq!(MAX_VOLUME_BYTES / 1024 / 1024 / 1024, 64 * 1024);
        assert_eq!(MAX_VOLUME_BYTES % (1024 * 1024 * 1024), 0);
    }

    /// #379 DP5: the LVM locator convention is a `/dev/mapper/{vg}-{vid}`
    /// dm-path token that the standard install's device allowlist admits
    /// (the exact patterns `install.sh` writes), while the bare volume id
    /// — the alternative the design rejected — is denied by it.
    #[test]
    fn lvm_locator_matches_the_standard_device_allowlist() {
        let locator = lvm_locator("chv-vg", "vol-1");
        assert_eq!(locator, "/dev/mapper/chv-vg-vol-1");
        // The standard fixture is prefix-glob style (stord's
        // matches_device_pattern: a trailing-* pattern matches on the
        // prefix), so the honest agent-tier fixture is the prefix check.
        let admitted = STANDARD_DEVICE_ALLOWLIST
            .iter()
            .any(|pattern| locator.starts_with(pattern.trim_end_matches('*')));
        assert!(
            admitted,
            "the DP5 locator must pass the standard device_allowlist: {locator}"
        );
        // The rejected alternative: a bare volume id matches neither
        // pattern.
        let bare = "vol-1";
        let bare_admitted = STANDARD_DEVICE_ALLOWLIST
            .iter()
            .any(|pattern| bare.starts_with(pattern.trim_end_matches('*')));
        assert!(
            !bare_admitted,
            "a bare volume id must NOT pass the standard device_allowlist"
        );
    }

    /// E07: the class-`nfs` option map has one producer shared by the
    /// legacy spec and the Core runtime; it emits exactly the four keys
    /// the stord locator contract requires and refuses the malformed
    /// inputs the legacy producer refused.
    #[test]
    fn nfs_locator_options_emit_the_exact_backend_contract() {
        let options = nfs_locator_options("/mnt/chv-shared", "0x5f3a1c2b0000000a", "raw", true)
            .expect("valid nfs identity");
        assert_eq!(options.len(), 4);
        assert_eq!(
            options.get(NFS_MOUNT_PATH_OPTION).map(String::as_str),
            Some("/mnt/chv-shared")
        );
        assert_eq!(
            options.get(NFS_FSID_OPTION).map(String::as_str),
            Some("0x5f3a1c2b0000000a")
        );
        assert_eq!(
            options.get(NFS_IMAGE_TYPE_OPTION).map(String::as_str),
            Some("raw")
        );
        assert_eq!(
            options.get(NFS_MIGRATABLE_OPTION).map(String::as_str),
            Some("true")
        );

        let buffered = nfs_locator_options("/mnt/chv-shared", "fsid", "qcow2", false)
            .expect("qcow2 is legal for a non-migratable nfs volume");
        assert_eq!(
            buffered.get(NFS_MIGRATABLE_OPTION).map(String::as_str),
            Some("false")
        );

        assert!(nfs_locator_options("", "fsid", "raw", false).is_err());
        assert!(
            nfs_locator_options("mnt/chv-shared", "fsid", "raw", false).is_err(),
            "a relative mount path must be refused, not resolved locally"
        );
        assert!(nfs_locator_options("/mnt/chv-shared", " ", "raw", false).is_err());
        assert!(nfs_locator_options("/mnt/chv-shared", "fsid", "vmdk", false).is_err());
    }

    /// E07: the `nfs` locator is the mount root plus `{volume_id}.img`,
    /// and an unsafe volume id is refused before any path is built.
    #[test]
    fn nfs_volume_locator_joins_the_validated_mount_and_refuses_unsafe_ids() {
        assert_eq!(
            nfs_volume_locator("/mnt/chv-shared", "vol-1").unwrap(),
            PathBuf::from("/mnt/chv-shared/vol-1.img")
        );
        for unsafe_id in ["../vol", "a/b", "", ".."] {
            assert!(
                nfs_volume_locator("/mnt/chv-shared", unsafe_id).is_err(),
                "{unsafe_id:?} must be refused"
            );
        }
        for relative_or_empty in ["", "mnt/chv-shared", "chv-shared/"] {
            let error = nfs_volume_locator(relative_or_empty, "vol-1")
                .expect_err("a non-absolute mount path must be refused");
            assert!(
                error.contains("nfs.mount_path"),
                "the refusal must name the field: {error}"
            );
        }
    }

    /// #379 DP4: the accept-time capability predicate — definite
    /// match/mismatch and the fail-open shapes.
    #[test]
    fn node_offers_storage_class_compares_with_normalization() {
        use super::node_offers_storage_class;
        let lvm = vec!["lvm".to_string()];
        let local = vec!["local".to_string()];
        let legacy_probe = vec!["localdisk".to_string(), "nfs".to_string()];
        // Definite matches.
        assert_eq!(node_offers_storage_class(&lvm, Some("lvm")), Some(true));
        assert_eq!(node_offers_storage_class(&local, None), Some(true));
        assert_eq!(
            node_offers_storage_class(&legacy_probe, Some("local")),
            Some(true),
            "a legacy localdisk probe report serves a local-class volume"
        );
        // Definite mismatches (NULL = local: an lvm-only node cannot
        // serve a class-less volume — stord is single-backend).
        assert_eq!(node_offers_storage_class(&lvm, None), Some(false));
        assert_eq!(node_offers_storage_class(&lvm, Some("local")), Some(false));
        assert_eq!(node_offers_storage_class(&local, Some("lvm")), Some(false));
        assert_eq!(node_offers_storage_class(&local, Some("ceph")), Some(false));
        // Fail-open: an empty/never-reported list never rejects.
        assert_eq!(node_offers_storage_class(&[], Some("lvm")), None);
        assert_eq!(node_offers_storage_class(&[], None), None);
    }

    /// #379 DP3/DP4: normalization folds the local aliases and the
    /// empty/NULL request into the canonical `local`.
    #[test]
    fn normalize_storage_class_folds_local_aliases() {
        use super::normalize_storage_class;
        for class in ["", " ", "local", "local-file", "localdisk"] {
            assert_eq!(normalize_storage_class(class), "local");
        }
        assert_eq!(normalize_storage_class("lvm"), "lvm");
        assert_eq!(normalize_storage_class("ceph"), "ceph");
    }

    /// #1081: only `nfs` is qualified as cross-node shareable. `ceph` is
    /// explicitly in the migration contract's unsupported-local set, and
    /// unknown classes fail closed as non-shareable rather than being
    /// assumed multi-host safe.
    #[test]
    fn shareable_storage_class_is_nfs_only() {
        use super::is_shareable_storage_class;
        assert!(is_shareable_storage_class(Some("nfs")));
        for class in [
            None,
            Some(""),
            Some("local"),
            Some("local-file"),
            Some("localdisk"),
            Some("lvm"),
            Some("iscsi"),
            Some("ceph"),
            Some("NFS"),
            Some("future-shared-fs"),
        ] {
            assert!(
                !is_shareable_storage_class(class),
                "{class:?} must be treated as node-local"
            );
        }
    }

    #[tokio::test]
    async fn rotate_console_log_keeps_exactly_one_generation() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(vm_console_log(dir.path()), b"gen-2").unwrap();
        std::fs::write(vm_console_log_last(dir.path()), b"gen-1").unwrap();

        rotate_console_log(dir.path()).await.unwrap();

        assert!(
            !vm_console_log(dir.path()).exists(),
            "the live log must be rotated away"
        );
        assert_eq!(
            std::fs::read(vm_console_log_last(dir.path())).unwrap(),
            b"gen-2",
            "the rename must atomically overwrite the previous generation"
        );
    }

    #[tokio::test]
    async fn rotate_console_log_without_a_log_is_a_no_op() {
        let dir = tempfile::tempdir().unwrap();
        // No console.log: nothing to keep — not an error (the stop must
        // never fail on evidence retention).
        rotate_console_log(dir.path()).await.unwrap();
        assert!(!vm_console_log_last(dir.path()).exists());
    }

    type StandbyDefaultCall = (
        String,
        String,
        String,
        HashMap<String, String>,
        Option<String>,
    );

    #[derive(Default)]
    struct StandbyDefaultProbe {
        standby_calls: std::sync::Mutex<Vec<StandbyDefaultCall>>,
        promote_calls: std::sync::Mutex<Vec<(String, Option<String>)>>,
    }

    fn unsupported_stub<T>() -> Result<T, ChvError> {
        Err(ChvError::Unimplemented {
            reason: "unused HostResourceController stub in standby default test".to_string(),
        })
    }

    #[async_trait]
    impl HostResourceController for StandbyDefaultProbe {
        async fn provision_volume(
            &self,
            _volume_id: &str,
            _backend_class: &str,
            _locator: &str,
            _options: HashMap<String, String>,
            _size_bytes: u64,
            _operation_id: Option<&str>,
        ) -> Result<ProvisionedVolume, ChvError> {
            unsupported_stub()
        }

        async fn resize_volume(&self, _request: VolumeResizeRequest) -> Result<(), ChvError> {
            unsupported_stub()
        }

        async fn open_volume(
            &self,
            _volume_id: &str,
            _backend_class: &str,
            _locator: &str,
            _read_only: bool,
            _options: HashMap<String, String>,
            _operation_id: Option<&str>,
        ) -> Result<(String, String, String), ChvError> {
            unsupported_stub()
        }

        async fn attach_volume_to_vm(
            &self,
            _volume_id: &str,
            _vm_id: &str,
            _attachment_handle: &str,
            _operation_id: Option<&str>,
        ) -> Result<(String, String), ChvError> {
            unsupported_stub()
        }

        async fn detach_volume_from_vm(
            &self,
            _volume_id: &str,
            _vm_id: &str,
            _force: bool,
            _operation_id: Option<&str>,
        ) -> Result<(), ChvError> {
            unsupported_stub()
        }

        async fn close_volume(
            &self,
            _volume_id: &str,
            _attachment_handle: &str,
            _operation_id: Option<&str>,
        ) -> Result<(), ChvError> {
            unsupported_stub()
        }

        async fn close_detached_volume_sessions(
            &self,
            _volume_id: &str,
            _operation_id: Option<&str>,
        ) -> Result<usize, ChvError> {
            unsupported_stub()
        }

        async fn prepare_volume_snapshot(
            &self,
            _volume_id: &str,
            _snapshot_name: &str,
            _operation_id: Option<&str>,
        ) -> Result<(), ChvError> {
            unsupported_stub()
        }

        async fn delete_volume_snapshot(
            &self,
            _volume_id: &str,
            _snapshot_name: &str,
            _operation_id: Option<&str>,
            _expected_generation: Option<u64>,
        ) -> Result<(), ChvError> {
            unsupported_stub()
        }

        async fn restore_volume_snapshot(
            &self,
            _volume_id: &str,
            _snapshot_name: &str,
            _operation_id: Option<&str>,
            _expected_generation: Option<u64>,
        ) -> Result<(), ChvError> {
            unsupported_stub()
        }

        async fn prepare_volume_clone(
            &self,
            _source_volume_id: &str,
            _clone_name: &str,
            _operation_id: Option<&str>,
        ) -> Result<(), ChvError> {
            unsupported_stub()
        }

        async fn destroy_volume(
            &self,
            _volume_id: &str,
            _backend_class: &str,
            _locator: &str,
            _options: HashMap<String, String>,
            _operation_id: Option<&str>,
        ) -> Result<(), ChvError> {
            unsupported_stub()
        }

        async fn ensure_network_topology(
            &self,
            _network_id: &str,
            _bridge_name: &str,
            _subnet_cidr: &str,
            _gateway_ip: &str,
            _l2: Option<&NetworkL2Spec>,
            _operation_id: Option<&str>,
        ) -> Result<(), ChvError> {
            unsupported_stub()
        }

        async fn set_firewall_policy(
            &self,
            _network_id: &str,
            _policy_version: &str,
            _policy_json: &[u8],
            _operation_id: Option<&str>,
        ) -> Result<(), ChvError> {
            unsupported_stub()
        }

        async fn delete_network_topology(
            &self,
            _network_id: &str,
            _operation_id: Option<&str>,
        ) -> Result<(), ChvError> {
            unsupported_stub()
        }

        async fn attach_vm_nic(
            &self,
            _nic_id: &str,
            _vm_id: &str,
            _network_id: &str,
            _mac_address: &str,
            _ip_address: &str,
            _multi_queue: bool,
            _operation_id: Option<&str>,
        ) -> Result<VmNicAttachResult, ChvError> {
            unsupported_stub()
        }

        async fn detach_vm_nic(
            &self,
            _nic_id: &str,
            _vm_id: &str,
            _network_id: &str,
            _mac_address: &str,
            _operation_id: Option<&str>,
        ) -> Result<(), ChvError> {
            unsupported_stub()
        }

        async fn open_volume_standby(
            &self,
            volume_id: &str,
            backend_class: &str,
            locator: &str,
            options: HashMap<String, String>,
            operation_id: Option<&str>,
        ) -> Result<(String, String, String), ChvError> {
            self.standby_calls.lock().unwrap().push((
                volume_id.to_string(),
                backend_class.to_string(),
                locator.to_string(),
                options,
                operation_id.map(str::to_string),
            ));
            Ok((
                volume_id.to_string(),
                format!("handle-{volume_id}"),
                format!("/exports/{volume_id}"),
            ))
        }

        async fn promote_standby_volume(
            &self,
            volume_id: &str,
            operation_id: Option<&str>,
        ) -> Result<bool, ChvError> {
            self.promote_calls
                .lock()
                .unwrap()
                .push((volume_id.to_string(), operation_id.map(str::to_string)));
            Ok(true)
        }
    }

    /// #1396: legacy controllers that only implement the historical standby
    /// promotion must fail closed for an explicit attachment identity and must
    /// not silently drop it, while `None` delegates unchanged.
    #[tokio::test]
    async fn promote_standby_volume_with_attachment_default_refuses_explicit_id_and_delegates_none()
    {
        let controller = StandbyDefaultProbe::default();
        let error = controller
            .promote_standby_volume_with_attachment(
                "vol-1",
                Some("op-activate-explicit"),
                Some("disk-explicit-1"),
            )
            .await
            .expect_err("default explicit-id standby promotion must fail closed");
        match error {
            ChvError::Precondition { code, reason } => {
                assert_eq!(code, "MIGRATION_ACTIVATION_FAILED");
                assert!(
                    reason.contains("explicit attachment identity"),
                    "refusal must name the unsupported explicit identity: {reason}"
                );
            }
            other => panic!("expected typed Precondition refusal, got {other:?}"),
        }
        assert!(
            controller.promote_calls.lock().unwrap().is_empty(),
            "explicit refusal must happen before delegating to the legacy promotion"
        );

        assert!(controller
            .promote_standby_volume_with_attachment("vol-1", Some("op-activate-none"), None)
            .await
            .expect("None attachment identity must delegate to the legacy standby promotion"));
        assert_eq!(
            controller.promote_calls.lock().unwrap().as_slice(),
            &[("vol-1".to_string(), Some("op-activate-none".to_string()))]
        );
    }

    /// #1396: legacy controllers that only implement the historical standby
    /// open must fail closed for an explicit attachment identity and must not
    /// silently drop it, while `None` delegates unchanged.
    #[tokio::test]
    async fn open_volume_standby_with_attachment_default_refuses_explicit_id_and_delegates_none() {
        let controller = StandbyDefaultProbe::default();
        let options = HashMap::from([("image_type".to_string(), "raw".to_string())]);
        let error = controller
            .open_volume_standby_with_attachment(
                "vol-1",
                "nfs",
                "/mnt/chv-shared/vol-1.img",
                options.clone(),
                Some("op-standby-explicit"),
                Some("disk-explicit-1"),
            )
            .await
            .expect_err("default explicit-id standby open must fail closed");
        match error {
            ChvError::Precondition { code, reason } => {
                assert_eq!(code, "MIGRATION_PRECONDITION_FAILED");
                assert!(
                    reason.contains("explicit attachment identity"),
                    "refusal must name the unsupported explicit identity: {reason}"
                );
            }
            other => panic!("expected typed Precondition refusal, got {other:?}"),
        }
        assert!(
            controller.standby_calls.lock().unwrap().is_empty(),
            "explicit refusal must happen before delegating to the legacy standby open"
        );

        let opened = controller
            .open_volume_standby_with_attachment(
                "vol-1",
                "nfs",
                "/mnt/chv-shared/vol-1.img",
                options.clone(),
                Some("op-standby-none"),
                None,
            )
            .await
            .expect("None attachment identity must delegate to the legacy standby open");
        assert_eq!(
            opened,
            (
                "vol-1".to_string(),
                "handle-vol-1".to_string(),
                "/exports/vol-1".to_string()
            )
        );
        assert_eq!(
            controller.standby_calls.lock().unwrap().as_slice(),
            &[(
                "vol-1".to_string(),
                "nfs".to_string(),
                "/mnt/chv-shared/vol-1.img".to_string(),
                options,
                Some("op-standby-none".to_string()),
            )]
        );
    }
}
