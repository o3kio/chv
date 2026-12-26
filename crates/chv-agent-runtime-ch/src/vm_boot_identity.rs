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
use crate::restore_marker::ConfinedVmDir;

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

fn payload_has_v1_markers(
    payload: Option<&serde_json::Map<String, serde_json::Value>>,
    runtime_root: Option<&Path>,
) -> bool {
    let Some(runtime_root) = runtime_root else {
        return false;
    };
    let roots = managed_store_path_roots(runtime_root);
    payload_boot_paths(payload).into_iter().any(|path| {
        let candidate = Path::new(path);
        roots.iter().any(|root| candidate.starts_with(root))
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
            let body = serde_json::to_vec(&document).map_err(|error| ChvError::Internal {
                reason: format!("cannot serialize durable boot identity: {error}"),
            })?;
            let confined = ConfinedVmDir::open(vm_dir).map_err(|reason| ChvError::Internal {
                reason: format!(
                    "cannot open vm runtime dir {} for durable boot identity: {reason}",
                    vm_dir.display()
                ),
            })?;
            confined
                .write_file_atomic(VM_BOOT_IDENTITY_FILE_NAME, &body)
                .map_err(|error| ChvError::Internal {
                    reason: format!(
                        "cannot write durable boot identity in {}: {error}",
                        vm_dir.display()
                    ),
                })?;
            Ok(true)
        }
        None => {
            let confined = ConfinedVmDir::open(vm_dir).map_err(|reason| ChvError::Internal {
                reason: format!(
                    "cannot open vm runtime dir {} for durable boot identity: {reason}",
                    vm_dir.display()
                ),
            })?;
            confined
                .remove_regular_file_if_present(VM_BOOT_IDENTITY_FILE_NAME)
                .map_err(|reason| ChvError::Internal {
                    reason: format!(
                        "cannot remove stale durable boot identity in {}: {reason}",
                        vm_dir.display()
                    ),
                })?;
            Ok(false)
        }
    }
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
