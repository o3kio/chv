//! Durable per-VM ADR-022 v1 boot identity sidecar.
//!
//! `vm-config.json` must remain the exact Cloud Hypervisor `vm.create`
//! payload and cannot carry unknown top-level keys, so the durable v1 boot
//! contract identity (mode, firmware/boot-set digest reference, command line,
//! and the stable SMBIOS platform identity) is persisted in a per-VM sidecar
//! (`vm-boot-identity.json`) written through the same pinned no-follow VM
//! directory fd as the config itself.
//!
//! Both VMM respawn and snapshot restore re-resolve and verify the referenced
//! artifacts from the node-local managed store and require the persisted
//! payload paths, command line, and normalized platform identity to match the
//! durable identity. Missing or corrupt identity state fails closed with a
//! typed `BOOT_*` precondition; there is never a firmware fallback.

use cellhv_core_types::ChvError;
use cellhv_core_types::VmBootSpecV1;
use chv_hypervisor_api::VmConfig;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::boot_artifacts::{
    boot_artifact_root_for_runtime_dir, boot_artifact_store_for_runtime_dir,
};
use crate::restore_marker::{ConfinedAtomicWriteError, ConfinedRegularFileCleanup, ConfinedVmDir};

/// Sidecar leaf name under a VM runtime directory.
pub const VM_BOOT_IDENTITY_FILE_NAME: &str = "vm-boot-identity.json";

/// Maximum accepted sidecar size. The record is one bounded boot identity and
/// optional platform identity; larger files are malformed.
const MAX_BOOT_IDENTITY_BYTES: u64 = 64 * 1024;

fn precondition(code: &str, reason: impl Into<String>) -> ChvError {
    ChvError::Precondition {
        code: code.to_string(),
        reason: reason.into(),
    }
}

/// Durable v1 boot identity persisted beside `vm-config.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistedVmBootIdentity {
    pub version: u32,
    pub boot: VmBootSpecV1,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform_identity: Option<chv_common::platform::PlatformIdentity>,
}

impl PersistedVmBootIdentity {
    fn validate_shape(&self) -> Result<(), ChvError> {
        if self.version != 1 {
            return Err(precondition(
                "BOOT_IDENTITY_INVALID",
                format!(
                    "unsupported persisted boot identity version {}; expected 1",
                    self.version
                ),
            ));
        }
        self.boot
            .validate()
            .map_err(|error| precondition("BOOT_IDENTITY_INVALID", error.to_string()))?;
        if let Some(identity) = &self.platform_identity {
            identity.validate().map_err(|reason| {
                precondition(
                    "BOOT_IDENTITY_INVALID",
                    format!("persisted boot identity platform identity is invalid: {reason}"),
                )
            })?;
        }
        Ok(())
    }
}

/// Derive the agent runtime root from a VM runtime directory laid out as
/// `<runtime_root>/vms/<vm_id>`.
pub fn boot_runtime_root_from_vm_dir(vm_dir: &Path) -> Option<PathBuf> {
    let vms_dir = vm_dir.parent()?;
    if vms_dir.file_name()? != "vms" {
        return None;
    }
    vms_dir.parent().map(Path::to_path_buf)
}

fn vm_id_from_vm_dir(vm_dir: &Path) -> Result<&str, ChvError> {
    vm_dir
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| {
            precondition(
                "BOOT_IDENTITY_INVALID",
                "vm runtime directory has no valid vm id component",
            )
        })
}

fn managed_store_path_roots(runtime_root: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    roots.push(boot_artifact_root_for_runtime_dir(runtime_root));
    if let Ok(canonical_runtime) = std::fs::canonicalize(runtime_root) {
        let canonical_store = boot_artifact_root_for_runtime_dir(&canonical_runtime);
        if !roots.contains(&canonical_store) {
            roots.push(canonical_store);
        }
    }
    roots
}

fn payload_boot_paths(payload: Option<&serde_json::Map<String, serde_json::Value>>) -> Vec<&str> {
    let Some(payload) = payload else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for key in ["kernel", "firmware", "initramfs"] {
        if let Some(value) = payload.get(key).and_then(|value| value.as_str()) {
            paths.push(value);
        }
    }
    paths
}

/// Whether `path` has the structure of a managed boot artifact object path
/// (`.../boot-artifacts/objects/sha256/<64 lowercase hex>`). This deliberately
/// does not depend on the local runtime root: a received migration config can
/// reference the source node's managed store path, which still proves the VM
/// is v1 even when the destination sidecar is missing.
fn path_has_managed_artifact_shape(path: &Path) -> bool {
    let mut components = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::RootDir => {}
            std::path::Component::Normal(part) => match part.to_str() {
                Some(part) => components.push(part),
                None => return false,
            },
            _ => return false,
        }
    }
    let Some(digest_hex) = components.last() else {
        return false;
    };
    if digest_hex.len() != 64
        || !digest_hex
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return false;
    }
    let expected = ["boot-artifacts", "objects", "sha256"];
    components
        .len()
        .checked_sub(expected.len() + 1)
        .is_some_and(|start| components.get(start..start + expected.len()) == Some(&expected[..]))
}

fn payload_has_v1_markers(
    payload: Option<&serde_json::Map<String, serde_json::Value>>,
    runtime_root: Option<&Path>,
) -> bool {
    let roots = runtime_root
        .map(managed_store_path_roots)
        .unwrap_or_default();
    payload_boot_paths(payload).into_iter().any(|path| {
        let candidate = Path::new(path);
        path_has_managed_artifact_shape(candidate)
            || roots.iter().any(|root| candidate.starts_with(root))
    })
}

/// Read and strictly validate the persisted boot identity sidecar.
///
/// Returns `Ok(None)` when the sidecar is absent. Corrupt, symlinked,
/// oversized, or non-regular sidecars fail closed.
pub fn read_boot_identity(vm_dir: &Path) -> Result<Option<PersistedVmBootIdentity>, ChvError> {
    let confined = ConfinedVmDir::open(vm_dir).map_err(|reason| {
        precondition(
            "BOOT_IDENTITY_INVALID",
            format!("cannot open vm runtime dir for boot identity: {reason}"),
        )
    })?;
    let bytes = confined
        .read_bounded_file(
            VM_BOOT_IDENTITY_FILE_NAME,
            MAX_BOOT_IDENTITY_BYTES,
            "persisted vm boot identity",
        )
        .map_err(|reason| precondition("BOOT_IDENTITY_INVALID", reason))?;
    let Some(bytes) = bytes else {
        return Ok(None);
    };
    let value = crate::restore_marker::parse_strict_json(&bytes, "persisted vm boot identity")
        .map_err(|reason| precondition("BOOT_IDENTITY_INVALID", reason))?;
    let identity: PersistedVmBootIdentity = serde_json::from_value(value).map_err(|error| {
        precondition(
            "BOOT_IDENTITY_INVALID",
            format!("persisted vm boot identity is malformed: {error}"),
        )
    })?;
    identity.validate_shape()?;
    Ok(Some(identity))
}

fn payload_optional_string<'a>(
    payload: &'a serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<Option<&'a str>, ChvError> {
    match payload.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(value)) => Ok(Some(value.as_str())),
        Some(_) => Err(precondition(
            "BOOT_PAYLOAD_MISMATCH",
            format!("persisted boot payload field {key:?} must be a string or null"),
        )),
    }
}

fn require_payload_string<'a>(
    payload: &'a serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<&'a str, ChvError> {
    payload_optional_string(payload, key)?.ok_or_else(|| {
        precondition(
            "BOOT_PAYLOAD_MISMATCH",
            format!("persisted boot payload is missing required field {key:?}"),
        )
    })
}

fn require_no_payload_field(
    payload: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<(), ChvError> {
    if payload_optional_string(payload, key)?.is_some() {
        return Err(precondition(
            "BOOT_PAYLOAD_MISMATCH",
            format!("persisted boot payload must not carry field {key:?} for this boot mode"),
        ));
    }
    Ok(())
}

fn validate_payload_matches_identity(
    vm_dir: &Path,
    persisted_config: &serde_json::Value,
    identity: &PersistedVmBootIdentity,
) -> Result<(), ChvError> {
    let runtime_root = boot_runtime_root_from_vm_dir(vm_dir).ok_or_else(|| {
        precondition(
            "BOOT_IDENTITY_INVALID",
            "cannot derive agent runtime root from vm runtime directory for boot identity resolution",
        )
    })?;
    let vm_id = vm_id_from_vm_dir(vm_dir)?;
    if let Some(platform_identity) = &identity.platform_identity {
        platform_identity
            .validate_with_vm_id(vm_id)
            .map_err(|reason| {
                precondition(
                    "BOOT_IDENTITY_INVALID",
                    format!("persisted boot identity platform identity is invalid: {reason}"),
                )
            })?;
    }
    crate::restore_marker::validate_persisted_platform_matches_identity(
        persisted_config,
        vm_id,
        identity.platform_identity.as_ref(),
    )
    .map_err(|reason| {
        precondition(
            "BOOT_IDENTITY_MISMATCH",
            format!("persisted platform identity does not match durable boot identity: {reason}"),
        )
    })?;

    let store = boot_artifact_store_for_runtime_dir(&runtime_root);
    let empty = serde_json::Map::new();
    let payload = persisted_config
        .get("payload")
        .and_then(|value| value.as_object())
        .unwrap_or(&empty);

    match &identity.boot {
        VmBootSpecV1::Firmware { firmware } => {
            let resolved = store.resolve_firmware(firmware)?;
            let expected = resolved.to_string_lossy();
            let actual = require_payload_string(payload, "firmware")?;
            if actual != expected.as_ref() {
                return Err(precondition(
                    "BOOT_PAYLOAD_MISMATCH",
                    format!(
                        "persisted firmware payload {actual:?} does not match the resolved firmware artifact"
                    ),
                ));
            }
            for forbidden in ["kernel", "cmdline", "initramfs"] {
                require_no_payload_field(payload, forbidden)?;
            }
        }
        VmBootSpecV1::DirectKernel { boot_set, cmdline } => {
            let resolved = store.resolve_boot_set(boot_set)?;
            let expected_kernel = resolved.kernel_path.to_string_lossy();
            let actual_kernel = require_payload_string(payload, "kernel")?;
            if actual_kernel != expected_kernel.as_ref() {
                return Err(precondition(
                    "BOOT_PAYLOAD_MISMATCH",
                    format!(
                        "persisted kernel payload {actual_kernel:?} does not match the resolved boot-set kernel"
                    ),
                ));
            }
            let actual_cmdline = require_payload_string(payload, "cmdline")?;
            if actual_cmdline != cmdline.as_str() {
                return Err(precondition(
                    "BOOT_PAYLOAD_MISMATCH",
                    "persisted cmdline does not match the durable boot identity cmdline",
                ));
            }
            match &resolved.initramfs_path {
                Some(path) => {
                    let expected_initramfs = path.to_string_lossy();
                    let actual_initramfs = require_payload_string(payload, "initramfs")?;
                    if actual_initramfs != expected_initramfs.as_ref() {
                        return Err(precondition(
                            "BOOT_PAYLOAD_MISMATCH",
                            "persisted initramfs payload does not match the resolved boot-set initramfs",
                        ));
                    }
                }
                None => require_no_payload_field(payload, "initramfs")?,
            }
            require_no_payload_field(payload, "firmware")?;
        }
    }
    Ok(())
}

/// Validate that a persisted `vm-config.json` payload agrees with the VM's
/// durable v1 boot identity (if any), re-resolving and re-verifying all
/// referenced boot artifacts from the node-local managed store.
///
/// Legacy VMs without a sidecar are accepted only when their payload does not
/// reference managed-store paths (a v1 VM whose sidecar disappeared fails
/// closed with `BOOT_IDENTITY_MISSING`).
pub fn validate_persisted_boot_identity(
    vm_dir: &Path,
    persisted_config: &serde_json::Value,
) -> Result<(), ChvError> {
    if !persisted_config.is_object() {
        return Err(precondition(
            "BOOT_PAYLOAD_MISMATCH",
            "persisted vm config must be a JSON object",
        ));
    }
    let identity = read_boot_identity(vm_dir)?;
    match identity {
        None => {
            let payload = persisted_config
                .get("payload")
                .and_then(|value| value.as_object());
            let runtime_root = boot_runtime_root_from_vm_dir(vm_dir);
            if payload_has_v1_markers(payload, runtime_root.as_deref()) {
                return Err(precondition(
                    "BOOT_IDENTITY_MISSING",
                    "persisted vm payload references managed boot artifacts but the durable v1 boot identity sidecar is missing",
                ));
            }
            Ok(())
        }
        Some(identity) => validate_payload_matches_identity(vm_dir, persisted_config, &identity),
    }
}

/// Stage-aware failure writing the per-VM boot identity sidecar.
#[derive(Debug)]
pub(crate) enum SidecarWriteError {
    BeforeRename(String),
    AfterRename(String),
}

impl SidecarWriteError {
    fn into_chv(self, operation: &str) -> ChvError {
        match self {
            Self::BeforeRename(reason) => ChvError::Internal { reason },
            Self::AfterRename(reason) => ChvError::OutcomeUnknown {
                operation: operation.to_string(),
                reason,
            },
        }
    }
}

fn write_boot_identity_bytes_staged(vm_dir: &Path, body: &[u8]) -> Result<(), SidecarWriteError> {
    let confined = ConfinedVmDir::open(vm_dir).map_err(|reason| {
        SidecarWriteError::BeforeRename(format!(
            "cannot open vm runtime dir {} for durable boot identity: {reason}",
            vm_dir.display()
        ))
    })?;
    confined
        .write_file_atomic_staged(VM_BOOT_IDENTITY_FILE_NAME, body)
        .map_err(|error| match error {
            ConfinedAtomicWriteError::BeforeRename(error) => {
                SidecarWriteError::BeforeRename(format!(
                    "cannot write durable boot identity in {}: {error}",
                    vm_dir.display()
                ))
            }
            ConfinedAtomicWriteError::AfterRename(error) => {
                SidecarWriteError::AfterRename(format!(
                    "durable boot identity in {} was renamed but directory durability is uncertain: {error}",
                    vm_dir.display()
                ))
            }
        })
}

fn write_boot_identity_document_staged(
    vm_dir: &Path,
    document: &PersistedVmBootIdentity,
) -> Result<(), SidecarWriteError> {
    document.validate_shape().map_err(|error| {
        let reason = match error {
            ChvError::Precondition { code, reason } => format!("{code}: {reason}"),
            other => other.to_string(),
        };
        SidecarWriteError::BeforeRename(reason)
    })?;
    let body = serde_json::to_vec(document).map_err(|error| {
        SidecarWriteError::BeforeRename(format!("cannot serialize durable boot identity: {error}"))
    })?;
    write_boot_identity_bytes_staged(vm_dir, &body)
}

fn write_boot_identity_document(
    vm_dir: &Path,
    document: &PersistedVmBootIdentity,
) -> Result<(), ChvError> {
    write_boot_identity_document_staged(vm_dir, document).map_err(|error| match error {
        SidecarWriteError::BeforeRename(reason) | SidecarWriteError::AfterRename(reason) => {
            ChvError::Internal { reason }
        }
    })
}

/// Prepared platform-identity synchronization of an existing
/// `vm-boot-identity.json` sidecar, including the document it replaces so a
/// failed two-file persisted-config update can restore the previous state.
#[derive(Debug, Clone)]
pub(crate) struct PlatformIdentitySidecarSync {
    pub previous: Option<PersistedVmBootIdentity>,
    pub next: PersistedVmBootIdentity,
}

/// Prepare synchronization of an existing `vm-boot-identity.json`
/// `platform_identity` to `identity` before a persisted-config update.
///
/// Returns `Ok(None)` when no sidecar exists (legacy VM) or the sidecar
/// already carries exactly this platform identity. Corrupt, symlinked,
/// oversized, or non-regular sidecars fail closed before any config mutation.
pub(crate) fn prepare_platform_identity_sidecar_sync(
    vm_dir: &Path,
    vm_id: &str,
    identity: &chv_common::platform::PlatformIdentity,
) -> Result<Option<PlatformIdentitySidecarSync>, ChvError> {
    identity
        .validate_with_vm_id(vm_id)
        .map_err(|reason| ChvError::InvalidArgument {
            field: "platform_identity".to_string(),
            reason,
        })?;
    let Some(previous) = read_boot_identity(vm_dir)? else {
        return Ok(None);
    };
    if previous.platform_identity.as_ref() == Some(identity) {
        return Ok(None);
    }
    let mut next = previous.clone();
    next.platform_identity = Some(identity.clone());
    next.validate_shape()?;
    if let Some(platform_identity) = &next.platform_identity {
        platform_identity
            .validate_with_vm_id(vm_id)
            .map_err(|reason| {
                precondition(
                    "BOOT_IDENTITY_INVALID",
                    format!("platform identity is invalid for vm {vm_id}: {reason}"),
                )
            })?;
    }
    Ok(Some(PlatformIdentitySidecarSync {
        previous: Some(previous),
        next,
    }))
}

/// Atomically persist a sidecar document prepared by
/// [`prepare_platform_identity_sidecar_sync`], preserving its version, boot
/// contract, and strict JSON shape. Post-rename durability failures map to
/// `OutcomeUnknown` for `operation` instead of a definitive pre-commit error.
pub(crate) fn write_platform_identity_sidecar_sync(
    vm_dir: &Path,
    document: &PersistedVmBootIdentity,
    operation: &str,
) -> Result<(), ChvError> {
    write_boot_identity_document_staged(vm_dir, document).map_err(|error| error.into_chv(operation))
}

/// Restore the previous sidecar state after a failed persisted-config update.
/// `None` removes the sidecar only when it is still a regular file; a
/// symlink/non-regular leaf fails closed instead of being silently preserved.
pub(crate) fn restore_platform_identity_sidecar(
    vm_dir: &Path,
    previous: Option<&PersistedVmBootIdentity>,
) -> Result<(), ChvError> {
    match previous {
        Some(document) => write_boot_identity_document(vm_dir, document),
        None => remove_regular_sidecar_if_present(vm_dir, "rollback"),
    }
}

fn remove_regular_sidecar_if_present(vm_dir: &Path, context: &str) -> Result<(), ChvError> {
    let confined = ConfinedVmDir::open(vm_dir).map_err(|reason| ChvError::Internal {
        reason: format!(
            "cannot open vm runtime dir {} for durable boot identity: {reason}",
            vm_dir.display()
        ),
    })?;
    match confined
        .remove_regular_file_checked(VM_BOOT_IDENTITY_FILE_NAME)
        .map_err(|reason| ChvError::Internal {
            reason: format!(
                "cannot remove stale durable boot identity in {}: {reason}",
                vm_dir.display()
            ),
        })?
    {
        ConfinedRegularFileCleanup::Removed | ConfinedRegularFileCleanup::Missing => Ok(()),
        ConfinedRegularFileCleanup::NotRegular => Err(precondition(
            "BOOT_IDENTITY_INVALID",
            format!(
                "durable boot identity sidecar in {} is not a regular file; refusing to remove it during {context}",
                vm_dir.display()
            ),
        )),
    }
}

/// Snapshot the exact bytes of an existing regular boot identity sidecar
/// before a create-time mutation so a failed `vm-config.json` write can
/// restore the prior durable identity state instead of deleting it.
///
/// Symlinked, non-regular, or oversized leaves fail closed before mutation.
pub(crate) fn snapshot_boot_identity_for_rollback(
    vm_dir: &Path,
) -> Result<Option<Vec<u8>>, ChvError> {
    let confined = ConfinedVmDir::open(vm_dir).map_err(|reason| {
        precondition(
            "BOOT_IDENTITY_INVALID",
            format!(
                "cannot open vm runtime dir {} for prior boot identity snapshot: {reason}",
                vm_dir.display()
            ),
        )
    })?;
    confined
        .read_bounded_file(
            VM_BOOT_IDENTITY_FILE_NAME,
            MAX_BOOT_IDENTITY_BYTES,
            "prior persisted vm boot identity",
        )
        .map_err(|reason| precondition("BOOT_IDENTITY_INVALID", reason))
}

/// Restore the exact boot identity sidecar bytes captured by
/// [`snapshot_boot_identity_for_rollback`], or remove the sidecar when it did
/// not exist before create.
pub(crate) fn restore_boot_identity_snapshot(
    vm_dir: &Path,
    previous: Option<&[u8]>,
) -> Result<(), ChvError> {
    match previous {
        Some(body) => write_boot_identity_bytes_staged(vm_dir, body)
            .map_err(|error| error.into_chv("vm.create")),
        None => remove_regular_sidecar_if_present(vm_dir, "create rollback"),
    }
}

/// Persist the v1 boot identity sidecar when the config carries one, or
/// remove any stale sidecar for a legacy config. Returns whether a sidecar
/// was written.
pub fn persist_boot_identity_confined(vm_dir: &Path, config: &VmConfig) -> Result<bool, ChvError> {
    match &config.boot_identity {
        Some(boot) => {
            let document = PersistedVmBootIdentity {
                version: 1,
                boot: boot.clone(),
                platform_identity: config.platform_identity.clone(),
            };
            document.validate_shape()?;
            if let Some(platform_identity) = &document.platform_identity {
                platform_identity
                    .validate_with_vm_id(&config.vm_id)
                    .map_err(|reason| {
                        precondition(
                            "BOOT_IDENTITY_INVALID",
                            format!(
                                "platform identity is invalid for vm {}: {reason}",
                                config.vm_id
                            ),
                        )
                    })?;
            }
            if config.boot_mode != Some(boot.mode()) {
                return Err(precondition(
                    "BOOT_IDENTITY_INVALID",
                    format!(
                        "vm {} boot_mode {:?} does not match durable boot identity mode {}",
                        config.vm_id,
                        config.boot_mode,
                        boot.mode().as_str()
                    ),
                ));
            }
            write_boot_identity_document(vm_dir, &document)?;
            Ok(true)
        }
        None => {
            remove_regular_sidecar_if_present(vm_dir, "legacy config persistence")?;
            Ok(false)
        }
    }
}

/// Reconcile a migrated destination's received `vm.info` config against the
/// destination VM's durable v1 boot identity before persisting it.
///
/// The live VMM carries the source node's managed-store payload paths. For a
/// v1 VM this validates the platform identity and boot payload structure
/// against the durable destination sidecar, then rewrites the mode-specific
/// boot payload paths and cmdline to the destination node's resolved managed
/// artifacts. Incompatible payloads fail closed before the caller can replace
/// the standby `vm-config.json`. Legacy VMs with no sidecar still reject
/// managed-store payload markers without a sidecar.
pub fn reconcile_received_vm_config_for_adoption(
    vm_dir: &Path,
    received_config: &mut serde_json::Value,
) -> Result<(), ChvError> {
    if !received_config.is_object() {
        return Err(precondition(
            "BOOT_PAYLOAD_MISMATCH",
            "received vm config must be a JSON object",
        ));
    }
    let identity = read_boot_identity(vm_dir)?;
    let Some(identity) = identity else {
        return validate_persisted_boot_identity(vm_dir, received_config);
    };
    let runtime_root = boot_runtime_root_from_vm_dir(vm_dir).ok_or_else(|| {
        precondition(
            "BOOT_IDENTITY_INVALID",
            "cannot derive agent runtime root from vm runtime directory for boot identity resolution",
        )
    })?;
    let vm_id = vm_id_from_vm_dir(vm_dir)?;
    if let Some(platform_identity) = &identity.platform_identity {
        platform_identity
            .validate_with_vm_id(vm_id)
            .map_err(|reason| {
                precondition(
                    "BOOT_IDENTITY_INVALID",
                    format!("persisted boot identity platform identity is invalid: {reason}"),
                )
            })?;
    }
    crate::restore_marker::validate_persisted_platform_matches_identity(
        received_config,
        vm_id,
        identity.platform_identity.as_ref(),
    )
    .map_err(|reason| {
        precondition(
            "BOOT_IDENTITY_MISMATCH",
            format!("received platform identity does not match durable boot identity: {reason}"),
        )
    })?;

    let store = boot_artifact_store_for_runtime_dir(&runtime_root);
    let object = received_config.as_object_mut().ok_or_else(|| {
        precondition(
            "BOOT_PAYLOAD_MISMATCH",
            "received vm config must be a JSON object",
        )
    })?;
    let payload = object
        .get_mut("payload")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or_else(|| {
            precondition(
                "BOOT_PAYLOAD_MISMATCH",
                "received vm config payload must be a JSON object",
            )
        })?;

    match &identity.boot {
        VmBootSpecV1::Firmware { firmware } => {
            let resolved = store.resolve_firmware(firmware)?;
            let _ = require_payload_string(payload, "firmware")?;
            for forbidden in ["kernel", "cmdline", "initramfs"] {
                require_no_payload_field(payload, forbidden)?;
            }
            payload.insert(
                "firmware".to_string(),
                serde_json::Value::String(resolved.to_string_lossy().into_owned()),
            );
        }
        VmBootSpecV1::DirectKernel { boot_set, cmdline } => {
            let resolved = store.resolve_boot_set(boot_set)?;
            let _ = require_payload_string(payload, "kernel")?;
            let source_cmdline = require_payload_string(payload, "cmdline")?.to_string();
            if source_cmdline != *cmdline {
                return Err(precondition(
                    "BOOT_PAYLOAD_MISMATCH",
                    "received cmdline does not match the durable boot identity cmdline",
                ));
            }
            match &resolved.initramfs_path {
                Some(path) => {
                    let _ = require_payload_string(payload, "initramfs")?;
                    payload.insert(
                        "initramfs".to_string(),
                        serde_json::Value::String(path.to_string_lossy().into_owned()),
                    );
                }
                None => require_no_payload_field(payload, "initramfs")?,
            }
            require_no_payload_field(payload, "firmware")?;
            payload.insert(
                "kernel".to_string(),
                serde_json::Value::String(resolved.kernel_path.to_string_lossy().into_owned()),
            );
            payload.insert(
                "cmdline".to_string(),
                serde_json::Value::String(cmdline.clone()),
            );
        }
    }
    validate_payload_matches_identity(vm_dir, received_config, &identity)
}

/// Validate a confined snapshot restore against the durable v1 boot identity.
///
/// The snapshot's normalized configuration must equal the authorized persisted
/// configuration (including boot payload paths, command line, and normalized
/// platform identity), and the persisted configuration must agree with the
/// durable v1 boot identity while all referenced artifacts re-resolve and
/// verify from the managed content-addressed store. Legacy VMs without a
/// sidecar retain the legacy restore behavior.
pub fn validate_restore_boot_contract(
    vm_dir: &Path,
    snapshot_config: &serde_json::Value,
    persisted_config: &serde_json::Value,
) -> Result<(), ChvError> {
    crate::restore_marker::validate_snapshot_config_against_persisted(
        snapshot_config,
        persisted_config,
        vm_dir,
    )
    .map_err(|reason| precondition("BOOT_SNAPSHOT_MISMATCH", reason))?;
    validate_persisted_boot_identity(vm_dir, persisted_config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cellhv_core_types::{
        BootArtifactMediaType, BootArtifactRef, BootArtifactSetManifest, BootArtifactSetRef,
        BootMode,
    };
    use chv_common::platform::PlatformIdentity;

    fn precondition_code(error: ChvError) -> String {
        match error {
            ChvError::Precondition { code, .. } => code,
            other => panic!("expected Precondition, got {other:?}"),
        }
    }

    fn platform_identity() -> PlatformIdentity {
        PlatformIdentity {
            uuid: "550e8400-e29b-41d4-a716-446655440000".to_string(),
            oem_strings: vec!["asset-01".to_string(), "rack-2".to_string()],
        }
    }

    fn direct_boot_identity() -> VmBootSpecV1 {
        VmBootSpecV1::DirectKernel {
            boot_set: BootArtifactSetRef::new(format!("sha256:{}", "a".repeat(64))).unwrap(),
            cmdline: "console=hvc0 root=/dev/vda1 rw".to_string(),
        }
    }

    fn vm_config(vm_id: &str, vm_dir: &Path) -> VmConfig {
        VmConfig {
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            balloon: None,
            vm_id: vm_id.to_string(),
            cpus: 1,
            memory_bytes: 1024,
            topology: None,
            core_scheduling: None,
            kernel_path: PathBuf::from("/kernel"),
            firmware_path: None,
            boot_mode: None,
            initramfs_path: None,
            cmdline: None,
            boot_identity: None,
            disks: Vec::new(),
            nics: Vec::new(),
            api_socket_path: vm_dir.join("vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform_identity: None,
        }
    }

    fn runtime_vm_dir(base: &Path, vm_id: &str) -> (PathBuf, PathBuf) {
        let runtime_root = base.join("runtime");
        let vm_dir = runtime_root.join("vms").join(vm_id);
        std::fs::create_dir_all(&vm_dir).unwrap();
        (runtime_root, vm_dir)
    }

    fn register_direct_set(
        store: &crate::boot_artifacts::BootArtifactStore,
        with_initramfs: bool,
    ) -> (BootArtifactSetRef, PathBuf, Option<PathBuf>) {
        let arch = crate::boot_artifacts::current_boot_architecture();
        let kernel_bytes = b"vm-boot-identity-test-kernel";
        let kernel = BootArtifactRef {
            digest: format!("sha256:{}", chv_common::sha256_hex_bytes(kernel_bytes)),
            size_bytes: kernel_bytes.len() as u64,
            media_type: BootArtifactMediaType::Kernel,
            architecture: arch.to_string(),
        };
        store
            .register_artifact_bytes(&kernel, kernel_bytes)
            .unwrap();
        let initramfs = if with_initramfs {
            let bytes = b"vm-boot-identity-test-initramfs";
            let artifact = BootArtifactRef {
                digest: format!("sha256:{}", chv_common::sha256_hex_bytes(bytes)),
                size_bytes: bytes.len() as u64,
                media_type: BootArtifactMediaType::Initramfs,
                architecture: arch.to_string(),
            };
            store.register_artifact_bytes(&artifact, bytes).unwrap();
            Some(artifact)
        } else {
            None
        };
        let manifest = BootArtifactSetManifest {
            version: 1,
            architecture: arch.to_string(),
            kernel_release: "6.8.0-test".to_string(),
            source_image_digest: format!("sha256:{}", "b".repeat(64)),
            kernel,
            initramfs,
        };
        let reference = store.register_manifest(&manifest).unwrap();
        let resolved = store.resolve_boot_set(&reference).unwrap();
        (reference, resolved.kernel_path, resolved.initramfs_path)
    }

    fn register_firmware(
        store: &crate::boot_artifacts::BootArtifactStore,
    ) -> (BootArtifactRef, PathBuf) {
        let arch = crate::boot_artifacts::current_boot_architecture();
        let bytes = b"vm-boot-identity-test-firmware";
        let firmware = BootArtifactRef {
            digest: format!("sha256:{}", chv_common::sha256_hex_bytes(bytes)),
            size_bytes: bytes.len() as u64,
            media_type: BootArtifactMediaType::Firmware,
            architecture: arch.to_string(),
        };
        store.register_artifact_bytes(&firmware, bytes).unwrap();
        let path = store.resolve_firmware(&firmware).unwrap();
        (firmware, path)
    }

    fn direct_persisted_config(
        vm_id: &str,
        kernel_path: &Path,
        initramfs_path: Option<&Path>,
        cmdline: &str,
        platform: Option<&PlatformIdentity>,
    ) -> serde_json::Value {
        let mut payload = serde_json::json!({
            "kernel": kernel_path.to_string_lossy(),
            "cmdline": cmdline,
        });
        if let Some(path) = initramfs_path {
            payload["initramfs"] = serde_json::Value::String(path.to_string_lossy().into_owned());
        }
        let mut config = serde_json::json!({
            "cpus": {"boot_vcpus": 1, "max_vcpus": 1},
            "memory": {"size": 1024},
            "payload": payload,
            "disks": [],
            "net": [],
            "console": {"mode": "Off"},
        });
        if let Some(identity) = platform {
            config["platform"] = serde_json::json!({
                "system_uuid": identity.uuid,
                "system_serial_number": vm_id,
                "oem_strings": identity.oem_strings,
            });
        }
        config
    }

    #[test]
    fn read_boot_identity_missing_and_invalid_shapes_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let (_runtime_root, vm_dir) = runtime_vm_dir(dir.path(), "vm-identity-read");
        assert_eq!(read_boot_identity(&vm_dir).unwrap(), None);

        let identity = platform_identity();
        let document = PersistedVmBootIdentity {
            version: 1,
            boot: direct_boot_identity(),
            platform_identity: Some(identity.clone()),
        };
        let sidecar_path = vm_dir.join(VM_BOOT_IDENTITY_FILE_NAME);
        std::fs::write(&sidecar_path, serde_json::to_vec(&document).unwrap()).unwrap();
        assert_eq!(read_boot_identity(&vm_dir).unwrap(), Some(document.clone()));

        // Corrupt JSON.
        std::fs::write(&sidecar_path, b"{not-json").unwrap();
        assert_eq!(
            precondition_code(read_boot_identity(&vm_dir).unwrap_err()),
            "BOOT_IDENTITY_INVALID"
        );

        // Oversized sidecar (> 64 KiB).
        std::fs::write(&sidecar_path, vec![b' '; 64 * 1024 + 1]).unwrap();
        assert_eq!(
            precondition_code(read_boot_identity(&vm_dir).unwrap_err()),
            "BOOT_IDENTITY_INVALID"
        );

        // Symlink sidecar.
        let outside = dir.path().join("outside-boot-identity.json");
        std::fs::write(&outside, serde_json::to_vec(&document).unwrap()).unwrap();
        std::fs::remove_file(&sidecar_path).unwrap();
        std::os::unix::fs::symlink(&outside, &sidecar_path).unwrap();
        assert_eq!(
            precondition_code(read_boot_identity(&vm_dir).unwrap_err()),
            "BOOT_IDENTITY_INVALID"
        );
        std::fs::remove_file(&sidecar_path).unwrap();

        // Non-regular sidecar.
        std::fs::create_dir(&sidecar_path).unwrap();
        assert_eq!(
            precondition_code(read_boot_identity(&vm_dir).unwrap_err()),
            "BOOT_IDENTITY_INVALID"
        );
        std::fs::remove_dir(&sidecar_path).unwrap();

        // Unknown field.
        let mut with_unknown = serde_json::to_value(&document).unwrap();
        with_unknown["unexpected"] = serde_json::json!(true);
        std::fs::write(&sidecar_path, serde_json::to_vec(&with_unknown).unwrap()).unwrap();
        assert_eq!(
            precondition_code(read_boot_identity(&vm_dir).unwrap_err()),
            "BOOT_IDENTITY_INVALID"
        );

        // Wrong persisted version.
        let mut wrong_version = serde_json::to_value(&document).unwrap();
        wrong_version["version"] = serde_json::json!(2);
        std::fs::write(&sidecar_path, serde_json::to_vec(&wrong_version).unwrap()).unwrap();
        assert_eq!(
            precondition_code(read_boot_identity(&vm_dir).unwrap_err()),
            "BOOT_IDENTITY_INVALID"
        );
    }

    #[test]
    fn persist_boot_identity_confined_writes_exact_v1_sidecar_and_removes_stale_legacy() {
        let dir = tempfile::tempdir().unwrap();
        let vm_id = "vm-identity-persist";
        let (_runtime_root, vm_dir) = runtime_vm_dir(dir.path(), vm_id);
        let identity = platform_identity();
        let boot = direct_boot_identity();
        let mut config = vm_config(vm_id, &vm_dir);
        config.boot_mode = Some(BootMode::DirectKernel);
        config.boot_identity = Some(boot.clone());
        config.platform_identity = Some(identity.clone());

        assert!(persist_boot_identity_confined(&vm_dir, &config).unwrap());
        let sidecar_path = vm_dir.join(VM_BOOT_IDENTITY_FILE_NAME);
        let persisted: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&sidecar_path).unwrap()).unwrap();
        let expected_boot_set_digest = match &boot {
            VmBootSpecV1::DirectKernel { boot_set, .. } => boot_set.digest.clone(),
            VmBootSpecV1::Firmware { .. } => unreachable!(),
        };
        let expected = serde_json::json!({
            "version": 1,
            "boot": {
                "version": 1,
                "mode": "direct_kernel",
                "boot_set": { "digest": expected_boot_set_digest },
                "cmdline": "console=hvc0 root=/dev/vda1 rw",
            },
            "platform_identity": {
                "uuid": identity.uuid,
                "oem_strings": identity.oem_strings,
            },
        });
        assert_eq!(persisted, expected, "exact strict v1 sidecar shape");
        assert_eq!(
            read_boot_identity(&vm_dir).unwrap(),
            Some(PersistedVmBootIdentity {
                version: 1,
                boot,
                platform_identity: Some(identity),
            })
        );

        // A legacy config (no durable v1 boot identity) removes any stale
        // sidecar.
        let legacy = vm_config(vm_id, &vm_dir);
        assert!(!persist_boot_identity_confined(&vm_dir, &legacy).unwrap());
        assert!(!sidecar_path.exists(), "stale sidecar must be removed");
    }

    #[test]
    fn persist_boot_identity_confined_validates_mode_and_platform_identity() {
        let dir = tempfile::tempdir().unwrap();
        let vm_id = "vm-identity-invalid";
        let (_runtime_root, vm_dir) = runtime_vm_dir(dir.path(), vm_id);
        let sidecar_path = vm_dir.join(VM_BOOT_IDENTITY_FILE_NAME);

        let mut mismatched_mode = vm_config(vm_id, &vm_dir);
        mismatched_mode.boot_identity = Some(direct_boot_identity());
        mismatched_mode.boot_mode = Some(BootMode::Firmware);
        assert_eq!(
            precondition_code(
                persist_boot_identity_confined(&vm_dir, &mismatched_mode).unwrap_err()
            ),
            "BOOT_IDENTITY_INVALID"
        );
        assert!(!sidecar_path.exists());

        let mut missing_mode = vm_config(vm_id, &vm_dir);
        missing_mode.boot_identity = Some(direct_boot_identity());
        assert_eq!(
            precondition_code(persist_boot_identity_confined(&vm_dir, &missing_mode).unwrap_err()),
            "BOOT_IDENTITY_INVALID"
        );
        assert!(!sidecar_path.exists());

        let mut invalid_platform = vm_config(vm_id, &vm_dir);
        invalid_platform.boot_identity = Some(direct_boot_identity());
        invalid_platform.boot_mode = Some(BootMode::DirectKernel);
        invalid_platform.platform_identity = Some(PlatformIdentity::new("not-a-uuid"));
        assert_eq!(
            precondition_code(
                persist_boot_identity_confined(&vm_dir, &invalid_platform).unwrap_err()
            ),
            "BOOT_IDENTITY_INVALID"
        );
        assert!(!sidecar_path.exists());
    }

    #[test]
    fn validate_persisted_boot_identity_requires_sidecar_for_managed_payload() {
        let dir = tempfile::tempdir().unwrap();
        let (_runtime_root, vm_dir) = runtime_vm_dir(dir.path(), "vm-identity-missing");
        let runtime_root = boot_runtime_root_from_vm_dir(&vm_dir).unwrap();
        let managed_kernel = boot_artifact_root_for_runtime_dir(&runtime_root)
            .join("objects")
            .join("sha256")
            .join("a".repeat(64));
        let config = serde_json::json!({
            "cpus": {"boot_vcpus": 1, "max_vcpus": 1},
            "memory": {"size": 1024},
            "payload": {"kernel": managed_kernel.to_string_lossy()},
        });
        assert_eq!(
            precondition_code(validate_persisted_boot_identity(&vm_dir, &config).unwrap_err()),
            "BOOT_IDENTITY_MISSING"
        );

        // Legacy config with a non-managed path and no sidecar remains valid.
        let legacy = serde_json::json!({
            "cpus": {"boot_vcpus": 1, "max_vcpus": 1},
            "memory": {"size": 1024},
            "payload": {"kernel": "/boot/vmlinux"},
        });
        validate_persisted_boot_identity(&vm_dir, &legacy).unwrap();

        assert_eq!(
            precondition_code(
                validate_persisted_boot_identity(&vm_dir, &serde_json::json!([])).unwrap_err()
            ),
            "BOOT_PAYLOAD_MISMATCH"
        );
    }

    #[test]
    fn validate_persisted_boot_identity_roundtrips_direct_kernel_and_firmware() {
        let dir = tempfile::tempdir().unwrap();
        let vm_id = "vm-identity-validate";
        let (runtime_root, vm_dir) = runtime_vm_dir(dir.path(), vm_id);
        let store = boot_artifact_store_for_runtime_dir(&runtime_root);
        let identity = platform_identity();

        // Direct kernel + initramfs + platform identity round-trip.
        let (set_ref, kernel_path, initramfs_path) = register_direct_set(&store, true);
        let initramfs_path = initramfs_path.expect("initramfs");
        let cmdline = "console=hvc0 root=/dev/vda1 rw";
        let boot = VmBootSpecV1::DirectKernel {
            boot_set: set_ref,
            cmdline: cmdline.to_string(),
        };
        let mut config = vm_config(vm_id, &vm_dir);
        config.boot_mode = Some(BootMode::DirectKernel);
        config.boot_identity = Some(boot);
        config.platform_identity = Some(identity.clone());
        persist_boot_identity_confined(&vm_dir, &config).unwrap();

        let persisted = direct_persisted_config(
            vm_id,
            &kernel_path,
            Some(&initramfs_path),
            cmdline,
            Some(&identity),
        );
        validate_persisted_boot_identity(&vm_dir, &persisted).unwrap();

        // Kernel path mismatch.
        let mut wrong_kernel = persisted.clone();
        wrong_kernel["payload"]["kernel"] = serde_json::json!("/tampered/kernel");
        assert_eq!(
            precondition_code(
                validate_persisted_boot_identity(&vm_dir, &wrong_kernel).unwrap_err()
            ),
            "BOOT_PAYLOAD_MISMATCH"
        );

        // Cmdline mismatch.
        let mut wrong_cmdline = persisted.clone();
        wrong_cmdline["payload"]["cmdline"] = serde_json::json!("root=/dev/sda1");
        assert_eq!(
            precondition_code(
                validate_persisted_boot_identity(&vm_dir, &wrong_cmdline).unwrap_err()
            ),
            "BOOT_PAYLOAD_MISMATCH"
        );

        // Initramfs path mismatch and omission.
        let mut wrong_initramfs = persisted.clone();
        wrong_initramfs["payload"]["initramfs"] = serde_json::json!("/tampered/initramfs");
        assert_eq!(
            precondition_code(
                validate_persisted_boot_identity(&vm_dir, &wrong_initramfs).unwrap_err()
            ),
            "BOOT_PAYLOAD_MISMATCH"
        );
        let mut missing_initramfs = persisted.clone();
        missing_initramfs["payload"]
            .as_object_mut()
            .unwrap()
            .remove("initramfs");
        assert_eq!(
            precondition_code(
                validate_persisted_boot_identity(&vm_dir, &missing_initramfs).unwrap_err()
            ),
            "BOOT_PAYLOAD_MISMATCH"
        );

        // Platform identity mismatch.
        let mut wrong_platform = persisted.clone();
        wrong_platform["platform"]["system_uuid"] =
            serde_json::json!("6ba7b810-9dad-41d1-80b4-00c04fd430c8");
        assert_eq!(
            precondition_code(
                validate_persisted_boot_identity(&vm_dir, &wrong_platform).unwrap_err()
            ),
            "BOOT_IDENTITY_MISMATCH"
        );

        // Firmware round-trip (no platform identity).
        let (firmware_ref, firmware_path) = register_firmware(&store);
        let firmware_boot = VmBootSpecV1::Firmware {
            firmware: firmware_ref,
        };
        let mut firmware_config = vm_config(vm_id, &vm_dir);
        firmware_config.boot_mode = Some(BootMode::Firmware);
        firmware_config.boot_identity = Some(firmware_boot);
        persist_boot_identity_confined(&vm_dir, &firmware_config).unwrap();
        let mut firmware_persisted = serde_json::json!({
            "cpus": {"boot_vcpus": 1, "max_vcpus": 1},
            "memory": {"size": 1024},
            "payload": {"firmware": firmware_path.to_string_lossy()},
        });
        validate_persisted_boot_identity(&vm_dir, &firmware_persisted).unwrap();

        // Firmware path mismatch.
        firmware_persisted["payload"]["firmware"] = serde_json::json!("/tampered/firmware.fd");
        assert_eq!(
            precondition_code(
                validate_persisted_boot_identity(&vm_dir, &firmware_persisted).unwrap_err()
            ),
            "BOOT_PAYLOAD_MISMATCH"
        );
    }

    #[test]
    fn validate_restore_boot_contract_rejects_snapshot_mismatch_and_accepts_valid_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let vm_id = "vm-identity-restore";
        let (runtime_root, vm_dir) = runtime_vm_dir(dir.path(), vm_id);
        let store = boot_artifact_store_for_runtime_dir(&runtime_root);
        let identity = platform_identity();
        let (set_ref, kernel_path, initramfs_path) = register_direct_set(&store, true);
        let initramfs_path = initramfs_path.expect("initramfs");
        let cmdline = "console=hvc0 root=/dev/vda1 rw";
        let boot = VmBootSpecV1::DirectKernel {
            boot_set: set_ref,
            cmdline: cmdline.to_string(),
        };
        let mut config = vm_config(vm_id, &vm_dir);
        config.boot_mode = Some(BootMode::DirectKernel);
        config.boot_identity = Some(boot);
        config.platform_identity = Some(identity.clone());
        persist_boot_identity_confined(&vm_dir, &config).unwrap();

        let persisted = direct_persisted_config(
            vm_id,
            &kernel_path,
            Some(&initramfs_path),
            cmdline,
            Some(&identity),
        );
        validate_restore_boot_contract(&vm_dir, &persisted, &persisted).unwrap();

        let mut snapshot = persisted.clone();
        snapshot["cpus"] = serde_json::json!({"boot_vcpus": 2, "max_vcpus": 2});
        assert_eq!(
            precondition_code(
                validate_restore_boot_contract(&vm_dir, &snapshot, &persisted).unwrap_err()
            ),
            "BOOT_SNAPSHOT_MISMATCH"
        );

        // Snapshot and persisted agree on a payload that disagrees with the
        // durable boot identity; the snapshot check passes and the boot
        // payload check returns its own typed refusal.
        let mut tampered = persisted.clone();
        tampered["payload"]["cmdline"] = serde_json::json!("root=/dev/sda1");
        assert_eq!(
            precondition_code(
                validate_restore_boot_contract(&vm_dir, &tampered, &tampered).unwrap_err()
            ),
            "BOOT_PAYLOAD_MISMATCH"
        );
    }

    #[test]
    fn persist_boot_identity_confined_refuses_non_regular_stale_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let vm_id = "vm-identity-stale-nonregular";
        let (_runtime_root, vm_dir) = runtime_vm_dir(dir.path(), vm_id);
        let legacy = vm_config(vm_id, &vm_dir);
        let sidecar_path = vm_dir.join(VM_BOOT_IDENTITY_FILE_NAME);

        std::fs::create_dir(&sidecar_path).unwrap();
        assert_eq!(
            precondition_code(persist_boot_identity_confined(&vm_dir, &legacy).unwrap_err()),
            "BOOT_IDENTITY_INVALID"
        );
        assert!(
            sidecar_path.is_dir(),
            "non-regular stale sidecar must be preserved and fail closed"
        );
        std::fs::remove_dir(&sidecar_path).unwrap();

        let outside = dir.path().join("outside-stale-sidecar.json");
        std::fs::write(&outside, b"outside-sentinel").unwrap();
        std::os::unix::fs::symlink(&outside, &sidecar_path).unwrap();
        assert_eq!(
            precondition_code(persist_boot_identity_confined(&vm_dir, &legacy).unwrap_err()),
            "BOOT_IDENTITY_INVALID"
        );
        assert_eq!(
            std::fs::read(&outside).unwrap(),
            b"outside-sentinel",
            "symlinked stale sidecar must never be followed or unlinked"
        );
        assert!(std::fs::symlink_metadata(&sidecar_path)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn reconcile_received_vm_config_rewrites_destination_paths_and_rejects_mismatches() {
        let dir = tempfile::tempdir().unwrap();
        let vm_id = "vm-identity-adopt";
        let (runtime_root, vm_dir) = runtime_vm_dir(dir.path(), vm_id);
        let store = boot_artifact_store_for_runtime_dir(&runtime_root);
        let identity = platform_identity();
        let (set_ref, kernel_path, initramfs_path) = register_direct_set(&store, true);
        let initramfs_path = initramfs_path.expect("initramfs");
        let cmdline = "console=hvc0 root=/dev/vda1 rw";
        let boot = VmBootSpecV1::DirectKernel {
            boot_set: set_ref,
            cmdline: cmdline.to_string(),
        };
        let mut config = vm_config(vm_id, &vm_dir);
        config.boot_mode = Some(BootMode::DirectKernel);
        config.boot_identity = Some(boot);
        config.platform_identity = Some(identity.clone());
        persist_boot_identity_confined(&vm_dir, &config).unwrap();

        let mut received = direct_persisted_config(
            vm_id,
            Path::new("/source/runtime/vms/other/boot/kernel"),
            Some(Path::new("/source/runtime/vms/other/boot/initramfs")),
            cmdline,
            Some(&identity),
        );
        reconcile_received_vm_config_for_adoption(&vm_dir, &mut received).unwrap();
        assert_eq!(
            received["payload"]["kernel"],
            serde_json::json!(kernel_path.to_string_lossy())
        );
        assert_eq!(
            received["payload"]["initramfs"],
            serde_json::json!(initramfs_path.to_string_lossy())
        );
        validate_persisted_boot_identity(&vm_dir, &received).unwrap();

        let mut bad_cmdline = received.clone();
        bad_cmdline["payload"]["cmdline"] = serde_json::json!("root=/dev/sda1");
        assert_eq!(
            precondition_code(
                reconcile_received_vm_config_for_adoption(&vm_dir, &mut bad_cmdline).unwrap_err()
            ),
            "BOOT_PAYLOAD_MISMATCH"
        );

        let mut missing_initramfs = received.clone();
        missing_initramfs["payload"]
            .as_object_mut()
            .unwrap()
            .remove("initramfs");
        assert_eq!(
            precondition_code(
                reconcile_received_vm_config_for_adoption(&vm_dir, &mut missing_initramfs)
                    .unwrap_err()
            ),
            "BOOT_PAYLOAD_MISMATCH"
        );

        let mut wrong_platform = received.clone();
        wrong_platform["platform"]["system_uuid"] =
            serde_json::json!("6ba7b810-9dad-41d1-80b4-00c04fd430c8");
        assert_eq!(
            precondition_code(
                reconcile_received_vm_config_for_adoption(&vm_dir, &mut wrong_platform)
                    .unwrap_err()
            ),
            "BOOT_IDENTITY_MISMATCH"
        );

        let mut missing_payload = serde_json::json!({
            "cpus": {"boot_vcpus": 1},
            "platform": {
                "system_uuid": identity.uuid,
                "system_serial_number": vm_id,
                "oem_strings": identity.oem_strings,
            },
        });
        assert_eq!(
            precondition_code(
                reconcile_received_vm_config_for_adoption(&vm_dir, &mut missing_payload)
                    .unwrap_err()
            ),
            "BOOT_PAYLOAD_MISMATCH"
        );

        // Firmware adoption rewrites the boot path and forbids direct-kernel
        // fields in the received payload.
        let (firmware_ref, firmware_path) = register_firmware(&store);
        let firmware_boot = VmBootSpecV1::Firmware {
            firmware: firmware_ref,
        };
        let mut firmware_config = vm_config(vm_id, &vm_dir);
        firmware_config.boot_mode = Some(BootMode::Firmware);
        firmware_config.boot_identity = Some(firmware_boot);
        persist_boot_identity_confined(&vm_dir, &firmware_config).unwrap();
        let mut received_fw = serde_json::json!({
            "cpus": {"boot_vcpus": 1, "max_vcpus": 1},
            "memory": {"size": 1024},
            "payload": {"firmware": "/source/firmware.fd"},
        });
        reconcile_received_vm_config_for_adoption(&vm_dir, &mut received_fw).unwrap();
        assert_eq!(
            received_fw["payload"]["firmware"],
            serde_json::json!(firmware_path.to_string_lossy())
        );
        let mut fw_with_kernel = received_fw.clone();
        fw_with_kernel["payload"]["kernel"] = serde_json::json!("/source/kernel");
        assert_eq!(
            precondition_code(
                reconcile_received_vm_config_for_adoption(&vm_dir, &mut fw_with_kernel)
                    .unwrap_err()
            ),
            "BOOT_PAYLOAD_MISMATCH"
        );
    }

    #[test]
    fn reconcile_received_vm_config_cross_node_missing_sidecar_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let vm_id = "vm-identity-adopt-cross-node";
        let (_runtime_root, vm_dir) = runtime_vm_dir(dir.path(), vm_id);
        // Source node has a different runtime root, but its managed artifact
        // path still has the root-independent boot-artifacts object shape.
        let mut received = direct_persisted_config(
            vm_id,
            &Path::new("/source-node/var/lib/chv/boot-artifacts/objects/sha256")
                .join("a".repeat(64)),
            Some(
                &Path::new("/source-node/var/lib/chv/boot-artifacts/objects/sha256")
                    .join("b".repeat(64)),
            ),
            "console=hvc0 root=/dev/vda1 rw",
            None,
        );
        assert_eq!(
            precondition_code(
                reconcile_received_vm_config_for_adoption(&vm_dir, &mut received).unwrap_err()
            ),
            "BOOT_IDENTITY_MISSING"
        );
        assert_eq!(
            precondition_code(validate_persisted_boot_identity(&vm_dir, &received).unwrap_err()),
            "BOOT_IDENTITY_MISSING"
        );

        // A path with traversal or a non-digest leaf is not a managed marker.
        let mut legacy = direct_persisted_config(
            vm_id,
            Path::new("/source-node/boot/vmlinuz"),
            None,
            "console=hvc0 root=/dev/vda1 rw",
            None,
        );
        reconcile_received_vm_config_for_adoption(&vm_dir, &mut legacy).unwrap();
        let mut traversal = direct_persisted_config(
            vm_id,
            &Path::new("/source-node/boot-artifacts/objects/sha256")
                .join("a".repeat(64))
                .join("..")
                .join("evil"),
            None,
            "console=hvc0 root=/dev/vda1 rw",
            None,
        );
        reconcile_received_vm_config_for_adoption(&vm_dir, &mut traversal).unwrap();
    }

    #[test]
    fn sidecar_write_error_mapping_preserves_pre_and_post_rename_stage() {
        let pre = SidecarWriteError::BeforeRename("pre".to_string()).into_chv("vm.update-compute");
        assert!(
            matches!(pre, ChvError::Internal { ref reason } if reason == "pre"),
            "{pre:?}"
        );
        let post = SidecarWriteError::AfterRename("post".to_string())
            .into_chv("vm.update-platform-identity");
        assert!(
            matches!(
                post,
                ChvError::OutcomeUnknown { ref operation, ref reason }
                    if operation == "vm.update-platform-identity" && reason == "post"
            ),
            "{post:?}"
        );
    }
}
